//! Потоковое декодирование MP3 (`nanomp3`), линейный ресемплинг до 48 кГц,
//! вывод в `aplay`/`mini1-pcm` и MD5-подпись для лёгких Lua-плагинов музыки.

use crate::bluetooth::mix;
use futures_util::StreamExt;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;
use tokio::task::JoinHandle;

const TARGET_RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const BYTES_PER_SEC: f64 = (TARGET_RATE as usize * CHANNELS * 2) as f64;
const MIN_BUFFER_BYTES: usize = 24 * 1024;
/// Сколько раз за трек возобновляется оборвавшийся поток: узлы-кэши CDN в сетях провайдеров
/// закрывают соединение посреди трека, а запрос с полученного байта продолжает его. Перед
/// повтором — короткая пауза, чтобы узел успел закрыть прежнее соединение.
const MAX_STREAM_REOPENS: u8 = 5;
const STREAM_REOPEN_PAUSE: Duration = Duration::from_millis(150);
const LEAD: Duration = Duration::from_millis(350);
/// Смена трека вручную, пока играл прежний (веб, голос, свайп): старый уходит по косинусу, новый
/// входит по синусу (постоянная мощность). Пользователь просил минимум — только чтобы не щёлкнуло.
/// Сам по себе трек доигрывает до конца, поэтому автопереход сюда не попадает.
const CROSSFADE_MS: u32 = 40;
/// Пауза и стоп — мягкое затухание, начало после тишины — мягкое появление.
const FADE_OUT_MS: u32 = 600;
const FADE_IN_MS: u32 = 400;
/// Перемотка внутри того же трека — минимальная склейка без щелчка.
const SEEK_FADE_MS: u32 = 30;


static ROOM_DB: Mutex<[i64;5]> = Mutex::new([0;5]);
pub fn set_room(db:[i64;5]) {
    let mut room=ROOM_DB.lock().unwrap();
    let db=db.map(|v|v.clamp(-6,0));
    if *room!=db { *room=db; EQ_GEN.fetch_add(1,Ordering::SeqCst); }
}
static EQ_GEN: AtomicU64 = AtomicU64::new(1);

pub(crate) fn eq_changed() { EQ_GEN.fetch_add(1, Ordering::SeqCst); }

pub(crate) fn eq_active() -> bool {
    crate::tone::active()
        || ROOM_DB.lock().unwrap().iter().any(|&g| g < 0)
}

/// Биквад-фильтр (формулы RBJ Audio EQ Cookbook), состояние на два канала.
#[derive(Clone, Copy)]
pub(crate) struct Biquad {
    /// Вид и частота: по ним узнаём тот же фильтр, когда настройки поменяли на ходу.
    id: (u8, f32),
    b: [f32; 3],
    a: [f32; 2],
    z: [[f32; 2]; 2],
}

impl Biquad {
    pub(crate) fn with(kind: u8, f0: f32, gain_db: f32, q: f32, fs: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w = 2.0 * std::f32::consts::PI * f0 / fs;
        let (sin, cos) = w.sin_cos();
        let (b0, b1, b2, a0, a1, a2) = match kind {
            // полка снизу, S = 1
            0 => {
                let alpha = sin / 2.0 * std::f32::consts::SQRT_2;
                let s = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos + s),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - s),
                    (a + 1.0) + (a - 1.0) * cos + s,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - s,
                )
            }
            // колокол посередине
            1 => {
                let alpha = sin / (2.0 * q);
                (1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a)
            }
            // полка сверху, S = 1
            _ => {
                let alpha = sin / 2.0 * std::f32::consts::SQRT_2;
                let s = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos + s),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - s),
                    (a + 1.0) - (a - 1.0) * cos + s,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - s,
                )
            }
        };
        Self { id: (kind, f0), b: [b0 / a0, b1 / a0, b2 / a0], a: [a1 / a0, a2 / a0], z: [[0.0; 2]; 2] }
    }

    /// Насколько фильтр поднимает частоту `f`, дБ.
    pub(crate) fn gain_db(&self, f: f32, fs: f32) -> f32 {
        let w = f64::from(f / fs) * std::f64::consts::TAU;
        let power = |c: [f32; 3]| {
            let c = c.map(f64::from);
            let re = c[0] + c[1] * w.cos() + c[2] * (2.0 * w).cos();
            let im = c[1] * w.sin() + c[2] * (2.0 * w).sin();
            re * re + im * im
        };
        (10.0 * (power(self.b) / power([1.0, self.a[0], self.a[1]])).log10()) as f32
    }

    pub(crate) fn run(&mut self, ch: usize, x: f32) -> f32 {
        let z = &mut self.z[ch];
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// Эквалайзер одного потока: пересобирается, когда в панели двигают ползунки.
pub(crate) struct Eq {
    generation: u64,
    chain: Chain,
    /// Прежние фильтры: 20 мс переходим с них на новые, иначе каждый сдвиг ползунка щёлкает.
    old: Option<(Chain, u32)>,
    level: crate::tone::Level,
    leveler: crate::tone::Leveler,
    ceiling: crate::tone::Ceiling,
    /// Звук идёт на Bluetooth-колонку.
    pub(crate) bluetooth: bool,
    planned_bluetooth: bool,
    /// Во сколько раз звук убавлен до нас. `None` — громкость не ровняем: колонки в группе звучали бы по-разному.
    pub(crate) before: Option<f32>,
}

#[derive(Clone)]
struct Chain {
    bands: Vec<Biquad>,
    pre: f32,
}

impl Chain {
    fn run(&mut self, l: f32, r: f32) -> (f32, f32) {
        self.bands.iter_mut().fold((l * self.pre, r * self.pre), |(l, r), b| (b.run(0, l), b.run(1, r)))
    }
}

const EQ_SWITCH: u32 = TARGET_RATE / 50;

impl Eq {
    pub(crate) fn new() -> Self {
        Self {
            generation: 0,
            chain: Chain { bands: vec![], pre: 1.0 },
            old: None,
            level: Default::default(),
            leveler: crate::tone::Leveler::new(),
            ceiling: crate::tone::Ceiling::new(),
            bluetooth: false,
            planned_bluetooth: false,
            before: Some(1.0),
        }
    }

    pub(crate) fn refresh(&mut self) {
        crate::tone::played();
        if let Some(before) = self.before { self.leveler.expect(before); }
        let generation = EQ_GEN.load(Ordering::Relaxed);
        if generation == self.generation && self.bluetooth == self.planned_bluetooth {
            return;
        }
        let first = self.generation == 0;
        self.generation = generation;
        let rerouted = self.planned_bluetooth != self.bluetooth;
        self.planned_bluetooth = self.bluetooth;
        let plan = crate::tone::plan(*ROOM_DB.lock().unwrap(), self.bluetooth);
        let bands = plan.bands.iter().map(|&(kind, f, db, q)| {
            let mut band = Biquad::with(kind, f, db, q, TARGET_RATE as f32);
            if !rerouted && let Some(same) = self.chain.bands.iter().find(|b| b.id == band.id) {
                band.z = same.z;
            }
            band
        }).collect();
        let old = std::mem::replace(&mut self.chain, Chain { bands, pre: plan.pre });
        self.old = (!first && !rerouted).then_some((old, 0));
        if rerouted { self.ceiling = crate::tone::Ceiling::new(); }
        if rerouted || plan.level != self.level {
            self.level = plan.level;
            self.leveler = crate::tone::Leveler::new();
            if let Some(before) = self.before { self.leveler.expect(before); }
        }
    }

    fn idle(&self) -> bool {
        self.chain.bands.is_empty() && self.old.is_none() && !self.levels()
    }

    fn levels(&self) -> bool {
        self.level != crate::tone::Level::Off && self.before.is_some()
    }

    pub(crate) fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        if self.idle() {
            return (l, r);
        }
        let (l, r) = if self.levels() { self.leveler.process(l, r, self.level) } else { (l, r) };
        let (mut a, mut b) = self.chain.run(l, r);
        if let Some((old, at)) = &mut self.old {
            let (x, y) = old.run(l, r);
            let k = *at as f32 / EQ_SWITCH as f32;
            (a, b) = (x + (a - x) * k, y + (b - y) * k);
            *at += 1;
            if *at >= EQ_SWITCH { self.old = None; }
        }
        self.ceiling.process(a, b)
    }

    /// То же для отсчётов в шкале s16.
    pub(crate) fn process_pcm(&mut self, l: f32, r: f32) -> (f32, f32) {
        if self.idle() {
            return (l, r);
        }
        let (l, r) = self.process(l / 32768.0, r / 32768.0);
        (l * 32768.0, r * 32768.0)
    }

    pub(crate) fn process_s16le(&mut self, bytes: &mut [u8]) {
        self.refresh();
        if self.idle() {
            return;
        }
        for x in bytes.chunks_exact_mut(4) {
            let l = i16::from_le_bytes([x[0], x[1]]) as f32;
            let r = i16::from_le_bytes([x[2], x[3]]) as f32;
            let (l, r) = self.process_pcm(l, r);
            x[0..2].copy_from_slice(&(l.round().clamp(-32767.0, 32767.0) as i16).to_le_bytes());
            x[2..4].copy_from_slice(&(r.round().clamp(-32767.0, 32767.0) as i16).to_le_bytes());
        }
    }
}

