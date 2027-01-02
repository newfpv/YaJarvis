//! Системные события Rust API 2. Список получателей фиксируется без ожидания RPC.
use super::{Host, Manifest, Runtime};
use crate::speakervol::plugin::{Request, State};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::{Mutex, watch};

const VOLUME: &str = "system.volume";

#[derive(Clone, Debug)]
struct Source {
    plugin: String,
    tag: String,
    observed_seq: u64,
}

#[derive(Clone, Debug)]
struct Change {
    percent: i64,
    muted: bool,
    source: Option<Source>,
    seq: u64,
}

impl Change {
    fn payload(&self, receiver: &str) -> Value {
        // Плагин не может подписать сообщение для соседей чужим именем.
        let origin = match &self.source {
            Some(source) if source.plugin == receiver => source.tag.as_str(),
            Some(source) => source.plugin.as_str(),
            None => "system",
        };
        json!({"percent":self.percent, "muted":self.muted, "origin":origin, "seq":self.seq})
    }
}

pub(super) struct System {
    volume: watch::Sender<Option<Change>>,
    volume_call: Arc<Mutex<()>>,
}

impl Default for System {
    fn default() -> Self {
        Self {
            volume: watch::channel(None).0,
            volume_call: Default::default(),
        }
    }
}

impl System {
    fn sequence(&self) -> u64 {
        self.volume.borrow().as_ref().map_or(0, |event| event.seq)
    }

    fn record(&self, percent: i64, muted: bool, source: Option<Source>) -> bool {
        let mut current = true;
        self.volume.send_if_modified(|last| {
            if last
                .as_ref()
                .is_some_and(|v| (v.percent, v.muted) == (percent, muted))
            {
                return false;
            }
            let prev = last.as_ref().map_or(0, |v| v.seq);
            // Подтверждение Алисы могло прийти после ручного изменения.
            if source.as_ref().is_some_and(|s| s.observed_seq != prev) {
                current = false;
                return false;
            }
            let seq = prev.wrapping_add(1);
            *last = Some(Change {
                percent,
                muted,
                source,
                seq,
            });
            true
        });
        current
    }
}

fn subscribed(m: &Manifest, target: Option<&str>, permissions: &[&str]) -> bool {
    m.kind == "rust"
        && m.api == 2
        && target.is_none_or(|id| id == m.id)
        && m.permissions
            .iter()
            .any(|right| permissions.contains(&right.as_str()))
}

fn parse(method: &str, params: &Value) -> Result<Request, String> {
    match method {
        "system.volume.get" => Ok(Request::Get),
        "system.volume.set" => {
            let percent = params["percent"]
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or("Нужно число percent от 0 до 100")?;
            Ok(Request::Set(percent.round().clamp(0.0, 100.0) as i64))
        }
        "system.volume.mute" => params["muted"]
            .as_bool()
            .map(Request::Mute)
            .ok_or_else(|| "Нужно логическое поле muted".into()),
        _ => Err("Неизвестная команда громкости".into()),
    }
}

fn origin(id: &str, params: &Value) -> Result<String, String> {
    let tag = match &params["origin"] {
        Value::Null => id,
        Value::String(tag) if !tag.chars().any(char::is_control) => tag.trim(),
        _ => return Err("Некорректная метка origin".into()),
    };
    if tag.is_empty() || tag.chars().count() > 64 {
        return Err("Длина origin от 1 до 64 символов".into());
    }
    Ok(tag.to_owned())
}

impl Host {
    pub(super) fn push_event(
        &self,
        target: Option<&str>,
        method: &'static str,
        permissions: &[&str],
        payload: impl Fn(&str) -> Value,
    ) {
        let processes: Vec<_> = {
            let g = self.inner.lock().unwrap();
            g.plugins
                .iter()
                .filter_map(|(id, p)| {
                    let process = p.rt.as_ref()?;
                    match process {
                        Runtime::Process(_) => {}
                        Runtime::Official(rt) if rt.is_api2()
                            && g.state.get(id).is_some_and(|s| s.official) => {}
                        _ => return None,
                    }
                    if !subscribed(&p.manifest, target, permissions)
                        || !process.running()
                        || g.state.get(id).is_some_and(|s| !s.enabled || s.removed)
                    {
                        return None;
                    }
                    Some((id.clone(), process.clone()))
                })
                .collect()
        };
        for (id, process) in processes {
            process.push_event(method, payload(&id));
        }
    }

    pub(crate) fn publish_net_changed(&self, info: Value) {
        self.push_event(None, "net.changed", &["network", "system.mdns"], |_| info.clone());
    }

