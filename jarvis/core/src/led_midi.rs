use crate::led::rgb_pwm;
use crate::music::PluginDisplayMode;
use crate::music_meter::{BANDS, Sound};
use crate::settings::{AliceSpectrum, MusicLedMode};
use serde::Deserialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

pub const FPS: u32 = 30;
pub const MAX_FRAMES: usize = 900;
pub const SEGMENTS: [&str; 45] = [
    "a1", "b1", "c1", "d1", "e1", "f1", "g1",
    "a2", "b2", "c2", "d2", "e2", "f2", "g2",
    "a3", "b3", "c3", "d3", "e3", "f3", "g3",
    "a4", "b4", "c4", "d4", "e4", "f4", "g4",
    "h1", "h2", "l1", "l2", "m1", "m2", "p1", "p2", "p3", "p4", "p5",
    "q1", "q2", "q3", "q4", "q5", "deg",
];
pub type Frame = [u8; SEGMENTS.len()];
pub type Rgb = [f64; 3];

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct MusicLook {
    pub colors: [Rgb; 3],
    /// Сколько цветов обложки участвует (1..3); 0 — свой цвет без изменений.
    pub count: usize,
    pub brightness: i64,
    /// Подсветка кольца и логотипа во время музыки (отдельно от дисплея).
    pub ring_enabled: bool,
    pub mode: MusicLedMode,
    pub display: PluginDisplayMode,
    /// Режим «Как у Алисы»: пресет её анимации спектра вместо капель.
    pub alice_preset: AliceSpectrum,
    /// Чувствительность подсветки музыки 10..100.
    pub sensitivity: i64,
    /// Плавность подсветки музыки 0..100.
    pub smoothness: i64,
}

/// Ощущение музыки для кольца: чувствительность и плавность.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MusicFeel {
    /// 0.1..1.0: насколько сильно звук раскачивает подсветку.
    pub sensitivity: f64,
    /// 0.0..1.0: насколько мягко нарастает и затухает свет.
    pub smoothness: f64,
}

impl Default for MusicFeel {
    fn default() -> Self {
        Self { sensitivity: 1.0, smoothness: 0.0 }
    }
}

impl MusicFeel {
    pub fn from_settings(sensitivity: i64, smoothness: i64) -> Self {
        Self {
            sensitivity: sensitivity.clamp(10, 100) as f64 / 100.0,
            smoothness: smoothness.clamp(0, 100) as f64 / 100.0,
        }
    }
}

pub fn blend(a: Rgb, b: Rgb, amount: f64) -> Rgb {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * amount)
}

pub fn spectrum(hue: f64) -> Rgb {
    [5.0, 3.0, 1.0].map(|offset| {
        let x = (offset + 6.0 * hue).rem_euclid(6.0);
        1.0 - 0.98 * x.min(4.0 - x).clamp(0.0, 1.0)
    })
}

/// Чистый насыщенный цвет оттенка (градусы): без белого и без серого.
pub fn vivid(hue: f64) -> Rgb {
    spectrum(hue.rem_euclid(360.0) / 360.0).map(|v| if v < 0.03 { 0.0 } else { v })
}

/// Оттенок цвета в градусах; None — цвет почти серый/белый/чёрный и для света не годится.
pub fn hue_of([r, g, b]: Rgb) -> Option<f64> {
    let high = r.max(g).max(b);
    let low = r.min(g).min(b);
    let chroma = high - low;
    if high < 0.08 || chroma / high < 0.22 {
        return None;
    }
    let h = if high == r {
        ((g - b) / chroma).rem_euclid(6.0)
    } else if high == g {
        (b - r) / chroma + 2.0
    } else {
        (r - g) / chroma + 4.0
    };
    Some(h * 60.0)
}

