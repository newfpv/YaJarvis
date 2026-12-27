//! Минимальные хуки аудиомоста для Rust-плагинов `api: 2`
//! (`provides: ["audio_bridge"]`, `permissions: ["audio.bridge"]`).
//!
//! Без подключённого плагина `ACTIVE == false`: горячий путь стоит одно атомарное
//! чтение, локальный ALSA / Bluetooth / мультирум работают на 100% штатно.
//! Весь WebSocket-сервер, токены, узлы и UI-действия живут снаружи в плагине.

mod proto;

pub use proto::*;

use crate::bluetooth::AudioRole;
use proto::{InboundControl, decode_mic_pcm, parse_inbound_control, role_stream_name};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, watch};

const BRIDGE_QUEUE_CAP: usize = 96;
const DEFAULT_SYNC_BUFFER_US: i64 = 260_000;
const PCM_STEREO_48K_BPS: i64 = 192_000;

#[derive(Clone, Debug)]
struct WireMsg {
    msg_type: u8,
    payload: Vec<u8>,
}

struct State {
    owner: Option<String>,
    owner_session: u64,
    tx: Option<mpsc::Sender<WireMsg>>,
    default_voice: RoutePlan,
    default_cue: Option<RoutePlan>,
    default_music: RoutePlan,
    mic_origin: Option<RoutePlan>,
    dialog_voice: Option<RoutePlan>,
    session_music: Option<RoutePlan>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            owner: None,
            owner_session: 0,
            tx: None,
            default_voice: RoutePlan::default(),
            default_cue: None,
            default_music: RoutePlan::default(),
            mic_origin: None,
            dialog_voice: None,
            session_music: None,
        }
    }
}

impl State {
    fn reset_routes(&mut self) {
        self.tx = None;
        self.default_voice = RoutePlan::default();
        self.default_cue = None;
        self.default_music = RoutePlan::default();
        self.mic_origin = None;
        self.dialog_voice = None;
        self.session_music = None;
        SYNC_BUFFER_US.store(DEFAULT_SYNC_BUFFER_US, Ordering::Release);
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_VOICE_GEN: AtomicU64 = AtomicU64::new(1);
static ACTIVE_VOICE_GEN: AtomicU64 = AtomicU64::new(0);
static MUSIC_ACTIVE: AtomicBool = AtomicBool::new(false);
static MUSIC_PLAYING: AtomicBool = AtomicBool::new(false);
static VOICE_SEQ: AtomicU16 = AtomicU16::new(1);
static MUSIC_SEQ: AtomicU16 = AtomicU16::new(1);
static SYNC_BUFFER_US: AtomicI64 = AtomicI64::new(DEFAULT_SYNC_BUFFER_US);

fn clear_stream_flags() {
    ACTIVE.store(false, Ordering::Release);
    ACTIVE_VOICE_GEN.store(0, Ordering::Release);
    MUSIC_ACTIVE.store(false, Ordering::Release);
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

pub fn music_sync_buffer_us() -> i64 {
    if !ACTIVE.load(Ordering::Acquire) {
        return DEFAULT_SYNC_BUFFER_US;
    }
    SYNC_BUFFER_US.load(Ordering::Acquire).clamp(0, 600_000)
}

pub fn lead_sync_buffer_us() -> i64 {
    if !ACTIVE.load(Ordering::Acquire) {
        return DEFAULT_SYNC_BUFFER_US;
    }
    let b = SYNC_BUFFER_US.load(Ordering::Acquire);
    if b <= 0 {
        DEFAULT_SYNC_BUFFER_US
    } else {
        b.clamp(120_000, 600_000)
    }
}

fn state() -> &'static RwLock<State> {
    static STATE: OnceLock<RwLock<State>> = OnceLock::new();
    STATE.get_or_init(|| RwLock::new(State::default()))
}

fn read_state() -> RwLockReadGuard<'static, State> {
    state().read().unwrap_or_else(PoisonError::into_inner)
}

fn write_state() -> RwLockWriteGuard<'static, State> {
    state().write().unwrap_or_else(PoisonError::into_inner)
}

fn send_wire(msg_type: u8, payload: Vec<u8>) {
    let tx = read_state().tx.clone();
    if let Some(tx) = tx {
        let _ = tx.try_send(WireMsg { msg_type, payload });
    }
}

fn send_control(value: &Value) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec(value) {
        send_wire(MSG_CONTROL, bytes);
    }
}

pub fn resolve_voice_route(role: AudioRole) -> RoutePlan {
    if !ACTIVE.load(Ordering::Acquire) {
        return RoutePlan::default();
    }
    let g = read_state();
    if g.tx.is_none() {
        return RoutePlan::default();
    }
    let voice = g.dialog_voice.unwrap_or(g.default_voice);
    match role {
        AudioRole::Cue | AudioRole::SystemSound => g.default_cue.unwrap_or(voice),
        AudioRole::Voice | AudioRole::Music => voice,
    }
}

pub fn resolve_music_route() -> RoutePlan {
    if !ACTIVE.load(Ordering::Acquire) {
        return RoutePlan::default();
    }
    let g = read_state();
    if g.tx.is_none() {
        return RoutePlan::default();
    }
    g.session_music.unwrap_or(g.default_music)
}

fn is_dialog_continuation(source: &str) -> bool {
    matches!(source, "ready" | "after_reply" | "interrupt" | "resume")
}

