//! Звук колонки: микрофон — обработанный канал vqe_0 (эхо- и шумоподавление Яндекса) через наш
//! vqe_tap.so в maind; динамик — aplay в тот же ALSA-микшер, что и у Алисы.

use jarvis_dsp::audio::{Limiter, OUT_RATE, Upsampler, gain_pcm};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

pub const MIC_RATE: u32 = 16000;

pub type Frame = Arc<[i16]>;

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
    muted: AtomicBool,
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
            muted: AtomicBool::new(false),
            gain_db,
        })
    }

    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Release);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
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

    /// Короткое объяснение, почему звук с микрофона ещё не поступает.
    pub fn why(&self) -> String {
        if self.online() {
            return String::new();
        }
        #[cfg(target_os = "linux")]
        {
            let no_mic = std::path::Path::new("/data/opt/jarvisd/no-mic").exists();
            let maps = crate::alice::platformd_maps();
            let model_id = crate::hardware::station_model().id;
            let has_hifi_dsp = std::path::Path::new("/dev/hifi4dsp0").exists();
            return why_from_state(no_mic, &maps, model_id, has_hifi_dsp);
        }
        #[cfg(not(target_os = "linux"))]
        String::new()
    }

    /// Раздать кадр (из сокета или для тестов).
    pub fn publish(&self, mut pcm: Vec<i16>) {
        if self.muted.load(Ordering::Acquire) {
            pcm.fill(0);
        } else {
            gain_pcm(&mut pcm, (self.gain_db)());
        }
        let f: Frame = pcm.into();
        self.seen.store(now_ms(), Ordering::Relaxed);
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

/// Усиление голоса Джарвиса при громкости 100% (голос моделей приходит тихим, около −22 дБ):
/// ×6,5 с ограничителем даёт речь около −8 дБ — чуть громче Алисы.
const PLAY_GAIN: f64 = 6.5;

/// Станция Макс (Android, YaOS_X): ALSA занят audioserver, aplay нет. Звук выводим
/// через OpenSL ES-плеер root-кита из /odm (PCM s16le со stdin: `audiosink <rate> [ch]`).
/// Плеер всегда двухканальный (аргумент каналов игнорируется) — моно дублируем в L/R.
fn android_sink(rate: usize) -> Option<Command> {
    let sink = ["/odm/bin/audiosink", "/data/opt/jarvisd/audiosink"].into_iter().find(|p| Path::new(p).exists())?;
    let mut cmd = Command::new(sink);
    cmd.env("LD_LIBRARY_PATH", "/system/lib64").arg(rate.to_string());
    Some(cmd)
}

/// Стерео-дублирование моно-PCM при выводе через Android-плеер (audiosink всегда 2ch).
fn stereo_dup(src: &[i16], b: &mut Vec<u8>) {
    b.reserve(src.len() * 4);
    for &s in src {
        let (lo, hi) = (s.to_le_bytes()[0], s.to_le_bytes()[1]);
        b.extend_from_slice(&[lo, hi, lo, hi]);
    }
}

struct Playing {
    child: Child,
    queue: Option<SyncSender<Vec<u8>>>,
    pump: thread::JoinHandle<std::io::Result<()>>,
    lim: Limiter,
    up: Option<Upsampler>,
    boost: f64,
    direct: bool,
    stereo: bool,
    shaped: Vec<i16>,
    up_buf: Vec<i16>,
}

/// Плеер: один ответ = один процесс вывода. Стоп — SIGINT: aplay сам корректно отцепляется от dmix.
pub struct Player {
    cur: Mutex<Option<Playing>>,
    generation: AtomicU64,
    mini1_pcm: Option<PathBuf>,
    /// 0..100, читается на каждом куске.
    pub volume: Box<dyn Fn() -> i64 + Send + Sync>,
    /// Поправка к громкости голоса от громкости самой колонки (1 — без поправки).
    pub trim: Box<dyn Fn() -> f64 + Send + Sync>,
}

impl Player {
    pub fn new(data: &Path, volume: Box<dyn Fn() -> i64 + Send + Sync>, trim: Box<dyn Fn() -> f64 + Send + Sync>) -> Arc<Player> {
        let mini1_pcm = if crate::mic_android::is_max() { None } else { data.join("mini1-pcm").is_file().then(|| data.join("mini1-pcm")) };
        Arc::new(Player { cur: Mutex::default(), generation: AtomicU64::new(0), mini1_pcm, volume, trim })
    }

    pub fn playing(&self) -> bool {
        self.cur.lock().unwrap().is_some()
    }

    /// Открыть плеер; rate — частота PCM (моно s16le).
    pub fn start(&self, rate: usize) -> std::io::Result<()> {
        self.stop(true);
        let generation = self.generation.load(Ordering::Acquire);
        let (up, out) = if rate > 0 && rate < OUT_RATE && OUT_RATE % rate == 0 { (Some(Upsampler::new(OUT_RATE / rate)), OUT_RATE) } else { (None, rate) };
        let mut cmd = if let Some(helper) = &self.mini1_pcm {
            let mut cmd = Command::new(helper);
            cmd.env("LD_LIBRARY_PATH", "/system/vendor/quasar/libs").arg(out.to_string());
            cmd
        } else if let Some(cmd) = android_sink(out) {
            // Станция Макс (Android): вывод через OpenSL ES-плеер из root-кита /odm
            cmd
        } else {
            let mut cmd = Command::new(if Path::new("/usr/bin/aplay").exists() { "/usr/bin/aplay" } else { "aplay" });
            cmd.args(["-q", "-D", "default", "-t", "raw", "-f", "S16_LE", "-r", &out.to_string(), "-c", "1"]);
            cmd
        };
        let stereo = android_sink(out).is_some();
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(unix)]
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
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().unwrap();
        let (tx, rx) = sync_channel::<Vec<u8>>(512);
        let pump = thread::Builder::new().name("aplay-pump".into()).stack_size(128 * 1024).spawn(move || pump(stdin, rx))?;
        let mut current = self.cur.lock().unwrap();
        if self.generation.load(Ordering::Acquire) != generation {
            drop(tx);
            interrupt(&child);
            thread::spawn(move || { let _ = wait_child(&mut child, Duration::from_secs(2), || false); });
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        *current = Some(Playing { child, queue: Some(tx), pump, lim: Limiter::new(rate), up, boost: 1.0, direct: false, stereo, shaped: Vec::new(), up_buf: Vec::new() });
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
                g *= p.boost;
            }
            let g = g as f32;
            for &s in pcm {
                p.shaped.push(p.lim.next_f32(s as f32 * g));
            }
        }
        let src: &[i16] = if let Some(up) = p.up.as_mut() {
            up.run_into(&p.shaped, &mut p.up_buf);
            &p.up_buf
        } else {
            &p.shaped
        };
        let mut b = Vec::with_capacity(src.len() * 2);
        if p.stereo {
            stereo_dup(src, &mut b);
        } else {
            for &s in src {
                b.extend_from_slice(&s.to_le_bytes());
            }
        }
        let q = p.queue.as_ref().ok_or("плеер закрыт")?;
        q.try_send(b).map_err(|_| "плеер не успевает")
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
        let pump = p.pump;
        while !cancelled() && !pump.is_finished() && start.elapsed() < timeout {
            thread::sleep(Duration::from_millis(10));
        }
        let status = wait_child(&mut p.child, timeout.saturating_sub(start.elapsed()).max(Duration::from_millis(200)), cancelled)?;
        if !status.success() {
            return Err(std::io::Error::other(format!("проигрыватель завершился ({status})")));
        }
        if !pump.is_finished() {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "очередь звука не опустела вовремя"));
        }
        pump.join().map_err(|_| std::io::Error::other("поток вывода завершился аварийно"))?
    }

    /// Незамедлительно остановить звук. Ожидание aplay идёт в фоне.
    pub fn interrupt_now(&self) {
        let playing = {
            let mut current = self.cur.lock().unwrap();
            self.generation.fetch_add(1, Ordering::AcqRel);
            current.take()
        };
        if let Some(mut p) = playing {
            p.queue.take();
            interrupt(&p.child);
            thread::spawn(move || { let _ = wait_child(&mut p.child, Duration::from_secs(2), || false); });
        }
    }

    /// Оборвать сразу (now) или дать доиграть буфер ALSA.
    pub fn stop(&self, now: bool) {
        let playing = {
            let mut current = self.cur.lock().unwrap();
            if now { self.generation.fetch_add(1, Ordering::AcqRel); }
            current.take()
        };
        let Some(mut p) = playing else { return };
        p.queue.take();
        if now {
            interrupt(&p.child);
        }
        let _ = wait_child(&mut p.child, Duration::from_secs(2), || false);
    }
}