/// Расстояние между оттенками по кругу, 0..180.
#[cfg(test)]
pub fn hue_gap(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

/// Движение цветовой волны в режимах RGB и «Градиент».
#[derive(Default)]
pub struct Rhythm {
    /// Поворот радуги, доля круга.
    pub phase: f64,
}

impl Rhythm {
    /// Скорость зависит от громкости и ударов баса.
    pub fn advance(&mut self, sound: &Sound) {
        self.phase += sound.dt * (1.1 * sound.kick.powi(2) + 0.41 * sound.loud);
        self.phase = self.phase.rem_euclid(1.0);
    }
}

/// Основной тон задаёт частота. Даже при полном обороте волны бас остаётся
/// тёплым, середина зелёной, а высокие частоты синими и фиолетовыми.
pub fn frequency_color(pos: f64, phase: f64, around: f64) -> Rgb {
    let wave = ((around - phase) * std::f64::consts::TAU).sin();
    vivid(265.0 * pos + 15.0 * wave)
}

impl MusicLook {
    /// В обычных режимах обложки используем только исходные оттенки.
    pub fn cover_color(&self, pos: f64) -> Rgb {
        let band = (pos * 3.0) as usize;
        self.colors[band.min(self.count.clamp(1, 3) - 1)]
    }
}

/// Одна волна на всё кольцо. Сохраняем насыщенность обложки, меняем тон
/// максимум на 8° в каждую сторону. Монохромная обложка остаётся монохромной.
pub fn gradient(base: Rgb, phase: f64, around: f64, pos: f64) -> Rgb {
    let wave = ((around - phase) * std::f64::consts::TAU).sin();
    let Some(hue) = hue_of(base) else { return scale(base, 0.86 + 0.14 * wave) };
    let hue = hue + 6.0 * wave + 4.0 * (pos - 0.5);
    let low = base.into_iter().fold(1.0, f64::min);
    let high = base.into_iter().fold(0.0, f64::max);
    [5.0, 3.0, 1.0].map(|offset| {
        let x = (offset + hue / 60.0).rem_euclid(6.0);
        high - (high - low) * x.min(4.0 - x).clamp(0.0, 1.0)
    })
}

fn scale(c: Rgb, k: f64) -> Rgb {
    c.map(|v| (v * k).clamp(0.0, 1.0))
}

pub const RING: usize = 24;
pub const LOGO: usize = 6;

fn band_position(band: usize) -> f64 {
    (band as f64 + 0.5) / BANDS as f64
}

/// Плавный порог: ниже `from` — полная темнота, выше — мягко до 1.
fn gate(v: f64, from: f64) -> f64 {
    ((v - from) / (1.0 - from)).clamp(0.0, 1.0)
}

/// Состояние капель на кольце между кадрами.
pub struct Lights {
    drops: [(f64, f64); RING],
    previous: [f64; BANDS],
    refractory: [f64; 3],
    since_beat: f64,
    period: f64,
    cursor: usize,
    /// Сглаженная яркость пикселей для настройки «Плавность».
    glow: [f64; RING],
}

impl Default for Lights {
    fn default() -> Self {
        Self {
            drops: [(0.0, 0.0); RING], previous: [0.0; BANDS], refractory: [0.0; 3],
            since_beat: 2.0, period: 0.5, cursor: 0, glow: [0.0; RING],
        }
    }
}

impl Lights {
    fn accent(&mut self, i: usize, level: f64, pos: f64) {
        let drop = &mut self.drops[i % RING];
        if level >= drop.0 {
            *drop = (level, pos);
        }
    }

    /// Длинные ноты держат мягкий свет, новые атаки рисуют отдельные капли.
    /// Линейная яркость каналов 0..1 (гамма и общая яркость — при записи).
    /// `color(pos, around)`: pos — место на шкале частот (0 бас, 1 верха), around — доля круга 0..1.
    pub fn ring(&mut self, sound: &Sound, gradient: bool, color: &dyn Fn(f64, f64) -> Rgb) -> [Rgb; RING] {
        self.ring_with(sound, gradient, color, MusicFeel::default())
    }

    /// Кольцо с настройками чувствительности и плавности.
    pub fn ring_with(&mut self, sound: &Sound, gradient: bool, color: &dyn Fn(f64, f64) -> Rgb, feel: MusicFeel) -> [Rgb; RING] {
        let dt = sound.dt;
        let sens = feel.sensitivity.clamp(0.05, 1.0);
        let soft = feel.smoothness.clamp(0.0, 1.0);
        // Чувствительность: ниже — слабее отклик на слабые и средние звуки, сильные удары остаются заметными.
        let gain = 0.5 + 0.5 * sens;
        let floor = 0.04 + 0.16 * (1.0 - sens);
        let bands: [f64; BANDS] = std::array::from_fn(|b| (sound.bands[b] * gain).clamp(0.0, 1.0));
        let kick = (sound.kick * gain).clamp(0.0, 1.0);
        let loud = (sound.loud * gain).clamp(0.0, 1.0);
        self.since_beat += dt;
        if sound.beat {
            if (0.18..=1.2).contains(&self.since_beat) {
                self.period += 0.35 * (self.since_beat - self.period);
            }
            self.since_beat = 0.0;
        } else if self.since_beat > 1.5 {
            self.period = 0.5;
        }
        // Плавность растягивает затухание капель и делает вспышки мягче.
        let tail = (0.47 * self.period).clamp(0.12, 0.34) * (1.0 + 1.1 * soft);
        let fade = [1.0, 0.78, 0.52].map(|k| (-dt / (tail * k)).exp());
        for (light, pos) in &mut self.drops {
            if sound.beat && *pos == 0.0 { *pos = band_position(0); }
            *light *= fade[((*pos * 3.0) as usize).min(2)];
        }
        let quiet = 1.0 - 0.25 * soft;
        // Ловим рост конкретной полосы. Ограничиваем повтор одной атаки,
        // чтобы растянутая нота не создавала серию случайных вспышек.
        for group in 0..3 {
            self.refractory[group] -= dt;
            let mut rise = 0.0;
            let mut band = 0;
            for b in group * 4..group * 4 + 4 {
                let delta = bands[b] - self.previous[b];
                if delta > rise {
                    rise = delta;
                    band = b;
                }
            }
            let threshold = 0.085 * (1.0 + 1.5 * (1.0 - sens)) * (1.0 + 0.4 * soft);
            if rise > threshold && self.refractory[group] <= 0.0 && !(group == 0 && sound.beat) {
                let level = ((0.34 + 0.45 * bands[band] + 0.85 * rise) * quiet).min(1.0);
                let at = self.cursor + 2 * band;
                self.accent(at, level, band_position(band));
                self.accent(at + 1, level * 0.58, band_position(band));
                self.refractory[group] = [0.12, 0.085, 0.055][group] * (1.0 + 1.2 * soft);
                self.cursor = (self.cursor + 5) % RING;
            }
        }
        self.previous = bands;
        if sound.beat {
            self.cursor = (self.cursor + 5) % RING;
            let hit = (kick.max(0.76 * gain) * quiet).min(1.0);
            let side = (kick * 0.66 * quiet).min(1.0);
            for i in [self.cursor, (self.cursor + RING / 2) % RING] {
                // Только у центров басового удара pos == 0.
                self.drops[i] = (hit, 0.0);
                self.accent(i + 1, side, band_position(0));
                self.accent(i + RING - 1, side, band_position(0));
            }
            self.refractory[0] = 0.12 * (1.0 + 1.2 * soft);
        }
        std::array::from_fn(|i| {
            let (mut light, mut pos) = self.drops[i];
            if i % 2 == 0 {
                let b = i / 2;
                let sustained = bands[b] * (0.34 + 0.44 * loud);
                if sustained > light {
                    (light, pos) = (sustained, band_position(b));
                }
            }
            // Плавность: пиксель разгорается и гаснет не мгновенно, а с постоянной времени.
            if soft > 0.0 {
                let sdt = dt.clamp(0.0, 0.1);
                let tau = if light > self.glow[i] { 0.25 * soft } else { 0.14 * soft };
                self.glow[i] += (light - self.glow[i]) * (1.0 - (-sdt / tau).exp());
                light = self.glow[i];
            } else {
                self.glow[i] = light;
            }
            let rgb = color(pos, i as f64 / RING as f64);
            let rgb = if gradient && pos == 0.0 && light > 0.45 {
                blend(rgb, [1.0; 3], gate(kick.min(light), 0.48))
            } else { rgb };
            scale(rgb, gate(light, floor))
        })
    }

    /// Кнопка Алисы сверху — только бас: вспыхивает на удар бочки и гаснет.
    pub fn logo(&self, sound: &Sound, color: &dyn Fn(f64, f64) -> Rgb) -> [Rgb; LOGO] {
        self.logo_with(sound, color, MusicFeel::default())
    }

    pub fn logo_with(&self, sound: &Sound, color: &dyn Fn(f64, f64) -> Rgb, feel: MusicFeel) -> [Rgb; LOGO] {
        let sens = feel.sensitivity.clamp(0.05, 1.0);
        let quiet = 1.0 - 0.25 * feel.smoothness.clamp(0.0, 1.0);
        let kick = (sound.kick * (0.5 + 0.5 * sens) * quiet).clamp(0.0, 1.0);
        std::array::from_fn(|i| scale(color(0.0, i as f64 / LOGO as f64), kick.powf(0.9)))
    }
}

/// Расстояние между точками кольца по кругу.
pub fn ring_gap(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(RING as f64);
    d.min(RING as f64 - d)
}

pub struct Strip<const PIXELS: usize> {
    file: File,
    channels: [usize; 3],
    physical_pixels: usize,
    /// Джарвис что-то записал во фреймбуфер — при возврате системе его надо погасить.
    dirty: bool,
    /// Приглушение по освещённости комнаты (1 — как есть).
    dim: f64,
    /// Что сейчас горит (линейно, уже с яркостью) — от этого начинается плавный переход.
    shown: [Rgb; PIXELS],
    from: Option<([Rgb; PIXELS], std::time::Instant)>,
    /// Последний записанный нами кадр: по нему видно, успела ли прошивка нарисовать своё.
    sent: Vec<u8>,
}

/// Переход между картинками кольца (громкость, настроение, состояние, музыка) — секунд.
pub const RING_FADE: f64 = 0.45;

impl<const PIXELS: usize> Strip<PIXELS> {
    pub fn discover(device: &str, name: &str) -> Option<Self> {
        if !matches!(crate::hardware::station_model().id, "midi" | "mini3pro" | "station3") {
            return None;
        }
        let sys = Path::new("/sys/class/graphics").join(device);
        let physical_pixels = if PIXELS == RING && name == "ring" && device == "fb1" && crate::hardware::station_model().id == "mini3pro" {
            16
        } else {
            PIXELS
        };
        for (attr, expected) in [("name", name.to_owned()), ("virtual_size", format!("{physical_pixels},1")), ("stride", (physical_pixels * 3).to_string())] {
            if fs::read_to_string(sys.join(attr)).ok()?.trim() != expected {
                return None;
            }
        }
        let file = OpenOptions::new().read(true).write(true).open(Path::new("/dev").join(device)).ok()?;
        let channels = framebuffer_channels(&file, physical_pixels as u32)?;
        Some(Self { file, channels, physical_pixels, dirty: false, dim: 1.0, shown: [[0.0; 3]; PIXELS], from: None, sent: Vec::new() })
    }

    #[cfg(test)]
    pub(crate) fn for_test(path: &Path) -> Self {
        let file = OpenOptions::new().read(true).write(true).open(path).unwrap();
        Self { file, channels: [0, 1, 2], physical_pixels: PIXELS, dirty: false, dim: 1.0, shown: [[0.0; 3]; PIXELS], from: None, sent: Vec::new() }
    }

    /// Что сейчас горит: линейные цвета 0..1 после яркости и перехода.
    pub fn shown(&self) -> &[Rgb; PIXELS] {
        &self.shown
    }

    /// Записать кадр: линейные цвета 0..1, общая яркость 0..1, гамма как у остальной подсветки.
    pub fn paint(&mut self, pixels: &[Rgb; PIXELS], brightness: f64) {
        self.dirty = true;
        let k = brightness * self.dim;
        let mut want: [Rgb; PIXELS] = std::array::from_fn(|i| pixels[i].map(|c| (c * k).clamp(0.0, 1.0)));
        if let Some((from, at)) = self.from {
            let x = (at.elapsed().as_secs_f64() / RING_FADE).clamp(0.0, 1.0);
            if x >= 1.0 {
                self.from = None;
            } else {
                let s = x * x * (3.0 - 2.0 * x);
                want = std::array::from_fn(|i| std::array::from_fn(|c| from[i][c] * (1.0 - s) + want[i][c] * s));
            }
        }
        self.shown = want;
        let mut frame = [[0; 3]; PIXELS];
        // Keep the logical animation canvas, sampling it around Pickle's shorter ring.
        for (i, pixel) in frame[..self.physical_pixels].iter_mut().enumerate() {
            let pos = i * PIXELS;
            let source = pos / self.physical_pixels;
            let rem = pos % self.physical_pixels;
            let rgb = if rem == 0 {
                want[source]
            } else {
                // A 24 -> 16 conversion lands halfway between samples on odd LEDs.
                let t = rem as f64 / self.physical_pixels as f64;
                std::array::from_fn(|c| want[source][c] * (1.0 - t) + want[(source + 1) % PIXELS][c] * t)
            };
            for (color, index) in rgb_pwm(rgb).into_iter().zip(self.channels) {
                pixel[index] = color;
            }
        }
        let frame = frame[..self.physical_pixels].as_flattened();
        self.sent.clear();
        self.sent.extend_from_slice(frame);
        self.write_frame(frame);
    }

    /// Следующие кадры плавно перетекают из того, что горит сейчас.
    pub fn crossfade(&mut self) {
        self.from = Some((self.shown, std::time::Instant::now()));
    }

    /// Следующий кадр — сразу, без перехода (громкость загорается резко).
    pub fn cut(&mut self) {
        self.from = None;
    }

    /// Приглушить всё, что рисуется дальше (освещённость комнаты), 0..1.
    pub fn set_dim(&mut self, k: f64) {
        self.dim = k.clamp(0.0, 1.0);
    }

    /// Переход ещё идёт: держится, пока последний кадр перехода не дорисован целиком —
    /// иначе кольцо могло остаться гореть полупрозрачным кадром.
    pub fn fading(&self) -> bool {
        self.from.is_some()
    }

    /// Горит ли сейчас хоть что-то.
    pub fn lit(&self) -> bool {
        self.shown.iter().flatten().any(|&v| v > 0.004)
    }

    fn write_frame(&mut self, frame: &[u8]) {
        let _ = self.file.rewind().and_then(|_| self.file.write_all(frame));
    }

    /// Вернуть кольцо системе — тёмным. Раньше сюда записывался «сохранённый» кадр, но если
    /// в момент сохранения горел свет (перезапуск Джарвиса посреди музыки), кольцо так и
    /// оставалось гореть.
    pub fn restore(&mut self) {
        if self.dirty || self.shown.iter().flatten().any(|&v| v > 0.0) {
            self.write_frame(&vec![0; self.physical_pixels * 3]);
        }
        self.dirty = false;
        self.shown = [[0.0; 3]; PIXELS];
        self.from = None;
    }

    /// Отдаём полосу обратно прошивке. Анимацию Алисы не трогаем, но свой кадр гасим:
    /// в покое она ничего не рисует, и кольцо так и оставалось гореть цветом Джарвиса.
    pub fn yield_to_system(&mut self) {
        if self.dirty {
            let mut now = vec![0; self.sent.len()];
            if self.file.rewind().and_then(|_| self.file.read_exact(&mut now)).is_ok() && now == self.sent {
                self.write_frame(&vec![0; self.physical_pixels * 3]);
            }
        }
        self.dirty = false;
        self.shown = [[0.0; 3]; PIXELS];
        self.from = None;
    }

    /// Погасить то, что могло остаться во фреймбуфере от прошлого запуска.
    pub fn clear(&mut self) {
        self.write_frame(&vec![0; self.physical_pixels * 3]);
        self.shown = [[0.0; 3]; PIXELS];
        self.from = None;
        self.dirty = false;
    }
}

const DIGIT_COLUMNS: [(usize, usize); 4] = [(0, 0), (1, 1), (4, 2), (5, 3)];
/// Средние полоски между цифрами: (столбик, [нижняя, средняя, верхняя]).
const CENTRE_COLUMNS: [(usize, [usize; 3]); 2] = [(2, [30, 32, 28]), (3, [31, 33, 29])];
/// Горизонтальные полоски цифры: нижняя d, средняя g, верхняя a.
const DIGIT_ROWS: [usize; 3] = [3, 6, 0];
const DEGREE: usize = 44;

/// Эквалайзер на дисплее Миди (яркость сегментов 0..100). Только горизонтальные полоски:
/// шесть столбиков по три полоски — четыре цифры и две средние, бас слева, верха справа.
/// Столбик взлетает сразу, а падает с ускорением, как под тяжестью; «шапка» пика висит
/// и потом тоже падает. Точка справа сверху (градус) — только на удар баса.
#[derive(Default)]
pub struct Equalizer {
    height: [f64; 6],
    speed: [f64; 6],
    peak: [f64; 6],
    peak_speed: [f64; 6],
    hold: [f64; 6],
    /// Сколько секунд все столбики хотят быть в нуле (пауза, тишина между треками).
    idle: f64,
}

/// Ускорение падения столбика и шапки, шкала/с².
const GRAVITY: f64 = 4.5;
const PEAK_GRAVITY: f64 = 2.2;

impl Equalizer {
    pub fn frame(&mut self, style: PluginDisplayMode, sound: &Sound) -> Frame {
        let mut frame = [0u8; SEGMENTS.len()];
        if style != PluginDisplayMode::Bars {
            return frame;
        }
        let dt = sound.dt.clamp(0.001, 0.1);
        if sound.bands.iter().all(|&b| b < 0.02) {
            self.idle += dt;
        } else {
            self.idle = 0.0;
        }
        for k in 0..6 {
            let (a, b) = (sound.bands[2 * k], sound.bands[2 * k + 1]);
            // Все столбики равноправны: бас не подкачиваем ударом (для него есть точка-градус),
            // каждая полоса уже меряется своим средним, поэтому верха играют наравне с басом.
            let target = 0.6 * a.max(b) + 0.2 * (a + b);
            if target >= self.height[k] {
                self.height[k] += (target - self.height[k]) * (1.0 - (-dt / 0.02).exp());
                self.speed[k] = 0.0;
            } else {
                self.speed[k] = (self.speed[k] + GRAVITY * dt).min(3.0);
                self.height[k] = (self.height[k] - self.speed[k] * dt).max(target);
            }
            let h = self.height[k];
            if h >= self.peak[k] {
                self.peak[k] = h;
                self.peak_speed[k] = 0.0;
                self.hold[k] = 0.3;
            } else if self.hold[k] > 0.0 {
                self.hold[k] -= dt;
            } else {
                self.peak_speed[k] = (self.peak_speed[k] + PEAK_GRAVITY * dt).min(2.0);
                self.peak[k] = (self.peak[k] - self.peak_speed[k] * dt).max(h);
            }
        }
        let rows = 3.0;
        let levels = apart(self.height.map(|h| h * rows), rows);
        let columns = DIGIT_COLUMNS.map(|(k, d)| (k, DIGIT_ROWS.map(|row| d * 7 + row)))
            .into_iter().chain(CENTRE_COLUMNS);
        for (k, [low, middle, high]) in columns {
            let level = levels[k];
            let peak = self.peak[k] * 3.0;
            for (row, s) in [low, middle, high].into_iter().enumerate() {
                let mut v = soft(level - row as f64);
                // шапка висит над столбиком тусклой полоской и плавно сползает вниз
                let cap = 1.0 - (peak - row as f64 - 0.5).abs() * 1.6;
                if peak - level > 0.35 && cap > 0.0 && self.peak[k] > 0.1 {
                    v = v.max(0.3 * cap.min(1.0));
                }
                frame[s] = pct(v);
            }
        }
        frame[DEGREE] = pct(gate(sound.kick, 0.08));
        frame
    }
}

impl Equalizer {
    /// Ещё есть что показывать: столбики или шапки не упали до конца.
    pub fn active(&self) -> bool {
        self.height.iter().chain(&self.peak).any(|&v| v > 0.01)
    }

    /// Сколько секунд музыка молчит.
    pub fn quiet_for(&self) -> f64 {
        self.idle
    }
}

/// Положение сегмента по горизонтали, 0..100 (как в редакторе панели).
pub(crate) fn seg_x(i: usize) -> f64 {
    const DIGIT_X: [f64; 4] = [12.5, 30.0, 65.0, 82.5];
    const OFFSET: [f64; 7] = [0.0, 6.1, 6.1, 0.0, -6.1, -6.1, 0.0];
    const DOT_X: [f64; 5] = [12.5, 30.0, 47.5, 65.0, 82.5];
    match i {
        0..=27 => DIGIT_X[i / 7] + OFFSET[i % 7],
        28 | 30 | 32 => 41.3,
        29 | 31 | 33 => 53.7,
        34..=38 => DOT_X[i - 34],
        39..=43 => DOT_X[i - 39],
        _ => 94.2,
    }
}

pub(crate) const DIGIT_SHAPES: [&str; 10] = ["abcdef", "bc", "abdeg", "abcdg", "bcfg", "acdfg", "acdefg", "abc", "abcdefg", "abcdfg"];

/// Приписки вроде «(Remastered 2011)» или «[Official Video]» только удлиняют бегущую
/// строку на четырёх знакоместах: убираем их, если без них что-то остаётся.
fn readable_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut depth = 0usize;
    for c in title.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().any(char::is_alphanumeric) { out } else { title.to_string() }
}

