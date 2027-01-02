//! Сцены подсветки Миди по мотивам штатной прошивки: ночник, лава-лампа, свеча, смахивание
//! трека на кольце, погода, отсчёт таймера, звонок будильника и яркость по освещённости.
//!
//! Анимации `.led` в репозиторий не копируются: они читаются с самой колонки
//! (`/system/vendor/quasar/ledpatterns`). Погоду штатная прошивка докачивает с quasar.s3 —
//! Джарвис берёт её из кеша Алисы или скачивает туда же сам и хранит у себя.
//! Если файла нет (другая колонка, другая прошивка), сцена рисуется своей анимацией.

use crate::led_midi::{Frame, LOGO, RING, Rgb, SEGMENTS};
use crate::led_pattern::{LedPattern, OVERRIDE_PATTERNS_DIR, VENDOR_PATTERNS_DIR, parse_led};
use std::{
    f64::consts::PI,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// Паттерн прошивки по относительному пути («ring/lavalamp.led»): сначала свои, потом штатные.
pub fn system_pattern(rel: &str) -> Option<Arc<LedPattern>> {
    [OVERRIDE_PATTERNS_DIR, VENDOR_PATTERNS_DIR].iter().find_map(|dir| load(&Path::new(dir).join(rel)))
}

fn load(path: &Path) -> Option<Arc<LedPattern>> {
    let text = std::fs::read_to_string(path).ok()?;
    parse_led(&text).map(Arc::new)
}

fn ring_of(p: &LedPattern, ms: u64) -> Option<[Rgb; RING]> {
    let px = p.sample(ms, RING)?;
    Some(std::array::from_fn(|i| px[i % px.len()]))
}

fn logo_of(p: &LedPattern, ms: u64) -> Option<[Rgb; LOGO]> {
    let px = p.sample(ms, LOGO)?;
    Some(std::array::from_fn(|i| px[i % px.len()]))
}

fn mean(ring: &[Rgb; RING]) -> Rgb {
    let sum = ring.iter().fold([0.0; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]);
    sum.map(|v| v / RING as f64)
}

fn dark(px: &[Rgb]) -> bool {
    px.iter().flatten().all(|&v| v < 0.01)
}

// ---------------------------------------------------------------- освещённость

/// Датчик освещённости (на Миди — ltr308als через IIO). Яркость часов и кольца в тёмной
/// комнате опускается, при свете возвращается.
pub struct Ambient {
    path: Option<PathBuf>,
    read_at: Option<Instant>,
    k: Option<f64>,
    lux: Option<f64>,
    fade: Option<(Instant, f64, f64)>,
    calibration: crate::settings::BrightnessCalibration,
}

impl Ambient {
    pub const PERIOD: Duration = Duration::from_millis(500);

    pub fn discover() -> Self {
        Self::discover_in(Path::new("/sys/bus/iio/devices"))
    }

    pub(crate) fn discover_in(root: &Path) -> Self {
        let path = std::fs::read_dir(root).ok().and_then(|dir| {
            let mut found: Vec<PathBuf> = dir
                .flatten()
                .flat_map(|e| ["in_illuminance_input", "in_intensity_input"].map(|f| e.path().join(f)))
                .filter(|p| p.is_file())
                .collect();
            // Сначала обработанные люксы. У другого IIO-устройства может быть только intensity.
            found.sort_by_key(|p| (!p.ends_with("in_illuminance_input"), p.clone()));
            found.into_iter().next()
        });
        if let Some(dir) = path.as_deref().and_then(Path::parent) {
            let en = dir.join("in_intensity_en");
            if std::fs::read_to_string(&en).is_ok_and(|s| s.trim() == "0") {
                let _ = std::fs::write(&en, "1");
            }
        }
        Self { path, read_at: None, k: None, lux: None, fade: None, calibration: Default::default() }
    }

    /// Без датчика (колонки без него, тесты).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn none() -> Self {
        Self { path: None, read_at: None, k: None, lux: None, fade: None, calibration: Default::default() }
    }

    pub fn available(&self) -> bool {
        self.path.is_some()
    }

    pub fn has_sample(&self) -> bool {
        self.k.is_some()
    }

    pub fn lux(&self) -> Option<f64> {
        self.lux
    }

    pub fn calibrated(&self) -> bool {
        self.calibration.complete().is_some()
    }

    pub fn set_calibration(&mut self, calibration: crate::settings::BrightnessCalibration) {
        let calibration = if calibration.valid() { calibration } else { Default::default() };
        if self.calibration != calibration {
            self.calibration = calibration;
            // Пересчитать по свежему замеру, а не ждать, пока освещение само изменится.
            self.read_at = None;
            self.lux = None;
            self.k = None;
            self.fade = None;
        }
    }

    // Опрос датчика и плавное изменение света работают с разной частотой.
    fn advance(&mut self, now: Instant) {
        let Some((start, from, to)) = self.fade else { return };
        let duration = if to < from { 2.0 } else { 3.0 };
        let t = (now.saturating_duration_since(start).as_secs_f64() / duration).min(1.0);
        self.k = Some(from + (to - from) * t * t * (3.0 - 2.0 * t));
        if t >= 1.0 {
            self.k = Some(to);
            self.fade = None;
        }
    }

    fn adjust(&mut self, now: Instant, lux: f64) {
        let prev = self.lux.replace(lux);
        self.read_at = Some(now);
        // У Миди в темноте бывают одиночные отсчёты 1,45 лк между нулями.
        if lux > 0.0 && lux <= 2.0 && prev == Some(0.0) { return; }
        let want = calibrated_factor(lux, self.calibration);
        let from = *self.k.get_or_insert(want);
        let target = self.fade.map_or(from, |(_, _, to)| to);
        if (target * 255.0).round() != (want * 255.0).round() {
            self.fade = (want != from).then_some((now, from, want));
        }
    }

    pub fn next_frame(&self, now: Instant) -> Duration {
        let wait = self.read_at.map_or(Self::PERIOD, |at|
            Self::PERIOD.saturating_sub(now.saturating_duration_since(at)));
        if self.fade.is_some() { wait.min(Duration::from_millis(25)) } else { wait }
    }

    pub fn factor(&mut self, now: Instant) -> f64 {
        self.advance(now);
        let Some(path) = &self.path else { return 1.0 };
        if self.read_at.is_none_or(|at| now.saturating_duration_since(at) >= Self::PERIOD) {
            if let Some(lux) = std::fs::read_to_string(path).ok()
                .and_then(|s| s.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.)
            {
                self.adjust(now, lux);
            } else {
                self.read_at = Some(now);
                self.lux = None;
            }
        }
        // Если датчик есть, но первая проба не удалась, избегаем яркой вспышки.
        self.k.unwrap_or(DARK_FACTOR)
    }
}