/// Громкость музыки идёт к новой цели плавно, отсчёт за отсчётом. Раньше убавление под голос
/// применялось разом на весь блок: ступенька в 13 дБ в начале каждого ответа слышна как щелчок.
/// Вниз — за сотые доли секунды (голос уже начинает говорить), вверх — около четверти секунды, как и было.
fn glide_gain(gain: f32, target: f32) -> f32 {
    const DOWN: f32 = 1.0 / (0.015 * TARGET_RATE as f32);
    const UP: f32 = 1.0 / (0.25 * TARGET_RATE as f32);
    gain + (target - gain) * if target < gain { DOWN } else { UP }
}

/// Громкость точки перехода 0..1 по кривой постоянной мощности: sin для входа, cos для выхода.
fn fade_in_gain(pos: u64, total: u64) -> f32 {
    if total == 0 || pos >= total {
        return 1.0;
    }
    (std::f64::consts::FRAC_PI_2 * pos as f64 / total as f64).sin() as f32
}

fn fade_out_gain(pos: u64, total: u64) -> f32 {
    if total == 0 {
        return 1.0;
    }
    if pos >= total {
        return 0.0;
    }
    (std::f64::consts::FRAC_PI_2 * pos as f64 / total as f64).cos() as f32
}

/// Задача потока и её «ручка» затухания (мс, 0 — играет дальше).
struct Running {
    handle: JoinHandle<()>,
    fade_out: Arc<AtomicU32>,
    url: String,
}

impl Running {
    /// Плавно увести поток и через запас времени убрать его совсем.
    fn fade_away(self, ms: u32) {
        self.fade_out.store(ms.max(1), Ordering::SeqCst);
        let handle = self.handle;
        let wait = Duration::from_millis(u64::from(ms)) + LEAD + Duration::from_millis(2500);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                tokio::time::sleep(wait).await;
                handle.abort();
            });
        } else {
            handle.abort();
        }
    }
}

/// Вычислить строчный hex MD5 (RFC 1321) без дополнительных зависимостей.
pub fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(((data.len() + 8) / 64 + 1) * 64);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            use std::fmt::Write;
            let _ = write!(&mut out, "{byte:02x}");
        }
    }
    out
}

pub fn permitted_url(raw: &str, allowed: &[String]) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw).map_err(|_| "Некорректный URL аудиопотока".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Недопустимый URL аудиопотока".into());
    }
    let Some(host) = url.host_str() else {
        return Err("Некорректный хост аудиопотока".into());
    };
    if !crate::plugins::permitted_host(host, &url.origin().ascii_serialization(), allowed) {
        return Err(format!("Хост «{host}» не разрешён в network_allow плагина"));
    }
    Ok(url)
}

pub(crate) type Pipe = Box<dyn tokio::io::AsyncWrite + Unpin + Send>;

/// Открытый вывод музыки. Если его бросить, звук прервётся.
pub(crate) enum Output {
    Process(Aplay),
    Mixer(mix::Input),
}

impl Output {
    pub(crate) fn open(helper: Option<&Path>, bt_pcm: Option<&str>) -> Result<(Pipe, Self), String> {
        if let Some(pcm) = bt_pcm.filter(|pcm| mix::mixes(pcm)) {
            let (pipe, input) = mix::open(pcm, CHANNELS, 64 * 1024).map_err(|e| format!("Bluetooth: {e}"))?;
            #[cfg(unix)]
            let pipe = tokio::net::unix::pipe::Sender::from_file(pipe).map_err(|e| format!("Bluetooth: {e}"))?;
            #[cfg(not(unix))]
            let pipe = tokio::fs::File::from_std(pipe);
            return Ok((Box::new(pipe), Self::Mixer(input)));
        }
        let mut child = output_for_device(helper, bt_pcm)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Не удалось запустить aplay: {e}"))?;
        let pipe = child.stdin.take().ok_or("Нет входа aplay")?;
        Ok((Box::new(pipe), Self::Process(Aplay(Some(child)))))
    }

    /// Доиграл ли закрытый канал. Про процесс отвечает `finish`.
    pub(crate) fn ended(&self) -> bool {
        matches!(self, Self::Mixer(input) if input.ended().is_some())
    }

    /// Дать доиграть. Канал к этому моменту уже закрыт.
    async fn finish(self) {
        match self {
            Self::Process(mut child) => child.finish().await,
            Self::Mixer(input) => input.finish(Duration::from_secs(2)).await,
        }
    }
}