/// Начертание буквы на семисегментных знакоместах. Широкие буквы (М, Ш, Ы, Ю)
/// занимают два знакоместа: в одно они не читаются.
fn title_glyph(c: char) -> &'static [&'static str] {
    const DIGITS: [[&str; 1]; 10] = [["abcdef"], ["bc"], ["abdeg"], ["abcdg"], ["bcfg"], ["acdfg"], ["acdefg"], ["abc"], ["abcdefg"], ["abcdfg"]];
    match c {
        '0'..='9' => &DIGITS[c as usize - '0' as usize],
        'a' | 'а' => &["abcefg"], 'b' | 'в' => &["cdefg"], 'б' => &["acdefg"],
        'c' | 'с' => &["adef"], 'd' | 'д' => &["bcdeg"], 'e' | 'е' | 'ё' | 'э' => &["adefg"],
        'f' | 'ф' => &["aefg"], 'g' => &["acdef"], 'г' => &["aef"], 'h' | 'н' => &["bcefg"],
        'i' | 'і' => &["ef"], 'j' => &["bcde"], 'k' | 'к' | 'х' | 'x' => &["bcefg"],
        'l' => &["def"], 'л' | 'п' => &["abcef"], 'm' | 'м' => &["aef", "abc"],
        'n' => &["ceg"], 'o' | 'о' => &["abcdef"], 'p' | 'р' => &["abefg"],
        'q' | 'я' => &["abcfg"], 'r' => &["eg"], 's' => &["acdfg"], 't' | 'т' => &["defg"],
        'u' | 'и' | 'й' | 'ц' => &["bcdef"], 'v' => &["cde"], 'w' | 'ш' | 'щ' => &["cdef", "bcd"],
        'y' | 'у' | 'ч' => &["bcdfg"], 'z' => &["abdeg"], 'з' => &["abcdg"],
        'ж' => &["bcefg"], 'ю' => &["ef", "abcdef"], 'ы' => &["cdefg", "bc"], 'ь' | 'ъ' => &["cdefg"],
        '-' | '—' | '–' => &["g"], '\'' | '’' => &["b"], '°' => &["abfg"],
        _ => &[""],
    }
}

/// Четыре разряда. Для букв без точного начертания используем похожие
/// символы или транслитерацию. Пустое название оставляет на дисплее часы.
#[derive(Clone)]
pub struct TrackTitle {
    glyphs: Vec<&'static str>,
    start: Instant,
    /// Время вида «25:00»: горит двоеточие между вторым и третьим знакоместом.
    colon: bool,
}

impl TrackTitle {
    pub fn new(title: &str, start: Instant) -> Option<Self> {
        Self::text(&readable_title(title), start)
    }

    /// Свой текст как есть, без чистки скобок: короткий показ на часах.
    pub fn text(text: &str, start: Instant) -> Option<Self> {
        if let Some((h, m)) = text.trim().split_once(':')
            && (1..=2).contains(&h.len()) && m.len() == 2
            && h.chars().chain(m.chars()).all(|c| c.is_ascii_digit())
        {
            let mut time = Self::text(&format!("{h}{m}"), start)?;
            if h.len() == 1 { time.glyphs.insert(0, ""); }
            time.colon = true;
            return Some(time);
        }
        let mut glyphs = Vec::new();
        for c in text.trim().chars().take(96).flat_map(char::to_lowercase) {
            for &glyph in title_glyph(c) {
                if !glyph.is_empty() || glyphs.last().is_some_and(|s| *s != "") { glyphs.push(glyph); }
            }
        }
        if glyphs.last() == Some(&"") { glyphs.pop(); }
        (!glyphs.is_empty()).then_some(Self { glyphs, start, colon: false })
    }

    /// Не помещается в четыре знакоместа и бежит строкой.
    pub fn scrolls(&self) -> bool {
        self.glyphs.len() > 4
    }

    /// Строка бежит с начала с этого момента.
    pub fn restart(&mut self, start: Instant) {
        self.start = start;
    }

    /// Те же четыре знакоместа маской: для часов, которые рисуют цифры сами.
    pub fn mask(&self, now: Instant) -> [[bool; 7]; 4] {
        let frame = self.frame(now, 1);
        std::array::from_fn(|digit| std::array::from_fn(|i| frame[digit * 7 + i] > 0))
    }

    pub fn frame(&self, now: Instant, level: u8) -> Frame {
        let mut frame = [0; SEGMENTS.len()];
        // Строка как лента: название, три пустых знакоместа, снова название. Начало
        // держим ~1,3 с, чтобы его успели прочитать, дальше 450 мс на знакоместо.
        const GAP: usize = 3;
        const HOLD: usize = 3;
        let n = self.glyphs.len();
        let tape = n + GAP;
        let offset = if n <= 4 { 0 } else {
            let step = (now.saturating_duration_since(self.start).as_millis() / 450) as usize;
            (step % (tape + HOLD)).saturating_sub(HOLD)
        };
        for i in 0..4 {
            let Some(glyph) = self.glyphs.get((offset + i) % tape) else { continue };
            for b in glyph.bytes() { frame[7 * i + (b - b'a') as usize] = level; }
        }
        if self.colon && n <= 4 {
            frame[36] = level; // p3
            frame[41] = level; // q3
        }
        frame
    }
}

#[test]
fn track_title_drops_brackets_and_widens_letters() {
    assert_eq!(readable_title("Yesterday (Remastered 2009) [Official Video]"), "Yesterday");
    assert_eq!(readable_title("(1999)"), "(1999)");
    let now = Instant::now();
    // «М» и «Ы» по два знакоместа, «Ж» больше не превращается в восьмёрку.
    assert_eq!(TrackTitle::new("мы", now).unwrap().glyphs.len(), 4);
    assert_ne!(title_glyph('ж'), &["abcdefg"]);
}

#[test]
fn track_title_scrolls_without_lighting_clock_or_alarm_indicators() {
    let now = Instant::now();
    assert!(TrackTitle::new(" 🎧 ", now).is_none());
    let short = TrackTitle::new("Кино", now).unwrap();
    let later = now + Duration::from_secs(2);
    assert_eq!(short.frame(now, 60), short.frame(later, 60));
    let long = TrackTitle::new("Кино — Группа крови", now).unwrap();
    let frame = long.frame(later, 30);
    assert_ne!(frame, long.frame(now, 30));
    assert!(frame[28..].iter().all(|v| *v == 0));
    assert_eq!(frame.iter().max(), Some(&30));
    // Между концом и новым началом пустой промежуток, без склейки «...ровиКино».
    let n = long.glyphs.len() as u64;
    let gap = long.frame(now + Duration::from_millis(450 * (3 + n) + 10), 30);
    assert!(gap[..21].iter().all(|v| *v == 0));
    assert!(gap[21..28].iter().any(|v| *v > 0));
}

#[test]
fn clock_text_keeps_brackets_and_degree_and_scrolls_only_when_long() {
    let now = Instant::now();
    let short = TrackTitle::text("25:00", now).unwrap();
    assert!(!short.scrolls());
    assert_eq!(short.mask(now), short.mask(now + Duration::from_secs(5)));
    // «5:00» стоит как часы: пусто, 5, двоеточие, 0, 0
    let time = TrackTitle::text("5:00", now).unwrap().frame(now, 100);
    assert!(time[..7].iter().all(|v| *v == 0) && time[7..14].iter().any(|v| *v > 0));
    assert_eq!((time[36], time[41]), (100, 100));
    assert_eq!(TrackTitle::text("12:345", now).unwrap().frame(now, 100)[36], 0);
    let temp = TrackTitle::text("-5°", now).unwrap();
    let frame = temp.frame(now, 100);
    // минус — средняя черта, градус — верхний квадратик, индикаторы не горят
    assert_eq!(&frame[..7], &[0, 0, 0, 0, 0, 0, 100]);
    assert_eq!(&frame[14..21], &[100, 100, 0, 0, 0, 100, 100]);
    assert!(frame[28..].iter().all(|v| *v == 0));
    // скобки у названий трека убираются, а в своём тексте остаются пробелами
    assert_eq!((TrackTitle::new("t(5)", now).unwrap().glyphs.len(), TrackTitle::text("t(5)", now).unwrap().glyphs.len()), (1, 3));
    let mut long = TrackTitle::text("привет мир", now).unwrap();
    assert!(long.scrolls());
    let later = now + Duration::from_secs(3);
    assert_ne!(long.mask(now), long.mask(later));
    long.restart(later);
    assert_eq!(long.mask(later), TrackTitle::text("привет мир", later).unwrap().mask(later));
}

/// Число на дисплее (громкость в процентах): справа или слева, яркость 0..100.
pub fn number_frame(value: u32, right: bool, level: u8) -> Frame {
    let mut frame = [0u8; SEGMENTS.len()];
    let text = value.min(100).to_string();
    let start = if right { 4 - text.len() } else { 0 };
    for (i, ch) in text.chars().enumerate() {
        let digit = ch.to_digit(10).unwrap_or(0) as usize;
        for letter in DIGIT_SHAPES[digit].chars() {
            frame[(start + i) * 7 + (letter as u8 - b'a') as usize] = level;
        }
    }
    frame
}

/// Что именно показывают 4 разряда дисплея в режиме прогресса воспроизведения.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockView {
    /// Время `ММ:СС` (до часа) или `ЧЧ:ММ` (от часа) с двоеточием.
    Time(u8, u8),
    /// Номер главы и общее число глав (`2-16` на 7-сегм. дисплее, `2/16` на матрице Станции 3).
    Chapter { current: u32, total: u32 },
    /// Произвольный короткий текст от плагина (до 4 знакомест; длиннее — бегущей строкой на Миди/Мини 3).
    Text([[bool; 7]; 4]),
}

/// 7-сегментная маска произвольного короткого текста (до 4 знакомест) для экрана часов.
pub fn text_digits_mask(text: &str) -> Option<[[bool; 7]; 4]> {
    let mut glyphs = Vec::new();
    for c in text.trim().chars().take(16).flat_map(char::to_lowercase) {
        for &g in title_glyph(c) {
            if !g.is_empty() || glyphs.last().is_some_and(|s| *s != "") {
                glyphs.push(g);
            }
        }
        if glyphs.len() >= 4 {
            break;
        }
    }
    if glyphs.last() == Some(&"") {
        glyphs.pop();
    }
    if glyphs.is_empty() {
        return None;
    }
    let mut mask = [[false; 7]; 4];
    for (digit, g) in glyphs.into_iter().take(4).enumerate() {
        for b in g.bytes() {
            mask[digit][(b - b'a') as usize] = true;
        }
    }
    Some(mask)
}

/// Прошедшее время на 4-разрядном дисплее: до часа — `ММ:СС`, от часа — `ЧЧ:ММ`.
pub fn elapsed_digits(pos_s: f64) -> (u8, u8) {
    let s = if pos_s.is_finite() { pos_s.max(0.0).floor() as u64 } else { 0 };
    if s >= 3600 {
        ((s / 3600).min(99) as u8, ((s % 3600) / 60) as u8)
    } else {
        ((s / 60) as u8, (s % 60) as u8)
    }
}

/// Оставшееся время на 4-разрядном дисплее: округление вверх, как у кухонного таймера.
pub fn remaining_digits(left_s: f64) -> (u8, u8) {
    let s = if left_s.is_finite() { left_s.max(0.0).ceil() as u64 } else { 0 };
    if s >= 3600 {
        ((s / 3600).min(99) as u8, ((s % 3600) / 60) as u8)
    } else {
        ((s / 60) as u8, (s % 60) as u8)
    }
}

