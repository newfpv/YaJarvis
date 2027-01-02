use super::{Host, Manifest, process::Group};
use jarvis_plugin_sdk::process::rpc::{PROTOCOL, Peer};
use serde_json::{Map, Value, json};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{process::Command, sync::watch};

pub struct Official {
    peer: Peer,
    exited: watch::Receiver<bool>,
    has_settings: bool,
    api: i64,
    runtime: tokio::runtime::Handle,
    pub(super) runtime_id: u64,
    system_events: Arc<tokio::sync::Semaphore>,
}

impl Official {
    pub async fn start(
        manifest: Manifest,
        dir: &Path,
        host: Weak<Host>,
        settings: Map<String, Value>,
    ) -> Result<Arc<Self>, String> {
        let has_settings = !manifest.settings.is_empty();
        let exe = dir.join(&manifest.main);
        if !exe.symlink_metadata().is_ok_and(|entry| entry.is_file()) {
            return Err("Бинарник плагина отсутствует".into());
        }
        let exe = exe.canonicalize().map_err(|error| error.to_string())?;
        let data = dir.join("data");
        let core = host.upgrade().ok_or("Ядро завершилось")?;
        if !super::modules::built_in(&manifest.id) || !core.official(&manifest.id) {
            return Err("Требуется официальный плагин".into());
        }
        let core_data = core
            .data_dir
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let mut info = (core.hooks.info)();
        if manifest.api == 2 && let Some(fields) = info.as_object_mut() {
            fields.insert("dialog_capture_allowed".into(), json!(core.dialog_capture_allowed(&manifest.id)));
        }
        drop(core);
        tokio::fs::create_dir_all(&data)
            .await
            .map_err(|error| error.to_string())?;
        let (mut child, mut group) = Group::spawn(
            Command::new(exe)
                .current_dir(data)
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .kill_on_drop(true),
        )
        .map_err(|error| format!("Не удалось запустить {}: {error}", manifest.name))?;
        let input = child.stdin.take().ok_or("Нет stdin плагина")?;
        let output = child.stdout.take().ok_or("Нет stdout плагина")?;
        let id = manifest.id.clone();
        let exit_host = host.clone();
        let exit_manifest = manifest.clone();
        let output_stream = Arc::new(tokio::sync::Mutex::new(None));
        let api = manifest.api;
        let ring = super::ring::Lifetime::new(api == 2 && manifest.permissions.iter().any(|p| p == super::ring::PERMISSION));
        let client = ring.0.clone();
        let runtime_id = client.runtime_id();
        let sources = super::sources::Lifetime::new(&manifest, host.clone());
        let session = sources.as_ref().map(|s| s.session.clone());
        let mdns = host.upgrade().and_then(|h| h.hooks.mdns.as_ref()?.registration(&manifest));
        let registration = mdns.as_ref().map(Arc::downgrade);
        let peer = Peer::open(
            output,
            input,
            Box::new(move |_, method, params| {
                let host = host.clone();
                let manifest = manifest.clone();
                let output_stream = output_stream.clone();
                let session = session.clone();
                let ring = client.clone();
                let registration = registration.clone();
                Box::pin(async move {
                    let host = host.upgrade().ok_or("Ядро завершилось")?;
                    if !host.official(&manifest.id) {
                        return Err("Требуется официальный плагин".into());
                    }
                    if manifest.api == 2 {
                        // api:2 официального плагина идёт через общий RPC ядра: права из
                        // plugin.json, реестр источников, громкость, mDNS, сеть и события.
                        if matches!(method.as_str(), "mdns.advertise" | "mdns.withdraw") {
                            let owner = registration.and_then(|w| w.upgrade()).ok_or("Нет доступа к mDNS")?;
                            return owner.call(&method, &params);
                        }
                        if method.starts_with("system.source.") {
                            let session = session.ok_or("Нет права system.source")?;
                            return host.source_rpc(&manifest, &session, &method, params).await;
                        }
                        if manifest.id == "chatgpt" && method == "voice.event" {
                            (host.hooks.event)(&manifest, &method, params);
                            return Ok(Value::Null);
                        }
                        if matches!(method.as_str(), "legacy" | "config.get" | "config.set" | "info" | "voice.brain") {
                            return (host.hooks.request)(manifest.id, method, params).await;
                        }
                        // Older official manifests declare "youtube" as their music capability.
                        // Only adapt this verified connection. The bridge still requires music.pcm.
                        let mut manifest = manifest;
                        if manifest.id == "youtube" && manifest.provides("youtube")
                            && method.starts_with("music.") && !manifest.provides("music")
                        {
                            manifest.provides.push("music".into());
                        }
                        return host.plugin_rpc_with_runtime(&manifest, Some(&output_stream), Some(&ring), None, &method, params).await;
                    }
                    if (manifest.id == "youtube" || manifest.provides("music")) && method == "music.pcm" {
                        let mut stream = output_stream.lock().await;
                        return crate::multiroom::PluginOutput::route_for(&manifest.id, &mut stream, params).await;
                    }
                    if (manifest.id == "chatgpt" && method == "voice.event")
                        || ((manifest.provides("youtube") || manifest.provides("music"))
                            && matches!(
                                method.as_str(),
                                "music.state" | "music.play" | "music.related_end"
                            ))
                    {
                        (host.hooks.event)(&manifest, &method, params);
                        return Ok(Value::Null);
                    }
                    (host.hooks.request)(manifest.id, method, params).await
                })
            }),
        );
        if let Some(owner) = &sources {
            owner.bind(peer.clone());
        }
        let (done, exited) = watch::channel(false);
        let link = peer.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = child.wait() => {}
                _ = link.closed() => { let _ = child.kill().await; }
            }
            group.kill();
            link.close();
            // The registry can outlive a crashed process.
            drop(ring);
            drop(sources);
            drop(mdns);
            done.send_replace(true);
            if let Some(host) = exit_host.upgrade() {
                host.clear_runtime_capture(runtime_id);
                host.refresh_wake_training();
                if exit_manifest.provides("vpn") {
                    host.vpn_changed.notify_one();
                }
                if exit_manifest.provides("music") || exit_manifest.provides("youtube") {
                    (host.hooks.event)(&exit_manifest, "exit", Value::Null);
                }
            }
        });
        let handshake = peer
            .call(
                "init",
                json!({"api":PROTOCOL,"id":id,"info":info,"core_data":core_data,"settings":settings}),
                Duration::from_secs(5),
            )
            .await;
        match handshake {
            Ok(reply) if reply["api"] == PROTOCOL => Ok(Arc::new(Self {
                peer,
                exited,
                has_settings,
                api,
                runtime: tokio::runtime::Handle::current(),
                runtime_id,
                system_events: Arc::new(tokio::sync::Semaphore::new(4)),
            })),
            _ => {
                peer.close();
                Err(handshake
                    .err()
                    .unwrap_or_else(|| "Несовместимый API Rust-плагина".into()))
            }
        }
    }

    /// Манифест `api: 2`: доступны события системного API и RPC с проверкой прав.
    pub fn is_api2(&self) -> bool {
        self.api == 2
    }

    /// Событие системного API (`volume.changed`, `source.*`, `net.changed`): только `api: 2`,
    /// без ожидания ответа. Как и у Process-плагинов, порядок не гарантируется, при занятости
    /// канала событие может быть потеряно; `volume.changed` несёт `seq` для дедупликации.
    pub(super) fn push_event(&self, method: &'static str, params: Value) {
        if !self.is_api2() || !self.running() {
            return;
        }
        let Ok(permit) = self.system_events.clone().try_acquire_owned() else { return };
        let peer = self.peer.clone();
        self.runtime.spawn(async move {
            let _permit = permit;
            let _ = peer.call(method, params, Duration::from_secs(2)).await;
        });
    }

    pub fn configure(&self, settings: Map<String, Value>) {
        if !self.has_settings {
            return;
        }
        let peer = self.peer.clone();
        tokio::spawn(async move {
            let _ = peer
                .call("configure", Value::Object(settings), Duration::from_secs(5))
                .await;
        });
    }

    pub fn running(&self) -> bool {
        self.peer.running()
    }

    pub(super) fn peer(&self) -> Peer {
        self.peer.clone()
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.peer.call(method, params, timeout).await
    }

    pub async fn stop(&self) {
        let _ = self
            .request("shutdown", Value::Null, Duration::from_millis(600))
            .await;
        self.peer.close();
        let _ = self.exited.clone().wait_for(|done| *done).await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Hooks, Host, Manifest, Plugin, PluginState, Runtime};
    use super::*;
    use std::sync::{Arc, Mutex};

    fn compile_fixture(dir: &std::path::Path) -> String {
        let source = dir.join("official_fixture.rs");
        let exe = dir.join(format!("official_fixture{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&source, r##"
use std::io::{self, Read, Write};
fn read(input: &mut impl Read) -> io::Result<String> {
    let mut len = [0; 4];
    input.read_exact(&mut len)?;
    let mut body = vec![0; u32::from_le_bytes(len) as usize];
    input.read_exact(&mut body)?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}
fn write(out: &mut impl Write, s: &str) -> io::Result<()> {
    out.write_all(&(s.len() as u32).to_le_bytes())?;
    out.write_all(s.as_bytes())?;
    out.flush()
}
fn id_of(s: &str) -> String {
    let i = s.find("\"id\":").unwrap() + 5;
    s[i..].chars().take_while(|c| c.is_ascii_digit()).collect()
}
fn main() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    loop {
        let Ok(frame) = read(&mut input) else { return Ok(()) };
        if frame.contains("\"method\":\"init\"") {
            let init_id = id_of(&frame);
            let calls: [(u64, &str, &str); 8] = [
                (10, "config.get", r#"{"service":"youtube"}"#),
                (11, "system.volume.get", "null"),
                (12, "system.volume.set", r#"{"percent":33,"origin":"youtube"}"#),
                (13, "system.source.register", r#"{"id":"youtube-src","kind":"ytm","title":"Track","playing":true,"capabilities":["pause"]}"#),
                (17, "mdns.advertise", r#"{"service":"_demo._tcp","instance":"Test","port":7000}"#),
                (14, "net.status", "null"),
                (15, "network", "null"),
                (16, "music.state", r#"{"active":true,"playing":true,"paused":false,"cur":{"ID":"yt:1","Title":"Track"},"pos":5.0,"dur":100.0,"status":"YT"}"#),
            ];
            for (id, method, params) in calls {
                write(&mut out, &format!(r#"{{"id":{id},"method":"{method}","params":{params}}}"#))?;
                loop {
                    let reply = read(&mut input)?;
                    if reply.contains(&format!(r#""id":{id},"#)) {
                        let mut f = std::fs::OpenOptions::new().create(true).append(true).open("host_calls.log")?;
                        f.write_all(method.as_bytes())?;
                        f.write_all(b"\t")?;
                        f.write_all(reply.as_bytes())?;
                        f.write_all(b"\n")?;
                        break;
                    }
                }
            }
            write(&mut out, &format!(r#"{{"id":{init_id},"result":{{"api":2,"tools":[]}}}}"#))?;
        } else if frame.contains("\"method\":\"probe.exit\"") {
            std::process::exit(7);
        } else if frame.contains("\"method\":\"shutdown\"") {
            let id = id_of(&frame);
            let _ = write(&mut out, &format!(r#"{{"id":{id},"result":null}}"#));
            return Ok(());
        } else if frame.contains("\"method\":\"music\"") {
            let id = id_of(&frame);
            let state = if frame.contains("\"op\":\"pause\"") || frame.contains("\"op\":\"state\"") {
                r#"{"active":true,"playing":false,"paused":true,"cur":{"ID":"yt:1","Title":"Track"},"pos":5.0,"dur":100.0,"status":"YT"}"#
            } else {
                r#"{"active":true,"playing":true,"paused":false,"cur":{"ID":"yt:1","Title":"Track"},"pos":5.0,"dur":100.0,"status":"YT"}"#
            };
            write(&mut out, &format!(r#"{{"id":{id},"result":{{"state":{state}}}}}"#))?;
        } else if frame.contains("\"method\":\"volume.changed\"")
            || frame.contains("\"method\":\"source.changed\"")
            || frame.contains("\"method\":\"source.preempt\"")
            || frame.contains("\"method\":\"net.changed\"")
        {
            let id = id_of(&frame);
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open("events.log")?;
            f.write_all(frame.as_bytes())?;
            f.write_all(b"\n")?;
            write(&mut out, &format!(r#"{{"id":{id},"result":null}}"#))?;
        } else {
            let id = id_of(&frame);
            write(&mut out, &format!(r#"{{"id":{id},"result":null}}"#))?;
        }
    }
}
"##)
        .unwrap();
        assert!(
            std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg(&source)
                .arg("-o")
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        exe.file_name().unwrap().to_string_lossy().into_owned()
    }

    fn youtube_manifest(api: i64, main: String, permissions: &[&str]) -> Manifest {
        Manifest {
            id: "youtube".into(),
            name: "YouTube".into(),
            version: "1.1.21".into(),
            kind: "rust".into(),
            api,
            provides: vec!["youtube".into()],
            permissions: permissions.iter().map(|p| p.to_string()).collect(),
            main,
            ..Default::default()
        }
    }

    async fn wait_for(path: &std::path::Path, pred: impl Fn(&str) -> bool) -> String {
        let mut body = String::new();
        for _ in 0..150 {
            body = std::fs::read_to_string(path).unwrap_or_default();
            if pred(&body) {
                return body;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        body
    }

    #[tokio::test]
    async fn official_api2_routes_rpc_permissions_pause_and_events() {
        use crate::speakervol::plugin::{Request, State};
        let dir = std::env::temp_dir().join(format!("jarvis-official-a2-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let main = compile_fixture(&dir);
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let req_log = requests.clone();
        let events = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let ev_log = events.clone();
        let volume = Arc::new(Mutex::new((50i64, false)));
        let vol_state = volume.clone();
        let network_calls = Arc::new(Mutex::new(0usize));
        let net_calls = network_calls.clone();
        let music = Arc::new(crate::music::Music::default());
        let music_event = music.clone();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let hooks = Hooks {
            request: Box::new(move |id, method, params| {
                req_log.lock().unwrap().push(format!("{id}:{method}"));
                let method = method.clone();
                Box::pin(async move { Ok(json!({"hook": method, "params": params})) })
            }),
            event: Box::new(move |manifest, name, data| {
                ev_log.lock().unwrap().push((name.to_string(), data.clone()));
                if manifest.provides("youtube") || manifest.provides("music") {
                    music_event.event_from(&manifest.id, name, data);
                }
            }),
            system_volume: Box::new(move |op| {
                let mut v = vol_state.lock().unwrap();
                let before = *v;
                match op {
                    Request::Get => {}
                    Request::Set(pct) => v.0 = pct,
                    Request::Mute(muted) => v.1 = muted,
                }
                Ok(State { percent: v.0, muted: v.1, ducked: false, changed: *v != before })
            }),
            network: Box::new(move |_| {
                *net_calls.lock().unwrap() += 1;
                json!({"direct": true})
            }),
            mdns: Some(crate::mdns::MdnsResponder::new(store)),
            ..Default::default()
        };
        let host = Host::new(dir.clone(), hooks);
        host.forward_volume_events();
        host.inner.lock().unwrap().state.insert("youtube".into(), PluginState { enabled: true, official: true, ..Default::default() });
        let manifest = youtube_manifest(2, main, &["music.pcm", "network", "system.volume", "system.source", "system.mdns"]);
        let official = Official::start(manifest.clone(), &dir, Arc::downgrade(&host), Map::new()).await.unwrap();
        host.inner.lock().unwrap().plugins.insert(
            "youtube".into(),
            Plugin { manifest: manifest.clone(), dir: dir.clone(), rt: Some(Runtime::Official(official.clone())), err: String::new() },
        );

        // Handshake и host-вызовы из fixture: config.get идёт в хук, system.*/net.status/music.state — через RPC/права.
        let calls_path = dir.join("data").join("host_calls.log");
        let calls = wait_for(&calls_path, |b| b.lines().count() >= 8).await;
        assert!(calls.lines().any(|l| l.starts_with("config.get\t") && l.contains("\"hook\":\"config.get\"")), "{calls}");
        assert!(!calls.lines().any(|l| l.starts_with("system.volume.get\t") && l.contains("\"hook\"")), "{calls}");
        assert!(calls.lines().any(|l| l.starts_with("system.volume.get\t") && l.contains("\"percent\":50")), "{calls}");
        assert!(calls.lines().any(|l| l.starts_with("system.volume.set\t") && l.contains("\"percent\":33")), "{calls}");
        assert!(calls.lines().any(|l| l.starts_with("system.source.register\t") && !l.contains("\"hook\"") && !l.contains("недоступен плагину")), "{calls}");
        assert!(calls.lines().any(|l| l.starts_with("net.status\t") && l.contains("\"result\"") && !l.contains("\"hook\"")), "{calls}");
        assert!(calls.lines().any(|l| l.starts_with("network\t") && l.contains("direct")), "{calls}");
        assert!(calls.lines().any(|l| l.starts_with("music.state\t") && l.contains("\"result\":null")), "{calls}");
        assert_eq!(*requests.lock().unwrap(), vec!["youtube:config.get".to_string()]);
        assert_eq!(*network_calls.lock().unwrap(), 1);
        assert!(events.lock().unwrap().iter().any(|(name, _)| name == "music.state"));

        assert_eq!(host.source_status()["sources"].as_array().unwrap().len(), 1);
        assert_eq!(host.hooks.mdns.as_ref().unwrap().service_count(), 1);
        // Официальный api:2 youtube участвует в voice pause/resume.
        let token = music.pause_for_voice(&host).await.expect("official api2 pause token");
        assert_eq!(token.provider, "youtube");
        assert!(music.resume_if_voice_paused(&host, &token).await);

        // События системного API доходят до Official api:2 через Runtime::push_event.
        // 33% уже записан при init, поэтому берём новое значение (дедуп по percent/muted).
        host.plugin_rpc(&manifest, "system.volume.set", json!({"percent":44,"origin":"youtube"})).await.unwrap();
        host.publish_net_changed(json!({"iface":"demo"}));
        let events_path = dir.join("data").join("events.log");
        let body = wait_for(&events_path, |b| b.contains("net.changed") && b.contains("volume.changed")).await;
        assert!(body.contains("net.changed") && body.contains("demo"), "{body}");
        assert!(body.contains("volume.changed") && body.contains("\"percent\":44"), "{body}");

        let wait = Duration::from_secs(3);
        // Wait until both event calls have returned, then occupy the whole budget.
        let permits = tokio::time::timeout(wait, official.system_events.clone().acquire_many_owned(4)).await.unwrap().unwrap();
        host.publish_net_changed(json!({"iface":"busy"}));
        drop(permits);
        host.inner.lock().unwrap().plugins.get_mut("youtube").unwrap().manifest.permissions.clear();
        host.publish_net_changed(json!({"iface":"revoked"}));
        official.request("probe.barrier", Value::Null, wait).await.unwrap();
        assert_eq!(std::fs::read_to_string(&events_path).unwrap(), body);

        // Simulate exit while Host still holds the runtime and registration handles.
        assert!(official.request("probe.exit", Value::Null, wait).await.is_err());
        tokio::time::timeout(wait, async {
            official.exited.clone().wait_for(|done| *done).await.unwrap();
        }).await.unwrap();
        assert_eq!(host.hooks.mdns.as_ref().unwrap().service_count(), 0);
        assert_eq!(host.source_status()["sources"], json!([]));
        host.inner.lock().unwrap().plugins.get_mut("youtube").unwrap().manifest = manifest;
        host.push_event(None, "net.changed", &["network"], |_| panic!("dead recipient"));
        host.stop("youtube").await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn official_api1_keeps_hook_routing_and_does_not_get_events() {
        let dir = std::env::temp_dir().join(format!("jarvis-official-a1-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let main = compile_fixture(&dir);
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let req_log = requests.clone();
        let hooks = Hooks {
            request: Box::new(move |id, method, _| {
                req_log.lock().unwrap().push(format!("{id}:{method}"));
                Box::pin(async move { Ok(json!({"hook": true})) })
            }),
            ..Default::default()
        };
        let host = Host::new(dir.clone(), hooks);
        host.forward_volume_events();
        host.inner.lock().unwrap().state.insert("youtube".into(), PluginState { enabled: true, official: true, ..Default::default() });
        let manifest = youtube_manifest(1, main, &["network", "system.mdns"]);
        let official = Official::start(manifest.clone(), &dir, Arc::downgrade(&host), Map::new()).await.unwrap();
        host.inner.lock().unwrap().plugins.insert(
            "youtube".into(),
            Plugin { manifest: manifest.clone(), dir: dir.clone(), rt: Some(Runtime::Official(official.clone())), err: String::new() },
        );
        let calls_path = dir.join("data").join("host_calls.log");
        let _ = wait_for(&calls_path, |b| b.lines().count() >= 8).await;
        // api:1: все вызовы уходят в hooks.request, события не доставляются.
        let list = requests.lock().unwrap().clone();
        assert!(list.contains(&"youtube:system.volume.get".to_string()), "{list:?}");
        assert!(list.contains(&"youtube:net.status".to_string()), "{list:?}");
        host.publish_net_changed(json!({"iface":"demo"}));
        official.request("probe.barrier", Value::Null, Duration::from_secs(3)).await.unwrap();
        assert!(!dir.join("data").join("events.log").exists());
        host.stop("youtube").await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn official_api2_without_permissions_gets_rpc_denied() {
        let dir = std::env::temp_dir().join(format!("jarvis-official-denied-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let main = compile_fixture(&dir);
        let host = Host::new(dir.clone(), Hooks::default());
        host.inner.lock().unwrap().state.insert("youtube".into(), PluginState { enabled: true, official: true, ..Default::default() });
        let manifest = youtube_manifest(2, main, &[]);
        let mut impostor = manifest.clone();
        impostor.permissions.push("music.pcm".into());
        assert!(host.plugin_rpc(&impostor, "music.state", Value::Null).await.is_err());
        let official = Official::start(manifest.clone(), &dir, Arc::downgrade(&host), Map::new()).await.unwrap();
        host.inner.lock().unwrap().plugins.insert(
            "youtube".into(),
            Plugin { manifest: manifest.clone(), dir: dir.clone(), rt: Some(Runtime::Official(official.clone())), err: String::new() },
        );
        let calls_path = dir.join("data").join("host_calls.log");
        let calls = wait_for(&calls_path, |b| b.lines().count() >= 8).await;
        assert!(calls.lines().any(|l| l.starts_with("system.volume.get\t") && l.contains("недоступен плагину")), "{calls}");
        assert!(calls.lines().any(|l| l.starts_with("network\t") && l.contains("недоступен плагину")), "{calls}");
        assert!(calls.lines().any(|l| l.starts_with("music.state\t") && l.contains("недоступен плагину")), "{calls}");
        host.stop("youtube").await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
