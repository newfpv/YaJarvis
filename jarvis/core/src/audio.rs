//! Звук колонки: микрофон — обработанный канал vqe_0 (эхо- и шумоподавление Яндекса) через наш
//! vqe_tap.so в maind; динамик — aplay в тот же ALSA-микшер, что и у Алисы.

use jarvis_dsp::{
    audio::{Limiter, OUT_RATE, Upsampler, gain_pcm},
    render::RenderResampler,
};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

pub const MIC_RATE: u32 = 16000;

/// Время приёма до постановки в очередь. Медленный подписчик может
/// получить кадр уже после смены режима микрофона.
#[derive(Clone)]
pub struct Frame {
    pub received_at: Instant,
    pcm: Arc<[i16]>,
}

impl std::ops::Deref for Frame {
    type Target = [i16];
    fn deref(&self) -> &[i16] { &self.pcm }
}

fn now_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Микрофон: датаграммы PCM s16le 16 кГц от vqe_tap.so, раздаются подписчикам.
pub struct Mic {
    path: PathBuf,
    subs: Mutex<HashMap<u64, SyncSender<Frame>>>,
    next: AtomicU64,
    seen: AtomicU64,
    frames: AtomicU64,
    opens: AtomicU64,
    muted: AtomicBool,
    external_until: AtomicU64,
    tap_until: AtomicU64,
    bt_changed: AtomicU64,
    last_signal: AtomicU64,
    /// Общее усиление (дБ) для всех подписчиков: слово, ИИ, записи для обучения.
    pub gain_db: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl Mic {
    pub fn new(path: PathBuf, gain_db: Box<dyn Fn() -> i64 + Send + Sync>) -> Arc<Mic> {
        Arc::new(Mic {
            path,
            subs: Mutex::default(),
            next: AtomicU64::new(0),
            seen: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            opens: AtomicU64::new(0),
            muted: AtomicBool::new(false),
            external_until: AtomicU64::new(0),
            tap_until: AtomicU64::new(0),
            bt_changed: AtomicU64::new(0),
            last_signal: AtomicU64::new(0),
            gain_db,
        })
    }

    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Release);
        crate::vqe_ctl::set_mute(m);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }

    pub fn set_external_override(&self, on: bool) {
        let was = self.external_until.swap(if on { now_ms() + 600 } else { 0 }, Ordering::AcqRel);
        if (was != 0) != on { self.bluetooth_changed(); }
    }

    pub fn is_external_override(&self) -> bool {
        let now = now_ms();
        self.external_until.load(Ordering::Acquire) > now || self.tap_until.load(Ordering::Acquire) > now
    }

    pub(crate) fn bluetooth_changed(&self) {
        self.bt_changed.store(now_ms(), Ordering::Release);
    }

    // Учитываем даже изменение на один отсчёт. Это проверка доставки
    // сигнала до усиления, а не детектор речи.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn signal_recent(&self) -> bool {
        let last = self.last_signal.load(Ordering::Relaxed);
        last != 0 && now_ms().saturating_sub(last) < 3000
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn bluetooth_capture_stalled(&self) -> bool {
        let changed = self.bt_changed.load(Ordering::Acquire);
        let now = now_ms();
        let signal = self.last_signal.load(Ordering::Relaxed);
        changed != 0 && !self.is_muted() && !self.is_external_override()
            && now.saturating_sub(changed) <= 30_000
            && now.saturating_sub(changed.max(signal)) >= 6000
    }

    /// Подписаться: кадры по ~10 мс; медленный подписчик теряет кадры, а не тормозит остальных.
    pub fn subscribe(&self, buf: usize) -> (u64, Receiver<Frame>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = sync_channel(buf);
        self.subs.lock().unwrap().insert(id, tx);
        (id, rx)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.subs.lock().unwrap().remove(&id);
    }

    /// Микрофон на связи: кадр был за последние 3 с.
    pub fn online(&self) -> bool {
        let last = self.seen.load(Ordering::Relaxed);
        last > 0 && now_ms().saturating_sub(last) < 3000
    }

    /// Счётчики приёма для диагностики: по ним видно, идёт ли звук от перехватчика прямо сейчас (#151).
    pub fn delivery(&self) -> serde_json::Value {
        let last = self.seen.load(Ordering::Relaxed);
        serde_json::json!({
            "frames": self.frames.load(Ordering::Relaxed),
            "last_frame_ms": (last > 0).then(|| now_ms().saturating_sub(last)),
            "socket_opens": self.opens.load(Ordering::Relaxed),
        })
    }

    #[cfg(target_os = "linux")]
    pub fn received_frames(&self) -> bool {
        self.seen.load(Ordering::Relaxed) != 0
    }

    /// Короткое объяснение, почему звук с микрофона ещё не поступает.
    pub fn why(&self) -> String {
        if self.online() {
            return String::new();
        }
        #[cfg(target_os = "linux")]
        {
            let no_mic = std::path::Path::new("/data/opt/jarvisd/no-mic").exists();
            let no_alice = !no_mic
                && (std::path::Path::new("/data/opt/jarvisd/no-alice").exists()
                    || crate::vqe_ctl::is_standalone_vqe());
            let maps = crate::alice::voice_daemon_maps();
            let model_id = crate::hardware::station_model().id;
            let has_hifi_dsp = std::path::Path::new("/dev/hifi4dsp0").exists();
            if !no_mic && !maps.is_empty() && maps.iter().all(|m| classify_platformd_maps(m) == "loaded")
                && let Some(hint) = self.socket_hint()
            {
                return hint.into();
            }
            return why_from_state(no_mic, no_alice, &maps, model_id, has_hifi_dsp);
        }
        #[cfg(not(target_os = "linux"))]
        String::new()
    }

    #[cfg(target_os = "linux")]
    fn socket_hint(&self) -> Option<&'static str> {
        use std::{io::Read, os::unix::fs::FileTypeExt};
        if !self.path.metadata().is_ok_and(|m| m.file_type().is_socket()) {
            return Some("перехват загружен, но сокет микрофона не открыт");
        }
        let mut path = self.path.as_os_str().to_os_string();
        path.push(".diag");
        let mut note = String::new();
        std::fs::File::open(path).ok()?.take(16 << 10).read_to_string(&mut note).ok()?;
        if note.lines().any(|line| line == "socket create_failed") {
            return Some("перехват загружен, но не смог создать сокет отправки звука");
        }
        if note.lines().any(|line| line == "socket send errno=0") {
            return None;
        }
        note.lines()
            .filter_map(|line| line.strip_prefix("socket send errno=")?.parse::<i32>().ok())
            .last()
            .map(|code| match code {
                libc::EACCES | libc::EPERM => "у перехватчика нет доступа к сокету микрофона",
                libc::ENOENT | libc::ECONNREFUSED => "перехватчик не смог доставить звук до сокета микрофона",
                _ => "ошибка передачи звука в сокет микрофона, см. отчёт во вкладке «Логи»",
            })
    }

    /// Раздать кадр (из сокета или для тестов).
    pub fn publish(&self, pcm: Vec<i16>) {
        if self.is_external_override() {
            return;
        }
        if !self.is_muted() && pcm.windows(2).any(|s| s[0] != s[1]) {
            self.last_signal.store(now_ms(), Ordering::Relaxed);
        }
        self.publish_inner(pcm);
    }

    /// Раздать кадр с внешнего источника (микрофон Bluetooth-гарнитуры).
    pub fn publish_external(&self, pcm: Vec<i16>) {
        // Только живой поток SCO удерживает вход. Зависший arecord не может
        // навсегда отключить встроенные микрофоны и watchdog.
        if self.external_until.fetch_update(Ordering::AcqRel, Ordering::Acquire, |until|
            (until != 0).then(|| now_ms() + 600)).is_err() { return; }
        self.publish_inner(pcm);
    }

    /// У выбранной гарнитуры приоритет. Плагин не продлевает захват SCO
    /// и не отмечает смену устройства Bluetooth для watchdog.
    pub fn feed_external(&self, pcm: Vec<i16>) {
        let now = now_ms();
        if self.is_muted() || self.external_until.load(Ordering::Acquire) > now { return; }
        self.tap_until.store(now + 600, Ordering::Release);
        self.publish_inner(pcm);
    }

    fn publish_inner(&self, mut pcm: Vec<i16>) {
        let received_at = Instant::now();
        if self.muted.load(Ordering::Acquire) {
            pcm.fill(0);
        } else {
            gain_pcm(&mut pcm, (self.gain_db)());
        }
        let f = Frame { received_at, pcm: pcm.into() };
        self.seen.store(now_ms(), Ordering::Relaxed);
        self.frames.fetch_add(1, Ordering::Relaxed);
        let mut subs = self.subs.lock().unwrap();
        subs.retain(|_, tx| !matches!(tx.try_send(f.clone()), Err(TrySendError::Disconnected(_))));
    }

    /// Слушать сокет (в своём потоке): упал — повтор через 3 с.
    pub fn run(self: Arc<Self>) {
        thread::Builder::new()
            .name("mic".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                loop {
                    if let Err(e) = self.serve() {
                        log::info!("микрофон: {e} — повтор через 3 с");
                    }
                    thread::sleep(Duration::from_secs(3));
                }
            })
            .expect("поток микрофона");
    }

    #[cfg(unix)]
    fn serve(&self) -> std::io::Result<()> {
        use std::os::unix::{fs::PermissionsExt, net::UnixDatagram};
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::remove_file(&self.path);
        let sock = UnixDatagram::bind(&self.path)?;
        self.opens.fetch_add(1, Ordering::Relaxed);
        // maind пишет от root, но на других прошивках может быть другой пользователь
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o666));
        let mut buf = [0u8; 4096];
        loop {
            let n = sock.recv(&mut buf)?;
            if n < 2 {
                continue;
            }
            let pcm = buf[..n / 2 * 2].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
            self.publish(pcm);
        }
    }

    #[cfg(not(unix))]
    fn serve(&self) -> std::io::Result<()> {
        Err(std::io::Error::other("микрофон есть только на колонке"))
    }
}