pub(crate) struct Aplay(pub(crate) Option<tokio::process::Child>);

impl Aplay {
    async fn finish(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            if child.id().is_some() {
                let _ = child.kill().await;
                crate::dmix::free_abandoned();
            }
        }
    }
}

impl Drop for Aplay {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        if child.id().is_none() {
            return;
        }
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) };
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if tokio::time::timeout(Duration::from_secs(1), child.wait())
                    .await
                    .is_err()
                {
                    let _ = child.kill().await;
                    crate::dmix::free_abandoned();
                }
            });
        }
    }
}

pub(crate) fn mini1_helper(data: &Path) -> Option<PathBuf> {
    data.join("mini1-pcm")
        .is_file()
        .then(|| data.join("mini1-pcm"))
        .or_else(|| {
            data.ancestors()
                .skip(1)
                .map(|dir| dir.join("mini1-pcm"))
                .chain([PathBuf::from("/data/opt/jarvisd/mini1-pcm")])
                .find(|path| path.is_file())
        })
}

fn downmix(stereo_pcm: &[u8], out: &mut Vec<u8>) {
    out.clear();
    for frame in stereo_pcm.chunks_exact(4) {
        let left = i16::from_le_bytes([frame[0], frame[1]]) as i32;
        let right = i16::from_le_bytes([frame[2], frame[3]]) as i32;
        out.extend_from_slice(&(((left + right) / 2) as i16).to_le_bytes());
    }
}

pub(crate) fn output_command(helper: Option<&Path>) -> tokio::process::Command {
    let bt_pcm = crate::bluetooth::output_pcm_for(crate::bluetooth::AudioRole::Music);
    if bt_pcm.is_none() { crate::dmix::free_abandoned(); }
    output_for_device(helper, bt_pcm.as_deref())
}

fn output_for_device(helper: Option<&Path>, bt_pcm: Option<&str>) -> tokio::process::Command {
    match (bt_pcm, helper) {
        (Some(dev), _) => {
            let aplay = if Path::new("/usr/bin/aplay").exists() {
                "/usr/bin/aplay"
            } else {
                "aplay"
            };
            let mut command = tokio::process::Command::new(aplay);
            command.args([
                "-q", "-D", dev, "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2",
            ]);
            command
        }
        (None, Some(helper)) => {
            let mut command = tokio::process::Command::new(helper);
            command
                .env("LD_LIBRARY_PATH", "/system/vendor/quasar/libs")
                .arg("48000");
            command
        }
        (None, None) => {
            let aplay = if Path::new("/usr/bin/aplay").exists() {
                "/usr/bin/aplay"
            } else {
                "aplay"
            };
            let mut command = tokio::process::Command::new(aplay);
            command.args([
                "-q", "-D", "default", "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2",
            ]);
            command
        }
    }
}

pub(crate) async fn write_audio(stdin: &mut Pipe, data: &[u8]) -> io::Result<()> {
    tokio::time::timeout(Duration::from_secs(3), stdin.write_all(data))
        .await
        .map_err(|_| io::Error::other("ALSA не принимает звук"))?
}

/// Потоковый линейный ресемплер `src_rate -> 48000` для интерливированного стерео.
pub struct Resampler {
    prev_rate: u32,
    prev_l: f32,
    prev_r: f32,
    has_prev: bool,
    pos: f64,
}

impl Default for Resampler {
    fn default() -> Self {
        Self {
            prev_rate: 0,
            prev_l: 0.0,
            prev_r: 0.0,
            has_prev: false,
            pos: 0.0,
        }
    }
}

impl Resampler {
    pub fn push_stereo(&mut self, src_rate: u32, samples: &[(f32, f32)], out: &mut Vec<(f32, f32)>) {
        out.clear();
        if samples.is_empty() || src_rate == 0 {
            return;
        }
        if src_rate == TARGET_RATE {
            self.prev_rate = src_rate;
            out.extend_from_slice(samples);
            if let Some(&(l, r)) = samples.last() {
                self.prev_l = l;
                self.prev_r = r;
                self.has_prev = true;
            }
            self.pos = 0.0;
            return;
        }
        if self.prev_rate != src_rate {
            self.prev_rate = src_rate;
            self.pos = 0.0;
            if !self.has_prev {
                self.prev_l = samples[0].0;
                self.prev_r = samples[0].1;
                self.has_prev = true;
            }
        }
        let step = src_rate as f64 / TARGET_RATE as f64;
        let len = samples.len();
        let mut p = self.pos;
        while p < len as f64 {
            let idx = p.floor() as isize;
            let frac = (p - idx as f64) as f32;
            let (l0, r0) = if idx <= 0 {
                if self.has_prev && idx < 0 {
                    (self.prev_l, self.prev_r)
                } else {
                    samples[0]
                }
            } else {
                samples[(idx as usize).min(len - 1)]
            };
            let next_idx = idx + 1;
            let (l1, r1) = if next_idx <= 0 {
                samples[0]
            } else if (next_idx as usize) < len {
                samples[next_idx as usize]
            } else {
                break;
            };
            out.push((l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac));
            p += step;
        }
        self.pos = p - len as f64;
        if let Some(&(l, r)) = samples.last() {
            self.prev_l = l;
            self.prev_r = r;
            self.has_prev = true;
        }
    }
}

fn build_stream_client(route: &Value) -> Result<reqwest::Client, String> {
    // Без общего `.timeout(...)`: потоковый MP3 читается минуты подряд по мере воспроизведения.
    // Ограничиваем только установку TCP-соединения и паузу между входящими чанками (`read_timeout`).
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(20))
        .tcp_keepalive(Duration::from_secs(20));

    if let Some(socks) = route["socks"].as_str() {
        let addr: std::net::SocketAddr = socks
            .parse()
            .map_err(|_| "Неверный адрес SOCKS VPN для аудиопотока".to_string())?;
        if !addr.ip().is_loopback() || addr.port() == 0 {
            return Err("Неверный адрес SOCKS VPN для аудиопотока".into());
        }
        let user = route["user"].as_str().unwrap_or("");
        let pass = route["pass"].as_str().unwrap_or("");
        let mut proxy = reqwest::Proxy::all(format!("socks5h://{socks}"))
            .map_err(|e| format!("SOCKS прокси: {e}"))?;
        if !user.is_empty() || !pass.is_empty() {
            proxy = proxy.basic_auth(user, pass);
        }
        builder = builder.proxy(proxy);
    }

    builder
        .build()
        .map_err(|e| format!("HTTP клиент аудиопотока: {e}"))
}

