//! Универсальный перехват/подача PCM для сторонних Rust-плагинов (`api: 2`).
//!
//! Ядро не знает о протоколе клиента, авторизации, маршрутизации узлов или
//! синхронизации часов: плагин получает приватный UNIX-сокет (каталог `0700`)
//! и сам решает, куда отправлять аудио и откуда брать внешний микрофон.
//!
//! Формат бинарного кадра в обе стороны (16-байтный заголовок LE):
//! `[kind:u8][channels:u8][rate:u16_le][pcm_len:u32_le][at_us:i64_le][pcm_s16le]`
//!
//! - `core -> plugin`: `0x01` голос, `0x02` музыка (48 кГц стерео, `at_us` в мультируме),
//!   `0x03` системный звук; `0x81`/`0x82`/`0x83` — завершение соответствующего потока.
//! - `plugin -> core`: `0x10` внешний микрофон (моно s16le, до 32 КБ).
//!
//! При закрытии сессии или падении плагина маршруты автоматически возвращаются
//! на локальный динамик, а каталог сокета удаляется.

use crate::bluetooth::AudioRole;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub const PERMISSION: &str = "audio.tap";
pub const CAPABILITY_TAP: &str = "audio_tap";
pub const CAPABILITY_OUTPUTS: &str = "audio_outputs";

pub const HEADER_LEN: usize = 16;
pub const KIND_VOICE: u8 = 0x01;
pub const KIND_MUSIC: u8 = 0x02;
pub const KIND_CUE: u8 = 0x03;
pub const KIND_MIC: u8 = 0x10;
pub const KIND_STOP_VOICE: u8 = 0x81;
pub const KIND_STOP_MUSIC: u8 = 0x82;
pub const KIND_STOP_CUE: u8 = 0x83;
const MAX_PCM_BYTES: usize = 32 * 1024;
const QUEUE_CAP: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelRoute {
    /// Играть ли поток на локальном динамике / Bluetooth самой колонки.
    pub local: bool,
    /// Отправлять ли копию потока в сокет активного плагина.
    pub tap: bool,
}

impl Default for ChannelRoute {
    fn default() -> Self {
        Self {
            local: true,
            tap: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Routes {
    voice: ChannelRoute,
    cue: ChannelRoute,
    music: ChannelRoute,
}

#[cfg(unix)]
struct Tx {
    frames: std::sync::mpsc::SyncSender<Vec<u8>>,
    socket: Arc<std::os::unix::net::UnixStream>,
}

// Не блокируем микшер и не оставляем плагин в ожидании потерянного STOP.
// При переполнении очереди закрываем только текущее соединение.
#[cfg(unix)]
fn enqueue(g: &mut State, frame: Vec<u8>) -> bool {
    let Some(tx) = &g.tx else { return false };
    if tx.frames.try_send(frame).is_ok() {
        return true;
    }
    let _ = tx.socket.shutdown(std::net::Shutdown::Both);
    *g = State {
        active_id: g.active_id,
        ..State::default()
    };
    false
}

struct State {
    active_id: u64,
    routes: Routes,
    voice_gen: u64,
    cue_gen: u64,
    music_id: u64,
    music_sources: usize,
    #[cfg(unix)]
    tx: Option<Tx>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            active_id: 0,
            routes: Routes::default(),
            voice_gen: 0,
            cue_gen: 0,
            music_id: 0,
            music_sources: 0,
            #[cfg(unix)]
            tx: None,
        }
    }
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::default()))
}

fn lock_state() -> std::sync::MutexGuard<'static, State> {
    state().lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Активна ли сейчас сессия внешнего аудио-плагина.
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

fn route_for(g: &State, role: AudioRole) -> ChannelRoute {
    #[cfg(unix)]
    if g.tx.is_none() {
        return ChannelRoute::default();
    }
    match role {
        AudioRole::Cue | AudioRole::SystemSound => g.routes.cue,
        AudioRole::Voice | AudioRole::Music => g.routes.voice,
    }
}

pub fn voice_changed(role: AudioRole, local: bool, token: u64) -> bool {
    if !is_active() {
        return !local || token != 0;
    }
    let mut g = lock_state();
    let route = route_for(&g, role);
    route.local != local
        || route.tap != (token != 0)
        || (token != 0 && *generation(&mut g, role) != token)
}