/// Цикл показа на экране: 5,5 с время, 2,5 с номер главы (если есть и включён).
const PROGRESS_CYCLE_MS: u128 = 8_000;
const PROGRESS_TIME_MS: u128 = 5_500;

pub fn progress_view(
    style: PluginDisplayMode,
    p: &crate::music::PlaybackProgress,
    show_chapter: bool,
    since_cycle_start: Duration,
) -> Option<ClockView> {
    if !style.is_progress() {
        return None;
    }
    let use_total = matches!(style, PluginDisplayMode::TotalElapsed | PluginDisplayMode::TotalRemaining);
    let (pos, dur) = match (use_total, p.total_pos, p.total_dur) {
        (true, Some(tp), Some(td)) if td > 0.0 => (tp, td),
        _ => (p.pos, p.dur),
    };
    let time = match style {
        PluginDisplayMode::Elapsed | PluginDisplayMode::TotalElapsed => {
            let clamped = if dur > 0.0 { pos.min(dur) } else { pos };
            elapsed_digits(clamped)
        }
        PluginDisplayMode::Remaining | PluginDisplayMode::TotalRemaining => {
            if dur <= 0.0 {
                return None;
            }
            remaining_digits((dur - pos).max(0.0))
        }
        _ => return None,
    };
    if show_chapter
        && let (Some(current), Some(total)) = (p.chapter, p.chapters)
        && current > 0
        && total > 0
        && (since_cycle_start.as_millis() % PROGRESS_CYCLE_MS) >= PROGRESS_TIME_MS
    {
        return Some(ClockView::Chapter { current, total });
    }
    Some(ClockView::Time(time.0, time.1))
}

fn digit_mask(d: u8) -> [bool; 7] {
    let mut m = [false; 7];
    for b in DIGIT_SHAPES[(d % 10) as usize].bytes() {
        m[(b - b'a') as usize] = true;
    }
    m
}

/// 7-сегментная маска номера главы для 4-разрядного экрана.
/// При `has_center_dash = true` (Миди, Мини 3, Станция 3): до 99 глав — `[ ][2]` и `[1][6]`
/// с отдельным центральным разделителем (`m1`/`m2`, `DM` или `/` на матрице).
/// При `has_center_dash = false` (Мини 2 без `m1`/`m2`): при главе 1..9 рисуем дефис
/// средним сегментом `g` (`2-16`, ` 2-8`), при 10..99 — `12 16` без двоеточия.
/// Свыше 99 глав: компактная запись `c136` (возвращает `false` — без разделителя).
pub fn chapter_digits_mask(current: u32, total: u32, has_center_dash: bool) -> ([[bool; 7]; 4], bool) {
    let blank = [false; 7];
    let dash = [false, false, false, false, false, false, true]; // только средний сегмент g
    if current <= 99 && total <= 99 {
        if !has_center_dash && current < 10 {
            if total >= 10 {
                return (
                    [
                        digit_mask(current as u8),
                        dash,
                        digit_mask((total / 10) as u8),
                        digit_mask((total % 10) as u8),
                    ],
                    false,
                );
            }
            return ([blank, digit_mask(current as u8), dash, digit_mask(total as u8)], false);
        }
        let d0 = if current >= 10 { digit_mask((current / 10) as u8) } else { blank };
        let d1 = digit_mask((current % 10) as u8);
        let (d2, d3) = if total >= 10 {
            (digit_mask((total / 10) as u8), digit_mask((total % 10) as u8))
        } else {
            (digit_mask(total as u8), blank)
        };
        ([d0, d1, d2, d3], has_center_dash)
    } else {
        // Буква 'c' (segments a, d, e, f) + до 3 цифр номера текущей главы.
        let letter_c = [true, false, false, true, true, true, false];
        let n = current.min(999);
        let d1 = if n >= 100 { digit_mask((n / 100) as u8) } else { blank };
        let d2 = if n >= 10 { digit_mask(((n / 10) % 10) as u8) } else { blank };
        let d3 = digit_mask((n % 10) as u8);
        ([letter_c, d1, d2, d3], false)
    }
}

/// Кадр 45-сегментного дисплея (Миди / Мини 3 / Мини 2) для прогресса воспроизведения или главы.
pub fn progress_frame(
    view: ClockView,
    level: u8,
    dot: Option<usize>,
    has_center_dash: bool,
    scroll: Option<(&TrackTitle, Instant)>,
) -> Frame {
    let mut frame = [0u8; SEGMENTS.len()];
    match view {
        ClockView::Time(hh, mm) => {
            let mask = crate::led::clock_digits_mask(hh, mm);
            for (digit, segs) in mask.iter().enumerate() {
                for (i, &lit) in segs.iter().enumerate() {
                    if lit {
                        frame[digit * 7 + i] = level;
                    }
                }
            }
            frame[36] = level; // p3 (верхняя точка двоеточия)
            frame[41] = level; // q3 (нижняя точка двоеточия)
            if let Some(d) = dot { frame[d] = level; }
        }
        ClockView::Chapter { current, total } => {
            if (current > 99 || total > 99)
                && let Some((title, now)) = scroll
            {
                let mut f = title.frame(now, level);
                if let Some(d) = dot { f[d] = level; }
                return f;
            }
            let (mask, has_sep) = chapter_digits_mask(current, total, has_center_dash);
            for (digit, segs) in mask.iter().enumerate() {
                for (i, &lit) in segs.iter().enumerate() {
                    if lit {
                        frame[digit * 7 + i] = level;
                    }
                }
            }
            if has_sep {
                frame[32] = level; // m1 (среднее тире между цифрами 2 и 3; на Мини 3 — DM)
                frame[33] = level; // m2
            }
            if let Some(d) = dot { frame[d] = level; }
        }
        ClockView::Text(mask) => {
            if let Some((title, now)) = scroll {
                let mut f = title.frame(now, level);
                if let Some(d) = dot { f[d] = level; }
                return f;
            }
            for (digit, segs) in mask.iter().enumerate() {
                for (i, &lit) in segs.iter().enumerate() {
                    if lit {
                        frame[digit * 7 + i] = level;
                    }
                }
            }
            if let Some(d) = dot { frame[d] = level; }
        }
    }
    frame
}

#[test]
fn progress_digits_and_chapter_alternation_work_for_books_and_tracks() {
    assert_eq!(elapsed_digits(0.4), (0, 0));
    assert_eq!(elapsed_digits(255.9), (4, 15));
    assert_eq!(elapsed_digits(3665.0), (1, 1));
    assert_eq!(remaining_digits(0.2), (0, 1));
    assert_eq!(remaining_digits(255.0), (4, 15));
    assert_eq!(remaining_digits(3725.0), (1, 2));

    let book = crate::music::PlaybackProgress {
        pos: 75.0,
        dur: 300.0,
        total_pos: Some(3660.0),
        total_dur: Some(36000.0),
        chapter: Some(2),
        chapters: Some(16),
        ..Default::default()
    };
    // Первые 5,5 с — время, дальше 2,5 с — номер главы.
    assert_eq!(
        progress_view(PluginDisplayMode::Elapsed, &book, true, Duration::from_secs(2)),
        Some(ClockView::Time(1, 15)),
    );
    assert_eq!(
        progress_view(PluginDisplayMode::Remaining, &book, true, Duration::from_secs(2)),
        Some(ClockView::Time(3, 45)),
    );
    assert_eq!(
        progress_view(PluginDisplayMode::TotalElapsed, &book, true, Duration::from_secs(2)),
        Some(ClockView::Time(1, 1)),
    );
    assert_eq!(
        progress_view(PluginDisplayMode::TotalRemaining, &book, true, Duration::from_secs(2)),
        Some(ClockView::Time(8, 59)),
    );
    assert_eq!(
        progress_view(PluginDisplayMode::Remaining, &book, true, Duration::from_secs(6)),
        Some(ClockView::Chapter { current: 2, total: 16 }),
    );
    assert_eq!(
        progress_view(PluginDisplayMode::Remaining, &book, false, Duration::from_secs(6)),
        Some(ClockView::Time(3, 45)),
    );

    // Обычный трек без total_pos/total_dur в режиме TotalRemaining откатывается на остаток трека.
    let track = crate::music::PlaybackProgress {
        pos: 30.0, dur: 180.0, ..Default::default()
    };
    assert_eq!(
        progress_view(PluginDisplayMode::TotalRemaining, &track, true, Duration::from_secs(6)),
        Some(ClockView::Time(2, 30)),
    );
    // Прямой эфир без длительности: для Remaining возвращаем None (остаются часы).
    let stream = crate::music::PlaybackProgress {
        pos: 42.0, dur: 0.0, ..Default::default()
    };
    assert_eq!(progress_view(PluginDisplayMode::Remaining, &stream, true, Duration::ZERO), None);
    assert_eq!(progress_view(PluginDisplayMode::Elapsed, &stream, true, Duration::ZERO), Some(ClockView::Time(0, 42)));

    // Кадр главы 2/16 на Миди/Мини 3: первый разряд пустой, двоеточие выключено, горит среднее тире m1/m2.
    let ch_frame = progress_frame(ClockView::Chapter { current: 2, total: 16 }, 50, None, true, None);
    assert!(ch_frame[..7].iter().all(|&v| v == 0));
    assert!(ch_frame[7..14].iter().any(|&v| v == 50));
    assert_eq!(ch_frame[32], 50);
    assert_eq!(ch_frame[33], 50);
    assert_eq!(ch_frame[36], 0);
    assert_eq!(ch_frame[41], 0);

    // Кадр главы 2/16 на Мини 2 (без m1/m2): рисуется `2-16` через средний сегмент g во втором разряде.
    let mini2_ch = progress_frame(ClockView::Chapter { current: 2, total: 16 }, 50, None, false, None);
    assert!(mini2_ch[..7].iter().any(|&v| v == 50)); // '2'
    assert_eq!(&mini2_ch[7..14], &[0, 0, 0, 0, 0, 0, 50]); // '-'
    assert_eq!(mini2_ch[32], 0);
    assert_eq!(mini2_ch[36], 0);
    // Глава 2/8 на Мини 2: ` 2-8`.
    let (mini2_small, sep) = chapter_digits_mask(2, 8, false);
    assert!(!sep);
    assert_eq!(mini2_small[0], [false; 7]);
    assert_eq!(mini2_small[2], [false, false, false, false, false, false, true]);

    // Произвольный текст от плагина (`2-16` / `ch 5`): двоеточие выключено.
    let custom_mask = text_digits_mask("ch 5").unwrap();
    assert_eq!(custom_mask[0], [true, false, false, true, true, true, false]); // 'c'
    assert_eq!(custom_mask[2], [false; 7]); // пробел
    let custom_frame = progress_frame(ClockView::Text(custom_mask), 60, None, false, None);
    assert_eq!(custom_frame[36], 0);
    assert_eq!(custom_frame[41], 0);
    assert!(custom_frame[21..28].iter().any(|&v| v == 60));
}

/// Соседние столбики не бывают одинаковыми: если два рядом почти равны, тот, что тише,
/// опускаем (или громкий поднимаем, если тише уже некуда) — разница минимум `MIN_GAP` полоски.
const MIN_GAP: f64 = 0.4;

fn apart(mut levels: [f64; 6], rows: f64) -> [f64; 6] {
    for k in 1..levels.len() {
        let (left, right) = (levels[k - 1], levels[k]);
        if left.max(right) < 0.12 || (left - right).abs() >= MIN_GAP {
            continue;
        }
        let up = right >= left;
        let moved = if up { left + MIN_GAP } else { left - MIN_GAP };
        levels[k] = if (0.0..=rows).contains(&moved) {
            moved
        } else if up {
            left - MIN_GAP
        } else {
            left + MIN_GAP
        };
        levels[k] = levels[k].clamp(0.0, rows);
    }
    levels
}

/// Доля полоски 0..1 → яркость сегмента. Сегмент светит ШИМ-ом, а глаз видит яркость
/// примерно как квадратный корень, поэтому долю возводим в квадрат: край столбика тает
/// равномерно на вид. Совсем низкое — тьма.
fn soft(v: f64) -> f64 {
    let v = v.clamp(0.0, 1.0);
    if v < 0.06 { 0.0 } else { v * v }
}

fn pct(v: f64) -> u8 {
    ((v.clamp(0.0, 1.0) * 50.0).round() * 2.0) as u8
}

