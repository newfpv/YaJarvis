//! Pure rear-light renderer. No display, filesystem or device access.
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub type Frame = [[u8; 3]; 12];
pub type Frame24 = [[u8; 3]; 24];
/// Collapse each logical pair by averaging, without assuming physical geometry.
pub fn collapse24(f: &Frame24) -> Frame {
    std::array::from_fn(|z| {
        std::array::from_fn(|c| {
            ((u16::from(f[2 * z][c]) + u16::from(f[2 * z + 1][c]) + 1) / 2) as u8
        })
    })
}

/// Smooth music renderer shared by every custom animation. Brightness is a
/// continuous mix of band energy and level, with a soft kick accent on top;
/// motion only gently modulates that base. Nothing switches between on/off.
/// Logical ordering only: pixels 2*z and 2*z+1 correspond to zone z.
pub fn render24(s: &Settings, t: f64, audio: &Spectrum) -> Frame24 {
    let effective = s.effective(audio);
    if effective.scene != "music" || effective.music_shape == "legacy" {
        let f = render(s, t, audio);
        return std::array::from_fn(|i| f[i / 2]);
    }
    if !s.enabled || !t.is_finite() || t < 0. {
        return [[0; 3]; 24];
    }
    let colors: Vec<_> = s
        .music_anim_colors
        .iter()
        .filter_map(|c| rgb(c).ok())
        .collect();
    if colors.len() < 2 {
        return [[0; 3]; 24];
    }
    let phase = t * s.music_speed;
    let r = s.music_react;
    let gain = s.music_sensitivity.clamp(0., 1.);
    let energy_sync = s.music_sync == "energy";
    let beat = audio.kick.clamp(0., 1.);
    std::array::from_fn(|i| {
        let zone = i / 2;
        let x = i as f64 / 23.;
        let xz = zone as f64 / 12.;
        let pos = match s.music_shape.as_str() {
            "symmetry" => 1. - (2. * x - 1.).abs(),
            "solid" => 0.,
            _ => x,
        };
        let energy = (audio.bands[zone] * 0.6
            + audio.peaks[zone] * 0.12
            + audio.bass * 0.1 * (1. - xz)
            + audio.level * 0.12)
            .clamp(0., 1.);
        let motion = s.music_motion.as_str();
        // Gentle, continuous motion: never a square on/off step.
        let motion_gain = match motion {
            "wave" => 0.82 + 0.18 * (phase * 2. - xz * std::f64::consts::TAU).sin(),
            "breathe" => 0.82 + 0.18 * (phase * 2.).sin(),
            "flash" => 0.82 + 0.18 * (0.5 - 0.5 * (phase * 4.).cos()),
            _ => 1.,
        };
        let shifted = match motion {
            "flow" => (pos + phase * 0.1).rem_euclid(1.),
            "spectrum" => (pos + phase * 0.05 + 0.35 * r * energy).rem_euclid(1.),
            _ => pos,
        };
        let c = match s.music_shape.as_str() {
            "alternating" => {
                // Adjacent logical pixels share a zone, so collapsing preserves
                // alternating colors without asserting physical LED geometry.
                let offset = if motion == "flow" {
                    (phase * 1.2).floor().rem_euclid(colors.len() as f64) as usize
                } else {
                    0
                };
                colors[(zone + offset) % colors.len()]
            }
            "rainbow" => sample_palette(
                &[
                    [255, 0, 0],
                    [255, 255, 0],
                    [0, 255, 0],
                    [0, 255, 255],
                    [0, 0, 255],
                    [255, 0, 255],
                ],
                shifted,
            ),
            _ => {
                let u = shifted * (colors.len() - 1) as f64;
                let a = (u.floor() as usize).min(colors.len() - 2);
                let k = u - a as f64;
                std::array::from_fn(|j| {
                    (colors[a][j] as f64 * (1. - k) + colors[a + 1][j] as f64 * k).round() as u8
                })
            }
        };
        // "energy" matches the classic renderer; "beat" only accents hits more.
        let k_audio = energy * motion_gain + if energy_sync { 0.4 * beat } else { 0.55 * beat };
        let k = ((1. - r) * motion_gain + r * (k_audio * gain).clamp(0., 1.)).clamp(0., 1.);
        c.map(|v| {
            ((v as f64 / 255.).powf(s.gamma) * s.brightness * k * 255.)
                .round()
                .clamp(0., 255.) as u8
        })
    })
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Spectrum {
    pub available: bool,
    pub playing: bool,
    pub bands: [f64; 12],
    pub peaks: [f64; 12],
    pub bass: f64,
    pub kick: f64,
    pub level: f64,
    pub hats: f64,
    pub beat_count: u64,
    // Set only by the wire parser. A numeric zero is a valid counter baseline.
    #[serde(skip)]
    pub missing_beat_count: bool,
    pub cover: Vec<CoverColor>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CoverColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}
impl Spectrum {
    pub fn parse(v: &Value) -> Result<Self, String> {
        if !v["available"].is_boolean() || !v["playing"].is_boolean() {
            return Err("Спектр: отсутствуют available/playing".into());
        }
        let mut s: Self =
            serde_json::from_value(v.clone()).map_err(|_| "Некорректный спектр".to_string())?;
        s.missing_beat_count = v.get("beat_count").is_none();
        if s.bands
            .iter()
            .chain(s.peaks.iter())
            .chain([&s.bass, &s.kick, &s.level, &s.hats])
            .any(|v| !v.is_finite() || !(0. ..=1.).contains(v))
            || s.cover.len() > 3
        {
            return Err("Спектр вне диапазона".into());
        }
        Ok(s)
    }
}
#[derive(Clone, Copy)]
struct Beat {
    time: f64,
    tau: f64,
    level: f64,
}

#[derive(Default)]
pub struct Engine {
    pub(crate) settled: bool,
    last_count: Option<u64>,
    beat: Option<Beat>,
    last_t: Option<f64>,
    pulse: f64,
    previous: [[f64; 3]; 12],
    previous24: [[f64; 3]; 24],
}
impl Engine {
    pub fn frame24(&mut self, s: &Settings, t: f64, a: &Spectrum) -> Frame24 {
        let last = self.last_t;
        let effective = s.effective(a);
        if effective.scene != "music" || effective.music_shape == "legacy" {
            let old = self.frame(s, t, a);
            return std::array::from_fn(|i| old[i / 2]);
        }
        let dt = last.map(|v| (t - v).max(0.)).unwrap_or(0.);
        self.pulse *= (-dt / 0.18).exp();
        if s.enabled
            && effective.scene == "music"
            && a.playing
            && a.available
            && !a.missing_beat_count
        {
            if self.last_t.is_some_and(|last| t < last) {
                self.last_count = None;
            }
            if self.last_count.is_some_and(|n| a.beat_count > n) {
                self.pulse = 1.;
            }
            self.last_count = Some(a.beat_count);
        } else {
            self.pulse = 0.;
            // Counters from before a pause/API outage are not new beat edges.
            self.last_count = None;
        }
        self.last_t = Some(t);
        if !s.enabled || !t.is_finite() || t < 0. {
            self.previous24 = [[0.; 3]; 24];
            return [[0; 3]; 24];
        }
        let mut audio = a.clone();
        audio.kick = audio.kick.max(self.pulse);
        let target = render24(s, t, &audio);
        let alpha = if last.is_none() || s.music_smooth == 0. {
            1.
        } else {
            1. - (-dt / s.music_smooth.max(0.06)).exp()
        };
        for (i, pixel) in target.iter().enumerate() {
            for (j, value) in pixel.iter().enumerate() {
                self.previous24[i][j] += alpha * (f64::from(*value) - self.previous24[i][j]);
            }
        }
        self.previous24
            .map(|c| c.map(|v| v.round().clamp(0., 255.) as u8))
    }
    pub fn frame(&mut self, s: &Settings, t: f64, a: &Spectrum) -> Frame {
        let effective = s.effective(a);
        let s = &effective;
        if !t.is_finite() || t < 0. {
            *self = Self::default();
            return [[0; 3]; 12];
        }
        let dt = self.last_t.map(|v| (t - v).max(0.)).unwrap_or(0.);
        self.pulse *= (-dt / 0.18).exp();
        if s.enabled && s.scene == "music" && a.playing && a.available && !a.missing_beat_count {
            // Keep the legacy pulse independent of the beat-locked tail.
            if !s.beat_locked() || self.last_t.is_some_and(|last| t < last) {
                self.beat = None;
            } else {
                self.beat = match self.last_count {
                    Some(n) if a.beat_count > n => Some(Beat {
                        time: t,
                        tau: s.music_smooth.max(0.06),
                        level: a.level,
                    }),
                    Some(n) if a.beat_count == n => self.beat,
                    _ => None,
                };
            }
            if self.last_count.is_some_and(|n| a.beat_count > n) {
                self.pulse = 1.;
            }
            self.last_count = Some(a.beat_count);
        } else {
            self.pulse = 0.;
            // Counters from before a pause/API outage are not new beat edges.
            self.last_count = None;
            self.beat = None;
        }
        let first = self.last_t.is_none();
        self.last_t = Some(t);
        let mut a = a.clone();
        a.kick = a.kick.max(self.pulse);
        let target = render(s, t, &a);
        if !s.enabled || s.scene == "off" || !t.is_finite() {
            self.previous = [[0.; 3]; 12];
            self.settled = true;
            return [[0; 3]; 12];
        }
        let alpha = if first { 1. } else { 1. - (-dt / 0.12).exp() };
        for (i, pixel) in target.iter().enumerate() {
            for (j, v) in pixel.iter().enumerate() {
                self.previous[i][j] += alpha * (*v as f64 - self.previous[i][j]);
            }
        }
        let frame = self
            .previous
            .map(|c| c.map(|v| v.round().clamp(0., 255.) as u8));
        self.settled =
            frame == target && matches!(s.scene.as_str(), "static" | "palette" | "night");
        frame
    }
}
pub fn render(s: &Settings, t: f64, audio: &Spectrum) -> Frame {
    let effective = s.effective(audio);
    let s = &effective;
    if !s.enabled || s.scene == "off" || !t.is_finite() || t < 0. {
        return [[0; 3]; 12];
    }
    let p: Vec<[u8; 3]> = s.zones.iter().filter_map(|c| rgb(c).ok()).collect();
    if p.len() != 12 {
        return [[0; 3]; 12];
    }
    render_inner(s, t, audio, &p)
}

fn render_inner(s: &Settings, t: f64, audio: &Spectrum, p: &[[u8; 3]]) -> Frame {
    let mut f = [[0; 3]; 12];
    // A shared arbitrary modulo introduces discontinuities in candle/breathe.
    let phase = t * s.speed;
    for (i, pixel) in f.iter_mut().enumerate() {
        let x = i as f64 / 12.;
        let (c, k) = match s.scene.as_str() {
            "music" => {
                let cover: Vec<[u8; 3]> = audio.cover.iter().map(|c| [c.r, c.g, c.b]).collect();
                let custom: Vec<[u8; 3]> =
                    s.music_palette.iter().filter_map(|c| rgb(c).ok()).collect();
                let colors = if s.music_colors == "cover" && !cover.is_empty() {
                    &cover
                } else if s.music_colors == "custom" && !custom.is_empty() {
                    &custom
                } else {
                    p
                };
                let c = if s.music_colors == "warm" {
                    [255, 140, 45]
                } else {
                    sample_palette(colors, x)
                };
                (
                    c,
                    (0.6 * audio.bands[i]
                        + 0.12 * audio.peaks[i]
                        + 0.1 * audio.bass * (1. - x)
                        + 0.4 * audio.kick
                        + 0.12 * audio.level)
                        .clamp(0., 1.),
                )
            }
            "static" | "palette" => (p[i], 1.),
            "flow" => (sample_palette(p, x + phase * 0.06), 1.),
            "breathe" => (
                rgb(&s.color).unwrap_or([0; 3]),
                0.25 + 0.75 * (0.5 - 0.5 * (phase * 1.1).cos()),
            ),
            "candle" => {
                let seed = (s.seed % 100003) as f64 * 1.618;
                let v = 0.68
                    + 0.16 * (phase * 2.7 + seed + x).sin()
                    + 0.09 * (phase * 7.13 + seed * 0.73 + x * 3.).sin();
                ([255, 145, 42], v.clamp(0.35, 0.98))
            }
            "night" => ([255, 105, 22], 0.2),
            _ => (rgb(&s.color).unwrap_or([0; 3]), 1.),
        };
        *pixel = c.map(|v| {
            ((v as f64 / 255.).powf(s.gamma) * s.brightness * k * 255.)
                .round()
                .clamp(0., 255.) as u8
        });
    }
    f
}
fn sample_palette(p: &[[u8; 3]], x: f64) -> [u8; 3] {
    let u = x.rem_euclid(1.) * p.len() as f64;
    let a = u.floor() as usize % p.len();
    let b = (a + 1) % p.len();
    let k = u.fract();
    std::array::from_fn(|j| (p[a][j] as f64 * (1. - k) + p[b][j] as f64 * k).round() as u8)
}
pub fn encode_fb0(f: &Frame) -> [u8; 72] {
    let mut b = [0; 72];
    for (i, c) in f.iter().enumerate() {
        for (j, v) in [c[2], c[1], c[0]].into_iter().enumerate() {
            b[i * 6 + j * 2..i * 6 + j * 2 + 2].copy_from_slice(&(v as u16 * 2).to_le_bytes());
        }
    }
    b
}
pub const SCENES: &[&str] = &[
    "static", "palette", "candle", "breathe", "flow", "music", "off", "night",
];
const DEFAULT_PALETTE: [[u8; 3]; 3] = [[0xff, 0x70, 0x30], [0x60, 0x20, 0xc0], [0x00, 0x60, 0x80]];
pub fn default_zones() -> Vec<String> {
    gradient(&DEFAULT_PALETTE, 12)
        .iter()
        .map(|c| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
        .collect()
}
fn gradient(colors: &[[u8; 3]], n: usize) -> Vec<[u8; 3]> {
    if colors.len() == 1 || n <= 1 {
        return vec![colors[0]; n];
    }
    (0..n)
        .map(|i| {
            let t = i as f64 / (n - 1) as f64;
            let scaled = t * (colors.len() - 1) as f64;
            let seg = (scaled.floor() as usize).min(colors.len() - 2);
            let local = scaled - seg as f64;
            let (a, b) = (colors[seg], colors[seg + 1]);
            std::array::from_fn(|j| {
                (a[j] as f64 * (1. - local) + b[j] as f64 * local).round() as u8
            })
        })
        .collect()
}
fn serialize_zones<S: serde::Serializer>(zones: &[String], s: S) -> Result<S::Ok, S::Error> {
    let text = serde_json::to_string(zones).map_err(serde::ser::Error::custom)?;
    s.serialize_str(&text)
}
fn deserialize_zones<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Zones {
        Text(String),
        List(Vec<String>),
    }
    match Zones::deserialize(d)? {
        Zones::Text(text) => serde_json::from_str(&text).map_err(serde::de::Error::custom),
        Zones::List(list) => Ok(list),
    }
}
fn palette_colors(v: &Value) -> Result<Vec<[u8; 3]>, String> {
    let arr = if let Some(text) = v.as_str() {
        serde_json::from_str::<Value>(text)
            .map_err(|_| "Палитра должна быть JSON-массивом цветов".to_string())?
    } else {
        v.clone()
    };
    let list = arr
        .as_array()
        .ok_or_else(|| "Палитра должна быть массивом цветов".to_string())?;
    if list.is_empty() || list.len() > 12 {
        return Err("Цвета: от 1 до 12 значений #RRGGBB".into());
    }
    list.iter()
        .map(|c| {
            c.as_str()
                .ok_or_else(|| "Цвета: ожидается #RRGGBB".to_string())
                .and_then(rgb)
        })
        .collect()
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub auto_music: bool,
    pub scene: String,
    pub brightness: f64,
    pub speed: f64,
    pub gamma: f64,
    pub fps: u32,
    pub color: String,
    #[serde(
        serialize_with = "serialize_zones",
        deserialize_with = "deserialize_zones"
    )]
    pub zones: Vec<String>,
    pub idle_scene: String,
    pub seed: u64,
    pub music_colors: String,
    pub music_shape: String,
    pub independent_leds: bool,
    pub music_motion: String,
    #[serde(
        serialize_with = "serialize_zones",
        deserialize_with = "deserialize_zones"
    )]
    pub music_anim_colors: Vec<String>,
    pub music_sync: String,
    pub music_react: f64,
    pub music_speed: f64,
    pub music_sensitivity: f64,
    pub music_smooth: f64,
    #[serde(
        serialize_with = "serialize_zones",
        deserialize_with = "deserialize_zones"
    )]
    pub music_palette: Vec<String>,
    /// Legacy key accepted from old stored settings; ignored (no zone reversal).
    #[serde(rename = "flip", skip_serializing)]
    pub legacy_flip: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_music: true,
            scene: "candle".into(),
            brightness: 0.25,
            speed: 1.,
            gamma: 2.2,
            fps: 25,
            color: "#ff9b40".into(),
            zones: default_zones(),
            idle_scene: "candle".into(),
            seed: 1,
            music_colors: "palette".into(),
            music_shape: "legacy".into(),
            independent_leds: false,
            music_motion: "static".into(),
            music_anim_colors: vec!["#ff0080".into(), "#0000ff".into()],
            music_sync: "beat".into(),
            music_react: 1.,
            music_speed: 1.,
            music_sensitivity: 1.,
            music_smooth: 0.12,
            music_palette: vec!["#ff5a2a".into(), "#2a8cff".into(), "#7b2cff".into()],
            legacy_flip: false,
        }
    }
}
impl Settings {
    pub fn beat_locked(&self) -> bool {
        self.music_shape != "legacy" && self.music_react > 0.
    }
    pub fn effective_scene<'a>(&'a self, audio: &Spectrum) -> &'a str {
        if self.scene == "off" {
            return "off";
        }
        let active = audio.available && audio.playing;
        if active && self.auto_music {
            "music"
        } else if self.scene == "music" && !active {
            &self.idle_scene
        } else {
            &self.scene
        }
    }
    fn effective(&self, audio: &Spectrum) -> Self {
        let mut settings = self.clone();
        settings.scene = self.effective_scene(audio).into();
        settings.auto_music = false;
        settings
    }
    pub fn parse(v: &Value) -> Result<Self, String> {
        let mut v = v.clone();
        let obj = v
            .as_object_mut()
            .ok_or_else(|| "Некорректные поля настроек".to_string())?;
        let legacy_palette = obj.remove("palette");
        if !obj.contains_key("zones") {
            if let Some(palette) = legacy_palette {
                let zones = gradient(&palette_colors(&palette)?, 12);
                let zones: Vec<String> = zones
                    .iter()
                    .map(|c| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
                    .collect();
                obj.insert(
                    "zones".into(),
                    Value::String(
                        serde_json::to_string(&zones).map_err(|_| "Ошибка зон".to_string())?,
                    ),
                );
            }
        }
        let s: Self =
            serde_json::from_value(v).map_err(|_| "Некорректные поля настроек".to_string())?;
        if !(0. ..=1.).contains(&s.brightness)
            || !(0.05..=4.).contains(&s.speed)
            || !(1. ..=3.).contains(&s.gamma)
            || !(20..=30).contains(&s.fps)
        {
            return Err("Параметры вне допустимого диапазона".into());
        }
        if !SCENES.contains(&s.scene.as_str())
            || ![
                "off", "static", "palette", "candle", "breathe", "flow", "night",
            ]
            .contains(&s.idle_scene.as_str())
            || !["palette", "cover", "warm", "custom"].contains(&s.music_colors.as_str())
        {
            return Err("Неизвестная сцена или палитра".into());
        }
        if s.zones.len() != 12 || rgb(&s.color).is_err() || s.zones.iter().any(|c| rgb(c).is_err())
        {
            return Err("Зоны: ровно 12 значений #RRGGBB".into());
        }
        if ![
            "legacy",
            "gradient",
            "symmetry",
            "alternating",
            "rainbow",
            "solid",
        ]
        .contains(&s.music_shape.as_str())
            || !["static", "wave", "breathe", "flow", "flash", "spectrum"]
                .contains(&s.music_motion.as_str())
            || !(2..=4).contains(&s.music_anim_colors.len())
            || s.music_anim_colors.iter().any(|c| rgb(c).is_err())
            || !(0.05..=4.).contains(&s.music_speed)
            || !(0.0..=4.).contains(&s.music_sensitivity)
            || !matches!(s.music_sync.as_str(), "beat" | "energy")
            || !(0.0..=1.).contains(&s.music_react)
            || !(0.0..=1.).contains(&s.music_smooth)
        {
            return Err("Некорректные параметры анимации светомузыки".into());
        }
        if s.music_palette.is_empty()
            || s.music_palette.len() > 6
            || s.music_palette.iter().any(|c| rgb(c).is_err())
        {
            return Err("Цвета светомузыки: от 1 до 6 значений #RRGGBB".into());
        }
        Ok(s)
    }
}
pub fn rgb(s: &str) -> Result<[u8; 3], String> {
    if s.len() != 7 || !s.starts_with('#') || !s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit) {
        return Err("Ожидается #RRGGBB".into());
    }
    Ok([
        u8::from_str_radix(&s[1..3], 16).unwrap(),
        u8::from_str_radix(&s[3..5], 16).unwrap(),
        u8::from_str_radix(&s[5..7], 16).unwrap(),
    ])
}
#[cfg(test)]
mod auto_music;
#[cfg(test)]
mod beat_lock;
#[cfg(test)]
mod custom_animation;
#[cfg(test)]
mod music;
#[cfg(test)]
mod render;
#[cfg(test)]
mod settings;