#[cfg(test)]
pub fn voice_route(role: AudioRole) -> ChannelRoute {
    if !is_active() {
        return ChannelRoute::default();
    }
    route_for(&lock_state(), role)
}

pub fn music_route() -> ChannelRoute {
    if !is_active() {
        return ChannelRoute::default();
    }
    let g = lock_state();
    #[cfg(unix)]
    if g.tx.is_none() {
        return ChannelRoute::default();
    }
    g.routes.music
}

/// Обновить маршрутизацию каналов (`voice`, `cue`, `music`).
pub fn set_routes(session_id: u64, params: &Value) -> Result<Value, String> {
    let mut g = lock_state();
    if session_id == 0 || g.active_id != session_id {
        return Err("Сессия audio.tap не открыта".into());
    }
    let mut routes = g.routes;
    fn apply(cur: &mut ChannelRoute, v: &Value) {
        if let Some(obj) = v.as_object() {
            if let Some(l) = obj.get("local").and_then(Value::as_bool) {
                cur.local = l;
            }
            if let Some(t) = obj.get("tap").and_then(Value::as_bool) {
                cur.tap = t;
            }
        }
    }
    if let Some(v) = params.get("voice") {
        apply(&mut routes.voice, v);
    }
    if let Some(v) = params.get("cue") {
        apply(&mut routes.cue, v);
    }
    if let Some(v) = params.get("music") {
        apply(&mut routes.music, v);
    }
    if [routes.voice, routes.cue, routes.music]
        .iter()
        .any(|r| !r.local && !r.tap)
    {
        return Err("Нельзя выключить оба выхода".into());
    }
    if g.routes.music.tap && !routes.music.tap {
        stop_music(&mut g);
        #[cfg(unix)]
        if g.tx.is_none() {
            return Err("Канал audio.tap не подключён".into());
        }
    }
    g.routes = routes;
    Ok(serde_json::json!({
        "voice": {"local": g.routes.voice.local, "tap": g.routes.voice.tap},
        "cue": {"local": g.routes.cue.local, "tap": g.routes.cue.tap},
        "music": {"local": g.routes.music.local, "tap": g.routes.music.tap},
    }))
}

pub fn encode_frame(kind: u8, channels: u8, rate: u16, at_us: i64, pcm: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(HEADER_LEN + pcm.len());
    buf.push(kind);
    buf.push(channels);
    buf.extend_from_slice(&rate.to_le_bytes());
    buf.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    buf.extend_from_slice(&at_us.to_le_bytes());
    buf.extend_from_slice(pcm);
    buf
}

fn generation(g: &mut State, role: AudioRole) -> &mut u64 {
    match role {
        AudioRole::Cue | AudioRole::SystemSound => &mut g.cue_gen,
        AudioRole::Voice | AudioRole::Music => &mut g.voice_gen,
    }
}

/// Маршрут и номер берём под одним замком. Иначе при обрыве сокета между
/// двумя чтениями можно начать фразу и без динамика, и без получателя.
pub fn begin_voice(role: AudioRole) -> (ChannelRoute, u64) {
    if !is_active() {
        return (ChannelRoute::default(), 0);
    }
    let mut g = lock_state();
    let route = route_for(&g, role);
    if !route.tap {
        return (route, 0);
    }
    let next = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    *generation(&mut g, role) = next;
    (route, next)
}

