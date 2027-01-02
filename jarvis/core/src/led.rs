//! Подсветка через /sys/class/leds: светодиоды с цветом в имени («micro:red:ring1») группируются по цвету.
//! Перед своим режимом запоминаем, что горело у Алисы, и потом возвращаем как было.
//!
//! Кольцо живое: «слушаю» — белый свет загорается сразу и дышит; «думаю» — бирюзовый огонёк бежит
//! по кругу; «говорю» — фиолетовый свет вспыхивает в такт голосу.

#[path = "led_station2.rs"]
mod station2;
#[path = "led_station3.rs"]
mod station3;
#[path = "led_ambilight.rs"]
mod rear;

use crate::led_scene::Lamp;
use crate::settings::{LedSettings, MusicLedMode};
use crate::stopwatch::Light as StopwatchLight;
use std::{
    collections::{BTreeMap, HashMap},
    f64::consts::PI,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Mode {
    #[default]
    Off,
    Listening,
    Thinking,
    Speaking,
    Alarm,
    Error,
    Bluetooth,
}

impl Mode {
    // Уведомления и сопряжение по-прежнему занимают кольцо. При разговоре с
    // включённым ночником состояние ассистента видно на переднем дисплее.
    /// Подсветка музыки на кольце идёт и пока Джарвис говорит: голос её не прерывает.
    fn keeps_music_lights(self) -> bool {
        matches!(self, Mode::Off | Mode::Speaking)
    }

    fn allows_lamp(self) -> bool {
        matches!(self, Mode::Off | Mode::Listening | Mode::Thinking | Mode::Speaking)
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => "",
            Mode::Listening => "listening",
            Mode::Thinking => "thinking",
            Mode::Speaking => "speaking",
            Mode::Alarm => "alarm",
            Mode::Error => "error",
            Mode::Bluetooth => "bluetooth",
        }
    }
}

#[path = "led_plugin_ring.rs"]
mod plugin_ring;
pub(crate) use plugin_ring::{MAX_TTL_MS, MIN_TTL_MS, plugin_ring_capabilities, plugin_ring_frame, plugin_ring_release};
#[cfg(all(test, unix))]
pub(crate) use tests::{plum_fixture, cleanup_plum_fixture};

struct Chan {
    path: PathBuf,
    color: String, // red | green | blue | white; у часов — имя сегмента
    color_idx: usize,
    max: i64,
    group: usize,
    last: i64,
    trig: String, // штатный триггер ядра (Лайт 2: led_ring_fb), пока кольцом управляет Джарвис — «none»
}

type Rgbw = [f64; 4];

pub struct ClockReading {
    pub hh:u8, pub mm:u8, pub brightness:u8, pub dot:Option<usize>, pub timer:bool, pub preview:bool,
    pub auto_ceiling: u8,
    pub timer_elapsed: Option<Duration>,
}
type ClockSource = Box<dyn Fn() -> Option<ClockReading> + Send + Sync>;

#[derive(Clone, Copy)]
struct Palette {
    listening: Rgbw,
    thinking: Rgbw,
    speaking: Rgbw,
    alarm: Rgbw,
    error: Rgbw,
    bluetooth: Rgbw,
}

impl Palette {
    fn get(&self, m: Mode) -> Rgbw {
        match m {
            Mode::Listening => self.listening,
            Mode::Thinking => self.thinking,
            Mode::Speaking => self.speaking,
            Mode::Alarm => self.alarm,
            Mode::Error => self.error,
            Mode::Bluetooth => self.bluetooth,
            Mode::Off => [0.0; 4],
        }
    }

    fn set(&mut self, m: Mode, c: Rgbw) {
        match m {
            Mode::Listening => self.listening = c,
            Mode::Thinking => self.thinking = c,
            Mode::Speaking => self.speaking = c,
            Mode::Alarm => self.alarm = c,
            Mode::Error => self.error = c,
            Mode::Bluetooth => self.bluetooth = c,
            Mode::Off => {}
        }
    }
}

fn color_idx(name: &str) -> usize {
    match name {
        "red" => 0,
        "green" => 1,
        "blue" => 2,
        _ => 3,
    }
}

const VOLUME_FRAME_INTERVAL: Duration = Duration::from_millis(20);
/// Яркость цифр часов на дисплее Миди в процентах кадра (≈ gamma_brightness(0.6)).
const CLOCK_PCT: u8 = 33;
/// Яркость красной кнопки при выключенном микрофоне: заметно, но не слепит.
const MUTED_LOGO: f64 = 0.6;
const VOLUME_TRANSITION: Duration = Duration::from_millis(220);
const VOLUME_FADE_START: Duration = Duration::from_millis(1200);
const VOLUME_END: Duration = Duration::from_millis(1900);
// Число громкости прошивки Алисы, замер на Миди: секунду горит, за 0,36 с гаснет.
// Наше число поверх неё живёт столько же, иначе цифры мигают.
const ALICE_VOLUME_FADE_START: Duration = Duration::from_millis(1000);
const ALICE_VOLUME_END: Duration = Duration::from_millis(1400);
const ALICE_VOLUME_REDRAW: Duration = Duration::from_millis(3500);

#[derive(Clone, Copy)]
struct VolumeFlash {
    from: f64,
    to: f64,
    started: Instant,
    /// Когда начинает гаснуть и когда гаснет совсем.
    fade: (Duration, Duration),
}

impl VolumeFlash {
    fn new(level: f64, previous: Option<Self>, now: Instant) -> Self {
        let to = level.clamp(0.0, 10.0);
        let from = previous.and_then(|flash| flash.sample(now)).map_or(to, |(level, _)| level);
        Self { from, to, started: now, fade: (VOLUME_FADE_START, VOLUME_END) }
    }

    fn sample(self, now: Instant) -> Option<(f64, f64)> {
        let elapsed = now.saturating_duration_since(self.started);
        let (fade_start, end) = self.fade;
        if elapsed >= end {
            return None;
        }
        let ease = |t: f64| {
            let t = t.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let blend = ease(elapsed.as_secs_f64() / VOLUME_TRANSITION.as_secs_f64());
        let fade = ease(
            elapsed.saturating_sub(fade_start).as_secs_f64() / (end - fade_start).as_secs_f64(),
        );
        let level = self.from + (self.to - self.from) * blend;
        // загорается сразу, гаснет плавно
        let opacity = 1.0 - fade;
        Some((level, opacity))
    }
}

struct St {
    palette: Palette,
    matrix: ColorMatrix,
    style: String,
    preview_style: Option<String>,
    bright_k: f64,
    catalog: crate::led_pattern::LedCatalog,
    off: bool,
    stopped: bool,
    chans: Vec<Chan>,
    mini1: Option<crate::mini1::Ring>,
    station2: Option<station2::Panel>,
    station3: Option<station3::Screen>,
    clock: Vec<Chan>, // сегменты LED-часов (Мини 3 / Миди / Мини 2): у них своя анимация
    clock_one_based: bool,
    saved: HashMap<PathBuf, i64>,
    idle_overlay: Option<Vec<i64>>,
    mode: Mode,
    until: Option<Instant>,
    groups: usize,
    since: Instant,
    level: f64,
    target: f64,
    hear: f64,
    hear_t: f64,
    frames: u64,
    lvl_at: Instant,
    phase: Mode,
    doa: Option<(f64, Instant)>,
    muted: bool,
    vol_flash: Option<VolumeFlash>,
    /// Куда шагнула громкость: +1 — число справа, −1 — слева (как у Алисы), 0 — по центру справа.
    vol_dir: i64,
    clock_fn: Option<ClockSource>,
    /// Глазки на дисплее Миди в состояниях Джарвиса.
    eyes: bool,
    /// Вместо глазок — волна из тирешек, как в 0.10.39.
    wave: bool,
    /// Кольцо под музыку, громкость и смену трека рисует прошивка Алисы: Джарвис их не трогает.
    firmware: bool,
    /// Играет музыка самой Алисы: кольцо в это время занято её анимацией.
    firmware_music: bool,
    /// После числа громкости прошивка ещё раз гасит дисплей: до этого момента перерисовываем чаще.
    redraw_until: Option<Instant>,
    /// Настроение, которое Джарвис сейчас показывает подсветкой.
    mood: Option<MoodShow>,
    /// Яркость часов и кольца по освещённости комнаты.
    ambient: crate::led_scene::Ambient,
    auto_dim: bool,
    /// Ночник, лава-лампа или свеча: кольцо и кнопка, пока не выключат.
    lamp: Option<crate::led_scene::LampShow>,
    /// Кнопка «подсветка» Orion: тёплое свечение задних зон, пока станция молчит.
    backlight: bool,
    rear: rear::Output,
    /// Разовая анимация кольца: смах трека, погода, отсчёт таймера.
    ring_clip: Option<crate::led_scene::RingClip>,
    /// Температура на дисплее, пока идёт анимация погоды.
    weather: Option<(i32, Instant)>,
    stopwatch: Option<StopwatchLight>,
    /// Сколько осталось до ближайшего таймера на кольце.
    countdown_fn: Option<CountdownSource>,
    countdown_at: Option<Instant>,
    /// Текущее приглушение по освещённости (1 — как есть).
    dim: f64,
    /// До какого момента штатная Алиса владеет кольцом (в режиме Off не перезаписываем кадр).
    alice_active_until: Option<Instant>,
    midi: Midi,
}

type CountdownSource = Box<dyn Fn() -> Option<Duration> + Send + Sync>;

#[derive(Clone, Copy)]
struct MoodShow {
    mood: crate::led_face::Mood,
    start: Instant,
    until: Instant,
}

#[derive(Default)]
struct Midi {
    /// Сегментные часы Мини 3. Во время диалога число Алисы занимает только часы, без кольца.
    mini3: bool,
    lite2: bool,
    mini3_volume: Option<VolumeFlash>,
    ring: Option<crate::led_midi::Strip<{ crate::led_midi::RING }>>,
    logo: Option<crate::led_midi::Strip<{ crate::led_midi::LOGO }>>,
    display: Option<crate::led_midi::Display>,
    /// Разовая анимация Алисы на часах и кольце Мини 2.
    show: Option<crate::led_mini2::Show>,
    /// Мини 2: в разговоре и для настроений на часах глазки Джарвиса вместо анимаций прошивки.
    mini2_eyes: bool,
    music: Option<crate::led_midi::MusicLook>,
    orion_playing: bool,
    meter: crate::music_meter::Meter,
    lights: crate::led_midi::Lights,
    rhythm: crate::led_midi::Rhythm,
    spectrum: crate::led_spectrum::Spectrum,
    colors: [crate::led_midi::Rgb; 3],
    brightness: f64,
    events: HashMap<String, crate::led_midi::EventClip>,
    equalizer: crate::led_midi::Equalizer,
    face: crate::led_face::Face,
    halo: crate::led_face::Halo,
    /// Что показывает лицо и с какого момента — чтобы глаза открывались заново при смене.
    expression: Option<(crate::led_face::Expression, Instant)>,
    tick: Option<Instant>,
    /// Эквалайзер доигрывает падение и после музыки — с последним стилем и яркостью.
    eq_k: f64,
    /// Плавная смена картинки дисплея: громкость ↔ глазки ↔ эквалайзер ↔ часы.
    xfade: Xfade,
    // До выхода из Mode::Alarm не показываем волны будильника после остановки таймера.
    timer_signal: bool,
    title: Option<crate::led_midi::TrackTitle>,
    /// Короткий показ на часах: текст плагина или температура.
    note: Option<ClockNote>,
    /// На дисплее отсчёт таймера самой Алисы (#291).
    alice_timer: bool,
    playback: PlaybackDisplayState,
    /// Местное время для часов, которые рисует прошивка: по нему видно, что минута сменилась.
    wall_fn: Option<Box<dyn Fn() -> (u8, u8) + Send + Sync>>,
    /// Время, которое было на часах прошивки, когда начался разговор, и пишет ли она ноль перед часом.
    saved_minute: Option<(u8, u8, bool)>,
    /// С какого момента часы Джарвиса выключены (см. `read_clock`).
    hidden_since: std::cell::Cell<Option<Instant>>,
    /// Последний кадр кольца и кнопки музыки — чтобы при остановке они гасли плавно.
    music_last: Option<([crate::led_midi::Rgb; crate::led_midi::RING], [crate::led_midi::Rgb; crate::led_midi::LOGO])>,
    /// A validated Plum sysfs overlay only; no ownership of clocks or mute LEDs.
    plum_owned: bool,
    plugin_ring: plugin_ring::Ring,
    plum_retry_at: Option<Instant>,
    /// Штатный звонок будильника и таймера на кольце (загружается при первом звонке).
    logo_pattern: Option<Arc<crate::led_pattern::LedPattern>>,
    ringing: Option<Option<Arc<crate::led_pattern::LedPattern>>>,
    /// Что сейчас на кольце: при смене — плавный переход, а не рывок.
    ring_kind: Option<u8>,
}

/// Короткий показ ждёт свободных часов не дольше этого, потом он уже не нужен.
const NOTE_WAIT: Duration = Duration::from_secs(30);

/// Короткий показ на часах. Время показа идёт с первого видимого кадра: пока часы заняты
/// громкостью, таймером или разговором, показ ждёт.
struct ClockNote {
    text: crate::led_midi::TrackTitle,
    lasts: Duration,
    shown: Option<Instant>,
    expires: Instant,
}

impl ClockNote {
    fn alive(&self, now: Instant) -> bool {
        self.shown.map_or(now < self.expires, |at| now < at + self.lasts)
    }

    /// Кадр показа; первый кадр запускает его время и строку с начала.
    fn frame(&mut self, now: Instant, level: u8) -> Option<crate::led_midi::Frame> {
        if !self.alive(now) { return None; }
        if self.shown.is_none() {
            self.shown = Some(now);
            self.text.restart(now);
        }
        Some(self.text.frame(now, level))
    }
}

/// Часы заняты своим: таймер, секундомер, превью, звонок. Погашенные часы показ не зажигает.
fn note_clock_busy(r: &ClockReading) -> bool {
    r.brightness == 0 || r.timer || r.preview || r.timer_elapsed.is_some()
}

struct PlaybackDisplay {
    progress: crate::music::PlaybackProgress,
    updated_at: Instant,
    cycle_start: Instant,
    scroll: Option<crate::led_midi::TrackTitle>,
}

struct PlaybackDisplayState {
    style: crate::music::PluginDisplayMode,
    active: Option<PlaybackDisplay>,
    last_drawn: Option<crate::led_midi::ClockView>,
}

impl Default for PlaybackDisplayState {
    fn default() -> Self {
        Self {
            style: crate::music::PluginDisplayMode::default(),
            active: None,
            last_drawn: None,
        }
    }
}

impl PlaybackDisplayState {
    fn style_override(&self) -> Option<crate::music::PluginDisplayMode> {
        self.active.as_ref().and_then(|pd| pd.progress.style_override)
    }

    fn effective_style(&self) -> crate::music::PluginDisplayMode {
        self.style_override().unwrap_or(self.style)
    }

    fn has_custom_text(&self) -> bool {
        self.active.as_ref().is_some_and(|pd| pd.progress.text.is_some())
    }

    /// Текст от плагина бежит строкой: часы надо перерисовывать чаще раза в секунду.
    fn scrolls(&self) -> bool {
        self.has_custom_text() && self.active.as_ref().and_then(|pd| pd.scroll.as_ref()).is_some_and(|s| s.scrolls())
    }

    fn view(&self, style: crate::music::PluginDisplayMode, now: Instant) -> Option<crate::led_midi::ClockView> {
        let pd = self.active.as_ref()?;
        if let Some(text) = pd.progress.text.as_deref() {
            // Длинный текст бежит строкой на всех часах, а не обрезается до четырёх знаков.
            if let Some(scroll) = pd.scroll.as_ref().filter(|s| s.scrolls()) {
                return Some(crate::led_midi::ClockView::Text(scroll.mask(now)));
            }
            return crate::led_midi::text_digits_mask(text).map(crate::led_midi::ClockView::Text);
        }
        let eff_style = pd.progress.style_override.unwrap_or(style);
        let dt = now.saturating_duration_since(pd.updated_at).as_secs_f64().min(2.0);
        let mut p = pd.progress.clone();
        p.pos = if p.dur > 0.0 { (p.pos + dt).min(p.dur) } else { p.pos + dt };
        if let Some(tp) = p.total_pos {
            p.total_pos = Some(p.total_dur.map_or(tp + dt, |td| (tp + dt).min(td)));
        }
        let since = now.saturating_duration_since(pd.cycle_start);
        let show_chapter = p.show_chapter.unwrap_or(true);
        crate::led_midi::progress_view(eff_style, &p, show_chapter, since)
    }

    fn frame(
        &mut self,
        style: crate::music::PluginDisplayMode,
        level: u8,
        dot: Option<usize>,
        now: Instant,
    ) -> Option<crate::led_midi::Frame> {
        let view = self.view(style, now)?;
        self.last_drawn = Some(view);
        let scroll = self.active.as_ref().and_then(|pd| pd.scroll.as_ref()).map(|t| (t, now));
        Some(crate::led_midi::progress_frame(view, level, dot, true, scroll))
    }
}

/// Что сейчас на дисплее — смена источника идёт через плавный переход.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Shown {
    Volume,
    Weather,
    Note,
    Ringing,
    Face,
    Equalizer,
    TrackTitle,
    Progress,
    Clock,
}

const XFADE: f64 = 0.4;

#[derive(Default)]
struct Xfade {
    kind: Option<Shown>,
    last: Option<crate::led_midi::Frame>,
    from: Option<(crate::led_midi::Frame, Instant)>,
}

impl Xfade {
    /// Кадр через переход: при смене источника старая картинка растворяется в новой.
    /// `clock` — с чего начинать, если раньше на дисплее были штатные часы.
    fn blend(&mut self, kind: Shown, frame: crate::led_midi::Frame, clock: Option<crate::led_midi::Frame>, now: Instant) -> crate::led_midi::Frame {
        if self.kind != Some(kind) {
            let start = self.last.or(if self.kind.is_none() { clock } else { None });
            // громкость появляется резко, всё остальное перетекает
            self.from = start.filter(|_| kind != Shown::Volume).map(|f| (f, now));
            self.kind = Some(kind);
        }
        let out = match self.from {
            Some((from, at)) => {
                let x = (now.saturating_duration_since(at).as_secs_f64() / XFADE).clamp(0.0, 1.0);
                if x >= 1.0 {
                    self.from = None;
                    frame
                } else {
                    let s = x * x * (3.0 - 2.0 * x);
                    std::array::from_fn(|i| (f64::from(from[i]) * (1.0 - s) + f64::from(frame[i]) * s).round() as u8)
                }
            }
            None => frame,
        };
        self.last = Some(out);
        out
    }

    fn forget(&mut self) {
        *self = Self::default();
    }
}

impl Midi {
    /// Only feed the analyzer when bars were requested. A switch to clock
    /// or title discards the old peaks; a real pause lets them decay.
    fn eq_frame(&mut self, sound: Option<&crate::music_meter::Sound>) -> Option<crate::led_midi::Frame> {
        use crate::music::PluginDisplayMode::Bars;
        if let Some(look) = self.music {
            if look.display != Bars {
                self.equalizer = Default::default();
                return None;
            }
            self.eq_k = look.brightness.clamp(5, 100) as f64 / 100.0;
        } else if !self.equalizer.active() {
            return None;
        }
        let frame = self.equalizer.frame(Bars, sound?);
        let playing = self.music.is_some() && self.equalizer.quiet_for() < 2.0;
        (playing || self.equalizer.active()).then(|| frame.map(|v| (f64::from(v) * self.eq_k).round() as u8))
    }

    /// Кольцо или кнопка ещё плавно меняют картинку.
    fn fading(&self) -> bool {
        self.ring.as_ref().is_some_and(|s| s.fading()) || self.logo.as_ref().is_some_and(|s| s.fading())
    }

    fn restore_lights(&mut self) {
        if let Some(ring) = &mut self.ring {
            ring.restore();
        }
        if let Some(logo) = &mut self.logo {
            logo.restore();
        }
        self.brightness = 0.0;
        self.lights = crate::led_midi::Lights::default();
        self.music_last = None;
    }

    fn yield_lights(&mut self) {
        if let Some(ring) = &mut self.ring {
            ring.yield_to_system();
        }
        if let Some(logo) = &mut self.logo {
            logo.yield_to_system();
        }
        self.brightness = 0.0;
        self.lights = crate::led_midi::Lights::default();
        self.music_last = None;
        self.ring_kind = None;
    }

    fn music_active(&self) -> bool {
        self.music.is_some() || self.brightness > 0.004 || self.equalizer.active()
    }

    fn switch_display_mode(&mut self, previous: Mode, mode: Mode) {
        use crate::led_midi::Owner;
        if mode != Mode::Off {
            self.play_event(mode.name(), Owner::Mode(mode));
        }
        // При прямой смене клипа новый владелец сохраняет исходный снимок часов.
        if let Some(display) = &mut self.display {
            display.stop(Owner::Mode(previous));
        }
    }

    /// Анимация события на дисплее. Для состояний (слушаю, думаю, говорю) клип с повтором
    /// крутится, пока состояние не сменится; без повтора — играет один раз.
    fn play_event(&mut self, id: &str, owner: crate::led_midi::Owner) -> bool {
        let (Some(display), Some(event)) = (&mut self.display, self.events.get(id)) else { return false };
        let duration = if event.repeat && owner != crate::led_midi::Owner::Event {
            Duration::from_secs(600)
        } else if event.repeat {
            event.clip.duration().max(Duration::from_secs(3))
        } else {
            event.clip.duration()
        };
        display.play(event.clip.clone(), duration, owner)
    }
}

#[derive(Clone, Copy, Debug)]
struct ColorMatrix([[f64; 3]; 3]);

impl Default for ColorMatrix {
    fn default() -> Self {
        Self([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])
    }
}

impl ColorMatrix {
    fn is_identity(&self) -> bool {
        const ID: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        self.0
            .iter()
            .zip(ID)
            .all(|(row, id_row)| row.iter().zip(id_row).all(|(a, b)| (a - b).abs() < 1e-9))
    }

    fn parse(raw: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(raw).ok()?;
        let rows = v.get("matrix")?.as_array()?;
        if rows.len() != 3 {
            return None;
        }
        let mut m = [[0.0f64; 3]; 3];
        for (i, row) in rows.iter().enumerate() {
            let cols = row.as_array()?;
            if cols.len() != 3 {
                return None;
            }
            for (j, val) in cols.iter().enumerate() {
                let x = val.as_f64()?;
                if !x.is_finite() {
                    return None;
                }
                m[i][j] = x;
            }
        }
        Some(Self(m))
    }

    fn apply(&self, r: f64, g: f64, b: f64) -> (f64, f64, f64) {
        const GAMMA: f64 = 2.2;
        let (r, g, b) = (r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0));
        if self.is_identity() {
            return (r, g, b);
        }
        let (lr, lg, lb) = (r.powf(GAMMA), g.powf(GAMMA), b.powf(GAMMA));
        let m = &self.0;
        let mut or = (m[0][0] * lr + m[0][1] * lg + m[0][2] * lb).max(0.0);
        let mut og = (m[1][0] * lr + m[1][1] * lg + m[1][2] * lb).max(0.0);
        let mut ob = (m[2][0] * lr + m[2][1] * lg + m[2][2] * lb).max(0.0);
        let peak = or.max(og).max(ob);
        if peak > 1.0 {
            or /= peak;
            og /= peak;
            ob /= peak;
        }
        (or.powf(1.0 / GAMMA), og.powf(1.0 / GAMMA), ob.powf(1.0 / GAMMA))
    }
}

fn shell_color_from_serial(serial: &str) -> Option<&'static str> {
    let b = serial.trim().as_bytes();
    if b.len() == 14 {
        return match b[13] {
            b'G' => Some("gray"),
            b'T' => Some("cyan"),
            b'R' => Some("red"),
            b'B' => Some("blue"),
            b'E' => Some("beige"),
            b'Y' => Some("yellow"),
            b'N' => Some("pink"),
            b'K' => Some("black"),
            b'W' => Some("white"),
            b'C' => Some("copper"),
            b'Z' => Some("green"),
            b'V' => Some("violet"),
            _ => None,
        };
    }
    if b.len() >= 2 && b[0] == b'L' {
        return match b[1] {
            b'B' => Some("beige"),
            b'G' => Some("green"),
            b'K' => Some("pink"),
            b'P' => Some("purple"),
            b'R' => Some("red"),
            b'Y' => Some("yellow"),
            _ => None,
        };
    }
    None
}

fn extract_serial_from_cmdline(cmdline: &str) -> Option<&str> {
    cmdline.split_whitespace().find_map(|tok| {
        tok.strip_prefix("androidboot.serialno=")
            .or_else(|| tok.strip_prefix("androidboot.deviceid="))
    })
}

fn load_color_matrix_from(
    cmdline: &str,
    dt_model: Option<&str>,
    quasar_cfg: Option<&str>,
    ledconfigs_dir: &Path,
) -> ColorMatrix {
    let Some(serial) = extract_serial_from_cmdline(cmdline) else {
        return ColorMatrix::default();
    };
    let Some(color_name) = shell_color_from_serial(serial) else {
        return ColorMatrix::default();
    };
    let b = serial.trim().as_bytes();
    let is_cucumber = dt_model
        .is_some_and(|m| m.trim_matches(['\0', ' ', '\n', '\r']).starts_with("Yandex Cucumber"));
    let is_legacy_lite_serial = b.len() != 14 && b.len() >= 2 && b[0] == b'L';
    if is_cucumber || !is_legacy_lite_serial {
        let cfg_enabled = quasar_cfg
            .is_some_and(|cfg| cfg.contains("colorCorrection") || cfg.contains("ledconfigs"));
        if !cfg_enabled {
            return ColorMatrix::default();
        }
    }
    let path = ledconfigs_dir.join(format!("{color_name}.json"));
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| ColorMatrix::parse(&s))
        .unwrap_or_default()
}

fn load_color_matrix() -> ColorMatrix {
    let Ok(cmdline) = std::fs::read_to_string("/proc/cmdline") else {
        return ColorMatrix::default();
    };
    let dt_model = std::fs::read_to_string("/proc/device-tree/model").ok();
    let quasar_cfg = std::fs::read_to_string("/system/vendor/quasar/quasar.cfg").ok();
    load_color_matrix_from(
        &cmdline,
        dt_model.as_deref(),
        quasar_cfg.as_deref(),
        Path::new("/system/vendor/quasar/ledconfigs"),
    )
}

/// Канал задней эмбиентной подсветки Orion (`orion:*:ambilight*`).
fn is_ambilight(path: &std::path::Path) -> bool {
    path.as_os_str().as_encoded_bytes().windows(9).any(|w| w == b"ambilight")
}

pub fn gamma_brightness(v: f64, max: i64) -> i64 {
    if v <= 0.0 || max <= 0 {
        return 0;
    }
    let scaled = (v.clamp(0.0, 1.0).powf(2.2) * max as f64).round() as i64;
    if v > 0.004 && scaled == 0 {
        1
    } else {
        scaled.min(max)
    }
}

// Apply the minimum PWM to the pixel, not each component. For example, a
// dim orange [0.05, 0.019, 0.005] used to turn into white [1, 1, 1].
pub(crate) fn rgb_pwm(rgb: [f64; 3]) -> [u8; 3] {
    let peak = rgb.into_iter().fold(0.0, f64::max);
    let level = gamma_brightness(peak, 255);
    if level == 0 { return [0; 3]; }
    rgb.map(|channel| ((channel / peak).powf(2.2) * level as f64).round() as u8)
}

// The RGB framebuffer applies gamma after dimming. A minimum intended for
// white clock segments would quantize most ring colours to zero.
fn is_pro_light(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    (n.starts_with("pickle") || n.starts_with("mini3pro") || n.starts_with("mini3_pro"))
        && ["ring", "logo", "clock"].iter().any(|part| n.contains(part)) && !n.contains("sync")
}

#[test]
fn pro_light_nodes_skip_sync_and_mute() {
    assert!(is_pro_light("pickle:red:ring0"));
    assert!(is_pro_light("mini3pro:clock-a1"));
    assert!(!is_pro_light("pickle:sync:clock-0"));
    assert!(!is_pro_light("pickle:red:mute"));
}

// The Lite 2 has exactly three separately controllable RGB groups. Do not
// generalize the prefix to clocks, mute LEDs or unknown board revisions.
fn plum_channel(name: &str) -> Option<(usize, usize)> {
    let (color, ring) = name.strip_prefix("plum:")?.split_once(':')?;
    let channel = match color { "red"=>0, "green"=>1, "blue"=>2, _=>return None };
    let group = match ring { "ring1"=>0, "ring2"=>1, "ring3"=>2, _=>return None };
    Some((group, channel))
}

// Keep accents on *every* virtual pixel (24 Midi positions -> 3 Plum zones).
// A peak/RMS blend keeps a single kick visible while smooth sustained tones
// retain their brightness. The original music engine still determines colour.
fn plum_project(pixels: &[crate::led_midi::Rgb; crate::led_midi::RING]) -> [crate::led_midi::Rgb; 3] {
    const WIDTH: usize = crate::led_midi::RING / 3;
    std::array::from_fn(|group| std::array::from_fn(|color| {
        let zone = &pixels[group*WIDTH..(group+1)*WIDTH];
        let peak = zone.iter().map(|p| p[color]).fold(0., f64::max);
        let rms = (zone.iter().map(|p| p[color].powi(2)).sum::<f64>() / WIDTH as f64).sqrt();
        (0.62*peak + 0.38*rms).clamp(0., 1.)
    }))
}

fn ring_factor(dim: f64, lamp: bool) -> f64 {
    dim.clamp(if lamp { 0.35 } else { 0.26 }, 1.0)
}

/// В темноте автояркость опускается почти до нуля. Для часов это нужно, а разговор и громкость должны
/// остаться видны (#153): RGB-каналы умножаются до гаммы, сегменты часов — после.
const ACTIVE_RING_DIM: f64 = 0.6;
const ACTIVE_CLOCK_DIM: f64 = 0.12;

fn active_dim(dim: f64, floor: f64, active: bool) -> f64 {
    if active { dim.max(floor) } else { dim }
}

#[test]
fn dialog_stays_visible_in_the_dark() {
    let dark = crate::led_scene::DARK_FACTOR;
    assert_eq!(active_dim(dark, ACTIVE_RING_DIM, false), dark);
    // яркость 45 % из #153: было 0–1 из 255, при пороге 0,45 — 7–8, и кольцо всё ещё еле видно
    let ring = gamma_brightness(0.45 * active_dim(dark, ACTIVE_RING_DIM, true), 255);
    assert!((12..=20).contains(&ring), "{ring}");
    let segment = clock_brightness(0.72, 255, active_dim(dark, ACTIVE_CLOCK_DIM, true));
    assert!((10..=30).contains(&segment), "{segment}");
    assert_eq!(active_dim(1.0, ACTIVE_RING_DIM, true), 1.0);
}

fn clock_brightness(v: f64, max: i64, dim: f64) -> i64 {
    let raw = gamma_brightness(v, max);
    if raw == 0 { 0 } else { ((raw as f64 * dim).round() as i64).max(1) }
}

pub fn clock_digit_pos(seg: &str, one_based: bool) -> Option<usize> {
    let b = seg.trim_start_matches(['-', '_', ':']).as_bytes();
    if b.len() != 2 || b[0] != b'g' || !b[1].is_ascii_digit() {
        return None;
    }
    let d = (b[1] - b'0') as usize;
    if one_based {
        (1..=4).contains(&d).then(|| d - 1)
    } else {
        (d <= 3).then_some(d)
    }
}

/// 7-сегментная маска цифр HH:MM (`a..g` по 4 разрядам 0..3).
pub fn clock_digits_mask(hh: u8, mm: u8) -> [[bool; 7]; 4] {
    const DIGITS: [[bool; 7]; 10] = [
        [true, true, true, true, true, true, false],   // 0: a,b,c,d,e,f
        [false, true, true, false, false, false, false], // 1: b,c
        [true, true, false, true, true, false, true],   // 2: a,b,d,e,g
        [true, true, true, true, false, false, true],   // 3: a,b,c,d,g
        [false, true, true, false, false, true, true],  // 4: b,c,f,g
        [true, false, true, true, false, true, true],   // 5: a,c,d,f,g
        [true, false, true, true, true, true, true],    // 6: a,c,d,e,f,g
        [true, true, true, false, false, false, false], // 7: a,b,c
        [true, true, true, true, true, true, true],     // 8: a..g
        [true, true, true, true, false, true, true],    // 9: a,b,c,d,f,g
    ];
    let h = hh.min(99);
    let m = mm.min(59);
    [
        DIGITS[(h / 10) as usize],
        DIGITS[(h % 10) as usize],
        DIGITS[(m / 10) as usize],
        DIGITS[(m % 10) as usize],
    ]
}

fn firmware_digits(hh: u8, mm: u8, leading_zero: bool) -> [[bool; 7]; 4] {
    let mut mask = clock_digits_mask(hh, mm);
    if hh < 10 && !leading_zero {
        mask[0] = [false; 7];
    }
    mask
}

fn unix_now() -> Duration {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
}

/// Прошивка меняет минуту в начале минуты и рисует цифры поверх нашей анимации.
fn minute_edge(since_epoch: Duration) -> bool {
    let ms = since_epoch.as_millis() % 60_000;
    !(2_000..59_900).contains(&ms)
}

/// Цифры новой минуты прошивка пишет примерно через 0,9 с после её начала (замер на Мини 3, #234).
/// При обычном шаге в 40 мс они успевают мелькнуть, поэтому в эту секунду кадры идут чаще.
fn digits_wait(usual: Duration, since_epoch: Duration) -> Duration {
    let ms = since_epoch.as_millis() % 60_000;
    if (600..1_300).contains(&ms) { usual.min(Duration::from_millis(5)) } else { usual }
}

/// Сколько выключенные часы Джарвиса ещё гасят дисплей, прежде чем отдать его другой программе.
const HIDDEN_CLOCK_RELEASE: Duration = Duration::from_secs(10);

fn clock_seg_lit(seg: &str, one_based: bool, mask: &[[bool; 7]; 4]) -> Option<bool> {
    let b = seg.trim_start_matches(['-', '_', ':']).as_bytes();
    if b.len() != 2 || !b[1].is_ascii_digit() {
        return None;
    }
    let idx = b[0].to_ascii_lowercase().checked_sub(b'a')? as usize;
    if idx >= 7 {
        return None;
    }
    let d = (b[1] - b'0') as usize;
    let pos = if one_based {
        (1..=4).contains(&d).then(|| d - 1)?
    } else {
        (d <= 3).then_some(d)?
    };
    Some(mask[pos][idx])
}

/// Сегменты часов Plum: `a0..g3` (четыре разряда с нуля), как в 4-разрядном номере.
fn plum_segment_index(seg: &str) -> Option<usize> {
    match seg.as_bytes() {
        [part @ b'a'..=b'g', digit @ b'0'..=b'3'] => {
            Some(usize::from(digit - b'0') * 7 + usize::from(part - b'a'))
        }
        _ => None,
    }
}

/// Mini 2 exposes the IS31FL3236's logical segment names directly. The
/// observed Mini 2 PLUS3/4 positions are unknown, so do not repurpose them.
fn mini2_index(seg: &str) -> Option<usize> {
    match seg {
        "plus1" => Some(36),
        "plus2" => Some(41),
        "degree" => Some(44),
        "minus" => Some(28), // off for time and unsigned percentages
        _ => match seg.as_bytes() {
            [part @ b'a'..=b'g', digit @ b'1'..=b'4'] => Some(usize::from(digit - b'1') * 7 + usize::from(part - b'a')),
            _ => None,
        },
    }
}

struct LedEvents {
    emit: Box<dyn Fn(serde_json::Value) + Send + Sync>,
    has_mood_listener: Box<dyn Fn() -> bool + Send + Sync>,
}

struct Inner {
    events: std::sync::OnceLock<LedEvents>,
    st: Mutex<St>,
    wake: Condvar,
    source: Box<dyn Fn() -> LedSettings + Send + Sync>,
}

pub struct Leds {
    inner: Arc<Inner>,
}

impl Drop for Leds {
    fn drop(&mut self) {
        self.inner.st.lock().unwrap().stopped = true;
        self.inner.wake.notify_all();
    }
}

fn default_palette() -> Palette {
    Palette {
        listening: [0.43, 0.43, 0.43, 0.43],
        thinking: [0.0, 0.43, 0.6, 0.2],
        speaking: [0.2, 0.1, 0.55, 0.3],
        alarm: [1.0, 0.25, 0.0, 0.2],
        error: [0.95, 0.12, 0.12, 0.05],
        bluetooth: [0.15, 0.39, 0.92, 0.05],
    }
}

pub(crate) fn parse_hex(s: &str) -> (f64, f64, f64) {
    let s = s.trim().trim_start_matches('#');
    match u32::from_str_radix(s, 16) {
        Ok(v) if s.len() == 6 => ((v >> 16 & 255) as f64 / 255.0, (v >> 8 & 255) as f64 / 255.0, (v & 255) as f64 / 255.0),
        _ => (1.0, 1.0, 1.0),
    }
}

fn color_rgbw(hex: &str, bright: i64) -> Rgbw {
    let k = bright.clamp(0, 100) as f64 / 100.0;
    let (r, g, b) = parse_hex(hex);
    [r * k, g * k, b * k, r.min(g).min(b) * k]
}

fn color_rgbw_with_matrix(hex: &str, bright: i64, m: &ColorMatrix) -> Rgbw {
    let k = bright.clamp(0, 100) as f64 / 100.0;
    let (r, g, b) = parse_hex(hex);
    let (r, g, b) = m.apply(r, g, b);
    [r * k, g * k, b * k, r.min(g).min(b) * k]
}

pub fn color(hex: &str, bright: i64) -> HashMap<&'static str, f64> {
    let [r, g, b, w] = color_rgbw(hex, bright);
    HashMap::from([("red", r), ("green", g), ("blue", b), ("white", w)])
}

fn palette_of(s: &LedSettings, m: &ColorMatrix) -> Palette {
    Palette {
        listening: color_rgbw_with_matrix(&s.listening, s.brightness, m),
        thinking: color_rgbw_with_matrix(&s.thinking, s.brightness, m),
        speaking: color_rgbw_with_matrix(&s.speaking, s.brightness, m),
        alarm: color_rgbw_with_matrix("#ff4000", s.brightness.max(60), m),
        error: color_rgbw_with_matrix("#ef4444", s.brightness.max(65), m),
        bluetooth: color_rgbw_with_matrix("#2563eb", s.brightness.max(65), m),
    }
}

fn read_int(p: &Path) -> i64 {
    std::fs::read_to_string(p).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(-1)
}

fn write(p: &Path, v: i64) -> bool {
    let mut buf = [0u8; 24];
    let mut cur = std::io::Cursor::new(&mut buf[..]);
    if write!(cur, "{v}").is_err() { return false; }
    let len = cur.position() as usize;
    std::fs::write(p, &buf[..len]).is_ok()
}

impl Chan {
    // -1 means the cache was invalidated. Keep a failed write distinct, so
    // diagnostics can report it and the very next frame retries this segment.
    const FAILED: i64 = -2;

    fn write_segment(&mut self, value: i64, force: bool) {
        if force || self.last != value {
            self.last = if write(&self.path, value) { value } else { Self::FAILED };
        }
    }
}

/// Без Алисы никто не гасит кольцо после загрузки: на Лайт 2 оно остаётся фиолетовым (issue #94),
/// а на Мини 2 синий индикатор на /sys/class/leds/* может оставаться включённым и попасть в st.saved.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn clear_boot_ring() {
    STANDALONE_RING.store(true, std::sync::atomic::Ordering::Release);
    let inner = GLOBAL.get().and_then(std::sync::Weak::upgrade);
    let mut guard = inner.as_ref().map(|inner| inner.st.lock().unwrap());
    let fenced = guard.as_ref().is_some_and(|st| st.rear.fenced());
    let n = clear_led_framebuffers(Path::new("/sys/class/graphics"), Path::new("/dev"), fenced);
    let sys = clear_sysfs_boot_leds(Path::new("/sys/class/leds"), fenced);
    if let Some(ref mut st) = guard {
        st.saved.clear();
        for c in &mut st.chans {
            c.last = -1;
        }
    }
    if n > 0 || sys > 0 {
        log::info!("подсветка: погасил индикатор загрузки (fb={n}, led={sys})");
    }
}

fn clear_sysfs_boot_leds(sys: &Path, fenced: bool) -> usize {
    let Ok(dir) = std::fs::read_dir(sys) else { return 0 };
    let mut done = 0;
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().to_lowercase();
        if name.contains("clock") || name.contains("mute") || (fenced && name.contains("ambilight")) {
            continue;
        }
        if !["red", "green", "blue", "white"].iter().any(|c| name.contains(c)) {
            continue;
        }
        let base = e.path();
        let bright = base.join("brightness");
        if !bright.is_file() {
            continue;
        }
        let trig_path = base.join("trigger");
        if let Ok(raw) = std::fs::read_to_string(&trig_path) {
            let cur = current_trigger(&raw);
            let orion_ring = name.starts_with("orion:") && name.contains(":ring") && cur == "ledfb-ring";
            if (!orion_ring && cur.starts_with("ledfb"))
                || cur == "led_ring_fb"
                || (name.starts_with("cucumber:") && raw.contains("ledfb"))
            {
                continue;
            }
            if !matches!(cur, "" | "none") {
                let _ = std::fs::write(&trig_path, "none");
            }
        }
        if std::fs::write(&bright, "0").is_ok() {
            done += 1;
        }
    }
    done
}

fn midi_fb_trigger_fix(name: &str, trigger_raw: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    if !lower.starts_with("cucumber:") && !lower.starts_with("pickle:") {
        return None;
    }
    let expected = if lower.starts_with("pickle:ring:sync") {
        "ledfb-ring-sync"
    } else if lower == "pickle:logo:sync" {
        "ledfb-logo-sync"
    } else if lower.contains(":ring") {
        "ledfb-ring"
    } else if lower.contains(":logo") {
        "ledfb-logo"
    } else {
        return None;
    };
    (current_trigger(trigger_raw) == "none"
        && trigger_raw.split_whitespace().any(|t| t == expected))
        .then_some(expected)
}

/// Мини 3: каналы кольца штатно ведёт ядро через ledfb-logo. Если прошлый запуск завершился с красным
/// кадром «микрофон выключен», триггер остаётся снятым и кольцо горит до перезагрузки (#154).
fn mini3_fb_trigger_fix(name: &str, trigger_raw: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    (!lower.starts_with("cucumber:")
        && lower.contains("logo")
        && !lower.contains("sync")
        && ["red", "green", "blue"].iter().any(|c| lower.contains(c))
        && current_trigger(trigger_raw) == "none"
        && trigger_raw.split_whitespace().any(|t| t == "ledfb-logo"))
        .then_some("ledfb-logo")
}

fn ensure_mini3_triggers(sys: &Path) -> usize {
    let Ok(dir) = std::fs::read_dir(sys) else { return 0 };
    let mut restored = 0;
    for e in dir.flatten() {
        let trig_path = e.path().join("trigger");
        if let Ok(raw) = std::fs::read_to_string(&trig_path)
            && let Some(expected) = mini3_fb_trigger_fix(&e.file_name().to_string_lossy(), &raw)
        {
            let _ = std::fs::write(e.path().join("brightness"), "0");
            restored += usize::from(std::fs::write(&trig_path, expected).is_ok());
        }
    }
    restored
}

/// Вызывать прямо перед выходом из процесса: отдаёт кольцо ядру, чтобы наш кадр не остался гореть.
pub fn release_for_exit() {
    let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) else { return };
    let mut st = inner.st.lock().unwrap_or_else(|p| p.into_inner());
    if st.mode == Mode::Off {
        st.finish_idle_overlay();
    } else {
        let St { chans, rear, .. } = &mut *st;
        for c in chans {
            if rear.owns(c) { continue; }
            write(&c.path, 0);
        }
        st.restore_triggers();
    }
    if let Err(e) = st.rear.release() { log::warn!("{e}"); }
    // При остановке процесса затухание может ещё идти, хотя режим уже Off.
    if let Some(panel) = &mut st.station2 { panel.release(); }
    // Замок не отпускаем: поток подсветки не должен успеть нарисовать ещё один кадр.
    std::mem::forget(st);
}

fn ensure_midi_fb_triggers(sys: &Path) -> usize {
    let Ok(dir) = std::fs::read_dir(sys) else { return 0 };
    let mut restored = 0;
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let trig_path = e.path().join("trigger");
        if let Ok(raw) = std::fs::read_to_string(&trig_path)
            && let Some(expected) = midi_fb_trigger_fix(&name, &raw)
            && std::fs::write(&trig_path, expected).is_ok()
        {
            restored += 1;
        }
    }
    restored
}

fn clear_led_framebuffers(sys: &Path, dev: &Path, fenced: bool) -> usize {
    let Ok(dir) = std::fs::read_dir(sys) else { return 0 };
    let mut done = 0;
    for e in dir.flatten() {
        let fb = e.file_name();
        if fenced && fb == "fb0" { continue; }
        let base = e.path();
        let name = std::fs::read_to_string(base.join("name")).unwrap_or_default();
        if !name.to_lowercase().contains("led") || name.trim() == "YNDX LED screen" {
            continue;
        }
        let rows = std::fs::read_to_string(base.join("virtual_size"))
            .ok()
            .and_then(|s| s.trim().split(',').nth(1).and_then(|h| h.trim().parse::<usize>().ok()))
            .unwrap_or(0);
        let stride = read_int(&base.join("stride")).max(0) as usize;
        let bytes = stride * rows;
        // только светодиодные буферы на пару пикселей, экран не трогаем
        if bytes == 0 || bytes > 4096 {
            continue;
        }
        let ok = std::fs::OpenOptions::new()
            .write(true)
            .open(dev.join(&fb))
            .and_then(|mut f| f.write_all(&vec![0u8; bytes]));
        if ok.is_ok() {
            done += 1;
        }
    }
    done
}

fn current_trigger(raw: &str) -> &str {
    raw.split_whitespace().find(|f| f.starts_with('[') && f.ends_with(']')).map(|f| f.trim_matches(['[', ']'])).unwrap_or("")
}

impl StopwatchLight {
    fn ring_frame(self, now: Instant, midi: bool) -> ([crate::led_midi::Rgb; crate::led_midi::RING], crate::led_midi::Rgb) {
        use crate::led_midi::RING;
        if midi && let Self::Running(start) = self {
            let phase = now.saturating_duration_since(start).subsec_nanos() as f64 / 1e9;
            let position = phase * RING as f64;
            let i = position as usize;
            let mut ring = [[0.0; 3]; RING];
            let color = [0.0, 0.8, 0.66];
            ring[i] = color.map(|v| v * (1.0 - position.fract()));
            ring[(i + 1) % RING] = color.map(|v| v * position.fract());
            return (ring, if phase < 0.2 { color } else { [0.0; 3] });
        }
        (std::array::from_fn(|i| self.pixel(now, i, RING)), [0.0; 3])
    }

    fn pixel(self, now: Instant, index: usize, count: usize) -> [f64; 3] {
        let n = count.max(1);
        match self {
            Self::Paused => {
                if index == 0 || index == n / 2 { [0.65, 0.39, 0.0] } else { [0.0; 3] }
            }
            Self::Running(start) => {
                let t = now.saturating_duration_since(start).as_secs_f64();
                let k = if n == 1 {
                    0.48 + 0.20 * (PI * t).cos()
                } else {
                    // Один оборот за минуту, с плавным переходом между соседними диодами.
                    let d = (t / 60.0 - index as f64 / n as f64 + 0.5).rem_euclid(1.0) - 0.5;
                    let width = (1.3 / n as f64).max(0.06);
                    let span = if d < 0.0 { width } else { width * 2.0 };
                    0.8 * (1.0 - d.abs() / span).max(0.0)
                };
                [0.0, k, 0.83 * k]
            }
        }
    }
}

impl St {
    fn stopwatch_light(&self) -> Option<StopwatchLight> {
        self.stopwatch.filter(|_| !self.off && self.bright_k > 0.0 && !self.muted
            && self.mode == Mode::Off && !self.firmware_music && self.lamp.is_none())
    }

    fn available(&self) -> bool {
        !self.chans.is_empty() || !self.clock.is_empty() || self.midi.ring.is_some() || self.midi.display.is_some() || self.mini1.is_some()
            || self.station2.is_some() || self.station3.is_some() || self.rear.supported()
    }

    fn read_clock(&self) -> Option<ClockReading> {
        let mut time = self.clock_fn.as_ref()?()?;
        if self.auto_dim && self.ambient.has_sample() {
            time.brightness = time.auto_ceiling;
        }
        // Часы выключены: гасим дисплей и отпускаем его. Иначе Джарвис вечно затирал бы чёрным
        // часы другой программы, например Pulsar (#223).
        if time.brightness > 0 || time.timer || time.preview || time.timer_elapsed.is_some() {
            self.midi.hidden_since.set(None);
            return Some(time);
        }
        let since = self.midi.hidden_since.get().unwrap_or_else(Instant::now);
        self.midi.hidden_since.set(Some(since));
        (since.elapsed() < HIDDEN_CLOCK_RELEASE).then_some(time)
    }

    fn take_triggers(&mut self) {
        for c in &mut self.chans {
            if self.rear.owns(c) { continue; }
            let tp = c.path.with_file_name("trigger");
            if let Ok(b) = std::fs::read_to_string(&tp) {
                let t = current_trigger(&b);
                if !t.is_empty() && t != "none" {
                    c.trig = t.into();
                    let _ = std::fs::write(&tp, "none");
                }
            }
        }
    }

    fn restore_triggers(&mut self) {
        let keep_amb = self.backlight;
        for c in &mut self.chans {
            if self.rear.owns(c) { continue; }
            if keep_amb && is_ambilight(&c.path) {
                continue;
            }
            if !c.trig.is_empty() {
                let _ = std::fs::write(c.path.with_file_name("trigger"), &c.trig);
                c.trig.clear();
            }
        }
    }

    /// Тёплое свечение задней подсветки Orion (кнопка «подсветка»), пока режим Off.
    fn paint_backlight(&mut self) {
        if !self.backlight || self.mode != Mode::Off {
            return;
        }
        let k = (0.55 * self.dim).clamp(0.2, 1.0);
        for c in self.chans.iter_mut() {
            if self.rear.owns(c) { continue; }
            if !is_ambilight(&c.path) {
                continue;
            }
            let color = match c.color_idx {
                0 => 1.0,
                1 => 0.62,
                2 => 0.28,
                _ => 0.0,
            };
            let v = gamma_brightness(color * k, c.max);
            if v != c.last {
                write(&c.path, v);
                c.last = v;
            }
        }
    }

    /// Погасить заднюю подсветку и не отдавать её триггеры ядру, пока кнопка включена.
    fn clear_backlight(&mut self) {
        for c in self.chans.iter_mut() {
            if self.rear.owns(c) { continue; }
            if is_ambilight(&c.path) {
                write(&c.path, 0);
                c.last = 0;
            }
        }
    }

    fn shape_at(
        mode: Mode,
        groups: usize,
        lvl_elapsed: Duration,
        level: f64,
        doa: Option<(f64, Instant)>,
        group: usize,
        t: f64,
    ) -> f64 {
        match mode {
            Mode::Listening => {
                let base = 0.75 + 0.25 * (2.0 * PI * t / 2.8).cos();
                if let Some((deg, at)) = doa
                    && at.elapsed() < Duration::from_secs(4)
                    && groups > 1
                {
                    let target = (deg.rem_euclid(360.0) / 360.0) * groups as f64;
                    let d = (group as f64 - target).abs();
                    let wrap = d.min(groups as f64 - d) / (groups as f64 * 0.5);
                    return (0.25 + 0.75 * (1.0 - wrap).powi(2)) * base;
                }
                base
            }
            Mode::Thinking => {
                let n = groups.max(1) as f64;
                let c = (2.0 * PI * (t * 1.2 - group as f64 / n)).cos();
                0.15 + 0.85 * c.max(0.0).powi(2)
            }
            Mode::Speaking => {
                if lvl_elapsed > Duration::from_millis(400) {
                    0.2 + 0.8 * (2.0 * PI * t * 1.7).sin().max(0.0).powi(3)
                } else {
                    0.3 + 0.7 * level
                }
            }
            Mode::Alarm => 0.25 + 0.75 * (2.0 * PI * t * 2.5).sin().abs(),
            Mode::Error => {
                if (t * 3.0).fract() < 0.45 { 1.0 } else { 0.1 }
            }
            Mode::Bluetooth => 0.25 + 0.75 * (0.5 - 0.5 * (2.0 * PI * t * 0.9).cos()),
            Mode::Off => 0.0,
        }
    }

    fn clock_shape_at(mode: Mode, one_based: bool, level: f64, hear: f64, seg: &str, t: f64) -> f64 {
        let Some(p) = clock_digit_pos(seg, one_based) else {
            return 0.0;
        };
        let pos = p as f64;
        let inner = p == 1 || p == 2;
        match mode {
            Mode::Thinking => {
                let c = (2.0 * PI * (t * 1.2 - pos / 4.0)).cos();
                0.1 + 0.9 * c.max(0.0).powi(2)
            }
            Mode::Listening | Mode::Speaking => {
                let v = if mode == Mode::Speaking { level } else { hear };
                if inner {
                    let onset = if mode == Mode::Listening { 1.0 } else { (t / 0.2).min(1.0) };
                    onset * (0.2 + 0.8 * (v / 0.35).min(1.0))
                } else {
                    ((v - 0.3) / 0.35).clamp(0.0, 1.0)
                }
            }
            Mode::Alarm | Mode::Error => 0.2 + 0.8 * (2.0 * PI * t * 2.5).sin().abs(),
            Mode::Bluetooth => 0.25 + 0.75 * (0.5 - 0.5 * (2.0 * PI * t * 0.9).cos()),
            Mode::Off => 0.0,
        }
    }

    fn effective_style(&self) -> &str {
        let raw = self.preview_style.as_deref().unwrap_or(self.style.as_str());
        match raw {
            "native" if self.catalog.has_any() => "native",
            "system" if self.catalog.has_any() => "system",
            _ => "builtin",
        }
    }

    fn doa_multiplier(doa: Option<(f64, Instant)>, groups: usize, group: usize) -> f64 {
        if let Some((deg, at)) = doa
            && at.elapsed() < Duration::from_secs(4)
            && groups > 1
        {
            let target = (deg.rem_euclid(360.0) / 360.0) * groups as f64;
            let d = (group as f64 - target).abs();
            let wrap = d.min(groups as f64 - d) / (groups as f64 * 0.5);
            0.35 + 0.65 * (1.0 - wrap).powi(2)
        } else {
            1.0
        }
    }

    fn begin_idle_overlay(&mut self) {
        if self.mode == Mode::Off && self.idle_overlay.is_none() {
            self.idle_overlay = Some(self.chans.iter().map(|c| {
                if self.rear.owns(c) { 0 } else { read_int(&c.path) }
            }).collect());
            self.take_triggers();
        }
    }

    fn finish_idle_overlay(&mut self) {
        let plugin_owned = self.midi.plugin_ring.lease.take().is_some();
        self.midi.plum_owned = false;
        if let Some(saved) = self.idle_overlay.take() {
            for (c, value) in self.chans.iter_mut().zip(saved) {
                if self.rear.owns(c) { continue; }
                // Firmware can retake an individual trigger between two plugin
                // frames. Never blank or restore over its new hardware owner.
                if plugin_owned && !plugin_ring::detached(c) {
                    c.trig.clear();
                    c.last = -1;
                    continue;
                }
                let val = if c.trig.is_empty() && !STANDALONE_RING.load(std::sync::atomic::Ordering::Acquire) {
                    value.max(0)
                } else {
                    0
                };
                write(&c.path, val);
                c.last = -1;
            }
            self.restore_triggers();
            self.paint_backlight();
        }
    }

    fn restore_midi(&mut self) {
        self.midi.restore_lights();
    }

    fn yield_midi_lights(&mut self) {
        self.midi.yield_lights();
    }

    fn alice_owns_ring(&self, now: Instant) -> bool {
        self.mode == Mode::Off && self.alice_active_until.is_some_and(|until| now < until)
    }

    fn plum_ring(&self) -> bool {
        if self.groups != 3 || self.chans.len() != 9 { return false; }
        let mut seen = [[false;3];3];
        for c in &self.chans {
            let Some((group, color)) = c.path.parent().and_then(Path::file_name)
                .and_then(|n| n.to_str()).and_then(plum_channel) else { return false; };
            if c.group != group || c.color_idx != color || seen[group][color] { return false; }
            seen[group][color] = true;
        }
        seen.into_iter().flatten().all(|v|v)
    }

    /// Acquire only the complete known Lite 2 ring and only its documented
    /// `led_ring_fb`/`none` triggers. Fail before painting if any channel is
    /// missing, unreadable, invalid, or refuses handoff. No new sysfs nodes.
    fn begin_plum_overlay(&mut self) -> bool {
        if self.mode != Mode::Off || !self.plum_ring() { return false; }
        if self.midi.plum_owned && self.idle_overlay.is_some() { return true; }
        let now=Instant::now();
        if self.midi.plum_retry_at.is_some_and(|at| now < at) { return false; }
        // Back off a rejected hardware handoff instead of repeatedly writing.
        self.midi.plum_retry_at=Some(now+Duration::from_secs(2));
        // A temporary volume/mute overlay may still own the ring. Finish it
        // before taking the independently validated music/lamp snapshot.
        self.finish_idle_overlay();
        let mut saved=Vec::with_capacity(9);
        let mut trigger=Vec::with_capacity(9);
        for c in &self.chans {
            let max=read_int(&c.path.with_file_name("max_brightness"));
            let value=read_int(&c.path);
            let Ok(raw)=std::fs::read_to_string(c.path.with_file_name("trigger")) else { return false; };
            let name=current_trigger(&raw);
            if max<=0 || max!=c.max || !(0..=max).contains(&value) || !matches!(name,"none"|"led_ring_fb") {
                return false;
            }
            saved.push(value);
            trigger.push(name.to_owned());
        }
        for (c, name) in self.chans.iter_mut().zip(trigger) {
            if self.rear.owns(c) { continue; }
            if name=="none" { continue; }
            if std::fs::write(c.path.with_file_name("trigger"),"none").is_err() {
                self.restore_triggers();
                return false;
            }
            c.trig=name;
        }
        self.idle_overlay=Some(saved);
        self.midi.plum_owned=true;
        self.midi.plum_retry_at=None;
        true
    }

    // Mini 3 Pro firmwares expose separate RGB brightness nodes instead
    // of a Midi framebuffer. Use only a complete, labelled RGB array.
    fn sysfs_ring(&self) -> bool {
        self.plum_ring() || (!self.chans.is_empty() && self.groups > 0
            && self.chans.iter().any(|c| c.path.parent().and_then(Path::file_name)
                .is_some_and(|s| is_pro_light(&s.to_string_lossy())))
            && (0..3).all(|idx| self.chans.iter().any(|c| c.color_idx == idx)))
    }

    fn supports_ring(&self) -> bool {
        self.midi.ring.is_some() || self.sysfs_ring()
    }

    /// Какие лампы показывает колонка. Без отдельного кольца (Мини 1, Мини 2, Лайт) — только лава-лампу:
    /// «ночник» и «свеча» там чаще лампы умного дома (#230). У Станции 3 задняя подсветка своя.
    fn lamps(&self) -> &'static [Lamp] {
        let colours = || (0..3).all(|idx| self.chans.iter().any(|c| c.color_idx == idx))
            && !self.chans.iter().any(|c| is_ambilight(&c.path));
        if self.supports_ring() {
            Lamp::ALL
        } else if self.mini1.is_some() || colours() {
            &[Lamp::Lava]
        } else {
            &[]
        }
    }

    /// Лампа на колонке без фреймбуфера кольца.
    fn paint_lamp(&mut self, now: Instant) {
        let (own_ring, plum) = (self.sysfs_ring(), self.plum_ring());
        let Some(lamp) = &mut self.lamp else { return };
        let (ring, _) = lamp.frame(now);
        // Громкость и свои сигналы прошивка рисует поверх, не спрашивая: раз в секунду пишем кадр заново.
        if lamp.refresh(now) && !plum {
            for c in &mut self.chans { c.last = -1; }
            if self.idle_overlay.is_some() { self.take_triggers(); }
        }
        let ring = self.calibrate(ring);
        // Здесь лампа слушается «Яркости кольца», а с ней и ночного режима.
        let brightness = if own_ring { 1.0 } else { self.bright_k };
        if let Some(mini1) = &mut self.mini1 {
            let k = brightness * self.dim;
            mini1.paint(std::array::from_fn(|i| {
                ring[i * ring.len() / crate::mini1::PIXELS].map(|v| gamma_brightness(v * k, 255) as u8)
            }));
        }
        if self.chans.is_empty() { return; }
        if !plum && self.idle_overlay.is_none() {
            self.begin_idle_overlay();
            // Алиса могла не догасить свой кадр. Без лампы индикатор тёмный, таким его и вернём.
            for (c, saved) in self.chans.iter().zip(self.idle_overlay.iter_mut().flatten()) {
                if c.color_idx < 3 { *saved = 0; }
            }
        }
        self.paint_sysfs_ring(&ring, brightness);
    }

    /// Кольцо понадобилось Алисе, пока горит лампа: гасим только то, что осталось от нас.
    fn lend_ring(&mut self) {
        if self.plum_ring() {
            self.finish_idle_overlay();
            return;
        }
        if let Some(mini1) = &mut self.mini1 { mini1.release(); }
        // Снимок больше не нужен: возвращать его поверх кадра Алисы или под триггер ядра нельзя.
        if self.idle_overlay.take().is_none() { return; }
        for c in &mut self.chans {
            if self.rear.owns(c) { continue; }
            if !c.trig.is_empty() || c.last > 0 && read_int(&c.path) == c.last {
                write(&c.path, 0);
            }
            c.last = -1;
        }
        self.restore_triggers();
    }

    fn paint_sysfs_ring(&mut self, pixels: &[crate::led_midi::Rgb; crate::led_midi::RING], brightness: f64) {
        if self.plum_ring() {
            self.paint_plum_zones(plum_project(pixels), brightness);
            return;
        }
        self.begin_idle_overlay();
        for c in &mut self.chans {
            if self.rear.owns(c) { continue; }
            if c.color_idx >= 3 { continue; }
            let pixel = pixels[c.group * pixels.len() / self.groups.max(1) % pixels.len()];
            c.write_segment(gamma_brightness(pixel[c.color_idx] * brightness * self.dim, c.max), false);
        }
    }

    /// The one hardware path used by built-in effects and by permissioned plugin frames.
    fn paint_plum_zones(&mut self, zones: [crate::led_midi::Rgb; 3], brightness: f64) -> bool {
        if !self.begin_plum_overlay() { return false; }
        self.write_plum_zones(zones, brightness)
    }

    fn write_plum_zones(&mut self, zones: [crate::led_midi::Rgb; 3], brightness: f64) -> bool {
        let dim = ring_factor(self.dim, self.lamp.is_some());
        let mut ok = true;
        for c in &mut self.chans {
            if self.rear.owns(c) { continue; }
            let level = zones[c.group][c.color_idx] * brightness * dim;
            c.write_segment(gamma_brightness(level, c.max), false);
            ok &= c.last != Chan::FAILED;
        }
        if !ok {
            self.finish_idle_overlay();
            self.midi.plum_retry_at = Some(Instant::now() + Duration::from_secs(2));
        }
        ok
    }

    /// Музыкальная подсветка кольца и логотипа Миди.
    fn midi_music_frame(&mut self, sound: &crate::music_meter::Sound) {
        use crate::led_midi::{blend, frequency_color};
        if !self.supports_ring() && self.midi.logo.is_none() {
            return;
        }
        let look = self.midi.music;
        let target = if look.is_some_and(|l| l.ring_enabled) {
            look.map_or(0.0, |look| look.brightness.clamp(0, 100) as f64 / 100.0)
        } else {
            0.0
        };
        let dt = sound.dt;
        // появляется и гаснет плавно — без вспышки на старте и без обрыва на паузе
        let tau = if target > self.midi.brightness { 0.4 } else { 0.35 };
        self.midi.brightness += (target - self.midi.brightness) * (1.0 - (-dt / tau).exp());
        if (look.is_none() || (self.plum_ring() && target == 0.0)) && self.midi.brightness <= 0.004 {
            self.midi.restore_lights();
            // No next animation tick may occur after a completed fade. Return
            // the physical ring here, not on some later unrelated wakeup.
            if self.plum_ring() { self.finish_idle_overlay(); }
            return;
        }
        let matrix = self.matrix;
        let calibrated = move |[r, g, b]: crate::led_midi::Rgb| {
            let (r, g, b) = matrix.apply(r, g, b);
            [r, g, b]
        };
        let cover = look.filter(|l| l.count > 0 || l.mode == MusicLedMode::Gradient);
        let rainbow = look.is_some_and(|l| l.mode == MusicLedMode::Rgb);
        let gradient = cover.is_some_and(|l| l.mode == MusicLedMode::Gradient);
        if rainbow || gradient {
            self.midi.rhythm.advance(sound);
        } else if let Some(l) = look.filter(|l| l.count == 0) {
            let mix = 1.0 - (-dt / 0.40).exp();
            self.midi.colors[0] = blend(self.midi.colors[0], l.colors[0], mix);
        }
        let custom = self.midi.colors[0];
        let phase = self.midi.rhythm.phase;
        let color = move |pos: f64, around: f64| {
            calibrated(if let Some(look) = cover {
                if gradient {
                    crate::led_midi::gradient(look.colors[0], phase, around, pos)
                } else {
                    look.cover_color(pos)
                }
            } else if rainbow {
                frequency_color(pos, phase, around)
            } else {
                custom
            })
        };
        let brightness = self.midi.brightness;
        let feel = look.map_or(crate::led_midi::MusicFeel::default(), |l| crate::led_midi::MusicFeel::from_settings(l.sensitivity, l.smoothness));
        let (mut pixels, mut logo_pixels) = match look.filter(|l| l.mode == MusicLedMode::Alice) {
            Some(look) => {
                let mut scaled = *sound;
                let gain = 0.5 + 0.5 * feel.sensitivity;
                scaled.bands = std::array::from_fn(|b| scaled.bands[b] * gain);
                scaled.kick *= gain;
                scaled.loud *= gain;
                let (ring, logo) = self.midi.spectrum.frame(look.alice_preset, &scaled);
                (ring.map(calibrated), logo.map(calibrated))
            }
            None => (self.midi.lights.ring_with(sound, gradient, &color, feel), self.midi.lights.logo_with(sound, &color, feel)),
        };
        // Пауза или тишина: последний кадр не обрывается, а медленно тает.
        let silent = sound.loud < 0.02 && sound.bands.iter().all(|&b| b < 0.03);
        if let Some((last_ring, last_logo)) = self.midi.music_last
            && (silent || target == 0.0)
        {
            let keep = (-dt / 0.35).exp();
            for (px, last) in pixels.iter_mut().zip(last_ring) {
                *px = last.map(|v| v * keep);
            }
            for (px, last) in logo_pixels.iter_mut().zip(last_logo) {
                *px = last.map(|v| v * keep);
            }
        }
        self.midi.music_last = Some((pixels, logo_pixels));
        if self.midi.ring.is_none() && self.sysfs_ring() {
            // No signal (including a missing/invalid dmix buffer): do not
            // seize the Lite 2 ring just to paint black. Return it after the
            // real audio tail has faded; resume only when signal resumes.
            if self.plum_ring() && silent && pixels.iter().flatten().all(|&v| v < 0.004) {
                self.finish_idle_overlay();
            } else {
                self.paint_sysfs_ring(&pixels, brightness);
            }
        }
        if let Some(ring) = &mut self.midi.ring {
            if cover.is_some() { ring.cut(); }
            ring.paint(&pixels, brightness);
        }
        let muted_logo = self.logo_muted().then(|| self.muted_logo());
        if let Some(logo) = &mut self.midi.logo {
            if cover.is_some() { logo.cut(); }
            match &muted_logo {
                Some(red) => logo.paint(red, 1.0),
                None => logo.paint(&logo_pixels, brightness),
            }
        }
        self.publish_midi_leds();
    }

    /// Дисплей Миди: клип (превью или событие) главнее, иначе — эквалайзер под музыку.
    /// true — дисплей сейчас занят и часы рисовать не надо.
    fn render_display(&mut self, sound: Option<&crate::music_meter::Sound>) -> bool {
        self.render_display_with(sound, None, None)
    }

    /// Часы кадром дисплея (для плавного перехода к эквалайзеру и обратно): цифры и двоеточие.
    fn clock_frame(reading: &ClockReading) -> crate::led_midi::Frame {
        let (hh,mm) = (reading.hh,reading.mm);
        // Начинаем с яркости отсчёта. Нули и двоеточие дышат в одной фазе.
        let peak = gamma_brightness(f64::from(reading.brightness) / 100.0, 100) as u8;
        // Interpolate in LED levels after gamma. A low floor avoids a black pause
        // between cycles, including when the light sensor dims the whole display.
        let pct = reading.timer_elapsed.map_or(peak, |elapsed| {
            let phase = f64::from(elapsed.subsec_nanos()) / 1_000_000_000.0;
            let pulse = 0.54 + 0.46 * (2.0 * PI * phase).cos();
            ((f64::from(peak) * pulse).round() as u8).max(peak.min(1))
        });
        let mask = clock_digits_mask(hh, mm);
        let mut frame = [0u8; crate::led_midi::SEGMENTS.len()];
        for (digit, segments) in mask.iter().enumerate() {
            for (i, &lit) in segments.iter().enumerate() {
                if lit {
                    frame[digit * 7 + i] = pct;
                }
            }
        }
        frame[36] = pct; // p3
        frame[41] = pct; // q3
        if let Some(dot) = reading.dot { frame[dot] = pct; }
        frame
    }

    fn render_display_with(
        &mut self,
        sound: Option<&crate::music_meter::Sound>,
        face: Option<(crate::led_face::Expression, f64, Option<f64>)>,
        volume: Option<crate::led_midi::Frame>,
    ) -> bool {
        use crate::music::PluginDisplayMode;
        if self.midi.display.is_none() { return false; }
        let reading = self.read_clock();
        let clock = reading.as_ref().map(Self::clock_frame);
        let eq = self.midi.eq_frame(sound);
        let title_mode = self.midi.music.is_some_and(|look| look.display == PluginDisplayMode::Title);
        let now = Instant::now();
        // погода: температура, пока на кольце идёт её анимация
        if self.weather.is_some_and(|(_, until)| now >= until) {
            self.weather = None;
        }
        let weather = self.weather.map(|(t, until)| {
            let left = until.saturating_duration_since(now).as_secs_f64();
            let level = (60.0 * (left / 0.5).min(1.0)).round() as u8;
            crate::led_scene::temperature_frame(t, level)
        });
        let timer = reading.as_ref().is_some_and(|r| r.timer_elapsed.is_some());
        if self.mode == Mode::Alarm && timer {
            self.midi.timer_signal = true;
        }
        let ringing = if timer || self.midi.timer_signal {
            clock
        } else if self.mode == Mode::Alarm {
            let t = self.since.elapsed().as_secs_f64();
            // Для будильника и напоминания остаются штатные волны.
            Some(crate::led_scene::native_ringing().map_or_else(|| crate::led_scene::ringing_frame(t, clock), |anim| anim.frame_at(t)))
        } else {
            None
        };
        let note_level = reading.as_ref().filter(|r| !self.note_blocked() && !note_clock_busy(r))
            .map(|r| gamma_brightness(f64::from(r.brightness) / 100.0, 100) as u8);
        let Some(display) = &mut self.midi.display else { return false };
        let had = display.pending();
        let show_time=reading.as_ref().is_some_and(|r|r.preview || r.timer);
        if show_time && let Some(owner)=display.owner() && owner!=crate::led_midi::Owner::Preview {
            display.stop(owner);
        }
        if display.render(now) {
            self.midi.xfade.forget();
            return true;
        }
        let xfade = &mut self.midi.xfade;
        if let Some(frame) = volume
            && display.live(xfade.blend(Shown::Volume, frame, clock, now), now)
        {
            return true;
        }
        let signal_view = if self.midi.timer_signal && !timer { Shown::Clock } else { Shown::Ringing };
        if let Some(frame) = ringing
            && display.live(xfade.blend(signal_view, frame, clock, now), now)
        {
            return true;
        }
        if show_time && let Some(frame)=clock {
            self.midi.expression=None;
            xfade.forget();
            if display.live(frame,now) {return true;}
        }
        if let Some(frame) = weather
            && display.live(xfade.blend(Shown::Weather, frame, clock, now), now)
        {
            return true;
        }
        if let Some((expression, dt, voice)) = face {
            let since = match self.midi.expression {
                Some((shown, at)) if shown == expression => now.saturating_duration_since(at).as_secs_f64(),
                _ => {
                    self.midi.expression = Some((expression, now));
                    self.midi.face.reset();
                    0.0
                }
            };
            let frame = if let crate::led_face::Expression::Mode(mode) = expression && self.wave && mode != Mode::Off {
                // У речи без свежего уровня есть своя пульсация — берём её же, что и у глазок.
                Self::wave_frame(mode, voice.unwrap_or(self.level), self.hear, self.bright_k.clamp(0.35, 1.0), self.since.elapsed().as_secs_f64())
            } else if expression == crate::led_face::Expression::Mode(Mode::Off) {
                let beat = sound.map_or(0.0, |s| s.kick.max(s.loud * 0.6));
                let k = self.midi.music.map_or(1.0, |l| l.brightness as f64 / 100.0);
                self.midi.face.music_frame(since, dt, beat, k)
            } else {
                self.midi.face.frame(expression, since, dt, voice, self.hear, self.bright_k.clamp(0.35, 1.0))
            };
            if display.live(xfade.blend(Shown::Face, frame, clock, now), now) {
                return true;
            }
        } else {
            self.midi.expression = None;
        }
        // Отсчёт и звонок таймера Алисы рисует она сама: наши часы и музыка поверх мигали бы вперемешку (#291).
        if self.midi.alice_timer {
            xfade.forget();
            if display.pending() {
                display.discard();
            }
            return true;
        }
        // Короткий показ на часах важнее музыки, но уступает всему, что выше.
        if let Some(level) = note_level
            && let Some(frame) = self.midi.note.as_mut().and_then(|note| note.frame(now, level))
            && display.live(xfade.blend(Shown::Note, frame, clock, now), now)
        {
            return true;
        }
        // Эквалайзер, бегущая строка или прогресс / текст от плагина.
        let show_progress = self.midi.music.is_some_and(|l| l.display.is_progress())
            || self.midi.playback.has_custom_text();
        if show_progress && let Some(look) = self.midi.music {
            let level = reading
                .as_ref()
                .filter(|r| r.brightness > 0)
                .map_or(look.brightness.min(100) as u8, |r| {
                    gamma_brightness(f64::from(r.brightness) / 100.0, 100) as u8
                });
            let dot = reading.as_ref().and_then(|r| r.dot);
            if let Some(frame) = self.midi.playback.frame(look.display, level, dot, now)
                && display.live(xfade.blend(Shown::Progress, frame, clock, now), now)
            {
                return true;
            }
        }
        if let Some(look) = self.midi.music.filter(|_| title_mode)
            && let Some(title) = &self.midi.title
        {
            let frame = title.frame(now, look.brightness.min(100) as u8);
            if display.live(xfade.blend(Shown::TrackTitle, frame, clock, now), now) {
                return true;
            }
        }
        if let Some(frame) = eq
            && display.live(xfade.blend(Shown::Equalizer, frame, clock, now), now)
        {
            return true;
        }
        // Дальше штатные часы — но сначала прежняя картинка плавно перетекает в них.
        if xfade.kind.is_some_and(|kind| kind != Shown::Clock) || xfade.from.is_some() {
            if let Some(clock) = clock {
                let frame = xfade.blend(Shown::Clock, clock, None, now);
                if xfade.from.is_some() && display.live(frame, now) {
                    return true;
                }
            }
        }
        xfade.forget();
        if display.pending() {
            if clock.is_some() {
                display.discard();
            } else {
                display.restore();
            }
        }
        if had || clock.is_some() {
            for c in &mut self.clock {
                c.last = -1;
            }
        }
        false
    }

    /// Волна из тирешек кадром дисплея: средние сегменты четырёх цифр.
    fn wave_frame(mode: Mode, level: f64, hear: f64, k: f64, t: f64) -> crate::led_midi::Frame {
        crate::led_midi::SEGMENTS.map(|seg| {
            gamma_brightness(Self::clock_shape_at(mode, true, level, hear, seg, t) * k, 100) as u8
        })
    }

    /// Кольцо отдано анимации музыки Алисы: разговор Джарвиса в это время виден на дисплее.
    fn ring_left_to_alice(&self) -> bool {
        self.firmware_music && self.eyes && self.midi.display.is_some()
            && !matches!(self.mode, Mode::Alarm | Mode::Error)
    }

    /// Есть отдельная кнопка с логотипом (Миди, Мини 3 Про): выключенный микрофон показывает она,
    /// а кольцо и дисплей остаются музыке, громкости и таймерам.
    fn mute_on_logo(&self) -> bool {
        self.midi.ring.is_some() && self.midi.logo.is_some()
    }

    /// Микрофон выключен, и об этом говорит красная кнопка: что бы ни рисовало кольцо, она остаётся красной.
    fn logo_muted(&self) -> bool {
        self.muted && !self.firmware && self.mute_on_logo()
    }

    fn muted_logo(&self) -> [crate::led_midi::Rgb; crate::led_midi::LOGO] {
        let (r, g, b) = self.matrix.apply(1.0, 0.0, 0.0);
        [[r * MUTED_LOGO, g * MUTED_LOGO, b * MUTED_LOGO]; crate::led_midi::LOGO]
    }

    // У экрана и кольца отдельные выключатели. При отключённом кольце
    // состояние диалога по-прежнему приходит в phase.
    fn dialogue_face(&self) -> Option<Mode> {
        if self.muted || !self.eyes { return None; }
        if self.midi.display.is_none() && self.station3.is_none() && !self.lite2_eyes() { return None; }
        let mode = if self.off && self.mode == Mode::Off { self.phase } else { self.mode };
        (mode != Mode::Off).then_some(mode)
    }

    fn can_show_mood(&self) -> bool {
        self.midi.ring.is_some() || self.midi.display.is_some()
            || (self.station3.is_some() && self.eyes && !self.muted && self.read_clock().is_some())
            || self.mini2_moods()
    }

    /// Почему глазки на часах Мини 2 сейчас не показать по прямой просьбе; `None` — показать можно.
    /// От выбора «Анимация во время разговора» это не зависит: человек попросил сам.
    fn eyes_on_request_refused(&self) -> Option<&'static str> {
        if !self.mini2_display() {
            Some("на этой колонке глазки по просьбе не показываются")
        } else if self.off {
            Some("подсветка выключена в настройках")
        } else if self.muted {
            Some("микрофон выключен, часы показывают это")
        } else if matches!(self.mode, Mode::Alarm | Mode::Error) {
            Some("часы сейчас заняты")
        } else {
            None
        }
    }

    /// Мини 2 рисует на часах свои глазки (выбор «Анимация во время разговора» в панели).
    fn mini2_eyes_on(&self) -> bool {
        self.midi.mini2_eyes && !self.muted && !self.off && self.mini2_display()
    }

    /// Настроения на Мини 2 — только лицом: у волны из тирешек мимики нет (как на Миди).
    fn mini2_moods(&self) -> bool {
        self.mini2_eyes_on() && !self.wave
    }

    /// Лицо на часах Мини 2 в разговоре. Звонок будильника остаётся штатным: он важнее мимики.
    fn mini2_dialogue_face(&self) -> Option<crate::led_face::Expression> {
        if !self.mini2_eyes_on() {
            return None;
        }
        match self.mode {
            Mode::Off | Mode::Alarm => None,
            mode => Some(crate::led_face::Expression::Mode(mode)),
        }
    }

    /// Кадр глазок для часов Мини 2 и Лайт 2 (0..100). `started` — когда началось это выражение:
    /// новое выражение или новый показ — глаза открываются заново.
    fn clock_face_frame(&mut self, expression: crate::led_face::Expression, started: Instant) -> crate::led_midi::Frame {
        let now = Instant::now();
        let dt = self.midi.tick.replace(now)
            .map_or(1.0 / 60.0, |last| now.saturating_duration_since(last).as_secs_f64().clamp(0.001, 0.1));
        let since = match self.midi.expression {
            Some((shown, at)) if shown == expression && at >= started => now.saturating_duration_since(at).as_secs_f64(),
            _ => {
                self.midi.expression = Some((expression, now));
                self.midi.face.reset();
                0.0
            }
        };
        self.midi.face.mini2 = !self.midi.lite2;
        let t = self.since.elapsed().as_secs_f64();
        let voice = (self.mode == Mode::Speaking).then(|| self.speech_level(t));
        if let crate::led_face::Expression::Mode(mode) = expression && self.wave {
            return Self::wave_frame(mode, voice.unwrap_or(self.level), self.hear, 1.0, t);
        }
        // Яркость кадра полная: её задаёт уровень, с которым кадр выводится на часы.
        self.midi.face.frame(expression, since, dt, voice, self.hear, 1.0)
    }

    fn next_frame_wait(&self, usual: Duration) -> Duration {
        let now = Instant::now();
        let usual = self.rear.wait(now, self.plugin_ring_wait(now, usual));
        self.midi.display.as_ref().and_then(|d| d.until_next_frame(now))
            .map_or(usual, |display| usual.min(display))
    }

    /// Миди: кольцо и кнопка Алисы рисуются через их фреймбуферы (штатные триггеры ядра не трогаем,
    /// поэтому порядок точек честный), дисплей — глазки, эквалайзер или часы.
    /// Главнее всего громкость, потом выключенный микрофон, будильник и ошибка, потом настроение,
    /// потом состояние Джарвиса, и только потом музыка. Если у кнопки свой свет, выключенный
    /// микрофон показывает только она, а кольцо и дисплей работают как обычно.
    fn midi_frame(&mut self) {
        use crate::led_face::Expression;
        let now = Instant::now();
        let volume = self.vol_flash.and_then(|flash| flash.sample(now).map(|sample| (flash.to, sample)));
        if volume.is_none() {
            self.vol_flash = None;
        }
        // число громкости на дисплее: прибавили — справа, убавили — слева
        let volume_frame = volume.map(|(to, (_, opacity))| {
            let level = (f64::from(CLOCK_PCT.max(60)) * opacity).round() as u8;
            crate::led_midi::number_frame((to * 10.0).round() as u32, self.vol_dir >= 0, level)
        });
        let dt = self.midi.tick.replace(now)
            .map_or(1.0 / 60.0, |last| now.saturating_duration_since(last).as_secs_f64().clamp(0.001, 0.1));
        if self.mood.is_some_and(|m| now >= m.until) {
            self.mood = None;
        }
        let urgent = matches!(self.mode, Mode::Alarm | Mode::Error);
        let mood = self.mood.filter(|_| !urgent && !self.muted);
        let muted = self.muted && !self.firmware;
        // Пока Джарвис говорит, подсветка музыки на кольце не прерывается: ни речью, ни настроением.
        let ring_music_on = self.midi.music.is_some_and(|l| l.ring_enabled) || self.midi.brightness > 0.004;
        let logo_muted = self.logo_muted();
        let music_allowed = self.mode.keeps_music_lights() && self.vol_flash.is_none() && (!self.muted || logo_muted);
        let sound = (music_allowed && self.midi.music_active()).then(|| self.midi.meter.frame(now));
        if let Some(sound) = &sound {
            crate::plugin_feed::publish_sound(sound);
        }
        let ring_sound = sound.as_ref().filter(|_| ring_music_on);

        let k = 1.0 - (-dt / 0.04).exp();
        self.level += (self.target - self.level) * k;
        self.target *= (-dt / 0.06).exp();
        self.hear += (self.hear_t - self.hear) * k;
        self.hear_t *= (-dt / 0.06).exp();
        let t = self.since.elapsed().as_secs_f64();
        let speaking = self.mode == Mode::Speaking;
        let fresh = (self.lvl_at.elapsed() < Duration::from_millis(400)).then_some(self.level.min(1.0));
        let voice = speaking.then(|| fresh.unwrap_or_else(|| self.speech_level(t)));

        // Дисплей: клип события, глазки состояния или настроения, эквалайзер, часы.
        let expression = mood.filter(|_| self.eyes && !self.wave).map(|show| Expression::Mood(show.mood))
            .or_else(|| self.dialogue_face().map(Expression::Mode))
            .or_else(|| self.midi.music.filter(|l| self.mode == Mode::Off && (!self.muted || logo_muted)
                && l.display == crate::music::PluginDisplayMode::Eyes)
                .map(|_| Expression::Mode(Mode::Off)));
        // Кольцо громкости при этом рисует сама Алиса.
        let hers = self.firmware && volume.is_some();
        let dim = self.dim;
        let display_busy = self.render_display_with(sound.as_ref(), expression.map(|e| (e, dt, voice)), volume_frame);

        // Последние 10 секунд таймера — штатный отсчёт на кольце, ровно к сигналу.
        if self.countdown_at.is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_millis(400))
            && let Some(cb) = &self.countdown_fn
        {
            self.countdown_at = Some(now);
            let counting = self.ring_clip.as_ref().is_some_and(|c| c.kind == crate::led_scene::ClipKind::Countdown);
            let other = self.ring_clip.as_ref().is_some_and(|c| c.kind == crate::led_scene::ClipKind::Swipe);
            let remaining = cb();
            if counting && remaining.is_none() { self.ring_clip = None; }
            if !counting && !other && self.mode.keeps_music_lights()
                && let Some(left) = remaining.filter(|left| *left > Duration::from_millis(300))
                && let Some(clip) = crate::led_scene::countdown_clip(left)
            {
                self.ring_clip = Some(clip);
            }
        }
        let clip = self.ring_clip.as_ref().and_then(|c| c.frame(now).map(|f| (c.kind, f)));
        if clip.is_none() {
            self.ring_clip = None;
        }

        // Кольцо и кнопка: пока активна Алиса (Mode::Off), отдаём управление без очистки кадра.
        if self.alice_owns_ring(now) || self.ring_left_to_alice() || hers {
            self.yield_midi_lights();
        } else {
            // При смене картинки — плавный переход из того, что горит сейчас.
            // Главнее громкость, потом будильник и ошибка, разовые анимации (смах, погода, отсчёт),
            // выключенный микрофон, ночник, музыка, настроение и состояние Джарвиса.
            // Музыку перебивает только «слушаю» и «думаю»: голос Джарвиса её не прерывает.
            let urgent_mode = matches!(self.mode, Mode::Alarm | Mode::Error);
            let clip = clip.filter(|_| !urgent_mode);
            let lamp = self.lamp.as_ref().filter(|_| self.mode.allows_lamp());
            let watch = self.stopwatch_light();
            let kind = if volume.is_some() {
                1
            } else if urgent_mode {
                10 + self.mode as u8
            } else if let Some((clip_kind, _)) = clip {
                20 + clip_kind as u8
            } else if muted && !logo_muted && self.mode == Mode::Off {
                2
            } else if let Some(lamp) = lamp {
                30 + lamp.lamp as u8
            } else if ring_sound.is_some() {
                5
            } else if mood.is_some() {
                3
            } else if self.mode != Mode::Off {
                10 + self.mode as u8
            } else if let Some(light) = watch {
                if light == StopwatchLight::Paused { 7 } else { 6 }
            } else if logo_muted {
                2
            } else {
                0
            };
            if self.midi.ring_kind != Some(kind) {
                // громкость и смах трека — сразу, остальное перетекает
                let cut = kind == 1 || kind == 20 + crate::led_scene::ClipKind::Swipe as u8;
                if self.midi.ring_kind.is_some() {
                    if let Some(strip) = &mut self.midi.ring { if cut { strip.cut() } else { strip.crossfade() } }
                    if let Some(strip) = &mut self.midi.logo { if cut { strip.cut() } else { strip.crossfade() } }
                }
                self.midi.ring_kind = Some(kind);
            }
            let ring_dim = ring_factor(dim, kind >= 30);
            if let Some(strip) = &mut self.midi.ring { strip.set_dim(ring_dim); }
            if let Some(strip) = &mut self.midi.logo { strip.set_dim(ring_dim); }
            let painted = if let Some((_, (level, opacity))) = volume {
                self.midi_volume(level, opacity);
                true
            } else if urgent_mode {
                self.midi_mode_lights(t, dt, fresh);
                true
            } else if let Some((_, (ring, logo))) = clip {
                let (ring, logo) = (self.calibrate(ring), self.calibrate(logo));
                self.midi_paint(&ring, &logo, 1.0);
                true
            } else if muted && !logo_muted && self.mode == Mode::Off {
                let (r, g, b) = self.matrix.apply(1.0, 0.0, 0.0);
                let ring: [crate::led_midi::Rgb; crate::led_midi::RING] =
                    std::array::from_fn(|i| if i % 2 == 0 { [r * 0.35, g * 0.35, b * 0.35] } else { [0.0; 3] });
                if let Some(strip) = &mut self.midi.ring {
                    strip.paint(&ring, 1.0);
                }
                if let Some(logo) = &mut self.midi.logo {
                    logo.paint(&[[0.0; 3]; crate::led_midi::LOGO], 1.0);
                }
                true
            } else if let Some(lamp) = lamp {
                let (ring, logo) = lamp.frame(now);
                let (ring, logo) = (self.calibrate(ring), self.calibrate(logo));
                self.midi_paint(&ring, &logo, 1.0);
                true
            } else if let Some(sound) = ring_sound {
                self.midi_music_frame(sound);
                true
            } else if let Some(show) = mood {
                let matrix = self.matrix;
                let paint = move |hue: f64| {
                    let [r, g, b] = crate::led_midi::vivid(hue);
                    let (r, g, b) = matrix.apply(r, g, b);
                    [r, g, b]
                };
                let since = now.saturating_duration_since(show.start).as_secs_f64();
                // мягко появляется и мягко уходит
                let left = show.until.saturating_duration_since(now).as_secs_f64();
                let fade = (since / 0.25).min(left / 0.4).clamp(0.0, 1.0);
                let (ring, logo) = self.midi.halo.mood(show.mood, since, dt, voice, &paint);
                let brightness = self.bright_k.clamp(0.4, 1.0) * fade;
                self.midi_paint(&ring, &logo, brightness);
                true
            } else if self.mode != Mode::Off {
                self.midi_mode_lights(t, dt, fresh);
                true
            } else if let Some(light) = watch {
                let (ring, logo) = light.ring_frame(now, crate::hardware::station_model().id == "midi");
                self.midi_paint(&self.calibrate(ring), &self.calibrate([logo; crate::led_midi::LOGO]), self.bright_k);
                true
            } else if logo_muted {
                self.midi_paint(&[[0.0; 3]; crate::led_midi::RING], &[[0.0; 3]; crate::led_midi::LOGO], 1.0);
                true
            } else {
                false
            };
            if !painted {
                // гаснет плавно, и только потом кольцо возвращается системе
                let fading = self.midi.ring.as_ref().is_some_and(|s| s.fading() && s.lit())
                    || self.midi.logo.as_ref().is_some_and(|s| s.fading() && s.lit());
                if fading {
                    self.midi_paint(&[[0.0; 3]; crate::led_midi::RING], &[[0.0; 3]; crate::led_midi::LOGO], 1.0);
                } else {
                    self.restore_midi();
                }
            }
        }

        if !display_busy && !self.clock.is_empty() {
            if self.mode == Mode::Off || self.midi.display.is_some() {
                self.draw_clock_time();
            } else {
                self.draw_clock_mode(t, minute_edge(unix_now()));
            }
        }
    }

    /// Цвета прошивки → цвета этого корпуса (калибровка колонки).
    fn calibrate<const N: usize>(&self, px: [crate::led_midi::Rgb; N]) -> [crate::led_midi::Rgb; N] {
        px.map(|[r, g, b]| {
            let (r, g, b) = self.matrix.apply(r, g, b);
            [r, g, b]
        })
    }

    fn midi_paint(&mut self, ring: &[crate::led_midi::Rgb; crate::led_midi::RING], logo: &[crate::led_midi::Rgb; crate::led_midi::LOGO], brightness: f64) {
        if let Some(strip) = &mut self.midi.ring {
            strip.paint(ring, brightness);
        }
        let muted = self.logo_muted().then(|| self.muted_logo());
        if let Some(strip) = &mut self.midi.logo {
            match &muted {
                Some(red) => strip.paint(red, 1.0),
                None => strip.paint(logo, brightness),
            }
        }
        self.publish_midi_leds();
    }

    /// Плагинам (#146): что сейчас горит на кольце и кнопке.
    fn publish_midi_leds(&self) {
        if let Some(ring) = &self.midi.ring {
            let logo = self.midi.logo.as_ref().map_or([[0.0; 3]; crate::led_midi::LOGO], |l| *l.shown());
            crate::plugin_feed::publish_leds(ring.shown(), &logo);
        }
    }

    /// Громкость на кольце Миди: дуга цвета Джарвиса с ярким кончиком.
    fn midi_volume(&mut self, level: f64, opacity: f64) {
        use crate::led_midi::{LOGO, RING};
        if self.effective_style()=="native" && let Some(pat) = &self.catalog.volume {
            let px = pat.sample_volume_level(level,RING);
            let ring = self.calibrate(std::array::from_fn(|i|px[i]));
            self.midi_paint(&ring,&[ring[0];LOGO],opacity*self.bright_k);
            return;
        }
        // Один спокойный цвет Джарвиса (никакого зелёного-красного): дуга растёт по кругу,
        // её кончик ярче — видно, куда шагнули. Сама дуга плавно доезжает до нового уровня.
        let pal = self.palette.get(Mode::Speaking);
        let (r, g, b) = (pal[0], pal[1], pal[2]);
        let fill = level * RING as f64 / 10.0;
        let ring: [crate::led_midi::Rgb; RING] = std::array::from_fn(|i| {
            let k = if level <= 0.0 { 0.0 } else { (fill - i as f64).clamp(0.0, 1.0) };
            let head = if level > 0.0 { (1.0 - (fill - 0.5 - i as f64).abs()).clamp(0.0, 1.0) } else { 0.0 };
            let k = (0.45 * k).max(head);
            [r * k, g * k, b * k]
        });
        let brightness = opacity * self.bright_k.clamp(0.15, 0.85);
        self.midi_paint(&ring, &[[0.0; 3]; LOGO], brightness);
    }

    /// Состояние Джарвиса на кольце Миди: свои живые анимации или выбранные системные паттерны.
    fn midi_mode_lights(&mut self, t: f64, dt: f64, voice: Option<f64>) {
        use crate::led_midi::{LOGO, RING};
        let mode = self.mode;
        let pal = self.palette.get(mode);
        let color = [pal[0], pal[1], pal[2]];
        // Будильник и таймер звенят штатной анимацией прошивки (зелёные волны), если она есть.
        if mode == Mode::Alarm
            && let Some(pat) = self.midi.ringing.get_or_insert_with(crate::led_scene::ringing_pattern).clone()
            && let Some(px) = pat.sample((t * 1000.0).max(0.0) as u64, RING)
        {
            let ring: [crate::led_midi::Rgb; RING] = self.calibrate(std::array::from_fn(|i| px[i % px.len()]));
            let mean = ring.iter().fold([0.0; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]).map(|v| v / RING as f64);
            self.midi_paint(&ring, &[mean; LOGO], 1.0);
            return;
        }
        let style = self.effective_style().to_string();
        if style == "native" && mode == Mode::Speaking && self.catalog.get(mode).is_none() {
            let v = voice.unwrap_or(0.0).clamp(0.0,1.0).sqrt();
            let ring = self.calibrate(std::array::from_fn(|i| {
                let x = (i as f64 / RING as f64 - 0.5).abs()*2.0;
                let d = x / (0.15+0.85*v);
                let (a,b,f) = if d < 0.5 {
                    ([55.,15.,255.],[50.,187.,232.],d*2.0)
                } else { ([50.,187.,232.],[7.,221.,146.],(d*2.0-1.0).min(1.0)) };
                let k = ((1.08-d)*6.0).clamp(0.0,1.0)*(0.35+0.65*v);
                std::array::from_fn(|j| (a[j]+(b[j]-a[j])*f)*k/255.)
            }));
            self.midi_paint(&ring,&[ring[RING/2];LOGO],self.bright_k);
            return;
        }
        if style != "builtin"
            && let Some(pat) = self.catalog.get(mode)
        {
            let elapsed_ms = (t * 1000.0).max(0.0) as u64;
            let Some(groups) = pat.sample(elapsed_ms, RING) else {
                self.until = Some(Instant::now());
                self.midi_paint(&[[0.0; 3]; RING], &[[0.0; 3]; LOGO], 1.0);
                return;
            };
            let max_luma = pat.max_luma.max(0.05);
            let bright_k = self.bright_k.clamp(0.0, 1.0);
            let matrix = self.matrix;
            let pixel = |rgb: [f64; 3]| -> crate::led_midi::Rgb {
                if style == "native" {
                    let (r, g, b) = matrix.apply(rgb[0], rgb[1], rgb[2]);
                    [r * bright_k, g * bright_k, b * bright_k]
                } else {
                    let luma = (0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2]).max(rgb[0].max(rgb[1]).max(rgb[2]));
                    let wave = (luma / max_luma).clamp(0.0, 1.0);
                    color.map(|c| c * wave)
                }
            };
            let ring: [crate::led_midi::Rgb; RING] = std::array::from_fn(|i| {
                let k = if mode == Mode::Listening { Self::doa_multiplier(self.doa,RING,i) } else { 1.0 };
                pixel(groups[i % groups.len()]).map(|v|v*k)
            });
            let mean = groups.iter().fold([0.0; 3], |acc, g| [acc[0] + g[0], acc[1] + g[1], acc[2] + g[2]])
                .map(|v| v / groups.len().max(1) as f64);
            let logo = self.midi.logo_pattern.as_ref().and_then(|p|p.sample(elapsed_ms,LOGO))
                .map(|px|std::array::from_fn(|i|pixel(px[i]))).unwrap_or([pixel(mean);LOGO]);
            self.midi_paint(&ring, &logo, 1.0);
            return;
        }
        let doa = self.doa.filter(|(_, at)| at.elapsed() < Duration::from_secs(4)).map(|(deg, _)| deg);
        let (ring, logo) = self.midi.halo.mode(mode, t, dt, voice, self.hear, doa, color);
        self.midi_paint(&ring, &logo, 1.0);
    }

    /// Часы на дисплее, пока его не занимают глазки, клип или эквалайзер.
    fn draw_clock_time(&mut self) {
        let Some(time) = self.read_clock() else { return };
        let now = Instant::now();
        let eff_style = self.midi.playback.effective_style();
        let show_progress = !time.timer && !time.preview && time.timer_elapsed.is_none()
            && (eff_style.is_progress() || self.midi.playback.has_custom_text());
        let progress_view = show_progress
            .then(|| self.midi.playback.view(eff_style, now))
            .flatten();
        self.midi.playback.last_drawn = progress_view;
        if self.mini2_display() {
            let frame = match progress_view {
                Some(view) => {
                    let peak = gamma_brightness(f64::from(time.brightness) / 100.0, 100) as u8;
                    crate::led_midi::progress_frame(view, peak, time.dot, false, None)
                }
                None => Self::clock_frame(&time),
            };
            self.draw_mini2_frame(&frame);
            return;
        }
        if let Some(display) = &self.midi.display {
            if display.clock(Self::clock_frame(&time)).is_ok() { return; }
            // A failed commit must not mark any individual digit as current.
            for c in &mut self.clock { c.last = -1; }
        }
        if self.segment_clock_display() && !self.note_blocked() && !note_clock_busy(&time) {
            let level = gamma_brightness(f64::from(time.brightness) / 100.0, 100) as u8;
            if let Some(frame) = self.midi.note.as_mut().and_then(|note| note.frame(now, level)) {
                self.draw_segment_clock_frame(&frame);
                return;
            }
        }
        let ClockReading {hh,mm,brightness,dot,..} = time;
        let has_center_dash = self.clock.iter().any(|c| c.color == "m1" || c.color == "m2");
        let (mask, show_colon, show_dash) = match progress_view {
            Some(crate::led_midi::ClockView::Time(a, b)) => (clock_digits_mask(a, b), true, false),
            Some(crate::led_midi::ClockView::Chapter { current, total }) => {
                let (m, has_sep) = crate::led_midi::chapter_digits_mask(current, total, has_center_dash);
                (m, false, has_sep)
            }
            Some(crate::led_midi::ClockView::Text(m)) => (m, false, false),
            None => (clock_digits_mask(hh, mm), true, false),
        };
        self.frames += 1;
        let rewrite = self.frames % 60 == 0;
        for c in &mut self.clock {
            // двоеточие между часами и минутами — средние точки p3 и q3
            let colon = show_colon && (c.color == "p3" || c.color == "q3");
            let dash = show_dash && (c.color == "m1" || c.color == "m2");
            let lit = dot.is_some_and(|i| crate::led_midi::SEGMENTS[i] == c.color) || colon || dash || clock_seg_lit(&c.color, self.clock_one_based, &mask).unwrap_or(false);
            // в тёмной комнате часы тише
            let base = f64::from(brightness) / 100.0;
            let v = if lit { clock_brightness(base, c.max, self.dim) } else { 0 };
            c.write_segment(v, rewrite);
        }
    }

    fn orion_music(&self) -> bool {
        !self.muted
            && (self.station3.as_ref().is_some_and(|s| s.playing())
                || (self.midi.orion_playing && self.rear.reactive()))
    }

    fn draw_station3_clock(&mut self, sound: Option<&crate::music_meter::Sound>) {
        if self.station3.is_none() { return; }
        let time = self.read_clock();
        let now = Instant::now();
        // Настроение истекает и под шкалой, и когда матрица отдана Алисе.
        if self.mood.is_some_and(|m| now >= m.until) { self.mood = None; }
        // Шкала громкости и анимации поверх часов важнее прогресса трека.
        if time.is_some()
            && let Some(screen) = self.station3.as_mut()
            && let Some(frame) = screen.overlay(now)
        {
            screen.show_pixels(frame);
            return;
        }
        let eff_style = self.midi.playback.effective_style();
        let has_custom = self.midi.playback.has_custom_text();
        if let Some(t) = &time {
            use crate::led_face::Expression;
            let mode = self.dialogue_face();
            let expression = match mode {
                Some(m @ (Mode::Alarm | Mode::Error)) => Some(Expression::Mode(m)),
                Some(m) => self.mood.map(|show| Expression::Mood(show.mood)).or(Some(Expression::Mode(m))),
                None if self.eyes && !self.muted && !self.off => self.mood.map(|show| Expression::Mood(show.mood)),
                None => None,
            };
            let screen = self.station3.as_mut().unwrap();
            if t.timer || t.preview || t.timer_elapsed.is_some() || t.brightness == 0 || !self.eyes || self.muted {
                screen.cancel_face();
            } else if let Some(e) = expression {
                let level = clock_brightness(f64::from(t.brightness) / 100.0, 255, self.dim) as u8;
                screen.show_face(e, now, level);
                return;
            } else {
                screen.finish_face(now);
            }
        }
        // Короткий показ: после громкости, глазок и разговора, но раньше музыки.
        if let Some(t) = time.as_ref().filter(|t| !self.note_blocked() && !note_clock_busy(t)) {
            let level = clock_brightness(f64::from(t.brightness) / 100.0, 255, self.dim) as u8;
            if let Some(frame) = self.midi.note.as_mut().and_then(|note| note.frame(now, 1)) {
                let mask = std::array::from_fn(|digit| std::array::from_fn(|i| frame[digit * 7 + i] > 0));
                let screen = self.station3.as_mut().unwrap();
                if frame[36] > 0 { screen.clock(&mask, false, level) } else { screen.custom(&mask, false, level) }
                return;
            }
        }
        let progress_view = time.as_ref().and_then(|t| {
            (!t.timer && !t.preview && t.timer_elapsed.is_none() && (eff_style.is_progress() || has_custom))
                .then(|| self.midi.playback.view(eff_style, now))
                .flatten()
        });
        self.midi.playback.last_drawn = progress_view;
        let (dim, screen) = (self.dim, self.station3.as_mut().unwrap());
        match time {
            Some(time) => {
                let level = clock_brightness(f64::from(time.brightness) / 100.0, 255, dim) as u8;
                if progress_view.is_none() && !time.timer && !time.preview && time.timer_elapsed.is_none()
                    && time.brightness > 0 && self.mode == Mode::Off && !self.muted
                    && let Some(sound) = sound
                    && screen.show_eq(sound, now, level)
                {
                    return;
                }
                match progress_view {
                    Some(crate::led_midi::ClockView::Time(a, b)) => {
                        screen.clock(&clock_digits_mask(a, b), time.dot.is_some(), level);
                    }
                    Some(crate::led_midi::ClockView::Chapter { current, total }) => {
                        screen.chapter(current, total, time.dot.is_some(), level);
                    }
                    Some(crate::led_midi::ClockView::Text(mask)) => {
                        screen.custom(&mask, time.dot.is_some(), level);
                    }
                    None => {
                        screen.clock(&clock_digits_mask(time.hh, time.mm), time.dot.is_some(), level);
                    }
                }
            }
            None => screen.forget(),
        }
    }

    fn mini2_display(&self) -> bool {
        self.clock_one_based && self.clock.iter().any(|c| {
            c.path.parent().and_then(Path::file_name)
                .is_some_and(|name| name.to_string_lossy().starts_with("mini2:white:clock"))
        })
    }

    /// Какие часы есть для короткого показа: четыре семисегментных знакоместа или матрица Станции 3.
    fn note_kind(&self) -> Option<&'static str> {
        if self.station3.is_some() {
            Some("matrix")
        } else if self.midi.display.is_some() || self.mini2_display() || self.segment_clock_display() {
            Some("segments")
        } else {
            None
        }
    }

    /// Короткий показ ждёт: громкость, будильник, ошибка, выключенный микрофон, разговор
    /// и таймер Алисы на часах важнее.
    fn note_blocked(&self) -> bool {
        self.off || self.mode != Mode::Off || self.muted || self.vol_flash.is_some() || self.midi.alice_timer
    }

    /// Новый короткий показ сменяет прежний. false — на этой колонке показать нечем.
    fn set_note(&mut self, text: &str, lasts: Duration) -> bool {
        if self.off || self.note_kind().is_none() { return false; }
        let now = Instant::now();
        let Some(text) = crate::led_midi::TrackTitle::text(text, now) else { return false };
        if self.midi.show.as_ref().is_some_and(|show| show.note()) {
            self.end_show();
        }
        self.midi.note = Some(ClockNote { text, lasts, shown: None, expires: now + NOTE_WAIT });
        true
    }

    /// Мини 2: короткий показ идёт разовой анимацией, она закрывает и потом возвращает цифры Алисы.
    fn start_mini2_note(&mut self, now: Instant) {
        if self.midi.note.is_none() || self.midi.show.is_some() || !self.mini2_display() || self.note_blocked()
            || self.read_clock().is_some_and(|r| note_clock_busy(&r))
        {
            return;
        }
        if let Some(note) = self.midi.note.take().filter(|note| note.alive(now)) {
            self.start_show(crate::led_mini2::Show::text(note.text, note.lasts));
        }
    }

    /// Часы Plum с нумерованными сегментами a0..g3: на них можно показать число громкости.
    fn segment_clock_display(&self) -> bool {
        !self.clock_one_based && self.clock.iter().filter(|c| plum_segment_index(&c.color).is_some()).count() >= 7
    }

    // Раскладка общая с Мини 3. Модель определяем отдельно, чтобы не
    // перекрывать её собственную анимацию и цифры громкости.
    fn lite2_eyes(&self) -> bool {
        self.midi.lite2 && self.eyes && !self.wave && !self.muted && self.segment_clock_display()
    }

    fn draw_lite2_face(&mut self, minute_edge: bool) -> bool {
        if !self.midi.lite2 { return false; }
        let Some(mode @ (Mode::Listening | Mode::Thinking | Mode::Speaking)) = self.dialogue_face() else {
            self.midi.expression = None;
            return false;
        };
        if let Some(reading) = self.read_clock() && note_clock_busy(&reading) {
            self.midi.expression = None;
            self.draw_clock_time();
            return true;
        }
        let expression = crate::led_face::Expression::Mode(mode);
        let frame = self.clock_face_frame(expression, self.since);
        if minute_edge || self.frames % 12 == 0 {
            for c in &mut self.clock { c.last = -1; }
        }
        self.draw_segment_clock_frame(&frame);
        true
    }

    fn draw_segment_clock_frame(&mut self, frame: &crate::led_midi::Frame) {
        self.frames += 1;
        let rewrite = self.frames % 60 == 0;
        for c in &mut self.clock {
            // двоеточие нужно короткому показу времени; число громкости его не зажигает
            let colon = match c.color.as_str() { "p3" => Some(36), "q3" => Some(41), _ => None };
            let v = match plum_segment_index(&c.color).or(colon) {
                Some(i) => {
                    let pct = frame[i];
                    if pct == 0 {
                        0
                    } else {
                        ((f64::from(pct) / 100.0 * c.max as f64 * self.dim).round() as i64).clamp(1, c.max)
                    }
                }
                None => 0,
            };
            c.write_segment(v, rewrite);
        }
    }

    fn draw_mini2_frame(&mut self, frame: &crate::led_midi::Frame) {
        self.frames += 1;
        for c in &mut self.clock {
            let v = match mini2_index(&c.color) {
                Some(i) => {
                    let pct = frame[i];
                    if pct == 0 { 0 } else {
                        ((f64::from(pct) / 100.0 * c.max as f64 * self.dim).round() as i64).clamp(1, c.max)
                    }
                }
                None => 0,
            };
            c.write_segment(v, self.frames % 60 == 0);
        }
    }

    /// Перед разговором запоминаем, что на часах прошивки было именно время, а не её таймер.
    fn remember_firmware_minute(&mut self) {
        self.midi.saved_minute = self.midi.wall_fn.as_ref().map(|now| now()).and_then(|(hh, mm)| {
            // Утром прошивка может писать и «09:05», и « 9:05».
            [true, false].into_iter().find(|&zero| {
                let mask = firmware_digits(hh, mm, zero);
                let mut digits = self.clock.iter()
                    .filter_map(|c| Some((clock_seg_lit(&c.color, self.clock_one_based, &mask)?, *self.saved.get(&c.path)?)))
                    .peekable();
                digits.peek().is_some() && digits.all(|(lit, value)| lit == (value > 0))
            }).map(|zero| (hh, mm, zero))
        });
    }

    /// Пока шёл разговор, минута могла смениться: возвращаем верное время прежней яркостью.
    fn advance_firmware_minute(&mut self) {
        let Some(then) = self.midi.saved_minute.take() else { return };
        let Some(now) = self.midi.wall_fn.as_ref().map(|now| now()).filter(|now| *now != (then.0, then.1)) else { return };
        let mask = firmware_digits(now.0, now.1, then.2);
        let level = self.clock.iter()
            .filter(|c| clock_seg_lit(&c.color, self.clock_one_based, &mask).is_some())
            .filter_map(|c| self.saved.get(&c.path)).copied().max().unwrap_or(0);
        for c in &self.clock {
            if let Some(lit) = clock_seg_lit(&c.color, self.clock_one_based, &mask)
                && let Some(value) = self.saved.get_mut(&c.path)
            {
                *value = if lit { level } else { 0 };
            }
        }
    }

    /// Громкость речи для анимации. Куски голоса приходят быстрее, чем звучат: когда они закончились,
    /// а очередь плеера ещё играет, полоски дышат сами, как кольцо.
    fn speech_level(&self, t: f64) -> f64 {
        if self.mode != Mode::Speaking || self.lvl_at.elapsed() < Duration::from_millis(400) {
            return self.level;
        }
        0.3 + 0.3 * (2.0 * PI * t * 1.7).sin().max(0.0).powi(2)
    }

    /// Старая анимация состояний на часах — когда глазки выключены.
    fn draw_clock_mode(&mut self, t: f64, minute_edge: bool) {
        if let Some(flash) = self.midi.mini3_volume {
            if let Some((level, opacity)) = flash.sample(Instant::now()) {
                let pct = (60.0 * opacity).round() as u8;
                let frame = crate::led_midi::number_frame((level * 10.0).round() as u32, self.vol_dir >= 0, pct);
                self.draw_segment_clock_frame(&frame);
                return;
            }
            self.midi.mini3_volume = None;
            // После числа прошивка могла вернуть время поверх нашей последней записи.
            for c in &mut self.clock { c.last = -1; }
        }
        if self.draw_lite2_face(minute_edge) { return; }
        if let Some(expression) = self.mini2_dialogue_face() {
            // Свои глазки вместо анимации прошивки; Алиса может дописать на часы своё — тогда перерисуем всё.
            let level = self.talk_level(self.bright_k);
            let rewrite = minute_edge || self.alice_drew_on_clock();
            let started = self.since;
            let frame = self.clock_face_frame(expression, started);
            self.draw_alice_frame(&frame, level, rewrite);
            return;
        }
        if self.mini2_display() && let Some(anim) = crate::led_mini2::mode_clock(self.mode) {
            // Будильник виден, даже если подсветка почти погашена.
            let bright = if self.mode == Mode::Alarm { self.bright_k.max(0.6) } else { self.bright_k };
            let level = self.talk_level(bright);
            let rewrite = minute_edge || self.alice_drew_on_clock();
            self.draw_alice_frame(&anim.frame_at(t), level, rewrite);
            return;
        }
        let pal = self.palette.get(self.mode);
        let (mode, one_based, level, hear) = (self.mode, self.clock_one_based, self.speech_level(t), self.hear);
        self.frames += 1;
        let k = (pal.iter().fold(0f64, |a, &v| a.max(v)) * 1.6).min(1.0);
        // В начале минуты прошивка рисует свои цифры, а кеш сегментов об этом не знает.
        let rewrite = minute_edge || self.frames % 12 == 0;
        let dim = self.active_clock_dim();
        for c in self.clock.iter_mut() {
            let s = Self::clock_shape_at(mode, one_based, level, hear, &c.color, t);
            let v = clock_brightness(k * s, c.max, dim);
            c.write_segment(v, rewrite);
        }
    }

    /// Здесь яркость умножается после гаммы, поэтому нижняя граница своя.
    fn active_clock_dim(&mut self) -> f64 {
        if self.auto_dim && self.midi.ring.is_none() && self.midi.display.is_none() {
            active_dim(self.ambient.factor(Instant::now()), ACTIVE_CLOCK_DIM, true)
        } else {
            self.dim
        }
    }

    fn talk_level(&mut self, bright: f64) -> f64 {
        clock_brightness((bright * 1.6).min(1.0), 255, self.active_clock_dim()) as f64 / 255.0
    }

    /// Разовая анимация вне разговора не ярче самих часов: ночью они тусклые или погашены.
    fn show_level(&mut self, over_alice: bool) -> f64 {
        if self.mode != Mode::Off {
            return self.talk_level(self.bright_k);
        }
        if over_alice {
            return self.clock.iter()
                .filter_map(|c| Some(*self.saved.get(&c.path)? as f64 / c.max as f64))
                .fold(0.0, f64::max);
        }
        self.read_clock().map_or(0.0, |time| gamma_brightness(f64::from(time.brightness) / 100.0, 100) as f64 / 100.0 * self.dim)
    }

    /// Проверяем несколько погашенных сегментов. Прошивка могла зажечь их,
    /// когда обновила время или показала паузу поверх анимации.
    fn alice_drew_on_clock(&self) -> bool {
        self.clock.iter()
            .filter(|c| c.last == 0 && matches!(c.color.as_str(), "b1" | "b2" | "b3" | "b4" | "plus1"))
            .any(|c| read_int(&c.path) > 0)
    }

    /// Кадр анимации Алисы на часах Мини 2.
    fn draw_alice_frame(&mut self, frame: &crate::led_midi::Frame, level: f64, rewrite: bool) {
        self.frames += 1;
        for c in &mut self.clock {
            let v = match mini2_index(&c.color).map_or(0, |i| frame[i]) {
                pct if pct == 0 || level <= 0.0 => 0,
                pct => ((f64::from(pct) / 100.0 * level * c.max as f64).round() as i64).clamp(1, c.max),
            };
            c.write_segment(v, rewrite || self.frames % 12 == 0);
        }
    }

    /// Разовая анимация Алисы на Мини 2. Время на часах она закрывает ненадолго.
    fn start_show(&mut self, mut show: crate::led_mini2::Show) {
        self.end_show();
        show.over_alice = show.clock.is_some() && self.read_clock().is_none();
        if self.mode == Mode::Off && show.over_alice {
            // В разговоре её цифры уже запомнены.
            for c in &self.clock {
                self.saved.insert(c.path.clone(), read_int(&c.path));
            }
            self.remember_firmware_minute();
        }
        self.midi.show = Some(show);
    }

    fn end_show(&mut self) {
        let Some(show) = self.midi.show.take() else { return };
        for c in &mut self.clock {
            c.last = -1;
        }
        if self.mode != Mode::Off { return; }
        if show.ring.is_some() {
            self.finish_idle_overlay();
        }
        if show.over_alice {
            self.advance_firmware_minute();
            for c in &self.clock {
                if let Some(&v) = self.saved.get(&c.path).filter(|v| **v >= 0) {
                    write(&c.path, v);
                }
            }
        }
    }

    /// Кадр разовой анимации: `Some(true)` — часы заняты ею. В разговоре кольцо остаётся за ним.
    fn draw_show(&mut self, now: Instant) -> Option<bool> {
        let show = self.midi.show.clone()?;
        let Some(at) = show.elapsed(now) else {
            self.end_show();
            return None;
        };
        // Будильник, ошибка и выключенный микрофон важнее мимики — как на Миди.
        if show.expression().is_some() && (matches!(self.mode, Mode::Alarm | Mode::Error) || self.muted) {
            self.end_show();
            return None;
        }
        // Текст уступает часы и таймеру Джарвиса.
        if show.note() && (self.note_blocked() || self.read_clock().is_some_and(|r| note_clock_busy(&r))) {
            self.end_show();
            return None;
        }
        let frame = match show.expression() {
            Some(expression) => Some(self.clock_face_frame(expression, show.started())),
            None => show.frame(at),
        };
        if let Some(frame) = &frame {
            let level = self.show_level(show.over_alice);
            let rewrite = show.over_alice && self.alice_drew_on_clock();
            self.draw_alice_frame(frame, level, rewrite);
        }
        if self.mode == Mode::Off && !self.muted
            && let Some(px) = show.ring.as_ref().and_then(|ring| ring.sample(at.as_millis() as u64, crate::led_midi::RING))
        {
            let ring = self.calibrate(std::array::from_fn(|i| px[i % px.len()]));
            self.paint_sysfs_ring(&ring, self.bright_k);
        }
        Some(frame.is_some())
    }

    fn mini1_mode_pixels(
        pal: &Rgbw,
        mode: Mode,
        lvl_elapsed: Duration,
        level: f64,
        doa: Option<(f64, Instant)>,
        t: f64,
        dim: f64,
    ) -> [[u8; 3]; crate::mini1::PIXELS] {
        std::array::from_fn(|i| {
            let s = Self::shape_at(mode, crate::mini1::PIXELS, lvl_elapsed, level, doa, i, t);
            [
                gamma_brightness(pal[0] * s * dim, 255) as u8,
                gamma_brightness(pal[1] * s * dim, 255) as u8,
                gamma_brightness(pal[2] * s * dim, 255) as u8,
            ]
        })
    }

    /// Кольцо что-то сообщает: разговор, громкость, будильник.
    fn active(&self) -> bool {
        self.mode != Mode::Off || self.vol_flash.is_some()
    }

    fn ambient_dim(&mut self, now: Instant) -> f64 {
        if !self.auto_dim { return 1.0; }
        // Во время показа датчик видит собственный свет панели Станции 2.
        if self.station2.as_ref().is_some_and(|panel| panel.active()) { return self.dim; }
        if self.ambient.calibrated() {
            // Пользователь сам задал 1 % и 100 % по своей комнате: платформенные
            // нижние пороги (Миди, панель Станции 2) калибровку не перекрывают.
            // Разговор и громкость в темноте всё же остаются видимыми.
            let k = self.ambient.factor(now);
            return if self.active() { k.max(ACTIVE_CLOCK_DIM) } else { k };
        }
        if self.station2.is_some() {
            return self.ambient.factor(now).max(0.70);
        }
        let k = self.ambient.factor(now);
        if self.midi.display.is_some() || self.midi.ring.is_some() {
            crate::led_scene::midi_dim(k, self.ambient.has_sample())
        } else {
            active_dim(k, ACTIVE_RING_DIM, self.active())
        }
    }

    fn paint_stopwatch(&mut self, light: StopwatchLight, now: Instant) {
        let k = self.dim * self.bright_k;
        let matrix = self.matrix;
        let pixel = |i, n| {
            let [r, g, b] = light.pixel(now, i, n);
            let (r, g, b) = matrix.apply(r, g, b);
            [r * k, g * k, b * k]
        };
        if let Some(panel) = &mut self.station2 {
            panel.stopwatch(rgb_pwm(pixel(0, 1)), now);
        } else if let Some(mini) = &mut self.mini1 {
            mini.paint(std::array::from_fn(|i| rgb_pwm(pixel(i, crate::mini1::PIXELS))));
        } else if self.plum_ring() {
            let ring = self.calibrate(std::array::from_fn(|i| light.pixel(now, i, crate::led_midi::RING)));
            self.paint_sysfs_ring(&ring, self.bright_k);
        } else if !self.chans.is_empty() {
            self.begin_idle_overlay();
            let mono = self.chans.len() == self.groups;
            for c in &mut self.chans {
                if self.rear.owns(c) { continue; }
                let rgb = pixel(c.group, self.groups);
                let value = if mono { rgb[0].max(rgb[1]) } else { rgb.get(c.color_idx).copied().unwrap_or(0.0) };
                c.write_segment(gamma_brightness(value, c.max), false);
            }
        }
    }

    fn frame(&mut self) {
        let now = Instant::now();
        self.expire_plugin_ring(now);
        if self.midi.note.as_ref().is_some_and(|note| !note.alive(now)) {
            self.midi.note = None;
        }
        self.dim = self.ambient_dim(now);
        if let Some(display) = &mut self.midi.display {
            display.set_dim(self.dim);
            let alice = crate::alice::present();
            display.balance(alice, Instant::now());
            // Алису выключили посреди отсчёта: её таймера на дисплее больше нет.
            self.midi.alice_timer &= alice;
        }
        let orion_sound = (self.orion_music() && self.mode == Mode::Off)
            .then(|| self.midi.meter.orion_frame(now));
        self.rear.tick(now, orion_sound.as_ref());
        if self.rear.fenced() && std::mem::take(&mut self.backlight) {
            // Native output now owns the rear channels. Retire only the legacy
            // button state and its snapshots; the physical gate lives in rear.
            for (i, c) in self.chans.iter().enumerate().filter(|(_, c)| self.rear.owns(c)) {
                self.saved.remove(&c.path);
                if let Some(value) = self.idle_overlay.as_mut().and_then(|saved| saved.get_mut(i)) {
                    *value = 0;
                }
            }
        }
        // Один снимок спектра на кадр для штатного эквалайзера.
        self.draw_station3_clock(orion_sound.as_ref());
        if self.midi.ring.is_some() {
            self.midi_frame();
            return;
        }
        let now = Instant::now();
        if self.alice_owns_ring(now) || (self.plum_ring() && self.mode == Mode::Off && self.firmware_music) {
            self.end_show();
            if self.plum_ring() || self.stopwatch.is_some() || self.lamp.is_some() {
                if self.lamp.is_some() && !self.plum_ring() { self.lend_ring(); } else { self.finish_idle_overlay(); }
            }
            self.yield_midi_lights();
            if let Some(mini1) = &mut self.mini1 {
                mini1.release();
            }
            if let Some(panel) = &mut self.station2 {
                panel.release();
            }
            return;
        }
        let music_allowed = self.mode == Mode::Off && self.vol_flash.is_none() && !self.muted;
        if !music_allowed {
            self.restore_midi();
        }
        let sound = (music_allowed && self.midi.music_active())
            .then(|| orion_sound.unwrap_or_else(|| self.midi.meter.frame(Instant::now())));
        let display_playing = self.render_display(sound.as_ref());
        let muted = self.muted && !self.firmware;
        if self.vol_flash.is_some() || muted { self.begin_idle_overlay(); }
        if let Some(flash) = self.vol_flash {
            if let Some((level, opacity)) = flash.sample(Instant::now()) {
                if self.mini2_display() && let Some(reading) = self.read_clock() {
                    let pct = (f64::from(reading.brightness.max(60)) * opacity).round().clamp(0.0, 100.0) as u8;
                    let frame = crate::led_midi::number_frame((flash.to * 10.0).round() as u32, self.vol_dir >= 0, pct);
                    self.draw_mini2_frame(&frame);
                } else if self.segment_clock_display() {
                    let brightness = self.read_clock().map_or(60, |reading| reading.brightness.max(60));
                    let pct = (f64::from(brightness) * opacity).round().clamp(0.0, 100.0) as u8;
                    let frame = crate::led_midi::number_frame((flash.to * 10.0).round() as u32, self.vol_dir >= 0, pct);
                    self.draw_segment_clock_frame(&frame);
                }
                let groups = self.groups.max(1);
                let pattern = (self.effective_style() != "builtin")
                    .then(|| self.catalog.volume.as_ref())
                    .flatten()
                    .map(|pattern| pattern.sample_volume_level(level, groups));
                let progress = ((level - 1.0) / 9.0).clamp(0.0, 1.0);
                let red = (progress * 2.0).min(1.0);
                let green = ((1.0 - progress) * 2.0).min(1.0);
                let (r, g, b) = self.matrix.apply(red, green, 0.0);
                let fill = level * groups as f64 / 10.0;
                let brightness = opacity * self.bright_k.clamp(0.15, 0.85);
                if let Some(mini1) = &mut self.mini1 {
                    let dim = self.dim;
                    let pixels = std::array::from_fn(|i| {
                        let intensity = if level <= 0.0 {
                            0.0
                        } else if let Some(frames) = &pattern {
                            let [a, b, d] = frames[i % frames.len()];
                            a.max(b).max(d)
                        } else {
                            (fill - i as f64).clamp(0.0, 1.0)
                        };
                        let k = intensity * brightness * dim;
                        [
                            gamma_brightness(r * k, 255) as u8,
                            gamma_brightness(g * k, 255) as u8,
                            gamma_brightness(b * k, 255) as u8,
                        ]
                    });
                    mini1.paint(pixels);
                }
                for c in &mut self.chans {
                    if self.rear.owns(c) { continue; }
                    let intensity = if level <= 0.0 {
                        0.0
                    } else if let Some(frames) = &pattern {
                        let [a, b, d] = frames[c.group % frames.len()];
                        a.max(b).max(d)
                    } else {
                        (fill - c.group as f64).clamp(0.0, 1.0)
                    };
                    let chan = match c.color_idx {
                        0 => r,
                        1 => g,
                        2 => b,
                        _ => 1.0,
                    };
                    let value = gamma_brightness(chan * intensity * brightness * self.dim, c.max);
                    if value != c.last {
                        write(&c.path, value);
                        c.last = value;
                    }
                }
                return;
            }
            self.vol_flash = None;
            for c in &mut self.chans {
                if self.rear.owns(c) { continue; }
                c.last = -1;
            }
            for c in &mut self.clock {
                c.last = -1;
            }
        }
        if self.mode == Mode::Off {
            self.start_mini2_note(now);
            if let Some(clock_busy) = self.draw_show(now) {
                if !clock_busy && !self.clock.is_empty() { self.draw_clock_time(); }
                return;
            }
            let watch = self.stopwatch_light().filter(|_| sound.is_none());
            if let Some(panel) = &mut self.station2 {
                let music = self.midi.music.filter(|look| look.ring_enabled).zip(sound.as_ref());
                if self.muted || self.off {
                    panel.release();
                } else if let Some((look, sound)) = music {
                    panel.paint_music(sound, look, self.dim, now);
                } else if watch.is_none() && !panel.exiting() {
                    panel.release();
                } else {
                    panel.step_exit(now);
                }
            }
            if muted {
                if let Some(mini1) = &mut self.mini1 {
                    let v = gamma_brightness(0.35 * self.dim, 255) as u8;
                    mini1.paint([[v, 0, 0]; crate::mini1::PIXELS]);
                }
                if !self.chans.is_empty() {
                    for c in &mut self.chans {
                        if self.rear.owns(c) { continue; }
                        let v = if c.color == "red" { gamma_brightness(0.35 * self.dim, c.max) } else { 0 };
                        if v != c.last {
                            write(&c.path, v);
                            c.last = v;
                        }
                    }
                }
            } else if self.midi.plugin_ring.lease.is_some() {
                // The three physical zones latch the last accepted frame. Only
                // the ring is overridden; keep updating the normal display/clock.
                if let Some(sound) = &sound { crate::plugin_feed::publish_sound(sound); }
            } else if let Some(lamp) = &self.lamp {
                // Микрофон выключен, и красное кольцо рисует прошивка, или на нём ещё рисует Алиса.
                if self.muted || lamp.lent(now) { self.lend_ring(); } else { self.paint_lamp(now); }
            } else if let Some(light) = watch {
                self.paint_stopwatch(light, now);
            } else {
                if sound.is_none() { self.finish_idle_overlay(); }
                if let Some(mini1) = &mut self.mini1 {
                    mini1.release();
                }
                if let Some(sound) = &sound && self.station2.is_none() {
                    self.midi_music_frame(sound);
                }
            }
            if !display_playing && !self.clock.is_empty() && !self.draw_lite2_face(minute_edge(unix_now())) {
                self.draw_clock_time();
            }
            return;
        }
        self.level = self.level * 0.6 + self.target * 0.4;
        self.target *= 0.5;
        self.hear = self.hear * 0.6 + self.hear_t * 0.4;
        self.hear_t *= 0.5;
        let t = self.since.elapsed().as_secs_f64();
        let pal = self.palette.get(self.mode);
        let (mode, level, groups, lvl_elapsed, doa) =
            (self.mode, self.level, self.groups, self.lvl_at.elapsed(), self.doa);
        if let Some(panel) = &mut self.station2 {
            if self.muted {
                panel.release();
            } else {
                panel.paint(mode, pal, self.since.elapsed(), self.dim);
            }
            return;
        }
        // Волна идёт и поверх часов Алисы: после разговора сегменты возвращаются как были (#149).
        if !display_playing && !self.clock.is_empty() && self.draw_show(now) != Some(true) {
            self.draw_clock_mode(t, minute_edge(unix_now()));
        }
        let style = self.effective_style().to_string();
        if style != "builtin"
            && let Some(pat) = self.catalog.get(mode).cloned()
        {
            let elapsed_ms = (t * 1000.0).max(0.0) as u64;
            let sampled = pat.sample(elapsed_ms, groups.max(1));
            match sampled {
                None => {
                    self.until = Some(Instant::now());
                    if let Some(mini1) = &mut self.mini1 {
                        mini1.paint([[0; 3]; crate::mini1::PIXELS]);
                    }
                    for c in self.chans.iter_mut() {
                        if self.rear.owns(c) { continue; }
                        if c.last != 0 {
                            write(&c.path, 0);
                            c.last = 0;
                        }
                    }
                }
                Some(rgb_groups) => {
                    let max_luma = pat.max_luma.max(0.05);
                    let bright_k = self.bright_k.clamp(0.0, 1.0);
                    if let Some(mini1) = &mut self.mini1 {
                        let dim = self.dim;
                        let matrix = self.matrix;
                        let pixels = std::array::from_fn(|group| {
                            let rgb = rgb_groups[group % rgb_groups.len()];
                            let doa_k = if mode == Mode::Listening {
                                Self::doa_multiplier(doa, crate::mini1::PIXELS, group)
                            } else {
                                1.0
                            };
                            let chans = if style == "native" {
                                let (mr, mg, mb) = matrix.apply(rgb[0], rgb[1], rgb[2]);
                                [mr * bright_k * doa_k, mg * bright_k * doa_k, mb * bright_k * doa_k]
                            } else {
                                let luma = (0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2])
                                    .max(rgb[0].max(rgb[1]).max(rgb[2]));
                                let wave = (luma / max_luma).clamp(0.0, 1.0);
                                [pal[0] * wave * doa_k, pal[1] * wave * doa_k, pal[2] * wave * doa_k]
                            };
                            chans.map(|v| gamma_brightness(v * dim, 255) as u8)
                        });
                        mini1.paint(pixels);
                    }
                    for c in self.chans.iter_mut() {
                        if self.rear.owns(c) { continue; }
                        let rgb = rgb_groups[c.group % rgb_groups.len()];
                        let doa_k = if mode == Mode::Listening {
                            Self::doa_multiplier(doa, groups, c.group)
                        } else {
                            1.0
                        };
                        let intensity = if style == "native" {
                            let (mr, mg, mb) = self.matrix.apply(rgb[0], rgb[1], rgb[2]);
                            let chan = match c.color_idx {
                                0 => mr,
                                1 => mg,
                                2 => mb,
                                _ => mr.min(mg).min(mb),
                            };
                            chan * bright_k * doa_k
                        } else {
                            let luma = (0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2])
                                .max(rgb[0].max(rgb[1]).max(rgb[2]));
                            let wave = (luma / max_luma).clamp(0.0, 1.0);
                            pal[c.color_idx] * wave * doa_k
                        };
                        let v = gamma_brightness(intensity * self.dim, c.max);
                        if v != c.last {
                            write(&c.path, v);
                            c.last = v;
                        }
                    }
                }
            }
            self.paint_backlight();
            return;
        }
        if let Some(mini1) = &mut self.mini1 {
            let pixels = Self::mini1_mode_pixels(&pal, mode, lvl_elapsed, level, doa, t, self.dim);
            mini1.paint(pixels);
        }
        // На Мини 3 штатное кольцо в режиме речи почти не видно после гамма-коррекции.
        let pulse = (self.midi.mini3 && mode == Mode::Speaking).then(|| {
            let amplitude = if lvl_elapsed > Duration::from_millis(400) {
                (2.0 * PI * t * 1.7).sin().powi(2)
            } else { level };
            0.45 + 1.15 * amplitude
        });
        for c in self.chans.iter_mut() {
            if self.rear.owns(c) { continue; }
            let s = pulse.unwrap_or_else(|| Self::shape_at(mode, groups, lvl_elapsed, level, doa, c.group, t));
            let v = gamma_brightness(pal[c.color_idx] * s * self.dim, c.max);
            if v != c.last {
                write(&c.path, v);
                c.last = v;
            }
        }
        self.paint_backlight();
    }
}

impl Leds {
    pub fn new(source: Box<dyn Fn() -> LedSettings + Send + Sync>) -> Arc<Leds> {
        Self::new_at(source, Path::new("/sys/class/leds"))
    }

    pub(crate) fn new_at(source: Box<dyn Fn() -> LedSettings + Send + Sync>, sys: &Path) -> Arc<Leds> {
        let mut chans = vec![];
        let mut clock = vec![];
        let mut groups: BTreeMap<String, usize> = BTreeMap::new();
        let mut entries: Vec<PathBuf> = std::fs::read_dir(sys).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        entries.sort();
        for e in entries {
            let name = e.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            let Some(color) = ["red", "green", "blue", "white"].iter().rev().find(|c| name.contains(*c))
                .or_else(|| (is_pro_light(&name) && name.contains("clock")).then_some(&"white"))
                else { continue };
            if name.contains("mute") {
                continue;
            }
            let mut max = read_int(&e.join("max_brightness"));
            if max <= 0 {
                max = 255;
            }
            if let Some(i) = name.rfind("clock") {
                let seg = name[i + 5..].trim_start_matches(['-', '_', ':']).to_string();
                clock.push(Chan {
                    path: e.join("brightness"),
                    color: seg,
                    color_idx: 3,
                    max,
                    group: 0,
                    last: -1,
                    trig: String::new(),
                });
                continue;
            }
            let key = name.replacen(color, "", 1);
            let n = groups.len();
            let group = *groups.entry(key).or_insert(n);
            chans.push(Chan {
                path: e.join("brightness"),
                color: color.to_string(),
                color_idx: color_idx(color),
                max,
                group,
                last: -1,
                trig: String::new(),
            });
        }
        let clock_one_based = !clock.iter().any(|c| c.color == "g0") && clock.iter().any(|c| c.color == "g4");
        let mut ring = crate::led_midi::Strip::discover("fb0", "ring");
        let mut logo = crate::led_midi::Strip::discover("fb1", "logo");
        if ring.is_none() && logo.is_none() && crate::hardware::station_model().id == "mini3pro" {
            if let (Some(r), Some(l)) = (crate::led_midi::Strip::discover("fb1", "ring"), crate::led_midi::Strip::discover("fb0", "logo")) {
                ring = Some(r);
                logo = Some(l);
            }
        }
        if ring.is_some() && logo.is_some() {
            let restored = ensure_midi_fb_triggers(sys);
            if restored > 0 {
                log::info!("подсветка: восстановил триггеры ledfb ({restored})");
            }
            // Миди: кольцом и кнопкой управляем через фреймбуферы, их sysfs-каналы не трогаем вовсе —
            // иначе пришлось бы снимать штатные триггеры ядра, а порядок групп в sysfs перепутан.
            chans.retain(|c| {
                let name = c.path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                !name.contains(":ring") && !name.contains(":logo")
            });
        } else {
            let restored = ensure_mini3_triggers(Path::new("/sys/class/leds"));
            if restored > 0 {
                log::info!("подсветка: вернул кольцо под управление ядра ({restored})");
            }
        }
        // Кольцо могло остаться гореть от прошлого запуска (перезапуск посреди музыки) — гасим.
        if let Some(strip) = &mut ring { strip.clear(); }
        if let Some(strip) = &mut logo { strip.clear(); }
        let mini1 = crate::mini1::Ring::discover();
        let matrix = load_color_matrix();
        let initial = source();
        let catalog = crate::led_pattern::LedCatalog::discover_default();
        let mut ambient = crate::led_scene::Ambient::discover();
        ambient.set_calibration(initial.brightness_calibration);
        let now = Instant::now();
        let inner = Arc::new(Inner {
            st: Mutex::new(St {
                palette: palette_of(&initial, &matrix),
                matrix,
                style: initial.effective_style().into(),
                preview_style: None,
                bright_k: initial.brightness.clamp(0, 100) as f64 / 100.0,
                catalog,
                off: !initial.enabled,
                stopped: false,
                chans,
                mini1,
                station2: station2::Panel::discover(),
                station3: station3::Screen::discover(),
                clock,
                clock_one_based,
                saved: HashMap::new(),
                idle_overlay: None,
                mode: Mode::Off,
                until: None,
                groups: if crate::mini1::supported() { crate::mini1::PIXELS } else { groups.len() },
                since: now,
                level: 0.0,
                target: 0.0,
                hear: 0.0,
                hear_t: 0.0,
                frames: 0,
                lvl_at: now,
                phase: Mode::Off,
                doa: None,
                muted: false,
                vol_flash: None,
                vol_dir: 0,
                clock_fn: None,
                eyes: initial.eyes,
                wave: initial.eye_style == "wave",
                firmware: false,
                firmware_music: false,
                redraw_until: None,
                mood: None,
                ambient,
                auto_dim: initial.auto_brightness,
                lamp: None,
                backlight: false,
                rear: rear::Output::discover(sys),
                ring_clip: None,
                weather: None,
                stopwatch: None,
                countdown_fn: None,
                countdown_at: None,
                dim: 1.0,
                alice_active_until: None,
                midi: Midi {
                    mini3: crate::hardware::station_model().id == "mini3",
                    lite2: crate::hardware::station_model().id == "lite2",
                    ring,
                    logo,
                    face: {
                        let mut face = crate::led_face::Face::default();
                        face.small = initial.eye_style != "big";
                        face
                    },
                    // Display validates its own layout. Pickle digits start at 0, Midi at 1.
                    display: crate::led_midi::Display::discover_at(sys),
                    mini2_eyes: initial.mini2_eyes,
                    playback: PlaybackDisplayState {
                        style: initial.music_display.into(),
                        active: None,
                        last_drawn: None,
                    },
                    ..Midi::default()
                },
            }),
            events: Default::default(),
            wake: Condvar::new(),
            source,
        });
        let l = Arc::new(Leds { inner: inner.clone() });
        if inner.st.lock().unwrap().available() {
            std::thread::Builder::new()
                .name("leds".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    let mut st = inner.st.lock().unwrap();
                    loop {
                        if st.stopped {
                            st.end_show();
                            st.finish_idle_overlay();
                            st.restore_midi();
                            if let Err(e) = st.rear.release() { log::warn!("{e}"); }
                            if let Some(mini1) = &mut st.mini1 { mini1.release(); }
                            if let Some(panel) = &mut st.station2 { panel.release(); }
                            if let Some(screen) = &mut st.station3 { screen.clear(); }
                            if let Some(display) = &mut st.midi.display { display.restore(); }
                            break;
                        }
                        if st.rear.update(Instant::now()) {
                            for c in &mut st.chans {
                                if is_ambilight(&c.path) { c.last = -1; }
                            }
                            if st.mode != Mode::Off || st.idle_overlay.is_some() || st.backlight {
                                st.take_triggers();
                            } else {
                                st.restore_triggers();
                            }
                        }
                        if st.mode == Mode::Off {
                            if st.vol_flash.is_some() {
                                st.frame();
                                let wait = if st.station3.as_ref().is_some_and(|s| s.animating()) {
                                    st.next_frame_wait(Duration::from_millis(10))
                                } else {
                                    st.next_frame_wait(VOLUME_FRAME_INTERVAL)
                                };
                                let (guard, _) = inner.wake.wait_timeout(st, wait).unwrap();
                                st = guard;
                                continue;
                            }
                            let clock_animation = st.midi.display.as_ref().is_some_and(|d| d.pending())
                                || st.station3.as_ref().is_some_and(|s| s.animating() || s.face_active());
                            let scene = st.lamp.is_some() || st.ring_clip.is_some() || st.weather.is_some() || st.midi.show.is_some()
                                || st.midi.note.is_some();
                            // Текст плагина бежит шагами по знакоместу: часто рисовать незачем, а без часов — и вовсе.
                            let text_runs = st.midi.playback.scrolls() && st.note_kind().is_some();
                            // В режиме Off продолжаем обновлять панель до конца затухания.
                            let station2_exit = st.station2.as_mut().is_some_and(|p| {
                                p.refresh_black(Instant::now());
                                p.exiting() || p.pending_refresh()
                            });
                            if station2_exit || clock_animation || st.orion_music() || st.dialogue_face().is_some() || scene || st.mood.is_some() || ((!st.muted || st.logo_muted()) && st.midi.music_active()) || st.midi.fading() {
                                st.frame();
                                // Sysfs writes are per-channel, not a framebuffer commit.
                                let wait = st.next_frame_wait(if st.plum_ring() {
                                    Duration::from_millis(32)
                                } else if st.lamp.is_some() && !st.supports_ring() {
                                    Duration::from_millis(50) // лава течёт медленно
                                } else {
                                    crate::music_meter::FRAME
                                });
                                let (guard, _) = inner.wake.wait_timeout(st, wait).unwrap();
                                st = guard;
                                continue;
                            }
                            let has_lights = st.midi.ring.is_some() || st.station2.is_some()
                                || st.mini1.is_some() || !st.chans.is_empty();
                            if has_lights && let Some(light) = st.stopwatch_light() {
                                st.frame();
                                let ms = if light == StopwatchLight::Paused { 500 }
                                    else if crate::hardware::station_model().id == "midi" { 25 }
                                    else { 50 };
                                let wait = st.next_frame_wait(Duration::from_millis(ms));
                                st = inner.wake.wait_timeout(st, wait).unwrap().0;
                                continue;
                            }
                            if st.midi.plugin_ring.lease.is_some() {
                                st.frame();
                                if st.midi.plugin_ring.lease.is_some() {
                                    let now = Instant::now();
                                    let wait = st.rear.wait(now, st.plugin_ring_wait(now, Duration::from_millis(100)));
                                    let (guard, _) = inner.wake.wait_timeout(st, wait).unwrap();
                                    st = guard;
                                }
                                continue;
                            }
                            if text_runs {
                                st.frame();
                                let wait = st.next_frame_wait(Duration::from_millis(150));
                                st = inner.wake.wait_timeout(st, wait).unwrap().0;
                                continue;
                            }
                            let auto = st.auto_dim && st.ambient.available();
                            if st.rear.active() || auto || (st.clock_fn.is_some() && (!st.clock.is_empty() || st.station3.is_some())) || (st.countdown_fn.is_some() && st.midi.ring.is_some()) {
                                st.frame();
                                let now = Instant::now();
                                let wait = if auto { st.ambient.next_frame(now) } else { Duration::from_secs(1) };
                                st.redraw_until = st.redraw_until.filter(|until| now < *until);
                                let wait = if st.redraw_until.is_some() { wait.min(Duration::from_millis(100)) } else { wait };
                                let wait = st.rear.wait(now, wait);
                                let (guard, _) = inner.wake.wait_timeout(st, wait).unwrap();
                                st = guard;
                                continue;
                            }
                            st = if st.rear.supported() {
                                let wait = st.rear.wait(Instant::now(), Duration::from_millis(500));
                                inner.wake.wait_timeout(st, wait).unwrap().0
                            } else {
                                inner.wake.wait(st).unwrap()
                            };
                            continue;
                        }
                        st.frame();
                        if st.until.is_some_and(|u| Instant::now() >= u) {
                            drop(st);
                            inner.set_inner(Mode::Off, false);
                            st = inner.st.lock().unwrap();
                            continue;
                        }
                        let interval = if st.station3.as_ref().is_some_and(|s| s.animating()) {
                            // Шкала громкости Orion: 100 кадров/с, чтобы прокрутка шла мельче.
                            Duration::from_millis(10)
                        } else if st.vol_flash.is_some() {
                            VOLUME_FRAME_INTERVAL
                        } else if st.midi.ring.is_some() || st.station2.is_some() || st.station3.as_ref().is_some_and(|s| s.face_active()) {
                            // Миди и Станция 2 выводят кадр одной записью во фреймбуфер.
                            Duration::from_millis(20)
                        } else {
                            Duration::from_millis(40)
                        };
                        let wait = if st.station2.is_some() {
                            // Привязка к началу клипа, чтобы время записи и пробуждения не накапливалось.
                            let phase = st.since.elapsed().as_nanos() % interval.as_nanos();
                            interval - Duration::from_nanos(phase as u64)
                        } else if !st.clock.is_empty() && st.midi.display.is_none() {
                            digits_wait(st.next_frame_wait(interval), unix_now())
                        } else {
                            st.next_frame_wait(interval)
                        };
                        let (guard, _) = inner.wake.wait_timeout(st, wait).unwrap();
                        st = guard;
                    }
                })
                .ok();
        }
        l
    }

    pub fn available(&self) -> bool {
        self.inner.st.lock().unwrap().available()
    }

    pub fn hardware_status(&self) -> serde_json::Value {
        let mut st = self.inner.st.lock().unwrap();
        let lit_pixels = st.station2.as_mut().and_then(station2::Panel::lit_pixels);
        let mut cover_rgb = Vec::new();
        if let Some(look) = st.midi.music.filter(|look| look.ring_enabled) {
            for rgb in look.colors.iter().take(look.count) {
                cover_rgb.push(rgb.map(|v| (v * 255.0).round() as u8));
            }
        }
        serde_json::json!({
            "available": st.available(),
            "chans": st.chans.len(),
            "clock": st.clock.len(),
            "clock_write_errors": st.clock.iter().filter(|c| c.last == Chan::FAILED).count(),
            "clock_one_based": st.clock_one_based,
            "mini2_display": st.mini2_display(),
            "midi_ring": st.midi.ring.is_some(),
            "plum_rgb_segments": if st.plum_ring() {3} else {0},
            "music_cover_rgb": cover_rgb,
            "midi_display": st.midi.display.is_some(),
            "eyes_enabled": st.eyes,
            "eye_style": if st.wave { "wave" } else if st.midi.face.small { "small" } else { "big" },
            "alice_animations": st.firmware,
            "mini2_eyes": st.midi.mini2_eyes,
            "eyes_visible": st.midi.xfade.kind == Some(Shown::Face) || st.station3.as_ref().is_some_and(|s| s.face_active())
                || (st.lite2_eyes() && st.vol_flash.is_none() && st.midi.expression.is_some() && st.dialogue_face().is_some())
                || st.mini2_dialogue_face().is_some() || st.midi.show.as_ref().is_some_and(|s| s.expression().is_some()),
            "display_clip": st.midi.display.as_ref().and_then(|d| d.owner()).is_some(),
            "color_matrix": !st.matrix.is_identity(),
            "station2_panel": st.station2.is_some(),
            "station2_music_active": st.station2.as_ref().is_some_and(station2::Panel::music_active),
            "station2_black_refreshes": st.station2.as_ref().map_or(0, |p| p.black_refreshes),
            "station2_frames": st.station2.as_ref().map_or(0, |p| p.frames),
            "station2_errors": st.station2.as_ref().map_or(0, |p| p.errors),
            "station2_handoffs": st.station2.as_ref().map_or(0, |p| p.handoffs),
            "station2_yielded": st.station2.as_ref().is_some_and(station2::Panel::yielded),
            "station2_exiting": st.station2.as_ref().is_some_and(station2::Panel::exiting),
            "station2_lit_pixels": lit_pixels,
            "station3_clock": st.station3.is_some(),
            "station3_errors": st.station3.as_ref().map_or(0, |s| s.errors),
            "mini1_ring": st.mini1.is_some(),
            "mini1_errors": st.mini1.as_ref().map_or(0, |r| r.errors),
            "light_sensor": st.ambient.available(),
            "lux": st.ambient.lux(),
            "dim": st.dim,
            "alice_owns_clock": crate::alice::alice_owns_clock(),
            "mode": st.mode.name(),
        })
    }

    pub fn music_available(&self) -> bool {
        let st = self.inner.st.lock().unwrap();
        st.station2.is_some() || st.supports_ring()
    }

    pub fn display_available(&self) -> bool {
        self.inner.st.lock().unwrap().midi.display.is_some()
    }

    pub fn has_mini2_display(&self) -> bool {
        self.inner.st.lock().unwrap().mini2_display()
    }

    /// Проверка глазок из панели на часах Мини 2: `eye_style` — какой вид показать.
    pub fn preview_mini2_eyes(&self, eye_style: &str, duration: Duration) -> bool {
        let mut st = self.inner.st.lock().unwrap();
        // Те же условия, при которых показ на часах сразу закрывается: иначе панель сообщила бы об успехе впустую.
        if st.off || !st.mini2_display() || st.muted || matches!(st.mode, Mode::Alarm | Mode::Error) {
            return false;
        }
        st.wave = eye_style == "wave";
        st.midi.face.small = eye_style != "big";
        st.start_show(crate::led_mini2::Show::face(crate::led_face::Expression::Mode(Mode::Listening), duration));
        drop(st);
        self.inner.wake.notify_one();
        true
    }

    /// Есть ли на колонке экран часов (Миди, Мини 3, Мини 2 с часами, Станция 3).
    pub fn clock_display_available(&self) -> bool {
        let st = self.inner.st.lock().unwrap();
        st.midi.display.is_some() || !st.clock.is_empty() || st.station3.is_some()
    }

    pub fn set_alice_timer(&self, shown: bool) {
        let mut st = self.inner.st.lock().unwrap();
        if st.midi.alice_timer != shown {
            st.midi.alice_timer = shown;
            if shown { st.drop_plugin_ring(); }
            self.inner.wake.notify_one();
        }
    }

    pub fn set_track_title(&self, title: &str) {
        self.inner.st.lock().unwrap().midi.title = crate::led_midi::TrackTitle::new(title, Instant::now());
        self.inner.wake.notify_one();
    }

    pub fn set_music_progress(&self, progress: Option<crate::music::PlaybackProgress>) {
        let mut st = self.inner.st.lock().unwrap();
        let now = Instant::now();
        match progress {
            None => {
                st.midi.playback.last_drawn = None;
                if st.midi.playback.active.take().is_some() {
                    self.inner.wake.notify_one();
                }
            }
            Some(p) => {
                let same_chapter = st.midi.playback.active.as_ref().is_some_and(|old| {
                    old.progress.chapter == p.chapter
                        && old.progress.chapters == p.chapters
                        && (old.progress.dur - p.dur).abs() < 1.0
                        && old.progress.style_override == p.style_override
                        && old.progress.text == p.text
                });
                let cycle_start = if same_chapter {
                    st.midi.playback.active.as_ref().map_or(now, |old| old.cycle_start)
                } else {
                    now
                };
                let scroll = if same_chapter {
                    st.midi.playback.active.take().and_then(|old| old.scroll)
                } else if let Some(text) = p.text.as_deref() {
                    crate::led_midi::TrackTitle::text(text, now)
                } else {
                    match (p.chapter, p.chapters) {
                        (Some(c), Some(t)) if c > 99 || t > 99 => {
                            crate::led_midi::TrackTitle::new(&format!("{c}-{t}"), now)
                        }
                        _ => None,
                    }
                };
                st.midi.playback.active = Some(PlaybackDisplay {
                    progress: p,
                    updated_at: now,
                    cycle_start,
                    scroll,
                });
                let eff_style = st.midi.playback.effective_style();
                let next_view = st.midi.playback.view(eff_style, now);
                if next_view != st.midi.playback.last_drawn {
                    self.inner.wake.notify_one();
                }
            }
        }
    }

    pub fn set_orion_playing(&self, active: bool, playing: Option<crate::settings::MusicDisplayStyle>) {
        let mut st = self.inner.st.lock().unwrap();
        let changed = st.midi.orion_playing != active;
        st.midi.orion_playing = active;
        if st.station3.as_mut().is_some_and(|screen| screen.set_playing(playing)) || changed {
            st.midi.meter.clear_orion_delay();
            self.inner.wake.notify_one();
        }
    }

    // Не ждём следующего опроса плеера после принятой голосовой паузы.
    pub(crate) fn stop_station2_music(&self) {
        let mut st = self.inner.st.lock().unwrap();
        if st.midi.music.is_some_and(|look| look.ring_enabled)
            && let Some(panel) = &mut st.station2
        {
            panel.stop_music(Instant::now());
            self.inner.wake.notify_one();
        }
    }

    pub fn set_music(&self, effect: Option<crate::led_midi::MusicLook>) {
        let mut st = self.inner.st.lock().unwrap();
        let effect = effect.filter(|look| look.brightness > 0 && (look.ring_enabled || look.display != crate::music::PluginDisplayMode::Off));
        if st.midi.music == effect {
            return;
        }
        let started = st.midi.music.is_none() && effect.is_some();
        if effect.is_some_and(|next| st.midi.music.is_none_or(|old| old.mode != next.mode
            || (next.count > 0 && (old.colors != next.colors || old.count != next.count)))) {
            st.midi.music_last = None;
        }
        // После остановки поток анимации может уснуть без следующего кадра.
        if !effect.is_some_and(|look| look.ring_enabled)
            && let Some(panel) = &mut st.station2
        {
            panel.music_stopped();
        }
        st.midi.music = effect;
        if started
            && !st.off
            && st.mode == Mode::Off
            && effect.is_some_and(|l| l.display != crate::music::PluginDisplayMode::Off)
        {
            st.midi.play_event("music", crate::led_midi::Owner::Event);
        }
        self.inner.wake.notify_one();
    }

    /// Анимации дисплея, сохранённые под события (загрузка, «слушаю», включение света…).
    pub fn set_display_events(&self, events: HashMap<String, crate::led_midi::EventClip>) {
        let mut st = self.inner.st.lock().unwrap();
        let playing = st.mode;
        st.midi.events = events;
        // Сохранили анимацию текущего состояния — показываем её сразу.
        if playing != Mode::Off
            && let Some(display) = &mut st.midi.display
            && display.owner() == Some(crate::led_midi::Owner::Mode(playing))
        {
            display.stop(crate::led_midi::Owner::Mode(playing));
        }
        if playing != Mode::Off {
            st.midi.play_event(playing.name(), crate::led_midi::Owner::Mode(playing));
        }
        self.inner.wake.notify_one();
    }

    /// Проиграть анимацию события на дисплее. false — анимации нет или дисплей занят превью.
    pub fn fire(&self, event: &str) -> bool {
        self.inner.fire(event)
    }

    /// Показать настроение подсветкой (кольцо, кнопка, глазки) на `duration`.
    /// false — на этой колонке нечем показать или подсветка выключена.
    pub fn mood(&self, mood: crate::led_face::Mood, duration: Duration) -> bool {
        self.inner.mood(mood, duration)
    }

    pub fn moods_available(&self) -> bool {
        self.inner.moods_available()
    }

    pub fn set_event_sink(
        &self,
        emit: impl Fn(serde_json::Value) + Send + Sync + 'static,
        has_mood_listener: impl Fn() -> bool + Send + Sync + 'static,
    ) {
        let _ = self.inner.events.set(LedEvents {
            emit: Box::new(emit),
            has_mood_listener: Box::new(has_mood_listener),
        });
    }

    /// Регистрирует подсветку для событий из других частей Джарвиса (умный дом и т.п.).
    pub fn make_global(self: &Arc<Self>) {
        let _ = GLOBAL.set(Arc::downgrade(&self.inner));
    }

    pub fn show_display(&self, clip: Option<crate::led_midi::Clip>, duration: Duration) -> bool {
        let mut st = self.inner.st.lock().unwrap();
        let Some(display) = &mut st.midi.display else { return false };
        let stopping = clip.is_none();
        display.schedule(clip, duration);
        let accepted = stopping || display.render(Instant::now());
        if !accepted || stopping {
            for c in &mut st.clock { c.last = -1; }
        }
        self.inner.wake.notify_one();
        accepted
    }

    /// Громкость голоса в микрофоне (0..1), пока Джарвис слушает — линия на часах Мини 3.
    pub fn hear(&self, v: f64) {
        let mut st = self.inner.st.lock().unwrap();
        if !st.clock.is_empty() {
            st.hear_t = st.hear_t.max(v.min(1.0));
        }
    }

    /// Громкость голоса Джарвиса прямо сейчас (0..1): кольцо вспыхивает в такт.
    pub fn level(&self, v: f64) {
        let mut st = self.inner.st.lock().unwrap();
        st.target = st.target.max(v.min(1.0));
        st.lvl_at = Instant::now();
    }

    pub fn set_doa(&self, deg: f64) {
        if deg.is_finite() {
            self.inner.st.lock().unwrap().doa = Some((deg, Instant::now()));
        }
    }

    pub fn set_muted(&self, muted: bool) {
        let mut st = self.inner.st.lock().unwrap();
        let changed = st.muted != muted;
        if changed && !st.off {
            if let Some(screen) = st.station3.as_mut() {
                screen.play(if muted { "mute" } else { "unmute" });
            }
        }
        if st.muted != muted && st.midi.ring.is_some() && !st.off
            && !st.firmware
            && st.ring_clip.as_ref().is_none_or(|c| c.kind == crate::led_scene::ClipKind::Mute)
        {
            st.ring_clip = crate::led_scene::mute_clip(muted);
        }
        st.muted = muted;
        for c in &mut st.chans {
            c.last = -1;
        }
        st.frame();
        self.inner.wake.notify_one();
    }

    pub fn flash_volume(&self, lvl: i64) {
        self.flash_volume_step(lvl as f64, 0);
    }

    /// Громкость 0.0..10.0 (с половинками) и направление шага — для кольца и дисплея Миди.
    pub fn flash_volume_step(&self, level: f64, dir: i64) {
        let mut st = self.inner.st.lock().unwrap();
        // Алиса сама рисует число и кольцо на каждое изменение громкости.
        if st.firmware || st.station2.is_some() { return; }
        st.vol_flash = Some(VolumeFlash::new(level, st.vol_flash, Instant::now()));
        st.vol_dir = dir;
        if let Some(screen) = st.station3.as_mut() {
            screen.show_volume(level, false);
        }
        st.frame();
        self.inner.wake.notify_one();
    }

    /// Шкала громкости по непрерывному положению пальца на кольце Orion: палец ведёт —
    /// шкала идёт за ним, пока палец на кольце, она не гаснет.
    pub fn volume_scrub(&self, level: f64) {
        let mut st = self.inner.st.lock().unwrap();
        if st.firmware || st.station2.is_some() { return; }
        st.vol_flash = Some(VolumeFlash::new(level, st.vol_flash, Instant::now()));
        if let Some(screen) = st.station3.as_mut() {
            screen.show_volume(level, true);
        }
        st.frame();
        self.inner.wake.notify_one();
    }

    /// Палец отпустил кольцо: шкала гаснет через секунду.
    pub fn volume_scrub_end(&self) {
        let mut st = self.inner.st.lock().unwrap();
        if let Some(screen) = st.station3.as_mut() {
            screen.release_volume();
        }
        st.frame();
        self.inner.wake.notify_one();
    }

    /// Алиса меняет громкость: кольцо её, а число на дисплее Миди ведём вместе с ней,
    /// иначе эквалайзер и часы рисуются поверх него.
    pub fn alice_volume(&self, level: f64, dir: i64) {
        let mut st = self.inner.st.lock().unwrap();
        let now = Instant::now();
        if st.firmware && st.plum_ring() {
            st.drop_plugin_ring();
            st.midi.plugin_ring.volume_until = Some(now + ALICE_VOLUME_END);
        }
        if !st.firmware { return; }
        let mini3_dialogue = st.midi.mini3 && st.segment_clock_display()
            && matches!(st.mode, Mode::Listening | Mode::Thinking | Mode::Speaking);
        if !mini3_dialogue && (st.midi.display.is_none() || st.clock_fn.as_ref().and_then(|f| f()).is_none()) { return; }
        let mut flash = VolumeFlash::new(level, None, now);
        flash.fade = (ALICE_VOLUME_FADE_START, ALICE_VOLUME_END);
        if mini3_dialogue {
            st.midi.mini3_volume = Some(flash);
            for c in &mut st.clock { c.last = -1; }
        } else {
            st.vol_flash = Some(flash);
        }
        st.vol_dir = dir;
        st.redraw_until = Some(now + ALICE_VOLUME_REDRAW);
        st.frame();
        self.inner.wake.notify_one();
    }

    /// Местное время: им сверяются часы, которые рисует прошивка.
    pub fn set_wall_clock(&self, f: Box<dyn Fn() -> (u8, u8) + Send + Sync>) {
        self.inner.st.lock().unwrap().midi.wall_fn = Some(f);
    }

    pub fn set_stopwatch(&self, light: Option<StopwatchLight>) {
        let mut st = self.inner.st.lock().unwrap();
        if st.stopwatch == light { return; }
        st.stopwatch = light;
        if st.mode == Mode::Off { st.frame(); }
        self.inner.wake.notify_one();
    }

    pub fn set_clock_source(&self, f: ClockSource) {
        self.inner.st.lock().unwrap().clock_fn = Some(f);
        self.inner.wake.notify_one();
    }

    /// Сколько осталось до ближайшего таймера — последние 15 секунд отсчитываются на кольце.
    pub fn set_countdown_source(&self, f: CountdownSource) {
        self.inner.st.lock().unwrap().countdown_fn = Some(f);
        self.inner.wake.notify_one();
    }

    /// Включить ночник, лава-лампу или свечу (None — выключить). false — на этой колонке нет кольца.
    pub fn set_lamp(&self, lamp: Option<crate::led_scene::Lamp>) -> bool {
        self.inner.set_lamp(lamp)
    }

    /// Кнопка подсветки Orion: включить/выключить тёплое свечение задних зон. Возвращает новое состояние.
    pub fn toggle_backlight(&self) -> bool {
        self.update_backlight(None)
    }

    pub fn backlight(&self) -> bool {
        let st = self.inner.st.lock().unwrap_or_else(|p| p.into_inner());
        if st.rear.active() || st.rear.fenced() { st.rear.enabled() } else { st.backlight }
    }

    pub fn update_backlight(&self, desired: Option<bool>) -> bool {
        let inner = match self.inner.st.lock() {
            Ok(st) => st,
            Err(p) => p.into_inner(),
        };
        // Блокировка держится, пока меняем кадр: поток подсветки не должен вклиниться между
        // снятием триггеров и записью яркости.
        let mut st = inner;
        if st.rear.active() || st.rear.fenced() {
            if desired == Some(st.rear.enabled()) { return st.rear.enabled(); }
            let enabled = st.rear.toggle();
            self.inner.wake.notify_one();
            return enabled;
        }
        if desired == Some(st.backlight) { return st.backlight; }
        st.backlight = !st.backlight;
        if st.backlight {
            st.take_triggers();
            st.paint_backlight();
        } else {
            st.clear_backlight();
        }
        st.backlight
    }

    pub fn lamps(&self) -> &'static [Lamp] {
        self.inner.st.lock().unwrap().lamps()
    }

    pub fn lamp(&self) -> Option<crate::led_scene::Lamp> {
        self.inner.st.lock().unwrap().lamp.as_ref().map(|l| l.lamp)
    }

    /// Есть ли датчик освещённости (для настройки в панели).
    pub fn has_light_sensor(&self) -> bool {
        self.inner.st.lock().unwrap().ambient.available()
    }

    /// Кешированная яркость дисплея в процентах по датчику освещённости — та же цифра,
    /// что показывает панель (`ambient_reading`), без синхронного sysfs I/O под локом.
    /// `None`, если датчика нет, автояркость выключена или ещё не было замера:
    /// тихие часы по яркости тогда не блокируют объявления.
    pub fn brightness_percent(&self) -> Option<u8> {
        self.ambient_reading().map(|(_, percent)| percent)
    }

    pub fn ambient_reading(&self) -> Option<(f64, u8)> {
        let st = self.inner.st.lock().unwrap();
        if !st.auto_dim { return None; }
        Some((st.ambient.lux()?, (st.dim * 100.).round() as u8))
    }

    /// Свежее сырое показание датчика для панели и мастера калибровки.
    /// Работает и при выключенной автояркости: калибровать можно заранее.
    pub fn light_reading(&self) -> Option<(f64, Option<u8>)> {
        let mut st = self.inner.st.lock().unwrap();
        if !st.ambient.available() || st.station2.as_ref().is_some_and(|p| p.active()) {
            return None;
        }
        st.ambient.factor(Instant::now());
        Some((st.ambient.lux()?, st.auto_dim.then(|| (st.dim * 100.).round() as u8)))
    }

    /// Цвета и яркость из настроек.
    pub fn configure(&self, s: &LedSettings) {
        {
            let mut st = self.inner.st.lock().unwrap();
            let m = st.matrix;
            st.palette = palette_of(s, &m);
            st.style = s.effective_style().to_string();
            st.bright_k = s.brightness.clamp(0, 100) as f64 / 100.0;
            st.off = !s.enabled;
            if (!s.enabled || !s.music) && let Some(panel) = &mut st.station2 {
                panel.release_music();
            }
            st.eyes = s.eyes;
            st.wave = s.eye_style == "wave";
            st.midi.face.small = s.eye_style != "big";
            st.midi.mini2_eyes = s.mini2_eyes;
            st.auto_dim = s.auto_brightness;
            st.ambient.set_calibration(s.brightness_calibration);
            let global_display: crate::music::PluginDisplayMode = s.music_display.into();
            if st.midi.playback.style != global_display {
                st.midi.playback.last_drawn = None;
            }
            st.midi.playback.style = global_display;
            if !st.midi.playback.effective_style().is_progress() && !st.midi.playback.has_custom_text() {
                st.midi.playback.active = None;
            }
            if st.midi.music.is_some_and(|look| look.mode != s.music_mode) {
                st.midi.music_last = None;
            }
            let hers = st.firmware_music;
            let has_override = st.midi.playback.style_override().is_some() || st.midi.playback.has_custom_text();
            if let Some(look) = &mut st.midi.music {
                if !has_override {
                    look.display = global_display;
                }
                look.mode = s.music_mode;
                look.alice_preset = s.alice_preset;
                look.ring_enabled = s.music && !hers;
                look.count = look.count.min(s.music_mode.cover_count().unwrap_or(0));
                if look.count == 0 {
                    let (r, g, b) = parse_hex(&s.music_color);
                    look.colors = [[r, g, b]; 3];
                }
                look.brightness = s.music_brightness.clamp(5, 100);
                look.sensitivity = s.music_sensitivity.clamp(10, 100);
                look.smoothness = s.music_smoothness.clamp(0, 100);
            }
            if !has_override && s.music_display != crate::settings::MusicDisplayStyle::Bars {
                st.midi.equalizer = Default::default();
            }
            if !has_override && s.music_display == crate::settings::MusicDisplayStyle::Off {
                let owns_clock = st.clock_fn.as_ref().and_then(|f| f()).is_some();
                if let Some(display) = &mut st.midi.display {
                    display.stop(crate::led_midi::Owner::Event);
                    if owns_clock {
                        display.discard();
                    } else {
                        display.restore();
                    }
                }
                st.midi.xfade.forget();
                for c in &mut st.clock {
                    c.last = -1;
                }
            }
            if !s.enabled {
                st.drop_plugin_ring();
                st.mood = None;
            }
            if st.stopwatch.is_some() && st.mode == Mode::Off { st.frame(); }
        }
        if !s.enabled {
            self.inner.set_inner(Mode::Off, true);
        }
        self.inner.wake.notify_one();
    }

    pub fn system_patterns(&self) -> serde_json::Value {
        let st = self.inner.st.lock().unwrap();
        serde_json::json!({
            "available": st.catalog.has_any(),
            "names": st.catalog.available_names,
            "clock_binscled": st.catalog.has_clock_binscled,
        })
    }

    pub fn has_system_patterns(&self) -> bool {
        self.inner.st.lock().unwrap().catalog.has_any()
    }

    /// Показать цвет на dur (примерка цвета в настройках). Работает и при выключенной подсветке.
    pub fn show(self: &Arc<Self>, mode: Mode, hex: &str, bright: i64, dur: Duration) {
        self.show_with_style(mode, hex, bright, None, dur);
    }

    pub fn show_with_style(
        self: &Arc<Self>,
        mode: Mode,
        hex: &str,
        bright: i64,
        style: Option<&str>,
        dur: Duration,
    ) {
        let same = {
            let mut st = self.inner.st.lock().unwrap();
            let c = color_rgbw_with_matrix(hex, bright, &st.matrix);
            st.palette.set(mode, c);
            st.bright_k = bright.clamp(0, 100) as f64 / 100.0;
            st.preview_style = style.map(|v| v.to_string());
            st.since = Instant::now();
            let same = st.mode == mode;
            if same {
                st.frame();
            }
            same
        };
        if !same {
            self.inner.set_inner(mode, true);
        }
        {
            let mut st = self.inner.st.lock().unwrap();
            if st.mode == mode {
                st.until = Some(Instant::now() + dur);
                self.inner.wake.notify_one();
            }
        }
    }

    pub fn flash_error(self: &Arc<Self>) {
        let s = (self.inner.source)();
        if !s.enabled {
            return;
        }
        self.show(Mode::Error, "#ef4444", s.brightness.max(65), Duration::from_secs(2));
    }

    pub fn flash_bluetooth(self: &Arc<Self>) {
        let s = (self.inner.source)();
        if !s.enabled {
            return;
        }
        self.show(Mode::Bluetooth, "#2563eb", s.brightness.max(65), Duration::from_secs(4));
    }

    /// Что делает Джарвис (даже если подсветки нет) — для панели.
    pub fn phase(&self) -> Mode {
        self.inner.st.lock().unwrap().phase
    }

    pub fn set(&self, mode: Mode) {
        self.inner.set_inner(mode, false)
    }

    /// Кто рисует кольцо, громкость и музыку: прошивка Алисы или Джарвис.
    pub fn set_firmware(&self, draws: bool, alice_music: bool) {
        let mut st = self.inner.st.lock().unwrap();
        // Preserve the user's stock Alice playback even if built-in LED ownership
        // is configured differently. This extra guard is only for plugin overlays.
        // This first snapshot is taken after microphone and timer sources are
        // initialized in main. Plugins may already be running during boot.
        st.midi.plugin_ring.initialized = true;
        st.midi.plugin_ring.alice_music = alice_music;
        if alice_music { st.drop_plugin_ring(); }
        if st.firmware == draws && st.firmware_music == (draws && alice_music) {
            return;
        }
        if st.firmware != draws {
            if st.midi.mini3 {
                st.midi.mini3_volume = None;
                for c in &mut st.clock { c.last = -1; }
            }
            log::info!("подсветка: кольцо под музыку, громкость и смену трека рисует {}", if draws { "Алиса" } else { "Джарвис" });
            if draws {
                st.vol_flash = None;
                st.ring_clip = None;
            }
        }
        st.firmware = draws;
        st.firmware_music = draws && alice_music;
        if st.plum_ring() && st.mode == Mode::Off && st.firmware_music {
            st.finish_idle_overlay();
            st.yield_midi_lights();
        } else if st.stopwatch.is_some() && st.mode == Mode::Off {
            st.frame();
        }
        self.inner.wake.notify_one();
    }

    /// Сообщает подсветке, активна ли сейчас штатная Алиса (отдаём ей кольцо в режиме Off).
    pub fn set_alice_active(&self, until: Option<Instant>) {
        let mut st = self.inner.st.lock().unwrap();
        st.alice_active_until = until;
        if st.mode == Mode::Off && until.is_some_and(|u| Instant::now() < u) {
            if st.plum_ring() { st.finish_idle_overlay(); }
            st.yield_midi_lights();
        }
        self.inner.wake.notify_one();
    }

    /// Алиса рисует на кольце сама: ответ, громкость, будильник. Лампа ждёт. `None` — кольцо свободно.
    pub fn lend_lamp(&self, time: Option<Duration>) {
        let mut st = self.inner.st.lock().unwrap();
        let Some(lamp) = &mut st.lamp else { return };
        lamp.lend(time, Instant::now());
        self.inner.wake.notify_one();
    }

    pub fn keep_alive(&self) {
        let activate = {
            let mut st = self.inner.st.lock().unwrap();
            match st.mode {
                Mode::Listening => {
                    st.until = Some(Instant::now() + Duration::from_secs(20));
                    false
                }
                Mode::Off => !st.off && st.available(),
                Mode::Thinking | Mode::Speaking | Mode::Alarm | Mode::Error | Mode::Bluetooth => false,
            }
        };
        if activate {
            self.set(Mode::Listening);
        }
    }
}

static GLOBAL: std::sync::OnceLock<std::sync::Weak<Inner>> = std::sync::OnceLock::new();

pub(crate) fn wake_ambilight() {
    if let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) {
        // Synchronize with the worker's transition into its condvar wait.
        let _guard = inner.st.lock().unwrap();
        inner.wake.notify_one();
    }
}
static STANDALONE_RING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Событие для анимации дисплея Миди («home_on», «home_off»…). Без дисплея — ничего не делает.
pub fn fire_event(event: &str) {
    if let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) {
        inner.fire(event);
    }
}

/// Три секунды «слушаю» для кнопки «Показать» в панели.
pub fn eye_preview(style: &str, brightness: f64) -> crate::led_midi::Clip {
    if style != "wave" {
        return crate::led_midi::Clip::eye_preview(style != "big", brightness);
    }
    let fps = f64::from(crate::led_midi::FPS);
    crate::led_midi::Clip::from_frames((0..3 * crate::led_midi::FPS).map(|i| {
        let t = f64::from(i) / fps;
        // Как будто человек говорит фразу: волна доходит до крайних тирешек и опадает.
        let voice = 0.35 + 0.35 * (2.0 * PI * t * 1.3).sin();
        St::wave_frame(Mode::Listening, 0.0, voice, brightness, t).to_vec()
    }).collect()).expect("кадры волны в пределах 0..100")
}

pub fn station_event(name:&'static str) {
    let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) else { return };
    let mut st = inner.st.lock().unwrap();
    if st.mini2_display() {
        // Свою музыку Алиса показывает сама.
        if !st.off && !(st.firmware_music && name.starts_with("player_"))
            && let Some(show) = crate::led_mini2::Show::event(name)
        {
            st.start_show(show);
            inner.wake.notify_one();
        }
        return;
    }
    if st.off || st.midi.ring.is_none() || (st.firmware && name.starts_with("player_")) { return; }
    if let Some(clip)=crate::led_scene::event_clip(name) {
        st.ring_clip=Some(clip);
        inner.wake.notify_one();
    }
}

pub fn transport_event(op:&str) {
    let clip = match op {
        "pause" | "stop" => Some("pause"),
        "resume" | "resume_saved" => Some("resume"),
        "next" | "related" | "queue_play" => Some("next"),
        "prev" => Some("prev"),
        _ => None,
    };
    if let Some(clip) = clip {
        station3_clip(clip);
    }
    match op {
        "pause" | "stop" => {
            plugin_ring::transport_stopped();
            station_event("player_pause");
        }
        "resume" | "resume_saved" => station_event("player_continue"),
        "next" | "related" | "queue_play" => {
            ring_swipe(true);
            mini2_event("player_next_track");
        }
        "prev" => {
            ring_swipe(false);
            mini2_event("player_previous_track");
        }
        "like" => mini2_event("player_like"),
        "dislike" => mini2_event("player_dislike"),
        _=>{}
    }
}

/// На кольце Миди у этих событий своя анимация или никакой.
fn mini2_event(name: &'static str) {
    if GLOBAL.get().and_then(std::sync::Weak::upgrade).is_some_and(|inner| inner.st.lock().unwrap().mini2_display()) {
        station_event(name);
    }
}

/// Штатная анимация экрана Станции 3 (пауза/плей, треки, mute).
fn station3_clip(name: &str) -> bool {
    let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) else { return false };
    let mut st = inner.st.lock().unwrap();
    if st.off {
        return false;
    }
    let played = if let Some(screen) = st.station3.as_mut() {
        screen.hide_volume();
        screen.play(name)
    } else {
        false
    };
    if played {
        inner.wake.notify_one();
    }
    played
}

/// Смахнули трек рукой по кнопкам: штатная анимация смены трека на кольце (только при жесте).
pub fn ring_swipe(forward: bool) {
    let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) else { return };
    let mut st = inner.st.lock().unwrap();
    if st.midi.ring.is_none() || st.off || st.firmware {
        return;
    }
    st.ring_clip = crate::led_scene::swipe_clip(forward);
    inner.wake.notify_one();
}

/// Короткий показ на часах: до четырёх знаков стоит, длиннее бежит строкой, потом снова часы.
/// Громкость, таймер, будильник, разговор и выключенный микрофон важнее: до 30 с показ их ждёт.
/// false — на этой колонке часов нет или подсветка выключена.
pub fn show_on_clock(text: &str, lasts: Duration) -> bool {
    let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) else { return false };
    let shown = inner.st.lock().unwrap().set_note(text, lasts);
    if shown {
        inner.wake.notify_one();
    }
    shown
}

/// Какие часы у колонки для короткого показа: `"segments"`, `"matrix"` или `None`.
pub fn clock_kind() -> Option<&'static str> {
    GLOBAL.get().and_then(std::sync::Weak::upgrade).and_then(|inner| inner.st.lock().unwrap().note_kind())
}

/// Температура на часах без кольца держится столько же, сколько на Мини 2.
const WEATHER_NOTE: Duration = Duration::from_secs(6);

/// Ответ про погоду (текст плагина погоды): анимация погоды на кольце и температура на дисплее.
pub fn show_weather_text(text: &str) {
    let Some((weather, temp)) = crate::led_scene::weather_from_text(text) else { return };
    let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) else { return };
    let mut st = inner.st.lock().unwrap();
    if let Some(t) = temp.filter(|_| st.mini2_display() && !st.off) {
        st.start_show(crate::led_mini2::Show::temperature(t));
        inner.wake.notify_one();
        return;
    }
    // Без кольца Миди (Мини 3, Лайт 2, Станция 3) — только температура коротким показом.
    if st.midi.ring.is_none() {
        if let Some(t) = temp && st.set_note(&format!("{t}°"), WEATHER_NOTE) {
            log::info!("подсветка: температура {t}° на часах");
            inner.wake.notify_one();
        }
        return;
    }
    if st.off {
        return;
    }
    let pattern = weather.pattern();
    let show = pattern.as_ref().map_or(Duration::from_secs(6), |p| Duration::from_millis(p.total_ms).max(Duration::from_secs(4)));
    if let Some(ring) = pattern {
        st.ring_clip = Some(crate::led_scene::RingClip::new(crate::led_scene::ClipKind::Weather, ring, None, Duration::ZERO));
    } else if let Ok(rt) = tokio::runtime::Handle::try_current() {
        // анимации ещё нет — скачаем на следующий раз
        rt.spawn(async move {
            if let Err(e) = crate::led_scene::fetch_weather(weather).await {
                log::info!("подсветка: анимация погоды «{}» не скачалась: {e}", weather.code());
            }
        });
    }
    if let Some(t) = temp.filter(|_| st.midi.display.is_some()) {
        st.weather = Some((t, Instant::now() + show));
    }
    log::info!("подсветка: погода «{}»{}", weather.code(), temp.map(|t| format!(", {t}°")).unwrap_or_default());
    inner.wake.notify_one();
}

/// Голосовая команда ночника или лампы: ответ, который сказать, или None — это не она.
pub fn lamp_voice(command: &str) -> Option<String> {
    crate::led_scene::lamp_command(command)?;
    GLOBAL.get().and_then(std::sync::Weak::upgrade)?.lamp_voice(command)
}

fn lamp_accusative(lamp: crate::led_scene::Lamp) -> &'static str {
    match lamp {
        crate::led_scene::Lamp::Night => "ночник",
        crate::led_scene::Lamp::Lava => "лава-лампу",
        crate::led_scene::Lamp::Candle => "свечу",
    }
}

/// Какие лампы есть на этой колонке.
pub fn lamps() -> &'static [Lamp] {
    GLOBAL.get().and_then(std::sync::Weak::upgrade).map_or(&[], |inner| inner.st.lock().unwrap().lamps())
}

/// Просят лампу, которая есть на этой колонке. Остальное — умному дому.
pub fn lamp_wanted(command: &str) -> bool {
    crate::led_scene::lamp_command(command).is_some_and(|(lamp, _)| lamps().contains(&lamp))
}

/// Лампа для инструмента модели.
pub fn set_lamp(lamp: Option<crate::led_scene::Lamp>) -> Result<(), &'static str> {
    let inner = GLOBAL.get().and_then(std::sync::Weak::upgrade).ok_or("подсветки нет")?;
    if inner.set_lamp(lamp) { Ok(()) } else { Err("на этой колонке такой лампы нет") }
}

/// Настроение для инструмента модели. Err — почему не показали.
pub fn show_mood(mood: crate::led_face::Mood, duration: Duration) -> Result<(), &'static str> {
    let inner = GLOBAL.get().and_then(std::sync::Weak::upgrade).ok_or("подсветки нет")?;
    if inner.mood(mood, duration) { Ok(()) } else { Err("подсветка выключена или на этой колонке нечем показать") }
}

/// Глазки на часах по прямой просьбе («покажи глазки»). Err — почему не показали.
pub fn show_eyes(mood: crate::led_face::Mood, duration: Duration) -> Result<(), &'static str> {
    let inner = GLOBAL.get().and_then(std::sync::Weak::upgrade).ok_or("подсветки нет")?;
    inner.show_eyes(mood, duration)
}

/// Есть ли на колонке часы, где глазки показываются по просьбе (для списка инструментов модели).
pub fn eyes_on_request_available() -> bool {
    GLOBAL.get().and_then(std::sync::Weak::upgrade).is_some_and(|inner| {
        let st = inner.st.lock().unwrap();
        !st.off && st.mini2_display()
    })
}

/// Можно ли сейчас показывать настроения (для списка инструментов модели).
pub fn moods_available() -> bool {
    GLOBAL.get().and_then(std::sync::Weak::upgrade).is_some_and(|inner| inner.moods_available())
}

impl Inner {
    fn lamp_voice(&self, command: &str) -> Option<String> {
        let (lamp, on) = crate::led_scene::lamp_command(command)?;
        let before = {
            let st = self.st.lock().unwrap();
            // Показывать нечего: «ночник» здесь может быть лампой умного дома (#230).
            if !st.lamps().contains(&lamp) {
                return None;
            }
            st.lamp.as_ref().map(|l| l.lamp)
        };
        let wanted = on.then_some(lamp);
        self.set_lamp(wanted);
        Some(match (wanted, before) {
            (Some(lamp), _) => format!("Включил {}.", lamp_accusative(lamp)),
            (None, Some(lamp)) => format!("Выключил {}.", lamp_accusative(lamp)),
            (None, None) => "Уже выключено.".into(),
        })
    }

    fn set_lamp(&self, lamp: Option<crate::led_scene::Lamp>) -> bool {
        let mut st = self.st.lock().unwrap();
        if lamp.map_or(st.lamps().is_empty(), |lamp| !st.lamps().contains(&lamp)) {
            return false;
        }
        let changed = st.lamp.as_ref().map(|l| l.lamp) != lamp;
        if changed {
            if lamp.is_some() { st.drop_plugin_ring(); }
            st.lamp = lamp.map(crate::led_scene::LampShow::new);
            if lamp.is_none() && st.mode == Mode::Off && !st.muted && st.midi.ring.is_none() {
                st.finish_idle_overlay();
                if let Some(mini1) = &mut st.mini1 { mini1.release(); }
            }
            match lamp {
                Some(lamp) => log::info!("подсветка: {} включена", lamp.title()),
                None => log::info!("подсветка: лампа выключена"),
            }
        }
        self.wake.notify_one();
        drop(st);
        if changed && let Some(events) = self.events.get() {
            (events.emit)(serde_json::json!({
                "type": "led.lamp",
                "lamp": lamp.map(|l| l.id()),
                "on": lamp.is_some(),
            }));
        }
        true
    }

    fn moods_available(&self) -> bool {
        let st = self.st.lock().unwrap();
        if st.off { return false; }
        if st.can_show_mood() { return true; }
        drop(st);
        self.events.get().is_some_and(|events| (events.has_mood_listener)())
    }

    /// Глазки с настроением на часах Мини 2 по прямой просьбе: разовый показ, потом время вернётся само.
    fn show_eyes(&self, mood: crate::led_face::Mood, duration: Duration) -> Result<(), &'static str> {
        let mut st = self.st.lock().unwrap();
        if let Some(why) = st.eyes_on_request_refused() {
            return Err(why);
        }
        let duration = duration.clamp(Duration::from_secs(1), Duration::from_secs(15));
        st.start_show(crate::led_mini2::Show::face(crate::led_face::Expression::Mood(mood), duration));
        log::info!("подсветка: глазки «{}» на часах по просьбе на {:.0} с", mood.title(), duration.as_secs_f64());
        drop(st);
        self.wake.notify_one();
        Ok(())
    }

    fn mood(&self, mood: crate::led_face::Mood, duration: Duration) -> bool {
        let duration = duration.clamp(Duration::from_secs(1), Duration::from_secs(15));
        let local = {
            let mut st = self.st.lock().unwrap();
            if st.off { return false; }
            let local = st.can_show_mood();
            if local {
                if st.mini2_moods() {
                    // Мини 2: настроение — разовый показ глазок поверх часов; потом время вернётся само.
                    if matches!(st.mode, Mode::Alarm | Mode::Error) {
                        return false;
                    }
                    st.start_show(crate::led_mini2::Show::face(crate::led_face::Expression::Mood(mood), duration));
                    log::info!("подсветка: настроение «{}» на часах на {:.0} с", mood.title(), duration.as_secs_f64());
                } else {
                    let now = Instant::now();
                    st.mood = Some(MoodShow { mood, start: now, until: now + duration });
                    log::info!("подсветка: настроение «{}» на {:.0} с", mood.title(), duration.as_secs_f64());
                }
                self.wake.notify_one();
            }
            local
        };
        // Код плагинов не вызываем под блокировкой подсветки.
        let Some(events) = self.events.get() else { return local };
        if !local && !(events.has_mood_listener)() { return false; }
        (events.emit)(serde_json::json!({
            "type": "led.mood",
            "mood": mood.id(),
            "duration_s": duration.as_secs_f64(),
            "local": local,
        }));
        true
    }

    fn fire(&self, event: &str) -> bool {
        let mut st = self.st.lock().unwrap();
        if st.off {
            return false;
        }
        let played = st.midi.play_event(event, crate::led_midi::Owner::Event);
        if played {
            self.wake.notify_one();
        }
        played
    }

    fn set_inner(&self, mode: Mode, force: bool) {
        let mut st = self.st.lock().unwrap();
        if !force {
            st.phase = mode;
            st.preview_style = None;
            if st.off && (st.midi.display.is_some() || st.station3.is_some() || st.midi.lite2) { self.wake.notify_one(); }
        }
        if st.mode == Mode::Off && mode != Mode::Off && !force {
            let s = (self.source)();
            let m = st.matrix;
            st.palette = palette_of(&s, &m);
            st.style = s.effective_style().to_string();
            st.bright_k = s.brightness.clamp(0, 100) as f64 / 100.0;
            st.off = !s.enabled;
            st.eyes = s.eyes;
            st.wave = s.eye_style == "wave";
            st.midi.face.small = s.eye_style != "big";
            st.midi.mini2_eyes = s.mini2_eyes;
            st.auto_dim = s.auto_brightness;
            st.ambient.set_calibration(s.brightness_calibration);
        }
        if force && mode == Mode::Off && st.mode == Mode::Off {
            if let Some(panel) = &mut st.station2 { panel.release(); }
        }
        if mode == st.mode || !st.available() || (st.off && mode != Mode::Off && !force) {
            return;
        }
        let previous = st.mode;
        if st.midi.mini3 && st.firmware {
            // Прошивка могла зажечь цифры, которые в кеше по-прежнему погашены.
            for c in &mut st.clock { c.last = -1; }
            if !matches!(mode, Mode::Listening | Mode::Thinking | Mode::Speaking) {
                st.midi.mini3_volume = None;
            }
        }
        if st.effective_style()=="native" && st.midi.ring.is_some() {
            if previous == Mode::Listening && matches!(mode,Mode::Thinking|Mode::Off) && st.ring_clip.is_none() && st.lamp.is_none() {
                st.ring_clip = crate::led_scene::event_clip("alice_listening_out");
            }
            st.midi.logo_pattern = match mode {
                Mode::Listening => Some("alice_listening"), Mode::Thinking=>Some("alice_thinking"),
                Mode::Bluetooth=>Some("bluetooth_pairing"), Mode::Error=>Some("error"), _=>None,
            }.and_then(|name|crate::led_scene::system_pattern(&format!("oknix/{name}.led")));
        } else { st.midi.logo_pattern=None; }
        if previous == Mode::Off && mode != Mode::Off
            && let Some(display) = &mut st.midi.display
        {
            display.stop(crate::led_midi::Owner::Event);
        }
        if st.mode == Mode::Off {
            // на Миди кольцо перетекает в новое состояние само, без возврата к системному кадру
            if st.midi.ring.is_none() {
                st.restore_midi();
            }
            st.end_show();
            st.finish_idle_overlay();
            let display_playing = st.midi.display.as_ref().is_some_and(|d| d.pending());
            let paths: Vec<PathBuf> = st.chans.iter()
                .filter(|c| !st.rear.owns(c))
                .chain(st.clock.iter().filter(|_| !display_playing))
                .map(|c| c.path.clone()).collect();
            for p in paths {
                let v = read_int(&p);
                st.saved.insert(p, v);
            }
            st.remember_firmware_minute();
            if display_playing {
                // Дисплей сейчас у клипа или эквалайзера: он сам вернёт часы, старый снимок не нужен.
                let St { clock, saved, .. } = &mut *st;
                for c in clock.iter() {
                    saved.remove(&c.path);
                }
            }
            st.hear = 0.0;
            st.hear_t = 0.0;
            st.take_triggers();
        }
        st.mode = mode;
        if mode != Mode::Off {
            st.alice_active_until = None;
        }
        st.midi.timer_signal = false;
        st.since = Instant::now();
        st.midi.switch_display_mode(previous, mode);
        if mode == Mode::Off {
            let display_playing = st.midi.display.as_ref().is_some_and(|d| d.pending());
            st.advance_firmware_minute();
            let St { chans, clock, saved, rear, .. } = &mut *st;
            for c in chans.iter_mut() {
                if rear.owns(c) { continue; }
                // Для каналов со штатным триггером ядра (ledfb-logo на Мини 3, led_ring_fb на Лайт 2)
                // чтение brightness до захвата может вернуть 255 — гасим в 0 перед возвратом триггера,
                // иначе при возврате триггера кольцо может остаться гореть белым.
                let val = if !c.trig.is_empty() || STANDALONE_RING.load(std::sync::atomic::Ordering::Acquire) {
                    0
                } else {
                    saved.get(&c.path).copied().unwrap_or(0).max(0)
                };
                write(&c.path, val);
                c.last = -1;
            }
            for c in clock.iter_mut() {
                if let Some(&v) = saved.get(&c.path)
                    && v >= 0 && !display_playing
                {
                    write(&c.path, v);
                }
                c.last = -1;
            }
            if st.midi.show.is_some() {
                // Анимация доиграет поверх часов, и минуту придётся вернуть ещё раз.
                st.remember_firmware_minute();
            }
            st.restore_triggers();
            st.paint_backlight();
            // При отключении подсветки в настройках гасим панель сразу.
            let (exit_color, exit_dim) = (st.palette.get(previous), st.dim);
            if let Some(panel) = &mut st.station2 {
                if force {
                    panel.release();
                } else {
                    panel.begin_exit(previous, exit_color, exit_dim);
                }
            }
            if let Some(mini1) = &mut st.mini1 {
                mini1.release();
            }
            if st.midi.ring.is_some() {
                // кольцо гаснет плавно: кадр начинает переход, дальше его доводит цикл подсветки
                st.frame();
            } else if st.mood.is_none() {
                st.restore_midi();
            }
            st.midi.tick = None;
        } else {
            st.frame();
        }
        if mode == Mode::Off {
            st.preview_style = None;
        }
        st.until = match mode {
            Mode::Listening => Some(Instant::now() + Duration::from_secs(20)),
            Mode::Error | Mode::Bluetooth => Some(Instant::now() + Duration::from_secs(30)),
            Mode::Thinking | Mode::Speaking | Mode::Alarm => Some(Instant::now() + Duration::from_secs(600)),
            Mode::Off => None,
        };
        self.wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_stopwatch_blinks_and_laps_once_per_second() {
        let start = Instant::now();
        let running = StopwatchLight::Running(start);
        let frame = |ms| running.ring_frame(start + Duration::from_millis(ms), true);
        let (ring, logo) = frame(0);
        assert!(logo[1] > 0.0 && ring[0] == logo);
        assert_eq!(frame(199).1, logo);
        assert_eq!(frame(200).1, [0.0; 3]);
        for q in 0..4 {
            assert_eq!(frame(q * 250).0[q as usize * 6], logo);
        }
        assert_eq!(frame(1000), frame(0));
        assert_eq!(running.ring_frame(start, false).1, [0.0; 3]);
        assert_eq!(StopwatchLight::Paused.ring_frame(start, true).1, [0.0; 3]);
    }

    #[test]
    fn stopwatch_light_tracks_seconds_and_yields_to_station_modes() {
        let start = Instant::now();
        let running = StopwatchLight::Running(start);
        for n in [1, 3, 6, 16, 24] {
            let at = |s| start + Duration::from_secs(s);
            for s in 0..60 {
                assert!((0..n).any(|i| running.pixel(at(s), i, n)[1] > 0.1));
            }
            assert_eq!(running.pixel(start, 0, n), running.pixel(at(60), 0, n));
            assert_ne!(running.pixel(start, 0, n), running.pixel(at(15), 0, n));
            let paused = StopwatchLight::Paused;
            assert_eq!(paused.pixel(start, 0, n), paused.pixel(at(15), 0, n));
            assert_eq!((0..n).filter(|&i| paused.pixel(start, i, n)[0] > 0.0).count(), n.min(2));
        }
        let mut st = state_with_clock(vec![]);
        st.stopwatch = Some(running);
        assert_eq!(st.stopwatch_light(), Some(running));
        for mode in [Mode::Listening, Mode::Thinking, Mode::Speaking, Mode::Alarm, Mode::Error, Mode::Bluetooth] {
            st.mode = mode;
            assert!(st.stopwatch_light().is_none());
        }
        st.mode = Mode::Off;
        st.muted = true;
        assert!(st.stopwatch_light().is_none());
        st.muted = false;
        st.off = true;
        assert!(st.stopwatch_light().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn stopwatch_releases_plum_zones_and_station2_logo() {
        let (dir, leds) = plum_fixture();
        leds.set_stopwatch(Some(StopwatchLight::Running(Instant::now())));
        assert!(leds.inner.st.lock().unwrap().midi.plum_owned);
        leds.set_stopwatch(Some(StopwatchLight::Paused));
        assert!(read_int(&dir.join("plum:red:ring1/brightness")) > 0);
        leds.set_stopwatch(None);
        assert!(leds.inner.st.lock().unwrap().idle_overlay.is_none());
        assert_eq!(read_int(&dir.join("plum:white:clock-a1/brightness")), 77);
        drop(leds);
        std::fs::remove_dir_all(dir).unwrap();

        let (dir, fb) = station2_fixture();
        let mut st = state_with_clock(vec![]);
        st.station2 = station2::Panel::open("station2", &dir, &fb);
        st.stopwatch = Some(StopwatchLight::Paused);
        st.frame();
        assert_eq!(st.station2.as_mut().unwrap().lit_pixels(), Some(5));
        st.stopwatch = None;
        st.frame();
        assert_eq!(st.station2.as_mut().unwrap().lit_pixels(), Some(0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lamp_stays_visible_during_dialogue_but_yields_to_alerts() {
        for mode in [Mode::Listening, Mode::Thinking, Mode::Speaking, Mode::Off] {
            assert!(mode.allows_lamp());
        }
        for mode in [Mode::Alarm, Mode::Error, Mode::Bluetooth] {
            assert!(!mode.allows_lamp());
        }
    }

    #[test]
    fn music_ring_lights_continue_while_jarvis_speaks() {
        assert!(Mode::Off.keeps_music_lights());
        assert!(Mode::Speaking.keeps_music_lights());
        for mode in [Mode::Listening, Mode::Thinking, Mode::Alarm, Mode::Error, Mode::Bluetooth] {
            assert!(!mode.keeps_music_lights());
        }
    }

    #[test]
    fn midi_ring_stays_visible_at_clock_minimum() {
        let k = ring_factor(crate::led_scene::DARK_FACTOR, false);
        assert!(gamma_brightness(0.4 * k, 255) > 1);
        assert!(gamma_brightness(k, 255) < 16);
        assert_eq!(gamma_brightness(0.0 * k, 255), 0);
        assert_eq!(ring_factor(0.67, false), 0.67);
        assert_eq!(ring_factor(0.01, true), 0.35);
        assert_eq!(ring_factor(1.0, false), 1.0);
    }

    #[test]
    fn clock_and_fallback_animations_share_the_ambient_limit() {
        let dim = crate::led_scene::DARK_FACTOR;
        assert_eq!(clock_brightness(1.0, 255, dim), 2);
        assert_eq!(clock_brightness(1.0, 255, 1.0), 255);
        assert_eq!(clock_brightness(0.1, 255, dim), 1);
        assert_eq!(clock_brightness(0.0, 255, dim), 0);
    }

    #[test]
    fn volume_retargets_from_current_frame_and_fades() {
        let now = Instant::now();
        // загорается сразу, без проявления
        let initial = VolumeFlash::new(1.0, None, now);
        assert_eq!(initial.sample(now), Some((1.0, 1.0)));
        let settled = now + VOLUME_TRANSITION;
        let upward = VolumeFlash::new(10.0, Some(initial), settled);
        let middle = settled + VOLUME_TRANSITION / 2;
        assert_eq!(upward.sample(middle), Some((5.5, 1.0)));

        let downward = VolumeFlash::new(1.0, Some(upward), middle);
        assert_eq!(downward.sample(middle), upward.sample(middle));
        assert_eq!(downward.sample(middle + VOLUME_TRANSITION), Some((1.0, 1.0)));
        // гаснет плавно
        let fading = middle + (VOLUME_FADE_START + VOLUME_END) / 2;
        assert_eq!(downward.sample(fading), Some((1.0, 0.5)));
        let again = VolumeFlash::new(10.0, Some(downward), fading);
        assert_eq!(again.sample(fading), Some((1.0, 1.0)));
        assert_eq!(downward.sample(middle + VOLUME_END), None);
    }

    #[test]
    fn colors() {
        let c = super::color("#ff8000", 50);
        assert!((c["red"] - 0.5).abs() < 1e-9 && (c["green"] - 0.5 * 128.0 / 255.0).abs() < 1e-9 && c["blue"] == 0.0);
        assert_eq!(super::current_trigger("none [led_ring_fb] timer"), "led_ring_fb");
    }

    #[test]
    fn clock_digit_positions_and_cucumber_hyphens() {
        assert_eq!(clock_digit_pos("g0", false), Some(0));
        assert_eq!(clock_digit_pos("g3", false), Some(3));
        assert_eq!(clock_digit_pos("g4", false), None);
        assert_eq!(clock_digit_pos("g1", true), Some(0));
        assert_eq!(clock_digit_pos("-g1", true), Some(0));
        assert_eq!(clock_digit_pos("-g4", true), Some(3));
        assert_eq!(clock_digit_pos("-g0", true), None);
    }

    #[test]
    fn color_matrix_parses_and_applies_calibration() {
        assert!(ColorMatrix::default().is_identity());
        let json = r#"{
            "type": "matrix",
            "matrix": [
                [ 1.70072241, -0.03917464,  0.00178461],
                [-0.02220283,  0.91253246, -0.01973520],
                [ 0.00005992,  0.03041158,  1.09972602]
            ]
        }"#;
        let m = ColorMatrix::parse(json).unwrap();
        assert!(!m.is_identity());
        let (r, g, b) = m.apply(0.5, 0.5, 0.0);
        let lr = 0.5f64.powf(2.2);
        let expected = [
            ((1.70072241 - 0.03917464) * lr).powf(1.0 / 2.2),
            ((-0.02220283 + 0.91253246) * lr).powf(1.0 / 2.2),
            ((0.00005992 + 0.03041158) * lr).powf(1.0 / 2.2),
        ];
        assert!((r - expected[0]).abs() < 1e-6);
        assert!((g - expected[1]).abs() < 1e-6);
        assert!((b - expected[2]).abs() < 1e-6);
        assert_eq!(m.apply(1.0, 0.0, 0.0).0, 1.0); // proportional scale keeps dominant primary at 1.0
        assert_eq!(m.apply(0.0, 1.0, 0.0).0, 0.0); // clamp negative off-diagonal

        // Red shell matrix (high green gain) must keep orange (#FF6B00, #FF9800) and white neutral
        // in linear light rather than saturating green into yellow-green.
        let red_json = r#"{
            "type": "matrix",
            "matrix": [
                [ 0.229906108, -0.0894722889, -0.0280530642],
                [ 0.0275730587, 5.49507443,    0.407274652],
                [-0.000074085751, 0.0153779975, 1.00720711]
            ]
        }"#;
        let red_m = ColorMatrix::parse(red_json).unwrap();
        let inv_red = [
            [4.3412, 0.0704, 0.0924],
            [-0.0218, 0.1818, -0.0741],
            [0.0007, -0.0028, 0.9940],
        ];
        for (rgb, min_r_over_g) in [
            ([1.0, 0x6B as f64 / 255.0, 0.0], 4.5), // #FF6B00: Chillout with Mozart
            ([1.0, 0x98 as f64 / 255.0, 0.0], 2.5), // #FF9800: 10 капель
        ] {
            let (ar, ag, ab) = red_m.apply(rgb[0], rgb[1], rgb[2]);
            let pwm = [
                gamma_brightness(ar, 255) as f64 / 255.0,
                gamma_brightness(ag, 255) as f64 / 255.0,
                gamma_brightness(ab, 255) as f64 / 255.0,
            ];
            let seen_r = inv_red[0][0] * pwm[0] + inv_red[0][1] * pwm[1] + inv_red[0][2] * pwm[2];
            let seen_g = inv_red[1][0] * pwm[0] + inv_red[1][1] * pwm[1] + inv_red[1][2] * pwm[2];
            assert!(seen_r > seen_g * min_r_over_g, "expected orange, got seen_r={seen_r} seen_g={seen_g}");
        }
        let (wr, wg, wb) = red_m.apply(1.0, 1.0, 1.0);
        let wpwm = [
            gamma_brightness(wr, 255) as f64 / 255.0,
            gamma_brightness(wg, 255) as f64 / 255.0,
            gamma_brightness(wb, 255) as f64 / 255.0,
        ];
        let wseen = [
            inv_red[0][0] * wpwm[0] + inv_red[0][1] * wpwm[1] + inv_red[0][2] * wpwm[2],
            inv_red[1][0] * wpwm[0] + inv_red[1][1] * wpwm[1] + inv_red[1][2] * wpwm[2],
            inv_red[2][0] * wpwm[0] + inv_red[2][1] * wpwm[1] + inv_red[2][2] * wpwm[2],
        ];
        assert!((wseen[0] - wseen[1]).abs() < 0.05 && (wseen[1] - wseen[2]).abs() < 0.05, "expected white, got {wseen:?}");
    }

    #[test]
    fn serial_to_shell_color_and_gamma() {
        let cmdline = "console=ttyS0 androidboot.serialno=LR000000000000000000000000000000 root=/dev/ram0";
        assert_eq!(
            extract_serial_from_cmdline(cmdline).and_then(shell_color_from_serial),
            Some("red")
        );
        assert_eq!(shell_color_from_serial("LB123"), Some("beige"));
        assert_eq!(shell_color_from_serial("LK123"), Some("pink"));
        assert_eq!(shell_color_from_serial("LP123"), Some("purple"));
        assert_eq!(shell_color_from_serial("LY123"), Some("yellow"));
        assert_eq!(shell_color_from_serial("LG123"), Some("green"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4R"), Some("red"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4B"), Some("blue"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4K"), Some("black"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4G"), Some("gray"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4Z"), Some("green"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4N"), Some("pink"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4T"), Some("cyan"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4X"), None);

        assert_eq!(gamma_brightness(0.0, 255), 0);
        assert_eq!(gamma_brightness(1.0, 255), 255);
        assert_eq!(gamma_brightness(0.01, 255), 1); // мягкий пол, не тухнет на минимальном дыхании
        assert!(gamma_brightness(0.5, 255) < 64); // 0.5^2.2 ≈ 0.217 -> 55

        let dir = std::env::temp_dir().join(format!("jarvis-ledcfg-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("red.json"),
            r#"{"type":"matrix","matrix":[[0.23,-0.08,0.0],[0.02,5.49,0.40],[0.0,0.01,1.0]]}"#,
        )
        .unwrap();
        // Midi firmware without colorCorrection in quasar.cfg must keep identity even with red.json present.
        let midi_mat = load_color_matrix_from(
            "androidboot.serialno=R104WGC005FD4R",
            Some("Yandex Cucumber\0"),
            Some(r#"{"leds":{"clock":{}}}"#),
            &dir,
        );
        assert!(midi_mat.is_identity());
        // If quasar.cfg enables colorCorrection/ledconfigs, calibration loads.
        let enabled_mat = load_color_matrix_from(
            "androidboot.serialno=R104WGC005FD4R",
            Some("Yandex Cucumber\0"),
            Some(r#"{"colorCorrection":{"path":"ledconfigs"}}"#),
            &dir,
        );
        assert!(!enabled_mat.is_identity());
        // Legacy Lite serial (32 chars L*) keeps loading red.json directly.
        let lite_mat = load_color_matrix_from(
            "androidboot.serialno=LR000000000000000000000000000000",
            Some("Yandex Mini\0"),
            None,
            &dir,
        );
        assert!(!lite_mat.is_identity());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finished_timer_pulses_four_zeros_and_colon_together() {
        let frame = |ms: u64, brightness| St::clock_frame(&ClockReading {
            hh: 0, mm: 0, brightness, auto_ceiling: brightness, dot: None, timer: true, preview: false,
            timer_elapsed: Some(Duration::from_millis(ms)),
        });
        let peak = frame(0, 100);
        for (i, &v) in peak.iter().enumerate() {
            let on = (i < 28 && i % 7 != 6) || matches!(i, 36 | 41);
            assert_eq!(v, if on { 100 } else { 0 }, "segment {i}");
        }
        let mut last = peak[0];
        for ms in (0..=500).step_by(20) {
            let f = frame(ms, 100);
            assert_eq!(f, frame(1000 - ms, 100));
            assert_eq!(f, peak.map(|v| if v == 0 { 0 } else { f[0] }));
            assert!(f[0] <= last && last - f[0] <= 6);
            last = f[0];
        }
        assert_eq!(last, 8);
        for ms in (0..1000).step_by(10) {
            assert_eq!(frame(ms, 100), frame(ms + 1000, 100));
            assert_eq!(frame(ms, 100), frame(ms + 60_000, 100));
        }
        assert_eq!(frame(1000, 40)[0], gamma_brightness(0.4, 100) as u8);
        assert_eq!(frame(0, 0), [0; crate::led_midi::SEGMENTS.len()]);
    }

    #[test]
    fn clock_digits_mask_renders_time() {
        let m = clock_digits_mask(12, 30);
        // digit 1: b, c only
        assert_eq!(m[0], [false, true, true, false, false, false, false]);
        // digit 2: a, b, d, e, g
        assert_eq!(m[1], [true, true, false, true, true, false, true]);
        // digit 3: a, b, c, d, g
        assert_eq!(m[2], [true, true, true, true, false, false, true]);
        // digit 0: a, b, c, d, e, f
        assert_eq!(m[3], [true, true, true, true, true, true, false]);
        assert_eq!(clock_seg_lit("a0", false, &m), Some(false));
        assert_eq!(clock_seg_lit("b0", false, &m), Some(true));
    }

    #[test]
    fn boot_ring_framebuffer_is_cleared_but_screen_is_not() {
        let dir = std::env::temp_dir().join(format!("jarvis-fb-test-{}", crate::settings::rand_hex(6)));
        let (sys, dev) = (dir.join("sys"), dir.join("dev"));
        for (fb, name, size, stride) in [("fb0", "YNDX LED ring", "3,1", "9"), ("fb1", "osd", "800,480", "3200")] {
            std::fs::create_dir_all(sys.join(fb)).unwrap();
            std::fs::write(sys.join(fb).join("name"), format!("{name}
")).unwrap();
            std::fs::write(sys.join(fb).join("virtual_size"), format!("{size}
")).unwrap();
            std::fs::write(sys.join(fb).join("stride"), format!("{stride}
")).unwrap();
        }
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("fb0"), [0x80, 0, 0xff, 0x80, 0, 0xff, 0x80, 0, 0xff]).unwrap();
        std::fs::write(dev.join("fb1"), [7u8; 16]).unwrap();
        assert_eq!(super::clear_led_framebuffers(&sys, &dev, false), 1);
        assert_eq!(std::fs::read(dev.join("fb0")).unwrap(), vec![0u8; 9]);
        assert_eq!(std::fs::read(dev.join("fb1")).unwrap(), vec![7u8; 16]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn triggered_channels_clear_to_zero_before_restoring_trigger() {
        let dir = std::env::temp_dir().join(format!("jarvis-led-test-{}", crate::settings::rand_hex(6)));
        let trig_led = dir.join("bergamot_red_logo0");
        let plain_led = dir.join("mini2_red_ring1");
        std::fs::create_dir_all(&trig_led).unwrap();
        std::fs::create_dir_all(&plain_led).unwrap();
        std::fs::write(trig_led.join("brightness"), "255").unwrap();
        std::fs::write(trig_led.join("trigger"), "none [ledfb-logo] timer").unwrap();
        std::fs::write(plain_led.join("brightness"), "12").unwrap();
        std::fs::write(plain_led.join("trigger"), "[none] timer").unwrap();

        let now = Instant::now();
        let inner = Inner {
            st: Mutex::new(St {
                palette: default_palette(),
                matrix: ColorMatrix::default(),
                style: "builtin".into(),
                preview_style: None,
                bright_k: 0.45,
                catalog: Default::default(),
                off: false,
                stopped: false,
                chans: vec![
                    Chan {
                        path: trig_led.join("brightness"),
                        color: "red".into(),
                        color_idx: 0,
                        max: 255,
                        group: 0,
                        last: -1,
                        trig: String::new(),
                    },
                    Chan {
                        path: plain_led.join("brightness"),
                        color: "red".into(),
                        color_idx: 0,
                        max: 255,
                        group: 1,
                        last: -1,
                        trig: String::new(),
                    },
                ],
                clock: vec![],
                mini1: None,
                station2: None,
                station3: None,
                clock_one_based: false,
                saved: HashMap::new(),
                idle_overlay: None,
                mode: Mode::Off,
                until: None,
                groups: 2,
                since: now,
                level: 0.0,
                target: 0.0,
                hear: 0.0,
                hear_t: 0.0,
                frames: 0,
                lvl_at: now,
                phase: Mode::Off,
                doa: None,
                muted: false,
                vol_flash: None,
                vol_dir: 0,
                clock_fn: None,
                eyes: true,
                wave: false,
                firmware: false,
                firmware_music: false,
                redraw_until: None,
                mood: None,
                ambient: crate::led_scene::Ambient::none(),
                auto_dim: false,
                lamp: None,
                backlight: false,
                rear: Default::default(),
                ring_clip: None,
                weather: None,
                stopwatch: None,
                countdown_fn: None,
                countdown_at: None,
                dim: 1.0,
                alice_active_until: None,
                midi: Midi::default(),
            }),
            events: Default::default(),
            wake: Condvar::new(),
            source: Box::new(crate::settings::default_led),
        };

        {
            let mut state = inner.st.lock().unwrap();
            state.vol_flash = Some(VolumeFlash::new(7.0, None, Instant::now() - VOLUME_TRANSITION));
            state.frame();
            assert_ne!(read_int(&plain_led.join("brightness")), 12);
            state.vol_flash = Some(VolumeFlash::new(7.0, None, Instant::now() - VOLUME_END));
            state.frame();
            assert_eq!(read_int(&plain_led.join("brightness")), 12);
            assert!(state.idle_overlay.is_none());
            assert_eq!(std::fs::read_to_string(trig_led.join("trigger")).unwrap(), "ledfb-logo");
            // sysfs shows the selected trigger in brackets, unlike this test file.
            std::fs::write(trig_led.join("trigger"), "none [ledfb-logo]").unwrap();
        }
        inner.set_inner(Mode::Listening, false);
        assert_eq!(std::fs::read_to_string(trig_led.join("trigger")).unwrap(), "none");
        inner.set_inner(Mode::Off, false);
        assert_eq!(std::fs::read_to_string(trig_led.join("brightness")).unwrap(), "0");
        assert_eq!(std::fs::read_to_string(trig_led.join("trigger")).unwrap(), "ledfb-logo");
        assert_eq!(std::fs::read_to_string(plain_led.join("brightness")).unwrap(), "12");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keep_alive_extends_listening_until_and_respects_disabled_setting() {
        let dir = std::env::temp_dir().join(format!("jarvis-led-ka-{}", crate::settings::rand_hex(6)));
        let led_dir = dir.join("mini2_blue_ring1");
        std::fs::create_dir_all(&led_dir).unwrap();
        std::fs::write(led_dir.join("brightness"), "0").unwrap();
        std::fs::write(led_dir.join("trigger"), "[none] timer").unwrap();

        let now = Instant::now();
        let leds = Leds {
            inner: Arc::new(Inner {
                st: Mutex::new(St {
                    palette: default_palette(),
                    matrix: ColorMatrix::default(),
                    style: "builtin".into(),
                    preview_style: None,
                    bright_k: 0.45,
                    catalog: Default::default(),
                    off: false,
                    stopped: false,
                    chans: vec![Chan {
                        path: led_dir.join("brightness"),
                        color: "blue".into(),
                        color_idx: 2,
                        max: 255,
                        group: 0,
                        last: -1,
                        trig: String::new(),
                    }],
                    clock: vec![],
                    mini1: None,
                    station2: None,
                    station3: None,
                    clock_one_based: false,
                    saved: HashMap::new(),
                idle_overlay: None,
                    mode: Mode::Off,
                    until: None,
                    groups: 1,
                    since: now,
                    level: 0.0,
                    target: 0.0,
                    hear: 0.0,
                    hear_t: 0.0,
                    frames: 0,
                    lvl_at: now,
                    phase: Mode::Off,
                    doa: None,
                    muted: false,
                    vol_flash: None,
                    vol_dir: 0,
                    clock_fn: None,
                    eyes: true,
                    wave: false,
                    firmware: false,
                    firmware_music: false,
                    redraw_until: None,
                    mood: None,
                ambient: crate::led_scene::Ambient::none(),
                auto_dim: false,
                lamp: None,
                backlight: false,
                rear: Default::default(),
                ring_clip: None,
                weather: None,
                stopwatch: None,
                countdown_fn: None,
                countdown_at: None,
                dim: 1.0,
                alice_active_until: None,
                    midi: Midi::default(),
                }),
                events: Default::default(),
                wake: Condvar::new(),
                source: Box::new(crate::settings::default_led),
            }),
        };

        leds.set(Mode::Listening);
        let expired = Instant::now() - Duration::from_secs(1);
        leds.inner.st.lock().unwrap().until = Some(expired);
        leds.keep_alive();
        let renewed = leds.inner.st.lock().unwrap().until.unwrap();
        assert!(renewed > expired + Duration::from_secs(10));

        leds.set(Mode::Off);
        leds.inner.st.lock().unwrap().off = true;
        leds.keep_alive();
        assert_eq!(leds.phase(), Mode::Off);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn system_native_and_volume_led_patterns_drive_channels_with_builtin_fallback() {
        let root = std::env::temp_dir().join(format!("jarvis-led-pat-{}", crate::settings::rand_hex(6)));
        let sys_dir = root.join("patterns");
        let led0_dir = root.join("ring0_red");
        let led1_dir = root.join("ring1_red");
        let led0_blue = root.join("ring0_blue");
        let led1_blue = root.join("ring1_blue");
        for d in [&sys_dir, &led0_dir, &led1_dir, &led0_blue, &led1_blue] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(sys_dir.join("alice_thinking.led"), "loop\nff0000 0000ff 500\n").unwrap();
        std::fs::write(
            sys_dir.join("volume.led"),
            "000000 000000 100\nffffff 000000 100\nffffff ffffff 100\n",
        )
        .unwrap();

        let catalog = crate::led_pattern::LedCatalog::discover_from_dirs(&[sys_dir.as_path()], &root.join("noclock"));
        assert!(catalog.has_any());

        let make_chan = |path: PathBuf, color: &str, color_idx: usize, group: usize| Chan {
            path,
            color: color.into(),
            color_idx,
            max: 255,
            group,
            last: -1,
            trig: String::new(),
        };
        let now = Instant::now();
        let st_base = |style: &str, catalog: crate::led_pattern::LedCatalog| St {
            palette: palette_of(&crate::settings::LedSettings {
                enabled: true,
                brightness: 100,
                listening: "#ffffff".into(),
                thinking: "#ff0000".into(),
                speaking: "#00ff00".into(),
                style: style.into(),
                music: true,
                ..crate::settings::default_led()
            }, &ColorMatrix::default()),
            matrix: ColorMatrix::default(),
            style: style.into(),
            preview_style: None,
            bright_k: 1.0,
            catalog,
            off: false,
            stopped: false,
            chans: vec![
                make_chan(led0_dir.join("brightness"), "red", 0, 0),
                make_chan(led0_blue.join("brightness"), "blue", 2, 0),
                make_chan(led1_dir.join("brightness"), "red", 0, 1),
                make_chan(led1_blue.join("brightness"), "blue", 2, 1),
            ],
            clock: vec![],
            mini1: None,
            station2: None,
            station3: None,
            clock_one_based: false,
            saved: HashMap::new(),
                idle_overlay: None,
            mode: Mode::Thinking,
            until: None,
            groups: 2,
            since: now,
            level: 0.0,
            target: 0.0,
            hear: 0.0,
            hear_t: 0.0,
            frames: 0,
            lvl_at: now,
            phase: Mode::Thinking,
            doa: None,
            muted: false,
            vol_flash: None,
            vol_dir: 0,
            clock_fn: None,
            eyes: true,
            wave: false,
            firmware: false,
            firmware_music: false,
            redraw_until: None,
            mood: None,
                ambient: crate::led_scene::Ambient::none(),
                auto_dim: false,
                lamp: None,
                backlight: false,
                rear: Default::default(),
                ring_clip: None,
                weather: None,
                stopwatch: None,
                countdown_fn: None,
                countdown_at: None,
                dim: 1.0,
                alice_active_until: None,
            midi: Midi::default(),
        };

        // Native mode preserves firmware colors (group 0 -> red, group 1 -> blue).
        let mut st_nat = st_base("native", catalog.clone());
        st_nat.frame();
        assert_eq!(read_int(&led0_dir.join("brightness")), 255);
        assert_eq!(read_int(&led0_blue.join("brightness")), 0);
        assert_eq!(read_int(&led1_dir.join("brightness")), 0);
        assert_eq!(read_int(&led1_blue.join("brightness")), 255);

        // System mode tints the firmware wave using the user palette (#ff0000 for thinking).
        let mut st_sys = st_base("system", catalog.clone());
        st_sys.frame();
        assert_eq!(read_int(&led0_dir.join("brightness")), 255);
        assert_eq!(read_int(&led1_blue.join("brightness")), 0);
        assert!(read_int(&led1_dir.join("brightness")) > 200);

        // volume.led drives step 5 (middle frame: group 0 lit, group 1 off).
        st_sys.vol_flash = Some(VolumeFlash::new(5.0, None, Instant::now() - VOLUME_TRANSITION));
        st_sys.frame();
        assert!(read_int(&led0_dir.join("brightness")) > 100);
        assert_eq!(read_int(&led1_dir.join("brightness")), 0);

        // Builtin mode ("Джарвис") uses Jarvis's own animation even when firmware patterns exist.
        assert_eq!(st_base("builtin", catalog.clone()).effective_style(), "builtin");

        // Missing patterns fall back cleanly to builtin math.
        let mut st_empty = st_base("system", crate::led_pattern::LedCatalog::default());
        assert_eq!(st_empty.effective_style(), "builtin");
        st_empty.mode = Mode::Error;
        st_empty.frame();
        assert!(read_int(&led0_dir.join("brightness")) > 0);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn alice_yields_ring_in_off_and_jarvis_takes_exclusive_control() {
        let dir = std::env::temp_dir().join(format!("jarvis-led-alice-{}", crate::settings::rand_hex(6)));
        let ring_led = dir.join("ring_red");
        std::fs::create_dir_all(&ring_led).unwrap();
        // Штатная Алиса держит своё свечение в sysfs.
        std::fs::write(ring_led.join("brightness"), "77").unwrap();
        std::fs::write(ring_led.join("trigger"), "none [ledfb-ring]").unwrap();

        let now = Instant::now();
        let leds = Leds {
            inner: Arc::new(Inner {
                st: Mutex::new(St {
                    palette: default_palette(),
                    matrix: ColorMatrix::default(),
                    style: "builtin".into(),
                    preview_style: None,
                    bright_k: 0.45,
                    catalog: Default::default(),
                    off: false,
                    stopped: false,
                    chans: vec![Chan {
                        path: ring_led.join("brightness"),
                        color: "red".into(),
                        color_idx: 0,
                        max: 255,
                        group: 0,
                        last: -1,
                        trig: "ledfb-ring".into(),
                    }],
                    clock: vec![],
                    mini1: None,
                    station2: None,
                    station3: None,
                    clock_one_based: false,
                    saved: HashMap::new(),
                    idle_overlay: None,
                    mode: Mode::Off,
                    until: None,
                    groups: 1,
                    since: now,
                    level: 0.0,
                    target: 0.0,
                    hear: 0.0,
                    hear_t: 0.0,
                    frames: 0,
                    lvl_at: now,
                    phase: Mode::Off,
                    doa: None,
                    muted: true,
                    vol_flash: None,
                    vol_dir: 0,
                    clock_fn: None,
                    eyes: true,
                    wave: false,
                    firmware: false,
                    firmware_music: false,
                    redraw_until: None,
                    mood: None,
                    ambient: crate::led_scene::Ambient::none(),
                    auto_dim: false,
                    lamp: None,
                    backlight: false,
                    rear: Default::default(),
                    ring_clip: None,
                    weather: None,
                    stopwatch: None,
                    countdown_fn: None,
                    countdown_at: None,
                    dim: 1.0,
                    alice_active_until: None,
                    midi: Midi::default(),
                }),
                events: Default::default(),
                wake: Condvar::new(),
                source: Box::new(crate::settings::default_led),
            }),
        };

        leds.set_alice_active(Some(Instant::now() + Duration::from_secs(5)));
        {
            let mut st = leds.inner.st.lock().unwrap();
            assert!(st.alice_owns_ring(Instant::now()));
            st.frame();
        }
        // Пока активна Алиса в Mode::Off, Джарвис не затирает её sysfs-каналы (даже при muted=true).
        assert_eq!(read_int(&ring_led.join("brightness")), 77);
        assert_eq!(std::fs::read_to_string(ring_led.join("trigger")).unwrap(), "none [ledfb-ring]");

        // Как только просыпается Джарвис, он сбрасывает флаг Алисы и забирает кольцо себе.
        leds.set(Mode::Speaking);
        {
            let st = leds.inner.st.lock().unwrap();
            assert!(st.alice_active_until.is_none());
            assert_eq!(st.mode, Mode::Speaking);
        }
        assert_eq!(std::fs::read_to_string(ring_led.join("trigger")).unwrap(), "none");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn mini1_dialogue_pixels_render_and_hardware_status_reports_fields() {
        let palette = palette_of(&crate::settings::LedSettings {
            enabled: true,
            brightness: 100,
            listening: "#ffffff".into(),
            thinking: "#00b4ff".into(),
            speaking: "#5a2dff".into(),
            ..crate::settings::default_led()
        }, &ColorMatrix::default());
        let elapsed = Duration::from_millis(50);
        let listen = St::mini1_mode_pixels(&palette.listening, Mode::Listening, elapsed, 0.0, None, 0.1, 1.0);
        let think = St::mini1_mode_pixels(&palette.thinking, Mode::Thinking, elapsed, 0.0, None, 0.2, 1.0);
        let speak = St::mini1_mode_pixels(&palette.speaking, Mode::Speaking, elapsed, 0.8, None, 0.1, 1.0);
        let error = St::mini1_mode_pixels(&palette.error, Mode::Error, elapsed, 0.0, None, 0.1, 1.0);
        assert!(listen.iter().flatten().any(|&v| v > 0));
        assert!(think.iter().flatten().any(|&v| v > 0));
        assert!(speak.iter().flatten().any(|&v| v > 0));
        assert!(error.iter().any(|&[r, g, b]| r > g && r > b));
        assert_ne!(listen, think);

        let now = Instant::now();
        let leds = Leds {
            inner: Arc::new(Inner {
                st: Mutex::new(St {
                    palette,
                    matrix: ColorMatrix::default(),
                    style: "builtin".into(),
                    preview_style: None,
                    bright_k: 1.0,
                    catalog: Default::default(),
                    off: false,
                    stopped: false,
                    chans: vec![],
                    mini1: None,
                    station2: None,
                    station3: None,
                    clock: vec![],
                    clock_one_based: false,
                    saved: HashMap::new(),
                    idle_overlay: None,
                    mode: Mode::Off,
                    until: None,
                    groups: crate::mini1::PIXELS,
                    since: now,
                    level: 0.0,
                    target: 0.0,
                    hear: 0.0,
                    hear_t: 0.0,
                    frames: 0,
                    lvl_at: now,
                    phase: Mode::Off,
                    doa: None,
                    muted: false,
                    vol_flash: None,
                    vol_dir: 0,
                    clock_fn: None,
                    eyes: true,
                    wave: false,
                    firmware: false,
                    firmware_music: false,
                    redraw_until: None,
                    mood: None,
                    ambient: crate::led_scene::Ambient::none(),
                    auto_dim: false,
                    lamp: None,
                    backlight: false,
                    rear: Default::default(),
                    ring_clip: None,
                    weather: None,
                    stopwatch: None,
                    countdown_fn: None,
                    countdown_at: None,
                    dim: 1.0,
                    alice_active_until: None,
                    midi: Midi::default(),
                }),
                events: Default::default(),
                wake: Condvar::new(),
                source: Box::new(crate::settings::default_led),
            }),
        };
        let status = leds.hardware_status();
        assert_eq!(status["mini1_ring"], false);
        assert_eq!(status["mode"], "");
    }

    #[test]
    fn orion_idle_clears_only_the_ring() {
        let dir = std::env::temp_dir().join(format!("led-{}", crate::settings::rand_hex(6)));
        for (name, trigger, expected) in [
            ("orion:blue:ring0","ledfb-ring","0"),
            ("orion:red:ambilight0a","ledfb-ambilight","55"),
            ("cucumber:green:ring0","ledfb-ring","55"),
        ] {
            let folder = dir.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("trigger"), format!("[{trigger}]")).unwrap();
            std::fs::write(folder.join("brightness"), "55").unwrap();
            clear_sysfs_boot_leds(&dir, false);
            assert_eq!(std::fs::read_to_string(folder.join("brightness")).unwrap(), expected);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clear_sysfs_boot_leds_turns_off_ring_while_preserving_clock_mute_and_fb() {
        let dir = std::env::temp_dir().join(format!("jarvis-sys-leds-{}", crate::settings::rand_hex(6)));
        for (name, trig, val) in [
            ("mini2_blue_ring0", "[default-on] none", "255"),
            ("mini2_white_clock-a1", "[none]", "180"),
            ("mini2_red_mute", "[none]", "128"),
            ("cucumber_red_ring0", "none [ledfb-ring] ledfb-logo", "120"),
            ("cucumber_blue_logo0", "none [ledfb-logo]", "90"),
            ("lite2_red_ring0", "none [led_ring_fb]", "75"),
            ("micro_blue_ring1", "[none] led_ring_fb timer", "12"),
            ("micro_blue_ring2", "none [led_ring_fb] timer", "12"),
        ] {
            let p = dir.join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("trigger"), trig).unwrap();
            std::fs::write(p.join("brightness"), val).unwrap();
        }
        assert_eq!(super::clear_sysfs_boot_leds(&dir, false), 2);
        assert_eq!(std::fs::read_to_string(dir.join("mini2_blue_ring0").join("trigger")).unwrap(), "none");
        assert_eq!(std::fs::read_to_string(dir.join("mini2_blue_ring0").join("brightness")).unwrap(), "0");
        assert_eq!(std::fs::read_to_string(dir.join("mini2_white_clock-a1").join("brightness")).unwrap(), "180");
        assert_eq!(std::fs::read_to_string(dir.join("mini2_red_mute").join("brightness")).unwrap(), "128");
        assert_eq!(std::fs::read_to_string(dir.join("cucumber_red_ring0").join("trigger")).unwrap(), "none [ledfb-ring] ledfb-logo");
        assert_eq!(std::fs::read_to_string(dir.join("cucumber_red_ring0").join("brightness")).unwrap(), "120");
        assert_eq!(std::fs::read_to_string(dir.join("cucumber_blue_logo0").join("trigger")).unwrap(), "none [ledfb-logo]");
        assert_eq!(std::fs::read_to_string(dir.join("cucumber_blue_logo0").join("brightness")).unwrap(), "90");
        assert_eq!(std::fs::read_to_string(dir.join("lite2_red_ring0").join("trigger")).unwrap(), "none [led_ring_fb]");
        assert_eq!(std::fs::read_to_string(dir.join("lite2_red_ring0").join("brightness")).unwrap(), "75");
        assert_eq!(std::fs::read_to_string(dir.join("micro_blue_ring1").join("brightness")).unwrap(), "0");
        assert_eq!(std::fs::read_to_string(dir.join("micro_blue_ring2").join("brightness")).unwrap(), "12");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mini3_ring_returns_to_kernel_after_a_leftover_red_frame() {
        let raw = "[none] rfkill-any ledfb-logo ledfb-logo-sync";
        assert_eq!(mini3_fb_trigger_fix("bergamot:red:logo0", raw), Some("ledfb-logo"));
        assert_eq!(mini3_fb_trigger_fix("red:logo0", raw), Some("ledfb-logo"));
        assert_eq!(mini3_fb_trigger_fix("logo:sync", raw), None);
        assert_eq!(mini3_fb_trigger_fix("cucumber:red:logo0", raw), None);
        assert_eq!(mini3_fb_trigger_fix("bergamot:red:logo0", "none [ledfb-logo]"), None);
        assert_eq!(mini3_fb_trigger_fix("bergamot:red:logo0", "[none] timer"), None);

        let dir = std::env::temp_dir().join(format!("jarvis-mini3-trig-{}", crate::settings::rand_hex(6)));
        for (name, value) in [("bergamot_red_logo0", "25"), ("bergamot_blue_logo0", "0")] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("trigger"), raw).unwrap();
            std::fs::write(dir.join(name).join("brightness"), value).unwrap();
        }
        assert_eq!(ensure_mini3_triggers(&dir), 2);
        assert_eq!(std::fs::read_to_string(dir.join("bergamot_red_logo0/trigger")).unwrap(), "ledfb-logo");
        assert_eq!(std::fs::read_to_string(dir.join("bergamot_red_logo0/brightness")).unwrap(), "0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_midi_fb_triggers_reattaches_detached_ring_and_logo() {
        assert_eq!(
            midi_fb_trigger_fix("cucumber:red:ring0", "[none] rfkill-any ledfb-ring ledfb-logo"),
            Some("ledfb-ring")
        );
        assert_eq!(
            midi_fb_trigger_fix("cucumber:blue:logo0", "[none] rfkill-any ledfb-ring ledfb-logo"),
            Some("ledfb-logo")
        );
        assert_eq!(midi_fb_trigger_fix("cucumber:green:ring1", "none [ledfb-ring]"), None);
        assert_eq!(midi_fb_trigger_fix("other:red:ring0", "[none] ledfb-ring"), None);
        assert_eq!(midi_fb_trigger_fix("pickle:red:ring0", "[none] ledfb-ring"), Some("ledfb-ring"));
        assert_eq!(midi_fb_trigger_fix("pickle:ring:sync0", "[none] ledfb-ring ledfb-ring-sync"), Some("ledfb-ring-sync"));
        assert_eq!(midi_fb_trigger_fix("pickle:sync:clock", "[none] ledfb-ring"), None);
        assert_eq!(midi_fb_trigger_fix("cucumber:white:clock-a1", "[none] ledfb-ring"), None);

        let dir = std::env::temp_dir().join(format!("jarvis-midi-trig-{}", crate::settings::rand_hex(6)));
        for (name, trig) in [
            ("cucumber:red:ring0", "[none] rfkill-any ledfb-ring ledfb-logo"),
            ("cucumber:blue:logo0", "[none] rfkill-any ledfb-ring ledfb-logo"),
            ("cucumber:green:ring1", "none [ledfb-ring]"),
            ("other:red:ring0", "[none] ledfb-ring"),
        ] {
            let p = dir.join(name);
            if std::fs::create_dir_all(&p).is_ok() {
                std::fs::write(p.join("trigger"), trig).unwrap();
            }
        }
        // Windows NTFS forbids ':' in filenames; Linux exercises the full sysfs write path too.
        if dir.join("cucumber:red:ring0").exists() {
            assert_eq!(super::ensure_midi_fb_triggers(&dir), 2);
            assert_eq!(std::fs::read_to_string(dir.join("cucumber:red:ring0").join("trigger")).unwrap(), "ledfb-ring");
            assert_eq!(std::fs::read_to_string(dir.join("cucumber:blue:logo0").join("trigger")).unwrap(), "ledfb-logo");
            assert_eq!(std::fs::read_to_string(dir.join("cucumber:green:ring1").join("trigger")).unwrap(), "none [ledfb-ring]");
            assert_eq!(std::fs::read_to_string(dir.join("other:red:ring0").join("trigger")).unwrap(), "[none] ledfb-ring");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clock_retries_failed_writes_without_waiting_for_a_new_minute() {
        let dir = std::env::temp_dir().join(format!("jarvis-segment-{}", crate::settings::rand_hex(8)));
        let mut segment = Chan {
            path: dir.join("brightness"), color: "a1".into(), color_idx: 3,
            max: 255, group: 0, last: -1, trig: String::new(),
        };
        segment.write_segment(150, false);
        assert_eq!(segment.last, Chan::FAILED);
        std::fs::create_dir(&dir).unwrap();
        segment.write_segment(150, false);
        assert_eq!(std::fs::read_to_string(&segment.path).unwrap(), "150");
        assert_eq!(segment.last, 150);
        std::fs::remove_file(&segment.path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        segment.write_segment(150, true);
        assert_eq!(segment.last, Chan::FAILED);
        std::fs::create_dir(&dir).unwrap();
        segment.write_segment(0, false);
        assert_eq!(std::fs::read_to_string(&segment.path).unwrap(), "0");
        std::fs::remove_file(&segment.path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    fn mini2_segment(dir_name: &str, seg: &str) -> Chan {
        Chan {
            path: PathBuf::from(format!("/sys/class/leds/{dir_name}/brightness")),
            color: seg.into(),
            color_idx: 3,
            max: 255,
            group: 0,
            last: -1,
            trig: String::new(),
        }
    }

    #[test]
    fn station3_dialogue_respects_display_ownership_and_mood_expiry() {
        let dir = std::env::temp_dir().join(format!("orion-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let fb = dir.join("fb1");
        for (attr, value) in [("name", "YNDX LED screen"), ("virtual_size", "21,12"), ("stride", "63"), ("fb1", "")] {
            std::fs::write(dir.join(attr), value).unwrap();
        }
        let mut st = state_with_clock(vec![]);
        st.station3 = station3::Screen::open("station3", &dir, &fb);
        let source = |timer| -> ClockSource { Box::new(move || Some(ClockReading {
            hh: 12, mm: 34, brightness: 80, auto_ceiling: 100, dot: None,
            timer, preview: false, timer_elapsed: None,
        })) };
        st.clock_fn = Some(source(false));
        assert!(st.can_show_mood());
        st.draw_station3_clock(None);
        let clock = std::fs::read(&fb).unwrap();
        st.mode = Mode::Listening;
        st.draw_station3_clock(None);
        assert!(st.station3.as_ref().unwrap().face_active());
        st.clock_fn = Some(source(true));
        st.draw_station3_clock(None);
        assert!(!st.station3.as_ref().unwrap().face_active());
        assert_eq!(std::fs::read(&fb).unwrap(), clock);
        st.clock_fn = Some(source(false));
        st.mode = Mode::Off;
        let now = Instant::now();
        st.mood = Some(MoodShow { mood: crate::led_face::Mood::Love, start: now, until: now + Duration::from_secs(2) });
        st.draw_station3_clock(None);
        assert!(st.station3.as_ref().unwrap().face_active());
        st.mood.as_mut().unwrap().until = now;
        st.clock_fn = Some(Box::new(|| None));
        assert!(!st.can_show_mood());
        std::fs::write(&fb, [42; 756]).unwrap();
        st.draw_station3_clock(None);
        assert!(st.mood.is_none());
        assert_eq!(std::fs::read(&fb).unwrap(), [42; 756]);

        st.clock_fn = Some(source(false));
        let leds = Leds { inner: Arc::new(inner_of(st)) };
        let (send, received) = std::sync::mpsc::channel();
        leds.set_event_sink(move |event| send.send(event).unwrap(), || false);
        assert!(leds.moods_available());
        assert!(leds.mood(crate::led_face::Mood::Love, Duration::ZERO));
        assert!(leds.inner.st.lock().unwrap().mood.is_some());
        assert_eq!(received.try_recv().unwrap(), serde_json::json!({
            "type": "led.mood", "mood": "love", "duration_s": 1.0, "local": true,
        }));
        drop(leds);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn station3_note_waits_for_dialogue_and_timer() {
        let dir = std::env::temp_dir().join(format!("orion-note-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let fb = dir.join("fb1");
        for (attr, value) in [("name", "YNDX LED screen"), ("virtual_size", "21,12"), ("stride", "63"), ("fb1", "")] {
            std::fs::write(dir.join(attr), value).unwrap();
        }
        let mut st = state_with_clock(vec![]);
        st.station3 = station3::Screen::open("station3", &dir, &fb);
        let source = |timer| -> ClockSource { Box::new(move || Some(ClockReading {
            hh: 12, mm: 34, brightness: 80, auto_ceiling: 100, dot: None,
            timer, preview: false, timer_elapsed: None,
        })) };
        st.clock_fn = Some(source(false));
        st.draw_station3_clock(None);
        let clock = std::fs::read(&fb).unwrap();
        assert_eq!(st.note_kind(), Some("matrix"));
        assert!(st.set_note("-5°", Duration::from_secs(6)));
        st.mode = Mode::Listening;
        st.draw_station3_clock(None);
        assert!(st.station3.as_ref().unwrap().face_active());
        st.mode = Mode::Off;
        st.station3.as_mut().unwrap().cancel_face();
        st.clock_fn = Some(source(true));
        st.draw_station3_clock(None);
        assert!(st.midi.note.as_ref().unwrap().shown.is_none());
        st.clock_fn = Some(source(false));
        st.draw_station3_clock(None);
        assert!(st.midi.note.as_ref().unwrap().shown.is_some());
        assert_ne!(std::fs::read(&fb).unwrap(), clock);
        st.midi.note.as_mut().unwrap().shown = Some(Instant::now() - Duration::from_secs(7));
        st.draw_station3_clock(None);
        assert_eq!(std::fs::read(&fb).unwrap(), clock);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn orion_eq_yields_to_volume_and_dialogue_then_returns_to_clock() {
        use crate::settings::MusicDisplayStyle::OrionSpectrum;
        let dir = std::env::temp_dir().join(format!("eq-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let fb = dir.join("fb1");
        for (attr, value) in [("name", "YNDX LED screen"), ("virtual_size", "21,12"), ("stride", "63"), ("fb1", "")] {
            std::fs::write(dir.join(attr), value).unwrap();
        }
        let mut st = state_with_clock(vec![]);
        st.station3 = station3::Screen::open("station3", &dir, &fb);
        st.clock_fn = Some(Box::new(|| Some(ClockReading {
            hh: 12, mm: 34, brightness: 80, auto_ceiling: 100, dot: None,
            timer: false, preview: false, timer_elapsed: None,
        })));
        let sound = crate::music_meter::Sound { bands: [0.6; 12], ..Default::default() };
        let pixels = || std::fs::read(&fb).unwrap();
        st.draw_station3_clock(None);
        let clock = pixels();
        st.station3.as_mut().unwrap().set_playing(Some(OrionSpectrum));
        st.draw_station3_clock(Some(&sound));
        let spectrum = pixels();
        st.draw_station3_clock(Some(&crate::music_meter::Sound::default()));
        assert!(pixels().iter().all(|&v| v == 0), "silence during playback must not show the clock");
        st.draw_station3_clock(Some(&sound));
        assert_eq!(pixels(), spectrum);
        assert_ne!(spectrum, clock);
        assert!(spectrum[693..].iter().all(|&v| v > 0));
        st.station3.as_mut().unwrap().test_volume_frames();
        st.station3.as_mut().unwrap().show_volume(4.0, true);
        st.draw_station3_clock(Some(&sound));
        assert_ne!(pixels(), spectrum);
        let screen = st.station3.as_mut().unwrap();
        screen.release_volume();
        screen.overlay(Instant::now() + Duration::from_secs(3));
        st.draw_station3_clock(Some(&sound));
        assert_eq!(pixels(), spectrum);
        st.mode = Mode::Listening;
        st.draw_station3_clock(Some(&sound));
        assert!(st.station3.as_ref().unwrap().face_active());
        st.mode = Mode::Off;
        st.station3.as_mut().unwrap().cancel_face();
        st.draw_station3_clock(Some(&sound));
        assert_eq!(pixels(), spectrum);
        st.station3.as_mut().unwrap().set_playing(None);
        st.draw_station3_clock(Some(&sound));
        assert_eq!(pixels(), clock);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn midi_mode_clip_handoff_keeps_the_last_frame_until_the_next_clip() {
        use crate::led_midi::{SEGMENTS, SavedClip, tests::file_display};
        let dir = std::env::temp_dir().join(format!("midi-handoff-{}", crate::settings::rand_hex(6)));
        let mut st = state_with_clock(vec![]);
        st.midi.display = Some(file_display(&dir));
        let first = dir.join(SEGMENTS[0]);
        std::fs::write(&first, "17").unwrap();
        for (mode, brightness) in [(Mode::Listening, 40), (Mode::Thinking, 80)] {
            let clip = SavedClip { frames: vec![vec![brightness; SEGMENTS.len()]], repeat: true, smooth: false };
            st.midi.events.insert(mode.name().into(), clip.compile().unwrap());
        }
        st.midi.switch_display_mode(Mode::Off, Mode::Listening);
        assert!(st.midi.display.as_mut().unwrap().render(Instant::now()));
        let listening = read_int(&first);
        assert_ne!(listening, 17);
        st.midi.switch_display_mode(Mode::Listening, Mode::Thinking);
        assert_eq!(read_int(&first), listening);
        assert!(st.midi.display.as_mut().unwrap().render(Instant::now()));
        assert_ne!(read_int(&first), listening);
        st.midi.switch_display_mode(Mode::Thinking, Mode::Off);
        assert_eq!(read_int(&first), 17);
        std::fs::remove_dir_all(dir).unwrap();
    }

    pub(super) fn state_with_clock(clock: Vec<Chan>) -> St {
        let now = Instant::now();
        St {
            palette: default_palette(),
            matrix: ColorMatrix::default(),
            style: "builtin".into(),
            preview_style: None,
            bright_k: 1.0,
            catalog: Default::default(),
            off: false,
            stopped: false,
            chans: vec![],
            mini1: None,
            station2: None,
            station3: None,
            clock,
            clock_one_based: true,
            saved: HashMap::new(),
            idle_overlay: None,
            mode: Mode::Off,
            until: None,
            groups: 0,
            since: now,
            level: 0.0,
            target: 0.0,
            hear: 0.0,
            hear_t: 0.0,
            frames: 0,
            lvl_at: now,
            phase: Mode::Off,
            doa: None,
            muted: false,
            vol_flash: None,
            vol_dir: 0,
            clock_fn: None,
            eyes: true,
            wave: false,
            firmware: false,
            firmware_music: false,
            redraw_until: None,
            mood: None,
            ambient: crate::led_scene::Ambient::none(),
            auto_dim: false,
            lamp: None,
            backlight: false,
            rear: Default::default(),
            ring_clip: None,
            weather: None,
            stopwatch: None,
            countdown_fn: None,
            countdown_at: None,
            dim: 1.0,
            alice_active_until: None,
            midi: Midi::default(),
        }
    }

    #[cfg(unix)]
    pub(crate) fn plum_fixture() -> (PathBuf, Arc<Leds>) {
        let dir = std::env::temp_dir().join(format!("plum-led-{}", crate::settings::rand_hex(8)));
        std::fs::create_dir(&dir).unwrap();
        for group in 1..=3 {
            for color in ["red","green","blue"] {
                let node=dir.join(format!("plum:{color}:ring{group}"));
                std::fs::create_dir(&node).unwrap();
                std::fs::write(node.join("max_brightness"),"255").unwrap();
                std::fs::write(node.join("brightness"),if color=="red" {"23"} else {"0"}).unwrap();
                std::fs::write(node.join("trigger"),if color=="red" {"[none] led_ring_fb"} else {"none [led_ring_fb]"}).unwrap();
            }
        }
        for name in ["plum:red:mute","plum:white:clock-a1","plum:sync:clock-0"] {
            let node=dir.join(name);std::fs::create_dir(&node).unwrap();
            std::fs::write(node.join("brightness"),"77").unwrap();
            std::fs::write(node.join("max_brightness"),"255").unwrap();
            std::fs::write(node.join("trigger"),"[none]").unwrap();
        }
        let leds=Leds::new_at(Box::new(|| LedSettings { auto_brightness:false,..crate::settings::default_led() }),&dir);
        leds.set_firmware(false, false);
        (dir,leds)
    }

    #[cfg(unix)]
    pub(crate) fn cleanup_plum_fixture(dir: PathBuf, leds: Arc<Leds>) {
        // Leds::drop signals the detached renderer, but it may still be
        // restoring fixture channels. The renderer owns an Arc<Inner> for
        // its entire lifetime; wait for that reference to be dropped before
        // deleting regular files that stand in for sysfs.
        assert_eq!(Arc::strong_count(&leds), 1, "fixture still owns Leds references");
        let inner = leds.inner.clone();
        drop(leds);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&inner) != 1 {
            assert!(Instant::now() < deadline, "fixture LED renderer did not stop");
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(inner);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plum_layout_and_all_virtual_pixels_project_to_only_three_zones() {
        assert_eq!(plum_channel("plum:blue:ring3"),Some((2,2)));
        for name in ["plum:red:ring0","plum:red:ring4","plum:white:ring1","plum:red:ring1-extra","plum:red:mute","plum:white:clock-a1","other:red:ring1"] {
            assert_eq!(plum_channel(name),None);
        }
        for i in 0..crate::led_midi::RING {
            let mut px=[[0.;3];crate::led_midi::RING];px[i]=[1.,0.4,0.];
            let result=plum_project(&px);
            let group=i/(crate::led_midi::RING/3);
            for (g,rgb) in result.iter().enumerate() {
                if group==g { assert!(rgb[0]>0.6 && rgb[1]>0.24 && rgb[1]<rgb[0] && rgb[2]==0.); }
                else { assert_eq!(*rgb,[0.;3]); }
            }
        }
        let uniform=plum_project(&[[0.8,0.3,0.6];crate::led_midi::RING]);
        assert!(uniform.iter().all(|rgb|rgb.iter().zip([0.8,0.3,0.6]).all(|(&x,y)|(x-y).abs()<1e-10)));
    }

    #[cfg(unix)]
    #[test]
    fn plum_capability_is_exact_and_unknown_trigger_fails_closed() {
        let (dir,leds)=plum_fixture();
        assert!(leds.music_available());
        assert_eq!(leds.hardware_status()["plum_rgb_segments"],3);
        let mut st=leds.inner.st.lock().unwrap();
        assert!(st.plum_ring());
        let missing=st.chans.pop().unwrap();
        assert!(!st.plum_ring() && !st.supports_ring());
        st.chans.push(missing);
        let node=dir.join("plum:blue:ring3");
        std::fs::write(node.join("trigger"),"none [timer]").unwrap();
        st.paint_sysfs_ring(&[[1.,0.,0.];crate::led_midi::RING],1.);
        assert!(st.idle_overlay.is_none());
        for c in &st.chans {
            assert!(c.trig.is_empty());
            assert_eq!(read_int(&c.path),if c.color_idx==0 {23} else {0});
        }
        assert_eq!(std::fs::read_to_string(node.join("trigger")).unwrap(),"none [timer]");
        drop(st);cleanup_plum_fixture(dir,leds);
    }

    #[cfg(unix)]
    #[test]
    fn plum_real_synthetic_pcm_beat_and_cover_colours_then_fade_restore() {
        let (dir,leds)=plum_fixture();
        let mut st=leds.inner.st.lock().unwrap();
        let look=crate::led_midi::MusicLook {
            colors:[[1.,0.,0.],[0.,0.15,1.],[0.,0.15,1.]], count:2, brightness:100, ring_enabled:true,
            mode:MusicLedMode::CoverTwo,display:crate::settings::MusicDisplayStyle::Off.into(),
            alice_preset:Default::default(), sensitivity:100, smoothness:0,
        };
        st.midi.music=Some(look);
        let tone=|hz:f64,amp:f64| -> Vec<f32> {(0..2048).map(|i|(amp*(std::f64::consts::TAU*hz*i as f64/48000.).sin()) as f32).collect()};
        let kick=crate::music_meter::lite2_fixture_power(&tone(70.,0.6));
        let soft=crate::music_meter::lite2_fixture_power(&tone(70.,0.03));
        let high=crate::music_meter::lite2_fixture_power(&tone(7000.,0.4));
        let quiet=crate::music_meter::lite2_fixture_power(&tone(7000.,0.003));
        let mut beats=0;
        let mut peak_red=0;
        let mut peak_blue=0;
        let mut min_total=i64::MAX;
        let mut max_total=0;
        for i in 0..240 {
            // 120ish BPM, plus periodic highs. The test traverses the actual
            // interleaved dmix window fixture -> FFT -> Meter -> Lights -> sysfs.
            let signal=if i<160 {if i%16<2 {kick} else {soft}} else if i%16<3 {high} else {quiet};
            let sound=st.midi.meter.step(Some(signal),0.032);
            if sound.beat { beats+=1; }
            st.midi_music_frame(&sound);
            if st.midi.plum_owned {
                let total: i64=st.chans.iter().map(|c|read_int(&c.path)).sum();
                if i>40 { min_total=min_total.min(total);max_total=max_total.max(total); }
                if i<160 { peak_red=peak_red.max(st.chans.iter().filter(|c|c.color_idx==0).map(|c|read_int(&c.path)).max().unwrap()); }
                else { peak_blue=peak_blue.max(st.chans.iter().filter(|c|c.color_idx==2).map(|c|read_int(&c.path)).max().unwrap()); }
            }
        }
        assert!(beats>=6,"only {beats} bass beats detected");
        assert!(peak_red>=20 && peak_blue>=10,"red {peak_red}, blue {peak_blue}");
        assert!(max_total>min_total+25,"brightness never changed {min_total}..{max_total}");
        st.midi.music=None;
        for _ in 0..150 { let sound=st.midi.meter.step(None,0.032);st.midi_music_frame(&sound); }
        assert!(st.idle_overlay.is_none() && !st.midi.plum_owned);
        for c in &st.chans {
            assert_eq!(read_int(&c.path),if c.color_idx==0 {23} else {0});
            assert_eq!(std::fs::read_to_string(c.path.with_file_name("trigger")).unwrap(),if c.color_idx==0 {"[none] led_ring_fb"} else {"led_ring_fb"});
        }
        for name in ["plum:red:mute","plum:white:clock-a1","plum:sync:clock-0"] {assert_eq!(read_int(&dir.join(name).join("brightness")),77);}
        eprintln!("Lite2 synthetic PCM: {beats} beats; red max {peak_red}, blue max {peak_blue}; intensity total {min_total}..{max_total}");
        drop(st);cleanup_plum_fixture(dir,leds);
    }

    #[cfg(unix)]
    #[test]
    fn plum_alice_handoff_mute_alarm_lamp_and_silence_return_ring() {
        let (dir,leds)=plum_fixture();
        // A hardware fixture is a regular file, so simulate the brackets that
        // Linux sysfs automatically supplies after a trigger write.
        let reset_triggers=||for group in 1..=3 {for color in ["green","blue"] {
            std::fs::write(dir.join(format!("plum:{color}:ring{group}/trigger")),"none [led_ring_fb]").unwrap();
        }};
        let paint=|st:&mut St| st.paint_sysfs_ring(&[[0.1,0.8,1.0];crate::led_midi::RING],1.);
        {let mut st=leds.inner.st.lock().unwrap();paint(&mut st);assert!(st.midi.plum_owned);}
        leds.set_alice_active(Some(Instant::now()+Duration::from_secs(5)));
        {let mut st=leds.inner.st.lock().unwrap();assert!(st.idle_overlay.is_none());st.frame();assert!(!st.midi.plum_owned);}
        leds.set_alice_active(None);reset_triggers();
        {let mut st=leds.inner.st.lock().unwrap();paint(&mut st);assert!(st.midi.plum_owned);}
        leds.set_firmware(true,true);
        {let mut st=leds.inner.st.lock().unwrap();assert!(st.idle_overlay.is_none());st.frame();assert!(!st.midi.plum_owned);}
        leds.set_firmware(false,false);reset_triggers();
        {let mut st=leds.inner.st.lock().unwrap();paint(&mut st);}
        leds.set_muted(true);
        {let st=leds.inner.st.lock().unwrap();assert!(st.muted);assert!(st.chans.iter().filter(|c| c.color_idx!=0).all(|c|read_int(&c.path)==0));}
        leds.set_muted(false);reset_triggers();
        assert!(leds.set_lamp(Some(crate::led_scene::Lamp::Night)));
        {let mut st=leds.inner.st.lock().unwrap();st.frame();assert!(st.midi.plum_owned && st.lamp.is_some());}
        assert!(leds.set_lamp(None));reset_triggers();
        {let mut st=leds.inner.st.lock().unwrap();paint(&mut st);}
        leds.set(Mode::Alarm);
        {let st=leds.inner.st.lock().unwrap();assert_eq!(st.mode,Mode::Alarm);assert!(!st.midi.plum_owned);}
        leds.set(Mode::Off);reset_triggers();
        {let mut st=leds.inner.st.lock().unwrap();
            st.midi.music=Some(crate::led_midi::MusicLook{colors:[[1.,0.,0.];3],count:1,brightness:100,ring_enabled:true,mode:MusicLedMode::CoverOne,display:crate::settings::MusicDisplayStyle::Off.into(),alice_preset:Default::default(),sensitivity:100,smoothness:0});
            for _ in 0..100 { let sound=st.midi.meter.step(None,0.032);st.midi_music_frame(&sound); }
            assert!(st.idle_overlay.is_none() && !st.midi.plum_owned,"silence must not capture RGB triggers");
        }
        for name in ["plum:red:mute","plum:white:clock-a1","plum:sync:clock-0"] {assert_eq!(read_int(&dir.join(name).join("brightness")),77);}
        cleanup_plum_fixture(dir,leds);
    }

    #[cfg(unix)]
    #[test]
    fn muted_mic_lights_only_the_logo_and_keeps_music_on_the_ring() {
        use crate::led_midi::{LOGO, RING, Strip};
        let dir = std::env::temp_dir().join(format!("jarvis-muted-logo-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir(&dir).unwrap();
        let (ring, logo) = (dir.join("ring"), dir.join("logo"));
        std::fs::write(&ring, [0u8; RING * 3]).unwrap();
        std::fs::write(&logo, [0u8; LOGO * 3]).unwrap();
        let leds = Leds::new_at(Box::new(crate::settings::default_led), &dir.join("no-sysfs"));
        let mut st = leds.inner.st.lock().unwrap();
        st.midi.ring = Some(Strip::for_test(&ring));
        st.midi.logo = Some(Strip::for_test(&logo));
        let lit = |p: &Path| std::fs::read(p).unwrap().iter().any(|&v| v > 0);
        let red = |p: &Path| std::fs::read(p).unwrap().chunks(3).all(|px| px[0] > 0 && px[1] == 0 && px[2] == 0);
        let settle = |st: &mut St| for _ in 0..3 {
            st.frame();
            std::thread::sleep(Duration::from_millis(250));
            st.frame();
        };

        // Тишина: красная только кнопка.
        st.muted = true;
        settle(&mut st);
        assert!(red(&logo) && !lit(&ring));

        // Музыка: кольцо живёт, кнопка остаётся красной.
        st.midi.music = Some(crate::led_midi::MusicLook { colors: [[0.0, 0.4, 1.0]; 3], count: 1, brightness: 100, ring_enabled: true,
            mode: MusicLedMode::CoverOne, display: crate::settings::MusicDisplayStyle::Off.into(), alice_preset: Default::default(), sensitivity: 100, smoothness: 0 });
        st.frame();
        assert_eq!(st.midi.ring_kind, Some(5));
        let sound = crate::music_meter::Sound { bands: [0.8; crate::music_meter::BANDS], loud: 0.9, kick: 1.0, dt: 0.033, ..Default::default() };
        for _ in 0..60 { st.midi_music_frame(&sound); }
        std::thread::sleep(Duration::from_millis(500));
        st.midi_music_frame(&sound);
        assert!(lit(&ring) && !red(&ring) && red(&logo));

        // Громкость рисует кольцо, кнопка всё ещё красная.
        st.midi_volume(0.8, 1.0);
        assert!(lit(&ring) && red(&logo));

        // Микрофон включили, музыки нет: гаснет всё.
        st.midi.music = None;
        st.midi.brightness = 0.0;
        st.muted = false;
        settle(&mut st);
        assert!(!lit(&ring) && !lit(&logo));

        // Без отдельной кнопки знак по-прежнему на кольце.
        st.midi.logo = None;
        st.muted = true;
        settle(&mut st);
        assert!(red_or_dark(&ring) && lit(&ring));
        drop(st);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    fn red_or_dark(p: &Path) -> bool {
        std::fs::read(p).unwrap().chunks(3).all(|px| px[1] == 0 && px[2] == 0)
    }

    pub(super) fn station2_fixture() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("station2-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir(&dir).unwrap();
        let fb = dir.join("fb0");
        std::fs::write(&fb, [9u8; 356]).unwrap();
        for (attr, value) in [("name", "YNDX LED screen"), ("virtual_size", "89,1"), ("stride", "356"), ("bits_per_pixel", "32")] {
            std::fs::write(dir.join(attr), format!("{value}\n")).unwrap();
        }
        (dir, fb)
    }

    #[cfg(unix)] // имя датчика с двоеточием
    #[test]
    fn station2_first_and_followup_listening_ignore_panel_light() {
        let (dir, fb) = station2_fixture();
        let sensor = dir.join("iio:device0");
        std::fs::create_dir(&sensor).unwrap();
        let lux = sensor.join("in_illuminance_input");
        std::fs::write(&lux, "0.53").unwrap();
        let mut st = state_with_clock(vec![]);
        st.station2 = station2::Panel::open("station2", &dir, &fb);
        st.ambient = crate::led_scene::Ambient::discover_in(&dir);
        st.auto_dim = true;
        st.palette.listening = color_rgbw("#00ff00", 45);
        st.mode = Mode::Listening;
        st.since = Instant::now();
        st.frame();
        let first = std::fs::read(&fb).unwrap();
        assert_eq!(first[1], gamma_brightness(0.45 * 0.70, 255) as u8);
        std::fs::write(&lux, "160").unwrap();
        let now = Instant::now();
        st.mode = Mode::Speaking;
        st.frame();
        for seconds in [1, 5] {
            assert_eq!(st.ambient_dim(now + Duration::from_secs(seconds)), 0.70);
        }
        assert_eq!(st.ambient.lux(), Some(0.53));
        st.mode = Mode::Listening;
        st.since = Instant::now();
        st.frame();
        assert_eq!(std::fs::read(&fb).unwrap(), first);
        st.station2.as_mut().unwrap().release();
        st.mode = Mode::Off;
        st.ambient_dim(now + Duration::from_secs(6));
        assert_eq!(st.ambient_dim(now + Duration::from_secs(10)), 1.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn calibrated_station2_ignores_its_own_panel_even_when_polled() {
        let (dir, fb) = station2_fixture();
        let sensor = dir.join("iio:device0");
        std::fs::create_dir(&sensor).unwrap();
        let lux = sensor.join("in_illuminance_input");
        std::fs::write(&lux, "2").unwrap();
        let mut st = state_with_clock(vec![]);
        st.station2 = station2::Panel::open("station2", &dir, &fb);
        st.ambient = crate::led_scene::Ambient::discover_in(&dir);
        st.ambient.set_calibration(crate::settings::BrightnessCalibration {
            dark: Some(2.0), bright: Some(60.0),
        });
        st.auto_dim = true;
        st.mode = Mode::Listening;
        st.frame();
        let held = st.dim;
        assert!(held < 0.70);
        std::fs::write(&lux, "160").unwrap();
        let now = Instant::now();
        assert_eq!(st.ambient_dim(now + Duration::from_secs(3)), held);
        let leds = Leds { inner: Arc::new(inner_of(st)) };
        assert_eq!(leds.light_reading(), None);
        let mut st = leds.inner.st.lock().unwrap();
        assert_eq!(st.ambient.lux(), Some(2.0));
        st.station2.as_mut().unwrap().release();
        st.mode = Mode::Off;
        st.ambient_dim(now + Duration::from_secs(4));
        assert_eq!(st.ambient_dim(now + Duration::from_secs(8)), 1.0);
        drop(st);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn station2_music_stops_without_another_render_tick_and_keeps_voice_exit() {
        let (dir, fb) = station2_fixture();
        let mut st = state_with_clock(vec![]);
        st.station2 = station2::Panel::open("station2", &dir, &fb);
        let leds = Leds { inner: Arc::new(inner_of(st)) };
        let look = crate::led_midi::MusicLook {
            colors: [[1., 0., 0.]; 3],
            count: 1,
            brightness: 100,
            ring_enabled: true,
            mode: MusicLedMode::CoverOne,
            display: crate::music::PluginDisplayMode::Off,
            alice_preset: Default::default(),
            sensitivity: 100,
            smoothness: 0,
        };
        // Нет фонового потока. Пауза должна погасить последний кадр сама.
        for _ in 0..2 {
            leds.set_music(Some(look));
            leds.inner.st.lock().unwrap().frame();
            assert_eq!(leds.hardware_status()["station2_music_active"], true);
            assert_eq!(leds.hardware_status()["station2_lit_pixels"], 89);
            leds.set_music(None);
            assert_eq!(leds.hardware_status()["station2_music_active"], false);
            assert_eq!(std::fs::read(&fb).unwrap(), [0; 356]);
        }

        leds.set_music(Some(look));
        leds.inner.st.lock().unwrap().frame();
        leds.set(Mode::Listening);
        leds.set(Mode::Off);
        assert_eq!(leds.hardware_status()["station2_exiting"], true);
        leds.set_music(None);
        assert_eq!(leds.hardware_status()["station2_exiting"], true);
        leds.inner.st.lock().unwrap().station2.as_mut().unwrap()
            .step_exit(Instant::now() + Duration::from_millis(60));
        assert_eq!(std::fs::read(&fb).unwrap(), [0; 356]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn station2_validates_panel_and_returns_it_to_alice_after_dialogue() {
        let (dir, fb) = station2_fixture();
        let original = [9u8; 356];
        let open = |model| station2::Panel::open(model, &dir, &fb);
        assert!(open("midi").is_none());
        for attr in ["name", "virtual_size", "stride", "bits_per_pixel"] {
            let path = dir.join(attr);
            let saved = std::fs::read(&path).unwrap();
            std::fs::write(&path, "0").unwrap();
            assert!(open("station2").is_none());
            std::fs::write(path, saved).unwrap();
        }
        let mut st = state_with_clock(vec![]);
        st.station2 = open("station2");
        let leds = Leds {
            inner: Arc::new(Inner {
                st: Mutex::new(st),
                events: Default::default(),
                wake: Condvar::new(),
                source: Box::new(|| LedSettings {
                    listening: "#ff0000".into(), brightness: 50, auto_brightness: false,
                    ..crate::settings::default_led()
                }),
            }),
        };
        let read = || std::fs::read(&fb).unwrap();
        assert!(leds.available());
        assert!(leds.music_available());
        assert_eq!(leds.hardware_status()["station2_panel"], true);
        assert_eq!(read(), original);
        leds.set(Mode::Listening);
        assert_eq!(&read()[..4], &[55, 0, 0, 0]);
        leds.set(Mode::Thinking);
        assert_ne!(read(), original);
        leds.set(Mode::Speaking);
        leds.set(Mode::Off);
        assert_eq!(leds.hardware_status()["station2_exiting"], true);
        assert_ne!(read(), [0; 356]);
        leds.inner.st.lock().unwrap().station2.as_mut().unwrap()
            .step_exit(Instant::now() + Duration::from_millis(60));
        assert_eq!(read(), [0; 356]);
        assert_eq!(leds.hardware_status()["station2_exiting"], false);
        assert_eq!(leds.hardware_status()["station2_lit_pixels"], 0);
        leds.set(Mode::Listening);
        std::fs::write(&fb, [5u8; 356]).unwrap();
        leds.set(Mode::Off);
        leds.flash_volume(4);
        assert_eq!(read(), [5u8; 356]);
        leds.set(Mode::Listening);
        leds.set(Mode::Off);
        assert_eq!(leds.hardware_status()["station2_exiting"], true);
        leds.inner.set_inner(Mode::Off, true);
        assert_eq!(leds.hardware_status()["station2_exiting"], false);
        assert_eq!(read(), [0; 356]);
        leds.set(Mode::Listening);
        leds.configure(&LedSettings { enabled: false, ..crate::settings::default_led() });
        assert_eq!(read(), [0; 356]);
        assert_eq!(leds.hardware_status()["station2_errors"], 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mini2_display_detects_segment_regardless_of_sort_order() {
        let st = state_with_clock(vec![
            mini2_segment("aux:white:clock-a1", "a1"),
            mini2_segment("mini2:white:clock-plus1", "plus1"),
        ]);
        assert!(st.mini2_display());
    }

    #[test]
    fn lite2_eyes_yield_to_volume_timer_wave_and_mute() {
        let (dir, mut clock) = file_clock("plum-eyes");
        for (i, c) in clock.iter_mut().enumerate() {
            c.color = format!("{}{}", c.color.as_bytes()[0] as char, i / 7);
        }
        let mut st = state_with_clock(clock);
        st.clock_one_based = false;
        st.eyes = true;
        st.wave = false;
        st.mode = Mode::Listening;
        st.phase = Mode::Listening;
        assert!(!st.draw_lite2_face(false), "same layout on a different model");
        st.midi.lite2 = true;
        let reading = |timer| ClockReading { hh: 12, mm: 34, brightness: 100, dot: None, timer,
            preview: false, auto_ceiling: 100, timer_elapsed: None };
        st.clock_fn = Some(Box::new(move || Some(reading(false))));
        let snapshot = |s: &St| s.clock.iter().map(|c| read_int(&c.path)).collect::<Vec<_>>();
        st.draw_clock_mode(0.1, true);
        let face = snapshot(&st);
        assert!(face.iter().any(|&v| v > 0));
        assert!(st.midi.expression.is_some());
        st.vol_flash = Some(VolumeFlash::new(7., None, Instant::now() - VOLUME_TRANSITION));
        st.frame();
        let number = snapshot(&st);
        assert_ne!(number, face);
        st.vol_flash = None;
        st.frame();
        assert_ne!(snapshot(&st), number);
        st.mode = Mode::Off;
        st.off = true;
        st.frame();
        assert_eq!(st.dialogue_face(), Some(Mode::Listening));
        st.clock_fn = Some(Box::new(move || Some(reading(true))));
        st.frame();
        let timer = snapshot(&st);
        st.draw_clock_time();
        assert_eq!(timer, snapshot(&st));
        st.clock_fn = Some(Box::new(move || Some(reading(false))));
        st.wave = true;
        assert_eq!(st.dialogue_face(), None);
        st.wave = false;
        st.muted = true;
        assert_eq!(st.dialogue_face(), None);
        st.muted = false;
        st.eyes = false;
        assert_eq!(st.dialogue_face(), None);
        st.eyes = true;
        st.phase = Mode::Off;
        st.frame();
        assert!(st.midi.expression.is_none());
        assert_ne!(snapshot(&st), face);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plum_shows_volume_number_on_segment_clock() {
        let dir = std::env::temp_dir().join(format!("plum-volume-{}", crate::settings::rand_hex(6)));
        let mut clock = vec![];
        for digit in 0..4 {
            for part in "abcdefgh".chars() {
                let folder = dir.join(format!("plum_white_clock_{part}{digit}"));
                std::fs::create_dir_all(&folder).unwrap();
                let path = folder.join("brightness");
                std::fs::write(&path, "0").unwrap();
                clock.push(Chan {
                    path, color: format!("{part}{digit}"), color_idx: 3, max: 255, group: 0, last: -1, trig: String::new(),
                });
            }
        }
        let mut st = state_with_clock(clock);
        st.clock_one_based = false;
        st.clock_fn = Some(Box::new(|| Some(ClockReading {
            hh: 12, mm: 34, brightness: 100, dot: None, timer: false, preview: false, auto_ceiling: 100, timer_elapsed: None,
        })));
        let leds = Leds {
            inner: Arc::new(Inner { events: Default::default(), st: Mutex::new(st), wake: Condvar::new(), source: Box::new(crate::settings::default_led) }),
        };
        let lit = |name: &str| read_int(&dir.join(format!("plum_white_clock_{name}/brightness"))) > 0;
        leds.flash_volume_step(7.0, 1);
        // 70% при шаге вверх справа: разряды 2 и 3; «7» — a,b,c, «0» — a..f.
        assert!(leds.inner.st.lock().unwrap().segment_clock_display());
        assert!(lit("a2") && lit("b2") && lit("c2") && !lit("d2") && !lit("g2"));
        assert!(lit("a3") && lit("f3") && !lit("g3"));
        assert!(!lit("a0") && !lit("a1"));
        // 40% при шаге вниз слева: разряды 0 и 1; «4» — b,c,f,g, «0» — a..f.
        {
            let mut st = leds.inner.st.lock().unwrap();
            st.vol_flash = Some(VolumeFlash {
                from: 4.0, to: 4.0, started: Instant::now() - VOLUME_TRANSITION,
                fade: (VOLUME_FADE_START, VOLUME_END),
            });
            st.vol_dir = -1;
            st.frame();
        }
        assert!(lit("b0") && lit("c0") && lit("f0") && lit("g0") && !lit("a0"));
        assert!(lit("a1") && lit("f1") && !lit("g1"));
        assert!(!lit("a2") && !lit("a3"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mini3_replaces_firmware_digits_with_a_wave_and_restores_the_clock() {
        let (dir, mut clock) = file_clock("bergamot");
        for (i, c) in clock.iter_mut().enumerate() {
            c.color = format!("{}{}", c.color.as_bytes()[0] as char, i / 7);
        }
        let mut st = state_with_clock(clock);
        st.clock_one_based = false;
        st.midi.mini3 = true;
        let leds = Leds { inner: Arc::new(inner_of(st)) };
        let firmware = |st: &St| {
            for c in &st.clock { std::fs::write(&c.path, "111").unwrap(); }
        };
        let wave = |st: &St| {
            assert!(st.clock.iter().all(|c| c.color.starts_with('g') || read_int(&c.path) == 0));
            assert!(st.clock.iter().any(|c| c.color.starts_with('g') && read_int(&c.path) > 0));
        };
        leds.set_firmware(true, false);
        leds.alice_volume(7.0, 1);
        assert!(leds.inner.st.lock().unwrap().midi.mini3_volume.is_none());
        for mode in [Mode::Listening, Mode::Thinking, Mode::Speaking] {
            firmware(&leds.inner.st.lock().unwrap());
            leds.set(mode);
            let mut st = leds.inner.st.lock().unwrap();
            st.draw_clock_mode(0.5, false);
            wave(&st);
        }
        leds.alice_volume(7.0, 1);
        {
            let mut st = leds.inner.st.lock().unwrap();
            assert!(st.vol_flash.is_none(), "громкость не должна захватывать кольцо");
            let lit = |part: &str| st.clock.iter().any(|c| c.color == part && read_int(&c.path) > 0);
            assert!(lit("a2") && lit("b2") && lit("c2") && !lit("d2") && !lit("g2"));
            assert!(lit("a3") && lit("f3") && !lit("g3") && !lit("a0"));
            firmware(&st);
            st.midi.mini3_volume.as_mut().unwrap().started = Instant::now() - ALICE_VOLUME_END;
            st.draw_clock_mode(0.6, false);
            wave(&st);
        }
        for mode in [Mode::Alarm, Mode::Error, Mode::Bluetooth] {
            leds.set(Mode::Listening);
            leds.alice_volume(5.0, -1);
            leds.set(mode);
            leds.alice_volume(3.0, 1);
            let st = leds.inner.st.lock().unwrap();
            assert!(st.midi.mini3_volume.is_none());
            wave(&st);
        }
        leds.set(Mode::Off);
        assert_eq!(shown(&leds.inner.st.lock().unwrap()), vec![111; 28]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mini3_speaking_pulse_does_not_change_other_rings() {
        let dir = std::env::temp_dir().join(format!("ring-pulse-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("blue");
        let mut st = state_with_clock(vec![]);
        st.mode = Mode::Speaking;
        st.groups = 1;
        st.chans.push(Chan { path: path.clone(), color: "blue".into(), color_idx: 2, max: 255, group: 0, last: -1, trig: String::new() });
        for (mini3, peak) in [(false, 1.0), (true, 1.6)] {
            st.midi.mini3 = mini3;
            st.level = 1.0;
            st.target = 1.0;
            st.lvl_at = Instant::now();
            st.frame();
            assert_eq!(read_int(&path), gamma_brightness(st.palette.speaking[2] * peak, 255));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mini2_shows_the_wave_over_alice_clock() {
        // #149: часы ведёт Алиса, поэтому своего времени у Джарвиса нет, но волна в разговоре идёт.
        let mut st = state_with_clock((1..=4).map(|i| mini2_segment(&format!("mini2:white:clock-g{i}"), &format!("g{i}"))).collect());
        assert!(st.read_clock().is_none());
        st.mode = Mode::Listening;
        st.frame();
        assert_eq!(st.frames, 1);
    }

    #[test]
    fn dash_wave_lights_only_middle_segments() {
        for (mode, level, hear) in [(Mode::Listening, 0.0, 1.0), (Mode::Thinking, 0.0, 0.0), (Mode::Speaking, 1.0, 0.0)] {
            let frame = St::wave_frame(mode, level, hear, 1.0, 0.5);
            for (i, &v) in frame.iter().enumerate() {
                let dash = i < 28 && i % 7 == 6;
                assert!(dash || v == 0, "{mode:?}: сегмент {}", crate::led_midi::SEGMENTS[i]);
            }
            assert!(frame.iter().any(|&v| v > 40), "{mode:?}");
        }
        // Тихо — горят две средние, громко — все четыре.
        let lit = |hear| St::wave_frame(Mode::Listening, 0.0, hear, 1.0, 0.5).iter().filter(|&&v| v > 0).count();
        assert_eq!((lit(0.0), lit(1.0)), (2, 4));
        assert_eq!(eye_preview("wave", 1.0).duration(), Duration::from_secs(3));
    }

    #[test]
    fn alice_animations_keep_jarvis_off_the_ring() {
        let inner = Arc::new(Inner { events: Default::default(), st: Mutex::new(state_with_clock(vec![])), wake: Condvar::new(), source: Box::new(crate::settings::default_led) });
        let leds = Leds { inner };
        leds.set_firmware(true, true);
        leds.flash_volume_step(5.0, 1);
        assert!(leds.inner.st.lock().unwrap().vol_flash.is_none());
        // Без дисплея разговор показать больше негде, поэтому кольцо остаётся у Джарвиса.
        assert!(!leds.inner.st.lock().unwrap().ring_left_to_alice());
        // Число на дисплее гаснет вместе с числом прошивки: через 1,4 с, а не через 1,9.
        let now = Instant::now();
        let mut flash = VolumeFlash::new(5.0, None, now);
        assert!(flash.sample(now + Duration::from_millis(1500)).is_some());
        flash.fade = (ALICE_VOLUME_FADE_START, ALICE_VOLUME_END);
        assert_eq!(flash.sample(now + Duration::from_millis(900)).unwrap().1, 1.0);
        assert!(flash.sample(now + Duration::from_millis(1500)).is_none());
        leds.set_firmware(false, true);
        assert!(!leds.inner.st.lock().unwrap().firmware_music);
        leds.flash_volume_step(5.0, 1);
        assert!(leds.inner.st.lock().unwrap().vol_flash.is_some());
    }

    /// Часы ведёт Алиса: анимация закрывает её цифры и возвращает их, даже если посреди неё начался разговор.
    #[cfg(unix)]
    #[test]
    fn mini2_shows_a_clip_and_returns_alice_digits() {
        let dir = std::env::temp_dir().join(format!("mini2-show-{}", crate::settings::rand_hex(6)));
        // На часах 11:11: горят b и c всех цифр и двоеточие.
        let names: Vec<String> = (1..=4).flat_map(|d| ["a", "b", "c", "g"].map(|s| format!("{s}{d}")))
            .chain(["plus1", "plus2", "minus", "degree"].map(String::from)).collect();
        let time = |seg: &str| if seg.starts_with(['b', 'c']) || seg.starts_with("plus") { 111 } else { 0 };
        let clock: Vec<Chan> = names.iter().map(|seg| {
            let folder = dir.join(format!("mini2:white:clock-{seg}"));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("brightness");
            std::fs::write(&path, time(seg).to_string()).unwrap();
            Chan { path, color: seg.clone(), color_idx: 3, max: 255, group: 0, last: -1, trig: String::new() }
        }).collect();
        let value = |seg: &str| read_int(&dir.join(format!("mini2:white:clock-{seg}/brightness")));
        let alice = || names.iter().all(|seg| value(seg) == time(seg));
        let mut st = state_with_clock(clock);
        st.auto_dim = false;

        let show = crate::led_mini2::Show::temperature(-1);
        st.start_show(show.clone());
        st.frame();
        assert_eq!((value("minus"), value("degree"), value("b4")), (111, 111, 111), "не ярче цифр Алисы");
        assert_eq!((value("b1"), value("plus1")), (0, 0), "время закрыто");
        // Посреди показа Алиса дорисовала новую минуту: следующий же кадр её закрывает.
        for seg in ["b1", "c1", "c2", "plus2"] {
            std::fs::write(dir.join(format!("mini2:white:clock-{seg}/brightness")), "111").unwrap();
        }
        st.frame();
        assert_eq!(["b1", "c1", "c2", "plus2"].map(value), [0; 4], "два рисунка сразу не горят");
        assert!(st.draw_show(Instant::now() + Duration::from_secs(7)).is_none());
        assert!(alice(), "цифры Алисы вернулись");

        // Разговор начался, пока на часах температура: запоминаем время, а не её.
        st.start_show(show.clone());
        st.frame();
        let inner = Inner { events: Default::default(), st: Mutex::new(st), wake: Condvar::new(), source: Box::new(crate::settings::default_led) };
        inner.set_inner(Mode::Listening, false);
        assert!(inner.st.lock().unwrap().midi.show.is_none());
        // В ответе — снова температура, и разговор кончился раньше неё.
        inner.st.lock().unwrap().start_show(show);
        inner.set_inner(Mode::Off, false);
        inner.st.lock().unwrap().frame();
        assert!(value("minus") > 0 && value("b1") == 0);
        inner.st.lock().unwrap().end_show();
        assert!(alice());

        // Ночью часы погашены — анимация их не зажигает.
        for seg in &names {
            std::fs::write(dir.join(format!("mini2:white:clock-{seg}/brightness")), "0").unwrap();
        }
        let mut st = inner.st.lock().unwrap();
        st.start_show(crate::led_mini2::Show::temperature(-1));
        st.frame();
        assert!(names.iter().all(|seg| value(seg) == 0));
        drop(st);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn mini2_face_knows_exactly_the_mini2_segments() {
        // Лицо на Мини 2 не должно зажигать то, чего у неё нет, и должно уметь всё, что есть.
        let names: Vec<String> = (1..=4).flat_map(|d| "abcdefg".chars().map(move |l| format!("{l}{d}")))
            .chain(["plus1", "plus2", "minus", "degree"].map(String::from)).collect();
        let known: std::collections::HashSet<usize> = names.iter().filter_map(|n| mini2_index(n)).collect();
        for i in 0..crate::led_midi::SEGMENTS.len() {
            assert_eq!(crate::led_face::mini2_has(i), known.contains(&i), "{}", crate::led_midi::SEGMENTS[i]);
        }
    }

    #[test]
    fn mini2_eyes_are_chosen_in_settings_and_step_aside_for_alarm() {
        use crate::led_face::Expression;
        let mut st = state_with_clock((1..=4).map(|i| mini2_segment(&format!("mini2:white:clock-g{i}"), &format!("g{i}"))).collect());
        st.mode = Mode::Listening;
        // по умолчанию — анимации прошивки, как было
        assert!(!crate::settings::default_led().mini2_eyes);
        assert_eq!(st.mini2_dialogue_face(), None);
        assert!(!st.can_show_mood());
        st.midi.mini2_eyes = true;
        for mode in [Mode::Listening, Mode::Thinking, Mode::Speaking, Mode::Error] {
            st.mode = mode;
            assert_eq!(st.mini2_dialogue_face(), Some(Expression::Mode(mode)));
        }
        st.mode = Mode::Alarm;
        assert_eq!(st.mini2_dialogue_face(), None, "будильник звенит штатно");
        st.mode = Mode::Speaking;
        assert!(st.can_show_mood());
        st.wave = true;
        assert!(st.mini2_dialogue_face().is_some() && !st.can_show_mood(), "у волны нет мимики");
        st.wave = false;
        st.muted = true;
        assert_eq!(st.mini2_dialogue_face(), None);
        // на Миди и других часах ничего не меняется
        let mut other = state_with_clock(vec![mini2_segment("aux:white:clock-a1", "a1")]);
        other.midi.mini2_eyes = true;
        other.mode = Mode::Listening;
        assert_eq!(other.mini2_dialogue_face(), None);
    }

    #[test]
    fn mini2_shows_eyes_on_request_even_when_the_talk_animation_is_off() {
        let mut st = state_with_clock((1..=4).map(|i| mini2_segment(&format!("mini2:white:clock-g{i}"), &format!("g{i}"))).collect());
        // «Анимация во время разговора» выключена, как по умолчанию: сама колонка глазки не рисует…
        assert!(!st.midi.mini2_eyes && !st.can_show_mood());
        // …но прямую просьбу «покажи глазки» выполняет.
        assert_eq!(st.eyes_on_request_refused(), None);
        st.wave = true;
        assert_eq!(st.eyes_on_request_refused(), None, "вид «волна» просьбе не мешает: у настроения есть лицо");
        st.wave = false;
        // Выключенный микрофон, будильник и ошибка важнее, и причина называется.
        st.muted = true;
        assert!(st.eyes_on_request_refused().is_some_and(|why| why.contains("микрофон")));
        st.muted = false;
        for mode in [Mode::Alarm, Mode::Error] {
            st.mode = mode;
            assert!(st.eyes_on_request_refused().is_some(), "{mode:?}");
        }
        st.mode = Mode::Listening;
        st.off = true;
        assert!(st.eyes_on_request_refused().is_some_and(|why| why.contains("выключена")));
        // На других часах такого показа нет.
        let other = state_with_clock(vec![mini2_segment("aux:white:clock-a1", "a1")]);
        assert!(other.eyes_on_request_refused().is_some());
    }

    /// Часы Мини 2 со всеми сегментами, на них Алиса показывает 11:11.
    #[cfg(unix)]
    fn mini2_alice_clock(dir: &Path) -> (Vec<Chan>, Vec<String>) {
        let names: Vec<String> = (1..=4).flat_map(|d| "abcdefg".chars().map(move |l| format!("{l}{d}")))
            .chain(["plus1", "plus2", "minus", "degree"].map(String::from)).collect();
        let clock = names.iter().map(|seg| {
            let folder = dir.join(format!("mini2:white:clock-{seg}"));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("brightness");
            std::fs::write(&path, mini2_alice_time(seg).to_string()).unwrap();
            Chan { path, color: seg.clone(), color_idx: 3, max: 255, group: 0, last: -1, trig: String::new() }
        }).collect();
        (clock, names)
    }

    #[cfg(unix)]
    fn mini2_alice_time(seg: &str) -> i64 {
        if seg.starts_with(['b', 'c']) || seg.starts_with("plus") { 111 } else { 0 }
    }

    /// Кадр подсветки так, будто между кадрами прошло 0,1 с: лицо успевает открыть глаза.
    #[cfg(unix)]
    fn mini2_face_step(st: &mut St) {
        let back = Duration::from_millis(100);
        st.midi.tick = Some(Instant::now() - back);
        if let Some((shown, at)) = st.midi.expression {
            st.midi.expression = Some((shown, at - back));
        }
        st.frame();
    }

    #[cfg(unix)]
    #[test]
    fn mini2_eyes_replace_alice_animation_while_talking_and_give_the_clock_back() {
        use crate::led_face::Expression;
        let dir = std::env::temp_dir().join(format!("mini2-eyes-{}", crate::settings::rand_hex(6)));
        let (clock, names) = mini2_alice_clock(&dir);
        let value = |seg: &str| read_int(&dir.join(format!("mini2:white:clock-{seg}/brightness")));
        let alice = || names.iter().all(|seg| value(seg) == mini2_alice_time(seg));
        let mut st = state_with_clock(clock);
        st.auto_dim = false;
        let inner = Inner {
            events: Default::default(),
            st: Mutex::new(st),
            wake: Condvar::new(),
            source: Box::new(|| LedSettings { mini2_eyes: true, eye_style: "big".into(), auto_brightness: false, ..crate::settings::default_led() }),
        };
        inner.set_inner(Mode::Listening, false);
        {
            let mut st = inner.st.lock().unwrap();
            assert!(st.midi.mini2_eyes && !st.midi.face.small);
            // лицо считается от начала состояния: отодвигаем его, чтобы шаги назад не начинали лицо заново
            st.since = Instant::now().checked_sub(Duration::from_secs(5)).unwrap_or(st.since);
            for _ in 0..8 {
                mini2_face_step(&mut st);
            }
            assert_eq!(st.midi.expression.map(|(e, _)| e), Some(Expression::Mode(Mode::Listening)));
            // большие глаза — «0» в крайних цифрах, середина тёмная: это лицо, а не время и не анимация прошивки
            for d in [1, 4] {
                assert!(["a", "d", "e"].iter().all(|l| value(&format!("{l}{d}")) > 0), "глаз в цифре {d}");
            }
            assert!(["a2", "b2", "c2", "a3", "b3", "c3", "plus1", "plus2", "minus"].iter().all(|seg| value(seg) == 0));
            // Алиса дописала минуту поверх лица — следующий кадр её стирает
            for seg in ["b2", "c3", "plus2"] {
                std::fs::write(dir.join(format!("mini2:white:clock-{seg}/brightness")), "111").unwrap();
            }
            mini2_face_step(&mut st);
            assert_eq!(["b2", "c3", "plus2"].map(value), [0; 3], "два рисунка сразу не горят");
        }
        inner.set_inner(Mode::Off, false);
        assert!(alice(), "после разговора на часах снова время Алисы");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn mini2_without_eyes_keeps_the_old_animation() {
        let dir = std::env::temp_dir().join(format!("mini2-no-eyes-{}", crate::settings::rand_hex(6)));
        let (clock, names) = mini2_alice_clock(&dir);
        let value = |seg: &str| read_int(&dir.join(format!("mini2:white:clock-{seg}/brightness")));
        let mut st = state_with_clock(clock);
        st.auto_dim = false;
        let inner = Inner {
            events: Default::default(),
            st: Mutex::new(st),
            wake: Condvar::new(),
            source: Box::new(|| LedSettings { auto_brightness: false, ..crate::settings::default_led() }),
        };
        inner.set_inner(Mode::Listening, false);
        {
            let mut st = inner.st.lock().unwrap();
            for _ in 0..4 {
                st.frame();
            }
            assert!(!st.midi.mini2_eyes);
            assert!(st.midi.expression.is_none(), "глазки не рисуются");
            assert!(!st.can_show_mood());
        }
        inner.set_inner(Mode::Off, false);
        assert!(names.iter().all(|seg| value(seg) == mini2_alice_time(seg)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn mini2_shows_a_mood_on_the_clock_and_returns_the_time() {
        use crate::led_face::{Expression, Mood};
        let dir = std::env::temp_dir().join(format!("mini2-mood-{}", crate::settings::rand_hex(6)));
        let (clock, names) = mini2_alice_clock(&dir);
        let value = |seg: &str| read_int(&dir.join(format!("mini2:white:clock-{seg}/brightness")));
        let mut st = state_with_clock(clock);
        st.auto_dim = false;
        st.midi.mini2_eyes = true;
        st.midi.face.small = false;
        let inner = Inner { events: Default::default(), st: Mutex::new(st), wake: Condvar::new(), source: Box::new(crate::settings::default_led) };
        assert!(inner.mood(Mood::Happy, Duration::from_secs(3)));
        let mut st = inner.st.lock().unwrap();
        assert!(st.mood.is_none(), "на Мини 2 настроение — показ на часах");
        assert_eq!(st.midi.show.as_ref().and_then(|s| s.expression()), Some(Expression::Mood(Mood::Happy)));
        for _ in 0..6 {
            mini2_face_step(&mut st);
        }
        // радость — глаза-арки «∩» в крайних цифрах, время Алисы закрыто и не ярче её цифр
        for d in [1, 4] {
            assert!(["a", "b", "f"].iter().all(|l| value(&format!("{l}{d}")) > 0), "арка в цифре {d}");
            assert!(["c", "d", "e", "g"].iter().all(|l| value(&format!("{l}{d}")) == 0), "арка в цифре {d}");
        }
        assert!(names.iter().all(|seg| value(seg) <= 111));
        assert_eq!((value("b2"), value("plus1")), (0, 0), "время закрыто");
        // показ закончился — часы Алисы вернулись
        assert!(st.draw_show(Instant::now() + Duration::from_secs(20)).is_none());
        assert!(names.iter().all(|seg| value(seg) == mini2_alice_time(seg)));
        drop(st);
        let _ = std::fs::remove_dir_all(dir);
    }

    // Мини 2 узнаётся по имени «mini2:white:…», а двоеточие в имени папки Windows не разрешает.
    #[cfg(unix)]
    #[test]
    fn clock_displays_show_playback_progress_unless_timer_is_active() {
        let dir = std::env::temp_dir().join(format!("mini2-progress-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let make_chan = |seg: &str| {
            let folder = dir.join(format!("mini2:white:clock-{seg}"));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("brightness");
            std::fs::write(&path, "0").unwrap();
            Chan { path, color: seg.into(), color_idx: 3, max: 255, group: 0, last: -1, trig: String::new() }
        };
        let mut st = state_with_clock(vec![
            make_chan("a1"), make_chan("b1"), make_chan("c1"), make_chan("d1"),
            make_chan("e1"), make_chan("f1"), make_chan("g1"),
            make_chan("plus1"), make_chan("plus2"),
        ]);
        let timer_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tf = timer_flag.clone();
        st.clock_fn = Some(Box::new(move || Some(ClockReading {
            hh: 23, mm: 45, brightness: 100, dot: None,
            timer: tf.load(std::sync::atomic::Ordering::Relaxed),
            preview: false, auto_ceiling: 100, timer_elapsed: None,
        })));
        let inner = Arc::new(Inner { events: Default::default(), st: Mutex::new(st), wake: Condvar::new(), source: Box::new(crate::settings::default_led) });
        let leds = Leds { inner };
        assert!(leds.clock_display_available());

        leds.configure(&LedSettings {
            music_display: crate::settings::MusicDisplayStyle::Remaining,
            ..crate::settings::default_led()
        });
        leds.set_music_progress(Some(crate::music::PlaybackProgress {
            pos: 10.0,
            dur: 70.0, // remaining = 01:00 -> digit 0 is '0' (a1 lit, g1 off)
            total_pos: Some(1200.0),
            total_dur: Some(7200.0),
            chapter: Some(2),
            chapters: Some(16),
            show_chapter: Some(true),
            ..Default::default()
        }));
        leds.inner.st.lock().unwrap().draw_clock_time();
        // При остатке 01:00 первая цифра '0': горит a1 и f1, не горит g1 (в отличие от часов 23:45 где '2' зажигает g1).
        assert!(read_int(&dir.join("mini2:white:clock-a1/brightness")) > 0);
        assert!(read_int(&dir.join("mini2:white:clock-f1/brightness")) > 0);
        assert_eq!(read_int(&dir.join("mini2:white:clock-g1/brightness")), 0);
        assert!(read_int(&dir.join("mini2:white:clock-plus1/brightness")) > 0);

        // Активный таймер главнее прогресса книги: снова видим 23:45 ('2' зажигает g1 и гасит f1).
        timer_flag.store(true, std::sync::atomic::Ordering::Relaxed);
        leds.inner.st.lock().unwrap().draw_clock_time();
        assert!(read_int(&dir.join("mini2:white:clock-g1/brightness")) > 0);
        assert_eq!(read_int(&dir.join("mini2:white:clock-f1/brightness")), 0);

        // Плагин может переопределить режим экрана, даже если общая настройка колонки — «Часы» (`Off`).
        timer_flag.store(false, std::sync::atomic::Ordering::Relaxed);
        leds.configure(&LedSettings {
            music_display: crate::settings::MusicDisplayStyle::Off,
            ..crate::settings::default_led()
        });
        leds.set_music_progress(Some(crate::music::PlaybackProgress {
            pos: 10.0,
            dur: 70.0,
            total_pos: Some(3600.0),
            total_dur: Some(7200.0), // total remaining = 01:00 -> первая цифра '0' (a1/f1 горят, g1 выключен)
            style_override: Some(crate::music::PluginDisplayMode::TotalRemaining),
            show_chapter: Some(true),
            ..Default::default()
        }));
        leds.inner.st.lock().unwrap().draw_clock_time();
        assert!(read_int(&dir.join("mini2:white:clock-a1/brightness")) > 0);
        assert!(read_int(&dir.join("mini2:white:clock-f1/brightness")) > 0);
        assert_eq!(read_int(&dir.join("mini2:white:clock-g1/brightness")), 0);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn jarvis_clock_leaves_the_display_to_alices_timer() {
        let dir = std::env::temp_dir().join(format!("alice-timer-{}", crate::settings::rand_hex(6)));
        let mut st = state_with_clock(vec![]);
        st.midi.display = Some(crate::led_midi::tests::file_display(&dir));
        let own_timer = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let own = own_timer.clone();
        st.clock_fn = Some(Box::new(move || Some(ClockReading {
            hh: 5, mm: 31, brightness: 100, dot: None, timer: own.load(std::sync::atomic::Ordering::Relaxed),
            preview: false, auto_ceiling: 100, timer_elapsed: None,
        })));
        let top = dir.join("a1");
        let draw = |st: &mut St| {
            std::fs::write(&top, "7").unwrap(); // сюда рисует Алиса
            if !st.render_display(None) { st.draw_clock_time(); }
            read_int(&top)
        };
        assert_eq!(draw(&mut st), 255);
        // Алиса ведёт отсчёт: Джарвис не пишет ни одного сегмента.
        st.midi.alice_timer = true;
        assert_eq!(draw(&mut st), 7);
        // Свой таймер Джарвиса и разговор по-прежнему видны.
        own_timer.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(draw(&mut st), 255);
        own_timer.store(false, std::sync::atomic::Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(draw(&mut st), 7);
        st.midi.alice_timer = false;
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(draw(&mut st), 255);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clock_note_waits_for_a_free_clock_and_then_runs_its_own_time() {
        let t0 = Instant::now();
        let mut note = ClockNote {
            text: crate::led_midi::TrackTitle::text("привет", t0).unwrap(),
            lasts: Duration::from_secs(5), shown: None, expires: t0 + NOTE_WAIT,
        };
        // Часы были заняты 20 с: показ ещё ждёт и потом идёт свои 5 с целиком.
        assert!(note.alive(t0 + Duration::from_secs(20)));
        assert!(note.frame(t0 + Duration::from_secs(20), 50).is_some());
        assert!(note.alive(t0 + Duration::from_secs(24)));
        assert!(note.frame(t0 + Duration::from_secs(25), 50).is_none());
        // Не дождался за 30 с — уже не нужен.
        let late = ClockNote { shown: None, expires: t0 + NOTE_WAIT, ..note };
        assert!(!late.alive(t0 + NOTE_WAIT));
    }

    #[test]
    fn midi_note_yields_to_volume_timer_dialogue_mute_and_alices_timer() {
        let dir = std::env::temp_dir().join(format!("note-midi-{}", crate::settings::rand_hex(6)));
        let mut st = state_with_clock(vec![]);
        st.midi.display = Some(crate::led_midi::tests::file_display(&dir));
        let timer = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let bright = Arc::new(std::sync::atomic::AtomicU8::new(100));
        let (own, level) = (timer.clone(), bright.clone());
        st.clock_fn = Some(Box::new(move || Some(ClockReading {
            hh: 5, mm: 31, brightness: level.load(std::sync::atomic::Ordering::Relaxed), dot: None,
            timer: own.load(std::sync::atomic::Ordering::Relaxed), preview: false, auto_ceiling: 100, timer_elapsed: None,
        })));
        assert_eq!(st.note_kind(), Some("segments"));
        assert!(st.set_note("8888", Duration::from_secs(5)));
        let waits = |st: &mut St| {
            if !st.render_display(None) { st.draw_clock_time(); }
            st.midi.note.as_ref().unwrap().shown.is_none()
        };
        st.vol_flash = Some(VolumeFlash::new(5.0, None, Instant::now()));
        assert!(waits(&mut st), "громкость");
        st.vol_flash = None;
        for mode in [Mode::Listening, Mode::Speaking, Mode::Alarm, Mode::Error] {
            st.mode = mode;
            assert!(waits(&mut st), "{mode:?}");
        }
        st.mode = Mode::Off;
        st.muted = true;
        assert!(waits(&mut st), "микрофон");
        st.muted = false;
        st.midi.alice_timer = true;
        assert!(waits(&mut st), "таймер Алисы");
        st.midi.alice_timer = false;
        timer.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(waits(&mut st), "свой таймер");
        timer.store(false, std::sync::atomic::Ordering::Relaxed);
        bright.store(0, std::sync::atomic::Ordering::Relaxed);
        assert!(waits(&mut st), "погашенные часы");
        bright.store(100, std::sync::atomic::Ordering::Relaxed);
        assert!(!waits(&mut st));
        // После плавного перехода горят все цифры «8888», которых нет в 5:31.
        std::thread::sleep(Duration::from_millis(450));
        st.render_display(None);
        assert!(read_int(&dir.join("e2")) > 0 && read_int(&dir.join("b2")) > 0 && read_int(&dir.join("g4")) > 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Мини 2: показ идёт разовой анимацией и уступает часы таймеру и разговору.
    #[cfg(unix)]
    #[test]
    fn mini2_note_gives_the_clock_back_to_timer_and_dialogue() {
        let dir = std::env::temp_dir().join(format!("mini2-note-{}", crate::settings::rand_hex(6)));
        let names: Vec<String> = (1..=4).flat_map(|d| "abcdefg".chars().map(move |s| format!("{s}{d}")))
            .chain(["plus1", "plus2", "minus", "degree"].map(String::from)).collect();
        let clock: Vec<Chan> = names.iter().map(|seg| {
            let folder = dir.join(format!("mini2:white:clock-{seg}"));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("brightness");
            std::fs::write(&path, "0").unwrap();
            Chan { path, color: seg.clone(), color_idx: 3, max: 255, group: 0, last: -1, trig: String::new() }
        }).collect();
        let mut st = state_with_clock(clock);
        let timer = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let own = timer.clone();
        st.clock_fn = Some(Box::new(move || Some(ClockReading {
            hh: 12, mm: 34, brightness: 100, dot: None, timer: own.load(std::sync::atomic::Ordering::Relaxed),
            preview: false, auto_ceiling: 100, timer_elapsed: None,
        })));
        let lit = |seg: &str| read_int(&dir.join(format!("mini2:white:clock-{seg}/brightness"))) > 0;
        assert!(st.mini2_display());
        assert!(st.set_note("8888", Duration::from_secs(5)));
        st.frame();
        assert!(st.midi.show.as_ref().is_some_and(|show| show.note()) && st.midi.note.is_none());
        // у «2» в 12:34 сегмента f нет, у «8» есть
        assert!(lit("f2"));
        timer.store(true, std::sync::atomic::Ordering::Relaxed);
        st.frame();
        assert!(st.midi.show.is_none() && !lit("f2"));
        timer.store(false, std::sync::atomic::Ordering::Relaxed);
        // В разговоре показ ждёт.
        st.mode = Mode::Listening;
        assert!(st.set_note("8888", Duration::from_secs(5)));
        st.frame();
        assert!(st.midi.show.is_none() && st.midi.note.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn segment_clock_shows_a_note_with_colon_and_returns_to_time() {
        let dir = std::env::temp_dir().join(format!("note-plum-{}", crate::settings::rand_hex(6)));
        let names: Vec<String> = (0..4).flat_map(|d| "abcdefg".chars().map(move |c| format!("{c}{d}")))
            .chain(["p3", "q3"].map(String::from)).collect();
        let clock = names.iter().map(|seg| {
            let folder = dir.join(format!("plum_white_clock_{seg}"));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("brightness");
            std::fs::write(&path, "0").unwrap();
            Chan { path, color: seg.clone(), color_idx: 3, max: 255, group: 0, last: -1, trig: String::new() }
        }).collect();
        let mut st = state_with_clock(clock);
        st.clock_one_based = false;
        st.clock_fn = Some(Box::new(|| Some(ClockReading {
            hh: 12, mm: 34, brightness: 100, dot: None, timer: false, preview: false, auto_ceiling: 100, timer_elapsed: None,
        })));
        let lit = |seg: &str| read_int(&dir.join(format!("plum_white_clock_{seg}/brightness"))) > 0;
        assert!(st.set_note("5:00", Duration::from_secs(5)));
        // В разговоре часы остаются за ним: на них время 12:34, «2» во втором разряде.
        st.mode = Mode::Listening;
        st.draw_clock_time();
        assert!(lit("b1") && !lit("c1"));
        // Свободно: пусто, «5», двоеточие, «00».
        st.mode = Mode::Off;
        st.draw_clock_time();
        assert!(!lit("a0") && !lit("g0") && lit("c1") && !lit("b1") && lit("p3") && lit("q3") && lit("a3"));
        st.midi.note.as_mut().unwrap().shown = Some(Instant::now() - Duration::from_secs(6));
        st.draw_clock_time();
        assert!(lit("b0") && lit("b1") && !lit("c1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn long_plugin_text_scrolls_on_every_clock() {
        let now = Instant::now();
        let text = "Глава первая";
        let state = PlaybackDisplayState {
            style: crate::music::PluginDisplayMode::default(),
            active: Some(PlaybackDisplay {
                progress: crate::music::PlaybackProgress { text: Some(text.into()), ..Default::default() },
                updated_at: now, cycle_start: now, scroll: crate::led_midi::TrackTitle::text(text, now),
            }),
            last_drawn: None,
        };
        assert!(state.scrolls());
        let style = state.effective_style();
        assert_ne!(state.view(style, now), state.view(style, now + Duration::from_secs(3)));
        assert_ne!(state.view(style, now + Duration::from_secs(3)), crate::led_midi::text_digits_mask(text).map(crate::led_midi::ClockView::Text));
    }

    /// Часы из файлов: сегменты a1..g4, как у Мини 3 и Лайт с часами.
    fn file_clock(name: &str) -> (PathBuf, Vec<Chan>) {
        let dir = std::env::temp_dir().join(format!("{name}-{}", crate::settings::rand_hex(6)));
        let clock = (1..=4).flat_map(|d| "abcdefg".chars().map(move |c| format!("{c}{d}"))).map(|seg| {
            let folder = dir.join(format!("clock-{seg}"));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("brightness");
            std::fs::write(&path, "0").unwrap();
            Chan { path, color: seg, color_idx: 3, max: 255, group: 0, last: -1, trig: String::new() }
        }).collect();
        (dir, clock)
    }

    fn firmware_shows(st: &St, hh: u8, mm: u8, value: i64) {
        let mask = clock_digits_mask(hh, mm);
        for c in &st.clock {
            let lit = clock_seg_lit(&c.color, true, &mask).unwrap();
            std::fs::write(&c.path, if lit { value } else { 0 }.to_string()).unwrap();
        }
    }

    fn shown(st: &St) -> Vec<i64> { st.clock.iter().map(|c| read_int(&c.path)).collect() }

    fn inner_of(st: St) -> Inner {
        Inner { events: Default::default(), st: Mutex::new(st), wake: Condvar::new(), source: Box::new(crate::settings::default_led) }
    }

    #[test]
    fn lamp_command_is_left_to_others_without_a_ring() {
        let (dir, clock) = file_clock("no-ring");
        let inner = inner_of(state_with_clock(clock));
        assert_eq!(inner.lamp_voice("включи ночник"), None);
        assert_eq!(inner.lamp_voice("выключи ночник"), None);
        let chans = ["red", "green", "blue"].iter().enumerate().map(|(i, color)| {
            let folder = dir.join(format!("pickle-{color}-ring0"));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("brightness");
            std::fs::write(&path, "0").unwrap();
            Chan { path, color: (*color).into(), color_idx: i, max: 255, group: 0, last: -1, trig: String::new() }
        }).collect::<Vec<_>>();
        {
            let mut st = inner.st.lock().unwrap();
            st.chans = chans;
            st.groups = 1;
        }
        assert_eq!(inner.lamp_voice("включи ночник").as_deref(), Some("Включил ночник."));
        assert_eq!(inner.lamp_voice("выключи ночник").as_deref(), Some("Выключил ночник."));
        assert_eq!(inner.lamp_voice("включи свет"), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Шесть цветных светодиодов, как у Мини 2 (без триггера) или у Лайт (кольцо ведёт ядро).
    fn six_leds(name: &str, trigger: &str) -> (PathBuf, Vec<Chan>) {
        let dir = std::env::temp_dir().join(format!("{name}-{}", crate::settings::rand_hex(6)));
        let chans = ["blue", "green", "red"].iter().flat_map(|color| (0..6).map(move |group| (*color, group))).map(|(color, group)| {
            let folder = dir.join(format!("{name}-{color}-ring{}", group + 1));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("brightness"), "0").unwrap();
            std::fs::write(folder.join("trigger"), trigger).unwrap();
            Chan { path: folder.join("brightness"), color: color.into(), color_idx: color_idx(color), max: 255, group, last: -1, trig: String::new() }
        }).collect();
        (dir, chans)
    }

    #[test]
    fn lava_lamp_works_on_plain_leds_and_gives_way_to_alice() {
        let (dir, chans) = six_leds("mini2", "[none] timer");
        let mut st = state_with_clock(vec![]);
        (st.chans, st.groups) = (chans, 6);
        let inner = inner_of(st);
        let lit = || {
            let st = inner.st.lock().unwrap();
            (0..6).filter(|g| st.chans.iter().any(|c| c.group == *g && read_int(&c.path) > 0)).count()
        };
        // «Ночник» и «свечу» здесь ищет умный дом.
        assert_eq!(inner.lamp_voice("включи ночник"), None);
        assert_eq!(inner.lamp_voice("выключи свечу"), None);
        assert!(!inner.set_lamp(Some(Lamp::Night)));
        assert_eq!(inner.lamp_voice("включи лава-лампу").as_deref(), Some("Включил лава-лампу."));
        inner.st.lock().unwrap().frame();
        assert_eq!(lit(), 6, "горят все светодиоды");
        // Заговорила Алиса: её кадр остаётся, наш остаток гаснет.
        let hers = {
            let mut st = inner.st.lock().unwrap();
            st.alice_active_until = Some(Instant::now() + Duration::from_secs(60));
            let hers = st.chans[0].path.clone();
            std::fs::write(&hers, "201").unwrap();
            st.frame();
            hers
        };
        assert_eq!((lit(), read_int(&hers)), (1, 201));
        std::fs::write(&hers, "0").unwrap();
        // Договорила — лампа горит дальше.
        {
            let mut st = inner.st.lock().unwrap();
            st.alice_active_until = None;
            st.frame();
        }
        assert_eq!(lit(), 6);
        // Она ещё отвечает, хотя разговор уже разобран: ждём, пока кольцо не освободится. Громкость ожидание не сокращает.
        let lend = |time: Option<u64>| {
            let mut st = inner.st.lock().unwrap();
            st.lamp.as_mut().unwrap().lend(time.map(Duration::from_secs), Instant::now());
            st.frame();
        };
        lend(Some(600));
        assert_eq!(lit(), 0);
        lend(Some(0));
        assert_eq!(lit(), 0);
        lend(None);
        assert_eq!(lit(), 6);
        // Микрофон выключили, и красный свет рисует прошивка. Лампу гасят из панели — он остаётся.
        {
            let mut st = inner.st.lock().unwrap();
            (st.muted, st.firmware) = (true, true);
            st.frame();
        }
        assert_eq!(lit(), 0);
        std::fs::write(&hers, "255").unwrap();
        assert!(inner.set_lamp(None));
        inner.st.lock().unwrap().frame();
        assert_eq!(read_int(&hers), 255);
        assert!(inner.set_lamp(Some(Lamp::Lava)));
        {
            let mut st = inner.st.lock().unwrap();
            st.muted = false;
            st.frame();
        }
        assert_eq!(inner.lamp_voice("выключи лава-лампу").as_deref(), Some("Выключил лава-лампу."));
        assert_eq!(lit(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lava_lamp_returns_the_ring_to_the_kernel() {
        let (dir, chans) = six_leds("micro", "none [led_ring_fb] timer");
        let trigger = chans[0].path.with_file_name("trigger");
        let mut st = state_with_clock(vec![]);
        (st.chans, st.groups) = (chans, 6);
        let inner = inner_of(st);
        let state = || std::fs::read_to_string(&trigger).unwrap();
        assert!(inner.set_lamp(Some(Lamp::Lava)));
        inner.st.lock().unwrap().frame();
        assert_eq!(state(), "none");
        // Алиса рисует через ядро: на время её ответа триггер возвращаем, потом забираем снова.
        let brightness = trigger.with_file_name("brightness");
        {
            let mut st = inner.st.lock().unwrap();
            st.alice_active_until = Some(Instant::now() + Duration::from_secs(60));
            st.frame();
            assert_eq!(state(), "led_ring_fb");
            std::fs::write(&trigger, "none [led_ring_fb] timer").unwrap();
            // Пока кольцо у ядра, мы туда не пишем: ноль под триггером снял бы его насовсем.
            std::fs::write(&brightness, "177").unwrap();
            st.frame();
            st.finish_idle_overlay();
        }
        assert_eq!((state().as_str(), read_int(&brightness)), ("none [led_ring_fb] timer", 177));
        {
            let mut st = inner.st.lock().unwrap();
            st.alice_active_until = None;
            st.frame();
        }
        assert_eq!(state(), "none");
        assert!(inner.set_lamp(None));
        assert_eq!(state(), "led_ring_fb");
        assert!(inner.st.lock().unwrap().chans.iter().all(|c| read_int(&c.path) == 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn firmware_clock_shows_the_current_minute_after_a_dialogue() {
        let (dir, clock) = file_clock("minute");
        let minute = Arc::new(std::sync::atomic::AtomicU64::new(51));
        let mut st = state_with_clock(clock);
        let m = minute.clone();
        st.midi.wall_fn = Some(Box::new(move || (22, m.load(std::sync::atomic::Ordering::Relaxed) as u8)));
        firmware_shows(&st, 22, 51, 13);
        let inner = inner_of(st);
        inner.set_inner(Mode::Listening, false);
        inner.set_inner(Mode::Speaking, false);
        minute.store(52, std::sync::atomic::Ordering::Relaxed);
        inner.set_inner(Mode::Off, false);
        let after = shown(&inner.st.lock().unwrap());
        firmware_shows(&inner.st.lock().unwrap(), 22, 52, 13);
        assert_eq!(after, shown(&inner.st.lock().unwrap()));

        // Утро без нуля перед часом.
        let minute2 = minute.clone();
        inner.st.lock().unwrap().midi.wall_fn = Some(Box::new(move || (9, minute2.load(std::sync::atomic::Ordering::Relaxed) as u8)));
        let blank_zero = |mm: u8| {
            let st = inner.st.lock().unwrap();
            firmware_shows(&st, 9, mm, 13);
            for c in st.clock.iter().filter(|c| c.color.ends_with('1')) { std::fs::write(&c.path, "0").unwrap(); }
        };
        blank_zero(52);
        inner.set_inner(Mode::Listening, false);
        minute.store(54, std::sync::atomic::Ordering::Relaxed);
        inner.set_inner(Mode::Off, false);
        let after = shown(&inner.st.lock().unwrap());
        blank_zero(54);
        assert_eq!(after, shown(&inner.st.lock().unwrap()));

        // На часах было не время (таймер Алисы): возвращаем как было.
        firmware_shows(&inner.st.lock().unwrap(), 4, 59, 13);
        let timer = shown(&inner.st.lock().unwrap());
        inner.set_inner(Mode::Listening, false);
        minute.store(53, std::sync::atomic::Ordering::Relaxed);
        inner.set_inner(Mode::Off, false);
        assert_eq!(shown(&inner.st.lock().unwrap()), timer);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn frames_go_faster_while_the_firmware_writes_a_new_minute() {
        let usual = Duration::from_millis(40);
        let at = |ms: u64| digits_wait(usual, Duration::from_millis(60_000 * 7 + ms));
        for ms in [880, 910] {
            assert!(at(ms) <= Duration::from_millis(5), "{ms} мс: цифры видно целый кадр");
        }
        for ms in [0, 300, 1_500, 30_000, 59_990] {
            assert_eq!(at(ms), usual, "{ms} мс: лишняя работа");
        }
        assert_eq!(digits_wait(Duration::from_millis(2), Duration::from_millis(900)), Duration::from_millis(2));
    }

    #[test]
    fn firmware_digits_do_not_stay_over_the_speech_animation() {
        assert!(minute_edge(Duration::from_millis(60_000 * 7 + 300)));
        assert!(minute_edge(Duration::from_millis(60_000 * 7 - 50)));
        assert!(!minute_edge(Duration::from_millis(60_000 * 7 + 30_000)));
        let (dir, clock) = file_clock("overlay");
        let mut st = state_with_clock(clock);
        st.mode = Mode::Speaking;
        st.frames = 100;
        st.draw_clock_mode(0.5, true);
        firmware_shows(&st, 22, 52, 13);
        st.draw_clock_mode(0.53, true);
        let digits = st.clock.iter().filter(|c| !c.color.starts_with('g')).map(|c| read_int(&c.path)).sum::<i64>();
        assert_eq!(digits, 0, "цифры прошивки остались поверх анимации");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn speech_bars_move_while_queued_audio_still_plays() {
        let (dir, clock) = file_clock("bars");
        let mut st = state_with_clock(clock);
        st.mode = Mode::Speaking;
        st.palette.speaking = [1.0; 4];
        // Куски голоса закончились 5 с назад, в очереди плеера звук ещё есть.
        st.lvl_at = Instant::now() - Duration::from_secs(5);
        let mut seen = std::collections::HashSet::new();
        for i in 0..20 {
            st.draw_clock_mode(i as f64 * 0.05, true);
            seen.insert(shown(&st));
        }
        assert!(seen.len() > 5, "полоски замерли: {} разных кадров", seen.len());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn switched_off_clock_leaves_the_display_to_another_program() {
        let (dir, clock) = file_clock("pulsar");
        let mut st = state_with_clock(clock);
        let bright = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let b = bright.clone();
        st.clock_fn = Some(Box::new(move || {
            let brightness = b.load(std::sync::atomic::Ordering::Relaxed) as u8;
            Some(ClockReading { hh: 9, mm: 5, brightness, dot: None, timer: false, preview: false, auto_ceiling: brightness, timer_elapsed: None })
        }));
        firmware_shows(&st, 12, 30, 100);
        st.draw_clock_time();
        assert!(shown(&st).iter().all(|v| *v == 0), "при выключении часы гаснут");
        st.midi.hidden_since.set(Some(Instant::now() - HIDDEN_CLOCK_RELEASE));
        firmware_shows(&st, 12, 31, 100);
        let theirs = shown(&st);
        for _ in 0..130 { st.draw_clock_time(); }
        assert_eq!(shown(&st), theirs, "выключенные часы Джарвиса затирают чужие");
        assert!(st.read_clock().is_none());
        bright.store(100, std::sync::atomic::Ordering::Relaxed);
        st.draw_clock_time();
        assert_ne!(shown(&st), theirs, "включённые часы снова видны");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn led_events_emit_mood_and_lamp() {
        let (dir, chans) = six_leds("events_lite", "[none] timer");
        let mut st = state_with_clock(vec![]);
        (st.chans, st.groups) = (chans, 6);
        let leds = Leds { inner: Arc::new(inner_of(st)) };
        let mood = crate::led_face::Mood::Happy;
        assert!(!leds.moods_available());
        assert!(!leds.mood(mood, Duration::from_secs(4)));

        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let weak = Arc::downgrade(&leds.inner);
        leds.set_event_sink(move |event| {
            assert!(weak.upgrade().unwrap().st.try_lock().is_ok());
            captured.lock().unwrap().push(event);
        }, || true);
        assert!(leds.moods_available());
        assert!(leds.mood(mood, Duration::from_secs(30)));
        assert!(leds.inner.st.lock().unwrap().mood.is_none());
        assert!(leds.set_lamp(Some(Lamp::Lava)));
        assert!(leds.set_lamp(Some(Lamp::Lava)));
        assert!(leds.set_lamp(None));
        assert!(leds.set_lamp(None));
        leds.inner.st.lock().unwrap().off = true;
        assert!(!leds.moods_available());
        assert!(!leds.mood(mood, Duration::from_secs(4)));
        assert_eq!(*events.lock().unwrap(), vec![
            serde_json::json!({"type":"led.mood","mood":"happy","duration_s":15.0,"local":false}),
            serde_json::json!({"type":"led.lamp","lamp":"lava","on":true}),
            serde_json::json!({"type":"led.lamp","lamp":null,"on":false}),
        ]);
        drop(leds);
        let _ = std::fs::remove_dir_all(dir);
    }
}