pub const DARK_FACTOR: f64 = 2.0 / 255.0;

/// Поднимаем нижнюю границу Миди ещё на 5 п. п. относительно dev.61.
/// До первого достоверного замера сохраняем защиту от вспышки при старте.
pub fn midi_dim(dim: f64, sampled: bool) -> f64 {
    if sampled { dim.max(DARK_FACTOR + 0.10) } else { dim }
}

/// Минимальный видимый сегмент при 0 лк, чуть ярче в полумраке, максимум от 150 лк.
pub fn lux_factor(lux: f64) -> f64 {
    let light = lux.clamp(0.0, 150.0).ln_1p() / 151.0_f64.ln();
    DARK_FACTOR + (1.0 - DARK_FACTOR) * light * light * (3.0 - 2.0 * light)
}

/// Калиброванная шкала: тёмная точка — ровно 1 %, светлая — 100 %, между ними
/// та же логарифмическая кривая со сглаживанием, что и у стандартной шкалы.
/// Сырые единицы не важны: одинаково работают люксы и intensity разных датчиков.
/// Без полной валидной пары поведение в точности прежнее (0–150 лк).
pub fn calibrated_factor(raw: f64, calibration: crate::settings::BrightnessCalibration) -> f64 {
    let Some((dark, bright)) = calibration.complete() else {
        return lux_factor(raw);
    };
    let light = ((raw.max(0.0).ln_1p() - dark.ln_1p()) / (bright.ln_1p() - dark.ln_1p())).clamp(0.0, 1.0);
    0.01 + 0.99 * light * light * (3.0 - 2.0 * light)
}

// ---------------------------------------------------------------- ночник, лава-лампа, свеча

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lamp {
    Night,
    Lava,
    Candle,
}

impl Lamp {
    pub const ALL: &[Lamp] = &[Lamp::Night, Lamp::Lava, Lamp::Candle];

    pub fn id(self) -> &'static str {
        match self {
            Lamp::Night => "night",
            Lamp::Lava => "lava",
            Lamp::Candle => "candle",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Lamp::Night => "ночник",
            Lamp::Lava => "лава-лампа",
            Lamp::Candle => "свеча",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "night" | "night_light" | "ночник" => Some(Lamp::Night),
            "lava" | "lavalamp" | "lava_lamp" | "лава-лампа" | "лава лампа" => Some(Lamp::Lava),
            "candle" | "свеча" => Some(Lamp::Candle),
            _ => None,
        }
    }

    fn file(self) -> &'static str {
        match self {
            Lamp::Night => "night_light.led",
            Lamp::Lava => "lavalamp.led",
            Lamp::Candle => "candle.led",
        }
    }
}

pub struct LampShow {
    pub lamp: Lamp,
    start: Instant,
    refreshed: Instant,
    ring: Option<Arc<LedPattern>>,
    /// До этих пор кольцо у Алисы.
    lent: Option<Instant>,
}

impl LampShow {
    pub fn new(lamp: Lamp) -> Self {
        let now = Instant::now();
        Self { lamp, start: now, refreshed: now, ring: system_pattern(&format!("ring/{}", lamp.file())), lent: None }
    }

    /// Кольцо понадобилось Алисе на `time`. `None` — она закончила.
    pub fn lend(&mut self, time: Option<Duration>, now: Instant) {
        self.lent = time.map(|time| (now + time).max(self.lent.unwrap_or(now)));
    }

    pub fn lent(&self, now: Instant) -> bool {
        self.lent.is_some_and(|until| now < until)
    }