pub fn send_voice_pcm(role: AudioRole, token: u64, rate: usize, pcm: &[u8]) -> bool {
    if token == 0 || pcm.is_empty() || !is_active() {
        return false;
    }
    #[cfg(unix)]
    {
        let mut g = lock_state();
        if *generation(&mut g, role) != token {
            return false;
        }
        // Выход зафиксирован в begin_voice до конца фразы. Смена маршрута
        // не открывает локальный плеер посередине, а обрыв сбрасывает номер.
        let kind = if matches!(role, AudioRole::Cue | AudioRole::SystemSound) {
            KIND_CUE
        } else {
            KIND_VOICE
        };
        enqueue(
            &mut g,
            encode_frame(kind, 1, rate.min(u16::MAX as usize) as u16, 0, pcm),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (role, rate);
        false
    }
}

pub fn send_voice_stop(role: AudioRole, token: u64) {
    if token == 0 {
        return;
    }
    let mut g = lock_state();
    let current = generation(&mut g, role);
    if *current != token {
        return;
    }
    *current = 0;
    #[cfg(unix)]
    {
        let kind = if matches!(role, AudioRole::Cue | AudioRole::SystemSound) {
            KIND_STOP_CUE
        } else {
            KIND_STOP_VOICE
        };
        enqueue(&mut g, encode_frame(kind, 0, 0, 0, &[]));
    }
}

/// У каждого проигрывателя свой срок жизни. В сокете канал музыки один,
/// поэтому сигнал конца нужен только после остановки последнего источника.
#[derive(Default)]
pub(crate) struct MusicTap(u64);

impl MusicTap {
    pub(crate) fn send(&mut self, pcm: &[u8], at_us: i64) {
        if pcm.is_empty() || !is_active() {
            return;
        }
        #[cfg(unix)]
        {
            let mut g = lock_state();
            if !g.routes.music.tap {
                return;
            }
            if !enqueue(&mut g, encode_frame(KIND_MUSIC, 2, 48000, at_us, pcm)) {
                return;
            }
            if g.music_id == 0 {
                g.music_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            }
            if self.0 != g.music_id {
                self.0 = g.music_id;
                g.music_sources += 1;
            }
        }
        #[cfg(not(unix))]
        let _ = at_us;
    }
}

impl Drop for MusicTap {
    fn drop(&mut self) {
        if self.0 == 0 {
            return;
        }
        let mut g = lock_state();
        if g.music_id != self.0 {
            return;
        }
        g.music_sources -= 1;
        if g.music_sources == 0 {
            stop_music(&mut g);
        }
    }
}

fn stop_music(g: &mut State) {
    if g.music_id == 0 {
        return;
    }
    g.music_id = 0;
    g.music_sources = 0;
    #[cfg(unix)]
    enqueue(g, encode_frame(KIND_STOP_MUSIC, 0, 0, 0, &[]));
}

/// Управляемая сессия плагина. При `Drop` возвращает локальный вывод и удаляет сокет.
pub struct Session {
    id: u64,
    stopped: Arc<AtomicBool>,
    #[cfg(unix)]
    dir: std::path::PathBuf,
}

impl Session {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn connected(&self) -> bool {
        #[cfg(unix)]
        {
            let g = lock_state();
            g.active_id == self.id && g.tx.is_some()
        }
        #[cfg(not(unix))]
        false
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let mut g = lock_state();
        if g.active_id == self.id {
            #[cfg(unix)]
            if let Some(tx) = &g.tx {
                let _ = tx.socket.shutdown(std::net::Shutdown::Both);
            }
            *g = State::default();
            ACTIVE.store(false, Ordering::Release);
        }
        drop(g);
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(self.dir.join("tap.sock"));
            let _ = std::fs::remove_dir(&self.dir);
        }
    }
}