/// Три канала для детекторов слова, как у штатной Алисы (их шлёт jarvis-vqe, а рядом с Алисой — vqe_tap):
/// основной, BNR (при прямом захвате ALSA — с усилением тихой речи) и сырой микрофон — кадрами `[i16; 3]`.
pub struct MultiMic {
    fifo: Mutex<MultiQueue>,
    seen: AtomicU64,
}

#[derive(Default)]
struct MultiQueue {
    frames: VecDeque<[i16; 3]>,
    raw_alsa: bool,
}

/// VQE отдаёт звук блоками: Миди по 480 отсчётов, Мини 2 по 512. Пока поток движка занят
/// распознаванием, в очереди успевают собраться два-три блока, и терять их нельзя.
const MULTI_BLOCK: usize = 512;
const MULTI_LAG_MAX: usize = 3 * MULTI_BLOCK;
const MULTI_LAG_KEEP: usize = MULTI_BLOCK;

pub fn multi() -> &'static MultiMic {
    static MULTI: OnceLock<MultiMic> = OnceLock::new();
    MULTI.get_or_init(|| MultiMic { fifo: Mutex::default(), seen: AtomicU64::new(0) })
}

impl MultiMic {
    /// Поток идёт: датаграмма была за последнюю секунду.
    pub fn online(&self) -> bool {
        let last = self.seen.load(Ordering::Relaxed);
        last > 0 && now_ms().saturating_sub(last) < 1000
    }

    fn push(&self, frames: &[[i16; 3]], raw_alsa: bool) {
        // A queue which take() already treats as offline belongs to the old stream.
        let mut q = self.fifo.lock().unwrap();
        if q.raw_alsa != raw_alsa || !self.online() {
            q.frames.clear();
            q.raw_alsa = raw_alsa;
        }
        // Keep the same tail without allocating space for discarded input.
        let total = q.frames.len() + frames.len();
        if total > MULTI_LAG_MAX {
            let discard = total - MULTI_LAG_KEEP;
            let old = discard.min(q.frames.len());
            q.frames.drain(..old);
            q.frames.extend(&frames[discard - old..]);
        } else {
            q.frames.extend(frames);
        }
        self.seen.store(now_ms(), Ordering::Relaxed);
    }

    /// Столько же кадров, сколько в кадре основного микрофона. None — потока нет или он не успел:
    /// тогда детекторы получают основной канал, как раньше.
    pub fn take(&self, n: usize) -> Option<(Vec<[i16; 3]>, bool)> {
        if n == 0 || !self.online() {
            return None;
        }
        let mut q = self.fifo.lock().unwrap();
        if q.frames.len() < n {
            return None;
        }
        Some((q.frames.drain(..n).collect(), q.raw_alsa))
    }

    /// Слушать сокет в своём потоке, пока каналы нужны; сокет упал — повтор через 3 с.
    /// Не нужны — сокета нет, и отправитель их даже не готовит.
    pub fn run(path: PathBuf, wanted: impl Fn() -> bool + Send + 'static) {
        thread::Builder::new()
            .name("mic-multi".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                loop {
                    if wanted() && let Err(e) = multi().serve(&path, &wanted) {
                        log::info!("микрофон (три канала): {e} — повтор через 3 с");
                    }
                    let _ = std::fs::remove_file(&path);
                    thread::sleep(Duration::from_secs(3));
                }
            })
            .expect("поток микрофона (три канала)");
    }

    #[cfg(unix)]
    fn serve(&self, path: &Path, wanted: &dyn Fn() -> bool) -> std::io::Result<()> {
        use std::os::unix::{fs::PermissionsExt, net::UnixDatagram};
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::remove_file(path);
        let sock = UnixDatagram::bind(path)?;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666));
        sock.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut buf = [0u8; 6 * 1024];
        let mut frames = Vec::with_capacity(1024);
        let mut checked = Instant::now();
        loop {
            if checked.elapsed() >= Duration::from_secs(2) {
                if !wanted() { return Ok(()); }
                checked = Instant::now();
            }
            let n = match sock.recv(&mut buf) {
                Ok(n) => n,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => continue,
                Err(e) => return Err(e),
            };
            frames.clear();
            frames.extend(parse_multi(&buf[..n]));
            if !frames.is_empty() {
                self.push(&frames, raw_multi_packet(&buf[..n]));
            }
        }
    }

    #[cfg(not(unix))]
    fn serve(&self, _path: &Path, _wanted: &dyn Fn() -> bool) -> std::io::Result<()> {
        Err(std::io::Error::other("микрофон есть только на колонке"))
    }
}

// Метка RAW1 относится ко второму каналу детектора, в том числе на Миди v4.
fn raw_multi_packet(bytes: &[u8]) -> bool {
    bytes.len() % 6 == 4 && bytes.ends_with(b"RAW1")
}

/// Датаграмма jarvis-vqe: кадры по 3 отсчёта s16le подряд; неполный хвост отбрасываем.
fn parse_multi(bytes: &[u8]) -> impl Iterator<Item = [i16; 3]> + '_ {
    bytes.chunks_exact(6).map(|c| {
        [
            i16::from_le_bytes([c[0], c[1]]),
            i16::from_le_bytes([c[2], c[3]]),
            i16::from_le_bytes([c[4], c[5]]),
        ]
    })
}

/// Усиление голоса Джарвиса при громкости 100% (голос моделей приходит тихим, около −22 дБ):
/// ×6,5 с ограничителем даёт речь около −8 дБ — чуть громче Алисы.
pub(crate) const PLAY_GAIN: f64 = 4.5;

static APLAY_LOW_LATENCY_OK: AtomicBool = AtomicBool::new(true);

/// Куда играет плеер: свой процесс вывода или общий микшер Bluetooth-колонки.
enum Sink {
    Process(Child),
    Mixer(crate::bluetooth::mix::Input),
}

impl Sink {
    fn running(&mut self) -> bool {
        match self {
            Sink::Process(child) => matches!(child.try_wait(), Ok(None)),
            Sink::Mixer(input) => input.ended().is_none(),
        }
    }

    fn interrupt(&self) {
        match self {
            Sink::Process(child) => interrupt(child),
            Sink::Mixer(input) => input.cancel(),
        }
    }

    fn reap(&mut self) {
        if let Sink::Process(child) = self { reap_interrupted(child); }
    }

    /// Дождаться конца. Код завершения есть только у процесса.
    fn wait(&mut self, timeout: Duration, cancelled: impl Fn() -> bool) -> std::io::Result<Option<std::process::ExitStatus>> {
        let input = match self {
            Sink::Process(child) => return wait_child(child, timeout, cancelled).map(Some),
            Sink::Mixer(input) => input,
        };
        // Колонка доигрывает дольше динамика Станции.
        let timeout = timeout.max(crate::bluetooth::mix::DELAY * 2);
        let start = Instant::now();
        loop {
            if let Some(result) = input.ended() { return result.map(|()| None); }
            let error = if cancelled() {
                std::io::ErrorKind::Interrupted
            } else if start.elapsed() > timeout {
                std::io::ErrorKind::TimedOut
            } else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            input.cancel();
            return Err(error.into());
        }
    }
}

struct Playing {
    sink: Option<Sink>,
    /// Bluetooth-выход, на котором открыт плеер. None — динамик Станции.
    bt_pcm: Option<String>,
    queue: Option<SyncSender<Vec<u8>>>,
    pump: Option<thread::JoinHandle<std::io::Result<()>>>,
    exited: Arc<AtomicBool>,
    low_latency: bool,
    tap_gen: u64,
    role: crate::bluetooth::AudioRole,
    lim: Limiter,
    up: Option<Upsampler>,
    boost: f64,
    direct: bool,
    /// Голос идёт мимо Master (музыка Алисы приглушена): сами умножаем на прежний уровень Master.
    bypass_gain: Option<f32>,
    shaped: Vec<i16>,
    /// Тембр голоса; системным сигналам не нужен.
    tone: Option<crate::tone::Voice>,
    up_buf: Vec<i16>,
    /// Байт в очереди к aplay (ещё не отданы в его pipe): по ним видно, насколько голос отстаёт.
    queued: Arc<AtomicUsize>,
    /// Байт в секунду на входе aplay (моно s16le).
    out_bps: usize,
    /// Частота PCM, которую нам дают (до апсемплинга).
    in_rate: usize,
    /// Уже писали в журнал, что голос отстаёт (сбрасывается, когда догнали).
    lag_noted: bool,
    /// Сколько секунд пауз выкинули, догоняя.
    skipped: f64,
}

/// Синтез может отдать всю фразу сразу. Очередь ограничена и по числу кусков, и по длительности:
/// если динамик завис, память не растёт без предела.
const PLAY_QUEUE_CHUNKS: usize = 4096;
const PLAY_QUEUE_SECS: usize = 60;

impl Drop for Playing {
    fn drop(&mut self) {
        self.exited.store(true, Ordering::Release);
        self.queue.take();
        if let Some(sink) = self.sink.as_mut()
            && sink.running()
        {
            sink.interrupt();
            sink.reap();
        }
        if self.tap_gen != 0 {
            crate::audio_tap::send_voice_stop(self.role, self.tap_gen);
        }
    }
}

struct ClosingGuard(Arc<(Mutex<usize>, Condvar)>);

impl Drop for ClosingGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        let mut n = lock.lock().unwrap();
        *n = n.saturating_sub(1);
        cvar.notify_all();
    }
}

/// Живой голос (разговор) отстаёт больше этого: тихие куски выкидываем, пока не догоним.
const LIVE_LAG_MAX: f64 = 0.45;
/// Отставание опустилось до этого — считаем, что догнали.
const LIVE_LAG_OK: f64 = 0.2;