    /// Прошла секунда с прошлого раза.
    pub fn refresh(&mut self, now: Instant) -> bool {
        let due = now.saturating_duration_since(self.refreshed) >= Duration::from_secs(1);
        if due { self.refreshed = now; }
        due
    }

    /// Кадр лампы (цвета прошивки, до калибровки): кольцо и кнопка сверху.
    pub fn frame(&self, now: Instant) -> ([Rgb; RING], [Rgb; LOGO]) {
        let t = now.saturating_duration_since(self.start);
        let ring = self.ring.as_deref().and_then(|p| ring_of(p, t.as_millis() as u64)).unwrap_or_else(|| match self.lamp {
            Lamp::Night => [[0.83, 1.0, 0.75]; RING],
            Lamp::Lava => lava(t.as_secs_f64()),
            Lamp::Candle => candle(t.as_secs_f64()),
        });
        // Ночник — и кнопка сверху тем же ярким белым; у лампы и свечи кнопка тлеет их цветом.
        let logo = match self.lamp {
            Lamp::Night => [ring[0]; LOGO],
            _ => [mean(&ring).map(|v| (v * 1.4).min(1.0)); LOGO],
        };
        (ring, logo)
    }
}

/// Своя лава-лампа, если в прошивке нет: по тлеющему кругу медленно плывут яркие пятна, и цвета
/// понемногу меняются. Как и у Алисы, она нигде не гаснет, иначе на шести светодиодах видны дыры.
fn lava(t: f64) -> [Rgb; RING] {
    let turn = |period: f64, phase: f64| (2.0 * PI * t / period + phase).sin();
    let blobs = [(0.031, 0.0, -15.0), (-0.023, 2.1, 0.0), (0.017, 4.4, 15.0)];
    // Пятна — от розового до оранжевого, фон — от синего до малинового.
    let (warm, deep) = (355.0 + 35.0 * turn(83.0, 0.0), 275.0 + 35.0 * turn(127.0, 1.0));
    let glow = crate::led_midi::vivid(deep).map(|v| v * (0.62 + 0.08 * turn(19.0, 0.0)));
    std::array::from_fn(|i| {
        let pos = i as f64 / RING as f64;
        blobs.iter().fold(glow, |under, &(speed, phase, shade)| {
            let centre = (phase / (2.0 * PI) + speed * t + 0.08 * (t * 0.11 + phase).sin()).rem_euclid(1.0);
            let d = (pos - centre).abs().min(1.0 - (pos - centre).abs());
            crate::led_midi::blend(under, crate::led_midi::vivid(warm + shade), (-(d / 0.11).powi(2)).exp())
        })
    })
}

/// Своя свеча: тёплый огонь дрожит и чуть гуляет по кругу.
fn candle(t: f64) -> [Rgb; RING] {
    let flicker = 0.75 + 0.15 * (t * 7.3).sin() * (t * 2.9).sin() + 0.1 * (t * 13.1).sin();
    std::array::from_fn(|i| {
        let pos = i as f64 / RING as f64;
        let k = flicker * (0.85 + 0.15 * (2.0 * PI * pos + t * 0.7).sin());
        [k, 0.42 * k, 0.07 * k]
    })
}

/// Голосовая команда лампы: какая лампа и включить ли её.
pub fn lamp_command(text: &str) -> Option<(Lamp, bool)> {
    let t = crate::fastcmd::norm_text(text);
    let mut words = t.trim_end_matches(" пожалуйста").split_whitespace()
        .skip_while(|w| matches!(*w, "джарвис" | "jarvis" | "gratis" | "алиса" | "эй" | "слушай" | "ну" | "пожалуйста"));
    let verb = words.next()?;
    let on = match verb {
        "включи" | "зажги" | "запусти" | "сделай" | "поставь" | "режим" => true,
        "выключи" | "погаси" | "отключи" | "убери" | "останови" => false,
        _ => return None,
    };
    let rest = words.filter(|w| !matches!(*w, "режим" | "мне" | "подсветку" | "пожалуйста")).collect::<Vec<_>>().join(" ");
    let lamp = match rest.as_str() {
        "ночник" | "ночную лампу" | "ночной свет" | "ночное освещение" => Lamp::Night,
        "лава лампу" | "лава лампа" | "лавалампу" | "лавалампа" | "лаволампу" | "лава" | "лампу лаву" => Lamp::Lava,
        "свечу" | "свечку" | "свеча" | "свечка" => Lamp::Candle,
        _ => return None,
    };
    Some((lamp, on))
}

// ---------------------------------------------------------------- клипы кольца

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClipKind {
    /// Смахнули трек рукой по кнопкам.
    Swipe,
    Weather,
    /// Последние секунды таймера.
    Countdown,
    /// Микрофон выключили или включили.
    Mute,
}

/// Разовая анимация кольца (и кнопки) из прошивки.
pub struct RingClip {
    pub kind: ClipKind,
    ring: Arc<LedPattern>,
    logo: Option<Arc<LedPattern>>,
    start: Instant,
    /// Сдвиг начала: отсчёт таймера подгоняется так, чтобы закончиться ровно к сигналу.
    offset: Duration,
}