// Linux fb_var_screeninfo uses u32 fields, including the three RGB bitfields.
#[cfg(target_os = "linux")]
fn framebuffer_channels(file: &File, pixels: u32) -> Option<[usize; 3]> {
    use std::os::fd::AsRawFd;
    const FBIOGET_VSCREENINFO: libc::Ioctl = 0x4600;
    let mut info = [0u32; 40];
    if unsafe { libc::ioctl(file.as_raw_fd(), FBIOGET_VSCREENINFO, info.as_mut_ptr()) } != 0
        || info[..7] != [pixels, 1, pixels, 1, 0, 0, 24]
    {
        return None;
    }
    let fields = [8, 11, 14].map(|i| (info[i], info[i + 1], info[i + 2]));
    let mut offsets = fields.map(|(offset, _, _)| offset);
    offsets.sort_unstable();
    if offsets != [0, 8, 16] || fields.iter().any(|&(_, len, msb)| len != 8 || msb != 0) {
        return None;
    }
    Some(fields.map(|(offset, _, _)| (offset / 8) as usize))
}

#[cfg(not(target_os = "linux"))]
fn framebuffer_channels(_: &File, _: u32) -> Option<[usize; 3]> {
    None
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pattern {
    Wave,
    Scanner,
    Ripple,
    Orbit,
}

#[derive(Clone, Copy, Deserialize)]
pub struct Animation {
    pub pattern: Pattern,
    pub period_ms: u64,
    pub width: u8,
    pub brightness: u8,
    #[serde(default)]
    pub reverse: bool,
}

impl Animation {
    pub fn valid(self) -> bool {
        (500..=6000).contains(&self.period_ms)
            && (15..=100).contains(&self.width)
            && (5..=100).contains(&self.brightness)
    }

    fn intensity(self, digit: usize, segment: usize, seconds: f64) -> f64 {
        let phase = (seconds * 1000.0 / self.period_ms as f64).rem_euclid(1.0);
        let phase = if self.reverse { 1.0 - phase } else { phase };
        let x = (digit as f64 + [0.5, 0.85, 0.85, 0.5, 0.15, 0.15, 0.5][segment]) / 4.0;
        let width = self.width as f64 / 100.0;
        let triangle = 1.0 - (phase * 2.0 - 1.0).abs();
        let distance = match self.pattern {
            Pattern::Wave => {
                let delta = (x - phase).abs();
                delta.min(1.0 - delta)
            }
            Pattern::Scanner => (x - triangle).abs(),
            Pattern::Ripple => ((x - 0.5).abs() * 2.0 - phase).abs() / 2.0,
            Pattern::Orbit => {
                let pos = if segment == 6 { 0.5 } else { segment as f64 / 6.0 };
                let delta = (pos - (phase - digit as f64 / 8.0).rem_euclid(1.0)).abs();
                delta.min(1.0 - delta)
            }
        };
        (1.0 - distance / (0.06 + width * 0.43)).clamp(0.0, 1.0).powi(2)
            * self.brightness as f64 / 100.0
    }

    pub fn clip(self, duration: Duration) -> Clip {
        let count = (duration.as_secs_f64() * FPS as f64).ceil() as usize;
        let frames = (0..count.clamp(1, MAX_FRAMES)).map(|i| {
            std::array::from_fn(|segment| {
                if segment >= 28 { return 0; }
                (self.intensity(segment / 7, segment % 7, i as f64 / FPS as f64) * 100.0)
                    .round() as u8
            })
        }).collect();
        Clip { frames, rate: FPS }
    }
}

pub struct Clip {
    frames: Vec<Frame>,
    rate: u32,
}

impl Clip {
    pub fn eye_preview(small: bool, brightness: f64) -> Self {
        use crate::led_face::{Expression, Face};
        let mut face = Face::default();
        face.small = small;
        let dt = 1.0 / f64::from(FPS);
        let frames = (0..3 * FPS).map(|i| {
            face.frame(Expression::Mode(crate::led::Mode::Listening), f64::from(i) * dt, dt, None, 0.0, brightness)
        }).collect();
        Self { frames, rate: FPS }
    }

    pub fn from_frames(frames: Vec<Vec<u8>>) -> Option<Self> {
        if frames.is_empty() || frames.len() > MAX_FRAMES {
            return None;
        }
        let frames: Vec<Frame> = frames.into_iter().map(|frame| {
            if frame.iter().any(|&value| value > 100) {
                return None;
            }
            frame.try_into().ok()
        }).collect::<Option<_>>()?;
        Some(Self { frames, rate: FPS })
    }

    pub fn interpolate(self, repeat: bool) -> Self {
        if self.frames.len() < 2 {
            return self;
        }
        let mut frames = Vec::with_capacity(self.frames.len() * 2);
        for (i, &current) in self.frames.iter().enumerate() {
            let next = self.frames.get(i + 1)
                .unwrap_or(if repeat { &self.frames[0] } else { &current });
            frames.push(current);
            frames.push(std::array::from_fn(|j| current[j].midpoint(next[j])));
        }
        Self { frames, rate: self.rate * 2 }
    }

    fn frame_index(&self, elapsed: Duration) -> usize {
        ((elapsed.as_nanos() * u128::from(self.rate) / 1_000_000_000) as usize) % self.frames.len()
    }

    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.frames.len() as f64 / self.rate as f64)
    }
}

/// События, под которые можно сохранить анимацию дисплея.
pub const EVENTS: &[(&str, &str)] = &[
    ("boot", "Джарвис загрузился"),
    ("listening", "Слушает"),
    ("thinking", "Думает"),
    ("speaking", "Говорит"),
    ("music", "Включилась музыка"),
    ("home_on", "Включение света и устройств"),
    ("home_off", "Выключение света и устройств"),
    ("alarm", "Будильник и таймер"),
    ("error", "Ошибка"),
];

pub fn event_known(id: &str) -> bool {
    EVENTS.iter().any(|(known, _)| *known == id)
}

/// Анимация события на диске (`<data>/display-animations/<событие>.json`).
#[derive(Clone, Deserialize, serde::Serialize)]
pub struct SavedClip {
    pub frames: Vec<Vec<u8>>,
    #[serde(default)]
    pub repeat: bool,
    #[serde(default = "yes")]
    pub smooth: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone)]
pub struct EventClip {
    pub clip: Arc<Clip>,
    pub repeat: bool,
}

impl SavedClip {
    pub fn compile(&self) -> Option<EventClip> {
        let clip = Clip::from_frames(self.frames.clone())?;
        let clip = if self.smooth { clip.interpolate(self.repeat) } else { clip };
        Some(EventClip { clip: Arc::new(clip), repeat: self.repeat })
    }
}

pub fn events_dir(data: &Path) -> PathBuf {
    data.join("display-animations")
}

pub fn load_events(dir: &Path) -> std::collections::HashMap<String, EventClip> {
    EVENTS.iter().filter_map(|(id, _)| {
        let raw = fs::read(dir.join(format!("{id}.json"))).ok()?;
        let saved: SavedClip = serde_json::from_slice(&raw).ok()?;
        Some((id.to_string(), saved.compile()?))
    }).collect()
}

/// Кто сейчас показывает клип на дисплее. Превью из редактора главнее анимаций событий.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Preview,
    Mode(crate::led::Mode),
    Event,
}

struct Playing {
    clip: Arc<Clip>,
    start: Instant,
    end: Instant,
    owner: Owner,
}

struct Live {
    frame: Frame,
    written: Instant,
    refreshed: Instant,
}

const REFRESH: Duration = Duration::from_millis(100);
const LIVE_FRAME: Duration = Duration::from_millis(33);
/// Как часто сверяем яркость двух контроллеров дисплея Миди.
const DRIVE_CHECK: Duration = Duration::from_secs(1);
/// Запись яркости теряется по дороге к контроллеру, а файл помнит её как удачную. Поэтому повторяем.
const DRIVE_REPEAT: Duration = Duration::from_secs(10);

pub struct Display {
    sync: Vec<PathBuf>,
    channels: [Option<PathBuf>; SEGMENTS.len()],
    current: Option<Playing>,
    saved: Option<[Option<u8>; SEGMENTS.len()]>,
    last_frame: Option<(usize, Instant)>,
    live: Option<Live>,
    /// Приглушение по освещённости комнаты (1 — как есть).
    dim: f64,
    drive: Option<Drive>,
}

/// Общая яркость двух контроллеров дисплея Миди. Алиса меняет её по датчику света, каждому по очереди.
struct Drive {
    paths: [PathBuf; 2],
    /// Общий ток левого контроллера, если у правого его нет: держим на полном.
    full: Option<PathBuf>,
    seen: Option<[u8; 2]>,
    checked: Option<Instant>,
    written: Option<Instant>,
}

impl Drive {
    fn at(i2c: &Path) -> Option<Self> {
        let chips = ["3-0037", "3-0021"].map(|chip| i2c.join(chip));
        let paths = chips.each_ref().map(|chip| chip.join("current"));
        // Без своего общего тока правый контроллер всегда на полном, а левый прошивка держит на 160 из 255 (#361).
        let gcc = chips.map(|chip| chip.join("gcc"));
        let full = (gcc[0].is_file() && !gcc[1].is_file()).then(|| gcc[0].clone());
        paths.iter().all(|p| p.is_file()).then_some(Self { paths, full, seen: None, checked: None, written: None })
    }

    fn balance(&mut self, alice: bool, now: Instant) {
        if self.checked.is_some_and(|at| now.saturating_duration_since(at) < DRIVE_CHECK) {
            return;
        }
        self.checked = Some(now);
        let read = |p: &PathBuf| fs::read_to_string(p).ok()?.trim().parse::<u8>().ok();
        if let Some(full) = &self.full
            && read(full).is_some_and(|v| v != u8::MAX)
        {
            let _ = fs::write(full, u8::MAX.to_string());
        }
        let (Some(first), Some(second)) = (read(&self.paths[0]), read(&self.paths[1])) else { return };
        let levels = [first, second];
        let level = drive_level(self.seen, levels, alice);
        let levels = level.map_or(levels, |v| [v; 2]);
        self.seen = Some(levels);
        let repeat = self.written.is_none_or(|at| now.saturating_duration_since(at) >= DRIVE_REPEAT);
        if level.is_some() || repeat {
            self.written = Some(now);
            for (path, level) in self.paths.iter().zip(levels) {
                let _ = fs::write(path, level.to_string());
            }
        }
    }
}

/// Какую яркость поставить обоим контроллерам; None — трогать нечего.
fn drive_level(seen: Option<[u8; 2]>, now: [u8; 2], alice: bool) -> Option<u8> {
    if !alice {
        return (now != [u8::MAX; 2]).then_some(u8::MAX);
    }
    if now[0] == now[1] {
        return None;
    }
    // Алиса пишет в контроллеры по очереди, и одна запись может потеряться: верна та яркость, что изменилась.
    match seen.map(|old| [old[0] != now[0], old[1] != now[1]]) {
        Some([true, false]) => Some(now[0]),
        Some([false, true]) => Some(now[1]),
        _ => Some(now[0].min(now[1])),
    }
}

impl Display {
    pub(crate) fn discover_at(base: &Path) -> Option<Self> {
        let pickle = base.join("pickle:sync:clock/brightness");
        let (sync, channels) = if pickle.is_file() {
            // Pickle has four zero-based digits, three dots and a degree sign.
            // Keep the logical Midi frame indices for clips and live animations.
            let channels = SEGMENTS.map(|segment| {
                let name = match segment {
                    "p3" => "DH".to_owned(),
                    "q3" => "DL".to_owned(),
                    "m1" => "DM".to_owned(),
                    "deg" => "DEGREE".to_owned(),
                    _ => {
                        let [letter @ b'a'..=b'g', digit @ b'1'..=b'4'] = *segment.as_bytes() else { return None };
                        format!("{}{}", letter.to_ascii_uppercase() as char, digit - b'1')
                    }
                };
                Some(base.join(format!("pickle:white:clock{name}/brightness")))
            });
            (vec![pickle], channels)
        } else {
            let committed = ["cucumber", "pickle", "mini3pro", "orion"].into_iter()
                .find(|p| base.join(format!("{p}:sync:clock-0/brightness")).is_file());
            // Заводская прошивка Миди (factory-6): узлов общей записи нет, сегменты пишутся сразу (#383).
            let prefix = committed.or_else(|| base.join("cucumber:white:clock-a1/brightness").is_file().then_some("cucumber"))?;
            let sync: Vec<_> = committed.map(|p| [0, 1].map(|i| base.join(format!("{p}:sync:clock-{i}/brightness"))))
                .into_iter().flatten().collect();
            let channels = SEGMENTS.map(|segment| Some(base.join(format!("{prefix}:white:clock-{segment}/brightness"))));
            (sync, channels)
        };
        let drive = base.join("cucumber:sync:clock-0/brightness").is_file()
            .then(|| Drive::at(Path::new("/sys/bus/i2c/devices"))).flatten();
        sync.iter().chain(channels.iter().flatten()).all(|p| p.is_file()).then_some(Self {
            sync, channels, current: None, saved: None, last_frame: None, live: None, dim: 1.0, drive,
        })
    }