/// Плеер: один ответ = один процесс вывода. Стоп — SIGINT: aplay сам корректно отцепляется от dmix.
pub struct Player {
    cur: Mutex<Option<Playing>>,
    // finish_checked removes Playing before the pump finishes draining. Keep
    // its reference available to the mic until the last write reaches ALSA.
    reference: Arc<Mutex<PlaybackReference>>,
    closing: Arc<(Mutex<usize>, Condvar)>,
    generation: AtomicU64,
    mini1_pcm: Option<PathBuf>,
    /// 0..100, читается на каждом куске.
    pub volume: Box<dyn Fn() -> i64 + Send + Sync>,
    /// Поправка к громкости голоса от громкости самой колонки (1 — без поправки).
    pub trim: Box<dyn Fn() -> f64 + Send + Sync>,
}

impl Player {
    pub fn new(data: &Path, volume: Box<dyn Fn() -> i64 + Send + Sync>, trim: Box<dyn Fn() -> f64 + Send + Sync>) -> Arc<Player> {
        let helper = data.join("mini1-pcm");
        let mini1_pcm = helper.is_file().then_some(helper);
        Arc::new(Player {
            cur: Mutex::default(),
            reference: Arc::default(),
            closing: Arc::new((Mutex::new(0), Condvar::new())),
            generation: AtomicU64::new(0),
            mini1_pcm,
            volume,
            trim,
        })
    }