impl RingClip {
    pub fn new(kind: ClipKind, ring: Arc<LedPattern>, logo: Option<Arc<LedPattern>>, offset: Duration) -> Self {
        Self { kind, ring, logo, start: Instant::now(), offset }
    }

    /// Кадр клипа; None — клип закончился.
    pub fn frame(&self, now: Instant) -> Option<([Rgb; RING], [Rgb; LOGO])> {
        let ms = (now.saturating_duration_since(self.start) + self.offset).as_millis() as u64;
        if ms >= self.ring.total_ms { return None; }
        let ring = ring_of(&self.ring, ms)?;
        // В штатном смахивании погасшая кнопка — часть анимации.
        let logo = self.logo.as_deref().and_then(|p| logo_of(p, ms)).filter(|l| self.kind == ClipKind::Swipe || !dark(l))
            .unwrap_or_else(|| [mean(&ring).map(|v| (v * 1.2).min(1.0)); LOGO]);
        Some((ring, logo))
    }
}

pub fn event_clip(name: &str) -> Option<RingClip> {
    let cached = |part:&str| {
        let short = match name { "player_next_track"=>"next","player_previous_track"=>"prev","player_pause"=>"pause",_=>return None };
        load(&Path::new("/data/quasar/data/animations_cache")
            .join(format!("https:,,quasar.s3.yandex.net,animations,player_{short},cucumber,{short}_{part}.led")))
    };
    let get = |part:&str| cached(part).or_else(|| system_pattern(&format!("{part}/{name}.led")));
    Some(RingClip::new(ClipKind::Swipe,get("ring")?,get("oknix"),Duration::ZERO))
}

/// Смахивание трека по кольцу, как у Алисы: вперёд или назад.
pub fn swipe_clip(forward: bool) -> Option<RingClip> {
    let name = if forward { "player_next_track" } else { "player_previous_track" };
    if let Some(clip) = event_clip(name) { return Some(clip); }
    if !forward && let Some(mut clip) = event_clip("player_next_track") {
        // Некоторые прошивки кэшируют только движение вперёд.
        for pattern in std::iter::once(&mut clip.ring).chain(clip.logo.iter_mut()) {
            for frame in &mut Arc::make_mut(pattern).frames { frame.leds.reverse(); }
        }
        return Some(clip);
    }
    let ring = Arc::new(own_swipe(forward));
    let logo = system_pattern(&format!("oknix/{name}.led"));
    Some(RingClip::new(ClipKind::Swipe, ring, logo, Duration::ZERO))
}

/// Свой смах, если в прошивке нет: светлая дуга пробегает круг за 0,6 с.
fn own_swipe(forward: bool) -> LedPattern {
    let mut text = String::new();
    for f in 0..30 {
        let head = f as f64 / 29.0 * (RING as f64 + 6.0) - 3.0;
        for i in 0..RING {
            let x = if forward { i as f64 } else { (RING - 1 - i) as f64 };
            let d = head - x;
            let v = if d >= 0.0 { (-d / 3.0).exp() } else { (-(d / 1.2).powi(2)).exp() };
            let c = (v * 255.0).round() as u8;
            text.push_str(&format!("{c:02x}{c:02x}{c:02x} "));
        }
        text.push_str("20\n");
    }
    parse_led(&text).expect("own swipe")
}

/// Отсчёт последних секунд таймера: штатная анимация прошивки, синхронно с концом таймера.
pub fn countdown_clip(left: Duration) -> Option<RingClip> {
    let ring = system_pattern("ring/timer_countdown.led")?;
    let total = Duration::from_millis(ring.total_ms);
    let offset = total.checked_sub(left)?;
    Some(RingClip::new(ClipKind::Countdown, ring, None, offset))
}

/// Микрофон выключили или включили — короткая штатная анимация перед постоянным знаком.
pub fn mute_clip(muted: bool) -> Option<RingClip> {
    let name = if muted { "mute" } else { "unmute" };
    let ring = system_pattern(&format!("ring/{name}.led"))?;
    Some(RingClip::new(ClipKind::Mute, ring, None, Duration::ZERO))
}

/// Звонок таймера и будильника на кольце (штатный паттерн).
pub fn ringing_pattern() -> Option<Arc<LedPattern>> {
    system_pattern("ring/timer.led")
}

/// Звонок на дисплее: часы, по которым от середины к краям расходятся волны.
pub fn ringing_frame(t: f64, clock: Option<Frame>) -> Frame {
    let phase = (t / 1.2).fract();
    std::array::from_fn(|i| {
        let d = ((crate::led_midi::seg_x(i) - 47.5).abs() / 47.5).min(1.0);
        let wave = (-((phase - d * 0.8) / 0.12).powi(2)).exp();
        let base = clock.map_or(0.0, |c| f64::from(c[i]) / 100.0);
        let v = if base > 0.0 { 0.45 + 0.55 * wave } else { 0.7 * wave * if i == 44 { 0.0 } else { 1.0 } };
        if v < 0.04 { 0 } else { (v * 100.0).round().clamp(0.0, 100.0) as u8 }
    })
}