#[cfg(unix)]
pub fn open(
    plugin_id: &str,
    feed_mic: Arc<dyn Fn(Vec<i16>) + Send + Sync>,
) -> Result<(Session, String), String> {
    use std::io::{Read, Write};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::net::UnixListener;

    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let safe_id: String = plugin_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(24)
        .collect();
    let dir = std::env::temp_dir().join(format!(
        "jarvis-tap-{}-{id}-{}",
        safe_id,
        crate::settings::rand_hex(8)
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("Не удалось создать каталог сокета: {e}"))?;
    let session = Session {
        id,
        stopped: Arc::new(AtomicBool::new(false)),
        dir,
    };
    let sock_path = session.dir.join("tap.sock");
    let listener = UnixListener::bind(&sock_path)
        .map_err(|e| format!("Не удалось открыть UNIX-сокет: {e}"))?;
    std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("Не удалось ограничить доступ к сокету: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Не удалось перевести сокет в nonblocking: {e}"))?;

    {
        let mut g = lock_state();
        if g.active_id != 0 {
            return Err("Аудиоканал уже занят".into());
        }
        *g = State {
            active_id: id,
            ..State::default()
        };
        ACTIVE.store(true, Ordering::Release);
    }

    let stop_accept = session.stopped.clone();
    std::thread::Builder::new()
        .name("audio-tap".into())
        .spawn(move || {
            while !stop_accept.load(Ordering::Acquire) {
                let mut stream = match listener.accept() {
                    Ok((s, _)) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        continue;
                    }
                    Err(_) => break,
                };
                if stream.set_nonblocking(false).is_err()
                    || stream
                        .set_read_timeout(Some(std::time::Duration::from_millis(200)))
                        .is_err()
                {
                    continue;
                }
                let writer = match stream.try_clone() {
                    Ok(w) => Arc::new(w),
                    Err(_) => continue,
                };
                if writer
                    .set_write_timeout(Some(std::time::Duration::from_millis(500)))
                    .is_err()
                {
                    continue;
                }
                let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(QUEUE_CAP);
                {
                    let mut g = lock_state();
                    if g.active_id != id {
                        break;
                    }
                    g.tx = Some(Tx {
                        frames: tx,
                        socket: writer.clone(),
                    });
                }
                let stop_w = stop_accept.clone();
                let w_handle = std::thread::spawn(move || {
                    for frame in rx {
                        if stop_w.load(Ordering::Acquire) || (&*writer).write_all(&frame).is_err() {
                            let _ = writer.shutdown(std::net::Shutdown::Both);
                            break;
                        }
                    }
                });
                let mut hdr = [0u8; HEADER_LEN];
                while !stop_accept.load(Ordering::Acquire) {
                    // Только ожидание первого байта можно повторить с нуля.
                    // При обрыве внутри заголовка закрываем этот поток, не теряя границ кадров.
                    match stream.read_exact(&mut hdr[..1]) {
                        Ok(()) => {
                            if stream.read_exact(&mut hdr[1..]).is_err() {
                                break;
                            }
                            let kind = hdr[0];
                            let pcm_len =
                                u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
                            if kind != KIND_MIC
                                || hdr[1] != 1
                                || u16::from_le_bytes([hdr[2], hdr[3]]) != 16000
                                || pcm_len == 0
                                || pcm_len > MAX_PCM_BYTES
                                || pcm_len % 2 != 0
                            {
                                break;
                            }
                            let mut payload = vec![0u8; pcm_len];
                            if stream.read_exact(&mut payload).is_err() {
                                break;
                            }
                            if !stop_accept.load(Ordering::Acquire) && {
                                let g = lock_state();
                                g.active_id == id && g.tx.is_some()
                            } {
                                let samples = payload
                                    .chunks_exact(2)
                                    .map(|c| i16::from_le_bytes([c[0], c[1]]))
                                    .collect();
                                feed_mic(samples);
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                {
                    let mut g = lock_state();
                    if g.active_id == id {
                        *g = State {
                            active_id: id,
                            ..State::default()
                        };
                    }
                }
                let _ = w_handle.join();
            }
        })
        .map_err(|e| format!("Не удалось запустить поток audio.tap: {e}"))?;

    Ok((session, sock_path.to_string_lossy().into_owned()))
}

#[cfg(not(unix))]
pub fn open(
    _plugin_id: &str,
    _feed_mic: Arc<dyn Fn(Vec<i16>) + Send + Sync>,
) -> Result<(Session, String), String> {
    Err("audio.tap поддерживается только на Unix/Linux".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_full_queue_disconnects_instead_of_losing_the_stop_frame() {
        use std::{io::Read, os::unix::net::UnixStream};
        let (socket, mut client) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        let (frames, _reader) = std::sync::mpsc::sync_channel(1);
        let mut g = State {
            active_id: 42,
            tx: Some(Tx {
                frames,
                socket: Arc::new(socket),
            }),
            ..State::default()
        };
        g.routes.voice = ChannelRoute {
            local: false,
            tap: true,
        };
        assert!(enqueue(
            &mut g,
            encode_frame(KIND_VOICE, 1, 16000, 0, &[1, 0])
        ));
        assert!(!enqueue(
            &mut g,
            encode_frame(KIND_STOP_VOICE, 0, 0, 0, &[])
        ));
        assert_eq!(g.active_id, 42);
        assert!(g.tx.is_none());
        assert_eq!(route_for(&g, AudioRole::Voice), ChannelRoute::default());
        assert_eq!(client.read(&mut [0]).unwrap(), 0);
    }

    async fn wait_connected(session: &Session) {
        for _ in 0..100 {
            if session.connected() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("аудиоканал не открылся");
    }

    #[tokio::test]
    async fn voice_and_cue_have_independent_stops_and_never_reuse_generations() {
        use std::{io::Read, os::unix::net::UnixStream};
        let _guard = TEST_LOCK.lock().await;
        let (session, path) = open("demo", Arc::new(|_| {})).unwrap();
        assert!(open("other", Arc::new(|_| {})).is_err());
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        wait_connected(&session).await;
        let route = |v| set_routes(session.id(), &v);
        assert!(route(serde_json::json!({"music":{"local":false,"tap":false}})).is_err());
        assert!(music_route().local);
        route(serde_json::json!({"voice":{"tap":true},"cue":{"tap":true}})).unwrap();
        let (_, voice) = begin_voice(AudioRole::Voice);
        let (_, cue) = begin_voice(AudioRole::Cue);
        send_voice_stop(AudioRole::Cue, cue);
        send_voice_stop(AudioRole::Voice, voice);
        let (_, next) = begin_voice(AudioRole::Voice);
        assert_ne!(voice, next);
        send_voice_stop(AudioRole::Voice, voice);
        send_voice_pcm(AudioRole::Voice, voice, 16000, &[1, 0]);
        send_voice_stop(AudioRole::Voice, next);
        for kind in [KIND_STOP_CUE, KIND_STOP_VOICE, KIND_STOP_VOICE] {
            let mut frame = [0; HEADER_LEN];
            client.read_exact(&mut frame).unwrap();
            assert_eq!(frame[0], kind);
        }
    }

    #[tokio::test]
    async fn changing_output_does_not_cut_off_the_current_phrase() {
        use std::{io::Read, os::unix::net::UnixStream};
        let _guard = TEST_LOCK.lock().await;
        let (session, path) = open("route-change", Arc::new(|_| {})).unwrap();
        let mut client = UnixStream::connect(path).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        wait_connected(&session).await;
        let role = AudioRole::Voice;
        set_routes(
            session.id(),
            &serde_json::json!({"voice":{"local":false,"tap":true}}),
        )
        .unwrap();
        let (_, token) = begin_voice(role);
        send_voice_pcm(role, token, 16000, &[1, 0]);
        set_routes(
            session.id(),
            &serde_json::json!({"voice":{"local":true,"tap":false}}),
        )
        .unwrap();
        send_voice_pcm(role, token, 16000, &[2, 0]);
        send_voice_stop(role, token);
        assert_eq!(begin_voice(role), (ChannelRoute::default(), 0));
        for expected in [1, 2] {
            let mut header = [0; HEADER_LEN];
            client.read_exact(&mut header).unwrap();
            assert_eq!(header[0], KIND_VOICE);
            let mut pcm = [0; 2];
            client.read_exact(&mut pcm).unwrap();
            assert_eq!(pcm, [expected, 0]);
        }
        let mut header = [0; HEADER_LEN];
        client.read_exact(&mut header).unwrap();
        assert_eq!(header[0], KIND_STOP_VOICE);
    }

    #[tokio::test]
    async fn ending_one_music_source_does_not_stop_the_other() {
        use std::{io::Read, os::unix::net::UnixStream};
        let _guard = TEST_LOCK.lock().await;
        let (session, path) = open("two-sources", Arc::new(|_| {})).unwrap();
        let mut client = UnixStream::connect(path).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        wait_connected(&session).await;
        let route = |tap: bool| {
            set_routes(session.id(), &serde_json::json!({"music":{"tap":tap}})).unwrap()
        };
        route(true);
        let mut first = MusicTap::default();
        let mut second = MusicTap::default();
        first.send(&[1, 0, 1, 0], 0);
        second.send(&[2, 0, 2, 0], 0);
        drop(first);
        second.send(&[3, 0, 3, 0], 0);
        route(false);
        route(true);
        let mut next = MusicTap::default();
        next.send(&[4, 0, 4, 0], 0);
        drop(second);
        next.send(&[5, 0, 5, 0], 0);
        drop(next);
        for expected in [1, 2, 3, 0, 4, 5, 0] {
            let mut header = [0; HEADER_LEN];
            client.read_exact(&mut header).unwrap();
            if expected == 0 {
                assert_eq!(header[0], KIND_STOP_MUSIC);
            } else {
                assert_eq!(header[0], KIND_MUSIC);
                let mut pcm = [0; 4];
                client.read_exact(&mut pcm).unwrap();
                assert_eq!(pcm, [expected, 0, expected, 0]);
            }
        }
    }

    #[tokio::test]
    async fn invalid_mic_format_restores_local_output_and_allows_reconnect() {
        use std::{io::Write, os::unix::net::UnixStream};
        let _guard = TEST_LOCK.lock().await;
        let seen = Arc::new(AtomicBool::new(false));
        let flag = seen.clone();
        let (session, path) = open(
            "mic-test",
            Arc::new(move |_| flag.store(true, Ordering::Release)),
        )
        .unwrap();
        let mut client = UnixStream::connect(&path).unwrap();
        wait_connected(&session).await;
        set_routes(
            session.id(),
            &serde_json::json!({"voice":{"local":false,"tap":true}}),
        )
        .unwrap();
        client
            .write_all(&encode_frame(KIND_MIC, 2, 48000, 0, &[1, 0, 2, 0]))
            .unwrap();
        for _ in 0..100 {
            if !session.connected() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(!session.connected());
        assert!(!seen.load(Ordering::Acquire));
        assert_eq!(begin_voice(AudioRole::Voice), (ChannelRoute::default(), 0));
        assert_eq!(voice_route(AudioRole::Voice), ChannelRoute::default());
        let _second = UnixStream::connect(path).unwrap();
        wait_connected(&session).await;
        assert_eq!(voice_route(AudioRole::Voice), ChannelRoute::default());
    }

    #[tokio::test]
    async fn socket_roundtrip_routes_and_resets_on_drop() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream;

        let _guard = TEST_LOCK.lock().await;
        let seen = Arc::new(Mutex::new(Vec::<Vec<i16>>::new()));
        let seen_cb = seen.clone();
        let (session, path) = open(
            "test-tap",
            Arc::new(move |pcm| seen_cb.lock().unwrap().push(pcm)),
        )
        .unwrap();
        assert!(is_active());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&session.dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            voice_route(AudioRole::Voice),
            ChannelRoute {
                local: true,
                tap: false
            }
        );

        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        wait_connected(&session).await;

        set_routes(
            session.id(),
            &serde_json::json!({"voice": {"local": false, "tap": true}}),
        )
        .unwrap();
        assert_eq!(
            voice_route(AudioRole::Voice),
            ChannelRoute {
                local: false,
                tap: true
            }
        );

        let (route, stream_gen) = begin_voice(AudioRole::Voice);
        assert!(route.tap && !route.local && stream_gen != 0);
        send_voice_pcm(AudioRole::Voice, stream_gen, 16000, &[1, 0, 2, 0]);
        send_voice_stop(AudioRole::Voice, 999); // stale generation ignored
        send_voice_stop(AudioRole::Voice, stream_gen);

        let mut hdr = [0u8; HEADER_LEN];
        client.read_exact(&mut hdr).unwrap();
        assert_eq!(hdr[0], KIND_VOICE);
        assert_eq!(u16::from_le_bytes([hdr[2], hdr[3]]), 16000);
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let mut body = vec![0u8; len];
        client.read_exact(&mut body).unwrap();
        assert_eq!(body, vec![1, 0, 2, 0]);

        client.read_exact(&mut hdr).unwrap();
        assert_eq!(hdr[0], KIND_STOP_VOICE);

        // Uplink mic frame
        client
            .write_all(&encode_frame(KIND_MIC, 1, 16000, 0, &[10, 0, 20, 0]))
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while seen.lock().unwrap().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![vec![10, 20]]);

        drop(session);
        assert!(!is_active());
        assert_eq!(
            voice_route(AudioRole::Voice),
            ChannelRoute {
                local: true,
                tap: false
            }
        );
        assert!(!std::path::Path::new(&path).exists());
    }
}
