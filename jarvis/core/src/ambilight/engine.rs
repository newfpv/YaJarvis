//! Pure rear-light renderer. No display, filesystem or device access.
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub type Frame = [[u8; 3]; 12];
#[cfg(test)]
pub fn render(s: &Settings, t: f64) -> Frame {
    render_music(s, t, None)
}

pub fn render_music(s: &Settings, t: f64, sound: Option<&crate::music_meter::Sound>) -> Frame {
    if !s.enabled || s.scene == "off" || !t.is_finite() || t < 0. {
        return [[0; 3]; 12];
    }
    if matches!(s.scene.as_str(), "spectrum" | "music" | "aurora" | "sunset" | "warm") {
        let tone = sound.map_or(0., |v| v.tone);
        return std::array::from_fn(|i| {
            let x = i as f64 / 12.;
            let energy = sound.map_or(0., |v| (v.loud + 0.5 * v.bands[i]).clamp(0., 1.));
            let (hue, level) = match s.scene.as_str() {
                "music" => {
                    let pulse = sound.map_or(0., |v| (0.42*v.loud + 0.36*v.bands[i] + 0.22*v.kick).clamp(0., 1.));
                    (t*s.speed*0.06 + x*0.19 + tone*0.08, 0.63 + 0.37*pulse)
                }
                "aurora" => (0.42 + x*0.34 + tone*0.1, 0.8 + energy*0.2),
                "sunset" => (0.82 + x*0.29 + tone*0.05, 0.8 + energy*0.2),
                "warm" => (0., 1.),
                _ => (x + tone*0.7, 0.68 + energy*0.32),
            };
            let rgb = if s.scene == "warm" { [1., 0.62, 0.28] } else { crate::led_midi::spectrum(hue) };
            rgb.map(|v| (v.powf(s.gamma)*level*s.brightness*255.).round() as u8)
        });
    }
    let p: Vec<_> = s.zones.iter().filter_map(|c| rgb(c).ok()).collect();
    if p.len() != 12 {
        return [[0; 3]; 12];
    }
    let mut f = [[0; 3]; 12];
    // A shared arbitrary modulo introduces discontinuities in candle/breathe.
    let phase = t * s.speed;
    for (i, pixel) in f.iter_mut().enumerate() {
        let x = i as f64 / 12.;
        let (c, k) = match s.scene.as_str() {
            "static" | "palette" => (p[i], 1.),
            "flow" => (sample_palette(&p, x + phase * 0.06), 1.),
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
    "static", "palette", "candle", "breathe", "flow", "off", "night", "music", "spectrum", "aurora", "sunset", "warm",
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
    pub seed: u64,
    /// Legacy key accepted from old stored settings; ignored (no zone reversal).
    #[serde(rename = "flip", skip_serializing)]
    pub legacy_flip: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            scene: "candle".into(),
            brightness: 0.25,
            speed: 1.,
            gamma: 2.2,
            fps: 25,
            color: "#ff9b40".into(),
            zones: default_zones(),
            seed: 1,
            legacy_flip: false,
        }
    }
}
impl Settings {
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
        if !SCENES.contains(&s.scene.as_str()) {
            return Err("Неизвестная сцена".into());
        }
        if s.zones.len() != 12 || rgb(&s.color).is_err() || s.zones.iter().any(|c| rgb(c).is_err())
        {
            return Err("Зоны: ровно 12 значений #RRGGBB".into());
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
mod static_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ambilight_static_validates_twelve_zones_and_applies_brightness() {
        let zones: Vec<_> = (0..12).map(|i| format!("#{:02x}4000", 2 * i)).collect();
        let mut patch =
            json!({"enabled":true,"scene":"static","zones":zones,"brightness":0.5,"gamma":1.0});
        let s = Settings::parse(&patch).unwrap();
        assert_eq!(render(&s, 2.), std::array::from_fn(|i| [i as u8, 32, 0]));
        patch["zones"] = json!(["#aabbcc"]);
        assert!(Settings::parse(&patch).is_err());
    }
}

#[test]
fn spectrum_and_music_follow_the_existing_meter() {
    let mut s = Settings { enabled: true, scene: "music".into(), ..Default::default() };
    let beat = crate::music_meter::Sound { loud: 1., kick: 1., ..Default::default() };
    assert_ne!(render(&s, 1.), render_music(&s, 1., Some(&beat)));
    let slow = render(&s, 1.);
    s.speed *= 2.;
    assert_ne!(slow, render(&s, 1.));
    s.scene = "spectrum".into();
    assert_ne!(slow, render(&s, 1.));
    assert_ne!(render(&s, 1.), render_music(&s, 1., Some(&beat)));
    s.enabled = false;
    assert_eq!(render_music(&s, 1., Some(&beat)), [[0;3];12]);
}