// ---------------------------------------------------------------- анимации часов Алисы

/// Анимация часов штатной прошивки (`ledpatterns/clock/*.binscled.zst`).
///
/// Формат (разобран по `ringing`): zstd, кадры по 48 байт: [0] — флаг начала, [1..=46] — яркости
/// 0..255, [47] — длительность кадра в мс. Яркости: четыре блока по 9 — цифры 1..4 в порядке
/// a, b, c, d, e, f, g, p, q (p/q и хвост 37..46 в известных файлах не используются).
pub struct ClockAnim {
    frames: Vec<(Frame, u32)>,
    total_ms: u32,
}

impl ClockAnim {
    pub fn decode(packed: &[u8]) -> Option<Self> {
        Self::parse(&Self::unpack(packed)?)
    }

    fn unpack(packed: &[u8]) -> Option<Vec<u8>> {
        use std::io::Read;
        let mut raw = vec![];
        ruzstd::decoding::StreamingDecoder::new(&mut &packed[..]).ok()?.read_to_end(&mut raw).ok()?;
        Some(raw)
    }

    /// То же для часов Мини 2.
    pub fn mini2(packed: &[u8]) -> Option<Self> {
        Self::parse_mini2(&Self::unpack(packed)?)
    }

    /// Кадр Мини 2 — 35 байт: флаг начала, 28 сегментов цифр (a..g подряд), две точки двоеточия,
    /// черта между ними, градус и длительность в мс двумя байтами.
    pub fn parse_mini2(raw: &[u8]) -> Option<Self> {
        if raw.is_empty() || raw.len() % 35 != 0 {
            return None;
        }
        let frames: Vec<(Frame, u32)> = raw.chunks_exact(35).map(|f| {
            let mut frame = [0u8; crate::led_midi::SEGMENTS.len()];
            for (n, place) in (0..28).chain([36, 41, 28, 44]).enumerate() {
                let v = f[1 + n];
                // Слабое свечение в конце затухания не теряем.
                frame[place] = (((u32::from(v) * 100 + 127) / 255) as u8).max(u8::from(v > 0));
            }
            (frame, u32::from(u16::from_be_bytes([f[33], f[34]])).max(1))
        }).collect();
        let total_ms = frames.iter().map(|(_, ms)| ms).sum();
        Some(Self { frames, total_ms })
    }

    pub fn lasts(&self) -> Duration {
        Duration::from_millis(u64::from(self.total_ms))
    }

    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.is_empty() || raw.len() % 48 != 0 {
            return None;
        }
        let frames: Vec<(Frame, u32)> = raw
            .chunks_exact(48)
            .map(|f| {
                let mut frame = [0u8; crate::led_midi::SEGMENTS.len()];
                for digit in 0..4 {
                    for seg in 0..7 {
                        let v = f[1 + digit * 9 + seg];
                        frame[digit * 7 + seg] = ((u32::from(v) * 100 + 127) / 255) as u8;
                    }
                }
                (frame, u32::from(f[47]).max(1))
            })
            .collect();
        let total_ms = frames.iter().map(|(_, ms)| ms).sum();
        Some(Self { frames, total_ms })
    }

    /// Кадр в момент `t` секунд (по кругу).
    pub fn frame_at(&self, t: f64) -> Frame {
        let mut left = ((t.max(0.0) * 1000.0) as u64 % u64::from(self.total_ms.max(1))) as u32;
        for (frame, ms) in &self.frames {
            if left < *ms {
                return *frame;
            }
            left -= ms;
        }
        self.frames.last().map_or([0; crate::led_midi::SEGMENTS.len()], |(f, _)| *f)
    }
}

/// Штатная анимация «звенит» для будильника и таймера; None — нет файла (не Midi или другая прошивка).
pub fn native_ringing() -> Option<&'static ClockAnim> {
    static ANIM: std::sync::OnceLock<Option<ClockAnim>> = std::sync::OnceLock::new();
    ANIM.get_or_init(|| {
        let bytes = std::fs::read("/system/vendor/quasar/ledpatterns/clock/ringing.binscled.zst").ok()?;
        let anim = ClockAnim::decode(&bytes);
        if anim.is_none() {
            log::info!("часы: не разобрал анимацию будильника из прошивки");
        }
        anim
    })
    .as_ref()
}

// ---------------------------------------------------------------- погода

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Weather {
    Clear,
    Cloudy,
    Rain,
    Snow,
}

impl Weather {
    pub const ALL: [Weather; 4] = [Weather::Clear, Weather::Cloudy, Weather::Rain, Weather::Snow];

    pub fn code(self) -> &'static str {
        match self {
            Weather::Clear => "clear",
            Weather::Cloudy => "cloudy",
            Weather::Rain => "rain",
            Weather::Snow => "snow",
        }
    }

    fn url(self) -> String {
        let c = self.code();
        format!("https://quasar.s3.yandex.net/animations/weather/{c}/cucumber/{c}_ring.led")
    }

    fn alice_cache(self) -> PathBuf {
        let c = self.code();
        Path::new("/data/quasar/data/animations_cache")
            .join(format!("https:,,quasar.s3.yandex.net,animations,weather,{c},cucumber,{c}_ring.led"))
    }

    fn own_cache(self) -> PathBuf {
        Path::new(OVERRIDE_PATTERNS_DIR).join("weather").join(format!("{}_ring.led", self.code()))
    }

    pub fn pattern(self) -> Option<Arc<LedPattern>> {
        load(&self.own_cache()).or_else(|| load(&self.alice_cache()))
    }
}