    /// Держит оба контроллера дисплея на одной яркости: без этого часть цифр бывает заметно ярче.
    pub fn balance(&mut self, alice: bool, now: Instant) {
        if let Some(drive) = &mut self.drive { drive.balance(alice, now); }
    }

    /// Превью из панели: всегда поверх событий; None — остановить и вернуть дисплей.
    pub fn schedule(&mut self, clip: Option<Clip>, duration: Duration) {
        match clip {
            Some(clip) => {
                self.play(Arc::new(clip), duration, Owner::Preview);
            }
            None => {
                self.current = None;
                self.last_frame = None;
                self.restore();
            }
        }
    }

    /// Запустить клип. Анимация события не перебивает превью из редактора.
    pub fn play(&mut self, clip: Arc<Clip>, duration: Duration, owner: Owner) -> bool {
        if owner != Owner::Preview && self.owner() == Some(Owner::Preview) {
            return false;
        }
        let now = Instant::now();
        self.current = Some(Playing { clip, start: now, end: now + duration, owner });
        self.last_frame = None;
        true
    }

    /// Остановить клип, если его запустил этот владелец.
    pub fn stop(&mut self, owner: Owner) {
        if self.owner() == Some(owner) {
            self.current = None;
            self.last_frame = None;
            self.restore();
        }
    }

    /// Приглушить сегменты (освещённость), 0..1. Изменение заметное — перерисовать всё.
    pub fn set_dim(&mut self, k: f64) {
        let k = k.clamp(crate::led_scene::DARK_FACTOR, 1.0);
        if (k * 255.0).round() != (self.dim * 255.0).round() {
            self.dim = k;
            self.last_frame = None;
            if let Some(live) = &mut self.live {
                live.refreshed = live.refreshed.checked_sub(REFRESH).unwrap_or(live.refreshed);
            }
        }
    }

    // Idle time uses the same two-controller commit as animations. Do not
    // register a live animation or take an old snapshot of the time.
    pub fn clock(&self, frame: Frame) -> io::Result<()> {
        self.write_batch(self.channels.iter().zip(frame).filter_map(|(p, v)| Some((p.as_ref()?, self.raw(v)))))
    }

    fn raw(&self, pct: u8) -> u8 {
        if pct == 0 {
            return 0;
        }
        ((f64::from(pct) * 2.55 * self.dim).round() as u8).max(1)
    }

    pub fn owner(&self) -> Option<Owner> {
        self.current.as_ref().map(|p| p.owner)
    }

    pub fn pending(&self) -> bool {
        self.current.is_some() || self.saved.is_some()
    }

    pub fn until_next_frame(&self, now: Instant) -> Option<Duration> {
        let Playing { clip, start, end, .. } = self.current.as_ref()?;
        let elapsed_ns = now.saturating_duration_since(*start).as_nanos();
        let rate = u128::from(clip.rate);
        let index = elapsed_ns * rate / 1_000_000_000;
        let next_ns = ((index + 1) * 1_000_000_000).div_ceil(rate);
        let next = *start + Duration::from_nanos(next_ns as u64);
        Some((*end).min(next).saturating_duration_since(now))
    }

    fn save(&mut self) {
        self.saved.get_or_insert_with(|| std::array::from_fn(|i| {
            fs::read_to_string(self.channels[i].as_ref()?).ok()?.trim().parse().ok()
        }));
    }

    pub fn render(&mut self, now: Instant) -> bool {
        let Some(Playing { end, .. }) = &self.current else { return false };
        if now >= *end {
            self.current = None;
            self.restore();
            return false;
        }
        self.live = None;
        let Some(Playing { clip, start, .. }) = &self.current else { return false };
        let clip = clip.clone();
        let index = clip.frame_index(now.saturating_duration_since(*start));
        if self.last_frame.is_some_and(|(previous, at)| previous == index && now.duration_since(at) < REFRESH) {
            return true;
        }
        self.save();
        let refresh_interval = (clip.rate / 10).max(1) as usize;
        let reload = self.last_frame.is_none_or(|(last, at)| {
            index / refresh_interval != last / refresh_interval || now.duration_since(at) >= REFRESH
        });
        let previous = self.last_frame.map(|(i, _)| &clip.frames[i]);
        let updated = clip.frames[index].iter().enumerate()
            .filter(|&(i, &value)| reload || previous.is_none_or(|frame| frame[i] != value))
            .filter_map(|(i, &value)| Some((self.channels[i].as_ref()?, self.raw(value))));
        if let Err(error) = self.write_batch(updated) {
            log::warn!("дисплей Миди: не удалось записать кадр: {error}");
            self.current = None;
            self.restore();
            return false;
        }
        self.last_frame = Some((index, now));
        true
    }

    /// Живой кадр (эквалайзер): пишем не чаще 30 раз в секунду и только изменившиеся сегменты,
    /// раз в 100 мс — все, если штатные часы успели что-то дорисовать. Клип главнее.
    pub fn live(&mut self, frame: Frame, now: Instant) -> bool {
        if self.current.is_some() {
            return false;
        }
        if self.live.as_ref().is_some_and(|l| now.duration_since(l.written) < LIVE_FRAME) {
            return true;
        }
        self.save();
        let reload = self.live.as_ref().is_none_or(|l| now.duration_since(l.refreshed) >= REFRESH);
        let previous = self.live.as_ref().map(|l| l.frame);
        let updated = frame.iter().enumerate()
            .filter(|&(i, &value)| reload || previous.is_none_or(|old| old[i] != value))
            .filter_map(|(i, &value)| Some((self.channels[i].as_ref()?, self.raw(value))));
        if let Err(error) = self.write_batch(updated) {
            log::warn!("дисплей Миди: не удалось записать эквалайзер: {error}");
            self.restore();
            return false;
        }
        let refreshed = if reload { now } else { self.live.as_ref().map_or(now, |l| l.refreshed) };
        self.live = Some(Live { frame, written: now, refreshed });
        true
    }

    pub fn restore(&mut self) {
        self.live = None;
        if let Some(saved) = self.saved.take() {
            let values = self.channels.iter().zip(saved)
                .filter_map(|(path, value)| Some((path.as_ref()?, value?)));
            if let Err(error) = self.write_batch(values) {
                log::warn!("дисплей Миди: не удалось восстановить сегменты: {error}");
            }
        }
        self.last_frame = None;
    }

    /// Сбросить снимок дисплея без восстановления старых сегментов (когда часы ведёт сам Джарвис).
    pub fn discard(&mut self) {
        self.live = None;
        self.saved = None;
        self.last_frame = None;
    }

