//! Only enabled, explicitly declared API2 process providers are callable.
use super::{Host, Manifest, Runtime};
use jarvis_plugin_sdk::home::{
    self, Command, Control, Observations, Snapshot, Telemetry, TelemetryCapabilities,
};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) fn declared(m: &Manifest) -> bool {
    m.kind == "rust"
        && m.api == 2
        && m.provides("home")
        && m.permissions.iter().any(|p| p == "home")
}
fn telemetry_declared(m: &Manifest) -> bool {
    declared(m)
        && m.provides("home-telemetry")
        && m.permissions.iter().any(|p| p == "home-telemetry")
}
fn observations_declared(m: &Manifest) -> bool {
    declared(m)
        && m.provides("home-observations")
        && m.permissions.iter().any(|p| p == "home-observations")
}
pub(super) fn validate_manifest(m: &Manifest) -> Result<(), String> {
    let provides = m.provides("home");
    let permission = m.permissions.iter().any(|p| p == "home");
    if (provides || permission) && !declared(m) {
        return Err("Провайдер дома требует Rust API 2, provides и permissions home.".into());
    }
    if (m.provides("home-telemetry") || m.permissions.iter().any(|p| p == "home-telemetry"))
        && !telemetry_declared(m)
    {
        return Err("Измерения дома требуют заявленных home и home-telemetry API 2.".into());
    }
    if (m.provides("home-observations") || m.permissions.iter().any(|p| p == "home-observations"))
        && !observations_declared(m)
    {
        return Err("Время наблюдения дома требует home и home-observations API 2.".into());
    }
    Ok(())
}
const SNAPSHOT_DEADLINE: Duration = Duration::from_secs(2);
const CONTROL_DEADLINE: Duration = Duration::from_secs(15);
// Match Process::request's failure cleanup without selecting a new supervised
// runtime. The exact peer and its ring session stay pinned across the preflight.
async fn snapshot(
    p: &jarvis_plugin_sdk::process::rpc::Peer,
    ring: &super::ring::Session,
) -> Result<Snapshot, String> {
    let raw = p
        .call("home.snapshot", json!({}), SNAPSHOT_DEADLINE)
        .await
        .map_err(|_| {
            ring.release();
            "Провайдер дома недоступен."
        })?;
    // Require exact typed storage shape, reject unknown fields or invalid content.
    let snap: Snapshot =
        serde_json::from_value(raw).map_err(|_| "Некорректный ответ провайдера дома.")?;
    if !snap.valid() {
        return Err("Некорректный ответ провайдера дома.".into());
    }
    Ok(snap)
}
async fn telemetry_caps(
    p: &jarvis_plugin_sdk::process::rpc::Peer,
    ring: &super::ring::Session,
) -> Result<TelemetryCapabilities, String> {
    let raw = p
        .call("home.telemetry.capabilities", json!({}), SNAPSHOT_DEADLINE)
        .await
        .map_err(|_| {
            ring.release();
            "Измерения недоступны."
        })?;
    let caps: TelemetryCapabilities =
        serde_json::from_value(raw).map_err(|_| "Некорректный список измерений.")?;
    if !caps.valid() {
        return Err("Некорректный список измерений.".into());
    }
    Ok(caps)
}
async fn observations(
    p: &jarvis_plugin_sdk::process::rpc::Peer,
    ring: &super::ring::Session,
) -> Result<Observations, String> {
    let raw = p
        .call("home.observations", json!({}), SNAPSHOT_DEADLINE)
        .await
        .map_err(|_| {
            ring.release();
            "Время наблюдения недоступно."
        })?;
    let data: Observations =
        serde_json::from_value(raw).map_err(|_| "Некорректное время наблюдения.")?;
    if !data.valid() {
        return Err("Некорректное время наблюдения.".into());
    }
    Ok(data)
}
impl Host {
    pub async fn home_providers(&self) -> Value {
        let providers = {
            let g = self.inner.lock().unwrap();
            g.plugins
                .iter()
                .filter(|(id, p)| {
                    declared(&p.manifest)
                        && g.state.get(*id).is_some_and(|s| s.enabled)
                        && home::label(&p.manifest.name)
                })
                .map(|(id, p)| {
                    (
                        id.clone(),
                        p.manifest.name.clone(),
                        telemetry_declared(&p.manifest),
                        observations_declared(&p.manifest),
                        match &p.rt {
                            Some(Runtime::Process(r)) => Some(r.clone()),
                            _ => None,
                        },
                    )
                })
                .collect::<Vec<_>>()
        };
        if providers.len() > home::MAX_PROVIDERS {
            return json!({"providers":[],"error":"Слишком много провайдеров дома."});
        }
        let results = futures_util::future::join_all(providers.into_iter().map(|(id,name,metering,observed,p)| async move {
            let Some((peer,ring))=p.and_then(|p|p.peer()) else {return json!({"id":id,"name":name,"locked":false,"devices":[],"error":"Провайдер дома недоступен."});};
            match snapshot(&peer,&ring).await {
                Ok(s)=>{
                    let mut out=json!({"id":id,"name":name,"locked":s.locked,"devices":s.devices,"error":s.error});
                    // Both optional cache-only RPCs use the same pinned peer,
                    // in parallel so opt-in metadata adds at most one short deadline.
                    let (meter,obs)=tokio::join!(
                        async {if metering&&!s.locked{telemetry_caps(&peer,&ring).await.ok()}else{None}},
                        async {if observed&&!s.locked{observations(&peer,&ring).await.ok()}else{None}}
                    );
                    if metering&&!s.locked {
                        let devices=meter.map(|caps|caps.devices.into_iter().filter(|key|s.devices.iter().any(|d|d.id==*key)).collect::<Vec<_>>()).unwrap_or_default();
                        out["telemetry_devices"]=json!(devices);
                    }
                    if let Some(obs)=obs {
                        // Never invent an observation and never return a foreign ID.
                        let devices=obs.devices.into_iter().filter(|o|s.devices.iter().any(|d|d.id==o.id)).collect::<Vec<_>>();
                        out["observations"]=json!(devices);
                    }
                    out
                }
                Err(_)=>json!({"id":id,"name":name,"locked":false,"devices":[],"error":"Провайдер дома недоступен."}),
            }
        })).await;
        json!({"providers":results})
    }
    pub async fn home_telemetry(&self, provider: &str, key: &str) -> Result<Telemetry, String> {
        if !home::id(provider) || !home::id(key) {
            return Err("Некорректный идентификатор устройства.".into());
        }
        let runtime = {
            let g = self.inner.lock().unwrap();
            let p = g.plugins.get(provider).ok_or("Провайдер дома не найден.")?;
            if !telemetry_declared(&p.manifest) || !g.state.get(provider).is_some_and(|s| s.enabled)
            {
                return Err("Измерения провайдера не объявлены или выключены.".into());
            }
            match &p.rt {
                Some(Runtime::Process(r)) => r.clone(),
                _ => return Err("Провайдер дома недоступен.".into()),
            }
        };
        let (peer, ring) = runtime.peer().ok_or("Провайдер дома недоступен.")?;
        // Cache-only capability check, no snapshot refresh that could start
        // a competing radio scan. Same pinned peer for discovery and read.
        if !telemetry_caps(&peer, &ring)
            .await?
            .devices
            .iter()
            .any(|d| d == key)
        {
            return Err("Измерения не объявлены устройством.".into());
        }
        {
            let g = self.inner.lock().unwrap();
            if !g.plugins.get(provider).is_some_and(|p|telemetry_declared(&p.manifest)&&g.state.get(provider).is_some_and(|s|s.enabled)&&matches!(&p.rt,Some(Runtime::Process(r)) if std::sync::Arc::ptr_eq(r,&runtime))){return Err("Провайдер дома изменился.".into());}
        }
        if !peer.running() {
            return Err("Провайдер дома перезапустился.".into());
        }
        let raw = peer
            .call("home.telemetry", json!({"id":key}), CONTROL_DEADLINE)
            .await
            .map_err(|_| {
                ring.release();
                "Измерения недоступны. Повторите позже."
            })?;
        let telemetry: Telemetry =
            serde_json::from_value(raw).map_err(|_| "Некорректный ответ измерений.")?;
        if !telemetry.valid_for(key) {
            return Err("Некорректный ответ измерений.".into());
        }
        Ok(telemetry)
    }
    pub async fn home_control(
        &self,
        provider: &str,
        key: &str,
        cmd: Command,
    ) -> Result<Control, String> {
        if !home::id(provider) || !home::id(key) {
            return Err("Некорректный идентификатор устройства.".into());
        }
        let runtime = {
            let g = self.inner.lock().unwrap();
            let p = g.plugins.get(provider).ok_or("Провайдер дома не найден.")?;
            if !declared(&p.manifest) || !g.state.get(provider).is_some_and(|s| s.enabled) {
                return Err("Провайдер дома выключен или не объявлен.".into());
            }
            match &p.rt {
                Some(Runtime::Process(r)) => r.clone(),
                _ => return Err("Провайдер дома недоступен.".into()),
            }
        };
        let (peer, ring) = runtime.peer().ok_or("Провайдер дома недоступен.")?;
        let s = snapshot(&peer, &ring).await?;
        if s.locked {
            return Err("Сначала разблокируйте провайдер дома.".into());
        }
        let target = s
            .devices
            .iter()
            .find(|d| d.id == key)
            .ok_or("Устройство не найдено.")?;
        if !target.permits(&cmd) {
            return Err("Команда не поддерживается устройством.".into());
        }
        // Reconfirm provider is still same enabled runtime after snapshot; don't send to stale replaced process.
        {
            let g = self.inner.lock().unwrap();
            let current = g.plugins.get(provider).filter(|p| {
                declared(&p.manifest) && g.state.get(provider).is_some_and(|s| s.enabled)
            });
            if !current.is_some_and(
                |p| matches!(&p.rt,Some(Runtime::Process(r)) if std::sync::Arc::ptr_eq(r,&runtime)),
            ) {
                return Err("Провайдер дома изменился.".into());
            }
        }
        // The same API2 Peer is pinned across the preflight and write; a supervised restart cannot redirect it.
        if !peer.running() {
            return Err("Провайдер дома перезапустился.".into());
        }
        let raw = peer
            .call(
                "home.control",
                json!({"id":key,"command":cmd}),
                CONTROL_DEADLINE,
            )
            .await
            .map_err(|_| {
                ring.release();
                "Команда не подтверждена провайдером дома."
            })?;
        let result: Control =
            serde_json::from_value(raw).map_err(|_| "Некорректный ответ провайдера дома.")?;
        if !result.valid_for(key, &cmd) {
            return Err("Команда не подтверждена провайдером дома.".into());
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{Hooks, Plugin, PluginState, arch};
    use serde_json::Map;
    #[test]
    fn opt_in_pair_requires_api2_rust() {
        let mut m = Manifest {
            kind: "rust".into(),
            api: 2,
            provides: vec!["home".into()],
            permissions: vec!["home".into()],
            ..Default::default()
        };
        assert!(validate_manifest(&m).is_ok());
        m.api = 1;
        assert!(validate_manifest(&m).is_err());
        m.api = 2;
        m.permissions.clear();
        assert!(validate_manifest(&m).is_err());
        m.provides.clear();
        assert!(validate_manifest(&m).is_ok());
        m.permissions.push("home".into());
        assert!(validate_manifest(&m).is_err());
    }
    #[tokio::test]
    #[cfg(unix)]
    async fn actual_process_provider_dispatch_rejects_bad_target_and_disabled() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir =
            std::env::temp_dir().join(format!("home-provider-{}", crate::settings::rand_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("fixture");
        // Test-only private process speaks actual framed API2. File marker proves only accepted command dispatch.
        fs::write(&exe,r#"#!/usr/bin/python3
import sys,json,struct,pathlib
card={"id":"lamp-1","name":"Synthetic light","kind":"light","capabilities":{"power":True,"brightness":True,"rgb":False,"temperature_mired":None,"effects":[]},"state":{"on":False,"brightness":None,"rgb":None,"temperature_mired":None},"status":"ready","effect":None}
while True:
 h=sys.stdin.buffer.read(4)
 if len(h)!=4:break
 r=json.loads(sys.stdin.buffer.read(struct.unpack("<I",h)[0]))
 m=r["method"]
 if m=="init":v={"api":2,"tools":[]}
 elif m=="home.snapshot":v={"locked":False,"devices":[card]}
 elif m=="home.telemetry.capabilities":v={"devices":["lamp-1"]}
 elif m=="home.observations":v={"devices":[{"id":"lamp-1","age_seconds":42},{"id":"not-in-snapshot","age_seconds":1}]}
 elif m=="home.telemetry":
  assert r["params"]=={"id":"lamp-1"}
  pathlib.Path("meter_reads").write_text("one")
  v={"id":"lamp-1","status":"ready","readings":[{"metric":"voltage","unit":"V","value":"230.125"}]}
 elif m=="home.control":
  p=r["params"];assert p["id"]=="lamp-1" and p["command"]["type"]=="power"
  pathlib.Path("writes").write_text("one")
  card["state"]["on"]=p["command"]["on"]
  v={"device":card,"confirmed":True}
 elif m=="shutdown":v=None
 else:v=None
 b=json.dumps({"id":r["id"],"result":v}).encode()
 sys.stdout.buffer.write(struct.pack("<I",len(b))+b);sys.stdout.buffer.flush()
 if m=="shutdown":break
"#).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        let manifest = Manifest {
            id: "home-test".into(),
            name: "Synthetic fixture".into(),
            version: "0.1.0".into(),
            kind: "rust".into(),
            api: 2,
            arch: arch().into(),
            main: "fixture".into(),
            category: "home".into(),
            provides: vec![
                "home".into(),
                "home-telemetry".into(),
                "home-observations".into(),
            ],
            permissions: vec![
                "home".into(),
                "home-telemetry".into(),
                "home-observations".into(),
            ],
            ..Default::default()
        };
        assert_eq!(manifest.validate(), Ok(()));
        assert!(
            super::super::access::declared(&manifest)
                .iter()
                .any(|entry| entry.id == "home" && entry.values.is_empty())
        );
        let p = super::super::process::Process::start(
            &manifest,
            &dir,
            std::sync::Arc::downgrade(&host),
            Value::Null,
            Map::new(),
        )
        .await
        .unwrap();
        {
            let mut g = host.inner.lock().unwrap();
            g.state.insert("home-test".into(), PluginState::default());
            g.plugins.insert(
                "home-test".into(),
                Plugin {
                    manifest,
                    dir: dir.clone(),
                    rt: Some(Runtime::Process(p.clone())),
                    err: String::new(),
                },
            );
        }
        let list = host.home_providers().await;
        assert_eq!(list["providers"][0]["devices"][0]["id"], "lamp-1");
        assert_eq!(list["providers"][0]["telemetry_devices"], json!(["lamp-1"]));
        assert_eq!(
            list["providers"][0]["observations"],
            json!([{"id":"lamp-1","age_seconds":42}])
        );
        assert!(!dir.join("data/meter_reads").exists() && !dir.join("meter_reads").exists());
        assert!(host.home_telemetry("home-test", "missing").await.is_err());
        assert!(!dir.join("data/meter_reads").exists() && !dir.join("meter_reads").exists());
        let t = host.home_telemetry("home-test", "lamp-1").await.unwrap();
        assert_eq!(t.readings[0].value.as_deref(), Some("230.125"));
        assert!(
            host.home_control("home-test", "missing", Command::Power { on: true })
                .await
                .is_err()
        );
        assert!(
            host.home_control(
                "home-test",
                "lamp-1",
                Command::Rgb {
                    hex: "#FF0000".into()
                }
            )
            .await
            .is_err()
        );
        assert!(!dir.join("data/writes").exists() && !dir.join("writes").exists());
        let result = host
            .home_control("home-test", "lamp-1", Command::Power { on: true })
            .await
            .unwrap();
        assert!(result.confirmed && result.device.state.on == Some(true));
        host.inner
            .lock()
            .unwrap()
            .state
            .get_mut("home-test")
            .unwrap()
            .enabled = false;
        assert!(
            host.home_control("home-test", "lamp-1", Command::Power { on: false })
                .await
                .is_err()
        );
        assert!(host.home_telemetry("home-test", "lamp-1").await.is_err());
        assert_eq!(host.home_providers().await["providers"], json!([]));
        p.stop().await;
        fs::remove_dir_all(dir).unwrap();
    }
    #[tokio::test]
    #[cfg(unix)]
    async fn pinned_peer_does_not_redirect_after_supervised_restart() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir =
            std::env::temp_dir().join(format!("home-restart-{}", crate::settings::rand_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("fixture");
        fs::write(&exe,r#"#!/usr/bin/python3
import sys,json,struct,pathlib
generation=pathlib.Path("generation")
old=generation.exists()
generation.write_text("second" if old else "first")
card={"id":"lamp-1","name":"Synthetic light","kind":"light","capabilities":{"power":True,"brightness":False,"rgb":False,"temperature_mired":None,"effects":[]},"state":{"on":False,"brightness":None,"rgb":None,"temperature_mired":None},"status":"ready","effect":None}
while True:
 h=sys.stdin.buffer.read(4)
 if len(h)!=4:break
 r=json.loads(sys.stdin.buffer.read(struct.unpack("<I",h)[0]));m=r["method"]
 if m=="init":v={"api":2,"tools":[]}
 elif m=="home.snapshot":v={"locked":False,"devices":[card]}
 elif m=="home.control":
  pathlib.Path("writes").write_text("one")
  card["state"]["on"]=True;v={"device":card,"confirmed":True}
 else:v=None
 b=json.dumps({"id":r["id"],"result":v}).encode()
 sys.stdout.buffer.write(struct.pack("<I",len(b))+b);sys.stdout.buffer.flush()
 if m=="shutdown" or (m=="home.snapshot" and not old):break
"#).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        let manifest = Manifest {
            id: "home-test".into(),
            name: "Synthetic fixture".into(),
            version: "0.1.0".into(),
            kind: "rust".into(),
            api: 2,
            arch: arch().into(),
            main: "fixture".into(),
            category: "home".into(),
            provides: vec!["home".into()],
            permissions: vec!["home".into()],
            ..Default::default()
        };
        let process = super::super::process::Process::start(
            &manifest,
            &dir,
            std::sync::Arc::downgrade(&host),
            Value::Null,
            Map::new(),
        )
        .await
        .unwrap();
        {
            let mut g = host.inner.lock().unwrap();
            g.state.insert("home-test".into(), PluginState::default());
            g.plugins.insert(
                "home-test".into(),
                Plugin {
                    manifest,
                    dir: dir.clone(),
                    rt: Some(Runtime::Process(process.clone())),
                    err: String::new(),
                },
            );
        }
        let (pinned, ring) = process.peer().unwrap();
        assert!(snapshot(&pinned, &ring).await.is_ok());
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if process.running()
                    && fs::read_to_string(dir.join("data/generation"))
                        .ok()
                        .as_deref()
                        == Some("second")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            pinned
                .call(
                    "home.control",
                    json!({"id":"lamp-1","command":{"type":"power","on":true}}),
                    Duration::from_secs(1)
                )
                .await
                .is_err()
        );
        assert!(!dir.join("data/writes").exists());
        assert!(
            host.home_control("home-test", "lamp-1", Command::Power { on: true })
                .await
                .unwrap()
                .confirmed
        );
        assert!(dir.join("data/writes").exists());
        process.stop().await;
        fs::remove_dir_all(dir).unwrap();
    }
}
