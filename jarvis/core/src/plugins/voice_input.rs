//! Один незавершённый ввод на соединение RPC v2. Текст до submit не храним.
use super::{Host, Manifest};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(20);

pub(super) fn declared(m: &Manifest) -> bool {
    m.kind == "rust" && m.api == 2 && m.provides("voice_input") && m.provides("stt")
        && ["dialog", "dialog.listen", "voice_input"].iter()
            .all(|right| m.permissions.iter().any(|p| p == right))
}

struct Ticket {
    id: String,
    profile: String,
    until: Instant,
}

#[derive(Default)]
pub(super) struct Port(Mutex<Option<Ticket>>);

impl Port {
    pub(super) fn call(&self, host: &Host, m: &Manifest, method: &str, params: Value) -> Result<Value, String> {
        if !declared(m) { return Err("permission_denied".into()); }
        let fields = params.as_object().ok_or("invalid_params")?;
        if method == "voice_input.open" {
            if !fields.is_empty() { return Err("invalid_params".into()); }
            let profile = (host.hooks.voice_profile)(&m.id).ok_or("unavailable")?;
            let mut slot = self.0.lock().unwrap();
            let now = Instant::now();
            if slot.as_ref().is_some_and(|t| t.until > now) { return Err("busy".into()); }
            let id = crate::settings::rand_hex(16);
            let reply = json!({"ticket":id,"ttl_ms":TTL.as_millis()});
            *slot = Some(Ticket { id, profile, until: now + TTL });
            return Ok(reply);
        }
        let text = match method {
            "voice_input.cancel" if fields.len() == 1 => None,
            "voice_input.submit" if fields.len() == 2 => Some(params["text"].as_str()
                .map(str::trim).filter(|s| !s.is_empty() && s.len() <= 8192 && !s.contains('\0'))
                .ok_or("invalid_text")?),
            _ => return Err("invalid_params".into()),
        };
        let id = params["ticket"].as_str().ok_or("invalid_ticket")?;
        // Даже если ответ RPC потерялся, второй submit не запустит ещё один диалог.
        let ticket = self.0.lock().unwrap().take_if(|t| t.id == id).ok_or("invalid_ticket")?;
        let Some(text) = text else { return Ok(Value::Null) };
        if ticket.until <= Instant::now() || (host.hooks.voice_profile)(&m.id).as_ref() != Some(&ticket.profile) {
            return Err("unavailable".into());
        }
        (host.hooks.voice_submit)(&m.id, &ticket.profile, text.to_owned()).map(Value::Bool)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn ticket_is_scoped_expiring_and_single_use() {
        let dir = std::env::temp_dir().join(crate::settings::rand_hex(8));
        let profile = Arc::new(Mutex::new(Some(String::from("main"))));
        let selected = profile.clone();
        let host = Host::new(dir.clone(), super::super::Hooks {
            voice_profile: Box::new(move |_| selected.lock().unwrap().clone()),
            voice_submit: Box::new(|_, _, _| panic!("unexpected submission")),
            ..Default::default()
        });
        let mut m = Manifest {
            id: "input-test".into(), api: 2, kind: "rust".into(),
            provides: vec!["voice_input".into(), "stt".into()],
            permissions: vec!["dialog".into(), "dialog.listen".into()],
            ..Default::default()
        };
        let port = Port::default();
        assert!(port.call(&host, &m, "voice_input.open", json!({})).is_err());
        m.permissions.push("voice_input".into());
        let open = || port.call(&host, &m, "voice_input.open", json!({}));
        let submit = |ticket: &Value| port.call(&host, &m, "voice_input.submit", json!({"ticket":ticket,"text":"one"}));
        let t = open().unwrap()["ticket"].clone();
        assert!(open().is_err());
        assert!(Port::default().call(&host, &m, "voice_input.submit", json!({"ticket":t,"text":"one"})).is_err());
        for text in [String::new(), " ".into(), "a".repeat(8193)] {
            assert!(port.call(&host, &m, "voice_input.submit", json!({"ticket":t,"text":text})).is_err());
        }
        assert!(port.call(&host, &m, "voice_input.submit", json!({"ticket":t,"text":"one","profile":"other"})).is_err());
        port.call(&host, &m, "voice_input.cancel", json!({"ticket":t})).unwrap();
        assert!(submit(&t).is_err());
        let t = open().unwrap()["ticket"].clone();
        port.0.lock().unwrap().as_mut().unwrap().until = Instant::now();
        assert!(submit(&t).is_err());
        let t = open().unwrap()["ticket"].clone();
        *profile.lock().unwrap() = Some("other".into());
        assert!(submit(&t).is_err());
        *profile.lock().unwrap() = None;
        assert!(open().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