async fn open_stream_response(
    http: &reqwest::Client,
    initial_url: &reqwest::Url,
    allowed: &[String],
    range_from: Option<u64>,
) -> Result<reqwest::Response, String> {
    let mut url = initial_url.clone();
    for _ in 0..=5 {
        let mut req = http.get(url.clone());
        if let Some(offset) = range_from {
            req = req.header("Range", format!("bytes={offset}-"));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Аудиопоток: {}", crate::net::short(&e)))?;
        if resp.status().is_redirection() {
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err("Аудиопоток: redirect без Location".into());
            };
            let next = url
                .join(loc)
                .map_err(|e| format!("Аудиопоток redirect: {e}"))?;
            if url.scheme() == "https" && next.scheme() != "https" {
                return Err("Аудиопоток: небезопасный redirect на HTTP".into());
            }
            url = permitted_url(next.as_str(), allowed)?;
            continue;
        }
        if !(resp.status().is_success() || resp.status() == StatusCode::PARTIAL_CONTENT) {
            return Err(format!("Аудиопоток: HTTP {}", resp.status()));
        }
        return Ok(resp);
    }
    Err("Аудиопоток: слишком много redirect".into())
}

#[derive(Clone, Debug, Default)]
struct StreamState {
    active: bool,
    playing: bool,
    buffering: bool,
    ended: bool,
    pos: f64,
    dur: f64,
    error: String,
    generation: u64,
}

/// Встроенный потоковый проигрыватель MP3 для Lua-плагинов музыки.
pub struct Mp3StreamPlayer {
    plugin_id: String,
    data_dir: PathBuf,
    host: std::sync::Weak<crate::plugins::Host>,
    allowed_static: Vec<String>,
    allowed_from_settings: Vec<String>,
    gain: Arc<AtomicU32>,
    state: Arc<Mutex<StreamState>>,
    task: Mutex<Option<Running>>,
    generation: AtomicU64,
}

impl Drop for Mp3StreamPlayer {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.task.lock()
            && let Some(running) = guard.take()
        {
            running.handle.abort();
        }
    }
}

impl Mp3StreamPlayer {
    pub fn new(
        plugin_id: String,
        data_dir: PathBuf,
        allowed_static: Vec<String>,
        allowed_from_settings: Vec<String>,
        host: std::sync::Weak<crate::plugins::Host>,
    ) -> Self {
        Self {
            plugin_id,
            data_dir,
            host,
            allowed_static,
            allowed_from_settings,
            gain: Arc::new(AtomicU32::new(0.475f32.to_bits())),
            state: Arc::new(Mutex::default()),
            task: Mutex::default(),
            generation: AtomicU64::new(0),
        }
    }

    pub fn set_gain(&self, value: f32) {
        let clamped = if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.475
        };
        self.gain.store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(running) = self.task.lock().unwrap().take() {
            running.fade_away(FADE_OUT_MS);
        }
        let mut st = self.state.lock().unwrap();
        *st = StreamState {
            generation: self.generation.load(Ordering::SeqCst),
            ..Default::default()
        };
    }

    pub fn state(&self) -> Value {
        let st = self.state.lock().unwrap().clone();
        json!({
            "active": st.active,
            "playing": st.playing,
            "buffering": st.buffering,
            "ended": st.ended,
            "pos": st.pos,
            "dur": st.dur,
            "error": st.error,
            "generation": st.generation,
        })
    }

    pub fn play(
        &self,
        raw_url: &str,
        start_sec: f64,
        known_dur: f64,
        route: Value,
    ) -> Result<u64, String> {
        let settings = self.host.upgrade().map(|h| h.settings(&self.plugin_id)).unwrap_or_default();
        let allowed = crate::plugins::effective_network_allow(&self.allowed_static, &self.allowed_from_settings, &settings);
        let url = permitted_url(raw_url, &allowed)?;
        let client = build_stream_client(&route)?;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let was_playing = self.state.lock().unwrap().playing;
        let fade_in_ms = match self.task.lock().unwrap().take() {
            // перемотка того же трека — короткая склейка. Плагин на каждую перемотку берёт новую
            // подписанную ссылку, поэтому старт не с начала во время игры — тоже перемотка.
            Some(prev) if prev.url == url.as_str() || (was_playing && start_sec > 0.5) => {
                prev.fade_away(SEEK_FADE_MS);
                SEEK_FADE_MS
            }
            // смена трека, пока играл прежний: настоящий кроссфейд внахлёст
            Some(prev) if was_playing => {
                prev.fade_away(CROSSFADE_MS);
                CROSSFADE_MS
            }
            Some(prev) => {
                prev.fade_away(FADE_OUT_MS);
                FADE_IN_MS
            }
            None => FADE_IN_MS,
        };
        let fade_out = Arc::new(AtomicU32::new(0));
        let fade_out_task = fade_out.clone();
        let url_text = url.as_str().to_owned();
        {
            let mut st = self.state.lock().unwrap();
            *st = StreamState {
                active: true,
                playing: false,
                buffering: true,
                ended: false,
                pos: start_sec.max(0.0),
                dur: known_dur.max(0.0),
                error: String::new(),
                generation,
            };
        }

        let data_dir = self.data_dir.clone();
        let gain = self.gain.clone();
        let state = self.state.clone();
        let plugin_id = self.plugin_id.clone();

        let handle = tokio::spawn(async move {
            let state_cb = state.clone();
            let res = stream_mp3(
                Some((&client, &url, &allowed)),
                start_sec.max(0.0),
                known_dur.max(0.0),
                mini1_helper(&data_dir).as_deref(),
                &gain,
                fade_in_ms,
                &fade_out_task,
                |pos, dur| {
                    let mut st = state_cb.lock().unwrap();
                    if st.generation == generation {
                        st.playing = true;
                        st.buffering = false;
                        st.pos = pos;
                        if dur > 0.0 {
                            st.dur = dur;
                        }
                    }
                },
            )
            .await;

            let mut st = state.lock().unwrap();
            if st.generation != generation {
                return;
            }
            st.playing = false;
            st.buffering = false;
            st.ended = true;
            if let Err(err) = res {
                log::warn!("аудиопоток ({plugin_id}): {err}");
                st.error = err;
            }
        });
        *self.task.lock().unwrap() = Some(Running { handle, fade_out, url: url_text });
        Ok(generation)
    }
}

// The embedded clip peaks at -41 dBFS. Raise only these notes to about
// -20 dBFS before the channels split, leaving user volume and music alone.
fn check_note(l: f32, r: f32) -> (f32, f32) {
    (l * 12.0, r * 12.0)
}

// Short left and right notes through the same decoder, resampler
// and output path as jarvis.audio.play. No change to music gain or queue.
pub async fn check_channels(data_dir: &Path) -> Result<(), String> {
    stream_mp3(None, 0., 2.1, mini1_helper(data_dir).as_deref(),
        &Arc::new(AtomicU32::new(1f32.to_bits())), 0, &Arc::new(AtomicU32::new(0)), |_, _| {}).await
}

type StreamSource<'a> = (&'a reqwest::Client, &'a reqwest::Url, &'a [String]);

