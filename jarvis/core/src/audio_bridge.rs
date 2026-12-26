//! Минимальные хуки аудиомоста для Rust-плагинов `api: 2`
//! (`provides: ["audio_bridge"]`, `permissions: ["audio.bridge"]`).
//!
//! Без подключённого плагина `ACTIVE == false`: горячий путь стоит одно атомарное
//! чтение, локальный ALSA / Bluetooth / мультирум работают на 100% штатно.
//! Весь WebSocket-сервер, токены, узлы и UI-действия живут снаружи в плагине.

use crate::bluetooth::AudioRole;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicI64, AtomicU16, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

pub const HEADER_LEN: usize = 8;
pub const TS_HEADER_LEN: usize = 16;
pub const MAX_FRAME_PAYLOAD: usize = 32768;
pub const MAX_WIRE_LEN: usize = 65536;
const BRIDGE_QUEUE_CAP: usize = 96;
const DEFAULT_SYNC_BUFFER_US: i64 = 260_000;
const MIC_ORIGIN_TTL: Duration = Duration::from_millis(1500);

pub const KIND_VOICE: u8 = 0x01;
pub const KIND_MUSIC: u8 = 0x02;
pub const KIND_CUE: u8 = 0x03;
pub const KIND_MIC: u8 = 0x10;

pub const FLAG_STREAM_START: u8 = 0x01;
pub const FLAG_TIMESTAMPED: u8 = 0x02;

pub const MSG_AUDIO: u8 = 0x01;
pub const MSG_CONTROL: u8 = 0x02;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlAction {
    Trigger(String),
    Cancel(String),
    Media(String), // "play_pause" | "next" | "prev"
    HouseAction { node_id: String, payload: Value },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutePlan {
    pub play_local: bool,
    pub send_bridge: bool,
    pub sync_timed: bool,
}

impl Default for RoutePlan {
    fn default() -> Self {
        Self { play_local: true, send_bridge: false, sync_timed: false }
    }
}

impl RoutePlan {
    fn from_flags(local: bool, bridge: bool, sync_timed: bool) -> Self {
        if !local && !bridge {
            Self::default()
        } else {
            Self { play_local: local, send_bridge: bridge, sync_timed }
        }
    }

    fn from_json(v: &Value) -> Option<Self> {
        let local = v.get("local").and_then(Value::as_bool)?;
        let bridge = v.get("bridge").and_then(Value::as_bool)?;
        let sync_timed = v.get("sync_timed").and_then(Value::as_bool).unwrap_or(false);
        Some(Self::from_flags(local, bridge, sync_timed))
    }
}

#[derive(Clone, Debug)]
struct WireMsg {
    msg_type: u8,
    payload: Vec<u8>,
}

struct MicOrigin {
    voice: RoutePlan,
    music: RoutePlan,
    at: Instant,
}

struct State {
    owner: Option<String>,
    tx: Option<mpsc::Sender<WireMsg>>,
    default_voice: RoutePlan,
    default_music: RoutePlan,
    mic_origin: Option<MicOrigin>,
    dialog_voice: Option<RoutePlan>,
    dialog_music: Option<RoutePlan>,
    session_music: Option<RoutePlan>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            owner: None,
            tx: None,
            default_voice: RoutePlan::default(),
            default_music: RoutePlan::default(),
            mic_origin: None,
            dialog_voice: None,
            dialog_music: None,
            session_music: None,
        }
    }
}