pub fn on_dialog_start(source: &str) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    {
        let mut g = write_state();
        if !is_dialog_continuation(source) {
            if source == "удалённый микрофон" {
                g.dialog_voice = g.mic_origin.take();
            } else {
                // Локальная активация никогда не должна наследовать маршрут от удалённого микрофона.
                g.mic_origin = None;
                g.dialog_voice = None;
            }
        }
    }
    send_control(&json!({"type": "dialog", "state": "listening", "source": source}));
}

pub fn on_dialog_state(dialog_state: &str) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    send_control(&json!({"type": "dialog", "state": dialog_state}));
}

pub fn on_dialog_end() {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    {
        let mut g = write_state();
        g.mic_origin = None;
        g.dialog_voice = None;
    }
    send_control(&json!({"type": "dialog", "state": "ended"}));
}

pub fn on_music_state(playing: bool) {
    MUSIC_PLAYING.store(playing, Ordering::Release);
    send_control(&json!({"type": "music_state", "playing": playing}));
}

pub fn on_station_name(name: &str) {
    send_control(&json!({"type": "station_info", "name": name}));
}

pub fn on_house_outputs(house: &Value) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    send_control(&json!({"type": "house_outputs", "house": house}));
}

pub fn send_house_error(node_id: &str, message: &str) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    send_control(&json!({
        "type": "house_error",
        "node_id": node_id,
        "message": message,
    }));
}

/// Открывает голосовой поток и возвращает его поколение.
/// Поколение передаётся в [`send_voice_stop`], чтобы позднее завершение
/// прерванного потока не могло закрыть уже начатый следующий ответ.
pub fn send_voice_start(role: AudioRole, rate: usize) -> u64 {
    if !ACTIVE.load(Ordering::Acquire) {
        return 0;
    }
    let generation = NEXT_VOICE_GEN.fetch_add(1, Ordering::Relaxed);
    ACTIVE_VOICE_GEN.store(generation, Ordering::Release);
    let (stream, _) = role_stream_name(role);
    send_control(&json!({
        "type": "stream_start",
        "stream": stream,
        "rate": rate,
        "channels": 1,
    }));
    generation
}

pub fn send_voice_pcm(role: AudioRole, rate: usize, pcm_le: &[u8]) {
    if !ACTIVE.load(Ordering::Acquire) || pcm_le.is_empty() {
        return;
    }
    let (_, kind) = role_stream_name(role);
    let rate_u16 = rate.clamp(8000, u16::MAX as usize) as u16;
    for chunk in pcm_le.chunks(MAX_FRAME_PAYLOAD) {
        let seq = VOICE_SEQ.fetch_add(1, Ordering::Relaxed);
        send_wire(MSG_AUDIO, encode_audio_frame(kind, 0, 1, rate_u16, seq, chunk));
    }
}

pub fn send_voice_stop(role: AudioRole, generation: u64) {
    if generation == 0
        || ACTIVE_VOICE_GEN
            .compare_exchange(generation, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return;
    }
    let (stream, _) = role_stream_name(role);
    send_control(&json!({"type": "stream_stop", "stream": stream}));
}

pub fn send_music_pcm_at(pcm_stereo_48k_le: &[u8], at_us: i64) {
    if !ACTIVE.load(Ordering::Acquire) || pcm_stereo_48k_le.is_empty() {
        return;
    }
    let started = !MUSIC_ACTIVE.swap(true, Ordering::AcqRel);
    if started {
        send_control(&json!({
            "type": "stream_start",
            "stream": "music",
            "rate": 48000,
            "channels": 2,
        }));
    }
    let mut first = started;
    let mut offset = 0usize;
    for chunk in pcm_stereo_48k_le.chunks(MAX_FRAME_PAYLOAD) {
        let seq = MUSIC_SEQ.fetch_add(1, Ordering::Relaxed);
        let flags = if first { FLAG_STREAM_START } else { 0 };
        first = false;
        let chunk_at = if at_us > 0 {
            at_us.saturating_add((offset as i64 * 1_000_000) / PCM_STEREO_48K_BPS)
        } else {
            0
        };
        send_wire(
            MSG_AUDIO,
            encode_audio_frame_at(KIND_MUSIC, flags, 2, 48000, seq, chunk_at, chunk),
        );
        offset += chunk.len();
    }
}

pub fn send_music_stop() {
    if !MUSIC_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    send_control(&json!({"type": "stream_stop", "stream": "music"}));
}

pub struct MusicSyncPacer {
    next: i64,
    queue: std::collections::VecDeque<(i64, Vec<u8>, bool)>,
}

