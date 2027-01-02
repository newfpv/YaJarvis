//! Opt-in music distribution on the home network. Only decoded stereo program
//! audio enters the stream. Each connection has its own authenticated timebase.
use crate::{
    mp3_stream::{Aplay, Eq as MusicEq, mini1_helper, output_command},
    web::{App, bad, reply},
};
use axum::{Json, extract::State, http::StatusCode, response::Response};
use ring::{aead, hmac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io,
    net::Ipv4Addr,
    process::Stdio,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::broadcast,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

pub mod house;
mod orion;
const PORT: u16 = 42780;
const FILE: &str = "speaker-group.json";
const BUFFER: i64 = 260_000;
const LIMIT: usize = 32768;
pub(crate) fn us() -> i64 {
    static ZERO: OnceLock<Instant> = OnceLock::new();
    ZERO.get_or_init(Instant::now).elapsed().as_micros() as i64
}
fn invalid() -> io::Error {
    io::Error::other("group protocol")
}
fn random() -> io::Result<[u8; 16]> {
    let mut b = [0; 16];
    getrandom::fill(&mut b).map_err(|_| invalid())?;
    Ok(b)
}
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
enum Side {
    Both,
    Left,
    Right,
}
impl Side {
    fn other(self) -> Self {
        match self {
            Self::Both => self,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
    fn split(self, l: f32, r: f32) -> (f32, f32) {
        match self {
            Self::Both => (l, r),
            Self::Left => (l, l),
            Self::Right => (r, r),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Config {
    host: Option<Ipv4Addr>,
    key: [u8; 16],
    side: Side,
    delay: i64,
    #[serde(default)]
    remote_only: bool,
    #[serde(default)]
    local_only: bool,
    #[serde(default)]
    partner: Option<String>,
    #[serde(default)]
    partners: Vec<String>,
    #[serde(default)]
    sticky: bool,
    #[serde(default)]
    sync_volume: bool,
}

impl Config {
    fn all_partners(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(p) = self.partner.as_deref()
            && !p.is_empty()
        {
            out.push(p.to_string());
        }
        for p in &self.partners {
            if !p.is_empty() && !out.contains(p) {
                out.push(p.clone());
            }
        }
        out
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Output {
    Shared(Side),
    Local,
    Remote,
}
impl Output {
    fn side(self) -> Side {
        match self {
            Self::Shared(side) => side,
            Self::Local | Self::Remote => Side::Both,
        }
    }

    fn from_config(cfg: &Config) -> Self {
        if cfg.local_only { Self::Local }
        else if cfg.remote_only { Self::Remote }
        else { Self::Shared(cfg.side) }
    }

    fn apply(self, cfg: &Config) -> Config {
        Config {
            side: self.side(), remote_only: self == Self::Remote,
            local_only: self == Self::Local, ..cfg.clone()
        }
    }
}
fn stereo_partner(follower: bool, output: Output, ids: &[String]) -> Option<&str> {
    match (follower, output, ids) {
        (false, Output::Shared(Side::Left | Side::Right), [id]) => Some(id),
        _ => None,
    }
}

struct Group {
    cfg: Config,
    // Preserve the authenticated stream while switching stereo sides.
    output: Mutex<Output>,
    partners: Mutex<Vec<String>>,
    sticky: AtomicBool,
    sync_volume: AtomicBool,
    local_detached: AtomicBool,
    app: Weak<crate::web::Web>,
    tx: broadcast::Sender<Frame>,
    listener_failed: AtomicBool,
    peers: AtomicUsize,
    last: AtomicU64,
}
#[derive(Clone)]
struct Frame {
    side: Side,
    at: i64,
    bytes: Arc<[u8]>,
}
impl Frame {
    fn packet(&self) -> Vec<u8> {
        // Timestamp, side, PCM, and the tag appended by Cipher::send.
        let mut data = Vec::with_capacity(9 + self.bytes.len() + 16);
        data.extend_from_slice(&self.at.to_be_bytes());
        data.push(match self.side {
            Side::Left => 1,
            Side::Right => 2,
            Side::Both => 0,
        });
        data.extend_from_slice(&self.bytes);
        data
    }

    fn decode(pkt: &[u8]) -> io::Result<(i64, Side, &[u8])> {
        if pkt.len() <= 9 || (pkt.len() - 9) % 4 != 0 {
            return Err(invalid());
        }
        let side = match pkt[8] {
            0 => Side::Both,
            1 => Side::Left,
            2 => Side::Right,
            _ => return Err(invalid()),
        };
        Ok((i64::from_be_bytes(pkt[..8].try_into().unwrap()), side, &pkt[9..]))
    }
}
static ACTIVE: Mutex<Option<(Arc<Group>, JoinHandle<()>)>> = Mutex::new(None);
static EDIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
fn current() -> Option<Arc<Group>> {
    ACTIVE.lock().unwrap().as_ref().map(|(g, _)| g.clone())
}
pub fn receiving() -> bool {
    current().is_some_and(|g| {
        g.cfg.host.is_some()
            && !g.local_detached.load(Acquire)
            && g.peers.load(Acquire) > 0
            && g.last.load(Acquire) != 0
            && (us() as u64).saturating_sub(g.last.load(Acquire)) < 600_000
    })
}
/// A2DP has its own delay. A reconnect must not redirect one side of a group.
pub(crate) fn group_output_active() -> bool {
    current().is_some_and(|g| {
        if g.cfg.host.is_some() {
            !g.is_detached() && g.peers.load(Acquire) > 0
        } else {
            let output = *g.output.lock().unwrap();
            output == Output::Remote || (output != Output::Local && g.peers.load(Acquire) > 0)
        }
    })
}

pub fn follower_active() -> bool {
    current().is_some_and(|g| {
        g.cfg.host.is_some()
            && !g.local_detached.load(Acquire)
            && g.peers.load(Acquire) > 0
            && g.app.upgrade().is_none_or(|app| !app.engine.music.playing())
    })
}
pub(crate) fn detach_follower_local() -> bool {
    let Some(g) = current().filter(|g| g.cfg.host.is_some() && !g.local_detached.load(Acquire)) else {
        return false;
    };
    g.local_detached.store(true, Release);
    g.last.store(0, Release);
    true
}
fn local(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}
fn install(app: &App, cfg: Option<Config>, save: bool) -> io::Result<()> {
    let mut slot = ACTIVE.lock().unwrap();
    let file = app.data_dir.join(FILE);
    if save {
        if let Some(c) = &cfg {
            crate::settings::write_atomic(&file, &serde_json::to_vec(c)?, 0o600)?;
        } else if file.exists() {
            std::fs::remove_file(&file)?;
        }
    }
    if let Some((_, task)) = slot.take() {
        task.abort();
    }
    if let Some(cfg) = cfg {
        let g = Arc::new(Group {
            output: Mutex::new(Output::from_config(&cfg)),
            partners: Mutex::new(cfg.all_partners()),
            sticky: AtomicBool::new(cfg.sticky),
            sync_volume: AtomicBool::new(cfg.sync_volume),
            local_detached: AtomicBool::new(false),
            cfg,
            app: Arc::downgrade(app),
            tx: broadcast::channel(24).0,
            listener_failed: AtomicBool::new(false),
            peers: AtomicUsize::new(0),
            last: AtomicU64::new(0),
        });
        let run = g.clone();
        let handle = tokio::spawn(async move {
            loop {
                if let Some(host) = run.cfg.host {
                    let addr = run
                        .cfg
                        .partner
                        .as_deref()
                        .and_then(house::address)
                        .unwrap_or(host);
                    let res = receive(&run, addr).await;
                    if run.peers.swap(0, AcqRel) > 0 {
                        run.last.store(0, Release);
                        log::info!(
                            "Колонки: поток прерван, переподключаюсь ({})",
                            res.err().map_or_else(|| "EOF".to_owned(), |e| e.to_string())
                        );
                    }
                } else if serve(&run).await.is_err() {
                    run.peers.store(0, Release);
                    run.listener_failed.store(true, Release);
                }
                sleep(Duration::from_millis(800)).await;
            }
        });
        *slot = Some((g, handle));
    }
    Ok(())
}
pub async fn restore(app: &App) {
    if let Ok(bytes) = std::fs::read(app.data_dir.join(FILE))
        && let Ok(cfg) = serde_json::from_slice::<Config>(&bytes)
        && cfg.host.is_none_or(local)
        && (-120..=120).contains(&cfg.delay)
    {
        // Pairing survives a restart. A destination selected for an old
        // playback session must never send a new song to another room.
        let cfg = if cfg.host.is_none() && !cfg.all_partners().is_empty() {
            let mut c = Output::Local.apply(&cfg);
            c.sticky = false;
            c
        } else { cfg };
        let _ = install(app, Some(cfg), false);
    }
}
fn state() -> Value {
    let Some(g) = current() else {
        return json!({"mode":"off"});
    };
    let output = *g.output.lock().unwrap();
    json!({"mode":if g.cfg.host.is_none() {"lead"}else{"follow"},"host":g.cfg.host,"side":output.side(),"local_only":output==Output::Local,
        "sync_volume":g.sync_volume.load(Acquire),
        "listener_failed":g.listener_failed.load(Acquire),"delay":g.cfg.delay,"peers":g.peers.load(Acquire),"receiving":receiving(),"streaming":g.peers.load(Acquire)>0 && g.last.load(Acquire)>0 && (us() as u64).saturating_sub(g.last.load(Acquire))<600_000})
}
pub async fn status() -> Response {
    reply(StatusCode::OK, state())
}
pub async fn configure(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let _guard = EDIT.lock().await;
    let delay = v["delay"].as_i64().unwrap_or_default().clamp(-120, 120);
    let old = current();
    let cfg = match v["mode"].as_str() {
        Some("off") => None,
        Some("lead") => {
            let Ok(side) = serde_json::from_value(v["side"].clone()) else {
                return bad("Выберите каналы");
            };
            let Ok(key) = random() else {
                return bad("Не удалось создать код");
            };
            Some(Config {
                host: None,
                key,
                side,
                remote_only: false,
                local_only: false,
                partner: None,
                partners: Vec::new(),
                sticky: false,
                sync_volume: false,
                delay,
            })
        }
        Some("follow") => {
            let Some((host, code)) = v["invite"].as_str().unwrap_or("").trim().split_once('/')
            else {
                return bad("Вставьте код с ведущей колонки");
            };
            let Ok(ip) = host.parse::<Ipv4Addr>() else {
                return bad("Проверьте адрес колонки");
            };
            let mut key = [0; 16];
            if !local(ip) || hex::decode_to_slice(code, &mut key).is_err() {
                return bad("Нужен код из домашней сети");
            }
            if old
                .as_ref()
                .is_some_and(|g| g.cfg.key == key && g.cfg.host.is_none())
            {
                return bad("Откройте панель второй колонки");
            }
            Some(Config {
                host: Some(ip),
                key,
                side: Side::Both,
                remote_only: false,
                local_only: false,
                partner: None,
                partners: Vec::new(),
                sticky: false,
                sync_volume: false,
                delay,
            })
        }
        Some("delay") => {
            let Some(g) = old else {
                return bad("Группа отключена");
            };
            Some(Config {
                delay,
                ..g.config()
            })
        }
        Some("sync_volume") => {
            let enabled = v["sync_volume"].as_bool().unwrap_or(false);
            drop(_guard);
            if let Err(err) = house::apply_sync_volume_setting(&app, enabled).await {
                return bad(err);
            }
            return reply(StatusCode::OK, state());
        }
        Some("invite") => {
            let Some(g) = old.filter(|g| g.cfg.host.is_none()) else {
                return bad("Сначала создайте группу");
            };
            let mut res = state();
            res["code"] = json!(hex::encode(g.cfg.key));
            return reply(StatusCode::OK, res);
        }
        _ => return bad("Выберите режим воспроизведения"),
    };
    if install(&app, cfg, true).is_err() {
        return bad("Не удалось сохранить группу");
    }
    reply(StatusCode::OK, state())
}

struct Cipher {
    key: aead::LessSafeKey,
    seq: u64,
}
impl Cipher {
    fn new(secret: &[u8; 16], challenge: &[u8; 32]) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
        let derived = hmac::sign(&key, challenge);
        let key = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, derived.as_ref()).unwrap();
        Self {
            key: aead::LessSafeKey::new(key),
            seq: 0,
        }
    }
    fn nonce(&mut self) -> aead::Nonce {
        self.seq += 1;
        let mut b = [0; 12];
        b[4..].copy_from_slice(&self.seq.to_be_bytes());
        aead::Nonce::assume_unique_for_key(b)
    }
    async fn send(
        &mut self,
        s: &mut (impl tokio::io::AsyncWrite + Unpin),
        mut data: Vec<u8>,
    ) -> io::Result<()> {
        if data.len() > LIMIT - 16 {
            return Err(invalid());
        }
        let n = self.nonce();
        self.key
            .seal_in_place_append_tag(n, aead::Aad::empty(), &mut data)
            .map_err(|_| invalid())?;
        s.write_u16(data.len() as u16).await?;
        s.write_all(&data).await
    }
    async fn read(&mut self, s: &mut (impl tokio::io::AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
        let len = s.read_u16().await? as usize;
        if !(16..=LIMIT).contains(&len) {
            return Err(invalid());
        }
        let mut data = vec![0; len];
        s.read_exact(&mut data).await?;
        let n = self.nonce();
        let len = self
            .key
            .open_in_place(n, aead::Aad::empty(), &mut data)
            .map_err(|_| invalid())?
            .len();
        data.truncate(len);
        Ok(data)
    }
}
async fn hello(s: &mut TcpStream, key: &[u8; 16], lead: bool) -> io::Result<(Cipher, i64)> {
    s.set_nodelay(true)?;
    let mut challenge = [0; 32];
    let (a, b) = challenge.split_at_mut(16);
    if lead {
        a.copy_from_slice(&random()?);
        s.write_all(a).await?;
        s.read_exact(b).await?;
    } else {
        s.read_exact(a).await?;
        b.copy_from_slice(&random()?);
        s.write_all(b).await?;
    }
    let proof = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut signed = b"Jarvis speaker v1".to_vec();
    signed.extend_from_slice(&challenge);
    if lead {
        let mut tag = [0; 32];
        s.read_exact(&mut tag).await?;
        hmac::verify(&proof, &signed, &tag).map_err(|_| invalid())?;
    } else {
        s.write_all(hmac::sign(&proof, &signed).as_ref()).await?;
    }
    let mut cipher = Cipher::new(key, &challenge);
    let mut best = (i64::MAX, 0);
    for _ in 0..6 {
        if lead {
            if s.read_u8().await? != 1 {
                return Err(invalid());
            }
            cipher.send(s, us().to_be_bytes().to_vec()).await?;
        } else {
            let start = us();
            s.write_u8(1).await?;
            let at = i64::from_be_bytes(cipher.read(s).await?.try_into().map_err(|_| invalid())?);
            let end = us();
            if end - start < best.0 {
                best = (end - start, start + (end - start) / 2 - at);
            }
        }
    }
    Ok((cipher, best.1))
}

async fn serve(g: &Arc<Group>) -> io::Result<()> {
    let socket = TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT)).await?;
    if crate::hardware::station_model().id == "station3"
        && std::env::var("ORION_BT_STEREO").as_deref() == Ok("1")
    {
        tokio::select! {
            result = serve_clients(g, socket) => return result,
            _ = orion::run(g) => return Err(invalid()),
        }
    }
    serve_clients(g, socket).await
}

async fn serve_clients(g: &Arc<Group>, socket: TcpListener) -> io::Result<()> {
    g.listener_failed.store(false, Release);
    let mut clients = JoinSet::new();
    loop {
        while clients.try_join_next().is_some() {}
        let (mut stream, peer) = socket.accept().await?;
        if !matches!(peer.ip(),std::net::IpAddr::V4(ip) if local(ip)) || clients.len() >= 8 {
            continue;
        }
        let group = g.clone();
        clients.spawn(async move {
            let Ok(Ok((mut cipher, _))) = timeout(
                Duration::from_secs(3),
                hello(&mut stream, &group.cfg.key, true),
            )
            .await
            else {
                return;
            };
            let mut rx = group.tx.subscribe();
            group.peers.fetch_add(1, AcqRel);
            house::backlight_changed();
            loop {
                let data = match timeout(Duration::from_secs(1), rx.recv()).await {
                    Ok(Ok(f)) => f.packet(),
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                        // The remaining packets may already be past their playout time.
                        rx = group.tx.subscribe();
                        continue;
                    }
                    Ok(Err(broadcast::error::RecvError::Closed)) => break,
                    Err(_) => Vec::new(),
                };
                if !matches!(
                    timeout(Duration::from_secs(2), cipher.send(&mut stream, data)).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
            group.peers.fetch_sub(1, AcqRel);
        });
    }
}

fn convert(raw: &[u8], side: Side, eq: &mut MusicEq, mono: bool) -> Vec<u8> {
    eq.refresh();
    let mut out = Vec::with_capacity(raw.len());
    for x in raw.chunks_exact(4) {
        let (l, r) = side.split(
            i16::from_le_bytes([x[0], x[1]]) as f32,
            i16::from_le_bytes([x[2], x[3]]) as f32,
        );
        let (l, r) = eq.process(l, r);
        if mono {
            out.extend_from_slice(&(((l + r) * 0.5) as i16).to_le_bytes());
        } else {
            out.extend_from_slice(&(l as i16).to_le_bytes());
            out.extend_from_slice(&(r as i16).to_le_bytes());
        }
    }
    out
}
pub(crate) async fn wait_until(at: i64) {
    if let Ok(delta) = u64::try_from(at - us()) {
        sleep(Duration::from_micros(delta)).await;
    }
}

// Measure sustained lateness by elapsed time. After a sink stall the TCP
// buffer can deliver dozens of stale packets within a single millisecond.
#[derive(Default)]
struct LateFrames(Option<i64>);
impl LateFrames {
    fn expired(&mut self, now: i64) -> bool {
        now.saturating_sub(*self.0.get_or_insert(now)) >= 300_000
    }
    fn reset(&mut self) { self.0 = None; }
}

async fn receive(g: &Group, host: Ipv4Addr) -> io::Result<()> {
    let mut s = timeout(Duration::from_secs(4), TcpStream::connect((host, PORT))).await??;
    let (mut cipher, offset) =
        timeout(Duration::from_secs(4), hello(&mut s, &g.cfg.key, false)).await??;
    g.peers.store(1, Release);
    log::info!("Колонки: музыкальный канал подключён");
    // Close ALSA via SIGINT like the local player. SIGKILL can leave dmix
    // blocked on the next track, especially on Lite.
    let mut child: Option<Aplay> = None;
    let mut last_bt_pcm = crate::bluetooth::output_pcm_for(crate::bluetooth::AudioRole::Music);
    let mut eq = MusicEq::new();
    let mut last_at = 0;
    let mut late = LateFrames::default();
    let helper = mini1_helper(&g.app.upgrade().ok_or_else(invalid)?.data_dir);
    loop {
        let pkt = timeout(Duration::from_secs(4), cipher.read(&mut s)).await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "audio network"))??;
        if pkt.is_empty() {
            child = None;
            last_at = 0;
            late.reset();
            g.last.store(0, Release);
            continue;
        }
        let (at, side, raw) = Frame::decode(&pkt)?;
        let at = at
            .saturating_add(offset)
            .saturating_add(g.cfg.delay * 1000);
        if at < us() - 80_000 {
            // Isolated late frames are harmless. A whole run of them means
            // we should renegotiate the clock instead of staying silent.
            if late.expired(us()) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "audio clock"));
            }
            continue;
        }
        late.reset();
        if at <= last_at { continue; }
        if at > us() + 1_000_000 {
            return Err(invalid());
        }
        let app = g.app.upgrade().ok_or_else(invalid)?;
        let e = &app.engine;
        if g.local_detached.load(Acquire)
            || house::in_call()
            || e.timers.is_ringing()
            || e.is_alarm_streaming()
            || e.is_alarm_previewing()
            || e.music_playing()
            || e.talking()
            || e.player.playing()
        {
            child = None;
            continue;
        }
        let cur_bt_pcm = crate::bluetooth::output_pcm_for(crate::bluetooth::AudioRole::Music);
        if cur_bt_pcm != last_bt_pcm {
            child = None;
            last_bt_pcm = cur_bt_pcm;
        }
        // A short gap (next track or Wi-Fi jitter) can reuse the open output.
        // An idle heartbeat, alarm or explicit disconnect closes it above.
        if child.is_none() {
            let process = output_command(helper.as_deref())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()?;
            child = Some(Aplay(Some(process)));
        }
        if last_at == 0 || at - last_at > 150_000 {
            eq = MusicEq::new();
        }
        last_at = at;
        let mono = helper.is_some() && last_bt_pcm.is_none();
        let pcm = convert(raw, side, &mut eq, mono);
        wait_until(at).await;
        if !mono && last_bt_pcm.is_none() {
            crate::audio::send_vqe_ref_stereo_48k(&pcm);
        }
        let stdin = child
            .as_mut()
            .and_then(|guard| guard.0.as_mut())
            .and_then(|c| c.stdin.as_mut())
            .ok_or_else(invalid)?;
        let result = timeout(Duration::from_millis(1200), stdin.write_all(&pcm)).await;
        if !matches!(result, Ok(Ok(()))) {
            // Recover only ALSA. Skip the stale part of the stream without
            // disconnecting the second speaker or restarting the decoder.
            log::warn!("Колонки: перезапускаю аудиовыход ({})",
                if result.is_err() { "тайм-аут ALSA" } else { "канал закрыт" });
            child = None;
            g.last.store(0, Release);
            last_at = 0;
            late.reset();
            continue;
        }
        let now = us() as u64;
        let last = g.last.swap(now, AcqRel);
        if last == 0 || now.saturating_sub(last) > 600_000 {
            log::info!("Колонки: начат вывод PCM ({side:?})");
        }
    }
}

/// Buffer local output by the same amount as followers. Delay is only
/// introduced while there is a connected peer, including mid-track joins.
pub struct Lead {
    group: Arc<Group>,
    next: i64,
    queue: std::collections::VecDeque<(i64, Vec<u8>, bool)>,
}
impl Group {
    fn config(&self) -> Config {
        let mut cfg = self.output.lock().unwrap().apply(&self.cfg);
        let list = self.active_partners();
        cfg.partner = list.first().cloned();
        cfg.partners = list.into_iter().skip(1).collect();
        cfg.sticky = self.sticky.load(Acquire);
        cfg.sync_volume = self.sync_volume.load(Acquire);
        cfg
    }

    fn is_detached(&self) -> bool {
        self.local_detached.load(Acquire)
    }

    fn set_sync_volume(&self, app: &App, enabled: bool) -> io::Result<()> {
        self.sync_volume.store(enabled, Release);
        let cfg = self.config();
        crate::settings::write_atomic(&app.data_dir.join(FILE), &serde_json::to_vec(&cfg)?, 0o600)
    }

    fn active_partners(&self) -> Vec<String> {
        self.partners.lock().unwrap().clone()
    }

    fn set_partners(&self, app: &App, next: Vec<String>) -> io::Result<()> {
        *self.partners.lock().unwrap() = next;
        self.sticky.store(true, Release);
        let cfg = self.config();
        crate::settings::write_atomic(&app.data_dir.join(FILE), &serde_json::to_vec(&cfg)?, 0o600)
    }

    fn set_output(&self, app: &App, output: Output) -> io::Result<()> {
        let cfg = output.apply(&self.config());
        crate::settings::write_atomic(&app.data_dir.join(FILE), &serde_json::to_vec(&cfg)?, 0o600)?;
        *self.output.lock().unwrap() = output;
        house::backlight_changed();
        Ok(())
    }

    fn can_share(&self) -> bool {
        self.peers.load(Acquire) > 0 && self.is_music_source()
    }

    fn routes_music(&self) -> bool {
        self.is_music_source() && (self.peers.load(Acquire) > 0
            || *self.output.lock().unwrap() == Output::Remote)
    }

    fn is_music_source(&self) -> bool {
        self.cfg.host.is_none()
            && !crate::speakervol::is_alarm_vol_active()
            && !crate::speakervol::is_announce_vol_active()
            && self.app.upgrade().is_some_and(|app| {
                let e = &app.engine;
                !e.timers.is_ringing() && !e.is_alarm_streaming() && !e.is_alarm_previewing()
            })
    }
}
// Only the explicitly requested test clip may cross a local-only route.
// The player and concurrent tasks keep their own destination.
tokio::task_local! { static CHANNEL_CHECK: Side; }

fn frame_output(normal: Output) -> Output {
    CHANNEL_CHECK.try_with(|side| Output::Shared(*side)).unwrap_or(normal)
}

impl Lead {
    pub fn stale(&self) -> bool {
        !current().is_some_and(|g| Arc::ptr_eq(&g, &self.group) && g.routes_music())
    }
    pub fn connected() -> Option<Self> {
        let group = current()?;
        if !group.routes_music() {
            return None;
        }
        let buf = BUFFER;
        Some(Self {
            group,
            next: us() + buf,
            queue: Default::default(),
        })
    }
    pub async fn push(
        &mut self,
        bytes: &[u8],
        eq: &mut MusicEq,
        mono: bool,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
        music_tap: &mut crate::audio_tap::MusicTap,
    ) -> io::Result<()> {
        let g = &self.group;
        let buf = BUFFER;
        let at = self.next.max(us() + buf - 60_000);
        self.next = at + (bytes.len() as i64 * 1_000_000) / 192000;
        wait_until(at - buf).await;
        let output = frame_output(*g.output.lock().unwrap());
        let local_side = output.side();
        let sent = output != Output::Local && current().is_some_and(|x| Arc::ptr_eq(g, &x))
            && g.can_share()
            && g.tx
                .send(Frame {
                    side: local_side.other(),
                    at,
                    bytes: Arc::from(bytes),
                })
                .is_ok();
        let tap_music = crate::audio_tap::music_route();
        if tap_music.tap {
            music_tap.send(bytes, at);
        }
        if sent {
            let now = us() as u64;
            let last = g.last.swap(now, AcqRel);
            if last == 0 || now.saturating_sub(last) > 600_000 {
                log::info!("Колонки: передаю PCM из плеера ({local_side:?})");
            }
        }
        let side = if sent { local_side } else { Side::Both };
        let deadline = at + g.cfg.delay * 1000;
        let mute_local = output == Output::Remote || !tap_music.local;
        let send_ref = !mono
            && !mute_local
            && crate::bluetooth::output_pcm_for(crate::bluetooth::AudioRole::Music).is_none();
        self.queue.push_back((
            deadline,
            if mute_local {
                vec![0; bytes.len() / if mono { 2 } else { 1 }]
            } else {
                convert(bytes, side, eq, mono)
            },
            send_ref,
        ));
        while self
            .queue
            .front()
            .is_some_and(|(t, _, _)| *t <= self.next - buf)
        {
            self.output(writer).await?;
        }
        Ok(())
    }
    async fn output(&mut self, writer: &mut (impl tokio::io::AsyncWrite + Unpin)) -> io::Result<()> {
        if let Some((at, mut data, send_ref)) = self.queue.pop_front() {
            wait_until(at).await;
            // A transfer can happen while older frames are still buffered.
            let remote = frame_output(*self.group.output.lock().unwrap()) == Output::Remote
                || !crate::audio_tap::music_route().local;
            if remote {
                data.fill(0);
            } else if send_ref {
                crate::audio::send_vqe_ref_stereo_48k(&data);
            }
            timeout(Duration::from_secs(2), writer.write_all(&data)).await??;
        }
        Ok(())
    }
    pub async fn finish(&mut self, writer: &mut (impl tokio::io::AsyncWrite + Unpin)) -> io::Result<()> {
        while !self.queue.is_empty() {
            self.output(writer).await?;
        }
        Ok(())
    }
}

/// One synchronized PCM stream per official YouTube process. Keep the final
/// ALSA writer in the plugin so cancellation and old cores still work locally.
/// Bluetooth has a single client, so there the core plays the stream itself.
pub(crate) struct PluginOutput {
    lead: Option<Lead>,
    eq: MusicEq,
    speaker: Option<Speaker>,
    tap: crate::audio_tap::MusicTap,
}

struct Speaker {
    device: String,
    /// None: the stream has ended and the speaker plays out the rest.
    pipe: Option<crate::mp3_stream::Pipe>,
    output: crate::mp3_stream::Output,
}

// Gain is per packet, before EQ and fan-out. Never touch the speaker mixer.
fn attenuate_pcm(bytes: &mut [u8], percent: i32) {
    if percent == 100 { return; }
    for sample in bytes.chunks_exact_mut(2) {
        let v = i16::from_le_bytes([sample[0], sample[1]]);
        sample.copy_from_slice(&((i32::from(v) * percent / 100) as i16).to_le_bytes());
    }
}

impl PluginOutput {
    pub(crate) fn route_info() -> Value {
        let multiroom = Lead::connected().is_some();
        let eq_active = crate::mp3_stream::eq_active();
        let device = crate::bluetooth::output_pcm_for(crate::bluetooth::AudioRole::Music);
        let bt_mixer = device.as_deref().is_some_and(crate::bluetooth::mix::mixes);
        json!({
            "needs_core_pcm": multiroom || eq_active || bt_mixer || crate::audio_tap::music_route().tap,
            "multiroom": multiroom, "eq_active": eq_active, "bt_mixer": bt_mixer,
            "device": device, "pcm_gain": true,
        })
    }

    /// Play on the Bluetooth speaker together with the voice. The pipe paces the plugin.
    async fn play(&mut self, device: &str, pcm: &[u8]) -> Result<(), String> {
        if self.speaker.as_ref().is_none_or(|s| s.device != device || s.pipe.is_none()) {
            self.speaker = None;
            let (pipe, output) = crate::mp3_stream::Output::open(None, Some(device))?;
            self.speaker = Some(Speaker { device: device.into(), pipe: Some(pipe), output });
        }
        let Some(pipe) = self.speaker.as_mut().and_then(|s| s.pipe.as_mut()) else { return Ok(()) };
        let result = crate::mp3_stream::write_audio(pipe, pcm).await;
        if result.is_err() { self.speaker = None; }
        result.map_err(|e| format!("Bluetooth: {e}"))
    }

    pub(crate) async fn route(slot: &mut Option<Self>, request: Value) -> Result<Value, String> {
        use base64::{Engine, engine::general_purpose::STANDARD as B64};
        let raw = request["pcm"].as_str().filter(|s| s.len() <= 30720).ok_or("PCM")?;
        let gain = match request.get("gain_percent") {
            None => 100,
            Some(v) => v.as_u64().filter(|&n| n <= 100).ok_or("gain_percent")? as i32,
        };
        if request["first"] == true {
            *slot = None;
        }
        let mut local = Vec::new();
        let bt_device = crate::bluetooth::output_pcm_for(crate::bluetooth::AudioRole::Music);
        let mixer = bt_device.clone().filter(|pcm| crate::bluetooth::mix::mixes(pcm));
        if mixer.is_none() && let Some(output) = slot {
            output.speaker = None;
        }
        let tap_music = crate::audio_tap::music_route();
        if raw.is_empty() {
            if let Some(output) = slot {
                let mut drained = true;
                if let Some(lead) = output.lead.as_mut() {
                    lead.output(&mut local).await.map_err(|e| e.to_string())?;
                    drained = lead.queue.is_empty();
                }
                if let Some(device) = &mixer && output.speaker.is_some() {
                    if !local.is_empty() {
                        output.play(device, &std::mem::take(&mut local)).await?;
                    }
                    if drained && let Some(speaker) = output.speaker.as_mut() {
                        speaker.pipe = None;
                        drained = speaker.output.ended();
                        if !drained { sleep(Duration::from_millis(20)).await; }
                    }
                }
                if drained { *slot = None; }
            }
            if mixer.is_some() {
                return Ok(json!({"active": slot.is_some(), "paced": true, "pcm": ""}));
            }
            let mut resp = json!({"active": slot.is_some(), "paced": true, "pcm": B64.encode(local)});
            if let Some(dev) = bt_device {
                resp["device"] = dev.into();
            }
            return Ok(resp);
        }
        let lead_now = Lead::connected();
        if slot.as_ref().is_some_and(|s| {
            s.lead.as_ref().is_some_and(Lead::stale) || (s.lead.is_none() && lead_now.is_some())
        }) {
            // Buffer belongs to the old pair or transitioning between solo EQ and multiroom.
            *slot = None;
        }
        if slot.is_none() {
            if let Some(lead) = lead_now {
                *slot = Some(Self { lead: Some(lead), eq: MusicEq::new(), speaker: None, tap: Default::default() });
            } else if gain != 100 || mixer.is_some() || crate::mp3_stream::eq_active() || tap_music.tap {
                *slot = Some(Self { lead: None, eq: MusicEq::new(), speaker: None, tap: Default::default() });
            }
        }
        let Some(output) = slot else {
            return Ok(bt_device.map_or(Value::Null, |dev| json!({"active": false, "device": dev})));
        };
        let mut bytes = B64.decode(raw).map_err(|_| "PCM")?;
        if bytes.len() < 4 || bytes.len() % 4 != 0 {
            return Err("PCM".into());
        }
        attenuate_pcm(&mut bytes, gain);
        let paced = if let Some(lead) = output.lead.as_mut() {
            lead.push(&bytes, &mut output.eq, false, &mut local, &mut output.tap).await.map_err(|e| e.to_string())?;
            true
        } else {
            if tap_music.tap {
                output.tap.send(&bytes, 0);
            }
            output.eq.process_s16le(&mut bytes);
            local = bytes;
            false
        };
        if !tap_music.local && output.lead.is_none() {
            local.fill(0);
        }
        if let Some(device) = &mixer {
            if !local.is_empty() { output.play(device, &local).await?; }
            return Ok(json!({"active": true, "paced": true, "pcm": ""}));
        }
        let mut resp = json!({"active": slot.is_some(), "paced": paced, "pcm": B64.encode(local)});
        if let Some(dev) = bt_device {
            resp["device"] = dev.into();
        }
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn loopback_stream_and_clock() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap();
        let key = random().unwrap();
        let job = tokio::spawn(async move {
            let (mut s, _) = server.accept().await.unwrap();
            let (mut c, _) = hello(&mut s, &key, true).await.unwrap();
            for n in 0..24 {
                c.send(&mut s, vec![n; 4608]).await.unwrap();
            }
        });
        let mut s = TcpStream::connect(address).await.unwrap();
        let (mut c, offset) = hello(&mut s, &key, false).await.unwrap();
        assert!(offset.abs() < 50_000);
        for n in 0..24 {
            assert_eq!(c.read(&mut s).await.unwrap(), vec![n; 4608]);
        }
        job.await.unwrap();
    }
    #[test]
    fn draining_buffered_frames_is_not_clock_drift() {
        let mut late = LateFrames::default();
        for now in 0..100 { assert!(!late.expired(now)); }
        late.reset();
        assert!(!late.expired(900_000));
        assert!(late.expired(1_200_000));
    }

    #[tokio::test]
    async fn sound_check_does_not_change_the_next_song_or_parallel_player() {
        CHANNEL_CHECK.scope(Side::Right, async {
            assert_eq!(frame_output(Output::Local), Output::Shared(Side::Right));
            let other = tokio::spawn(async { frame_output(Output::Local) }).await.unwrap();
            assert_eq!(other, Output::Local);
        }).await;
        assert_eq!(frame_output(Output::Local), Output::Local);
    }

    #[test]
    fn output_changes_preserve_pair_identity_and_clear_the_previous_destination() {
        let mut cfg = Config {
            host: None, key: [2; 16], side: Side::Right, delay: -5,
            remote_only: false, local_only: false, partner: Some("partner".into()),
            partners: Vec::new(), sticky: false, sync_volume: false,
        };
        for wanted in [Output::Remote, Output::Local, Output::Shared(Side::Left)] {
            cfg = serde_json::from_slice(&serde_json::to_vec(&wanted.apply(&cfg)).unwrap()).unwrap();
            assert_eq!(Output::from_config(&cfg), wanted);
            assert!(!(cfg.local_only && cfg.remote_only));
            assert_eq!(cfg.partner.as_deref(), Some("partner"));
            assert_eq!(cfg.delay, -5);
        }
    }

    #[test]
    fn config_all_partners_deduplicates_and_deserializes_legacy_json() {
        let legacy = json!({
            "host": null,
            "key": [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16],
            "side": "both",
            "delay": 0,
            "partner": "p1"
        });
        let cfg: Config = serde_json::from_value(legacy).unwrap();
        assert_eq!(cfg.all_partners(), vec!["p1"]);
        assert!(!cfg.sticky);

        let multi = Config {
            partners: vec!["p1".into(), "p2".into(), "p3".into(), "p2".into()],
            sticky: true,
            ..cfg
        };
        assert_eq!(multi.all_partners(), vec!["p1", "p2", "p3"]);
        assert!(multi.sticky);
    }

    fn test_lead() -> Lead {
        let group = Arc::new(Group {
            cfg: Config {
                host: None, key: [3; 16], side: Side::Both, delay: 0,
                remote_only: false, local_only: false, partner: Some("listener".into()),
                partners: Vec::new(), sticky: false, sync_volume: false,
            },
            output: Mutex::new(Output::Shared(Side::Both)),
            partners: Mutex::new(vec!["listener".into()]),
            sticky: AtomicBool::new(false),
            sync_volume: AtomicBool::new(false),
            local_detached: AtomicBool::new(false),
            app: Weak::new(),
            tx: broadcast::channel(24).0,
            listener_failed: AtomicBool::new(false),
            peers: AtomicUsize::new(1),
            last: AtomicU64::new(0),
        });
        Lead { group, next: 0, queue: Default::default() }
    }

    #[tokio::test(start_paused = true)]
    async fn changing_stereo_partner_cancels_pending_local_playout() {
        let mut lead = test_lead();
        lead.queue.push_back((us() + BUFFER, vec![1, 2, 3, 4], false));
        let group = lead.group.clone();
        let mut speaker = Vec::new();
        let (drained, _) = tokio::join!(
            biased;
            orion::drain(&mut lead, &mut speaker, |l| orion::same_partner(l, "listener")),
            async { *group.partners.lock().unwrap() = vec!["other".into()]; }
        );
        assert!(!drained.unwrap());
        assert!(speaker.is_empty());
    }

    #[tokio::test]
    async fn moving_music_silences_pcm_already_queued_on_the_leader() {
        let mut lead = test_lead();
        let mut speaker = Vec::new();
        // Both blocks were decoded before the destination changed.
        lead.queue.push_back((0, vec![1, 2, 3, 4], false));
        lead.queue.push_back((0, vec![5, 6, 7, 8], false));
        lead.output(&mut speaker).await.unwrap();
        *lead.group.output.lock().unwrap() = Output::Remote;
        lead.finish(&mut speaker).await.unwrap();
        assert_eq!(speaker, [1, 2, 3, 4, 0, 0, 0, 0]);

        *lead.group.output.lock().unwrap() = Output::Shared(Side::Both);
        lead.queue.push_back((0, vec![9, 10, 11, 12], false));
        lead.finish(&mut speaker).await.unwrap();
        assert_eq!(&speaker[8..], &[9, 10, 11, 12]);
    }

    #[test]
    fn stereo_roles_and_mono_output() {
        let mut eq = MusicEq::new();
        let input = [12, 0, 20, 0];
        assert_eq!(Side::Left.other().split(12., 20.), (20., 20.));
        assert_eq!(convert(&input, Side::Left, &mut eq, false), [12, 0, 12, 0]);
        assert_eq!(convert(&input, Side::Right, &mut eq, true), [20, 0]);
        assert_eq!(convert(&input, Side::Both, &mut eq, true), [16, 0]);
    }

    #[test]
    fn detach_follower_local_hides_follower_and_receiving_without_dropping_group() {
        let group = Arc::new(Group {
            cfg: Config {
                host: Some(Ipv4Addr::LOCALHOST),
                key: [5; 16],
                side: Side::Both,
                delay: 0,
                remote_only: false,
                local_only: false,
                partner: Some("lead".into()),
                partners: Vec::new(),
                sticky: false,
                sync_volume: false,
            },
            output: Mutex::new(Output::Shared(Side::Both)),
            partners: Mutex::new(vec!["lead".into()]),
            sticky: AtomicBool::new(false),
            sync_volume: AtomicBool::new(false),
            local_detached: AtomicBool::new(false),
            app: Weak::new(),
            tx: broadcast::channel(4).0,
            listener_failed: AtomicBool::new(false),
            peers: AtomicUsize::new(1),
            last: AtomicU64::new(us() as u64),
        });
        assert!(!group.is_detached());
        group.local_detached.store(true, Release);
        group.last.store(0, Release);
        assert!(group.is_detached());
        assert_eq!(group.peers.load(Acquire), 1);
    }
}

#[cfg(test)]
mod plugin_gain_tests {
    use super::*;

    #[test]
    fn stereo_gain_preserves_sign_and_full_scale() {
        let original = [0, 128, 255, 127];
        for (gain, expected) in [(0, [0; 4]), (50, [0, 192, 255, 63]), (100, original)] {
            let mut data = original;
            attenuate_pcm(&mut data, gain);
            assert_eq!(data, expected);
        }
    }

    #[tokio::test]
    async fn independent_streams_do_not_share_gain_or_reset_each_other() {
        let (mut a, mut b) = (None, None);
        for (slot, gain, expected) in [
            (&mut a, 50, "9AEM/g=="),
            (&mut b, 0, "AAAAAA=="),
        ] {
            let req = json!({"first":true,"pcm":"6AMY/A==","gain_percent":gain});
            assert_eq!(PluginOutput::route(slot, req).await.unwrap()["pcm"], expected);
        }
        let end = PluginOutput::route(&mut b, json!({"pcm":""})).await.unwrap();
        assert_eq!(end["active"], false);
        assert!(b.is_none() && a.is_some());
        let next = PluginOutput::route(&mut a, json!({"pcm":"6AMY/A==","gain_percent":50})).await.unwrap();
        assert_eq!(next["pcm"], "9AEM/g==");
    }

    #[tokio::test]
    async fn gain_is_local_to_one_packet() {
        let mut slot = None;
        for gain in [-1, 101, 999] {
            assert!(PluginOutput::route(&mut slot, json!({"pcm":"6AMY/A==","gain_percent":gain})).await.is_err());
            assert!(slot.is_none());
        }
        for (gain, expected) in [(Some(50), "9AEM/g=="), (Some(0), "AAAAAA=="), (None, "6AMY/A==")] {
            let mut request = json!({"pcm":"6AMY/A=="});
            if let Some(gain) = gain { request["gain_percent"] = gain.into(); }
            let response = PluginOutput::route(&mut slot, request).await.unwrap();
            assert_eq!(response["pcm"], expected);
        }
    }
}

#[cfg(test)]
mod orion_tests {
    use super::*;

    #[test]
    fn only_a_single_stereo_follower_receives_the_orion_source() {
        let ids = vec!["right".to_owned()];
        for side in [Side::Left, Side::Right] {
            assert_eq!(stereo_partner(false, Output::Shared(side), &ids), Some("right"));
            assert_eq!(stereo_partner(true, Output::Shared(side), &ids), None);
        }
        for output in [Output::Local, Output::Remote, Output::Shared(Side::Both)] {
            assert_eq!(stereo_partner(false, output, &ids), None);
        }
        assert_eq!(stereo_partner(false, Output::Shared(Side::Left), &[]), None);
        assert_eq!(stereo_partner(false, Output::Shared(Side::Left), &["a".into(), "b".into()]), None);
    }
}