    pub fn playing(&self) -> bool {
        self.cur
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|p| !p.exited.load(Ordering::Acquire))
    }

    /// На сколько звук слышен позже, чем отдан плееру. Динамик Станции — почти сразу.
    pub fn delay(&self) -> Duration {
        match self.cur.lock().unwrap().as_ref().and_then(|p| p.sink.as_ref()) {
            Some(Sink::Mixer(_)) => crate::bluetooth::mix::DELAY,
            _ => Duration::ZERO,
        }
    }

    /// После переподключения получатель может выглядеть так же, но прежний
    /// поток уже закрыт и для следующего ответа нужен новый плеер.
    pub fn moved(&self) -> bool {
        let Some((role, local, token, pcm)) = self.cur.lock().unwrap().as_ref()
            .map(|p| (p.role, p.sink.is_some(), p.tap_gen, p.bt_pcm.clone())) else { return false };
        crate::audio_tap::voice_changed(role, local, token)
            || (local && crate::bluetooth::output_pcm_for(role) != pcm)
    }

    /// Последовательный поток референса (16 кГц моно), отданного в вывод с прошлого вызова.
    pub fn take_render(&self, out: &mut Vec<i16>) -> (u64, bool) {
        out.clear();
        let cur = self.cur.lock().unwrap();
        let playing = cur.as_ref().is_some_and(|p| !p.exited.load(Ordering::Acquire));
        let mut history = self.reference.lock().unwrap();
        history.take_stream(out);
        (history.generation, playing)
    }

    // Called with cur locked. A write that unblocks after SIGINT must not
    // populate the reference of the next answer.
    fn cancel_generation(&self) {
        let mut history = self.reference.lock().unwrap();
        *history = PlaybackReference {
            generation: self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1),
            ..Default::default()
        };
    }

    /// Дождаться завершения фоново закрываемых процессов вывода (SIGINT → SIGKILL) до открытия следующего PCM.
    pub fn wait_released(&self, timeout: Duration) -> bool {
        let (lock, cvar) = &*self.closing;
        let start = Instant::now();
        let mut count = lock.lock().unwrap();
        while *count > 0 {
            let Some(left) = timeout.checked_sub(start.elapsed()) else {
                break;
            };
            let (next, res) = cvar.wait_timeout(count, left).unwrap();
            count = next;
            if res.timed_out() && *count > 0 {
                break;
            }
        }
        *count == 0
    }

    /// Открыть плеер; rate — частота PCM (моно s16le).
    pub fn start(&self, rate: usize) -> std::io::Result<()> {
        self.start_with_role(rate, crate::bluetooth::AudioRole::Voice)
    }

    /// Открыть плеер для конкретной роли (голос или системный сигнал) с учётом Bluetooth-гарнитуры.
    pub fn start_with_role(&self, rate: usize, role: crate::bluetooth::AudioRole) -> std::io::Result<()> {
        self.stop(true);
        self.wait_released(Duration::from_millis(1500));
        let generation = self.generation.load(Ordering::Acquire);
        let (up, out) = if rate > 0 && rate < OUT_RATE && OUT_RATE % rate == 0 { (Some(Upsampler::new(OUT_RATE / rate)), OUT_RATE) } else { (None, rate) };
        let (tap, tap_gen) = crate::audio_tap::begin_voice(role);
        let mut start_guard = TapStopGuard(tap_gen, role);
        if !tap.local {
            let (tx, rx) = sync_channel::<Vec<u8>>(PLAY_QUEUE_CHUNKS);
            let queued = Arc::new(AtomicUsize::new(0));
            let exited = Arc::new(AtomicBool::new(false));
            let (pump_queued, pump_exited) = (queued.clone(), exited.clone());
            let pump = thread::Builder::new()
                .name("tap-pump".into())
                .stack_size(128 * 1024)
                .spawn(move || pump_tap(rx, pump_queued, pump_exited, out, role, tap_gen))?;
            let mut current = self.cur.lock().unwrap();
            if self.generation.load(Ordering::Acquire) != generation {
                exited.store(true, Ordering::Release);
                drop(tx);
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            start_guard.0 = 0;
            *current = Some(Playing {
                sink: None,
                bt_pcm: None,
                queue: Some(tx),
                pump: Some(pump),
                exited,
                low_latency: false,
                tap_gen,
                role,
                lim: Limiter::new(rate),
                up,
                boost: 1.0,
                direct: false,
                bypass_gain: None,
                shaped: Vec::new(),
                // Звук уходит на чужую колонку: тембр настраивали под свою.
                tone: None,
                up_buf: Vec::new(),
                queued,
                out_bps: out.max(1) * 2,
                in_rate: rate.max(1),
                lag_noted: false,
                skipped: 0.0,
            });
            return Ok(());
        }
        let bt_pcm = crate::bluetooth::output_pcm_for(role);
        if bt_pcm.is_none() { crate::dmix::free_abandoned(); }
        let bypass = if bt_pcm.is_none() && self.mini1_pcm.is_none() {
            if role != crate::bluetooth::AudioRole::Cue { crate::speakervol::duck_before_voice(); }
            crate::speakervol::duck_gain().zip(crate::speakervol::bypass_pcm())
        } else {
            None
        };
        let mut low_latency = false;
        let mut cmd = if let Some(ref bt_dev) = bt_pcm {
            let mut cmd = Command::new(if Path::new("/usr/bin/aplay").exists() { "/usr/bin/aplay" } else { "aplay" });
            cmd.args(["-q", "-D", bt_dev, "-t", "raw", "-f", "S16_LE", "-r", &out.to_string(), "-c", "1"]);
            cmd
        } else if let Some(helper) = &self.mini1_pcm {
            let mut cmd = Command::new(helper);
            cmd.env("LD_LIBRARY_PATH", "/system/vendor/quasar/libs").arg(out.to_string());
            cmd
        } else {
            let mut cmd = Command::new(if Path::new("/usr/bin/aplay").exists() { "/usr/bin/aplay" } else { "aplay" });
            let device = bypass.map_or("default", |(_, pcm)| pcm);
            cmd.args(["-q", "-D", device, "-t", "raw", "-f", "S16_LE", "-r", &out.to_string(), "-c", "1"]);
            if APLAY_LOW_LATENCY_OK.load(Ordering::Relaxed) {
                cmd.args(["-B", "80000", "-F", "20000"]);
                low_latency = true;
            }
            cmd
        };
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(target_os = "linux")]
        unsafe {
            use std::os::unix::process::CommandExt;
            let parent_pid = std::process::id() as libc::pid_t;
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
        let (mut sink, stdin): (Sink, Box<dyn std::io::Write + Send>) = match &bt_pcm {
            Some(pcm) if out == OUT_RATE && crate::bluetooth::mix::mixes(pcm) => {
                let (pipe, input) = crate::bluetooth::mix::open(pcm, 1, 8192)?;
                (Sink::Mixer(input), Box::new(pipe))
            }
            _ => {
                let mut child = cmd.spawn()?;
                let stdin = child.stdin.take().unwrap();
                shrink_pipe(&stdin);
                (Sink::Process(child), Box::new(stdin))
            }
        };
        let (tx, rx) = sync_channel::<Vec<u8>>(PLAY_QUEUE_CHUNKS);
        let queued = Arc::new(AtomicUsize::new(0));
        let exited = Arc::new(AtomicBool::new(false));
        let pump_reference = (role == crate::bluetooth::AudioRole::Voice && bt_pcm.is_none())
            .then(|| (self.reference.clone(), generation));
        let pump_queued = queued.clone();
        let pump_exited = exited.clone();
        let send_ref = bt_pcm.is_none() && (self.mini1_pcm.is_none() || out != OUT_RATE);
        let pump = thread::Builder::new()
            .name("aplay-pump".into())
            .stack_size(128 * 1024)
            .spawn(move || pump(stdin, rx, pump_queued, pump_exited, send_ref.then_some(out), pump_reference, out, low_latency, tap_gen, role))?;
        let mut current = self.cur.lock().unwrap();
        if self.generation.load(Ordering::Acquire) != generation {
            drop(tx);
            {
                let (lock, _) = &*self.closing;
                *lock.lock().unwrap() += 1;
            }
            sink.interrupt();
            let closing = self.closing.clone();
            thread::spawn(move || {
                let _g = ClosingGuard(closing);
                sink.reap();
            });
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        start_guard.0 = 0;
        *current = Some(Playing {
            sink: Some(sink),
            bt_pcm,
            queue: Some(tx),
            pump: Some(pump),
            exited,
            low_latency,
            tap_gen,
            role,
            lim: Limiter::new(rate),
            up,
            boost: 1.0,
            direct: false,
            bypass_gain: bypass.map(|(g, _)| g as f32),
            shaped: Vec::new(),
            tone: (role == crate::bluetooth::AudioRole::Voice).then(Default::default),
            up_buf: Vec::new(),
            queued,
            out_bps: out.max(1) * 2,
            in_rate: rate.max(1),
            lag_noted: false,
            skipped: 0.0,
        });
        Ok(())
    }

    /// Доп. усиление голоса конкретного движка (ChatGPT по подписке приходит тише).
    pub fn set_boost(&self, b: f64) {
        if let Some(p) = self.cur.lock().unwrap().as_mut() {
            p.boost = b;
        }
    }

    /// Кусок PCM; не блокирует (если aplay завис, ответ теряется, а не встаёт всё).
    /// Прямая подача PCM без PLAY_GAIN, volume/trim и лимитера (для готовых системных звуков).
    pub fn set_direct(&self, direct: bool) {
        if let Some(p) = self.cur.lock().unwrap().as_mut() {
            p.direct = direct;
        }
    }

    pub fn write(&self, pcm: &[i16]) -> Result<(), &'static str> {
        let direct = self.cur.lock().unwrap().as_ref().ok_or("плеер не запущен")?.direct;
        let base_g = if direct {
            1.0
        } else {
            (self.volume)() as f64 / 50.0 * PLAY_GAIN * (self.trim)()
        };
        let mut cur = self.cur.lock().unwrap();
        let p = cur.as_mut().ok_or("плеер не запущен")?;
        p.shaped.clear();
        p.shaped.reserve(pcm.len());
        if p.direct {
            p.shaped.extend_from_slice(pcm);
        } else {
            let mut g = base_g;
            if p.boost > 0.0 {
                g *= p.boost.min(1.25);
            }
            let g = g as f32;
            if let Some(tone) = &mut p.tone { tone.refresh(p.in_rate); }
            for &s in pcm {
                let s = p.tone.as_mut().map_or(s as f32, |t| t.run(s as f32));
                p.shaped.push(p.lim.next_f32(s * g));
            }
        }
        if let Some(bg) = p.bypass_gain {
            for s in p.shaped.iter_mut() {
                *s = (*s as f32 * bg) as i16;
            }
        }
        let src: &[i16] = if let Some(up) = p.up.as_mut() {
            up.run_into(&p.shaped, &mut p.up_buf);
            &p.up_buf
        } else {
            &p.shaped
        };
        let mut b = Vec::with_capacity(src.len() * 2);
        for &s in src {
            b.extend_from_slice(&s.to_le_bytes());
        }
        let q = p.queue.as_ref().ok_or("плеер закрыт")?;
        let len = b.len();
        if p.queued.load(Ordering::Relaxed) + len > p.out_bps * PLAY_QUEUE_SECS {
            return Err("плеер не успевает");
        }
        p.queued.fetch_add(len, Ordering::Relaxed);
        if q.try_send(b).is_err() {
            p.queued.fetch_sub(len, Ordering::Relaxed);
            return Err("плеер не успевает");
        }
        Ok(())
    }

    /// ChatGPT sends a clocked track including continuous Opus silence between
    /// replies. Keep only a short lead on the device clock. A skipped frame
    /// must not extend the echo guard or the "speaking" animation.
    pub fn write_rtc(&self, pcm: &[i16], onset: bool) -> Result<bool, &'static str> {
        {
            let mut cur = self.cur.lock().unwrap();
            let p = cur.as_mut().ok_or("плеер не запущен")?;
            let queued = p.queued.load(Ordering::Acquire);
            let delay_ms = queued.saturating_mul(1000) / p.out_bps;
            if onset {
                log::info!("ChatGPT: очередь перед динамиком {delay_ms} мс, сокращено пауз {:.0} мс", p.skipped * 1000.0);
                p.skipped = 0.0;
            }
            if skip_rtc_pause(delay_ms, pcm) {
                p.skipped += pcm.len() as f64 / p.in_rate as f64;
                return Ok(false);
            }
        }
        self.write(pcm).map(|()| true)
    }

    /// Синхронный поток интеркома. Для ответа модели, пришедшего с опережением,
    /// используем write — паузы и тихие согласные являются частью ответа.
    pub fn write_live(&self, pcm: &[i16]) -> Result<(), &'static str> {
        {
            let mut cur = self.cur.lock().unwrap();
            let p = cur.as_mut().ok_or("плеер не запущен")?;
            let lag = p.queued.load(Ordering::Relaxed) as f64 / p.out_bps as f64;
            if lag < LIVE_LAG_OK && p.lag_noted {
                p.lag_noted = false;
                log::info!("динамик: голос догнал, выкинуто {:.2} с пауз", p.skipped);
                p.skipped = 0.0;
            }
            if lag > LIVE_LAG_MAX && quiet_chunk(pcm) {
                if !p.lag_noted {
                    p.lag_noted = true;
                    log::info!("динамик: голос отстаёт на {lag:.2} с, сокращаю паузы");
                }
                p.skipped += pcm.len() as f64 / p.in_rate as f64;
                return Ok(());
            }
        }
        self.write(pcm)
    }

    /// Сколько звука ещё ждёт в очереди к динамику.
    pub fn lag(&self) -> Duration {
        self.cur.lock().unwrap().as_ref().filter(|p| !p.exited.load(Ordering::Acquire)).map_or(Duration::ZERO, |p| {
            Duration::from_secs_f64(p.queued.load(Ordering::Relaxed) as f64 / p.out_bps as f64)
        })
    }

    /// Доиграть то, что уже отдано, и закрыть.
    pub fn finish(&self, timeout: Duration) {
        if let Err(e) = self.finish_checked(timeout)
            && e.kind() != std::io::ErrorKind::Interrupted
        {
            log::warn!("динамик: {e}");
        }
    }

    pub fn finish_checked(&self, timeout: Duration) -> std::io::Result<()> {
        let (mut p, generation) = {
            let mut current = self.cur.lock().unwrap();
            let Some(p) = current.take() else {
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "воспроизведение уже остановлено"));
            };
            (p, self.generation.load(Ordering::Acquire))
        };
        let cancelled = || self.generation.load(Ordering::Acquire) != generation;
        p.queue.take();
        let start = Instant::now();
        let pump = p.pump.take().ok_or_else(|| std::io::Error::other("поток вывода уже завершён"))?;
        while !cancelled() && !pump.is_finished() && start.elapsed() < timeout {
            thread::sleep(Duration::from_millis(10));
        }
        if let Some(mut sink) = p.sink.take() {
            let status = sink.wait(timeout.saturating_sub(start.elapsed()).max(Duration::from_millis(200)), cancelled)?;
            if let Some(status) = status.filter(|s| !s.success()) {
                if status.code().is_some() && p.low_latency && APLAY_LOW_LATENCY_OK.swap(false, Ordering::Relaxed) {
                    log::warn!("динамик (aplay): параметры -B/-F не приняты, возвращаюсь к стандартному буферу");
                }
                return Err(std::io::Error::other(format!("проигрыватель завершился ({status})")));
            }
        }
        if !pump.is_finished() {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "очередь звука не опустела вовремя"));
        }
        pump.join().map_err(|_| std::io::Error::other("поток вывода завершился аварийно"))?
    }

    /// Незамедлительно остановить звук. Ожидание aplay идёт в фоне (wait_released ждёт завершения).
    pub fn interrupt_now(&self) {
        let playing = {
            let mut current = self.cur.lock().unwrap();
            self.cancel_generation();
            current.take()
        };
        if let Some(mut p) = playing {
            p.exited.store(true, Ordering::Release);
            p.queue.take();
            if let Some(mut sink) = p.sink.take() {
                {
                    let (lock, _) = &*self.closing;
                    *lock.lock().unwrap() += 1;
                }
                sink.interrupt();
                let closing = self.closing.clone();
                thread::spawn(move || {
                    let _g = ClosingGuard(closing);
                    sink.reap();
                });
            }
            if p.tap_gen != 0 {
                crate::audio_tap::send_voice_stop(p.role, p.tap_gen);
            }
        }
    }

    /// Включается музыка, а модель ещё договаривает «Сейчас поставлю». Динамик Станции смешивает звук сам,
    /// и голос звучит поверх. Место освобождаем только там, где выход достаётся одному.
    pub fn make_way_for_music(&self) {
        let alone = match crate::bluetooth::output_pcm_for(crate::bluetooth::AudioRole::Voice) {
            Some(pcm) => !crate::bluetooth::mix::mixes(&pcm),
            None => self.mini1_pcm.is_some(),
        };
        if alone {
            self.finish(Duration::from_millis(800));
            self.stop(true);
            self.wait_released(Duration::from_millis(1200));
        }
    }

    /// Оборвать сразу (now) или дать доиграть буфер ALSA.
    pub fn stop(&self, now: bool) {
        let playing = {
            let mut current = self.cur.lock().unwrap();
            if now { self.cancel_generation(); }
            current.take()
        };
        let Some(mut p) = playing else { return };
        p.exited.store(true, Ordering::Release);
        p.queue.take();
        if let Some(mut sink) = p.sink.take() {
            if now {
                {
                    let (lock, _) = &*self.closing;
                    *lock.lock().unwrap() += 1;
                }
                let _g = ClosingGuard(self.closing.clone());
                sink.interrupt();
                sink.reap();
            } else {
                let _ = sink.wait(Duration::from_secs(2), || false);
            }
        }
        if p.tap_gen != 0 {
            crate::audio_tap::send_voice_stop(p.role, p.tap_gen);
        }
    }
}

#[cfg(unix)]
const VQE_REF_SOCK: &str = "/tmp/jarvisd/ref.sock";

