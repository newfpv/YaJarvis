//! A ring lease belongs to one host-created runtime, not a caller-supplied plugin id.
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

pub(super) const PERMISSION: &str = "led.rgb";
static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    zones: [[u8; 3]; 3],
    ttl_ms: u64,
}

pub(super) struct Session {
    owner: u64,
    // Serializes closing a runtime with its in-flight LED writes. A late
    // request cannot reacquire the ring after stop, even during a restart.
    permitted: bool,
    state: Mutex<State>,
}

struct State {
    active: bool,
    submitted: bool,
}

pub(super) struct Lifetime(pub Arc<Session>);

impl Lifetime {
    pub fn new(permitted: bool) -> Self {
        Self(Arc::new(Session {
            owner: NEXT_RUNTIME.fetch_add(1, Ordering::Relaxed),
            permitted,
            state: Mutex::new(State {
                active: true,
                submitted: false,
            }),
        }))
    }
}

impl Drop for Lifetime {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Session {
    // Every Lua VM and RPC connection gets its own identity, even without LED access.
    pub(super) fn runtime_id(&self) -> u64 { self.owner }

    pub fn close(&self) {
        if !self.permitted {
            return;
        }
        let mut state = self.state.lock().unwrap();
        state.active = false;
        self.release_locked(&mut state);
    }

    fn release_locked(&self, state: &mut State) -> bool {
        if !std::mem::take(&mut state.submitted) {
            return false;
        }
        crate::led::plugin_ring_release(self.owner)
    }

