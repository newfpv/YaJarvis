use super::{Manifest, valid_tool_name};
use jarvis_plugin_sdk::process::{API, read_frame, rpc::{self, Peer}, write_frame};
use serde_json::{Map, Value, json};
use std::{path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot, watch},
    time::Instant,
};

const CALL_QUEUE: usize = 16;
const MAX_RESTARTS: u32 = 3;

struct Call {
    method: String,
    params: Value,
    deadline: Instant,
    reply: Option<oneshot::Sender<Result<Value, String>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProcessState {
    Running,
    Restarting,
    Stopped,
}

enum Exit {
    Stop,
    Cancelled,
    Failed(String),
}

/// Плагин запускается в своей группе процессов: вместе с ним заканчивается всё, что он запустил
/// (плееры, помощники). Иначе после отключения или удаления они остаются занимать память колонки.
pub(super) struct Group(Option<u32>);

impl Group {
    pub(super) fn spawn(command: &mut Command) -> std::io::Result<(Child, Self)> {
        #[cfg(unix)]
        command.process_group(0);
        let child = command.spawn()?;
        let group = Self(child.id());
        Ok((child, group))
    }

    pub(super) fn kill(&mut self) {
        let _pid = self.0.take();
        #[cfg(unix)]
        if let Some(pid) = _pid.filter(|pid| *pid > 1) {
            unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
            // Вместе с плагином мог погибнуть его плеер.
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                crate::dmix::free_abandoned();
            });
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

struct ChildProcess {
    group: Group,
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
}

impl ChildProcess {
    async fn launch(
        exe: &Path,
        data: &Path,
        info: Value,
        settings: Map<String, Value>,
    ) -> Result<(Self, Value), String> {
        let (mut child, group) = Group::spawn(
            Command::new(exe)
                .current_dir(data)
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .kill_on_drop(true),
        )
        .map_err(|e| format!("Не удалось запустить Rust-плагин: {e}"))?;
        let mut input = child.stdin.take().ok_or("Нет stdin плагина")?;
        let mut output = child.stdout.take().ok_or("Нет stdout плагина")?;
        let init = tokio::time::timeout(
            Duration::from_secs(5),
            exchange(
                &mut input,
                &mut output,
                "init",
                json!({"api":API,"info":info,"settings":settings}),
            ),
        )
        .await
        .map_err(|_| "Rust-плагин не подтвердил запуск")???;
        if init["api"] != API {
            return Err("Rust-плагин подтвердил другую версию протокола".into());
        }
        Ok((
            Self {
                group,
                child,
                input,
                output,
            },
            init,
        ))
    }

    async fn serve(
        &mut self,
        calls: &mut mpsc::Receiver<Call>,
        stop: &mut watch::Receiver<bool>,
    ) -> Exit {
        loop {
            let call = tokio::select! {
                biased;
                _ = stop.changed() => {
                    let _ = tokio::time::timeout(Duration::from_secs(1), async {
                        let _ = write_frame(&mut self.input, &json!({"method":"shutdown"})).await;
                        let _ = self.child.wait().await;
                    }).await;
                    return Exit::Stop;
                }
                status = self.child.wait() => return Exit::Failed(format!("Плагин завершился: {status:?}")),
                call = calls.recv() => match call { Some(call) => call, None => return Exit::Stop },
            };
            if call.deadline <= Instant::now()
                || call.reply.as_ref().is_some_and(oneshot::Sender::is_closed)
            {
                continue;
            }
            let Call {
                method,
                params,
                deadline,
                mut reply,
            } = call;
            let cancellable = method == "music"
                && crate::music::call_timeout_secs(params["op"].as_str().unwrap_or_default()).1
                && params["op"] != "enqueue";
            let abandoned = async {
                match &mut reply {
                    Some(reply) => reply.closed().await,
                    None => std::future::pending::<()>().await,
                }
            };
            let result = tokio::select! {
                biased;
                _ = stop.changed() => return Exit::Stop,
                _ = tokio::time::sleep_until(deadline) => Err("Rust-плагин не ответил вовремя".into()),
                _ = abandoned, if cancellable => return Exit::Cancelled,
                result = exchange(&mut self.input, &mut self.output, &method, params) => result,
            };
            let failure = result.as_ref().err().cloned();
            if let Some(reply) = reply {
                let _ = reply.send(result.and_then(|value| value));
            }
            if let Some(reason) = failure {
                return Exit::Failed(reason);
            }
        }
    }
}

async fn exchange(
    input: &mut ChildStdin,
    output: &mut ChildStdout,
    method: &str,
    params: Value,
) -> Result<Result<Value, String>, String> {
    write_frame(input, &json!({"method": method, "params": params}))
        .await
        .map_err(|e| e.to_string())?;
    let reply = read_frame(output).await.map_err(|e| e.to_string())?;
    if let Some(error) = reply["error"].as_str() {
        return Ok(Err(super::clip(error, 300)));
    }
    reply
        .get("result")
        .cloned()
        .map(Ok)
        .ok_or("Неверный ответ Rust-плагина".into())
}

fn valid_tools(init: &Value) -> Vec<Value> {
    init["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|tool| {
            tool["type"] == "function"
                && tool["name"].as_str().is_some_and(valid_tool_name)
                && tool["parameters"].is_object()
        })
        .take(64)
        .cloned()
        .collect()
}

struct Resources {
    ring: super::ring::Lifetime,
    sources: Option<super::sources::Lifetime>,
    mdns: Option<Arc<crate::mdns::Registration>>,
}

/// Запуск плагина api 2: процесс, двусторонний канал и рукопожатие `init`.
async fn launch_rpc(
    exe: &Path,
    data: &Path,
    manifest: &Manifest,
    host: std::sync::Weak<super::Host>,
    info: Value,
    settings: Map<String, Value>,
) -> Result<(Child, Group, Connection, Value, Resources), String> {
    let (mut child, group) = Group::spawn(
        Command::new(exe)
            .current_dir(data)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true),
    )
    .map_err(|e| format!("Не удалось запустить Rust-плагин: {e}"))?;
    let input = child.stdin.take().ok_or("Нет stdin плагина")?;
    let output = child.stdout.take().ok_or("Нет stdout плагина")?;
    let m = manifest.clone();
    let output_stream = Arc::new(tokio::sync::Mutex::new(None));
    let ring = super::ring::Lifetime::new(manifest.permissions.iter().any(|p| p == super::ring::PERMISSION));
    let ring_client = ring.0.clone();
    let sources = super::sources::Lifetime::new(manifest, host.clone());
    let session = sources.as_ref().map(|s| s.session.clone());
    let mdns = host.upgrade().and_then(|h| h.hooks.mdns.as_ref()?.registration(manifest));
    let registration = mdns.as_ref().map(Arc::downgrade);
    let voice_input = super::voice_input::declared(manifest)
        .then(|| Arc::new(super::voice_input::Port::default()));
    let input_port = voice_input.clone();
    let tap_session = Arc::new(tokio::sync::Mutex::new(None));
    let port = manifest.permissions.iter().any(|p| p == "dialog.complete")
        .then(|| Arc::new(crate::deferred::Port::default()));
    let callback = port.as_ref().map(Arc::downgrade);
    let streams = manifest.provides("llm_stream").then(|| Arc::new(super::llm_stream::Streams::default()));
    let deltas = streams.clone();
    let capture_allowed = host.upgrade().is_some_and(|h| h.dialog_capture_allowed(&manifest.id));
    let peer = Peer::open(
        output,
        input,
        Box::new(move |_, method, params| {
            if method == "llm.delta" {
                let result = deltas.as_ref().ok_or_else(|| "permission_denied".to_owned())
                    .and_then(|streams| streams.delta(&params));
                return Box::pin(async move { result });
            }
            if matches!(method.as_str(), "mdns.advertise" | "mdns.withdraw") {
                let registration = registration.clone();
                return Box::pin(async move {
                    let owner = registration.and_then(|w| w.upgrade()).ok_or("Нет доступа к mDNS")?;
                    owner.call(&method, &params)
                });
            }
            let input_port = input_port.clone();
            let session = session.clone();
            let callback = callback.clone();
            let (host, m, output_stream, ring, tap_session) = (host.clone(), m.clone(), output_stream.clone(), ring_client.clone(), tap_session.clone());
            Box::pin(async move {
                let host = host.upgrade().ok_or("Ядро завершилось")?;
                if method.starts_with("voice_input.") {
                    let port = input_port.ok_or("permission_denied")?;
                    return port.call(&host, &m, &method, params);
                }
                if method.starts_with("system.source.") {
                    let session = session.ok_or("Нет права system.source")?;
                    return host.source_rpc(&m, &session, &method, params).await;
                }
                if method == "dialog.complete" {
                    let port = callback.and_then(|w| w.upgrade()).ok_or("permission_denied")?;
                    return port.complete(&params).inspect_err(|reason| {
                        log::warn!("deferred: stage=rejected reason={reason}");
                    });
                }
                host.plugin_rpc_with_runtime(&m, Some(&output_stream), Some(&ring), Some(&tap_session), &method, params).await
            })
        }),
    );
    let mut info = info;
    if let Some(fields) = info.as_object_mut() {
        let allowed = manifest.permissions.iter().any(|p| p == "dialog.persona")
            && manifest.permissions.iter().any(|p| p == "dialog.rephrase");
        fields.insert("dialog_use_persona".into(), json!(allowed));
        fields.insert("dialog_capture_allowed".into(), json!(capture_allowed));
        if voice_input.is_some() { fields.insert("voice_input".into(), json!(1)); }
    }
    let init = peer
        .call(
            "init",
            json!({"api": RPC_API, "id": manifest.id, "info": info, "settings": settings}),
            Duration::from_secs(5),
        )
        .await;
    match init {
        Ok(init) if init["api"] == RPC_API => {
            let connection = Connection { peer, streams, stream_lock: Arc::default(), ring: ring.0.clone(), port };
            if let Some(s) = &sources { s.bind(connection.peer.clone()); }
            Ok((child, group, connection, init, Resources { ring, sources, mdns }))
        }
        other => {
            ring.0.close();
            peer.close();
            let _ = child.kill().await;
            Err(other.err().unwrap_or_else(|| "Rust-плагин подтвердил другую версию протокола".into()))
        }
    }
}