#[cfg(unix)]
fn send_ref_chunks(bytes: &[u8]) {
    use std::os::unix::net::UnixDatagram;
    static SOCK: OnceLock<Option<UnixDatagram>> = OnceLock::new();
    let Some(sock) = SOCK.get_or_init(|| {
        let s = UnixDatagram::unbound().ok()?;
        let _ = s.set_nonblocking(true);
        Some(s)
    }).as_ref() else {
        return;
    };
    for chunk in bytes.chunks(4096) {
        let _ = sock.send_to(chunk, VQE_REF_SOCK);
    }
}

/// Отправить моно PCM (s16le) в программный ref-сокет `jarvis-vqe` для AEC (пересемплируя в 48 кГц при необходимости).
pub(crate) fn send_vqe_ref_mono(pcm_s16le: &[u8], sample_rate: usize) {
    #[cfg(unix)]
    {
        if pcm_s16le.len() < 2 || sample_rate == 0 {
            return;
        }
        if sample_rate == OUT_RATE {
            send_ref_chunks(pcm_s16le);
            return;
        }
        let in_samples = pcm_s16le.len() / 2;
        if in_samples == 0 {
            return;
        }
        let out_samples = ((in_samples as u64 * OUT_RATE as u64) / sample_rate as u64).max(1) as usize;
        let mut buf = Vec::with_capacity(out_samples * 2);
        let sample_at = |idx: usize| -> f32 {
            let off = idx.min(in_samples - 1) * 2;
            i16::from_le_bytes([pcm_s16le[off], pcm_s16le[off + 1]]) as f32
        };
        for i in 0..out_samples {
            let pos = i as f64 * (sample_rate as f64 / OUT_RATE as f64);
            let idx = (pos as usize).min(in_samples - 1);
            let frac = (pos - idx as f64) as f32;
            let a = sample_at(idx);
            let b = sample_at(idx + 1);
            let s = (a + (b - a) * frac).round().clamp(-32768.0, 32767.0) as i16;
            buf.extend_from_slice(&s.to_le_bytes());
        }
        send_ref_chunks(&buf);
    }
    #[cfg(not(unix))]
    let _ = (pcm_s16le, sample_rate);
}

/// Отправить стерео 48 кГц PCM (s16le) в программный ref-сокет `jarvis-vqe` (микшируя в моно).
pub(crate) fn send_vqe_ref_stereo_48k(stereo_s16le: &[u8]) {
    #[cfg(unix)]
    {
        if stereo_s16le.len() < 4 {
            return;
        }
        let mut mono = Vec::with_capacity(stereo_s16le.len() / 2);
        for frame in stereo_s16le.chunks_exact(4) {
            let l = i16::from_le_bytes([frame[0], frame[1]]) as i32;
            let r = i16::from_le_bytes([frame[2], frame[3]]) as i32;
            mono.extend_from_slice(&(((l + r) / 2) as i16).to_le_bytes());
        }
        send_ref_chunks(&mono);
    }
    #[cfg(not(unix))]
    let _ = stereo_s16le;
}

// Render history is per player generation. Future audio in the model queue never
// displaces the reference we need for the current microphone frame.
#[derive(Default)]
struct PlaybackReference {
    generation: u64,
    last_write: Option<Instant>,
    stream: VecDeque<i16>,
    resampler: RenderResampler,
}

impl PlaybackReference {
    const KEEP: usize = MIC_RATE as usize * 640 / 1000;

    fn append(&mut self, generation: u64, data: &[u8], rate: usize) {
        if generation != self.generation || rate == 0 { return; }
        self.expire();
        self.last_write = Some(Instant::now());
        let stream = &mut self.stream;
        self.resampler.append(data, rate, |sample| {
            if stream.len() == Self::KEEP {
                stream.pop_front();
            }
            stream.push_back(sample);
        });
    }

    fn expire(&mut self) {
        if self.last_write.is_some_and(|t| t.elapsed() > Duration::from_millis(640)) {
            self.stream.clear();
            self.resampler.reset();
            self.last_write = None;
        }
    }

    fn take_stream(&mut self, out: &mut Vec<i16>) {
        self.expire();
        out.extend(self.stream.drain(..));
    }
}

struct TapStopGuard(u64, crate::bluetooth::AudioRole);
impl Drop for TapStopGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            crate::audio_tap::send_voice_stop(self.1, self.0);
        }
    }
}

fn pump_tap(
    rx: Receiver<Vec<u8>>,
    queued: Arc<AtomicUsize>,
    exited: Arc<AtomicBool>,
    output_rate: usize,
    role: crate::bluetooth::AudioRole,
    tap_gen: u64,
) -> std::io::Result<()> {
    struct ExitFlag(Arc<AtomicBool>);
    impl Drop for ExitFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let _exit_guard = ExitFlag(exited.clone());
    let _tap_stop = TapStopGuard(tap_gen, role);
    let period_bytes = (output_rate / 50).max(1) * 2;
    let bps = (output_rate.max(1) * 2) as f64;
    let mut next_at = Instant::now();
    for packet in rx {
        for b in packet.chunks(period_bytes) {
            if exited.load(Ordering::Acquire) {
                return Ok(());
            }
            if !crate::audio_tap::send_voice_pcm(role, tap_gen, output_rate, b) {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            queued.fetch_sub(b.len(), Ordering::Relaxed);
            next_at += Duration::from_secs_f64(b.len() as f64 / bps);
            while !exited.load(Ordering::Acquire) {
                let now = Instant::now();
                if now >= next_at {
                    if now.saturating_duration_since(next_at) > Duration::from_millis(250) {
                        next_at = now;
                    }
                    break;
                }
                thread::sleep((next_at - now).min(Duration::from_millis(20)));
            }
        }
    }
    Ok(())
}

fn pump(
    mut stdin: impl std::io::Write,
    rx: Receiver<Vec<u8>>,
    queued: Arc<AtomicUsize>,
    exited: Arc<AtomicBool>,
    ref_rate: Option<usize>,
    reference: Option<(Arc<Mutex<PlaybackReference>>, u64)>,
    output_rate: usize,
    low_latency: bool,
    tap_gen: u64,
    role: crate::bluetooth::AudioRole,
) -> std::io::Result<()> {
    struct ExitFlag(Arc<AtomicBool>);
    impl Drop for ExitFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let _exit_guard = ExitFlag(exited);
    let _tap_stop = TapStopGuard(tap_gen, role);
    let mut chunks_written = 0usize;
    // Limit the distance between the VQE reference and the AEC3 reference
    // even when an engine sends an entire sentence in a single write.
    let period_bytes = (output_rate / 50).max(1) * 2;
    for packet in rx {
        for b in packet.chunks(period_bytes) {
            if let Some(rate) = ref_rate {
                send_vqe_ref_mono(b, rate);
            }
            if tap_gen != 0 {
                crate::audio_tap::send_voice_pcm(role, tap_gen, output_rate, b);
            }
            if let Err(err) = stdin.write_all(b) {
                if low_latency && chunks_written < 4 && APLAY_LOW_LATENCY_OK.swap(false, Ordering::Relaxed) {
                    log::warn!("динамик (aplay): ранний обрыв при буфере 80 мс, переключаюсь на стандартный режим");
                }
                return Err(err);
            }
            chunks_written += 1;
            if let Some((history, generation)) = &reference {
                history.lock().unwrap().append(*generation, b, output_rate);
            }
            queued.fetch_sub(b.len(), Ordering::Relaxed);
        }
    }
    Ok(())
}

/// Тихий кусок (пауза между словами/фразами) — его можно выкинуть, догоняя отставание.
fn skip_rtc_pause(delay_ms: usize, pcm: &[i16]) -> bool {
    // Much stricter than the intercom threshold. Never discard an entire
    // mixed speech/silence packet or retime burst-based TTS providers.
    delay_ms >= 100 && !pcm.is_empty() && pcm.iter().all(|v| v.unsigned_abs() < 96)
}

fn quiet_chunk(pcm: &[i16]) -> bool {
    !pcm.is_empty() && pcm.iter().all(|v| v.unsigned_abs() < 300)
}

/// Pipe к aplay по умолчанию 64 КБ (~0.7 с при 48 кГц моно): отставание в нём не видно и не
/// догоняется. Ужимаем до одной страницы (обычно 4 КБ), остальное ждёт в нашей очереди, где мы его видим.
fn shrink_pipe(stdin: &ChildStdin) {
    #[cfg(target_os = "linux")]
    pipe_size(std::os::unix::io::AsRawFd::as_raw_fd(stdin), 4096);
    #[cfg(not(target_os = "linux"))]
    let _ = stdin;
}

#[cfg(unix)]
pub(crate) fn pipe_size(fd: i32, bytes: i32) {
    #[cfg(target_os = "linux")]
    unsafe { libc::fcntl(fd, libc::F_SETPIPE_SZ, bytes); }
    #[cfg(not(target_os = "linux"))]
    let _ = (fd, bytes);
}

fn log_aplay_exit(child: &mut Child, status: std::process::ExitStatus) {
    if status.success() {
        return;
    }
    // Если процесс завершился не по нашему SIGINT, а сам с кодом ошибки — покажем stderr ALSA в журнале.
    let Some(code) = status.code() else { return };
    use std::io::Read;
    let mut err = String::new();
    if let Some(stderr) = child.stderr.as_mut() {
        let _ = stderr.take(512).read_to_string(&mut err);
    }
    let detail = err.trim().replace('\n', " | ");
    if detail.is_empty() {
        log::warn!("динамик (aplay): завершился с кодом {code}");
    } else {
        log::warn!("динамик (aplay): код {code}: {detail}");
    }
}

pub(crate) fn interrupt(child: &Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    #[cfg(not(unix))]
    let _ = child;
}

fn wait_child(child: &mut Child, timeout: Duration, cancelled: impl Fn() -> bool) -> std::io::Result<std::process::ExitStatus> {
    let t0 = Instant::now();
    loop {
        if cancelled() {
            interrupt(child);
            let _ = wait_child_after_interrupt(child);
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        if let Some(status) = child.try_wait()? {
            log_aplay_exit(child, status);
            return Ok(status);
        }
        if t0.elapsed() > timeout {
            interrupt(child);
            thread::sleep(Duration::from_secs(1));
            if let Some(status) = child.try_wait()? {
                log_aplay_exit(child, status);
            } else {
                kill_player(child);
            }
            // #214: звук ушёл в общий вывод, а тот стоит. По состоянию видно, кто его держит.
            let status = std::fs::read_to_string("/proc/asound/card0/pcm0p/sub0/status").unwrap_or_default();
            if !status.is_empty() {
                log::warn!("проигрыватель не завершился вовремя, вывод ALSA: {}", output_state(&status));
            }
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "проигрыватель не завершился вовремя"));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// «state: PREPARED, owner_pid: 812, delay: 0, avail: 8192, hw_ptr: 0, appl_ptr: 8192» одной строкой.
fn output_state(status: &str) -> String {
    ["state", "owner_pid", "delay", "avail", "hw_ptr", "appl_ptr"].iter()
        .filter_map(|key| status.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == *key).then(|| format!("{key}: {}", value.trim()))
        }))
        .collect::<Vec<_>>().join(", ")
}

