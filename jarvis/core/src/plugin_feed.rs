//! Музыка и подсветка для плагинов (#146): спектр, удары, цвета обложки, кольцо Миди.
//!
//! Ядро и так считает всё это для своей подсветки. Здесь только последний снимок: подсветка
//! публикует кадры, плагин читает готовое. Если подсветка музыки выключена, а плагин спрашивает,
//! спектр считается по запросу, не чаще одного раза за кадр.

use crate::led_midi::{LOGO, RING, Rgb};
use crate::music_meter::{BANDS, Meter, Sound};
use serde_json::{Value, json};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

/// Плагин спрашивал недавно: столько ещё считаем обложку и спектр для него.
const WANT_FOR: Duration = Duration::from_secs(5);
/// Кадр подсветки свежий: его и отдаём.
const FRESH: Duration = Duration::from_millis(80);
/// Свой расчёт спектра не чаще этого.
const OWN_FRAME: Duration = Duration::from_millis(25);

#[derive(Default)]
struct Feed {
    wanted_at: Option<Instant>,
    sound: Option<(Sound, Instant)>,
    beats: u64,
    leds: Option<([Rgb; RING], [Rgb; LOGO], Instant)>,
    cover: Vec<Rgb>,
    track: Option<Value>,
    own: Option<(Meter, Option<Instant>)>,
}

static FEED: Mutex<Option<Feed>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Feed) -> T) -> T {
    let mut g = FEED.lock().unwrap();
    f(g.get_or_insert_with(Feed::default))
}

/// Кто-то из плагинов недавно читал данные: стоит считать палитру обложки даже без подсветки.
pub fn wanted() -> bool {
    with(|f| f.wanted_at.is_some_and(|at| at.elapsed() < WANT_FOR))
}

/// Кадр спектра от подсветки Миди.
pub fn publish_sound(sound: &Sound) {
    with(|f| {
        if f.wanted_at.is_none_or(|at| at.elapsed() >= WANT_FOR) {
            return;
        }
        if sound.beat {
            f.beats += 1;
        }
        f.sound = Some((*sound, Instant::now()));
    })
}

/// Что сейчас горит на кольце и кнопке (линейные цвета после яркости).
pub fn publish_leds(ring: &[Rgb; RING], logo: &[Rgb; LOGO]) {
    with(|f| {
        if f.wanted_at.is_some_and(|at| at.elapsed() < WANT_FOR) {
            f.leds = Some((*ring, *logo, Instant::now()));
        }
    })
}

/// Цвета обложки текущего трека (sRGB 0..1), пусто — обложки нет.
pub fn publish_cover(colors: &[Rgb]) {
    with(|f| f.cover = colors.iter().take(3).copied().collect())
}

/// Что играет: `{playing, title, source}`.
pub fn publish_track(track: Value) {
    with(|f| f.track = Some(track))
}

fn byte(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Линейный цвет светодиода → sRGB 0..255, как его видит глаз.
fn led_rgb(c: &Rgb) -> Value {
    let [r, g, b] = c.map(|v| byte(v.max(0.0).powf(1.0 / 2.2)));
    json!({"r": r, "g": g, "b": b})
}

fn cover_rgb(c: &Rgb) -> Value {
    let [r, g, b] = c.map(byte);
    json!({"r": r, "g": g, "b": b})
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn spectrum_model_supported(linux: bool, model: &str) -> bool {
    linux && matches!(model, "midi" | "lite2")
}

/// Спектр есть только там, где ядро умеет читать микс колонки.
pub fn available() -> bool {
    spectrum_model_supported(cfg!(target_os = "linux"), crate::hardware::station_model().id)
}

/// Снимок для `jarvis.music.spectrum()` и `music.spectrum` у Rust-плагинов.
pub fn snapshot() -> Value {
    let available = available();
    with(|f| {
        let now = Instant::now();
        f.wanted_at = Some(now);
        let playing = f.track.as_ref().is_some_and(|t| t["playing"].as_bool() == Some(true));
        let fresh = f.sound.filter(|(_, at)| now.duration_since(*at) < FRESH).map(|(s, _)| s);
        let sound = match fresh {
            Some(s) => Some(s),
            None if available && playing => {
                let own = f.own.get_or_insert_with(|| (Meter::default(), None));
                if own.1.is_none_or(|at| now.duration_since(at) >= OWN_FRAME) {
                    own.1 = Some(now);
                    let s = own.0.frame(now);
                    if s.beat {
                        f.beats += 1;
                    }
                    f.sound = Some((s, now));
                }
                f.sound.map(|(s, _)| s)
            }
            None => None,
        };
        let sound = sound.unwrap_or_default();
        let bands: Vec<f64> = sound.bands.iter().copied().map(round3).collect();
        let peaks: Vec<f64> = sound.peaks.iter().copied().map(round3).collect();
        let bass = round3((sound.bands[0] + sound.bands[1] + sound.bands[2]) / 3.0);
        let leds = f.leds.filter(|(_, _, at)| now.duration_since(*at) < Duration::from_millis(500));
        json!({
            "available": available,
            "playing": playing,
            "bands": bands,
            "peaks": peaks,
            "bass": bass,
            "kick": round3(sound.kick),
            "beat": sound.beat,
            "beat_count": f.beats,
            "hats": round3(sound.hats),
            "level": round3(sound.loud),
            "tone": round3(sound.tone),
            "cover": f.cover.iter().map(cover_rgb).collect::<Vec<_>>(),
            "ring": leds.map_or(vec![], |(ring, _, _)| ring.iter().map(led_rgb).collect()),
            "logo": leds.map_or(vec![], |(_, logo, _)| logo.iter().map(led_rgb).collect()),
            "track": f.track.clone().unwrap_or_else(|| json!({"playing": false})),
            "bands_count": BANDS,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spectrum_is_enabled_for_midi_and_lite2_only_on_linux() {
        for model in ["midi", "lite2"] {
            assert!(spectrum_model_supported(true, model));
            assert!(!spectrum_model_supported(false, model));
        }
        for model in ["mini3pro", "station3", "lite", "unknown"] {
            assert!(!spectrum_model_supported(true, model));
        }
    }

    #[test]
    fn snapshot_has_stable_shape_and_marks_interest() {
        publish_track(json!({"playing": false, "title": "", "source": ""}));
        let s = snapshot();
        assert_eq!(s["bands"].as_array().unwrap().len(), BANDS);
        assert_eq!(s["peaks"].as_array().unwrap().len(), BANDS);
        assert!(s["cover"].is_array() && s["ring"].is_array() && s["logo"].is_array());
        assert!(wanted());
        let mut sound = Sound::default();
        sound.bands[0] = 0.9;
        sound.beat = true;
        publish_sound(&sound);
        publish_cover(&[[1.0, 0.5, 0.0]]);
        publish_leds(&[[1.0, 0.0, 0.0]; RING], &[[0.0; 3]; LOGO]);
        let s = snapshot();
        assert_eq!(s["bands"][0], 0.9);
        assert!(s["beat_count"].as_u64().unwrap() >= 1);
        assert_eq!(s["cover"][0], json!({"r": 255, "g": 128, "b": 0}));
        assert_eq!(s["ring"].as_array().unwrap().len(), RING);
        assert_eq!(s["ring"][0], json!({"r": 255, "g": 0, "b": 0}));
        publish_cover(&[]);
    }
}
