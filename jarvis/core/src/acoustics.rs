//! Near-field room compensation for Jarvis music. Never boost a null.
use crate::{
    mp3_stream::{mini1_helper, output_command},
    web::{App, bad, reply},
};
use axum::{extract::State, http::StatusCode, response::Response};
use std::{process::Stdio, time::Duration};
use tokio::io::AsyncWriteExt;
pub const BANDS: [f32; 7] = [100., 200., 400., 800., 1600., 3200., 6400.];
pub type RoomEq = [i64; BANDS.len()];

pub fn band_count(model: &str) -> usize {
    if model == "station3" { BANDS.len() } else { 5 }
}

pub fn visible(eq: &RoomEq) -> &[i64] {
    &eq[..band_count(crate::hardware::station_model().id)]
}

static MEASURING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn probe(rate: usize, count: usize) -> Vec<i16> {
    let n = rate * 3 / 2;
    (0..n)
        .map(|i| {
            let envelope = (i.min(n - i) as f32 / (rate as f32 * 0.08)).min(1.0);
            let x = std::f32::consts::TAU * i as f32 / rate as f32;
            // Three nearby tones in each band reduce the influence of narrow nulls.
            let mut sample = 0.;
            for (k, f) in BANDS.into_iter().take(count).enumerate() {
                for (j, delta) in [-10., 0., 10.].into_iter().enumerate() {
                    let idx = (k * 3 + j) as f32;
                    sample += (x * (f + delta) + 0.37 * idx * idx).sin();
                }
            }
            // Сохраняем верхнюю границу амплитуды прежних 15 тонов.
            (sample * envelope * (5100. / (3 * count) as f32)) as i16
        })
        .collect()
}
fn levels(pcm: &[i16], count: usize) -> Vec<f64> {
    BANDS[..count].iter().map(|&f| {
        let mut amps = [-10., 0., 10.].map(|d| {
            let c = 2. * (std::f64::consts::TAU * (f as f64 + d) / 16000.).cos();
            let (mut a, mut b) = (0., 0.);
            for &v in pcm {
                (a, b) = (v as f64 + c * a - b, a);
            }
            (a * a + b * b - c * a * b).max(0.).sqrt() / pcm.len().max(1) as f64
        });
        amps.sort_by(f64::total_cmp);
        amps[1]
    }).collect()
}
/// Итог замера: поправка и уровни, по которым она посчитана (дБ, полосы как в `BANDS`).
#[derive(Debug, PartialEq, serde::Serialize)]
struct Measured {
    eq: Vec<i64>,
    levels_db: Vec<f64>,
    noise_db: Vec<f64>,
    median_db: f64,
}

fn estimate(count: usize, noise: &[i16], pcm: &[i16]) -> Result<Measured, &'static str> {
    if pcm.len() < 16000 || pcm.iter().filter(|v| v.unsigned_abs() > 32000).count() > 8 {
        return Err("Не удалось измерить звук. Попробуйте уменьшить громкость.");
    }
    let floor = levels(noise, count);
    let mut windows: Vec<_> = pcm.chunks_exact(3200).map(|x| levels(x, count)).collect();
    windows.sort_by(|a, b| b.iter().sum::<f64>().total_cmp(&a.iter().sum()));
    let mut result = vec![0.; count];
    for i in 0..count {
        let mut a = [windows[0][i], windows[1][i], windows[2][i], windows[3][i]];
        a.sort_by(f64::total_cmp);
        if a[1] < floor[i].max(1.) * 3.0 || a[3] > a[1] * 2.2 {
            return Err("Слишком тихо или шумно. Закройте окна и повторите при средней громкости.");
        }
        result[i] = 20. * a[1].log10();
    }
    let mut sorted = result.clone();
    sorted.sort_by(f64::total_cmp);
    let median = sorted[count/2];
    let short = |v: f64| (v * 10.).round() / 10.;
    Ok(Measured {
        eq: result.iter().map(|&v| (-(v - median - 2.) * 0.65).round().clamp(-6., 0.) as i64).collect(),
        levels_db: result.into_iter().map(short).collect(),
        noise_db: floor.into_iter().map(|v| short(20. * v.max(1e-3).log10())).collect(),
        median_db: short(median),
    })
}