/// Дождаться aplay после нашего же SIGINT. Его «write error: Interrupted system call» и underrun
/// в этот момент ожидаемы, поэтому в журнал их не пишем.
pub(crate) fn reap_interrupted(child: &mut Child) {
    for _ in 0..40 {
        if !matches!(child.try_wait(), Ok(None)) { return; }
        thread::sleep(Duration::from_millis(10));
    }
    kill_player(child);
}

/// Убить зависший плеер и убрать за ним: иначе следующий звук зависнет (#312).
fn kill_player(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
    crate::dmix::free_abandoned();
}

fn wait_child_after_interrupt(child: &mut Child) -> std::io::Result<()> {
    for _ in 0..20 {
        if child.try_wait()?.is_some() { return Ok(()); }
        thread::sleep(Duration::from_millis(10));
    }
    kill_player(child);
    Ok(())
}

/// Отправить WAV (16 кГц моно) в сокет микрофона кусками по 10 мс в реальном времени — для проверки на колонке.
#[cfg(unix)]
pub fn send_wav(sock: &std::path::Path, wav: &std::path::Path) -> std::io::Result<()> {
    let raw = std::fs::read(wav)?;
    let pcm = if raw.len() > 44 && &raw[..4] == b"RIFF" { &raw[44..] } else { &raw[..] };
    let s = std::os::unix::net::UnixDatagram::unbound()?;
    let t0 = Instant::now();
    for (i, c) in pcm.chunks(320).enumerate() {
        let due = t0 + Duration::from_millis(10 * i as u64);
        if let Some(d) = due.checked_duration_since(Instant::now()) {
            thread::sleep(d);
        }
        s.send_to(c, sock)?;
    }
    Ok(())
}

/// Причина отсутствия сигнала с микрофона на Linux-колонке по результатам диагностики.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn why_from_state(
    no_mic: bool,
    no_alice: bool,
    maps: &[String],
    model_id: &str,
    has_hifi_dsp: bool,
) -> String {
    if no_mic {
        return "отключён файлом no-mic".into();
    }
    if maps.iter().any(|m| classify_platformd_maps(m) == "deleted") {
        return "библиотека микрофона обновилась, перезагрузите колонку".into();
    }
    if maps.iter().any(|m| classify_platformd_maps(m) == "missing") {
        return "перехват микрофона ещё не загружен в систему, перезагрузите колонку".into();
    }
    if (model_id == "street" || has_hifi_dsp) && !maps.is_empty() {
        return "перехват загружен, но звук с HiFi-DSP не поступает, попробуйте перезагрузить колонку".into();
    }
    if !maps.is_empty() {
        return "перехват загружен, но звук не поступает, попробуйте перезагрузить колонку".into();
    }
    if no_alice {
        return "автономный микрофон jarvis-vqe не передаёт звук, проверьте вкладку «Логи»".into();
    }
    String::new()
}

/// Проверить содержимое /proc/<pid>/maps голосового процесса maind на наличие vqe_tap.so.
pub(crate) fn classify_platformd_maps(maps: &str) -> &'static str {
    let mut loaded = false;
    for line in maps.lines() {
        if line.contains("vqe_tap.so") {
            if line.contains("(deleted)") {
                return "deleted";
            }
            loaded = true;
        }
    }
    if loaded { "loaded" } else { "missing" }
}

#[cfg(test)]
mod tests {
    use super::{MultiMic, classify_platformd_maps, output_state, parse_multi, quiet_chunk, why_from_state};

    #[test]
    fn stuck_output_state_fits_one_log_line() {
        let raw = "state: PREPARED\nowner_pid   : 812\ntrigger_time: 0.000000000\ndelay       : 0\navail       : 8192\navail_max   : 8192\n-----\nhw_ptr      : 0\nappl_ptr    : 8192\n";
        assert_eq!(output_state(raw), "state: PREPARED, owner_pid: 812, delay: 0, avail: 8192, hw_ptr: 0, appl_ptr: 8192");
        assert_eq!(output_state("closed\n"), "");
    }

    #[test]
    fn multi_restart_never_replays_previous_input() {
        let m = MultiMic { fifo: Default::default(), seen: Default::default() };
        m.push(&[[1; 3]; 160], false);
        m.seen.store(0, std::sync::atomic::Ordering::Relaxed);
        assert!(!m.online());
        m.push(&[[2; 3]; 160], false);
        assert_eq!(m.take(160), Some((vec![[2; 3]; 160], false)));
        assert!(m.take(1).is_none());
    }

    #[test]
    fn multi_overflow_does_not_grow_buffer_before_discarding_old_samples() {
        let m = MultiMic { fifo: Default::default(), seen: Default::default() };
        m.push(&[[1; 3]; super::MULTI_LAG_MAX], false);
        let capacity = m.fifo.lock().unwrap().frames.capacity();
        m.push(&[[2; 3]; 160], false);
        assert_eq!(m.fifo.lock().unwrap().frames.capacity(), capacity);
        let mut tail = vec![[1; 3]; 352];
        tail.extend([[2; 3]; 160]);
        assert_eq!(m.take(512), Some((tail, false)));
        m.push(&[[2; 3]; super::MULTI_LAG_MAX + 1], false);
        assert_eq!(m.fifo.lock().unwrap().frames.capacity(), capacity);
        assert_eq!(m.take(512), Some((vec![[2; 3]; 512], false)));
        assert!(m.take(1).is_none());
    }

    #[test]
    fn multi_channel_frames_parse_and_stay_aligned() {
        let bytes: Vec<u8> = [1i16, -2, 3, 4, 5, -6, 7].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(parse_multi(&bytes).collect::<Vec<_>>(), vec![[1, -2, 3], [4, 5, -6]]);

        let m = MultiMic { fifo: Default::default(), seen: Default::default() };
        assert!(m.take(160).is_none(), "нет потока — детекторы берут основной канал");
        let packet = |k: i16| vec![[k, k, k]; 160];
        m.push(&packet(1), false);
        assert!(m.take(320).is_none(), "не успел — не ждём и не смешиваем");
        assert_eq!(m.take(160).unwrap(), (packet(1), false));
        for k in 2..=7 {
            m.push(&packet(k), false);
        }
        // Два блока Миди подряд сохраняются полностью.
        for k in 2..=7 {
            assert_eq!(m.take(160).unwrap(), (packet(k), false));
        }
        assert!(m.take(160).is_none());
        // Мини 2: движок отстал на три блока по 512 (160+160+160+32) и получает их целиком.
        let block = |k: i16| [160usize, 160, 160, 32].map(|n| vec![[k, k, k]; n]);
        for k in 1..=3 {
            block(k).iter().for_each(|part| m.push(part, false));
        }
        for k in 1..=3 {
            for part in block(k) {
                assert_eq!(m.take(part.len()).unwrap(), (part, false));
            }
        }
        // Отстал сильнее — остаётся последний блок.
        for k in 1..=4 {
            block(k).iter().for_each(|part| m.push(part, false));
        }
        assert!(m.take(160).unwrap().0.iter().all(|f| f[0] >= 3), "старое отброшено");
    }

    #[test]
    fn raw_microphone_is_read_once_and_in_order() {
        let raw = super::RawMicBuf::new(8);
        assert!(!raw.online());
        raw.push(&[1, 2, 3]);
        assert!(raw.online());
        let (mut cursor, mut out) = (raw.count(), Vec::new());
        raw.take_since(&mut cursor, &mut out);
        assert!(out.is_empty(), "звук до начала разговора не отдаём");
        raw.push(&[4, 5]);
        raw.take_since(&mut cursor, &mut out);
        raw.take_since(&mut cursor, &mut out);
        assert_eq!(out, [4, 5]);
        // Отстали больше, чем на весь буфер: остаётся то, что в нём есть.
        raw.push(&[6, 7, 8, 9, 10]);
        raw.push(&[11, 12, 13, 14, 15]);
        out.clear();
        raw.take_since(&mut cursor, &mut out);
        assert_eq!(out, [8, 9, 10, 11, 12, 13, 14, 15]);
    }