/// Погода из ответа плагина: «Москва: сейчас +5 градусов, пасмурно, …» → (погода, температура).
pub fn weather_from_text(text: &str) -> Option<(Weather, Option<i32>)> {
    let low = text.to_lowercase();
    // только про «сейчас» или нужный день — до «ощущается» и прогноза на ночь
    let head = low.split("ощущается").next().unwrap_or(&low);
    let has = |words: &[&str]| words.iter().any(|w| head.contains(w));
    let weather = if has(&["снег", "снеж", "крупа", "метел"]) {
        Weather::Snow
    } else if has(&["дожд", "ливн", "ливен", "морос", "гроз", "градом"]) {
        Weather::Rain
    } else if has(&["облачн", "пасмурн", "туман", "изморозь", "облака"]) {
        Weather::Cloudy
    } else if has(&["ясно", "солнечн", "безоблачн"]) {
        Weather::Clear
    } else {
        return None;
    };
    Some((weather, temperature(head)))
}

/// Первое число перед «градус»: «+5 градусов», «до -3 градусов».
fn temperature(text: &str) -> Option<i32> {
    let at = text.find("градус")?;
    let before = text[..at].trim_end();
    let digits: String = before.chars().rev().take_while(char::is_ascii_digit).collect::<Vec<_>>().into_iter().rev().collect();
    if digits.is_empty() {
        return None;
    }
    let value: i32 = digits.parse().ok()?;
    let sign = before[..before.len() - digits.len()].chars().last();
    Some(if matches!(sign, Some('-' | '−' | '–')) { -value } else { value })
}

/// Докачать анимации погоды заранее, чтобы первый же ответ про погоду был красивым.
pub async fn prefetch_weather() {
    for w in Weather::ALL {
        if w.pattern().is_some() {
            continue;
        }
        if let Err(e) = fetch_weather(w).await {
            log::info!("подсветка: анимация погоды «{}» не скачалась: {e}", w.code());
        }
    }
}

pub async fn fetch_weather(w: Weather) -> Result<(), String> {
    let resp = crate::net::direct().get(w.url()).timeout(Duration::from_secs(20)).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let body = resp.text().await.map_err(|e| e.to_string())?;
    if body.len() > 2_000_000 || parse_led(&body).is_none() {
        return Err("не похоже на анимацию".into());
    }
    let path = w.own_cache();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, body).map_err(|e| e.to_string())
}

/// Температура на дисплее: «-5°», «23°».
pub fn temperature_frame(t: i32, level: u8) -> Frame {
    let mut frame = [0u8; SEGMENTS.len()];
    let value = t.unsigned_abs().min(99) as usize;
    let mut digit = |d: usize, shape: &str| {
        for (n, l) in "abcdefg".chars().enumerate() {
            if shape.contains(l) {
                frame[d * 7 + n] = level;
            }
        }
    };
    let ones = value % 10;
    digit(3, crate::led_midi::DIGIT_SHAPES[ones]);
    let mut left = 2;
    if value >= 10 {
        digit(2, crate::led_midi::DIGIT_SHAPES[value / 10]);
        left = 1;
    }
    if t < 0 {
        digit(left, "g");
    }
    frame[44] = level;
    frame
}

#[cfg(test)]
mod tests {

    #[test]
    fn mini2_clock_animation_runs_from_the_edges_to_the_middle() {
        // Первые кадры «слушаю»: крайние черты, потом средние, потом середина.
        let frame = |lit: &[usize]| {
            let mut f = [0u8; 35];
            for &i in lit { f[i] = 223; }
            f[34] = 20;
            f
        };
        let mut raw = [frame(&[7, 28]), frame(&[7, 14, 21, 28]), frame(&[31])].concat();
        raw[2 * 35 + 33] = 1; // 276 мс
        let anim = super::ClockAnim::parse_mini2(&raw).unwrap();
        let lit = |t: f64| SEGMENTS.iter().zip(anim.frame_at(t)).filter(|(_, v)| *v > 0).map(|(n, _)| *n).collect::<Vec<_>>();
        assert_eq!(lit(0.01), ["g1", "g4"]);
        assert_eq!(lit(0.03), ["g1", "g2", "g3", "g4"]);
        assert_eq!(lit(0.1), ["h1"], "черта между цифрами");
        assert_eq!(lit(0.32), ["g1", "g4"], "по кругу");
        assert_eq!(anim.lasts(), std::time::Duration::from_millis(316));
        assert!(super::ClockAnim::parse_mini2(&raw[1..]).is_none());
    }