    pub(crate) fn start_volume_events(self: &Arc<Self>) {
        // Уведомления приходят и из потоков без Tokio. Под блокировкой
        // микшера сохраняем только последнее значение, без обхода плагинов.
        self.forward_volume_events();
        let listener = Arc::downgrade(self);
        crate::speakervol::plugin::set_listener(move |percent, muted| {
            if let Some(host) = listener.upgrade() {
                host.system.record(percent, muted, None);
            }
        });
    }

    pub(super) fn forward_volume_events(self: &Arc<Self>) {
        let mut rx = self.system.volume.subscribe();
        let host = Arc::downgrade(self);
        tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                let Some(host) = host.upgrade() else { break };
                let change = rx.borrow_and_update().clone();
                if let Some(change) = change {
                    host.push_event(None, "volume.changed", &[VOLUME], |id| change.payload(id));
                }
            }
        });
    }

    pub(super) async fn system_volume(
        &self,
        id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let request = parse(method, &params)?;
        let source = if request == Request::Get {
            None
        } else {
            Some(Source {
                plugin: id.to_owned(),
                tag: origin(id, &params)?,
                observed_seq: self.system.sequence(),
            })
        };
        // Не ставим команды в очередь за микшером. Запоздалое изменение
        // могло бы отменить более поздний поворот колёсика на колонке.
        let permit = self
            .system
            .volume_call
            .clone()
            .try_lock_owned()
            .map_err(|_| "Громкость занята")?;
        let host = self
            .self_weak
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("Ядро остановлено")?;
        let state = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if source
                .as_ref()
                .is_some_and(|s| s.observed_seq != host.system.sequence())
            {
                return Err("Громкость уже изменилась".into());
            }
            let state = (host.hooks.system_volume)(request)?;
            if state.changed && source.is_some() {
                if !host.system.record(state.percent, state.muted, source) {
                    return Err("Громкость уже изменилась".into());
                }
                if matches!(request, Request::Set(_)) {
                    (host.hooks.share_volume)(state.percent);
                }
            }
            Ok::<State, String>(state)
        })
        .await
        .map_err(|_| "Не удалось выполнить команду громкости")??;
        Ok(match request {
            Request::Get => {
                json!({"percent":state.percent, "muted":state.muted, "ducked":state.ducked})
            }
            Request::Set(_) => json!({"percent":state.percent}),
            Request::Mute(_) => json!({"muted":state.muted}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::Hooks;

    fn manifest() -> Manifest {
        Manifest {
            id: "cast".into(),
            kind: "rust".into(),
            api: 2,
            permissions: vec![VOLUME.into()],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn net_status_and_events_require_the_same_permissions() {
        let dir = std::env::temp_dir().join(format!("mdns-status-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), Hooks {
            mdns: Some(crate::mdns::MdnsResponder::new(store)),
            ..Hooks::default()
        });
        for (kind, api, right, allowed) in [
            ("rust", 2, "network", true), ("rust", 2, "system.mdns", true),
            ("rust", 1, "network", false), ("lua", 2, "system.mdns", false),
            ("rust", 2, "system.volume", false),
        ] {
            let m = Manifest {kind: kind.into(), api, permissions: vec![right.into()], ..manifest()};
            assert_eq!(subscribed(&m, None, &["network", "system.mdns"]), allowed);
            assert_eq!(host.plugin_rpc(&m, "net.status", Value::Null).await.is_ok(), allowed);
            // Без живого процесса право само по себе не даёт опубликовать сервис.
            assert!(host.plugin_rpc(&m, "mdns.advertise", Value::Null).await.is_err());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn only_rust_api_two_with_volume_access_can_read_write_and_subscribe() {
        let host = Host::new(
            std::env::temp_dir(),
            Hooks {
                system_volume: Box::new(|_| panic!("unexpected mixer access")),
                ..Default::default()
            },
        );
        let allowed = manifest();
        assert!(subscribed(&allowed, None, &[VOLUME]));
        assert!(subscribed(&allowed, Some("cast"), &["other", VOLUME]));
        assert!(!subscribed(&allowed, Some("other"), &[VOLUME]));
        assert!(!subscribed(&allowed, None, &[]));
        for denied in [
            Manifest {
                api: 1,
                ..manifest()
            },
            Manifest {
                kind: "lua".into(),
                ..manifest()
            },
            Manifest {
                permissions: vec!["speaker.volume".into(), "system.source".into()],
                ..manifest()
            },
        ] {
            assert!(!subscribed(&denied, None, &[VOLUME]));
            for op in [
                "system.volume.get",
                "system.volume.set",
                "system.volume.mute",
            ] {
                let error = host
                    .plugin_rpc(&denied, op, json!({"percent":60,"muted":false}))
                    .await
                    .unwrap_err();
                assert!(error.contains("недоступен плагину"));
            }
        }
    }

    #[tokio::test]
    async fn manual_change_wins_over_a_delayed_plugin_reply() {
        let owner = Arc::new(std::sync::OnceLock::<std::sync::Weak<Host>>::new());
        let hook = owner.clone();
        let host = Host::new(
            std::env::temp_dir(),
            Hooks {
                share_volume: Box::new(|_| panic!("stale level reached other speakers")),
                system_volume: Box::new(move |_| {
                    let host = hook.get().unwrap().upgrade().unwrap();
                    host.system.record(10, true, None);
                    Ok(State {
                        percent: 60,
                        muted: false,
                        ducked: false,
                        changed: true,
                    })
                }),
                ..Default::default()
            },
        );
        owner.set(Arc::downgrade(&host)).unwrap();
        let result = host
            .plugin_rpc(&manifest(), "system.volume.set", json!({"percent":60}))
            .await;
        assert_eq!(result.unwrap_err(), "Громкость уже изменилась");
        let last = host.system.volume.borrow();
        assert_eq!(
            last.as_ref().unwrap().payload("cast"),
            json!({"percent":10,"muted":true,"origin":"system","seq":1})
        );
    }

    #[tokio::test]
    async fn applied_levels_sequence_mute_and_private_origin() {
        let state = std::sync::Mutex::new(State {
            percent: 40,
            muted: false,
            ducked: false,
            changed: false,
        });
        let host = Host::new(
            std::env::temp_dir(),
            Hooks {
                system_volume: Box::new(move |op| {
                    let mut s = state.lock().unwrap();
                    let before = *s;
                    match op {
                        Request::Get => {}
                        Request::Set(75) => return Err("busy".into()),
                        Request::Set(p) => s.percent = (p + 2) / 5 * 5,
                        Request::Mute(m) => s.muted = m,
                    }
                    s.changed = (s.percent, s.muted) != (before.percent, before.muted);
                    Ok(*s)
                }),
                ..Default::default()
            },
        );
        let plugin = manifest();
        let get = || host.plugin_rpc(&plugin, "system.volume.get", Value::Null);
        let set = |p| host.plugin_rpc(&plugin, "system.volume.set", p);
        let mute = |p| host.plugin_rpc(&plugin, "system.volume.mute", p);
        assert_eq!(
            get().await.unwrap(),
            json!({"percent":40,"muted":false,"ducked":false})
        );
        for p in [
            json!({}),
            json!({"percent":"50"}),
            json!({"percent":null}),
            json!({"percent":50,"origin":" "}),
            json!({"percent":10,"origin":"bad\nline"}),
            json!({"percent":10,"origin":"a".repeat(65)}),
        ] {
            assert!(set(p).await.is_err());
        }
        assert!(mute(json!({"muted":1})).await.is_err());
        assert!(set(json!({"percent":75})).await.is_err());
        let lock = host.system.volume_call.lock().await;
        assert!(set(json!({"percent":90})).await.is_err());
        drop(lock);
        assert!(host.system.volume.borrow().is_none());
        let latest = || host.system.volume.borrow().clone().unwrap();
        assert_eq!(
            set(json!({"percent":32.6,"origin":"remote"}))
                .await
                .unwrap(),
            json!({"percent":35})
        );
        assert_eq!(
            latest().payload("cast"),
            json!({"percent":35,"muted":false,"seq":1,"origin":"remote"})
        );
        assert_eq!(latest().payload("other")["origin"], "cast");
        assert_eq!(
            set(json!({"percent":36})).await.unwrap(),
            json!({"percent":35})
        );
        host.system.record(35, false, None);
        assert_eq!(latest().seq, 1);
        assert_eq!(
            mute(json!({"muted":true})).await.unwrap(),
            json!({"muted":true})
        );
        assert_eq!(
            latest().payload("cast"),
            json!({"percent":35,"muted":true,"seq":2,"origin":"cast"})
        );
        assert_eq!(
            set(json!({"percent":150})).await.unwrap(),
            json!({"percent":100})
        );
        assert_eq!(
            set(json!({"percent":-5})).await.unwrap(),
            json!({"percent":0})
        );
        assert_eq!(
            get().await.unwrap(),
            json!({"percent":0,"muted":true,"ducked":false})
        );
        assert_eq!(latest().seq, 4);
        host.system.record(25, false, None);
        assert_eq!(latest().payload("cast")["origin"], "system");
        assert_eq!(latest().seq, 5);
    }
}