pub fn check_binary(bytes: &[u8], arch: &str) -> Result<(), String> {
    let elf = match arch {
        "arm64" => (2, 183),
        "armv7" => (1, 40),
        "x86_64" => (2, 62),
        _ => return Err("Архитектура Rust-плагина не поддерживается".into()),
    };
    if bytes.len() < 20
        || !bytes.starts_with(b"\x7fELF")
        || bytes[5] != 1
        || (bytes[4], u16::from_le_bytes([bytes[18], bytes[19]])) != elf
    {
        return Err("Исполняемый файл Rust-плагина не подходит для этой архитектуры".into());
    }
    Ok(())
}

/// Протокол 2: двусторонний RPC, плагин сам зовёт ядро (`plugins.call`, `realtime.event`…).
pub const RPC_API: u64 = rpc::PROTOCOL;

#[derive(Clone)]
pub(crate) struct Connection {
    pub(crate) peer: Peer,
    /// All Classic dialogs on one connection share the Open-through-Cancel lock.
    /// A restarted process gets its own lock along with its new peer.
    pub(crate) stream_lock: Arc<tokio::sync::Mutex<()>>,
    streams: Option<Arc<super::llm_stream::Streams>>,
    ring: Arc<super::ring::Session>,
    port: Option<Arc<crate::deferred::Port>>,
}

type Link = Arc<std::sync::Mutex<Option<Connection>>>;

/// Номер реплики видит любой плагин с событиями, а её текст — только с правом `dialog.context`.
fn add_turn(
    params: &mut Value, turn: &crate::session::UserTurnSnapshot,
    speaker: Option<&crate::bio::SpeakerMatch>, context: bool,
) {
    params["user_turn_id"] = json!(turn.turn_id);
    if context {
        params["recognized"] = json!(speaker.is_some_and(|who| who.confident));
        params["user_text"] = json!(turn.text);
        params["recent"] = json!(turn.recent);
    }
}

pub struct Process {
    rephrase: bool,
    tx: mpsc::Sender<Call>,
    /// Есть у плагинов api 2: текущее соединение (меняется при перезапуске).
    rpc: Option<Link>,
    system_events: Arc<tokio::sync::Semaphore>,
    configured: Arc<std::sync::Mutex<Option<watch::Receiver<bool>>>>,
    runtime: tokio::runtime::Handle,
    stop: watch::Sender<bool>,
    running: watch::Receiver<ProcessState>,
    tools: Vec<Value>,
    chat: bool,
    stt: bool,
    tts: bool,
    music: bool,
    events: bool,
    dialog_context: bool,
}