    #[cfg(unix)]
    #[test]
    fn three_channels_stop_when_nobody_needs_them() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = std::env::temp_dir().join(format!("jarvis-multi-{}", crate::settings::rand_hex(6)));
        let path = dir.join("multi.sock");
        let on = std::sync::Arc::new(AtomicBool::new(true));
        let (flag, at) = (on.clone(), path.clone());
        let listener = std::thread::spawn(move || {
            let mic = MultiMic { fifo: Default::default(), seen: Default::default() };
            mic.serve(&at, &|| flag.load(Ordering::Relaxed)).map(|()| mic.take(1).is_some())
        });
        while !path.exists() { std::thread::sleep(std::time::Duration::from_millis(5)); }
        let sock = std::os::unix::net::UnixDatagram::unbound().unwrap();
        while sock.send_to(&[1, 0, 2, 0, 3, 0], &path).is_err() {}
        on.store(false, Ordering::Relaxed);
        let _ = listener.join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn raw_capture_tag_never_becomes_audio_or_leaks_into_vqe() {
        let packet = b"\x01\x00\x02\x00\x03\x00RAW1";
        assert!(super::raw_multi_packet(packet));
        assert!(!super::raw_multi_packet(b"\x01\x00RAW1"));
        let frames: Vec<_> = parse_multi(packet).collect();
        assert_eq!(frames, [[1, 2, 3]]);
        let mic = MultiMic { fifo: Default::default(), seen: Default::default() };
        mic.push(&frames, true);
        mic.push(&frames, true);
        assert_eq!(mic.take(1), Some((frames, true)));
        mic.push(&[[4, 5, 6]], false);
        assert_eq!(mic.take(1), Some((vec![[4, 5, 6]], false)));
        assert!(mic.take(1).is_none());
    }

    #[test]
    fn speaker_reference_tracks_rendered_frames_across_packet_boundaries() {
        let mut history = super::PlaybackReference::default();
        for n in 0..16000i16 {
            let sample = n.to_le_bytes();
            history.append(0, &sample, 48000);
            history.append(0, &[sample, sample].concat(), 48000);
        }

        let mut drained = Vec::new();
        history.take_stream(&mut drained);
        assert_eq!(drained.len(), super::PlaybackReference::KEEP);
        // Verify the exact filtered stream is independent of PCM write sizes,
        // without which the reference delay would vary with pump packetization.
        let mut same_history = super::PlaybackReference::default();
        let same_pcm: Vec<u8> = (0..16000i16)
            .flat_map(|x| [x; 3].into_iter().flat_map(i16::to_le_bytes))
            .collect();
        same_history.append(0, &same_pcm, 48000);
        let mut same = Vec::new();
        same_history.take_stream(&mut same);
        assert_eq!(drained, same);
        let mut second = Vec::new();
        history.take_stream(&mut second);
        assert!(second.is_empty());
        history.append(0, &[42i16.to_le_bytes(), 42i16.to_le_bytes(), 42i16.to_le_bytes()].concat(), 48000);
        history.take_stream(&mut second);
        assert_eq!(second.len(), 1);
    }

    #[test]
    fn reference_gap_resets_resampler_history_even_after_stream_was_drained() {
        let mut reference = super::PlaybackReference::default();
        let warm = [12000i16.to_le_bytes(); 481].concat();
        reference.append(0, &warm, 48000);
        let mut out = vec![];
        reference.take_stream(&mut out);
        assert_eq!(out.len(), 160);
        reference.last_write = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
        reference.append(0, &[0; 960], 48000);
        out.clear();
        reference.take_stream(&mut out);
        assert_eq!(out, vec![0; 160]);
    }