impl MusicSyncPacer {
    pub fn new() -> Self {
        let buf = music_sync_buffer_us().clamp(0, 600_000);
        Self {
            next: crate::multiroom::us() + buf,
            queue: Default::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    async fn pace_slot(&mut self, byte_len: usize) -> (i64, i64) {
        let buf = music_sync_buffer_us().clamp(0, 600_000);
        let at = self.next.max(crate::multiroom::us() + buf - 60_000);
        self.next = at + (byte_len as i64 * 1_000_000) / PCM_STEREO_48K_BPS;
        crate::multiroom::wait_until(at - buf).await;
        (at, buf)
    }

    pub async fn push(
        &mut self,
        bytes: &[u8],
        eq: &mut crate::mp3_stream::Eq,
        mono: bool,
        send_vqe_ref: bool,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> std::io::Result<()> {
        let (at, buf) = self.pace_slot(bytes.len()).await;
        let route = resolve_music_route();
        if route.send_bridge {
            send_music_pcm_at(bytes, at);
        }
        let local_data = if !route.play_local {
            vec![0; bytes.len() / if mono { 2 } else { 1 }]
        } else {
            eq.refresh();
            let mut out = Vec::with_capacity(bytes.len() / if mono { 2 } else { 1 });
            for x in bytes.chunks_exact(4) {
                let l = i16::from_le_bytes([x[0], x[1]]) as f32;
                let r = i16::from_le_bytes([x[2], x[3]]) as f32;
                let (l, r) = eq.process(l, r);
                if mono {
                    out.extend_from_slice(&(((l + r) * 0.5) as i16).to_le_bytes());
                } else {
                    out.extend_from_slice(&(l as i16).to_le_bytes());
                    out.extend_from_slice(&(r as i16).to_le_bytes());
                }
            }
            out
        };
        self.queue.push_back((at, local_data, send_vqe_ref && route.play_local));
        while self
            .queue
            .front()
            .is_some_and(|(t, _, _)| *t <= self.next - buf)
        {
            self.output_one(writer).await?;
        }
        Ok(())
    }

    pub async fn push_remote_only(&mut self, bytes: &[u8]) {
        let (at, _) = self.pace_slot(bytes.len()).await;
        if resolve_music_route().send_bridge {
            send_music_pcm_at(bytes, at);
        }
    }

    pub async fn output_one(&mut self, writer: &mut (impl tokio::io::AsyncWrite + Unpin)) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt;
        if let Some((at, mut data, send_ref)) = self.queue.pop_front() {
            crate::multiroom::wait_until(at).await;
            if !resolve_music_route().play_local {
                data.fill(0);
            } else if send_ref {
                crate::audio::send_vqe_ref_stereo_48k(&data);
            }
            tokio::time::timeout(Duration::from_secs(2), writer.write_all(&data)).await??;
        }
        Ok(())
    }

    pub async fn finish(&mut self, writer: &mut (impl tokio::io::AsyncWrite + Unpin)) -> std::io::Result<()> {
        while !self.queue.is_empty() {
            self.output_one(writer).await?;
        }
        Ok(())
    }
}

fn handle_inbound_control(
    payload: &[u8],
    action: &Arc<dyn Fn(ControlAction) + Send + Sync>,
) {
    let Some(msg) = parse_inbound_control(payload) else {
        return;
    };
    match msg {
        InboundControl::Defaults { sync_buffer_ms, voice, cue, music } => {
            if let Some(ms) = sync_buffer_ms {
                SYNC_BUFFER_US.store((ms.min(600) as i64) * 1000, Ordering::Release);
            }
            let mut g = write_state();
            if let Some(voice) = voice {
                g.default_voice = voice;
            }
            if let Some(cue_opt) = cue {
                g.default_cue = cue_opt;
            }
            if let Some(music) = music {
                g.default_music = music;
            }
        }
        InboundControl::MicRoute { voice, music: _ } => {
            write_state().mic_origin = Some(voice);
        }
        InboundControl::SessionMusic { sync_buffer_ms, auto, music } => {
            if let Some(ms) = sync_buffer_ms {
                SYNC_BUFFER_US.store((ms.min(600) as i64) * 1000, Ordering::Release);
            }
            let mut g = write_state();
            if auto {
                g.session_music = None;
            } else if let Some(music) = music {
                g.session_music = Some(music);
            }
        }
        InboundControl::ClockPing { id } => {
            send_control(&json!({
                "type": "clock_pong",
                "id": id,
                "core_us": crate::multiroom::us(),
            }));
        }
        InboundControl::HouseRefresh => {
            on_house_outputs(&crate::multiroom::house::physical_snapshot());
        }
        InboundControl::Action(act) => action(act),
    }
}

pub struct Session {
    session_id: u64,
    plugin_id: String,
    sock_dir: PathBuf,
    cancel: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.cancel.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let mut g = write_state();
        if g.owner_session == self.session_id && g.owner.as_deref() == Some(self.plugin_id.as_str()) {
            g.owner = None;
            g.owner_session = 0;
            g.reset_routes();
            clear_stream_flags();
        }
        drop(g);
        let _ = std::fs::remove_dir_all(&self.sock_dir);
    }
}

#[cfg(unix)]
fn create_private_socket_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = std::env::temp_dir().join(format!("jarvis-ab-{}", crate::settings::rand_hex(8)));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("Не удалось создать каталог сокета аудиомоста: {e}"))?;
    let meta = std::fs::symlink_metadata(&dir)
        .map_err(|e| format!("Не удалось проверить каталог сокета аудиомоста: {e}"))?;
    if !meta.file_type().is_dir() || (meta.permissions().mode() & 0o077) != 0 {
        let _ = std::fs::remove_dir_all(&dir);
        return Err("Небезопасные права каталога сокета аудиомоста".into());
    }
    Ok(dir)
}