pub async fn measure(State(app): State<App>) -> Response {
    let Ok(_lock) = MEASURING.try_lock() else {
        return bad("Измерение уже идёт");
    };
    let e = &app.engine;
    let busy = || {
        e.talking()
            || e.player.playing()
            || e.music_playing()
            || e.timers.is_ringing()
            || e.is_alarm_streaming()
            || e.is_alarm_previewing()
            || crate::multiroom::receiving()
    };
    if busy() {
        return bad("Остановите музыку и дождитесь тишины");
    }
    if e.mic.is_muted() {
        return bad("Включите микрофон для измерения");
    }
    let start = e.raw_mic.count();
    tokio::time::sleep(Duration::from_millis(480)).await;
    if e.raw_mic.count().saturating_sub(start) < 6400 {
        let msg = if app.store.with(|s| s.standalone_no_alice) {
            "Нет прямого сигнала микрофона. На этой колонке доступна ручная настройка."
        } else {
            "Нет прямого сигнала микрофона. Если вы только что обновились, перезагрузите колонку — или настройте эквалайзер вручную."
        };
        return bad(msg);
    }
    let noise = e.raw_mic.recent(6400);
    if busy() || e.mic.is_muted() {
        return bad("Измерение прервано");
    }
    let helper = mini1_helper(&app.data_dir);
    let channels = if helper.is_some() { 1 } else { 2 };
    let count = band_count(crate::hardware::station_model().id);
    let bands = &BANDS[..count];
    let bytes: Vec<u8> = probe(48000, count)
        .into_iter()
        .flat_map(|x| std::iter::repeat_n(x.to_le_bytes(), channels).flatten())
        .collect();
    let Ok(mut child) = output_command(helper.as_deref())
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    else {
        return bad("Не удалось запустить тестовый звук");
    };
    let cursor = e.raw_mic.count();
    let play = async {
        let mut pipe = child.stdin.take()?;
        pipe.write_all(&bytes).await.ok()?;
        drop(pipe);
        child.wait().await.ok()?.success().then_some(())
    };
    let guard = async {
        while !busy() && !e.mic.is_muted() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::select! {
        _=guard=>return bad("Измерение прервано"),
        result=tokio::time::timeout(Duration::from_secs(4),play)=>if !matches!(result,Ok(Some(()))){return bad("Не удалось воспроизвести сигнал")},
    }
    if busy() || e.mic.is_muted() {
        return bad("Измерение прервано");
    }
    let n = e.raw_mic.count().saturating_sub(cursor).min(48000);
    match estimate(count, &noise, &e.raw_mic.recent(n as usize)) {
        Ok(measured) => {
            log::info!(
                "акустика комнаты: полосы {bands:?} Гц, уровни {:?} дБ, шум {:?} дБ, медиана {} дБ, поправка {:?} дБ",
                measured.levels_db, measured.noise_db, measured.median_db, measured.eq
            );
            reply(StatusCode::OK, serde_json::json!(measured))
        }
        Err(msg) => {
            log::info!("акустика комнаты: замер не получился: {msg}");
            bad(msg)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orion_room_upgrade() {
        let settings: crate::settings::Settings = serde_json::from_str(
            r#"{"room_eq":[-1,-2,-3,-4,-5]}"#
        ).unwrap();
        assert_eq!(settings.room_bands(), [-1,-2,-3,-4,-5,0,0]);
        for model in ["station2", "midi", "mini3", "unknown"] {
            let count = band_count(model);
            assert_eq!(count, 5);
            let m = estimate(count, &[0; 6400], &probe(16000, count)).unwrap();
            assert_eq!(m.eq, [0; 5]);
            assert_eq!(m.levels_db.len(), 5);
        }
        assert_eq!(band_count("station3"), 7);
        assert!(serde_json::from_str::<crate::settings::Settings>(r#"{"room_eq":[-1,-2]}"#).is_err());
    }

    #[test]
    fn orion_room_high_band_and_probe_level() {
        let mut pcm = probe(16000, 7);
        assert_eq!(BANDS.last(), Some(&6400.));
        assert!(pcm.iter().all(|v| v.unsigned_abs() <= 5100));
        for (i, sample) in pcm.iter_mut().enumerate() {
            for f in [6390., 6400., 6410.] {
                *sample += (1500. * (std::f32::consts::TAU * i as f32 * f / 16000.).sin()) as i16;
            }
        }
        let measured = estimate(7, &[0; 6400], &pcm).unwrap();
        assert!(*measured.eq.last().unwrap() < 0);
        assert!(measured.eq[..5].iter().all(|v| *v == 0));
    }
    #[test]
    fn neutral_loud_and_unusable_rooms() {
        let noise = vec![0; 6400];
        let mut x = probe(16000, 7);
        let flat = estimate(7, &noise, &x).unwrap();
        assert_eq!(flat.eq, RoomEq::default());
        assert!(flat.levels_db.iter().all(|v| (v - flat.median_db).abs() < 2.8), "{flat:?}");
        let answer = serde_json::json!(flat);
        assert_eq!(answer["eq"], serde_json::json!([0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(answer["levels_db"].as_array().map(Vec::len), Some(BANDS.len()));
        assert!(answer["noise_db"].is_array() && answer["median_db"].is_number());
        for (i, s) in x.iter_mut().enumerate() {
            for f in [190., 200., 210.] {
                *s += (1800. * (std::f32::consts::TAU * i as f32 * f / 16000.).sin()) as i16;
            }
        }
        let loud = estimate(7, &noise, &x).unwrap();
        assert!(loud.levels_db[1] > loud.median_db + 2.0);
        let eq = loud.eq;
        assert!(eq[1] <= -4 && eq.iter().all(|v| (-6..=0).contains(v)));
        assert!(estimate(7, &noise, &vec![0; 32000]).is_err());
        assert!(estimate(7, &noise, &vec![32767; 32000]).is_err());
    }
}