impl Process {
    pub async fn start(
        manifest: &Manifest,
        dir: &Path,
        host: std::sync::Weak<super::Host>,
        info: Value,
        settings: Map<String, Value>,
    ) -> Result<Arc<Self>, String> {
        let exe = dir.join(&manifest.main);
        if !exe.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            return Err("Исполняемый файл Rust-плагина отсутствует".into());
        }
        let exe = exe.canonicalize().map_err(|e| e.to_string())?;
        let data = dir.join("data");
        tokio::fs::create_dir_all(&data)
            .await
            .map_err(|e| e.to_string())?;
        if manifest.api == RPC_API as i64 {
            return Self::start_rpc(manifest, exe, data, host, info, settings).await;
        }
        let (mut child, init) = ChildProcess::launch(&exe, &data, info, settings).await?;
        let tools = valid_tools(&init);
        let (tx, mut calls) = mpsc::channel::<Call>(CALL_QUEUE);
        let (stop, mut stopped) = watch::channel(false);
        let (alive, running) = watch::channel(ProcessState::Running);
        let exit_manifest = manifest.clone();
        tokio::spawn(async move {
            let id = &exit_manifest.id;
            let mut attempts = 0;
            'supervise: loop {
                let started = Instant::now();
                let exit = child.serve(&mut calls, &mut stopped).await;
                let _ = child.child.kill().await;
                child.group.kill();
                if matches!(exit, Exit::Stop) {
                    break;
                }
                if let Some(host) = host.upgrade()
                    && (exit_manifest.provides("music") || exit_manifest.provides("youtube"))
                {
                    (host.hooks.event)(&exit_manifest, "exit", Value::Null);
                }
                let mut delay = Duration::ZERO;
                if started.elapsed() >= Duration::from_secs(60) {
                    attempts = 0;
                }
                if let Exit::Failed(reason) = exit {
                    log::warn!("плагины: {id}: {reason}");
                    delay = Duration::from_secs(1 << attempts);
                }
                alive.send_replace(ProcessState::Restarting);
                loop {
                    if *stopped.borrow() || attempts >= MAX_RESTARTS {
                        break 'supervise;
                    }
                    tokio::select! {
                        biased;
                        _ = stopped.changed() => break 'supervise,
                        _ = tokio::time::sleep(delay) => {}
                    }
                    let Some(owner) = host.upgrade() else {
                        break 'supervise;
                    };
                    let settings = owner.inner.lock().unwrap().settings_of(id);
                    let info = (owner.hooks.info)();
                    drop(owner);
                    match tokio::select! {
                        biased;
                        _ = stopped.changed() => break 'supervise,
                        result = ChildProcess::launch(&exe, &data, info, settings) => result,
                    } {
                        Ok((next, _)) => {
                            if !delay.is_zero() {
                                attempts += 1;
                            }
                            child = next;
                            alive.send_replace(ProcessState::Running);
                            break;
                        }
                        Err(error) => {
                            log::warn!("плагины: {id}: перезапуск не удался: {error}");
                            attempts += 1;
                            delay = Duration::from_secs(1 << attempts);
                        }
                    }
                }
            }
            alive.send_replace(ProcessState::Stopped);
        });
        Ok(Arc::new(Self {
            tx,
            rpc: None,
            system_events: Arc::new(tokio::sync::Semaphore::new(0)),
            configured: Arc::default(),
            runtime: tokio::runtime::Handle::current(),
            rephrase: false,
            stop,
            running,
            tools,
            chat: manifest.provides("llm"),
            stt: manifest.provides("stt"),
            tts: manifest.provides("tts"),
            music: manifest.provides("music"),
            dialog_context: manifest.permissions.iter().any(|p| p == "dialog.context"),
            events: manifest.provides("events")
                || manifest.permissions.iter().any(|p| p == "events"),
        }))
    }

    async fn start_rpc(
        manifest: &Manifest,
        exe: std::path::PathBuf,
        data: std::path::PathBuf,
        host: std::sync::Weak<super::Host>,
        info: Value,
        settings: Map<String, Value>,
    ) -> Result<Arc<Self>, String> {
        let (mut child, mut group, connection, init, mut resources) = launch_rpc(&exe, &data, manifest, host.clone(), info, settings).await?;
        let tools = valid_tools(&init);
        let peer = connection.peer.clone();
        let link: Link = Arc::new(std::sync::Mutex::new(Some(connection)));
        let (tx, _) = mpsc::channel::<Call>(1);
        let (stop, mut stopped) = watch::channel(false);
        let (alive, running) = watch::channel(ProcessState::Running);
        let configured = Arc::new(std::sync::Mutex::new(None));
        let barrier = configured.clone();
        let (m, supervised) = (manifest.clone(), link.clone());
        tokio::spawn(async move {
            let id = &m.id;
            let mut peer = peer;
            let mut attempts = 0;
            'supervise: loop {
                let started = Instant::now();
                let stop_requested = tokio::select! {
                    biased;
                    _ = stopped.changed() => true,
                    status = child.wait() => {
                        log::warn!("плагины: {id}: процесс завершился: {status:?}");
                        false
                    }
                    _ = peer.closed() => {
                        log::warn!("плагины: {id}: соединение с плагином закрылось");
                        false
                    }
                };
                resources.ring.0.close();
                resources.sources.take();
                resources.mdns.take();
                *supervised.lock().unwrap() = None;
                if let Some(owner) = host.upgrade() {
                    owner.clear_runtime_capture(resources.ring.0.runtime_id());
                }
                if stop_requested {
                    let _ = peer.call("shutdown", Value::Null, Duration::from_millis(600)).await;
                    peer.close();
                    let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
                    let _ = child.kill().await;
                    group.kill();
                    break;
                }
                peer.close();
                let _ = child.kill().await;
                group.kill();
                if let Some(host) = host.upgrade()
                    && (m.provides("music") || m.provides("youtube"))
                {
                    (host.hooks.event)(&m, "exit", Value::Null);
                }
                alive.send_replace(ProcessState::Restarting);
                if started.elapsed() >= Duration::from_secs(60) {
                    attempts = 0;
                }
                loop {
                    if *stopped.borrow() || attempts >= MAX_RESTARTS {
                        break 'supervise;
                    }
                    let delay = Duration::from_secs(1 << attempts);
                    attempts += 1;
                    tokio::select! {
                        biased;
                        _ = stopped.changed() => break 'supervise,
                        _ = tokio::time::sleep(delay) => {}
                    }
                    let Some(owner) = host.upgrade() else {
                        break 'supervise;
                    };
                    let settings = owner.inner.lock().unwrap().settings_of(id);
                    let info = (owner.hooks.info)();
                    drop(owner);
                    match tokio::select! {
                        biased;
                        _ = stopped.changed() => break 'supervise,
                        result = launch_rpc(&exe, &data, &m, host.clone(), info, settings.clone()) => result,
                    } {
                        Ok((next_child, next_group, next_link, _, next_resources)) => {
                            child = next_child;
                            group = next_group;
                            peer = next_link.peer.clone();
                            resources = next_resources;
                            let Some(owner) = host.upgrade() else {
                                peer.close();
                                let _ = child.kill().await;
                                group.kill();
                                break 'supervise;
                            };
                            // A failed configure belongs to the old process only.
                            // If settings changed during init, queue the last snapshot.
                            let mut registry = owner.inner.lock().unwrap();
                            let current = registry.settings_of(id);
                            *barrier.lock().unwrap() = None;
                            *supervised.lock().unwrap() = Some(next_link);
                            if current != settings {
                                Self::configure_peer(&barrier, &tokio::runtime::Handle::current(), peer.clone(), current, Duration::from_secs(5));
                            }
                            alive.send_replace(ProcessState::Running);
                            break;
                        }
                        Err(error) => log::warn!("плагины: {id}: перезапуск не удался: {error}"),
                    }
                }
            }
            *supervised.lock().unwrap() = None;
            alive.send_replace(ProcessState::Stopped);
        });
        Ok(Arc::new(Self {
            tx,
            rpc: Some(link),
            system_events: Arc::new(tokio::sync::Semaphore::new(4)),
            configured,
            runtime: tokio::runtime::Handle::current(),
            rephrase: manifest.permissions.iter().any(|p| p == "dialog.rephrase"),
            stop,
            running,
            tools,
            chat: manifest.provides("llm"),
            stt: manifest.provides("stt"),
            tts: manifest.provides("tts"),
            music: manifest.provides("music"),
            dialog_context: manifest.permissions.iter().any(|p| p == "dialog.context"),
            events: manifest.provides("events")
                || manifest.permissions.iter().any(|p| p == "events"),
        }))
    }

    pub(super) fn peer(&self) -> Option<(Peer, Arc<super::ring::Session>)> {
        self.rpc.as_ref()?.lock().unwrap().as_ref().map(|c| (c.peer.clone(), c.ring.clone()))
    }

    pub(super) fn stream_connection(&self) -> Option<Connection> {
        let link = self.rpc.as_ref()?.lock().ok()?;
        link.as_ref().filter(|link| link.peer.running()).cloned()
    }

    /// Медленный подписчик не должен занять все слоты RPC или очередь задач.
    /// Ошибка фонового события не освобождает кольцо и не попадает в лог.
    pub(super) fn push_event(&self, method: &'static str, params: Value) {
        let Ok(permit) = self.system_events.clone().try_acquire_owned() else { return };
        let Some((peer, _)) = self.peer() else { return };
        self.runtime.spawn(async move {
            let _permit = permit;
            let _ = peer.call(method, params, Duration::from_secs(2)).await;
        });
    }

    /// Без ожидания ответа: событие или настройки.
    fn notify(&self, method: &'static str, params: Value, timeout: Duration) {
        if self.rpc.is_some() {
            if let Some((peer, ring)) = self.peer() {
                self.runtime.spawn(async move {
                    if peer.call(method, params, timeout).await.is_err() { ring.release(); }
                });
            }
            return;
        }
        let _ = self.tx.try_send(Call {
            method: method.into(),
            params,
            deadline: Instant::now() + timeout,
            reply: None,
        });
    }

    pub fn running(&self) -> bool {
        *self.running.borrow() == ProcessState::Running
    }
    pub fn supports_chat(&self) -> bool {
        self.chat && self.running()
    }
    pub fn supports_stt(&self) -> bool {
        self.stt && self.running()
    }
    pub fn supports_tts(&self) -> bool {
        self.tts && self.running()
    }
    pub fn supports_music(&self) -> bool {
        self.music && self.running()
    }
    pub fn tools(&self) -> Vec<Value> {
        if self.running() {
            self.tools.clone()
        } else {
            vec![]
        }
    }
    pub(super) async fn chat(
        &self, params: Value, on_delta: Option<&mpsc::UnboundedSender<String>>,
    ) -> Result<Value, String> {
        if let Some(tx) = on_delta
            && let Some(link) = self.stream_connection()
            && let Some(streams) = link.streams
        {
            let result = streams.chat(&link.peer, params, tx).await;
            if result.is_err() { link.ring.release(); }
            return result;
        }
        self.request("llm.chat", params, Duration::from_secs(30)).await
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if self.rpc.is_some() {
            let (peer, ring) = self.peer().ok_or("Rust-плагин перезапускается")?;
            // The API 2 peer dispatches calls concurrently. Do not start a
            // conversation on a previous credential after a settings save.
            if matches!(method, "realtime.open" | "realtime.preview") {
                let pending = self.configured.lock().unwrap().clone();
                if let Some(mut ready) = pending {
                    let wait = ready.wait_for(|done| *done);
                    if !matches!(tokio::time::timeout(Duration::from_secs(5), wait).await, Ok(Ok(_))) {
                        return Err("Плагин не подтвердил новые настройки. Запрос отменён".into());
                    }
                }
            }
            // Пока плагин отвечает на команду, он может попросить модель сформулировать ответ.
            let timeout = if method == "command" && self.rephrase { timeout.max(Duration::from_secs(8)) } else { timeout };
            let result = peer.call(method, params, timeout).await;
            if result.is_err() { ring.release(); }
            return result;
        }
        let (reply, result) = oneshot::channel();
        self.tx
            .try_send(Call {
                method: method.into(),
                params,
                deadline: Instant::now() + timeout,
                reply: Some(reply),
            })
            .map_err(|_| "Rust-плагин занят или остановлен")?;
        tokio::time::timeout(timeout, result)
            .await
            .map_err(|_| "Rust-плагин не ответил вовремя")?
            .map_err(|_| "Rust-плагин остановлен")?
    }
    pub async fn call_tool(
        &self, name: &str, args: &str,
        speaker: Option<&crate::bio::SpeakerMatch>, turn: Option<&crate::session::UserTurnSnapshot>,
    ) -> Option<String> {
        if !self.running() || !self.tools.iter().any(|tool| tool["name"] == name) {
            return None;
        }
        let arguments = match serde_json::from_str::<Value>(args) {
            Ok(value) => value,
            Err(_) => return Some("Неверные аргументы инструмента".into()),
        };
        let mut params = json!({"name":name,"arguments":arguments});
        if let Some(speaker) = speaker {
            params["speaker"] = json!(speaker);
        }
        if self.events && let Some(turn) = turn {
            add_turn(&mut params, turn, speaker, self.dialog_context);
        }
        let timeout = Duration::from_secs(15);
        let result = if let Some(link) = &self.rpc {
            let Some(connection) = link.lock().unwrap().clone() else {
                return Some("Rust-плагин перезапускается".into());
            };
            let reservation = connection.port.as_ref().and_then(|port| port.reserve(&mut params));
            let mut result = connection.peer.call("tool", params, timeout).await;
            if let (Some(call), Ok(reply)) = (reservation, &mut result) {
                call.finish(reply);
            }
            if result.is_err() {
                connection.ring.release();
            }
            result
        } else {
            self.request("tool", params, timeout).await
        };
        Some(
            match result {
                Ok(Value::String(answer)) => answer,
                Ok(value) => value.to_string(),
                Err(err) => err,
            },
        )
    }
    /// Отправить событие жизненного цикла диалога без ожидания ответа.
    pub fn emit_event(&self, payload: Value) {
        if !self.events || !self.running() {
            return;
        }
        self.notify("event", payload, Duration::from_secs(2));
    }
    pub fn configure(&self, values: Map<String, Value>) {
        let limit = Duration::from_secs(5);
        if self.rpc.is_none() {
            return self.notify("configure", values.into(), limit);
        }
        let Some((peer, _)) = self.peer() else { return };
        Self::configure_peer(&self.configured, &self.runtime, peer, values, limit);
    }

    fn configure_peer(
        configured: &std::sync::Mutex<Option<watch::Receiver<bool>>>,
        runtime: &tokio::runtime::Handle,
        peer: Peer,
        values: Map<String, Value>,
        limit: Duration,
    ) {
        let (ack, done) = watch::channel(false);
        let previous = configured.lock().unwrap().replace(done);
        // Keep the existing asynchronous configure task. Serialize successive
        // saves, with no barrier in feed, close or event delivery.
        runtime.spawn(async move {
            if let Some(mut prev) = previous {
                let _ = prev.wait_for(|done| *done).await;
            }
            if peer.call("configure", values.into(), limit).await.is_ok() {
                let _ = ack.send(true);
            }
        });
    }
    pub async fn stop(&self) {
        self.stop.send_replace(true);
        if let Some((_, ring)) = self.peer() { ring.close(); }
        let mut running = self.running.clone();
        let _ = running
            .wait_for(|state| *state == ProcessState::Stopped)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancels_blocked_play_and_recovers_after_a_timeout() {
        let dir = std::env::temp_dir().join(format!("jarvis-rpc-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("fixture.rs");
        let exe = dir.join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&source, r##"
use std::io::{self, Read, Write};
fn main() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    loop {
        let mut len = [0; 4];
        if input.read_exact(&mut len).is_err() { return Ok(()); }
        let mut body = vec![0; u32::from_le_bytes(len) as usize];
        input.read_exact(&mut body)?;
        let request = String::from_utf8_lossy(&body);
        let result = if request.contains("\"method\":\"init\"") {
            std::fs::OpenOptions::new().create(true).append(true).open("launches")?.write_all(b"x")?;
            r#"{"result":{"api":1}}"#
        } else if request.contains("\"method\":\"shutdown\"") {
            return Ok(());
        } else if request.contains("\"op\":\"play\"") || request.contains("\"method\":\"slow\"") {
            std::fs::write("blocked", b"x")?;
            std::thread::sleep(std::time::Duration::from_secs(30));
            r#"{"result":false}"#
        } else {
            r#"{"result":true}"#
        };
        out.write_all(&(result.len() as u32).to_le_bytes())?;
        out.write_all(result.as_bytes())?;
        out.flush()?;
    }
}
"##).unwrap();
        assert!(
            std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg(&source)
                .arg("-o")
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        let host = super::super::Host::new(dir.clone(), super::super::Hooks::default());
        let manifest = Manifest {
            id: "fixture".into(),
            main: exe.file_name().unwrap().to_string_lossy().into(),
            provides: vec!["music".into()],
            ..Default::default()
        };
        let process = Process::start(
            &manifest,
            &dir,
            Arc::downgrade(&host),
            Value::Null,
            Map::new(),
        )
        .await
        .unwrap();
        let play = tokio::spawn({
            let process = process.clone();
            async move {
                process
                    .request("music", json!({"op":"play"}), Duration::from_secs(25))
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            while !dir.join("data/blocked").is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        play.abort();
        assert_eq!(
            process
                .request("music", json!({"op":"stop"}), Duration::from_secs(5))
                .await
                .unwrap(),
            true
        );
        assert_eq!(std::fs::read(dir.join("data/launches")).unwrap(), b"xx");

        assert!(
            process
                .request("slow", Value::Null, Duration::from_millis(150))
                .await
                .is_err()
        );
        assert_eq!(
            process
                .request("ping", Value::Null, Duration::from_secs(5))
                .await
                .unwrap(),
            true
        );
        assert_eq!(std::fs::read(dir.join("data/launches")).unwrap(), b"xxx");
        process.stop().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn api2_plugin_calls_back_into_the_core_within_its_permissions() {
        let dir = std::env::temp_dir().join(format!("jarvis-rpc2-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("fixture2.rs");
        let exe = dir.join(format!("fixture2{}", std::env::consts::EXE_SUFFIX));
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
    let mut current = false;
    let mut changes = 0;
    loop {
        let Ok(req) = read(&mut input) else { return Ok(()) };
        let id = id_of(&req);
        if req.contains("\"method\":\"init\"") {
            write(&mut out, &format!(r#"{{"id":{id},"result":{{"api":2,"tools":[{{"type":"function","name":"ask_core","description":"x","parameters":{{"type":"object"}}}}]}}}}"#))?;
        } else if req.contains("\"method\":\"llm.chat\"") && req.contains("\"model\":\"plugin-model\"") {
            write(&mut out, &format!(r#"{{"id":{id},"result":"plugin reply"}}"#))?;
        } else if req.contains("\"method\":\"volume.changed\"") {
            assert!(req.contains("\"origin\":\"dial\"") && req.contains("\"percent\":35"));
            changes += 1;
            write(&mut out, &format!(r#"{{"id":{id},"result":true}}"#))?;
        } else if req.contains("\"method\":\"probe.voice\"") {
            write(&mut out, r#"{"id":920,"method":"voice_input.open","params":{}}"#)?;
            let opened = read(&mut input)?;
            let ok = if let Some((_, rest)) = opened.split_once("\"ticket\":\"") {
                let ticket = rest.split('"').next().unwrap();
                let submit = format!(r#"{{"id":921,"method":"voice_input.submit","params":{{"ticket":"{ticket}","text":"test voice"}}}}"#);
                write(&mut out, &submit)?;
                let accepted = read(&mut input)?.contains("\"result\":true");
                write(&mut out, &submit)?;
                accepted && read(&mut input)?.contains("invalid_ticket")
            } else { false };
            write(&mut out, &format!(r#"{{"id":{id},"result":{ok}}}"#))?;
        } else if req.contains("\"method\":\"probe.changes\"") {
            write(&mut out, &format!(r#"{{"id":{id},"result":{changes}}}"#))?;
        } else if req.contains("\"method\":\"probe.mdns\"") {
            write(&mut out, r#"{"id":911,"method":"net.status","params":null}"#)?;
            let status = read(&mut input)?;
            let network = status.contains("\"ipv4\":null") && !status.contains("\"ssid\"");
            write(&mut out, r#"{"id":912,"method":"mdns.advertise","params":{"service":"_demo._tcp","instance":"Test","port":7000}}"#)?;
            let published = read(&mut input)?.contains("\"ok\":true");
            write(&mut out, &format!(r#"{{"id":{id},"result":[{network},{published}]}}"#))?;
        } else if req.contains("\"method\":\"net.changed\"") {
            assert!(req.contains("\"subnet\":null") && !req.contains("\"ssid\""));
            changes += 1;
            write(&mut out, &format!(r#"{{"id":{id},"result":true}}"#))?;
        } else if req.contains("\"method\":\"probe.source\"") {
            write(&mut out, r#"{"id":909,"method":"system.source.register","params":{"kind":"dlna","state":"playing","capabilities":["pause"]}}"#)?;
            let registered = read(&mut input)?;
            if registered.contains("\"error\"") {
                write(&mut out, &format!(r#"{{"id":{id},"result":false}}"#))?;
            } else {
                write(&mut out, r#"{"id":910,"method":"system.source.claim","params":null}"#)?;
                let claimed = read(&mut input)?;
                let ok = claimed.contains("\"granted\":true");
                write(&mut out, &format!(r#"{{"id":{id},"result":{ok}}}"#))?;
            }
        } else if req.contains("\"method\":\"probe.open\"") {
            write(&mut out, r#"{"id":907,"method":"audio.tap.open","params":null}"#)?;
            let reply = read(&mut input)?;
            write(&mut out, &format!(r#"{{"id":{id},"result":{reply}}}"#))?;
        } else if req.contains("\"method\":\"probe.route\"") {
            write(&mut out, r#"{"id":908,"method":"audio.tap.route","params":{"voice":{"local":false,"tap":true}}}"#)?;
            let reply = read(&mut input)?;
            write(&mut out, &format!(r#"{{"id":{id},"result":{reply}}}"#))?;
        } else if req.contains("\"method\":\"probe.capture\"") {
            write(&mut out, r#"{"id":914,"method":"dialog.capture","params":{"id":"round","timeout_s":60}}"#)?;
            let ok = read(&mut input)?.contains("\"result\":true");
            write(&mut out, &format!(r#"{{"id":{id},"result":{ok}}}"#))?;
        } else if req.contains("\"method\":\"voice.command\"") {
            assert!(req.contains("\"capture_id\":\"round\""));
            if req.contains("delay") {
                std::fs::write("in-flight", "")?;
                for _ in 0..500 {
                    if std::path::Path::new("continue").exists() { break; }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            write(&mut out, &format!(r#"{{"id":{id},"result":{{"status":"handled","answer":"ok"}}}}"#))?;
        } else if req.contains("\"method\":\"probe.exit\"") {
            return Ok(());
        } else if req.contains("\"method\":\"audio.outputs\"") {
            write(&mut out, &format!(r#"{{"id":{id},"result":{{"active_local":true,"active_node_ids":[],"outputs":[{{"kind":"node","id":"node:desk","node_id":"desk","online":true,"label":"Desk"}}]}}}}"#))?;
        } else if req.contains("\"method\":\"audio.set_virtual\"") {
            assert!(req.contains("\"node_ids\":[\"desk\"]") && req.contains("\"local\":false"));
            write(&mut out, &format!(r#"{{"id":{id},"result":{{"active_local":false,"active_node_ids":["desk"],"outputs":[{{"kind":"node","id":"node:desk","node_id":"desk","online":true,"label":"Desk"}}]}}}}"#))?;
        } else if req.contains("\"method\":\"shutdown\"") {
            write(&mut out, &format!(r#"{{"id":{id},"result":null}}"#))?;
            return Ok(());
        } else if req.contains("\"method\":\"configure\"") {
            current = req.contains("\"region\":\"new\"");
            write(&mut out, &format!(r#"{{"id":{id},"result":null}}"#))?;
        } else if req.contains("\"method\":\"llm.chat\"") {
            if let Some((_, rest)) = req.split_once("\"stream_id\":\"") {
                let stream = rest.split('"').next().unwrap();
                write(&mut out, &format!(r#"{{"id":905,"method":"llm.delta","params":{{"stream_id":"{stream}","text":"Первое. "}}}}"#))?;
                assert!(read(&mut input)?.contains("\"result\":null"));
                write(&mut out, &format!(r#"{{"id":{id},"result":{{"text":"Первое. Второе."}}}}"#))?;
            } else {
                write(&mut out, &format!(r#"{{"id":{id},"result":"Целиком"}}"#))?;
            }
        } else if req.contains("\"method\":\"realtime.open\"") {
            write(&mut out, &format!(r#"{{"id":{id},"result":{current}}}"#))?;
        } else if req.contains("\"method\":\"tool\"") {
            if let Some((_, rest)) = req.split_once("\"ticket\":\"") {
                let ticket = rest.split('"').next().unwrap();
                write(&mut out, &format!(r#"{{"id":{id},"result":{{"deferred":true,"message":"accepted"}}}}"#))?;
                write(&mut out, &format!(r#"{{"id":902,"method":"dialog.complete","params":{{"ticket":"{ticket}","result":"17 GB"}}}}"#))?;
                continue;
            }
            write(&mut out, r#"{"id":900,"method":"music.spectrum","params":null}"#)?;
            let spectrum = read(&mut input)?;
            write(&mut out, r#"{"id":901,"method":"plugins.list","params":null}"#)?;
            let denied = read(&mut input)?;
            write(&mut out, r#"{"id":902,"method":"led.rgb.capabilities","params":null}"#)?;
            let leds = read(&mut input)?;
            write(&mut out, r#"{"id":903,"method":"led.rgb.set","params":{"zones":[[0,0,0],[0,0,0],[0,0,256]],"ttl_ms":100}}"#)?;
            let invalid = read(&mut input)?;
            write(&mut out, r#"{"id":904,"method":"led.rgb.release","params":null}"#)?;
            let release = read(&mut input)?;
            let allowed = req.contains("\"allowed\":true");
            let led_ok = if allowed {
                leds.contains("\"supported\"") && invalid.contains("invalid_rgb_frame") &&
                    release.contains("\"result\":false")
            } else {
                leds.contains("\"error\"") && invalid.contains("\"error\"") && release.contains("\"error\"")
            };
            let ok = led_ok && spectrum.contains("\"bands\"") && denied.contains("\"error\"") && req.contains("\"caller\"");
            write(&mut out, &format!(r#"{{"id":{id},"result":{ok}}}"#))?;
        } else {
            write(&mut out, &format!(r#"{{"id":{id},"result":true}}"#))?;
        }
    }
}
"##).unwrap();
        assert!(
            std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg(&source)
                .arg("-o")
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        let host = super::super::Host::new(dir.clone(), super::super::Hooks {
            voice_profile: Box::new(|_| Some("active".into())),
            voice_submit: Box::new(|id, profile, text| Ok(id == "fixture2" && profile == "active" && text == "test voice")),
            ..Default::default()
        });
        let manifest = Manifest {
            id: "fixture2".into(),
            api: 2,
            main: exe.file_name().unwrap().to_string_lossy().into(),
            permissions: vec!["spectrum".into(), "dialog.complete".into()],
            ..Default::default()
        };
        let process = Process::start(&manifest, &dir, Arc::downgrade(&host), Value::Null, Map::new())
            .await
            .unwrap();
        assert!(process.running());
        assert_eq!(process.request("probe.source", Value::Null, Duration::from_secs(3)).await.unwrap(), false);
        assert_eq!(process.request("probe.voice", Value::Null, Duration::from_secs(3)).await.unwrap(), false);
        let mut voice = manifest.clone();
        voice.kind = "rust".into();
        voice.provides = vec!["voice_input".into(), "stt".into()];
        voice.permissions = vec!["dialog".into(), "dialog.listen".into(), "voice_input".into()];
        let input = Process::start(&voice, &dir, Arc::downgrade(&host), json!({}), Map::new()).await.unwrap();
        assert_eq!(input.request("probe.voice", Value::Null, Duration::from_secs(3)).await.unwrap(), true);
        input.stop().await;
        assert_eq!(process.tools()[0]["name"], "ask_core");
        let reply = process
            .request("tool", json!({"name": "ask_core", "arguments": {}, "caller": "x"}), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(reply, true);
        assert_eq!(process.request("ping", Value::Null, Duration::from_secs(5)).await.unwrap(), true);
        let inbox = crate::deferred::Inbox::default();
        let _active = inbox.activate();
        let ack = inbox.backend("space?", process.call_tool("ask_core", "{}", None, None)).await;
        assert_eq!(ack.as_deref(), Some("accepted"));
        let input = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(crate::deferred::Action::Render { input, .. }) = inbox.poll(true) {
                    break input;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(&input).unwrap(), json!({"question":"space?", "result":"17 GB"}));
        let runtime = super::super::Runtime::Process(process.clone());
        assert_eq!(runtime.uninstall(2).await, Ok(()));
        process.stop().await;
        assert!(!process.running());
        // api 1 об удалении не спрашивают, а до остановленного api 2 просьба не доходит
        assert_eq!(runtime.uninstall(1).await, Ok(()));
        assert!(runtime.uninstall(2).await.is_err());
        // A new connection with the declared permission receives RGB capability
        // discovery, rejects malformed input and cannot release another owner.
        let mut allowed = manifest.clone();
        allowed.permissions.push(super::super::ring::PERMISSION.into());
        allowed.provides = vec!["llm".into(), "llm_stream".into()];
        let next = Process::start(&allowed, &dir, Arc::downgrade(&host), Value::Null, Map::new())
            .await.unwrap();
        let reply = next.request("tool", json!({"name":"ask_core","caller":"x","allowed":true}), Duration::from_secs(5))
            .await.unwrap();
        assert_eq!(reply, true);
        assert_eq!(next.chat(json!({}), None).await.unwrap(), "Целиком");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let reply = next.chat(json!({}), Some(&tx)).await.unwrap();
        assert_eq!(reply["text"], "Первое. Второе.");
        assert_eq!(rx.try_recv().unwrap(), "Первое. ");
        assert_eq!(rx.try_recv().unwrap(), "Второе.");
        assert!(rx.try_recv().is_err());
        let (_, stale) = next.peer().unwrap();
        next.stop().await;
        assert_eq!(stale.call("led.rgb.capabilities", Value::Null), Err("plugin_stopped".into()));

        #[cfg(unix)]
        audio_bridge_lifetime(&dir, manifest.clone()).await;
        capture_lifetime(&dir, manifest.clone()).await;
        mdns_lifetime(&dir, manifest.clone()).await;
        source_lifetime(&dir, manifest.clone()).await;
        volume_event_delivery(&dir, manifest.clone()).await;
        subscription_routing(&dir, manifest.clone()).await;
        // Reuse the fixture for the first start of a deferred network provider.
        settings_during_start(&dir, manifest).await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    async fn audio_bridge_lifetime(dir: &Path, mut manifest: Manifest) {
        use super::super::{Hooks, Host, Plugin, Runtime};
        use crate::{audio_tap as tap, bluetooth::AudioRole};
        let _guard = tap::TEST_LOCK.lock().await;
        let host = Host::new(dir.into(), Hooks::default());
        manifest.kind = "rust".into();
        manifest.provides = vec![tap::CAPABILITY_TAP.into(), tap::CAPABILITY_OUTPUTS.into()];
        manifest.permissions = vec![tap::PERMISSION.into()];
        let process = Process::start(&manifest, dir, Arc::downgrade(&host), Value::Null, Map::new()).await.unwrap();
        host.inner.lock().unwrap().plugins.insert(manifest.id.clone(), Plugin {
            manifest, dir:dir.into(),rt:Some(Runtime::Process(process.clone())),err:String::new(),
        });
        let wait = Duration::from_secs(3);
        let reply = process.request("probe.open", Value::Null, wait).await.unwrap();
        let path = Path::new(reply["result"]["socket"].as_str().unwrap());
        let _client = std::os::unix::net::UnixStream::connect(path).unwrap();
        let reply = process.request("probe.route", Value::Null, wait).await.unwrap();
        assert_eq!(reply["result"]["voice"]["tap"], true);
        tokio::time::timeout(wait, async {
            while tap::voice_route(AudioRole::Voice).local {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        let store = crate::settings::Store::open(dir.join("bridge-settings.json")).unwrap();
        let snap = crate::web::apply_bridge_output_command(&store, &host, &json!({"target":"node:desk"})).await.unwrap();
        assert_eq!(snap["active_ids"], json!(["node:desk"]));
        assert!(process.request("probe.exit", Value::Null, wait).await.is_err());
        tokio::time::timeout(wait, async {
            while tap::is_active() || path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        assert_eq!(tap::voice_route(AudioRole::Voice), tap::ChannelRoute::default());
        process.stop().await;
        assert!(host.audio_outputs_peer().is_none());
    }

    async fn capture_lifetime(dir: &Path, mut manifest: Manifest) {
        use super::super::{Hooks, Host, Plugin, PluginState, Runtime};
        let host = Host::new(dir.into(), Hooks::default());
        let wait = Duration::from_secs(8);
        manifest.kind = "rust".into();
        manifest.permissions = vec!["commands".into(), "dialog.capture".into()];
        let id = &manifest.id;
        let process = Process::start(&manifest, dir, Arc::downgrade(&host), Value::Null, Map::new()).await.unwrap();
        {
            let mut g = host.inner.lock().unwrap();
            g.state.insert(id.clone(), PluginState::default());
            g.plugins.insert(id.clone(), Plugin {
                manifest: manifest.clone(), dir: dir.into(), rt: Some(Runtime::Process(process.clone())), err: String::new(),
            });
        }
        let take = || process.request("probe.capture", Value::Null, wait);
        assert_eq!(take().await.unwrap(), false);
        host.set_dialog_capture_allowed(id, true).unwrap();
        assert_eq!(take().await.unwrap(), true);
        let old = process.peer().unwrap().1.runtime_id();
        assert_eq!(host.voice_captured_command("ход", "profile").await, Some((id.clone(), "ok".into())));
        assert!(process.request("probe.exit", Value::Null, wait).await.is_err());
        // No intervening voice command while the supervisor replaces the process.
        tokio::time::timeout(wait, async {
            while !process.peer().is_some_and(|(p, s)| s.runtime_id() != old && p.running()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert!(host.inner.lock().unwrap().capture.is_none());
        assert!(host.voice_captured_command("ход", "profile").await.is_none());
        assert!(!host.dialog_capture(id, old, "round", 60).unwrap());
        assert_eq!(take().await.unwrap(), true);
        host.dialog_release(id, old, None);
        assert!(host.voice_captured_command("ход", "profile").await.is_some());

        let pending = {
            let h = host.clone();
            tokio::spawn(async move { h.voice_captured_command("delay", "profile").await })
        };
        let data = dir.join("data");
        tokio::time::timeout(wait, async {
            while !data.join("in-flight").exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        // Reacquiring even the very same id cannot authorize the stale reply.
        host.set_dialog_capture_allowed(id, false).unwrap();
        host.set_dialog_capture_allowed(id, true).unwrap();
        let now = process.peer().unwrap().1.runtime_id();
        assert!(host.dialog_capture(id, now, "round", 60).unwrap());
        std::fs::write(data.join("continue"), "").unwrap();
        assert!(pending.await.unwrap().is_none());
        assert!(host.voice_captured_command("ход", "profile").await.is_some());
        host.stop(id).await;
        assert!(host.inner.lock().unwrap().capture.is_none());
    }

    async fn mdns_lifetime(dir: &Path, mut manifest: Manifest) {
        use super::super::{Hooks, Host, Plugin, Runtime};
        let store = crate::settings::Store::open(dir.join("mdns-test.json")).unwrap();
        let mdns = crate::mdns::MdnsResponder::new(store);
        let host = Host::new(dir.into(), Hooks { mdns: Some(mdns.clone()), ..Hooks::default() });
        let wait = Duration::from_secs(3);
        manifest.kind = "rust".into();
        for (permission, publish, crash) in [
            ("music.pcm", false, false), ("network", false, false),
            ("system.mdns", true, true), ("system.mdns", true, false),
        ] {
            manifest.permissions = vec![permission.into()];
            let process = Process::start(&manifest, dir, Arc::downgrade(&host), Value::Null, Map::new()).await.unwrap();
            host.inner.lock().unwrap().plugins.insert(manifest.id.clone(), Plugin {
                manifest: manifest.clone(), dir: dir.into(), rt: Some(Runtime::Process(process.clone())), err: String::new(),
            });
            let allowed = publish || permission == "network";
            assert_eq!(process.request("probe.mdns", Value::Null, wait).await.unwrap(), json!([allowed, publish]));
            assert_eq!(mdns.service_count(), usize::from(publish));
            host.publish_net_changed(mdns.net_status());
            if allowed {
                tokio::time::timeout(wait, async {
                    while process.request("probe.changes", Value::Null, wait).await.unwrap() != 1 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }).await.unwrap();
            } else {
                assert_eq!(process.request("probe.changes", Value::Null, wait).await.unwrap(), 0);
            }
            if crash {
                assert!(process.request("probe.exit", Value::Null, wait).await.is_err());
            } else {
                process.stop().await;
            }
            tokio::time::timeout(wait, async {
                while mdns.service_count() != 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.unwrap();
            if crash { process.stop().await; }
        }
    }

    async fn source_lifetime(dir: &Path, mut manifest: Manifest) {
        use super::super::{Hooks, Host};
        let host = Host::new(dir.into(), Hooks::default());
        manifest.kind = "rust".into();
        manifest.permissions = vec!["system.source".into()];
        let wait = Duration::from_secs(3);
        for crash in [true, false] {
            let process = Process::start(&manifest, dir, Arc::downgrade(&host), Value::Null, Map::new()).await.unwrap();
            assert_eq!(process.request("probe.source", Value::Null, wait).await.unwrap(), true);
            assert_eq!(host.source_status()["claimed"], manifest.id);
            if crash {
                assert!(process.request("probe.exit", Value::Null, wait).await.is_err());
            } else {
                process.stop().await;
            }
            tokio::time::timeout(wait, async {
                while host.source_status()["claimed"].is_string() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.unwrap();
            assert_eq!(host.source_status()["sources"], json!([]));
            if crash { process.stop().await; }
        }
    }

    async fn volume_event_delivery(dir: &Path, mut manifest: Manifest) {
        use super::super::{Hooks, Host, Plugin, Runtime};
        use crate::speakervol::plugin::{Request, State};
        let host = Host::new(dir.into(), Hooks {
            system_volume: Box::new(|request| {
                assert_eq!(request, Request::Set(35));
                Ok(State {percent:35, muted:false, ducked:false, changed:true})
            }),
            ..Hooks::default()
        });
        host.forward_volume_events();
        manifest.kind = "rust".into();
        manifest.permissions = vec!["system.volume".into()];
        let process = Process::start(&manifest, dir, Arc::downgrade(&host), Value::Null, Map::new()).await.unwrap();
        host.inner.lock().unwrap().plugins.insert(manifest.id.clone(), Plugin {
            manifest:manifest.clone(), dir:dir.into(), rt:Some(Runtime::Process(process.clone())), err:String::new(),
        });
        let unexpected = |_: &str| panic!("event sent to wrong plugin");
        host.push_event(Some("other"), "volume.changed", &["system.volume"], unexpected);
        host.push_event(None, "volume.changed", &["system.source"], unexpected);
        let permit = process.system_events.clone().try_acquire_many_owned(4).unwrap();
        host.push_event(None, "volume.changed", &["system.volume"], |_| Value::Null);
        drop(permit);
        let wait = Duration::from_secs(3);
        for _ in 0..2 {
            host.plugin_rpc(&manifest, "system.volume.set", json!({"percent":35,"origin":"dial"})).await.unwrap();
        }
        tokio::time::timeout(wait, async {
            loop {
                let count = process.request("probe.changes", Value::Null, wait).await.unwrap();
                if count != 0 {
                    assert_eq!(count, 1);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        process.stop().await;
        host.push_event(None, "volume.changed", &["system.volume"], unexpected);
    }

    async fn subscription_routing(dir: &Path, mut manifest: Manifest) {
        let host = super::super::Host::new(dir.into(), super::super::Hooks::default());
        manifest.provides = vec!["llm".into(), "llm_chatgpt".into()];
        manifest.settings = serde_json::from_value(json!([
            {"key":"use_chatgpt","type":"bool","default":false},
            {"key":"chatgpt_model","type":"text"}
        ])).unwrap();
        let process = Process::start(&manifest, dir, Arc::downgrade(&host), Value::Null, Map::new()).await.unwrap();
        host.inner.lock().unwrap().plugins.insert(manifest.id.clone(), super::super::Plugin {
            manifest: manifest.clone(), dir: dir.into(), rt: Some(super::super::Runtime::Process(process.clone())), err: String::new(),
        });
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools = crate::tools::Tools::new(host.clone(), store);
        let profile = crate::settings::Profile {
            mode: "classic".into(), llm_engine: manifest.id.clone(), llm_model: "plugin-model".into(),
            ..Default::default()
        };
        let settings = crate::settings::Settings::default();
        let query = || crate::llm::ask(&host, &settings, &profile, "sys", "test", &tools, vec![]);
        assert_eq!(query().await.unwrap(), "plugin reply");
        host.set_settings(&manifest.id, json!({"use_chatgpt":true,"chatgpt_model":" gpt-test "}).as_object().unwrap()).unwrap();
        let selected = crate::llm::subscription_profile(&host, &profile).unwrap();
        assert_eq!(selected.effective_llm_model(), "gpt-test");
        assert_eq!(selected.effective_llm_engine(), "chatgpt");
        assert_eq!(selected.effort, "low");
        assert_eq!(profile.effective_llm_model(), "plugin-model");
        assert!(query().await.unwrap_err().contains("Войдите в ChatGPT"));
        host.set_settings(&manifest.id, json!({"chatgpt_model":""}).as_object().unwrap()).unwrap();
        assert_eq!(crate::llm::subscription_profile(&host, &profile).unwrap().effective_llm_model(), crate::settings::BACKEND_MODELS[0]);
        host.set_settings(&manifest.id, json!({"use_chatgpt":false}).as_object().unwrap()).unwrap();
        assert_eq!(query().await.unwrap(), "plugin reply");
        process.stop().await;
    }

    async fn settings_during_start(dir: &Path, mut manifest: Manifest) {
        use super::super::{Hooks, Host, Plugin, Runtime, Setting};

        // The info hook runs after the settings snapshot, before the child is published.
        let owner = Arc::new(std::sync::OnceLock::<std::sync::Weak<Host>>::new());
        let target = owner.clone();
        let host = Host::new(dir.into(), Hooks {
            info: Box::new(move || {
                let host = target.get().unwrap().upgrade().unwrap();
                host.set_settings("fixture2", json!({"region":"new"}).as_object().unwrap()).unwrap();
                Value::Null
            }),
            ..Hooks::default()
        });
        owner.set(Arc::downgrade(&host)).unwrap();
        manifest.kind = "rust".into();
        manifest.permissions = vec!["network".into()];
        manifest.settings.push(Setting { key: "region".into(), kind: "text".into(), ..Default::default() });
        let id = manifest.id.clone();
        host.inner.lock().unwrap().plugins.insert(id.clone(), Plugin {
            manifest, dir: dir.into(), rt: None, err: String::new(),
        });
        host.set_settings(&id, json!({"region":"old"}).as_object().unwrap()).unwrap();
        host.start(&id).await;
        let runtime = host.inner.lock().unwrap().plugins[&id].rt.clone().unwrap();
        let Runtime::Process(process) = runtime else { panic!("expected RPC peer") };
        assert_eq!(process.request("realtime.open", Value::Null, Duration::from_secs(5)).await.unwrap(), true);
        process.stop().await;
        assert!(!process.running());
    }

    #[test]
    fn spoken_text_reaches_a_plugin_only_with_its_own_permission() {
        let turn = crate::session::UserTurnSnapshot {
            turn_id: 7, text: "напиши маме".into(), user_turns: 1, recent: vec!["привет".into()],
            turn_complete: true, user_finalized: true, since_last_user_chunk: Duration::ZERO, has_recent_input: true,
        };
        let mut plain = json!({"name": "send"});
        add_turn(&mut plain, &turn, None, false);
        assert_eq!(plain, json!({"name": "send", "user_turn_id": 7}));
        let mut full = json!({});
        add_turn(&mut full, &turn, None, true);
        assert_eq!(full, json!({"user_turn_id": 7, "recognized": false, "user_text": "напиши маме", "recent": ["привет"]}));
    }
}