pub fn open(
    plugin_id: &str,
    feed_mic: Arc<dyn Fn(Vec<i16>) + Send + Sync>,
    action: Arc<dyn Fn(ControlAction) + Send + Sync>,
) -> Result<(Session, String), String> {
    #[cfg(not(unix))]
    {
        let _ = (plugin_id, feed_mic, action);
        Err("Аудиомост доступен только на Linux/Unix".into())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::UnixListener,
        };

        let mut g = write_state();
        if let Some(existing) = g.owner.as_deref()
            && existing != plugin_id
        {
            return Err(format!("Аудиомост уже занят плагином «{existing}»"));
        }
        // Каталог с правами 0700 создаётся атомарно до bind(), исключая окно TOCTOU.
        let sock_dir = create_private_socket_dir()?;
        let sock_path = sock_dir.join("bridge.sock");
        let listener = match UnixListener::bind(&sock_path) {
            Ok(l) => l,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&sock_dir);
                return Err(format!("Не удалось открыть сокет аудиомоста: {e}"));
            }
        };
        let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
        let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        g.owner = Some(plugin_id.to_string());
        g.owner_session = session_id;
        g.reset_routes();
        clear_stream_flags();
        drop(g);

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let owner_id = plugin_id.to_string();
        let sock_str = sock_path.to_string_lossy().into_owned();
        let task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => break,
                    res = listener.accept() => res,
                };
                let Ok((stream, _)) = accepted else {
                    continue;
                };
                let (mut reader, mut writer) = stream.into_split();
                let (tx, mut rx) = mpsc::channel::<WireMsg>(BRIDGE_QUEUE_CAP);
                {
                    let mut g = write_state();
                    if g.owner_session != session_id || g.owner.as_deref() != Some(owner_id.as_str()) {
                        break;
                    }
                    g.reset_routes();
                    g.tx = Some(tx);
                    ACTIVE.store(true, Ordering::Release);
                }
                send_control(&json!({
                    "type": "music_state",
                    "playing": MUSIC_PLAYING.load(Ordering::Acquire),
                }));
                on_station_name(&crate::multiroom::house::local_name());
                let initial_house = crate::multiroom::house::physical_snapshot();
                on_house_outputs(&initial_house);
                let mut last_house_json = initial_house.to_string();
                let mut cancel_h = cancel_rx.clone();
                let house_watch_task = tokio::spawn(async move {
                    let mut tick = tokio::time::interval(Duration::from_secs(3));
                    tick.tick().await;
                    loop {
                        tokio::select! {
                            biased;
                            _ = cancel_h.changed() => break,
                            _ = tick.tick() => {}
                        }
                        if !ACTIVE.load(Ordering::Acquire) {
                            break;
                        }
                        let snap = crate::multiroom::house::physical_snapshot();
                        let s = snap.to_string();
                        if s != last_house_json {
                            last_house_json = s;
                            on_house_outputs(&snap);
                        }
                    }
                });

                let mut cancel_w = cancel_rx.clone();
                let write_task = tokio::spawn(async move {
                    loop {
                        let msg = tokio::select! {
                            biased;
                            _ = cancel_w.changed() => break,
                            m = rx.recv() => match m {
                                Some(m) => m,
                                None => break,
                            },
                        };
                        let total = 1usize + msg.payload.len();
                        if total > MAX_WIRE_LEN {
                            continue;
                        }
                        if writer.write_u32_le(total as u32).await.is_err()
                            || writer.write_u8(msg.msg_type).await.is_err()
                            || writer.write_all(&msg.payload).await.is_err()
                            || writer.flush().await.is_err()
                        {
                            break;
                        }
                    }
                });

                let mut cancel_r = cancel_rx.clone();
                loop {
                    let len_res = tokio::select! {
                        biased;
                        _ = cancel_r.changed() => break,
                        r = reader.read_u32_le() => r,
                    };
                    let Ok(frame_len) = len_res else { break };
                    let frame_len = frame_len as usize;
                    if frame_len == 0 || frame_len > MAX_WIRE_LEN {
                        break;
                    }
                    let mut buf = vec![0u8; frame_len];
                    if reader.read_exact(&mut buf).await.is_err() {
                        break;
                    }
                    let msg_type = buf[0];
                    let payload = &buf[1..];
                    match msg_type {
                        MSG_AUDIO => {
                            if let Some(pcm) = decode_mic_pcm(payload) {
                                feed_mic(pcm);
                            }
                        }
                        MSG_CONTROL => handle_inbound_control(payload, &action),
                        _ => {}
                    }
                }

                house_watch_task.abort();
                write_task.abort();
                let mut g = write_state();
                if g.owner_session == session_id && g.owner.as_deref() == Some(owner_id.as_str()) {
                    g.reset_routes();
                    clear_stream_flags();
                }
                if *cancel_rx.borrow() {
                    break;
                }
            }
        });

        Ok((
            Session {
                session_id,
                plugin_id: plugin_id.to_string(),
                sock_dir,
                cancel: cancel_tx,
                task: Some(task),
            },
            sock_str,
        ))
    }
}