fn pump(mut stdin: ChildStdin, rx: Receiver<Vec<u8>>) -> std::io::Result<()> {
    use std::io::Write;
    for b in rx {
        stdin.write_all(&b)?;
    }
    Ok(())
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

fn interrupt(child: &Child) {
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
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "проигрыватель не завершился вовремя"));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_child_after_interrupt(child: &mut Child) -> std::io::Result<()> {
    for _ in 0..20 {
        if child.try_wait()?.is_some() { return Ok(()); }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    child.wait().map(|_| ())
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
pub(crate) fn why_from_state(no_mic: bool, maps: &[String], model_id: &str, has_hifi_dsp: bool) -> String {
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
    String::new()
}

/// Проверить содержимое /proc/<pid>/maps процесса maind --platformd на наличие vqe_tap.so.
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
    use super::{classify_platformd_maps, why_from_state};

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
        assert_eq!(why_from_state(true, &[], "street", true), "отключён файлом no-mic");
        assert_eq!(
            why_from_state(false, &["7f8000 /data/opt/jarvisd/vqe_tap.so (deleted)\n".into()], "mini2", false),
            "библиотека микрофона обновилась, перезагрузите колонку"
        );
        assert_eq!(
            why_from_state(false, &["7f8000 /data/opt/jarvisd/vqe_tap.so\n".into()], "street", false),
            "перехват загружен, но звук с HiFi-DSP не поступает, попробуйте перезагрузить колонку"
        );
        assert_eq!(
            why_from_state(false, &["7f8000 /system/vendor/quasar/maind\n".into()], "unknown", true),
            "перехват микрофона ещё не загружен в систему, перезагрузите колонку"
        );
        assert_eq!(
            why_from_state(false, &["7f8000 /data/opt/jarvisd/vqe_tap.so\n".into()], "unknown", true),
            "перехват загружен, но звук с HiFi-DSP не поступает, попробуйте перезагрузить колонку"
        );
        assert_eq!(
            why_from_state(false, &["7f8000 /system/vendor/quasar/maind\n".into()], "mini2", false),
            "перехват микрофона ещё не загружен в систему, перезагрузите колонку"
        );
        assert_eq!(
            why_from_state(false, &["7f8000 /data/opt/jarvisd/vqe_tap.so\n".into()], "lite", false),
            "перехват загружен, но звук не поступает, попробуйте перезагрузить колонку"
        );
        assert_eq!(why_from_state(false, &[], "lite", false), "");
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
pub struct RawMicBuf {
    samples: Mutex<VecDeque<i16>>,
    cap: usize,
}

impl RawMicBuf {
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            samples: Mutex::new(VecDeque::with_capacity(cap)),
            cap,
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