    fn write_batch<'a>(&self, values: impl Iterator<Item = (&'a PathBuf, u8)>) -> io::Result<()> {
        // Both controller drivers queue a hardware update on the 1 → 0 transition.
        let mut result = (|| {
            for path in &self.sync {
                fs::write(path, "1")?;
            }
            for (path, value) in values {
                fs::write(path, value.to_string())?;
            }
            Ok(())
        })();
        for path in &self.sync {
            let commit = fs::write(path, "0");
            result = result.and(commit);
        }
        result
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::led::gamma_brightness;
    use super::*;

    #[cfg(unix)] // имена светодиодов с двоеточием
    #[test]
    fn pickle_display_maps_digits_and_commits_one_controller() {
        let dir = std::env::temp_dir().join(format!("pickle-clock-{}", std::process::id()));
        let node = |name: &str| dir.join(format!("pickle:{name}/brightness"));
        let create = |name: &str| {
            let path = node(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "0").unwrap();
        };
        create("sync:clock");
        for letter in 'A'..='H' {
            for digit in 0..4 {
                create(&format!("white:clock{letter}{digit}"));
            }
        }
        assert!(Display::discover_at(&dir).is_none());
        for extra in ["DH", "DM", "DL", "DEGREE"] {
            create(&format!("white:clock{extra}"));
        }
        // Exercise the same initialization and capability check as /api/state.
        let leds = crate::led::Leds::new_at(Box::new(crate::settings::default_led), &dir);
        assert!(leds.display_available());
        drop(leds);
        let mut display = Display::discover_at(&dir).unwrap();
        let mut frame = [0; SEGMENTS.len()];
        for i in [0, 27, 36, 41, 44] { frame[i] = 100; }
        assert!(display.live(frame, Instant::now()));
        for name in ["A0", "G3", "DH", "DL", "DEGREE"] {
            assert_eq!(fs::read_to_string(node(&format!("white:clock{name}"))).unwrap(), "255");
        }
        assert_eq!(fs::read_to_string(node("sync:clock")).unwrap(), "0");
        display.restore();
        assert_eq!(fs::read_to_string(node("white:clockA0")).unwrap(), "0");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)] // имена светодиодов с двоеточием
    #[test]
    fn factory_midi_without_commit_nodes_still_has_a_display() {
        let dir = std::env::temp_dir().join(format!("factory-clock-{}", std::process::id()));
        let node = |name: &str| dir.join(format!("cucumber:{name}/brightness"));
        let create = |name: &str| {
            let path = node(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "0").unwrap();
        };
        for segment in &SEGMENTS[..44] {
            create(&format!("white:clock-{segment}"));
        }
        assert!(Display::discover_at(&dir).is_none(), "не все сегменты на месте");
        create("white:clock-deg");
        let mut display = Display::discover_at(&dir).unwrap();
        assert!(display.live([100; SEGMENTS.len()], Instant::now()));
        assert_eq!(fs::read_to_string(node("white:clock-g4")).unwrap(), "255");
        display.restore();
        assert_eq!(fs::read_to_string(node("white:clock-g4")).unwrap(), "0");
        // Один узел общей записи из двух — неизвестная схема, не трогаем.
        create("sync:clock-0");
        assert!(Display::discover_at(&dir).is_none());
        create("sync:clock-1");
        assert!(Display::discover_at(&dir).is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pickle_ring_writes_only_sixteen_rgb_pixels() {
        let path = std::env::temp_dir().join(format!("pickle-ring-{}", std::process::id()));
        let mut strip = Strip::<RING> {
            file: File::create(&path).unwrap(), channels: [0, 1, 2], physical_pixels: 16,
            dirty: false, dim: 1.0, shown: [[0.; 3]; RING], from: None, sent: Vec::new(),
        };
        let mut pixels = [[0.; 3]; RING];
        pixels[0][0] = 1.;
        pixels[23][2] = 1.;
        strip.paint(&pixels, 1.);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 48);
        assert_eq!(bytes[0], 255);
        assert!(bytes[47] > 0 && bytes[47] < 255);
        strip.clear();
        assert_eq!(fs::read(&path).unwrap(), [0; 48]);
        drop(strip);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn yielding_the_ring_clears_our_frame_but_not_the_one_alice_drew() {
        let path = std::env::temp_dir().join(format!("yield-ring-{}", std::process::id()));
        fs::write(&path, [0; 72]).unwrap();
        let mut strip = Strip::<RING> {
            file: OpenOptions::new().read(true).write(true).open(&path).unwrap(), channels: [0, 1, 2], physical_pixels: RING,
            dirty: false, dim: 1.0, shown: [[0.; 3]; RING], from: None, sent: Vec::new(),
        };
        strip.paint(&[[1.; 3]; RING], 1.);
        strip.yield_to_system();
        assert_eq!(fs::read(&path).unwrap(), [0; 72]);
        strip.paint(&[[1.; 3]; RING], 1.);
        fs::write(&path, [7; 72]).unwrap();
        strip.yield_to_system();
        assert_eq!(fs::read(&path).unwrap(), [7; 72]);
        drop(strip);
        fs::remove_file(path).unwrap();
    }

    /// Дисплей из обычных файлов.
    pub(crate) fn file_display(dir: &Path) -> Display {
        fs::create_dir_all(dir).unwrap();
        let channels = SEGMENTS.map(|name| Some(dir.join(name)));
        for p in channels.iter().flatten() { fs::write(p, "0").unwrap(); }
        Display {
            channels, sync: vec![dir.join("sync-a"), dir.join("sync-b")],
            current: None, saved: None, live: None, last_frame: None, dim: 1.0,
            drive: Some(Drive { paths: [dir.join("current-a"), dir.join("current-b")], full: None, seen: None, checked: None, written: None }),
        }
    }

    #[test]
    fn both_halves_of_the_clock_keep_one_brightness() {
        // Фото из чата: три последние секции ярко, остальные по освещённости комнаты.
        assert_eq!(drive_level(None, [13, 255], true), Some(13));
        // Алиса изменила яркость, вторая запись потерялась: верим той, что изменилась.
        assert_eq!(drive_level(Some([172, 172]), [170, 172], true), Some(170));
        assert_eq!(drive_level(Some([13, 13]), [13, 200], true), Some(200));
        assert_eq!(drive_level(Some([13, 13]), [40, 40], true), None);
        // Без Алисы яркостью управляет сам Джарвис, контроллеры на полной.
        assert_eq!(drive_level(Some([13, 13]), [13, 13], false), Some(255));
        assert_eq!(drive_level(None, [255, 255], false), None);

        let dir = std::env::temp_dir().join(format!("midi-drive-{}", std::process::id()));
        let mut d = file_display(&dir);
        let (a, b) = (dir.join("current-a"), dir.join("current-b"));
        let both = || [&a, &b].map(|p| fs::read_to_string(p).unwrap().trim().parse::<u8>().unwrap());
        fs::write(&a, "13\n").unwrap();
        fs::write(&b, "255\n").unwrap();
        let t0 = Instant::now();
        d.balance(true, t0);
        assert_eq!(both(), [13, 13]);
        // Каждый кадр файлы не читаем, но через секунду расхождение замечаем.
        fs::write(&b, "90").unwrap();
        d.balance(true, t0 + Duration::from_millis(100));
        assert_eq!(both(), [13, 90]);
        d.balance(true, t0 + Duration::from_millis(1100));
        assert_eq!(both(), [90, 90]);
        // Запись могла не дойти до контроллера, хотя файл её помнит: раз в 10 секунд повторяем.
        fs::write(&a, "90\n").unwrap();
        d.balance(true, t0 + Duration::from_millis(3000));
        assert_eq!(fs::read_to_string(&a).unwrap(), "90\n");
        d.balance(true, t0 + Duration::from_millis(11_200));
        assert_eq!(fs::read_to_string(&a).unwrap(), "90");
        d.balance(false, t0 + Duration::from_millis(12_300));
        assert_eq!(both(), [255, 255]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn left_digits_are_not_dimmer_when_the_right_controller_has_no_global_current() {
        let dir = std::env::temp_dir().join(format!("midi-gcc-{}", std::process::id()));
        let (left, right) = (dir.join("3-0037"), dir.join("3-0021"));
        for d in [&left, &right] {
            fs::create_dir_all(d).unwrap();
            fs::write(d.join("current"), "255").unwrap();
        }
        let gcc = || [&left, &right].map(|d| fs::read_to_string(d.join("gcc")).ok());
        let was = |a: Option<&str>, b: Option<&str>| [a.map(String::from), b.map(String::from)];
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        // Общего тока нет ни у одного: писать некуда.
        Drive::at(&dir).unwrap().balance(true, at(0));
        assert_eq!(gcc(), was(None, None));
        // Есть только у левого: правый всегда на полном, значит, и левому нужен полный.
        fs::write(left.join("gcc"), "160\n").unwrap();
        let mut drive = Drive::at(&dir).unwrap();
        drive.balance(true, at(0));
        assert_eq!(gcc(), was(Some("255"), None));
        // Прошивка вернула своё: поправляем, но не каждый кадр.
        fs::write(left.join("gcc"), "160").unwrap();
        drive.balance(true, at(100));
        assert_eq!(gcc(), was(Some("160"), None));
        drive.balance(true, at(1100));
        assert_eq!(gcc(), was(Some("255"), None));
        // Есть у обоих, цифры и так ровные: не трогаем.
        for d in [&left, &right] { fs::write(d.join("gcc"), "160").unwrap(); }
        let mut drive = Drive::at(&dir).unwrap();
        for ms in [0, 1100] { drive.balance(true, at(ms)); }
        assert_eq!(gcc(), was(Some("160"), Some("160")));
        assert!(Drive::at(&dir.join("нет")).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn idle_clock_rewrites_missing_segments_and_releases_both_controllers() {
        let dir = std::env::temp_dir().join(format!("midi-clock-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut d = Display {
            channels: SEGMENTS.map(|name| Some(dir.join(name))),
            sync: vec![dir.join("sync-a"), dir.join("sync-b")],
            current: None, saved: None, live: None, last_frame: None, dim: 1.0, drive: None,
        };
        let mut f = [0; SEGMENTS.len()];
        f[..28].fill(100);
        f[36] = 100;
        f[41] = 100;
        f[44] = 100;
        for level in [1.0, crate::led_scene::DARK_FACTOR] {
            d.set_dim(level);
            d.clock(f).unwrap();
            fs::write(d.channels[18].as_ref().unwrap(), "0").unwrap();
            d.clock(f).unwrap();
            for (p, value) in d.channels.iter().flatten().zip(f) {
                let expected = if value == 0 { 0 } else if level == 1.0 { 255 } else { 2 };
                assert_eq!(fs::read_to_string(p).unwrap(), expected.to_string());
            }
            for p in &d.sync { assert_eq!(fs::read_to_string(p).unwrap(), "0"); }
            assert!(!d.pending());
        }
        let path = d.channels[8].clone();
        d.channels[8] = Some(dir.join("missing").join("segment"));
        assert!(d.clock(f).is_err());
        for p in &d.sync { assert_eq!(fs::read_to_string(p).unwrap(), "0"); }
        d.channels[8] = path;
        for p in d.channels.iter().flatten().chain(&d.sync) { fs::remove_file(p).unwrap(); }
        fs::remove_dir(dir).unwrap();
    }

    fn bass_only() -> Sound {
        let mut s = Sound { dt: 1.0 / 60.0, kick: 0.9, loud: 0.8, beat: true, ..Sound::default() };
        s.bands[0] = 1.0;
        s.bands[1] = 0.8;
        s.peaks = s.bands;
        s
    }

    fn red(_: f64, _: f64) -> Rgb {
        vivid(0.0)
    }

    #[test]
    fn colours_are_saturated_and_never_white() {
        for hue in (0..360).step_by(15) {
            let c = vivid(f64::from(hue));
            assert!(c.iter().cloned().fold(1.0, f64::min) < 0.05, "{hue}: {c:?}");
            assert!(c.iter().cloned().fold(0.0, f64::max) > 0.95, "{hue}: {c:?}");
            assert!(hue_gap(hue_of(c).unwrap(), f64::from(hue)) < 3.0);
        }
        assert_eq!(hue_of([1.0, 1.0, 1.0]), None);
        assert_eq!(hue_of([0.5, 0.48, 0.5]), None);
        // ни кольцо, ни кнопка не подмешивают белый даже на сильном ударе
        let mut lights = Lights::default();
        let sound = Sound { hats: 1.0, ..bass_only() };
        for _ in 0..30 {
            for p in lights.ring(&sound, false, &red) {
                assert!(p[1] == 0.0 && p[2] == 0.0, "{p:?}");
            }
        }
    }

    #[test]
    fn drops_light_up_and_keep_dark_gaps() {
        let mut sound = bass_only();
        // как в музыке: бас громкий, середина потише, верхов почти нет
        sound.bands = std::array::from_fn(|b| (0.95 - 0.12 * b as f64).max(0.0));
        sound.loud = 0.6;
        let mut lights = Lights::default();
        let mut lit = 0;
        let mut dark = 0;
        for frame in 0..60 {
            sound.beat = frame % 20 == 0;
            sound.kick = if sound.beat { 1.0 } else { sound.kick * 0.8 };
            for p in lights.ring(&sound, false, &red) {
                if p[0] > 0.05 { lit += 1 }
                if p[0] == 0.0 { dark += 1 }
            }
        }
        assert!(lit > 60, "кольцо почти не горит ({lit})");
        assert!(dark >= 40, "нет тёмных промежутков ({dark})");
        let silent = Sound { dt: 1.0 / 60.0, ..Sound::default() };
        let mut last = [[1.0; 3]; RING];
        for _ in 0..120 {
            last = lights.ring(&silent, false, &red);
        }
        assert!(last.iter().all(|p| p[0] < 0.02), "в тишине кольцо гаснет");
    }

    #[test]
    fn gradient_stays_close_to_the_cover_through_the_red_seam() {
        for base in [[1.0, 0.38, 0.09], [1.0, 0.0, 0.02], [0.1, 0.35, 1.0], [0.6, 1.0, 0.15]] {
            let hue = hue_of(base).unwrap();
            let mut shades = std::collections::BTreeSet::new();
            for i in 0..RING {
                let around = i as f64 / RING as f64;
                for pos in [0.0, 0.5, 1.0] {
                    let rgb = gradient(base, 0.0, around, pos);
                    assert!(hue_gap(hue_of(rgb).unwrap(), hue) <= 8.001);
                    assert!(rgb.into_iter().all(|c| (0.0..=1.0).contains(&c)));
                    shades.insert(rgb_pwm(rgb));
                }
            }
            assert!(shades.len() >= 5, "{base:?} {shades:?}");
        }
        assert_eq!(gradient([0.0; 3], 0.0, 0.25, 0.5), [0.0; 3]);
        let [r, g, b] = gradient([1.0; 3], 0.0, 0.75, 0.5);
        assert!(r == g && g == b && r < 1.0);
    }

    #[test]
    fn gradient_flashes_only_on_bass_and_returns_to_colour() {
        let mut lights = Lights::default();
        let mut s = Sound { kick: 1.0, ..bass_only() };
        let flash = lights.ring(&s, true, &red);
        assert_eq!(flash.into_iter().filter(|rgb| rgb_pwm(*rgb) == [255; 3]).count(), 2);
        s.beat = false;
        assert!(lights.ring(&s, false, &red).iter().all(|p| p[1] == 0.0));
        for _ in 0..8 {
            s.kick *= (-s.dt / 0.14).exp();
            lights.ring(&s, true, &red);
        }
        let after = lights.ring(&s, true, &red);
        assert!(after.iter().all(|p| p[1] == 0.0 && p[2] == 0.0));
        assert!(after.iter().any(|p| p[0] > 0.35));
    }

    #[test]
    fn each_attack_lights_its_band_and_sustained_notes_do_not_flicker() {
        for band in [0, 6, 10] {
            let mut lights = Lights::default();
            let mut s = Sound { loud: 0.8, dt: 1.0 / 60.0, ..Default::default() };
            let color = |pos: f64, _: f64| {
                let mut c = [0.0; 3];
                c[(pos * 3.0) as usize] = 1.0;
                c
            };
            s.bands[band] = 0.8;
            let onset = lights.ring(&s, false, &color);
            assert!(onset.iter().any(|p| p[band / 4] > 0.9));
            for _ in 0..120 { lights.ring(&s, false, &color); }
            let steady = lights.ring(&s, false, &color);
            assert!(steady[band * 2][band / 4] > 0.4);
            for _ in 0..60 { assert_eq!(lights.ring(&s, false, &color), steady); }
        }
    }

    #[test]
    fn sensitivity_and_smoothness_calm_the_ring() {
        let top = |frames: &[Sound], feel: MusicFeel| {
            let mut lights = Lights::default();
            let mut peak = 0.0f64;
            for s in frames {
                for p in lights.ring_with(s, false, &red, feel) {
                    peak = peak.max(p[0]);
                }
            }
            peak
        };
        // 120 BPM: удар раз в полсекунды, между ударами звук стихает.
        let frames: Vec<Sound> = (0..90).map(|i| {
            let beat = i % 30 == 0;
            Sound {
                bands: [if beat { 0.95 } else { 0.35 }; BANDS],
                loud: if beat { 0.9 } else { 0.4 },
                kick: if beat { 1.0 } else { 0.0 },
                beat,
                dt: 1.0 / 60.0,
                ..Default::default()
            }
        }).collect();
        let full = top(&frames, MusicFeel::default());
        let calm = top(&frames, MusicFeel::from_settings(40, 60));
        assert!(calm < full * 0.75, "чувствительность и плавность гасят вспышки: {full} → {calm}");
        // На первом кадре удара плавная вспышка разгорается, а не зажигается сразу.
        let hit = Sound { bands: [0.95; BANDS], loud: 0.9, kick: 1.0, beat: true, dt: 1.0 / 60.0, ..Default::default() };
        let mut instant = Lights::default();
        let mut soft = Lights::default();
        let feel = MusicFeel::from_settings(100, 80);
        let a = instant.ring_with(&hit, false, &red, MusicFeel::default()).iter().map(|p| p[0]).fold(0.0, f64::max);
        let b = soft.ring_with(&hit, false, &red, feel).iter().map(|p| p[0]).fold(0.0, f64::max);
        assert!(b < a * 0.5, "плавная вспышка мягче: {a} → {b}");
        for _ in 0..30 { soft.ring_with(&hit, false, &red, feel); }
        let glow = soft.ring_with(&hit, false, &red, feel).iter().map(|p| p[0]).fold(0.0, f64::max);
        assert!(glow > b, "плавная вспышка разгорается: {b} → {glow}");
    }

    #[test]
    fn fading_cover_never_turns_white_or_green_in_the_framebuffer() {
        let orange = [1.0, 96.0 / 255.0, 24.0 / 255.0];
        assert_eq!(rgb_pwm(scale(orange, 0.05)), [1, 0, 0]);
        assert_eq!(rgb_pwm([0.05; 3]), [1; 3]);
        assert_eq!(rgb_pwm([0.0; 3]), [0; 3]);
        for i in 1..=1000 {
            let level = i as f64 / 1000.0;
            let [r, g, b] = rgb_pwm(scale(orange, level));
            assert!(r == 0 || (r > g && g >= b));
            assert_eq!(r, gamma_brightness(level, 255) as u8);
            for (channel, ratio) in [(g, orange[1]), (b, orange[2])] {
                assert!((f64::from(channel) - f64::from(r) * ratio.powf(2.2)).abs() <= 0.5);
            }
        }
    }

    #[test]
    fn cover_drops_use_only_real_anchors_for_every_band() {
        let mut look = MusicLook {
            colors: [[1.0, 0.3, 0.1], [1.0, 0.4, 0.1], [0.2, 0.1, 1.0]],
            count: 3, brightness: 100, ring_enabled: true, mode: MusicLedMode::CoverThree,
            display: PluginDisplayMode::Off, alice_preset: AliceSpectrum::Ball,
            sensitivity: 100, smoothness: 0,
        };
        for count in 1..=3 {
            look.count = count;
            for i in 0..BANDS {
                let pos = band_position(i);
                assert_eq!(look.cover_color(pos), look.colors[(i / 4).min(count - 1)]);
            }
            assert_eq!(look.cover_color(1.0), look.colors[count - 1]);
            assert_eq!(look.cover_color(0.0), look.colors[0]);
        }
    }

    #[test]
    fn rgb_follows_frequency_at_every_position_in_the_wave() {
        for i in 0..RING {
            for band in 0..BANDS {
                let pos = band_position(band);
                let rgb = frequency_color(pos, 0.0, i as f64 / RING as f64);
                assert!(hue_gap(hue_of(rgb).unwrap(), 265.0 * pos) <= 17.0);
            }
        }
        let mut rhythm = Rhythm { phase: 0.4 };
        rhythm.advance(&Sound { dt: 0.1, ..Sound::default() });
        assert_eq!(rhythm.phase, 0.4);
    }

    #[test]
    fn rgb_circle_turns_faster_on_beats() {
        let mut quiet = Rhythm::default();
        let mut loud = Rhythm::default();
        let mut sound = bass_only();
        sound.kick = 0.0;
        quiet.advance(&sound);
        sound.kick = 1.0;
        loud.advance(&sound);
        assert!(loud.phase > quiet.phase && quiet.phase > 0.0);
    }

    #[test]
    fn eye_preview_uses_selected_face_and_returns_after_three_seconds() {
        let small = Clip::eye_preview(true, 1.0);
        let big = Clip::eye_preview(false, 1.0);
        for clip in [&small, &big] {
            assert_eq!(clip.duration(), Duration::from_secs(3));
            assert!(clip.frames.windows(2).any(|p| p[0] != p[1]));
        }
        assert!(small.frames[FPS as usize][7..21].iter().any(|&v| v > 40));
        assert!(big.frames[FPS as usize][7..21].iter().all(|&v| v == 0));
    }

    fn settle(style: PluginDisplayMode, sound: &Sound) -> Frame {
        let mut eq = Equalizer::default();
        let mut frame = [0; SEGMENTS.len()];
        for _ in 0..30 {
            frame = eq.frame(style, sound);
        }
        frame
    }

    #[test]
    fn equalizer_uses_only_horizontal_lines_and_degree_for_bass() {
        let horizontal: Vec<usize> = (0..4).flat_map(|d| [d * 7, d * 7 + 3, d * 7 + 6]).chain(28..34).collect();
        for style in [PluginDisplayMode::Bars] {
            let mut sound = bass_only();
            sound.bands = [1.0; BANDS];
            sound.hats = 1.0;
            let frame = settle(style, &sound);
            for (i, &v) in frame.iter().enumerate() {
                if !horizontal.contains(&i) && i != DEGREE {
                    assert_eq!(v, 0, "{style:?}: сегмент {} не горизонтальный", SEGMENTS[i]);
                }
            }
            assert!(horizontal.iter().all(|&i| frame[i] > 0));
            assert!(frame[DEGREE] > 80);
            sound.kick = 0.0;
            assert_eq!(settle(style, &sound)[DEGREE], 0, "градус — только бас");
        }
        let frame = settle(PluginDisplayMode::Bars, &bass_only());
        assert!([0, 3, 6].iter().all(|&s| frame[s] > 0), "первая цифра — бас, полный столбик");
        assert!([21, 24, 27].iter().all(|&s| frame[s] == 0), "верхов нет — там темно");
        let mut treble = Sound { dt: 1.0 / 60.0, ..Sound::default() };
        treble.bands[10] = 1.0;
        treble.bands[11] = 0.8;
        let frame = settle(PluginDisplayMode::Bars, &treble);
        assert!([21, 24, 27].iter().all(|&s| frame[s] > 0), "правая цифра — верха, тоже полный столбик");
        let mut low = bass_only();
        low.kick = 0.0;
        low.bands[0] = 0.3;
        low.bands[1] = 0.3;
        let frame = settle(PluginDisplayMode::Bars, &low);
        assert!(frame[3] > 0 && frame[0] == 0, "низкий столбик: нижняя полоса есть, верхней нет");
        assert!(settle(PluginDisplayMode::Off, &bass_only()).iter().all(|&v| v == 0));
    }

    #[test]
    fn volume_number_sits_right_when_louder_and_left_when_quieter() {
        let right = number_frame(35, true, 100);
        // «3» на третьей цифре, «5» на четвёртой
        assert!(right[14] == 100 && right[14 + 6] == 100 && right[14 + 4] == 0, "3 справа");
        assert!(right[21] == 100 && right[21 + 1] == 0 && right[21 + 5] == 100, "5 справа");
        assert!(right[..14].iter().all(|&v| v == 0));
        let left = number_frame(35, false, 100);
        assert!(left[0] == 100 && left[7] == 100 && left[14..].iter().all(|&v| v == 0));
        let hundred = number_frame(100, true, 100);
        assert!(hundred[7 + 1] == 100 && hundred[..7].iter().all(|&v| v == 0), "100 — три цифры справа");
    }

    #[test]
    fn neighbouring_columns_are_never_the_same() {
        let mut eq = Equalizer::default();
        let mut sound = Sound { dt: 1.0 / 60.0, ..Sound::default() };
        sound.bands = [0.6; BANDS];
        for _ in 0..30 {
            let frame = eq.frame(PluginDisplayMode::Bars, &sound);
            let columns: Vec<[u8; 3]> = [0usize, 1, 2, 3, 4, 5].iter().map(|&k| {
                let rows = match k {
                    0 => [3, 6, 0],
                    1 => [10, 13, 7],
                    2 => [30, 32, 28],
                    3 => [31, 33, 29],
                    4 => [17, 20, 14],
                    _ => [24, 27, 21],
                };
                rows.map(|i| frame[i])
            }).collect();
            for pair in columns.windows(2) {
                assert_ne!(pair[0], pair[1], "соседние столбики одинаковые: {columns:?}");
            }
        }
        // в тишине все тёмные — это можно
        let silent = Sound { dt: 1.0 / 60.0, ..Sound::default() };
        let mut eq = Equalizer::default();
        assert!(eq.frame(PluginDisplayMode::Bars, &silent).iter().all(|&v| v == 0));
    }

    #[test]
    fn equalizer_bars_fall_smoothly_with_gravity_and_leave_a_cap() {
        let mut eq = Equalizer::default();
        let mut loud = bass_only();
        loud.kick = 0.0;
        loud.bands = [1.0; BANDS];
        for _ in 0..30 {
            eq.frame(PluginDisplayMode::Bars, &loud);
        }
        let silent = Sound { dt: 1.0 / 60.0, ..Sound::default() };
        let mut heights = vec![];
        let mut capped = false;
        for _ in 0..90 {
            let frame = eq.frame(PluginDisplayMode::Bars, &silent);
            heights.push(eq.height[2]);
            capped |= frame[14] > 0 && frame[14 + 3] == 0;
        }
        // падает не скачком: первые кадры медленно, потом быстрее
        let steps: Vec<f64> = heights.windows(2).map(|w| w[0] - w[1]).collect();
        assert!(steps[0] < 0.01 && steps[10] > steps[1], "{:?}", &steps[..12]);
        assert!(heights[3] > 0.95, "в первые кадры столбик ещё наверху");
        assert!(capped, "шапка пика висит над упавшим столбиком");
        assert!(heights[89] < 0.01, "в тишине всё гаснет");
    }

    #[test]
    fn saved_event_clips_compile_and_reject_bad_frames() {
        let ok = SavedClip { frames: vec![vec![0; 45], vec![100; 45]], repeat: true, smooth: true };
        let event = ok.compile().unwrap();
        assert!(event.repeat);
        assert_eq!(event.clip.duration(), Duration::from_secs_f64(2.0 / 30.0));
        assert!(SavedClip { frames: vec![vec![0; 44]], repeat: false, smooth: false }.compile().is_none());
        assert!(event_known("home_on") && !event_known("../settings"));
    }

    #[test]
    fn wave_lights_each_digit_in_order() {
        let animation = Animation { pattern: Pattern::Wave, period_ms: 1000, width: 15, brightness: 100, reverse: false };
        for digit in 0..4 {
            let time = (digit as f64 + 0.5) / 4.0;
            assert!((animation.intensity(digit, 0, time) - 1.0).abs() < 1e-8);
            assert_eq!(animation.intensity((digit + 1) % 4, 0, time), 0.0);
        }
    }

    #[test]
    fn clip_validates_all_segments_and_uses_thirty_frames_per_second() {
        assert!(Clip::from_frames(vec![vec![0; 44]]).is_none());
        assert!(Clip::from_frames(vec![vec![101; 45]]).is_none());
        let clip = Clip::from_frames(vec![vec![0; 45]; 30]).unwrap();
        assert_eq!(clip.duration(), Duration::from_secs(1));
        assert_eq!(clip.frame_index(Duration::from_millis(33)), 0);
        assert_eq!(clip.frame_index(Duration::from_millis(34)), 1);
        assert_eq!(clip.frame_index(Duration::from_millis(1000)), 0);
    }

    #[test]
    fn interpolates_in_place_in_time_and_only_blends_across_a_loop_when_repeating() {
        for repeat in [false, true] {
            let clip = Clip::from_frames(vec![vec![0; 45], vec![100; 45]]).unwrap();
            let duration = clip.duration();
            let clip = clip.interpolate(repeat);
            assert_eq!(clip.duration(), duration);
            for (ms, expected) in [(0, 0), (17, 50), (34, 100), (51, if repeat { 50 } else { 100 })] {
                assert_eq!(clip.frames[clip.frame_index(Duration::from_millis(ms))], [expected; 45]);
            }
        }
    }
}