#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn lock_tests() -> tokio::sync::MutexGuard<'static, ()> {
        TEST_LOCK.blocking_lock()
    }

    #[test]
    fn route_defaults_source_aware_and_session_drop_restores_local() {
        let _guard = lock_tests();
        assert_eq!(
            resolve_voice_route(AudioRole::Voice),
            RoutePlan { play_local: true, send_bridge: false, sync_timed: false }
        );
        let (tx, mut rx) = mpsc::channel(BRIDGE_QUEUE_CAP);
        {
            let mut g = write_state();
            g.owner = Some("t-bridge".into());
            g.reset_routes();
            g.tx = Some(tx);
            ACTIVE.store(true, Ordering::Release);
        }

        let noop: Arc<dyn Fn(ControlAction) + Send + Sync> = Arc::new(|_| {});
        handle_inbound_control(
            br#"{"type":"defaults","sync_buffer_ms":300,"voice":{"local":true,"bridge":false},"music":{"local":true,"bridge":false}}"#,
            &noop,
        );
        assert_eq!(music_sync_buffer_us(), 300_000);
        // Station mic -> local only.
        on_dialog_start("слово");
        assert_eq!(
            resolve_voice_route(AudioRole::Voice),
            RoutePlan { play_local: true, send_bridge: false, sync_timed: false }
        );
        on_dialog_end();

        // Remote mic -> remote voice reply; music follows explicit defaults/session_music only.
        handle_inbound_control(
            br#"{"type":"mic_route","voice":{"local":false,"bridge":true},"music":{"local":false,"bridge":true,"sync_timed":true}}"#,
            &noop,
        );
        on_dialog_start("удалённый микрофон");
        assert_eq!(
            resolve_voice_route(AudioRole::Voice),
            RoutePlan { play_local: false, send_bridge: true, sync_timed: false }
        );
        // Continuation events within the same dialog must keep the active remote route
        // even after mic_origin expires or is cleared.
        write_state().mic_origin = None;
        for cont in ["ready", "after_reply", "interrupt", "resume"] {
            on_dialog_start(cont);
            assert_eq!(
                resolve_voice_route(AudioRole::Voice),
                RoutePlan { play_local: false, send_bridge: true, sync_timed: false },
                "route must persist across continuation source={cont}"
            );
        }
        // A fresh local wake resets back to default (local).
        on_dialog_start("слово");
        assert_eq!(
            resolve_voice_route(AudioRole::Voice),
            RoutePlan { play_local: true, send_bridge: false, sync_timed: false }
        );
        handle_inbound_control(
            br#"{"type":"mic_route","voice":{"local":false,"bridge":true},"music":{"local":false,"bridge":true,"sync_timed":true}}"#,
            &noop,
        );
        on_dialog_start("удалённый микрофон");
        assert_eq!(
            resolve_voice_route(AudioRole::Voice),
            RoutePlan { play_local: false, send_bridge: true, sync_timed: false }
        );
        assert_eq!(
            resolve_music_route(),
            RoutePlan { play_local: true, send_bridge: false, sync_timed: false }
        );
        handle_inbound_control(
            br#"{"type":"session_music","local":false,"bridge":true,"sync_timed":true}"#,
            &noop,
        );
        assert_eq!(
            resolve_music_route(),
            RoutePlan { play_local: false, send_bridge: true, sync_timed: true }
        );
        on_dialog_end();

        // Clock ping produces clock_pong immediately.
        while rx.try_recv().is_ok() {}
        handle_inbound_control(br#"{"type":"clock_ping","id":42}"#, &noop);
        let pong_msg = rx.try_recv().unwrap();
        assert_eq!(pong_msg.msg_type, MSG_CONTROL);
        let pong: Value = serde_json::from_slice(&pong_msg.payload).unwrap();
        assert_eq!(pong["type"], "clock_pong");
        assert_eq!(pong["id"], 42);
        assert!(pong["core_us"].as_i64().unwrap_or(0) >= 0);

        // Stale voice stop cannot close a newer voice stream.
        while rx.try_recv().is_ok() {}
        let g1 = send_voice_start(AudioRole::Voice, 48000);
        let g2 = send_voice_start(AudioRole::Voice, 48000);
        assert!(g1 > 0 && g2 > g1);
        send_voice_stop(AudioRole::Voice, g1);
        let mut saw_stop = false;
        while let Ok(msg) = rx.try_recv() {
            if msg.msg_type == MSG_CONTROL {
                let ev: Value = serde_json::from_slice(&msg.payload).unwrap();
                if ev["type"] == "stream_stop" {
                    saw_stop = true;
                }
            }
        }
        assert!(!saw_stop);
        send_voice_stop(AudioRole::Voice, g2);
        let stop_msg = rx.try_recv().unwrap();
        let stop_ev: Value = serde_json::from_slice(&stop_msg.payload).unwrap();
        assert_eq!(stop_ev["type"], "stream_stop");

        // Drop clears everything cleanly back to local.
        {
            let mut g = write_state();
            g.owner = None;
            g.reset_routes();
            clear_stream_flags();
        }
        assert_eq!(
            resolve_voice_route(AudioRole::Voice),
            RoutePlan { play_local: true, send_bridge: false, sync_timed: false }
        );
        assert_eq!(
            resolve_music_route(),
            RoutePlan { play_local: true, send_bridge: false, sync_timed: false }
        );
        assert_eq!(music_sync_buffer_us(), DEFAULT_SYNC_BUFFER_US);
    }

    #[test]
    fn inbound_control_dispatches_trigger_cancel_and_valid_media_only() {
        let _guard = lock_tests();
        let events = Arc::new(Mutex::new(Vec::<ControlAction>::new()));
        let cb_events = events.clone();
        let cb: Arc<dyn Fn(ControlAction) + Send + Sync> = Arc::new(move |act| {
            cb_events.lock().unwrap().push(act);
        });

        handle_inbound_control(br#"{"type":"trigger","source":"pc-1"}"#, &cb);
        handle_inbound_control(r#"{"type":"cancel","reason":"кнопка ПК"}"#.as_bytes(), &cb);
        handle_inbound_control(br#"{"type":"cancel"}"#, &cb);
        handle_inbound_control(br#"{"type":"media","action":"play_pause"}"#, &cb);
        handle_inbound_control(br#"{"type":"media","action":"next"}"#, &cb);
        handle_inbound_control(br#"{"type":"media","action":"prev"}"#, &cb);
        handle_inbound_control(br#"{"type":"media","action":"delete_all"}"#, &cb);
        handle_inbound_control(br#"{"type":"media"}"#, &cb);

        assert_eq!(
            events.lock().unwrap().as_slice(),
            &[
                ControlAction::Trigger("pc-1".into()),
                ControlAction::Cancel("кнопка ПК".into()),
                ControlAction::Cancel("удалённая кнопка".into()),
                ControlAction::Media("play_pause".into()),
                ControlAction::Media("next".into()),
                ControlAction::Media("prev".into()),
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_roundtrip_mic_trigger_audio_and_drop() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::UnixStream,
        };

        let _guard = TEST_LOCK.lock().await;
        MUSIC_PLAYING.store(false, Ordering::Release);
        let mic_frames = Arc::new(Mutex::new(Vec::<Vec<i16>>::new()));
        let triggers = Arc::new(Mutex::new(Vec::<ControlAction>::new()));
        let mic_cb = mic_frames.clone();
        let trig_cb = triggers.clone();

        let (session, path) = open(
            "audio-bridge-test",
            Arc::new(move |pcm| mic_cb.lock().unwrap().push(pcm)),
            Arc::new(move |act| trig_cb.lock().unwrap().push(act)),
        )
        .unwrap();

        let sock_path = std::path::Path::new(&path);
        let parent_dir = sock_path.parent().unwrap().to_path_buf();
        let dir_mode = std::fs::symlink_metadata(&parent_dir).unwrap().permissions().mode();
        assert_eq!(dir_mode & 0o077, 0, "socket parent dir must be private (0700)");

        let mut sock = UnixStream::connect(&path).await.unwrap();
        for _ in 0..40 {
            if ACTIVE.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ACTIVE.load(Ordering::Acquire));

        async fn recv_frame(sock: &mut UnixStream) -> (u8, Vec<u8>) {
            let len = sock.read_u32_le().await.unwrap() as usize;
            let mut buf = vec![0u8; len];
            sock.read_exact(&mut buf).await.unwrap();
            (buf[0], buf[1..].to_vec())
        }

        async fn recv_control_type(sock: &mut UnixStream, wanted: &str) -> Value {
            for _ in 0..32 {
                let (msg_type, payload) = recv_frame(sock).await;
                if msg_type == MSG_CONTROL {
                    let ev: Value = serde_json::from_slice(&payload).unwrap();
                    if ev["type"].as_str() == Some(wanted) {
                        return ev;
                    }
                }
            }
            panic!("did not receive control event {wanted}");
        }

        let ev0 = recv_control_type(&mut sock, "music_state").await;
        assert_eq!(ev0["playing"], false);

        let pcm: Vec<u8> = (0i16..160).flat_map(|s| s.to_le_bytes()).collect();
        let frame = encode_audio_frame(KIND_MIC, 0x01, 1, 16000, 1, &pcm);
        sock.write_u32_le((1 + frame.len()) as u32).await.unwrap();
        sock.write_u8(MSG_AUDIO).await.unwrap();
        sock.write_all(&frame).await.unwrap();

        let trig = br#"{"type":"trigger","source":"pc-test"}"#;
        sock.write_u32_le((1 + trig.len()) as u32).await.unwrap();
        sock.write_u8(MSG_CONTROL).await.unwrap();
        sock.write_all(trig).await.unwrap();
        sock.flush().await.unwrap();

        for _ in 0..40 {
            if !mic_frames.lock().unwrap().is_empty() && !triggers.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(mic_frames.lock().unwrap().len(), 1);
        assert_eq!(mic_frames.lock().unwrap()[0].len(), 160);
        assert_eq!(
            triggers.lock().unwrap().as_slice(),
            &[ControlAction::Trigger("pc-test".to_string())]
        );

        let voice_gen = send_voice_start(AudioRole::Cue, 48000);
        send_voice_pcm(AudioRole::Cue, 48000, &pcm);
        send_voice_stop(AudioRole::Cue, voice_gen);

        let _ev1 = recv_control_type(&mut sock, "stream_start").await;

        let mut got_cue = false;
        let mut got_stop = false;
        for _ in 0..32 {
            let (msg_type, payload) = recv_frame(&mut sock).await;
            if msg_type == MSG_AUDIO && payload.first().copied() == Some(KIND_CUE) {
                got_cue = true;
            } else if msg_type == MSG_CONTROL {
                let ev: Value = serde_json::from_slice(&payload).unwrap();
                if ev["type"].as_str() == Some("stream_stop") {
                    got_stop = true;
                    break;
                }
            }
        }
        assert!(got_cue);
        assert!(got_stop);

        drop(session);
        assert!(!ACTIVE.load(Ordering::Acquire));
        assert!(!sock_path.exists());
        assert!(!parent_dir.exists());
    }

    #[test]
    fn matrix_stale_mic_origin_cannot_leak_after_end_or_local_wake() {
        let _guard = lock_tests();
        let (tx, _rx) = mpsc::channel(BRIDGE_QUEUE_CAP);
        {
            let mut g = write_state();
            g.owner = Some("t-matrix".into());
            g.owner_session = 100;
            g.reset_routes();
            g.tx = Some(tx);
            ACTIVE.store(true, Ordering::Release);
        }
        let noop: Arc<dyn Fn(ControlAction) + Send + Sync> = Arc::new(|_| {});

        // 1) Remote mic_route followed by local wake ("слово" / panel button) drops mic_origin.
        handle_inbound_control(
            br#"{"type":"mic_route","voice":{"local":false,"bridge":true}}"#,
            &noop,
        );
        on_dialog_start("слово");
        assert_eq!(resolve_voice_route(AudioRole::Voice), RoutePlan::default());
        assert!(read_state().mic_origin.is_none());
        on_dialog_end();

        // 2) Remote mic_route followed by dialog_end without start drops mic_origin.
        handle_inbound_control(
            br#"{"type":"mic_route","voice":{"local":false,"bridge":true}}"#,
            &noop,
        );
        on_dialog_end();
        assert!(read_state().mic_origin.is_none());
        on_dialog_start("кнопка в настройках");
        assert_eq!(resolve_voice_route(AudioRole::Voice), RoutePlan::default());
        on_dialog_end();

        // 3) Remote mic_route is consumed once on "удалённый микрофон".
        handle_inbound_control(
            br#"{"type":"mic_route","voice":{"local":false,"bridge":true}}"#,
            &noop,
        );
        on_dialog_start("удалённый микрофон");
        assert_eq!(
            resolve_voice_route(AudioRole::Voice),
            RoutePlan { play_local: false, send_bridge: true, sync_timed: false }
        );
        assert!(read_state().mic_origin.is_none());
        on_dialog_end();
        // Second remote dialog without a new mic_route falls back to default (local).
        on_dialog_start("удалённый микрофон");
        assert_eq!(resolve_voice_route(AudioRole::Voice), RoutePlan::default());
        on_dialog_end();

        // 4) Sync buffer clamping for music and multiroom lead.
        handle_inbound_control(br#"{"type":"defaults","sync_buffer_ms":9999}"#, &noop);
        assert_eq!(music_sync_buffer_us(), 600_000);
        assert_eq!(lead_sync_buffer_us(), 600_000);
        handle_inbound_control(br#"{"type":"defaults","sync_buffer_ms":0}"#, &noop);
        assert_eq!(music_sync_buffer_us(), 0);
        assert_eq!(lead_sync_buffer_us(), DEFAULT_SYNC_BUFFER_US);
        handle_inbound_control(br#"{"type":"defaults","sync_buffer_ms":50}"#, &noop);
        assert_eq!(music_sync_buffer_us(), 50_000);
        assert_eq!(lead_sync_buffer_us(), 120_000);

        // 5) session_music override and auto reset.
        handle_inbound_control(
            br#"{"type":"defaults","music":{"local":true,"bridge":true,"sync_timed":false}}"#,
            &noop,
        );
        handle_inbound_control(
            br#"{"type":"session_music","local":false,"bridge":true,"sync_timed":true}"#,
            &noop,
        );
        assert_eq!(
            resolve_music_route(),
            RoutePlan { play_local: false, send_bridge: true, sync_timed: true }
        );
        handle_inbound_control(br#"{"type":"session_music","auto":true}"#, &noop);
        assert_eq!(
            resolve_music_route(),
            RoutePlan { play_local: true, send_bridge: true, sync_timed: false }
        );

        // 6) Rejecting both outputs off never blackholes audio.
        handle_inbound_control(
            br#"{"type":"defaults","voice":{"local":false,"bridge":false},"music":{"local":false,"bridge":false}}"#,
            &noop,
        );
        assert_eq!(resolve_voice_route(AudioRole::Voice), RoutePlan::default());
        assert_eq!(resolve_music_route(), RoutePlan::default());

        // 7) Cue/SystemSound follow voice when unset, and obey explicit "cue" route independently.
        handle_inbound_control(
            br#"{"type":"mic_route","voice":{"local":false,"bridge":true}}"#,
            &noop,
        );
        on_dialog_start("удалённый микрофон");
        let remote_only = RoutePlan { play_local: false, send_bridge: true, sync_timed: false };
        assert_eq!(resolve_voice_route(AudioRole::Voice), remote_only);
        assert_eq!(resolve_voice_route(AudioRole::Cue), remote_only);
        assert_eq!(resolve_voice_route(AudioRole::SystemSound), remote_only);

        handle_inbound_control(
            br#"{"type":"defaults","cue":{"local":true,"bridge":false}}"#,
            &noop,
        );
        assert_eq!(resolve_voice_route(AudioRole::Voice), remote_only);
        assert_eq!(resolve_voice_route(AudioRole::Cue), RoutePlan::default());
        assert_eq!(resolve_voice_route(AudioRole::SystemSound), RoutePlan::default());
        on_dialog_end();

        // Setting cue=null resets cue routing back to following voice.
        handle_inbound_control(br#"{"type":"defaults","cue":null}"#, &noop);
        handle_inbound_control(
            br#"{"type":"defaults","voice":{"local":false,"bridge":true}}"#,
            &noop,
        );
        assert_eq!(resolve_voice_route(AudioRole::Cue), remote_only);
        assert_eq!(resolve_voice_route(AudioRole::SystemSound), remote_only);

        handle_inbound_control(
            br#"{"type":"defaults","voice":{"local":true,"bridge":false},"cue":{"local":false,"bridge":true}}"#,
            &noop,
        );
        assert_eq!(resolve_voice_route(AudioRole::Voice), RoutePlan::default());
        assert_eq!(resolve_voice_route(AudioRole::Cue), remote_only);
        assert_eq!(resolve_voice_route(AudioRole::SystemSound), remote_only);

        let mut g = write_state();
        g.owner = None;
        g.owner_session = 0;
        g.reset_routes();
        clear_stream_flags();
        assert_eq!(resolve_voice_route(AudioRole::Cue), RoutePlan::default());
    }

    #[test]
    fn matrix_music_framing_and_voice_stop_idempotency() {
        let _guard = lock_tests();
        let (tx, mut rx) = mpsc::channel(BRIDGE_QUEUE_CAP);
        {
            let mut g = write_state();
            g.owner = Some("t-framing".into());
            g.owner_session = 101;
            g.reset_routes();
            g.tx = Some(tx);
            ACTIVE.store(true, Ordering::Release);
            MUSIC_ACTIVE.store(false, Ordering::Release);
        }

        // First music chunk emits stream_start + FLAG_STREAM_START + timestamp.
        let chunk = vec![0u8; 4096];
        send_music_pcm_at(&chunk, 500_000);
        let ev_start = rx.try_recv().unwrap();
        assert_eq!(ev_start.msg_type, MSG_CONTROL);
        let v_start: Value = serde_json::from_slice(&ev_start.payload).unwrap();
        assert_eq!(v_start["type"], "stream_start");
        assert_eq!(v_start["stream"], "music");
        let f1 = rx.try_recv().unwrap();
        assert_eq!(f1.msg_type, MSG_AUDIO);
        assert_eq!(f1.payload[0], KIND_MUSIC);
        assert_eq!(f1.payload[1], FLAG_STREAM_START | FLAG_TIMESTAMPED);
        assert_eq!(i64::from_le_bytes(f1.payload[8..16].try_into().unwrap()), 500_000);

        // Second chunk drops FLAG_STREAM_START; zero timestamp drops FLAG_TIMESTAMPED.
        send_music_pcm_at(&chunk, 0);
        let f2 = rx.try_recv().unwrap();
        assert_eq!(f2.payload[1], 0);
        assert_eq!(f2.payload.len(), HEADER_LEN + chunk.len());

        // Duplicate send_music_stop emits exactly one stream_stop.
        send_music_stop();
        send_music_stop();
        let ev_stop = rx.try_recv().unwrap();
        let v_stop: Value = serde_json::from_slice(&ev_stop.payload).unwrap();
        assert_eq!(v_stop["type"], "stream_stop");
        assert_eq!(v_stop["stream"], "music");
        assert!(rx.try_recv().is_err());

        // Generation 0 and duplicate stops are no-ops.
        send_voice_stop(AudioRole::Voice, 0);
        assert!(rx.try_recv().is_err());
        let g1 = send_voice_start(AudioRole::Voice, 24000);
        let _ = rx.try_recv().unwrap();
        send_voice_stop(AudioRole::Voice, g1);
        send_voice_stop(AudioRole::Voice, g1);
        let v_ev = rx.try_recv().unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&v_ev.payload).unwrap()["type"], "stream_stop");
        assert!(rx.try_recv().is_err());

        let mut g = write_state();
        g.owner = None;
        g.owner_session = 0;
        g.reset_routes();
        clear_stream_flags();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn matrix_session_ownership_replacement_and_reconnect() {
        use tokio::{io::AsyncWriteExt, net::UnixStream};

        let _guard = TEST_LOCK.lock().await;
        let noop_mic: Arc<dyn Fn(Vec<i16>) + Send + Sync> = Arc::new(|_| {});
        let noop_act: Arc<dyn Fn(ControlAction) + Send + Sync> = Arc::new(|_| {});

        let (s1, p1) = open("owner-a", noop_mic.clone(), noop_act.clone()).unwrap();
        // Another plugin cannot hijack an active session.
        assert!(open("owner-b", noop_mic.clone(), noop_act.clone()).is_err());

        // Same plugin reopening gets a new session_id; dropping s1 must NOT clobber s2.
        let (s2, p2) = open("owner-a", noop_mic.clone(), noop_act.clone()).unwrap();
        assert_ne!(p1, p2);
        let sock2 = UnixStream::connect(&p2).await.unwrap();
        for _ in 0..40 {
            if ACTIVE.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ACTIVE.load(Ordering::Acquire));

        drop(s1);
        assert!(!std::path::Path::new(&p1).exists());
        assert!(std::path::Path::new(&p2).exists());
        assert!(ACTIVE.load(Ordering::Acquire));

        // Disconnecting client resets ACTIVE and routes but keeps socket alive for reconnect.
        drop(sock2);
        for _ in 0..40 {
            if !ACTIVE.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!ACTIVE.load(Ordering::Acquire));
        assert!(std::path::Path::new(&p2).exists());

        // Reconnect works cleanly.
        let mut sock2_re = UnixStream::connect(&p2).await.unwrap();
        for _ in 0..40 {
            if ACTIVE.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ACTIVE.load(Ordering::Acquire));

        // Oversized invalid frame cleanly closes connection without panicking.
        sock2_re.write_u32_le((MAX_WIRE_LEN + 1) as u32).await.unwrap();
        sock2_re.flush().await.unwrap();
        for _ in 0..40 {
            if !ACTIVE.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!ACTIVE.load(Ordering::Acquire));

        drop(s2);
        assert!(!std::path::Path::new(&p2).exists());
    }
}