    pub fn release(&self) -> bool {
        if !self.permitted {
            return false;
        }
        let mut state = self.state.lock().unwrap();
        self.release_locked(&mut state)
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        if !self.permitted {
            return Err("permission_denied".into());
        }
        let mut state = self.state.lock().unwrap();
        if !state.active {
            return Err("plugin_stopped".into());
        }
        match method {
            "led.rgb.capabilities" if params.is_null() => {
                Ok(crate::led::plugin_ring_capabilities())
            }
            "led.rgb.set" => {
                let frame: Frame = serde_json::from_value(params).map_err(|_| {
                    "invalid_rgb_frame: expected zones (3 x 3 integers 0..255), ttl_ms".to_owned()
                })?;
                if !(crate::led::MIN_TTL_MS..=crate::led::MAX_TTL_MS).contains(&frame.ttl_ms) {
                    return Err("invalid_rgb_ttl".into());
                }
                crate::led::plugin_ring_frame(self.owner, frame.zones, frame.ttl_ms)
                    .map_err(str::to_owned)?;
                state.submitted = true;
                Ok(json!(true))
            }
            "led.rgb.release" if params.is_null() => Ok(json!(self.release_locked(&mut state))),
            _ => Err("invalid_led_method_or_params".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[tokio::test]
    async fn home_rpc_errors_release_only_the_pinned_ring_session() {
        use crate::plugins::{Host, Hooks, Manifest, Plugin, PluginState, Runtime, arch, process::Process};
        use serde_json::Map;
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = std::env::temp_dir().join(format!("home-ring-rpc-{}", crate::settings::rand_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("fixture");
        fs::write(&exe, r#"#!/usr/bin/python3
import json,pathlib,struct,sys
mode=pathlib.Path('mode')
card={'id':'lamp-1','name':'Synthetic light','kind':'light','capabilities':{'power':True,'brightness':False,'rgb':False,'temperature_mired':None,'effects':[]},'state':{'on':False,'brightness':None,'rgb':None,'temperature_mired':None},'status':'ready','effect':None}
while True:
 h=sys.stdin.buffer.read(4)
 if len(h)!=4:break
 r=json.loads(sys.stdin.buffer.read(struct.unpack('<I',h)[0]));m=r['method'];v=None;err=None
 which=mode.read_text() if mode.exists() else 'good'
 if m=='init':v={'api':2,'tools':[]}
 elif m=='home.snapshot':
  if which=='snapshot-error':err='synthetic snapshot RPC failure'
  else:v={'locked':False,'devices':[card]}
 elif m=='home.telemetry.capabilities':
  if which=='telemetry-caps-error':err='synthetic capability RPC failure'
  else:v={'devices':['lamp-1']}
 elif m=='home.observations':
  if which=='observations-error':err='synthetic observation RPC failure'
  else:v={'devices':[{'id':'lamp-1','age_seconds':42}]}
 elif m=='home.telemetry':
  if which=='telemetry-error':err='synthetic telemetry RPC failure'
  else:v={'id':'lamp-1','status':'ready','readings':[{'metric':'voltage','unit':'V','value':'230.125'}]}
 elif m=='home.control':
  with open('writes','a') as f:f.write('one\n')
  if which=='control-error':err='synthetic control RPC failure'
  else:card['state']['on']=True;v={'device':card,'confirmed':True}
 b=json.dumps({'id':r['id'],'error':err} if err else {'id':r['id'],'result':v}).encode()
 sys.stdout.buffer.write(struct.pack('<I',len(b))+b);sys.stdout.buffer.flush()
 if m=='shutdown':break
"#).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        let manifest = Manifest {
            id: "home-ring-test".into(), name: "Synthetic ring fixture".into(), version: "0.1.0".into(),
            kind: "rust".into(), api: 2, arch: arch().into(), main: "fixture".into(), category: "home".into(),
            provides: vec!["home".into(),"home-telemetry".into(),"home-observations".into()], permissions: vec!["home".into(),"home-telemetry".into(),"home-observations".into(), PERMISSION.into()], ..Default::default()
        };
        let process = Process::start(&manifest, &dir, Arc::downgrade(&host), Value::Null, Map::new()).await.unwrap();
        {
            let mut g = host.inner.lock().unwrap();
            g.state.insert(manifest.id.clone(), PluginState::default());
            g.plugins.insert(manifest.id.clone(), Plugin { manifest, dir: dir.clone(), rt: Some(Runtime::Process(process.clone())), err: String::new() });
        }
        let (_, ring) = process.peer().unwrap();
        let other = Lifetime::new(true);
        assert!(ring.permitted);
        // Seed the exact logical lease bit set by a successful hardware frame.
        // No real LED/global hardware is needed; actual framed RPC errors must
        // consume this bit, and must never consume a different runtime's bit.
        let seed = |s: &Session| s.state.lock().unwrap().submitted = true;
        let held = |s: &Session| s.state.lock().unwrap().submitted;
        seed(&other.0);
        let mode = dir.join("data/mode");
        fs::write(&mode, "snapshot-error").unwrap();
        seed(&ring);
        let list = host.home_providers().await;
        assert!(list["providers"][0]["devices"].as_array().unwrap().is_empty());
        assert!(!held(&ring), "snapshot RPC error left its ring lease outstanding");
        assert!(held(&other.0));
        seed(&ring);
        assert!(host.home_control("home-ring-test", "lamp-1", jarvis_plugin_sdk::home::Command::Power { on: true }).await.is_err());
        assert!(!held(&ring), "preflight RPC error left its ring lease outstanding");
        assert!(!dir.join("data/writes").exists());
        fs::write(&mode, "control-error").unwrap();
        seed(&ring);
        assert!(host.home_control("home-ring-test", "lamp-1", jarvis_plugin_sdk::home::Command::Power { on: true }).await.is_err());
        assert!(!held(&ring), "control RPC error left its ring lease outstanding");
        assert_eq!(fs::read_to_string(dir.join("data/writes")).unwrap(), "one\n");
        assert!(held(&other.0));
        for mode_name in ["telemetry-caps-error","observations-error"] {
            fs::write(&mode,mode_name).unwrap();seed(&ring);
            let list=host.home_providers().await;
            assert_eq!(list["providers"][0]["devices"][0]["id"],"lamp-1");
            assert!(!held(&ring),"optional list RPC failure left pinned ring lease");assert!(held(&other.0));
        }
        for mode_name in ["telemetry-caps-error","telemetry-error"] {
            fs::write(&mode,mode_name).unwrap();seed(&ring);
            assert!(host.home_telemetry("home-ring-test","lamp-1").await.is_err());
            assert!(!held(&ring),"optional measurement RPC error left pinned ring lease");assert!(held(&other.0));
        }
        fs::write(&mode, "good").unwrap();
        seed(&ring);
        assert_eq!(host.home_providers().await["providers"][0]["devices"][0]["id"], "lamp-1");
        assert!(held(&ring), "successful snapshot must not release its ring lease");
        assert!(host.home_telemetry("home-ring-test","lamp-1").await.is_ok());
        assert!(held(&ring),"successful telemetry must not release ring lease");
        assert!(host.home_control("home-ring-test", "lamp-1", jarvis_plugin_sdk::home::Command::Power { on: true }).await.unwrap().confirmed);
        assert!(held(&ring), "successful control must not release its ring lease");
        assert!(held(&other.0));
        process.stop().await;
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_bad_frames_and_revokes_runtime_identity() {
        let life = Lifetime::new(true);
        let stale = life.0.clone();
        let fresh = Lifetime::new(true);
        assert_ne!(stale.owner, fresh.0.owner);
        for bad in [
            json!({"zones":[[0,0,0],[0,0,0]],"ttl_ms":100}),
            json!({"zones":[[0,0,0],[0,0,0],[0,0,256]],"ttl_ms":100}),
            json!({"zones":[[0,0,0],[0,0,0],[0,-1,0]],"ttl_ms":100}),
            json!({"zones":[[0,0,0],[0,0,0],[0,0.5,0]],"ttl_ms":100}),
            json!({"zones":[[0,0,0],[0,0,0],[0,0,0]],"ttl_ms":49}),
            json!({"zones":[[0,0,0],[0,0,0],[0,0,0]],"ttl_ms":2001}),
            json!({"zones":[[0,0,0],[0,0,0],[0,0,0]],"ttl_ms":100,"owner":1}),
        ] {
            assert!(
                stale
                    .call("led.rgb.set", bad)
                    .unwrap_err()
                    .starts_with("invalid_rgb")
            );
        }
        drop(life);
        assert_eq!(
            stale.call("led.rgb.capabilities", Value::Null),
            Err("plugin_stopped".into())
        );
        assert!(fresh.0.call("led.rgb.capabilities", Value::Null).is_ok());
    }
}