    #[test]
    fn reference_survives_drain_but_not_interrupt_or_long_idle() {
        let player = super::Player::new(std::path::Path::new("."), Box::new(|| 50), Box::new(|| 1.0));
        let mut out = vec![];
        player.reference.lock().unwrap().append(0, &10i16.to_le_bytes(), 16000);
        assert_eq!(player.take_render(&mut out), (0, false));
        assert_eq!(out, vec![10]);
        player.interrupt_now();
        {
            let mut r = player.reference.lock().unwrap();
            r.append(0, &20i16.to_le_bytes(), 16000);
            r.append(1, &30i16.to_le_bytes(), 16000);
        }
        assert_eq!(player.take_render(&mut out), (1, false));
        assert_eq!(out, vec![30]);
        let mut r = player.reference.lock().unwrap();
        r.append(1, &40i16.to_le_bytes(), 16000);
        r.last_write = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
        drop(r);
        player.take_render(&mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn rtc_clock_drift_is_bounded_and_quiet_consonants_survive() {
        let mut queued = 0usize;
        let mut spoken = 0;
        // Six minutes. A slow sink loses 1 ms every frame, with a large
        // scheduling stall at each turn boundary.
        for n in 0..18_000 {
            let frame = if n % 150 < 100 { [0, -100, 25] } else { [1, 0, -1] };
            if n % 150 == 100 { queued += 350; }
            if !super::skip_rtc_pause(queued, &frame) {
                queued += 20;
                if frame[1] == -100 { spoken += 1; }
            }
            queued = queued.saturating_sub(19);
            if n % 150 == 149 { assert!(queued < 120, "{queued}"); }
        }
        assert_eq!(spoken, 12_000);
        assert!(!super::skip_rtc_pause(5000, &[0, i16::MIN]));
        assert!(!super::skip_rtc_pause(40, &[0; 320]));
    }

    #[test]
    fn only_pauses_are_dropped_when_catching_up() {
        assert!(quiet_chunk(&[0, 12, -40, 299]));
        assert!(!quiet_chunk(&[0, 12, -900, 5]));
        assert!(!quiet_chunk(&[]));
    }

    #[cfg(unix)]
    #[test]
    fn preview_drain_checks_the_player_exit_even_after_accepting_all_pcm() {
        use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
        let dir = std::env::temp_dir().join(format!("jarvis-pcm-{}", crate::settings::rand_hex(6)));
        fs::create_dir(&dir).unwrap();
        let helper = dir.join("mini1-pcm");
        for code in [0, 1] {
            fs::write(&helper, format!("#!/bin/sh\n[ \"$1\" = 48000 ] || exit 2\ncat >/dev/null\nexit {code}\n")).unwrap();
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
            let player = super::Player::new(&dir, Box::new(|| 50), Box::new(|| 1.0));
            player.start(24000).unwrap();
            player.write(&[1000; 480]).unwrap();
            let result = player.finish_checked(Duration::from_secs(2));
            if code == 0 {
                result.unwrap();
            } else {
                assert!(result.unwrap_err().to_string().contains("exit status: 1"));
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn wait_released_waits_for_interrupted_child_and_playing_tracks_pump_exit() {
        use std::{fs, os::unix::fs::PermissionsExt, time::{Duration, Instant}};
        let dir = std::env::temp_dir().join(format!("jarvis-pcm-rel-{}", crate::settings::rand_hex(6)));
        fs::create_dir(&dir).unwrap();
        let helper = dir.join("mini1-pcm");
        // The helper marks itself ready only after the trap is set: SIGINT sent earlier would kill the shell at once.
        let ready = dir.join("ready");
        fs::write(&helper, format!("#!/bin/sh\ntrap '' INT\n: > '{}'\nsleep 0.18\nexit 0\n", ready.display())).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();

        let player = super::Player::new(&dir, Box::new(|| 50), Box::new(|| 1.0));
        player.start(48000).unwrap();
        assert!(player.playing());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "helper never became ready");
            std::thread::sleep(Duration::from_millis(5));
        }
        let t0 = Instant::now();
        player.interrupt_now();
        assert!(!player.playing());
        player.wait_released(Duration::from_secs(2));
        assert!(t0.elapsed() >= Duration::from_millis(120), "wait_released returned before child exited");

        // Broken pipe / immediate helper exit marks playing() false automatically.
        fs::write(&helper, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        player.start(48000).unwrap();
        for _ in 0..40 {
            let _ = player.write(&[1000; 480]);
            if !player.playing() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(!player.playing());
        player.stop(true);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Модель говорит «Сейчас поставлю музыку», а музыка включается уже через 0,1 с.
    #[cfg(unix)]
    #[test]
    fn music_does_not_cut_the_phrase_that_announces_it() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = std::env::temp_dir().join(format!("jarvis-pcm-way-{}", crate::settings::rand_hex(6)));
        fs::create_dir(&dir).unwrap();
        let helper = dir.join("mini1-pcm");
        fs::write(&helper, "#!/bin/sh\nexec cat >/dev/null\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let mut player = std::sync::Arc::into_inner(super::Player::new(&dir, Box::new(|| 50), Box::new(|| 1.0))).unwrap();
        player.start(24000).unwrap();
        player.write(&[1000; 480]).unwrap();
        let own = player.mini1_pcm.take(); // как на Станции с общим динамиком
        player.make_way_for_music();
        assert!(player.playing());
        player.write(&[1000; 480]).unwrap();
        player.mini1_pcm = own; // выход на одного: место музыке нужно освободить
        player.make_way_for_music();
        assert!(!player.playing());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detects_vqe_tap_state_in_proc_maps() {
        assert_eq!(
            classify_platformd_maps("7f8000-7f9000 r-xp 00000000 /data/opt/jarvisd/vqe_tap.so (deleted)\n"),
            "deleted"
        );
        assert_eq!(
            classify_platformd_maps("7f8000-7f9000 r-xp 00000000 /data/opt/jarvisd/vqe_tap.so\n"),
            "loaded"
        );
        assert_eq!(
            classify_platformd_maps("7f8000-7f9000 r-xp 00000000 /system/vendor/quasar/maind\n"),
            "missing"
        );
    }

    #[test]
    fn why_from_state_reports_street_and_standard_states() {
        assert_eq!(why_from_state(true, false, &[], "street", true), "отключён файлом no-mic");
        assert_eq!(
            why_from_state(false, false, &["7f8000 /data/opt/jarvisd/vqe_tap.so (deleted)\n".into()], "mini2", false),
            "библиотека микрофона обновилась, перезагрузите колонку"
        );
        assert_eq!(
            why_from_state(false, false, &["7f8000 /data/opt/jarvisd/vqe_tap.so\n".into()], "street", false),
            "перехват загружен, но звук с HiFi-DSP не поступает, попробуйте перезагрузить колонку"
        );
        assert_eq!(
            why_from_state(false, false, &["7f8000 /system/vendor/quasar/maind\n".into()], "unknown", true),
            "перехват микрофона ещё не загружен в систему, перезагрузите колонку"
        );
        assert_eq!(
            why_from_state(false, false, &["7f8000 /data/opt/jarvisd/vqe_tap.so\n".into()], "unknown", true),
            "перехват загружен, но звук с HiFi-DSP не поступает, попробуйте перезагрузить колонку"
        );
        assert_eq!(
            why_from_state(false, false, &["7f8000 /system/vendor/quasar/maind\n".into()], "mini2", false),
            "перехват микрофона ещё не загружен в систему, перезагрузите колонку"
        );
        assert_eq!(
            why_from_state(false, false, &["7f8000 /data/opt/jarvisd/vqe_tap.so\n".into()], "lite", false),
            "перехват загружен, но звук не поступает, попробуйте перезагрузить колонку"
        );
        assert_eq!(why_from_state(false, false, &[], "lite", false), "");
        assert_eq!(
            why_from_state(false, true, &[], "midi", false),
            "автономный микрофон jarvis-vqe не передаёт звук, проверьте вкладку «Логи»"
        );
    }

    #[test]
    fn receiving_packets_is_not_proof_of_live_audio_at_boot() {
        let mic = super::Mic::new("unused.sock".into(), Box::new(|| 0));
        for value in [0, 7, -7] {
            mic.publish(vec![value; 160]);
            assert!(mic.online());
            assert!(!mic.signal_recent());
        }
        mic.publish(vec![0, 1, 0]);
        assert!(mic.signal_recent());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reconnected_tap_needs_a_fresh_player_even_on_the_same_route() {
        use crate::audio_tap as tap;
        use std::{io::Read, os::unix::net::UnixStream, time::Duration};
        let _guard = tap::TEST_LOCK.lock().await;
        let (session, path) = tap::open("player", std::sync::Arc::new(|_| {})).unwrap();
        let wait = Duration::from_secs(2);
        let connected = |value| {
            let session = &session;
            tokio::time::timeout(wait, async move {
                while session.connected() != value {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
        };
        let route = || tap::set_routes(session.id(), &serde_json::json!({"voice":{"local":false,"tap":true}})).unwrap();
        let player = super::Player::new(std::path::Path::new("."), Box::new(|| 50), Box::new(|| 1.0));
        let first = UnixStream::connect(&path).unwrap();
        connected(true).await.unwrap();
        route();
        player.start(48000).unwrap();
        assert!(!player.moved());
        drop(first);
        connected(false).await.unwrap();
        assert!(player.moved());
        let mut next = UnixStream::connect(path).unwrap();
        next.set_read_timeout(Some(wait)).unwrap();
        connected(true).await.unwrap();
        route();
        assert!(player.moved());
        player.write(&[1, 2]).unwrap();
        assert_eq!(player.finish_checked(wait).unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
        player.start(48000).unwrap();
        player.set_direct(true);
        player.write(&[7, 8]).unwrap();
        player.finish_checked(wait).unwrap();
        let mut frame = [0; tap::HEADER_LEN + 4];
        next.read_exact(&mut frame).unwrap();
        assert_eq!(frame.as_slice(), tap::encode_frame(tap::KIND_VOICE, 1, 48000, 0, &[7,0,8,0]));
        let mut stop = [0; tap::HEADER_LEN];
        next.read_exact(&mut stop).unwrap();
        assert_eq!(stop[0], tap::KIND_STOP_VOICE);
    }

    #[test]
    fn tap_input_respects_mute_headset_and_timeout() {
        let mic = super::Mic::new("unused.sock".into(), Box::new(|| 0));
        let (_, rx) = mic.subscribe(8);
        mic.muted.store(true, super::Ordering::Release);
        mic.feed_external(vec![10; 160]);
        assert!(!mic.is_external_override());
        assert!(rx.try_recv().is_err());
        mic.muted.store(false, super::Ordering::Release);
        mic.feed_external(vec![20; 160]);
        mic.publish(vec![30; 160]);
        assert_eq!(rx.try_recv().unwrap()[0], 20);
        assert!(rx.try_recv().is_err());
        assert_eq!(mic.bt_changed.load(super::Ordering::Acquire), 0);
        mic.set_external_override(true);
        mic.feed_external(vec![40; 160]);
        mic.publish_external(vec![50; 160]);
        assert_eq!(rx.try_recv().unwrap()[0], 50);
        assert!(rx.try_recv().is_err());
        mic.set_external_override(false);
        mic.feed_external(vec![60; 160]);
        assert_eq!(rx.try_recv().unwrap()[0], 60);
        mic.tap_until.store(super::now_ms(), super::Ordering::Release);
        mic.publish(vec![70; 160]);
        assert_eq!(rx.try_recv().unwrap()[0], 70);
    }

    #[test]
    fn stalled_bluetooth_input_cannot_hold_station_mics_or_bypass_mute() {
        let mic = super::Mic::new("unused.sock".into(), Box::new(|| 0));
        let (_, rx) = mic.subscribe(8);
        mic.set_external_override(true);
        mic.publish(vec![10; 160]);
        assert!(rx.try_recv().is_err());
        mic.publish_external(vec![20; 160]);
        assert_eq!(rx.try_recv().unwrap()[0], 20);
        // Имитируем оборванный поток без EOF и без stop_and_join.
        mic.external_until.store(super::now_ms(), super::Ordering::Release);
        mic.publish(vec![30; 160]);
        assert_eq!(rx.try_recv().unwrap()[0], 30);
        assert!(!mic.is_external_override());
        mic.set_external_override(false);
        mic.publish_external(vec![40; 160]);
        assert!(rx.try_recv().is_err());
        mic.muted.store(true, super::Ordering::Release);
        mic.publish(vec![50; 160]);
        assert_eq!(rx.try_recv().unwrap()[0], 0);
        assert!(!mic.bluetooth_capture_stalled());
    }

    #[test]
    fn mic_online_tracks_published_frames() {
        let mic = super::Mic::new(std::path::PathBuf::from("unused.sock"), Box::new(|| 0));
        assert!(!mic.online());
        mic.publish(vec![0; 160]);
        assert!(mic.online());
    }
}

/// Кольцевой буфер сырого микрофона (ch0 из raw_mic.sock) для контрактивации.
/// Используется и как вход AEC3: там линейное эхо, а канал vqe_0 уже нелинейно очищен VQE.
pub struct RawMicBuf {
    count: AtomicU64,
    samples: Mutex<VecDeque<i16>>,
    cap: usize,
    last_ms: AtomicU64,
}

impl RawMicBuf {
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            count: AtomicU64::new(0),
            samples: Mutex::new(VecDeque::with_capacity(cap)),
            cap,
            last_ms: AtomicU64::new(0),
        })
    }

    pub fn push(&self, pcm: &[i16]) {
        let mut g = self.samples.lock().unwrap();
        for &s in pcm {
            if g.len() >= self.cap {
                g.pop_front();
            }
            g.push_back(s);
        }
        self.last_ms.store(now_ms(), Ordering::Relaxed);
        // Под замком: `take_since` не должен увидеть отсчёты раньше счётчика.
        self.count.fetch_add(pcm.len() as u64,Ordering::Release);
    }

    pub fn count(&self)->u64 { self.count.load(Ordering::Acquire) }

    /// Сырой микрофон идёт прямо сейчас (датаграмма была меньше 500 мс назад).
    pub fn online(&self) -> bool {
        let last = self.last_ms.load(Ordering::Relaxed);
        last != 0 && now_ms().saturating_sub(last) < 500
    }

    /// Отдать все отсчёты, пришедшие после позиции `cursor` (абсолютный счётчик с запуска).
    /// Если курсор отстал больше кольца, старые отсчёты пропускаются.
    pub fn take_since(&self, cursor: &mut u64, out: &mut Vec<i16>) {
        let g = self.samples.lock().unwrap();
        let total = self.count.load(Ordering::Acquire);
        if total <= *cursor {
            return;
        }
        let avail = g.len() as u64;
        let ring_start = total.saturating_sub(avail);
        let skip = cursor.saturating_sub(ring_start) as usize;
        if skip < g.len() {
            out.extend(g.iter().skip(skip));
        }
        *cursor = total;
    }

    pub fn recent(&self, n: usize) -> Vec<i16> {
        let g = self.samples.lock().unwrap();
        let skip = g.len().saturating_sub(n);
        g.iter().skip(skip).copied().collect()
    }
}

pub fn spawn_raw_mic(path: PathBuf) -> Arc<RawMicBuf> {
    let ring = RawMicBuf::new(16000 * 3);
    #[cfg(unix)]
    {
        let r = ring.clone();
        thread::Builder::new()
            .name("raw-mic".into())
            .spawn(move || {
                use std::os::unix::{fs::PermissionsExt, net::UnixDatagram};
                loop {
                    if let Some(d) = path.parent() {
                        let _ = std::fs::create_dir_all(d);
                    }
                    let _ = std::fs::remove_file(&path);
                    let Ok(sock) = UnixDatagram::bind(&path) else {
                        thread::sleep(Duration::from_secs(3));
                        continue;
                    };
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
                    let mut buf = [0u8; 4096];
                    loop {
                        match sock.recv(&mut buf) {
                            Ok(n) if n >= 2 => {
                                let pcm: Vec<i16> = buf[..n / 2 * 2]
                                    .chunks_exact(2)
                                    .map(|c| i16::from_le_bytes([c[0], c[1]]))
                                    .collect();
                                r.push(&pcm);
                            }
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                    thread::sleep(Duration::from_secs(3));
                }
            })
            .ok();
    }
    #[cfg(not(unix))]
    let _ = path;
    ring
}