impl State {
    fn reset_routes(&mut self) {
        self.tx = None;
        self.default_voice = RoutePlan::default();
        self.default_music = RoutePlan::default();
        self.mic_origin = None;
        self.dialog_voice = None;
        self.dialog_music = None;
        self.session_music = None;
        SYNC_BUFFER_US.store(DEFAULT_SYNC_BUFFER_US, Ordering::Release);
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static VOICE_ACTIVE: AtomicBool = AtomicBool::new(false);
static MUSIC_ACTIVE: AtomicBool = AtomicBool::new(false);
static MUSIC_PLAYING: AtomicBool = AtomicBool::new(false);
static VOICE_SEQ: AtomicU16 = AtomicU16::new(1);
static MUSIC_SEQ: AtomicU16 = AtomicU16::new(1);
static SYNC_BUFFER_US: AtomicI64 = AtomicI64::new(DEFAULT_SYNC_BUFFER_US);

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

pub fn encode_audio_frame(kind: u8, flags: u8, channels: u8, rate: u16, seq: u16, pcm: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + pcm.len());
    out.push(kind);
    out.push(flags);
    out.push(channels);
    out.push(0u8);
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

pub fn encode_audio_frame_at(
    kind: u8,
    flags: u8,
    channels: u8,
    rate: u16,
    seq: u16,
    at_us: i64,
    pcm: &[u8],
) -> Vec<u8> {
    if at_us <= 0 {
        return encode_audio_frame(kind, flags & !FLAG_TIMESTAMPED, channels, rate, seq, pcm);
    }
    let mut out = Vec::with_capacity(TS_HEADER_LEN + pcm.len());
    out.push(kind);
    out.push(flags | FLAG_TIMESTAMPED);
    out.push(channels);
    out.push(0u8);
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&at_us.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

fn decode_mic_pcm(raw: &[u8]) -> Option<Vec<i16>> {
    if raw.len() <= HEADER_LEN {
        return None;
    }
    let kind = raw[0];
    let channels = raw[2];
    let rate = u16::from_le_bytes([raw[4], raw[5]]);
    if kind != KIND_MIC || channels != 1 || rate != 16000 {
        return None;
    }
    let pcm = &raw[HEADER_LEN..];
    if pcm.is_empty() || pcm.len() > MAX_FRAME_PAYLOAD || pcm.len() % 2 != 0 {
        return None;
    }
    Some(pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect())
}

fn role_stream_name(role: AudioRole) -> (&'static str, u8) {
    match role {
        AudioRole::Voice => ("voice", KIND_VOICE),
        AudioRole::SystemSound | AudioRole::Cue => ("cue", KIND_CUE),
        AudioRole::Music => ("music", KIND_MUSIC),
    }
}

fn send_wire(msg_type: u8, payload: Vec<u8>) {
    let tx = state().read().unwrap().tx.clone();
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

pub fn resolve_voice_route(_role: AudioRole) -> RoutePlan {
    if !ACTIVE.load(Ordering::Acquire) {
        return RoutePlan::default();
    }
    let g = state().read().unwrap();
    if g.tx.is_none() {
        return RoutePlan::default();
    }
    g.dialog_voice.unwrap_or(g.default_voice)
}

pub fn resolve_music_route() -> RoutePlan {
    if !ACTIVE.load(Ordering::Acquire) {
        return RoutePlan::default();
    }
    let g = state().read().unwrap();
    if g.tx.is_none() {
        return RoutePlan::default();
    }
    g.session_music.unwrap_or(g.default_music)
}

pub fn on_dialog_start(source: &str) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    {
        let mut g = state().write().unwrap();
        let origin = g.mic_origin.as_ref().and_then(|m| {
            if m.at.elapsed() <= MIC_ORIGIN_TTL || source == "удалённый микрофон" {
                Some((m.voice, m.music))
            } else {
                None
            }
        });
        if let Some((voice, music)) = origin {
            g.dialog_voice = Some(voice);
            g.dialog_music = Some(music);
        } else {
            g.dialog_voice = None;
            g.dialog_music = None;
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
        let mut g = state().write().unwrap();
        g.dialog_voice = None;
        g.dialog_music = None;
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

pub fn send_voice_start(role: AudioRole, rate: usize) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    VOICE_ACTIVE.store(true, Ordering::Release);
    let (stream, _) = role_stream_name(role);
    send_control(&json!({
        "type": "stream_start",
        "stream": stream,
        "rate": rate,
        "channels": 1,
    }));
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

pub fn send_voice_stop(role: AudioRole) {
    if !VOICE_ACTIVE.swap(false, Ordering::AcqRel) {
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
            at_us.saturating_add((offset as i64 * 1_000_000) / 192_000)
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

    pub async fn push(
        &mut self,
        bytes: &[u8],
        eq: &mut crate::mp3_stream::Eq,
        mono: bool,
        send_vqe_ref: bool,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> std::io::Result<()> {
        let buf = music_sync_buffer_us().clamp(0, 600_000);
        let at = self.next.max(crate::multiroom::us() + buf - 60_000);
        self.next = at + (bytes.len() as i64 * 1_000_000) / 192_000;
        crate::multiroom::wait_until(at - buf).await;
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
        let buf = music_sync_buffer_us().clamp(0, 600_000);
        let at = self.next.max(crate::multiroom::us() + buf - 60_000);
        self.next = at + (bytes.len() as i64 * 1_000_000) / 192_000;
        crate::multiroom::wait_until(at - buf).await;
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
    let Ok(v) = serde_json::from_slice::<Value>(payload) else {
        return;
    };
    match v["type"].as_str().unwrap_or("") {
        "defaults" => {
            if let Some(ms) = v.get("sync_buffer_ms").and_then(Value::as_u64) {
                SYNC_BUFFER_US.store((ms.min(600) as i64) * 1000, Ordering::Release);
            }
            let mut g = state().write().unwrap();
            if let Some(voice) = v.get("voice").and_then(RoutePlan::from_json) {
                g.default_voice = voice;
            }
            if let Some(music) = v.get("music").and_then(RoutePlan::from_json) {
                g.default_music = music;
            }
        }
        "mic_route" => {
            let voice = v.get("voice").and_then(RoutePlan::from_json).unwrap_or_default();
            let music = v.get("music").and_then(RoutePlan::from_json).unwrap_or(voice);
            state().write().unwrap().mic_origin = Some(MicOrigin {
                voice,
                music,
                at: Instant::now(),
            });
        }
        "session_music" => {
            if let Some(ms) = v.get("sync_buffer_ms").and_then(Value::as_u64) {
                SYNC_BUFFER_US.store((ms.min(600) as i64) * 1000, Ordering::Release);
            }
            let mut g = state().write().unwrap();
            if v["auto"] == true {
                g.session_music = None;
            } else if let Some(music) = RoutePlan::from_json(&v) {
                g.session_music = Some(music);
            }
        }
        "clock_ping" => {
            let id = v.get("id").cloned().unwrap_or(Value::Null);
            send_control(&json!({
                "type": "clock_pong",
                "id": id,
                "core_us": crate::multiroom::us(),
            }));
        }
        "trigger" => {
            let source = v["source"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("удалённый микрофон")
                .to_string();
            action(ControlAction::Trigger(source));
        }
        "cancel" => {
            let reason = v["reason"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("удалённая кнопка")
                .to_string();
            action(ControlAction::Cancel(reason));
        }
        "media" => {
            if let Some(op) = v["action"].as_str()
                && matches!(op, "play_pause" | "next" | "prev")
            {
                action(ControlAction::Media(op.to_string()));
            }
        }
        "house_refresh" => {
            on_house_outputs(&crate::multiroom::house::physical_snapshot());
        }
        "house_action" => {
            let node_id = v["node_id"].as_str().unwrap_or("").to_string();
            let payload = v.get("payload").cloned().unwrap_or(Value::Null);
            action(ControlAction::HouseAction { node_id, payload });
        }
        _ => {}
    }
}

pub struct Session {
    plugin_id: String,
    sock_path: PathBuf,
    cancel: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.cancel.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let mut g = state().write().unwrap();
        if g.owner.as_deref() == Some(self.plugin_id.as_str()) {
            g.owner = None;
            g.reset_routes();
            ACTIVE.store(false, Ordering::Release);
            VOICE_ACTIVE.store(false, Ordering::Release);
            MUSIC_ACTIVE.store(false, Ordering::Release);
        }
        let _ = std::fs::remove_file(&self.sock_path);
    }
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

        let mut g = state().write().unwrap();
        if let Some(existing) = g.owner.as_deref()
            && existing != plugin_id
        {
            return Err(format!("Аудиомост уже занят плагином «{existing}»"));
        }
        let sock_path = std::env::temp_dir().join(format!("jarvis-ab-{}.sock", crate::settings::rand_hex(6)));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)
            .map_err(|e| format!("Не удалось открыть сокет аудиомоста: {e}"))?;
        let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
        g.owner = Some(plugin_id.to_string());
        g.reset_routes();
        ACTIVE.store(false, Ordering::Release);
        VOICE_ACTIVE.store(false, Ordering::Release);
        MUSIC_ACTIVE.store(false, Ordering::Release);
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
                    let mut g = state().write().unwrap();
                    if g.owner.as_deref() != Some(owner_id.as_str()) {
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
                let mut g = state().write().unwrap();
                if g.owner.as_deref() == Some(owner_id.as_str()) {
                    g.reset_routes();
                    ACTIVE.store(false, Ordering::Release);
                    VOICE_ACTIVE.store(false, Ordering::Release);
                    MUSIC_ACTIVE.store(false, Ordering::Release);
                }
                if *cancel_rx.borrow() {
                    break;
                }
            }
        });

        Ok((
            Session {
                plugin_id: plugin_id.to_string(),
                sock_path,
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
        assert_eq!(resolve_voice_route(AudioRole::Voice), RoutePlan { play_local: true, send_bridge: false, sync_timed: false });
        let (tx, mut rx) = mpsc::channel(BRIDGE_QUEUE_CAP);
        {
            let mut g = state().write().unwrap();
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
        assert_eq!(resolve_voice_route(AudioRole::Voice), RoutePlan { play_local: true, send_bridge: false, sync_timed: false });
        on_dialog_end();

        // Remote mic -> remote voice reply; music follows explicit defaults/session_music only.
        handle_inbound_control(
            br#"{"type":"mic_route","voice":{"local":false,"bridge":true},"music":{"local":false,"bridge":true,"sync_timed":true}}"#,
            &noop,
        );
        on_dialog_start("удалённый микрофон");
        assert_eq!(resolve_voice_route(AudioRole::Voice), RoutePlan { play_local: false, send_bridge: true, sync_timed: false });
        assert_eq!(resolve_music_route(), RoutePlan { play_local: true, send_bridge: false, sync_timed: false });
        handle_inbound_control(
            br#"{"type":"session_music","local":false,"bridge":true,"sync_timed":true}"#,
            &noop,
        );
        assert_eq!(resolve_music_route(), RoutePlan { play_local: false, send_bridge: true, sync_timed: true });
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

        // Timestamped frame encoding roundtrip.
        let ts_frame = encode_audio_frame_at(KIND_MUSIC, FLAG_STREAM_START, 2, 48000, 9, 1_234_567, &[1, 2, 3, 4]);
        assert_eq!(ts_frame.len(), TS_HEADER_LEN + 4);
        assert_eq!(ts_frame[1], FLAG_STREAM_START | FLAG_TIMESTAMPED);
        assert_eq!(i64::from_le_bytes(ts_frame[8..16].try_into().unwrap()), 1_234_567);

        let plain_frame = encode_audio_frame_at(KIND_MUSIC, FLAG_STREAM_START, 2, 48000, 9, 0, &[1, 2, 3, 4]);
        assert_eq!(plain_frame.len(), HEADER_LEN + 4);
        assert_eq!(plain_frame[1], FLAG_STREAM_START);

        // Drop clears everything cleanly back to local.
        {
            let mut g = state().write().unwrap();
            g.owner = None;
            g.reset_routes();
            ACTIVE.store(false, Ordering::Release);
        }
        assert_eq!(resolve_voice_route(AudioRole::Voice), RoutePlan { play_local: true, send_bridge: false, sync_timed: false });
        assert_eq!(resolve_music_route(), RoutePlan { play_local: true, send_bridge: false, sync_timed: false });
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
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::UnixStream,
        };

        let _guard = TEST_LOCK.lock().await;
        // Test-only clean state after acquiring async lock.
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

        let mut sock = UnixStream::connect(&path).await.unwrap();
        // Wait for server accept to mark ACTIVE.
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

        // Initial music_state arrives on connect.
        let ev0 = recv_control_type(&mut sock, "music_state").await;
        assert_eq!(ev0["playing"], false);

        // Send mic PCM frame + trigger control frame.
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

        // Outbound voice PCM arrives cleanly over Unix socket.
        send_voice_start(AudioRole::Cue, 48000);
        send_voice_pcm(AudioRole::Cue, 48000, &pcm);
        send_voice_stop(AudioRole::Cue);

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
        assert!(!std::path::Path::new(&path).exists());
    }
}