    #[test]
    fn alice_clock_animation_maps_digit_blocks() {
        // кадр волны «будильник»: байты 11, 12 — b и c второй цифры, 23, 24 — e и f третьей
        let mut raw = vec![0u8; 96];
        raw[0] = 1;
        raw[47] = 20;
        for b in [11, 12, 23, 24] {
            raw[48 + b] = 255;
        }
        raw[48 + 47] = 30;
        let anim = super::ClockAnim::parse(&raw).unwrap();
        let f = anim.frame_at(0.025);
        let lit: Vec<&str> = SEGMENTS.iter().zip(f).filter(|(_, v)| *v > 0).map(|(n, _)| *n).collect();
        assert_eq!(lit, vec!["b2", "c2", "e3", "f3"]);
        assert!(anim.frame_at(0.01).iter().all(|&v| v == 0));
        assert!(super::ClockAnim::parse(&raw[..50]).is_none());
    }
    use super::*;

    #[test]
    fn weather_is_read_from_plugin_answer() {
        assert_eq!(
            weather_from_text("Москва: сейчас -5 градусов, небольшой снег, ощущается как -9 градусов, ветер 3 м/с. Днём до -2 градусов."),
            Some((Weather::Snow, Some(-5)))
        );
        assert_eq!(
            weather_from_text("Пенза: сейчас +12 градусов, ясно, ощущается как +10 градусов, ветер 2 м/с. Днём до +15, ночью дождь."),
            Some((Weather::Clear, Some(12)))
        );
        assert_eq!(weather_from_text("Пенза завтра: дождь, от +3 до +8 градусов."), Some((Weather::Rain, Some(8))));
        assert_eq!(weather_from_text("Сочи: сейчас 20 градусов, переменная облачность"), Some((Weather::Cloudy, Some(20))));
        assert_eq!(weather_from_text("Курс доллара 90 рублей"), None);
    }

    #[test]
    fn temperature_shows_minus_and_degree() {
        let f = temperature_frame(-5, 60);
        assert_eq!(f[44], 60);
        assert!(f[2 * 7 + 6] == 60 && (0..6).all(|n| f[2 * 7 + n] == 0), "минус во второй справа цифре");
        let f = temperature_frame(23, 60);
        assert!(f[7..14].iter().all(|&v| v == 0), "без минуса вторая цифра пустая");
        assert!(f[14] == 60 && f[21] == 60);
    }

    #[test]
    fn lamp_commands() {
        assert_eq!(lamp_command("Джарвис включи ночник"), Some((Lamp::Night, true)));
        assert_eq!(lamp_command("gratis Включи ночник."), Some((Lamp::Night, true)));
        assert_eq!(lamp_command("Эй, Jarvis, включи, пожалуйста, ночной свет."), Some((Lamp::Night, true)));
        assert_eq!(lamp_command("Включи ночной режим"), None);
        assert_eq!(lamp_command("Не включи ночник"), None);
        assert_eq!(lamp_command("включи лава лампу"), Some((Lamp::Lava, true)));
        assert_eq!(lamp_command("Включи лава-лампу"), Some((Lamp::Lava, true)));
        assert_eq!(lamp_command("включи лавалампу"), Some((Lamp::Lava, true)));
        assert_eq!(lamp_command("выключи ночник"), Some((Lamp::Night, false)));
        assert_eq!(lamp_command("зажги свечу"), Some((Lamp::Candle, true)));
        assert_eq!(lamp_command("включи свет в зале"), None);
        assert_eq!(lamp_command("включи лампу"), None);
    }

    #[test]
    fn sensor_samples_twice_per_second_and_keeps_last_level_on_error() {
        let path = std::env::temp_dir().join(format!("jarvis-lux-{}", crate::settings::rand_hex(6)));
        let start = Instant::now();
        let mut sensor = Ambient::none();
        assert_eq!(sensor.factor(start), 1.0);
        sensor.path = Some(path.clone());
        std::fs::write(&path, "0.00\n").unwrap();
        assert_eq!(sensor.factor(start), DARK_FACTOR);
        std::fs::write(&path, "210\n").unwrap();
        assert_eq!(sensor.factor(start + Duration::from_millis(499)), DARK_FACTOR);
        assert_eq!(sensor.factor(start + Duration::from_millis(500)), DARK_FACTOR);
        assert_eq!(sensor.lux(), Some(210.));
        let level = sensor.factor(start + Duration::from_millis(750));
        assert!(level > DARK_FACTOR && level < 0.1);
        std::fs::remove_file(&path).unwrap();
        assert!(sensor.factor(start + Duration::from_secs(1)) > level);
        assert_eq!(sensor.lux(), None);
        assert_eq!(sensor.factor(start + Duration::from_secs(4)), 1.0);
    }