#[allow(clippy::too_many_arguments)]
async fn stream_mp3(
    source: Option<StreamSource<'_>>,
    start_sec: f64,
    known_dur: f64,
    helper: Option<&Path>,
    gain_atomic: &Arc<AtomicU32>,
    fade_in_ms: u32,
    fade_out: &Arc<AtomicU32>,
    mut progress: impl FnMut(f64, f64),
) -> Result<(), String> {
    let fade_in_total = u64::from(fade_in_ms) * u64::from(TARGET_RATE) / 1000;
    let mut written: u64 = 0;
    let mut eq = Eq::new();
    // (сколько сэмплов уже затухает, всего сэмплов затухания)
    let mut fading: Option<(u64, u64)> = None;
    let mut range_start = 0u64;
    let mut initial_resp = match source {
        Some((http, url, allowed)) => open_stream_response(http, url, allowed, None).await?,
        None => reqwest::Response::from(axum::http::Response::new(
            &include_bytes!("../assets/stereo-check.mp3")[..]
        )),
    };
    let content_len = initial_resp.content_length().unwrap_or(0);
    if start_sec > 0.5 && known_dur > 1.0 && content_len > 65536 {
        let est = ((start_sec / known_dur) * content_len as f64) as u64;
        let cand = est.saturating_sub(32768).min(content_len.saturating_sub(32768));
        if cand > 0 && let Some((http, url, allowed)) = source
            && let Ok(r) = open_stream_response(http, url, allowed, Some(cand)).await
        {
            if r.status() == StatusCode::PARTIAL_CONTENT {
                range_start = cand;
            }
            initial_resp = r;
        }
    }

    let mut bytes_received = range_start;
    let mut reopened = 0u8;
    let mut stream = initial_resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut eof = false;
    let mut header_checked = range_start > 0;
    let mut id3_skip = 0usize;

    let mut decoder = Box::new(nanomp3::Decoder::new());
    let mut pcm_f32 = vec![0.0f32; nanomp3::MAX_SAMPLES_PER_FRAME];
    let mut stereo_buf: Vec<(f32, f32)> = Vec::with_capacity(1152);
    let mut resampled: Vec<(f32, f32)> = Vec::with_capacity(2048);
    let mut out_bytes: Vec<u8> = Vec::with_capacity(8192);
    let mut mono_bytes: Vec<u8> = Vec::with_capacity(4096);
    let mut resampler = Resampler::default();

    let mut device = None;
    let mut player_guard: Option<Output> = None;
    let mut stdin: Option<Pipe> = None;
    let mut gain = f32::from_bits(gain_atomic.load(Ordering::Relaxed)).clamp(0.0, 1.0);
    let mut next_write = Instant::now();
    let mut decoded_secs = if range_start > 0 && known_dur > 0.0 && content_len > 0 {
        (range_start as f64 / content_len as f64) * known_dur
    } else {
        0.0
    };
    let mut first_audio = true;
    let mut group = crate::multiroom::Lead::connected();
    let mut music_tap = crate::audio_tap::MusicTap::default();

    loop {
        while !eof && buf.len() < MIN_BUFFER_BYTES {
            match stream.next().await {
                Some(Ok(chunk)) => {
                    bytes_received = bytes_received.saturating_add(chunk.len() as u64);
                    let mut slice = chunk.as_ref();
                    if id3_skip > 0 {
                        let cut = id3_skip.min(slice.len());
                        slice = &slice[cut..];
                        id3_skip -= cut;
                    }
                    buf.extend_from_slice(slice);
                    if !header_checked && buf.len() >= 10 {
                        header_checked = true;
                        let skip = nanomp3::id3v2_len(&buf);
                        if skip > 0 {
                            if skip <= buf.len() {
                                buf.drain(..skip);
                            } else {
                                id3_skip = skip - buf.len();
                                buf.clear();
                            }
                        }
                    }
                }
                Some(Err(e)) => {
                    if reopened < MAX_STREAM_REOPENS && decoded_secs > 1.0 && bytes_received > 0 {
                        reopened += 1;
                        log::info!(
                            "аудиопоток: обрыв на {:.1} с, дочитываю с байта {bytes_received} ({reopened}/{MAX_STREAM_REOPENS})",
                            decoded_secs
                        );
                        tokio::time::sleep(STREAM_REOPEN_PAUSE).await;
                        if let Some((http, url, allowed)) = source
                            && let Ok(r) = open_stream_response(http, url, allowed, Some(bytes_received)).await
                            && r.status() == StatusCode::PARTIAL_CONTENT
                        {
                            stream = r.bytes_stream();
                            continue;
                        }
                    }
                    return Err(format!("обрыв потока: {e}"));
                }
                None => {
                    eof = true;
                    break;
                }
            }
        }
        if buf.is_empty() && eof {
            break;
        }
        let (consumed, res) = decoder.decode(&buf, &mut pcm_f32);
        if consumed == 0 && eof {
            break;
        }
        if consumed == 0 && !eof {
            match stream.next().await {
                Some(Ok(chunk)) => {
                    bytes_received = bytes_received.saturating_add(chunk.len() as u64);
                    buf.extend_from_slice(&chunk);
                    continue;
                }
                Some(Err(e)) => {
                    if reopened < MAX_STREAM_REOPENS && decoded_secs > 1.0 && bytes_received > 0 {
                        reopened += 1;
                        log::info!(
                            "аудиопоток: обрыв на {:.1} с, дочитываю с байта {bytes_received} ({reopened}/{MAX_STREAM_REOPENS})",
                            decoded_secs
                        );
                        tokio::time::sleep(STREAM_REOPEN_PAUSE).await;
                        if let Some((http, url, allowed)) = source
                            && let Ok(r) = open_stream_response(http, url, allowed, Some(bytes_received)).await
                            && r.status() == StatusCode::PARTIAL_CONTENT
                        {
                            stream = r.bytes_stream();
                            continue;
                        }
                    }
                    return Err(format!("обрыв потока: {e}"));
                }
                None => break,
            }
        }
        buf.drain(..consumed);

        let info = match res {
            Ok(info) if info.samples_produced > 0 => info,
            Ok(_)
            | Err(nanomp3::DecodeError::ReservoirUnavailable(_))
            | Err(nanomp3::DecodeError::Corrupt(_)) => {
                if let Some(fi) = res.err().and_then(|e| e.frame_info().copied())
                    && fi.samples_produced > 0
                    && fi.sample_rate > 0
                {
                    decoded_secs += fi.samples_produced as f64 / fi.sample_rate as f64;
                }
                continue;
            }
            Err(_) => continue,
        };
        let frame_dur = info.samples_produced as f64 / info.sample_rate as f64;
        decoded_secs += frame_dur;
        if decoded_secs + 0.05 < start_sec {
            continue;
        }
        let ch = info.channels.num() as usize;
        let sample_count = info.samples_produced * ch;
        if sample_count > pcm_f32.len() {
            continue;
        }
        stereo_buf.clear();
        if ch == 1 {
            for &s in &pcm_f32[..sample_count] {
                stereo_buf.push((s, s));
            }
        } else {
            for pair in pcm_f32[..sample_count].chunks_exact(2) {
                stereo_buf.push(if source.is_none() {
                    check_note(pair[0], pair[1])
                } else {
                    (pair[0], pair[1])
                });
            }
        }
        resampler.push_stereo(info.sample_rate, &stereo_buf, &mut resampled);
        if resampled.is_empty() {
            continue;
        }
        let target_gain = f32::from_bits(gain_atomic.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        if fading.is_none() {
            let ms = fade_out.load(Ordering::SeqCst);
            if ms > 0 {
                fading = Some((0, u64::from(ms) * u64::from(TARGET_RATE) / 1000));
            }
        }
        if group.as_ref().is_some_and(|g|g.stale()) {
            if let (Some(mut lead), Some(pipe))=(group.take(),stdin.as_mut()) {
                lead.finish(pipe).await.map_err(|e|e.to_string())?;
            }
        }
        if group.is_none(){group=crate::multiroom::Lead::connected();}
        out_bytes.clear();
        let route = crate::bluetooth::output_pcm_for(crate::bluetooth::AudioRole::Music);
        eq.bluetooth = route.is_some();
        eq.before = group.is_none().then_some(1.0);
        eq.refresh();
        for &(l, r) in &resampled {
            let (l, r) = if group.is_some() { (l,r) } else { eq.process(l, r) };
            gain = glide_gain(gain, target_gain);
            let mut k = gain * fade_in_gain(written, fade_in_total);
            written += 1;
            if let Some((pos, total)) = &mut fading {
                k *= fade_out_gain(*pos, *total);
                *pos += 1;
            }
            let ls = (l * k * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
            let rs = (r * k * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
            out_bytes.extend_from_slice(&ls.to_le_bytes());
            out_bytes.extend_from_slice(&rs.to_le_bytes());
        }

        // Follow a newly connected headset or external audio.tap route without restarting the track.
        let tap_music = crate::audio_tap::music_route();
        if !tap_music.local && group.is_none() {
            if stdin.is_some() {
                stdin = None;
                drop(player_guard.take());
                device = None;
            }
            if tap_music.tap {
                music_tap.send(&out_bytes, 0);
            }
            if !first_audio
                && let Some(deadline) = next_write.checked_sub(LEAD)
            {
                tokio::time::sleep_until(deadline.into()).await;
            }
            first_audio = false;
            next_write = next_write.max(Instant::now())
                + Duration::from_secs_f64(out_bytes.len() as f64 / BYTES_PER_SEC);
            let est_dur = if known_dur > 0.0 { known_dur } else { decoded_secs };
            progress(decoded_secs.min(est_dur.max(decoded_secs)), est_dur);
            if fading.is_some_and(|(pos, total)| pos >= total) {
                break;
            }
            continue;
        }
        if route != device {
            stdin = None;
            drop(player_guard.take());
            device = route;
        }
        let mono = helper.is_some() && device.is_none();
        if stdin.is_none() {
            let (pipe, output) = Output::open(helper, device.as_deref())?;
            stdin = Some(pipe);
            player_guard = Some(output);
            next_write = Instant::now();
        }
        let Some(ref mut writer) = stdin else { break };
        if !first_audio && group.is_none()
            && let Some(deadline) = next_write.checked_sub(LEAD)
        {
            tokio::time::sleep_until(deadline.into()).await;
        }
        first_audio = false;
        if let Some(lead)=group.as_mut() {
            lead.push(&out_bytes,&mut eq,mono,writer,&mut music_tap).await.map_err(|e|format!("Вывод в группу: {e}"))?;
            // Lead already paces these frames. Never carry a local prebuffer
            // deadline across a group change, reconnect or return to solo.
            next_write = Instant::now();
        } else if mono {
            if tap_music.tap {
                music_tap.send(&out_bytes, 0);
            }
            downmix(&out_bytes, &mut mono_bytes);
            write_audio(writer, &mono_bytes)
                .await
                .map_err(|e| format!("Аудио вывод: {e}"))?;
        } else {
            if tap_music.tap {
                music_tap.send(&out_bytes, 0);
            }
            if device.is_none() {
                crate::audio::send_vqe_ref_stereo_48k(&out_bytes);
            }
            write_audio(writer, &out_bytes)
                .await
                .map_err(|e| format!("Аудио вывод: {e}"))?;
        }
        next_write = next_write.max(Instant::now())
            + Duration::from_secs_f64(out_bytes.len() as f64 / BYTES_PER_SEC);
        let est_dur = if known_dur > 0.0 {
            known_dur
        } else {
            decoded_secs
        };
        progress(decoded_secs.min(est_dur.max(decoded_secs)), est_dur);
        // затухание дошло до нуля: дальше не пишем, aplay доигрывает буфер и выходит сам
        if fading.is_some_and(|(pos, total)| pos >= total) {
            break;
        }
    }

    if let (Some(lead),Some(pipe))=(group.as_mut(),stdin.as_mut()) {
        lead.finish(pipe).await.map_err(|e|e.to_string())?;
    }
    drop(music_tap);
    drop(stdin);
    if let Some(output) = player_guard {
        output.finish().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bluetooth-колонка для теста. Поддельные `aplay` и `dbus-send` ведут себя как BlueALSA: второй поток
    /// получает отказ, а колонка освобождается не сразу. Маршрут, PATH и микшер общие на весь процесс,
    /// поэтому `play` выполняется в отдельном. Возвращает, что прозвучало: отсчёты слева и справа.
    #[cfg(target_os = "linux")]
    fn on_bluetooth_speaker(master: &str, play: impl Fn(&Path)) -> Option<Vec<(i16, i16)>> {
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};
        const DIR: &str = "JARVIS_TEST_BLUETOOTH_DIR";
        if Path::new("/usr/bin/aplay").exists() { return None; } // настоящий звук тесту не нужен
        if let Some(dir) = std::env::var_os(DIR) {
            use crate::bluetooth::{AudioRole, output_pcm_for, sync_settings};
            sync_settings(&crate::settings::Settings { bt_mode: "source".into(), ..Default::default() });
            assert!(output_pcm_for(AudioRole::Voice).is_some(), "колонка не найдена");
            play(Path::new(&dir));
            speaker_busy(Path::new(&dir), false);
            return None;
        }
        let dir = std::env::temp_dir().join(format!("jarvis-bt-{}", crate::settings::rand_hex(6)));
        fs::create_dir(&dir).unwrap();
        let mixer = format!("echo 'Playback {master}'\n");
        for (name, script) in [
            ("amixer", mixer.as_str()),
            ("dbus-send", "[ -e \"${0%/*}/gone\" ] || echo 'object path \"/org/bluealsa/hci0/dev_AA_BB_CC_DD_EE_FF/a2dpsrc/sink\"'\n"),
            ("aplay", r#"cd "${0%/*}"
trap : INT
mkdir busy 2>/dev/null || { echo refused >> log; exit 1; }
echo opened >> log
cat >> pcm
sleep 0.1
echo closed >> log
rmdir busy
"#),
        ] {
            fs::write(dir.join(name), format!("#!/bin/sh\n{script}")).unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = std::env::var("PATH").unwrap_or_default();
        let test = std::thread::current().name().unwrap().to_owned();
        let run = Command::new(std::env::current_exe().unwrap()).args(["--exact", &test, "--nocapture"])
            .env(DIR, &dir).env("PATH", format!("{}:{path}", dir.display())).output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(fs::read_to_string(dir.join("log")).unwrap(), "opened\nclosed\n", "звук должен идти одним потоком");
        let frames = fs::read(dir.join("pcm")).unwrap().chunks_exact(4)
            .map(|f| (i16::from_le_bytes([f[0], f[1]]), i16::from_le_bytes([f[2], f[3]]))).collect();
        fs::remove_dir_all(dir).unwrap();
        Some(frames)
    }

    #[cfg(target_os = "linux")]
    fn speaker_busy(dir: &Path, wanted: bool) {
        let since = Instant::now();
        while dir.join("busy").exists() != wanted {
            assert!(since.elapsed() < Duration::from_secs(8), "колонка занята: {}", !wanted);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // A test note now crosses 1000 on its own. Use a voice marker above
    // either note's peak in the mixing test, without changing production gain.
    #[cfg(target_os = "linux")]
    const VOICE_MARKER: i16 = 8000;

    /// 0,2 с голоса с постоянным уровнем в обоих каналах.
    #[cfg(target_os = "linux")]
    fn answer(dir: &Path, marker: i16) -> Arc<crate::audio::Player> {
        let player = crate::audio::Player::new(dir, Box::new(|| 50), Box::new(|| 1.0));
        player.start(48_000).unwrap();
        player.set_direct(true);
        for _ in 0..10 { player.write(&[marker; 960]).unwrap(); }
        assert!(!player.moved());
        assert_eq!(player.delay(), crate::bluetooth::mix::DELAY);
        player.finish_checked(Duration::from_secs(3)).unwrap();
        player
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn answer_sounds_over_music_on_a_bluetooth_speaker() {
        let Some(frames) = on_bluetooth_speaker("255 [100%] [0.00dB]", |dir| {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            let data = dir.to_owned();
            let music = rt.spawn(async move { check_channels(&data).await });
            speaker_busy(dir, true);
            std::thread::sleep(Duration::from_millis(500));
            let player = answer(dir, VOICE_MARKER);
            rt.block_on(music).unwrap().unwrap();
            // Колонку отключили посреди разговора: следующая реплика должна открыть другой выход.
            player.start(48_000).unwrap();
            std::fs::write(dir.join("gone"), "").unwrap();
            assert!(player.moved());
            player.stop(true);
        }) else { return };
        // Музыка — ноты то слева, то справа.
        let near = |v: i16, level: i32| (i32::from(v) - level).abs() <= 8;
        let voice: Vec<usize> = (0..frames.len()).filter(|&i| near(frames[i].0, i32::from(VOICE_MARKER)) || near(frames[i].1, i32::from(VOICE_MARKER))).collect();
        assert!((9_000..11_000).contains(&voice.len()), "голоса {} отсчётов из 9600", voice.len());
        let mixed = voice.iter().filter(|&&i| !near(frames[i].0, i32::from(VOICE_MARKER)) || !near(frames[i].1, i32::from(VOICE_MARKER))).count();
        assert!(mixed > 4_000, "музыка под голосом молчит: {mixed}");
        let after = frames[voice[voice.len() - 1]..].iter().filter(|f| !near(f.0, 0) || !near(f.1, 0)).count();
        assert!(after > 10_000, "музыка не продолжилась: {after}");
    }

    /// То же для плагина со своим процессом: Spotify, YouTube.
    #[cfg(target_os = "linux")]
    #[test]
    fn answer_sounds_over_a_plugin_stream_on_a_bluetooth_speaker() {
        use base64::{Engine, engine::general_purpose::STANDARD as B64};
        // −6,02 дБ: голос и музыка должны ослабнуть вдвое, ровно один раз.
        let Some(frames) = on_bluetooth_speaker("225 [88%] [-6.02dB]", |dir| {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            let music = rt.spawn(async {
                let block = B64.encode([300i16.to_le_bytes(), 500i16.to_le_bytes()].concat().repeat(960));
                let mut slot = None;
                for i in 0..75 {
                    let reply = crate::multiroom::PluginOutput::route(&mut slot, json!({"first": i == 0, "pcm": block})).await.unwrap();
                    assert_eq!(reply, json!({"active": true, "paced": true, "pcm": ""}));
                }
                while crate::multiroom::PluginOutput::route(&mut slot, json!({"first": false, "pcm": ""})).await.unwrap()["active"] == true {}
            });
            speaker_busy(dir, true);
            std::thread::sleep(Duration::from_millis(400));
            answer(dir, 1000);
            rt.block_on(music).unwrap();
        }) else { return };
        let count = |frame| frames.iter().filter(|&&f| f == frame).count();
        assert_eq!(count((650, 750)), 9_600, "голос поверх музыки");
        assert_eq!(count((150, 250)), 75 * 960 - 9_600, "музыка без голоса");
    }

    #[test]
    fn channel_check_has_separate_audible_left_then_right_notes() {
        let mut bytes = &include_bytes!("../assets/stereo-check.mp3")[..];
        bytes = &bytes[nanomp3::id3v2_len(bytes)..];
        let mut decoder = Box::new(nanomp3::Decoder::new());
        let mut pcm = vec![0.0; nanomp3::MAX_SAMPLES_PER_FRAME];
        let mut peaks = [[0f32; 2]; 2];
        let mut n = 0;
        while !bytes.is_empty() {
            let (used, frame) = decoder.decode(bytes, &mut pcm);
            assert!(used > 0);
            bytes = &bytes[used..];
            let frame = frame.unwrap();
            assert_eq!(frame.sample_rate, 44100);
            assert_eq!(frame.channels.num(), 2);
            for pair in pcm[..2 * frame.samples_produced].chunks_exact(2) {
                let (l, r) = check_note(pair[0], pair[1]);
                let pair = [l, r];
                let half = usize::from(n >= 44100);
                for i in 0..2 {
                    peaks[half][i] = peaks[half][i].max(pair[i].abs());
                }
                n += 1;
            }
        }
        assert!((90_000..100_000).contains(&n));
        for (i, peak) in peaks.iter().enumerate() {
            assert!((0.08..0.13).contains(&peak[i]), "{peaks:?}");
            assert!(peak[1-i] < 0.006, "{peaks:?}");
        }
    }

    #[test]
    fn eq_is_transparent_when_flat_and_boosts_bass() {
        let _one = crate::tone::tests::ONE.blocking_lock();
        let mut eq = Eq::new();
        crate::tone::set(&Default::default(), [0; 9], false);
        eq.refresh();
        assert_eq!(eq.process(0.3, -0.2), (0.3, -0.2));
        // +6 дБ баса: синус 60 Гц выходит громче, чем 5 кГц
        let mut bass = Biquad::with(0, 120.0, 6.0, 0.8, TARGET_RATE as f32);
        let amp = |bq: &mut Biquad, f: f32| {
            let mut peak = 0f32;
            for i in 0..48_000 {
                let x = (2.0 * std::f32::consts::PI * f * i as f32 / TARGET_RATE as f32).sin();
                let y = bq.run(0, x);
                if i > 24_000 {
                    peak = peak.max(y.abs());
                }
            }
            peak
        };
        let low = amp(&mut bass, 60.0);
        let mut bass2 = Biquad::with(0, 120.0, 6.0, 0.8, TARGET_RATE as f32);
        let high = amp(&mut bass2, 5000.0);
        assert!(low > 1.7 && (high - 1.0).abs() < 0.05, "low {low} high {high}");
    }

    #[test]
    fn music_ducks_under_the_voice_without_a_click() {
        // Музыка на 50 % (0,475), Джарвис начинает говорить: цель 0,10.
        let (from, to) = (0.475_f32, 0.10_f32);
        let mut gain = from;
        let mut biggest_step = 0.0_f32;
        let mut after_50_ms = 0.0;
        for i in 0..TARGET_RATE {
            let next = glide_gain(gain, to);
            biggest_step = biggest_step.max((gain - next).abs());
            gain = next;
            if i == TARGET_RATE / 20 {
                after_50_ms = gain;
            }
        }
        // Раньше весь перепад (0,375) приходился на один отсчёт. Теперь шаг в сотни раз меньше.
        assert!(biggest_step < 0.001, "{biggest_step}");
        assert!(after_50_ms < to + 0.02, "за 50 мс музыка уже тихая: {after_50_ms}");
        assert!((gain - to).abs() < 1e-4);
        // Обратно громкость возвращается плавнее: через 50 мс ещё далеко, через секунду на месте.
        let mut gain = to;
        for i in 0..TARGET_RATE {
            gain = glide_gain(gain, from);
            if i == TARGET_RATE / 20 {
                assert!(gain < to + (from - to) * 0.3, "{gain}");
            }
        }
        assert!((gain - from).abs() < 0.01, "{gain}");
        assert_eq!(glide_gain(0.3, 0.3), 0.3);
    }

    #[test]
    fn crossfade_keeps_constant_power() {
        let total = 48_000;
        for pos in (0..=total).step_by(4_000) {
            let a = fade_out_gain(pos, total);
            let b = fade_in_gain(pos, total);
            let power = a * a + b * b;
            assert!((power - 1.0).abs() < 1e-4, "{pos}: {power}");
        }
        assert_eq!(fade_out_gain(total, total), 0.0);
        assert_eq!(fade_in_gain(total, total), 1.0);
        assert_eq!(fade_in_gain(0, 0), 1.0);
    }

    #[test]
    fn md5_matches_rfc1321_and_yandex_vector() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(
            md5_hex(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
        let yandex_input = b"XGRlBW9FXlekgbPrRHuSiAget-mp3/dir/track.mp3secret";
        assert_eq!(md5_hex(yandex_input).len(), 32);
        assert_eq!(
            md5_hex(yandex_input),
            "a191c7396e9a2cfece4f068f3575bf51"
        );
    }

    #[test]
    fn resampler_preserves_48k_and_upsamples_44100_to_48000() {
        let mut r = Resampler::default();
        let src: Vec<(f32, f32)> = (0..1152)
            .map(|i| {
                let v = (i as f32 * 0.05).sin();
                (v, -v)
            })
            .collect();
        let mut out = Vec::new();
        r.push_stereo(48_000, &src, &mut out);
        assert_eq!(out.len(), 1152);
        assert!((out[10].0 - src[10].0).abs() < 1e-6);

        let mut r2 = Resampler::default();
        let mut total_out = 0usize;
        for _ in 0..10 {
            r2.push_stereo(44_100, &src, &mut out);
            total_out += out.len();
        }
        let expected = (11520.0_f64 * 48_000.0 / 44_100.0).round() as usize;
        assert!(
            (total_out as isize - expected as isize).abs() <= 4,
            "got {total_out}, expected ~{expected}"
        );
    }

    fn allow(rules: &[&str]) -> Vec<String> {
        rules.iter().map(|rule| (*rule).to_string()).collect()
    }

    #[test]
    fn permitted_url_keeps_exact_wildcard_and_origin_rules() {
        let rules = allow(&[
            "API.Example.com",
            "*.example.org",
            "https://secure.example.net:8443",
        ]);
        assert!(permitted_url("http://api.example.com/x", &rules).is_ok());
        assert!(permitted_url("https://sub.example.org/x", &rules).is_ok());
        assert!(permitted_url("https://example.org/x", &rules).is_err());
        assert!(permitted_url("https://secure.example.net:8443/x", &rules).is_ok());
        assert!(permitted_url("https://secure.example.net/x", &rules).is_err());
        assert!(permitted_url("http://evil.example/x", &rules).is_err());
    }

    #[test]
    fn permitted_url_matches_ipv4_and_ipv6_cidr() {
        let v4 = allow(&["192.168.0.0/16", "10.0.0.0/8"]);
        assert!(permitted_url("http://192.168.1.50/x", &v4).is_ok());
        assert!(permitted_url("http://10.200.3.4/x", &v4).is_ok());
        assert!(permitted_url("http://8.8.8.8/x", &v4).is_err());
        // CIDR не резолвит DNS: имя localhost не покрыто подсетью 127.0.0.0/8.
        assert!(permitted_url("http://localhost/x", &allow(&["127.0.0.0/8"])).is_err());
        let v6 = allow(&["::1/128"]);
        assert!(permitted_url("http://[::1]:8080/x", &v6).is_ok());
        assert!(permitted_url("http://[::2]:8080/x", &v6).is_err());
        let net6 = allow(&["2001:db8::/32"]);
        assert!(permitted_url("http://[2001:db8:abcd::1]/x", &net6).is_ok());
        assert!(permitted_url("http://[2001:db9::1]/x", &net6).is_err());
    }

    #[test]
    fn permitted_url_ignores_malformed_cidr_rules() {
        for rule in [
            "192.168.0.0/33",
            "1.2.3.4/",
            "/24",
            "2001:db8::/129",
            "10.0.0.0/x",
        ] {
            assert!(
                permitted_url("http://10.0.0.1/x", &allow(&[rule])).is_err(),
                "{rule}"
            );
        }
        assert!(permitted_url("http://10.0.0.1/x", &allow(&["10.0.0.0/8"])).is_ok());
    }
}
