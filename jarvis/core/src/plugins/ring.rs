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