    #[test]
    fn darkness_dims_quickly_and_brightening_is_gradual() {
        let mut sensor = Ambient::none();
        let start = Instant::now();
        sensor.adjust(start, 300.);
        sensor.adjust(start, 0.);
        for frame in 1..=80 {
            let at = start + Duration::from_millis(25 * frame);
            let prev = sensor.k.unwrap();
            sensor.advance(at);
            if frame % 20 == 0 { sensor.adjust(at, 0.); }
            let delta = prev - sensor.k.unwrap();
            assert!(delta > 0.0 && delta < 0.02);
        }
        assert_eq!(sensor.k, Some(DARK_FACTOR));
        assert!(sensor.fade.is_none());
        let next = start + Duration::from_millis(2500);
        sensor.adjust(next, 1.45);
        assert!(sensor.fade.is_none());
        sensor.adjust(next, 300.);
        assert_eq!(sensor.next_frame(next), Duration::from_millis(25));
        sensor.advance(next + Duration::from_millis(1500));
        assert!((0.5..0.51).contains(&sensor.k.unwrap()));
        sensor.advance(next + Duration::from_secs(3));
        assert_eq!(sensor.k, Some(1.0));
    }

    #[test]
    fn ambient_has_sample_only_after_reading() {
        let mut sensor = Ambient::none();
        assert!(!sensor.has_sample());
        sensor.adjust(Instant::now(), 120.0);
        assert!(sensor.has_sample());
    }

    #[test]
    fn discover_enables_disabled_intensity_sensor() {
        let dir = std::env::temp_dir().join(format!("jarvis-iio-{}", crate::settings::rand_hex(6)));
        let dev = dir.join("device1");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("in_intensity_input"), "12.0\n").unwrap();
        std::fs::write(dev.join("in_intensity_en"), "0\n").unwrap();
        let sensor = Ambient::discover_in(&dir);
        assert!(sensor.available());
        assert_eq!(std::fs::read_to_string(dev.join("in_intensity_en")).unwrap().trim(), "1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn darkness_dims_and_daylight_does_not() {
        assert_eq!(lux_factor(0.0), DARK_FACTOR);
        assert_eq!((midi_dim(lux_factor(0.0), true) * 255.).round(), 28.);
        assert_eq!(midi_dim(DARK_FACTOR, false), DARK_FACTOR);
        assert_eq!(midi_dim(lux_factor(1.45), true), DARK_FACTOR + 0.10);
        assert_eq!(midi_dim(0.25, true), 0.25);
        assert_eq!(midi_dim(1.0, true), 1.0);
        assert!((0.08..0.10).contains(&lux_factor(1.45)));
        assert_eq!(lux_factor(150.0), 1.0);
        assert!(lux_factor(300.0) > 0.99);
        assert!(lux_factor(5.0) < lux_factor(50.0));
    }

    #[test]
    fn brightness_calibration_endpoints_midpoint_and_clamps() {
        use crate::settings::BrightnessCalibration;
        let cal = BrightnessCalibration { dark: Some(2.0), bright: Some(50.0) };
        assert_eq!(calibrated_factor(0.0, cal), 0.01);
        assert_eq!(calibrated_factor(2.0, cal), 0.01);
        assert_eq!(calibrated_factor(50.0, cal), 1.0);
        assert_eq!(calibrated_factor(500.0, cal), 1.0);
        // Середина по логарифму между точками — середина шкалы.
        let mid = ((3.0_f64.ln() + 51.0_f64.ln()) / 2.0).exp_m1();
        assert!((calibrated_factor(mid, cal) - 0.505).abs() < 1e-9);
        let mut prev = 0.0;
        for raw in [2.0, 3.0, 5.0, 10.0, 20.0, 50.0] {
            let value = calibrated_factor(raw, cal);
            assert!(value > prev, "{raw}: {value} <= {prev}");
            prev = value;
        }
        // Датчик, который в комнате с лампой видит меньше двух единиц, тоже калибруется.
        let low = BrightnessCalibration { dark: Some(0.0), bright: Some(1.7) };
        assert!(low.valid());
        assert_eq!(calibrated_factor(1.7, low), 1.0);
    }

    #[test]
    fn invalid_or_partial_calibration_falls_back_to_default_scale() {
        use crate::settings::BrightnessCalibration;
        for cal in [
            BrightnessCalibration::default(),
            BrightnessCalibration { dark: Some(1.0), bright: None },
            BrightnessCalibration { dark: None, bright: Some(100.0) },
            BrightnessCalibration { dark: Some(10.0), bright: Some(20.0) },
            BrightnessCalibration { dark: Some(0.0), bright: Some(0.2) },
            BrightnessCalibration { dark: Some(-1.0), bright: Some(100.0) },
        ] {
            assert_eq!(calibrated_factor(5.0, cal), lux_factor(5.0), "{cal:?}");
        }
        assert!(!BrightnessCalibration { dark: Some(10.0), bright: Some(20.0) }.valid());
    }

    #[test]
    fn own_swipe_and_lava_light_up() {
        let s = own_swipe(true);
        assert_eq!(s.frames.len(), 30);
        for second in 0..400 {
            let (now, next) = (lava(f64::from(second)), lava(f64::from(second) + 0.05));
            let bright = now.map(|px| px.into_iter().fold(0.0, f64::max));
            assert!(bright.iter().all(|&v| v > 0.35) && bright.iter().any(|&v| v > 0.8), "{second} с: {bright:?}");
            assert!(now.iter().flatten().zip(next.iter().flatten()).all(|(a, b)| (a - b).abs() < 0.05), "течёт без рывков");
        }
        let f = ringing_frame(0.3, None);
        assert!(f.iter().any(|&v| v > 30));
    }
}