#[cfg(test)]
mod parity_export {
    use super::*;
    use serde_json::{Map, Value, json};

    fn settings(v: Value) -> Settings {
        Settings::parse(&v).unwrap()
    }

    #[test]
    #[ignore]
    fn emit_ui_vectors() {
        let path = std::env::var("ORION_VECTORS_OUT").expect("ORION_VECTORS_OUT");
        let mut out = Map::new();
        let silent = Spectrum {
            available: true,
            playing: true,
            ..Default::default()
        };
        for shape in ["alternating", "symmetry"] {
            let s = settings(json!({
                "enabled": true, "scene": "music", "auto_music": false,
                "brightness": 1., "gamma": 1., "music_shape": shape,
                "music_motion": "static",
                "music_anim_colors": ["#00d9ff", "#ff25a8", "#35006d"],
                "music_react": 0.
            }));
            out.insert(shape.into(), json!(render24(&s, 0., &silent)));
        }
        for sync in ["beat", "energy"] {
            for (motion, react, kick) in [
                ("wave", 0.5, 0.4),
                ("breathe", 0.5, 0.4),
                ("wave", 1., 0.),
                ("wave", 1., 1.),
                ("breathe", 1., 1.),
                ("flash", 1., 0.),
                ("flash", 1., 1.),
                ("flow", 1., 1.),
                ("spectrum", 1., 1.),
                ("spectrum", 0., 1.),
                ("spectrum", 0.5, 0.),
                ("spectrum", 0.5, 1.),
                ("wave", 0., 1.),
            ] {
                let s = settings(json!({
                    "music_sync": sync, "enabled": true, "scene": "music",
                    "auto_music": false, "brightness": 0.7, "gamma": 2.2,
                    "music_shape": "gradient", "music_motion": motion,
                    "music_anim_colors": ["#ff0080", "#0022ff", "#10ff10"],
                    "music_speed": 1.3, "music_react": react,
                    "music_sensitivity": 1., "music_smooth": 0.
                }));
                let a = Spectrum {
                    available: true,
                    playing: true,
                    bands: std::array::from_fn(|i| 0.1 + i as f64 * 0.05),
                    peaks: std::array::from_fn(|i| 0.05 + i as f64 * 0.03),
                    bass: 0.4,
                    level: 0.5,
                    kick,
                    ..Default::default()
                };
                let key = format!("{sync}:{motion}:{react}:{kick}");
                out.insert(key, json!(collapse24(&render24(&s, 1.3, &a))));
            }
        }
        std::fs::write(
            path,
            serde_json::to_string_pretty(&Value::Object(out)).unwrap(),
        )
        .unwrap();
    }
}
