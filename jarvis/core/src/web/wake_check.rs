//! Мастер «Подобрать слух»: колонка 3 секунды слушает одно «Джарвис», прогоняет запись через
//! отдельную копию встроенного детектора и отдаёт уверенность и громкость голоса.
//! Попытки хранит вкладка панели и присылает их с каждым замером: ядро ничего не копит.

use super::{App, bad, reply};
use crate::{engine::Engine, led::Mode, settings::MIC_GAIN_DB, timers::Timers, wake::Detector};
use axum::{
    Json,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const RATE: usize = 16_000;
/// Сколько слушаем: 3 секунды.
const LISTEN: usize = RATE * 3;
/// Жёсткий предел записи, даже если микрофон отдаёт кадры с запинками.
const DEADLINE: Duration = Duration::from_secs(4);
/// Тишина перед записью: детектору нужно время, чтобы набрать окно признаков.
const LEAD: usize = RATE * 2;
/// Тишина после записи: слово в самом конце тоже успеет досчитаться.
const TAIL: usize = RATE * 2 / 5;
const CHUNK: usize = 160;
/// Окно громкости голоса: 20 мс.
const WINDOW: usize = RATE / 50;
const FLOOR_DBFS: f32 = -96.0;

/// С какого числа попыток даём совет.
pub const MIN_ATTEMPTS: usize = 3;
/// Больше попыток не принимаем: старые отбрасываются.
const MAX_ATTEMPTS: usize = 10;
/// Запас в уровнях: советуем на один уровень выше того, с которого прошла самая слабая попытка.
/// Пороги моделей стоят неравномерно (0,995, 0,98, 0,96 …), поэтому запас в процентах уверенности
/// поднимал бы чувствительность даже при чётких попытках.
const MARGIN_LEVELS: i64 = 1;
/// Голос тише этого (громкость за 20 мс) — колонке не хватает усиления.
const QUIET_DBFS: f32 = -35.0;
/// Пик громче этого — голос почти перегружает микрофон.
const CLIP_DBFS: f32 = -3.0;
const GAIN_STEP: i64 = 6;
/// Без Алисы звук уже усилен обработкой: выше +12 дБ мастер не советует.
const NO_ALICE_GAIN_CAP: i64 = 12;
/// Выше этой чувствительности предупреждаем о ложных срабатываниях.
const HIGH_SENSITIVITY: i64 = 8;
/// Ниже обычной не советуем, даже если вблизи имя слышно с запасом: то же имя, сказанное тихо
/// или издалека, колонка перестала бы слышать.
const LOWEST_ADVICE: i64 = 5;

const ONLY_MAIN: &str = "Мастер пока подбирает слух только для имени «Джарвис». Назначьте его ассистенту и повторите";

pub fn routes() -> axum::Router<App> {
    use axum::routing::post;
    axum::Router::new()
        .route("/api/wake/probe", post(probe).layer(DefaultBodyLimit::max(4096)))
}

/// Одна попытка: уверенность встроенной модели и громкость голоса.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Attempt {
    pub peak: f32,
    pub level_dbfs: f32,
    pub peak_dbfs: f32,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ProbeInput {
    attempts: Vec<Attempt>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Advice {
    /// ok — подобрана чувствительность; louder / quieter — сначала поменять усиление; far — не хватает даже 10.
    pub kind: &'static str,
    pub sensitivity: i64,
    pub gain_db: i64,
    pub text: String,
}

/// Наименьшая чувствительность, с которой уверенность `prob` проходит порог (как в детекторе: не ниже порога).
pub fn wakes_from(thresholds: &[f32; 10], prob: f32) -> Option<i64> {
    if prob.is_nan() || prob <= 0.0 {
        return None;
    }
    thresholds.iter().position(|&t| t <= prob).map(|i| i as i64 + 1)
}

/// Совет по всем попыткам: какая чувствительность нужна с запасом и не поменять ли общее усиление.
pub fn advise(
    attempts: &[Attempt],
    thresholds: &[f32; 10],
    sensitivity: i64,
    gain_db: i64,
    gain_cap: i64,
) -> Option<Advice> {
    if attempts.len() < MIN_ATTEMPTS {
        return None;
    }
    let loudest = attempts.iter().map(|a| a.peak_dbfs).fold(FLOOR_DBFS, f32::max);
    if loudest > CLIP_DBFS && gain_db > MIC_GAIN_DB.0 {
        let gain = (gain_db - GAIN_STEP).max(MIC_GAIN_DB.0);
        return Some(Advice {
            kind: "quieter",
            sensitivity,
            gain_db: gain,
            text: format!("Голос почти перегружает микрофон: убавьте общее усиление до +{gain} дБ и повторите проверку"),
        });
    }
    let weakest = attempts.iter().copied().min_by(|a, b| a.peak.total_cmp(&b.peak))?;
    if let Some(needed) = wakes_from(thresholds, weakest.peak) {
        let level = (needed + MARGIN_LEVELS).clamp(LOWEST_ADVICE, 10);
        let mut text = if needed + MARGIN_LEVELS <= 10 {
            format!("Ставьте чувствительность {level}: все попытки проходят с запасом")
        } else {
            "Ставьте чувствительность 10: самая слабая попытка проходит только на ней, без запаса. Лучше подойти ближе или говорить чуть громче".to_string()
        };
        if needed + MARGIN_LEVELS < LOWEST_ADVICE {
            text.push_str(". Ниже не нужно: имя, сказанное тихо или издалека, будет слышно хуже");
        }
        if level > HIGH_SENSITIVITY {
            text.push_str(". Это высокая чувствительность: колонка может чаще откликаться на похожие слова");
        }
        return Some(Advice { kind: "ok", sensitivity: level, gain_db, text });
    }
    let cap = gain_cap.clamp(MIC_GAIN_DB.0, MIC_GAIN_DB.1);
    if weakest.level_dbfs < QUIET_DBFS && gain_db < cap {
        let gain = (gain_db + GAIN_STEP).min(cap);
        return Some(Advice {
            kind: "louder",
            sensitivity,
            gain_db: gain,
            text: format!("Даже на 10 слышно не всё, а голос доходит тихо: прибавьте общее усиление до +{gain} дБ и повторите проверку"),
        });
    }
    Some(Advice {
        kind: "far",
        sensitivity,
        gain_db,
        text: "Даже на 10 колонка узнаёт имя не во всех попытках. Подойдите ближе или говорите чуть громче и повторите проверку".into(),
    })
}

fn dbfs(amplitude: f64) -> f32 {
    if amplitude.is_nan() || amplitude <= 0.0 {
        return FLOOR_DBFS;
    }
    ((20.0 * (amplitude / 32768.0).log10()) as f32).clamp(FLOOR_DBFS, 0.0)
}

/// Громкость голоса: самое громкое окно 20 мс (RMS) и пик, оба в dBFS.
pub fn loudness(pcm: &[i16]) -> (f32, f32) {
    let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    let mut level = 0f64;
    for window in pcm.chunks_exact(WINDOW) {
        let sum: f64 = window.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        level = level.max(sum / WINDOW as f64);
    }
    (dbfs(level.sqrt()), dbfs(f64::from(peak)))
}

/// Наибольшая уверенность основного слова на записи.
fn score(det: &mut Detector, pcm: &[i16]) -> f32 {
    let silence = [0i16; CHUNK];
    let mut peak = 0f32;
    let mut feed = |chunk: &[i16]| {
        let _ = det.feed(chunk);
        peak = peak.max(det.default_prob());
    };
    for _ in 0..LEAD / CHUNK {
        feed(&silence);
    }
    for chunk in pcm.chunks(CHUNK) {
        feed(chunk);
    }
    for _ in 0..TAIL / CHUNK {
        feed(&silence);
    }
    if peak.is_finite() { peak.clamp(0.0, 1.0) } else { 0.0 }
}

/// Попытки из вкладки: только конечные числа в допустимых пределах и не больше последних девяти.
fn clean(list: Vec<Attempt>) -> Vec<Attempt> {
    let skip = list.len().saturating_sub(MAX_ATTEMPTS - 1);
    list.into_iter()
        .skip(skip)
        .filter(|a| a.peak.is_finite() && a.level_dbfs.is_finite() && a.peak_dbfs.is_finite())
        .map(|a| Attempt {
            peak: a.peak.clamp(0.0, 1.0),
            level_dbfs: a.level_dbfs.clamp(FLOOR_DBFS, 0.0),
            peak_dbfs: a.peak_dbfs.clamp(FLOOR_DBFS, 0.0),
        })
        .collect()
}

fn busy(engine: &Engine) -> Option<&'static str> {
    busy_reason(&engine.timers, engine.talking(), engine.player.playing() || engine.music.playing())
}

/// Любой звонок (будильник, таймер, напоминание) мешает замеру, даже если его можно выключить голосом.
fn busy_reason(timers: &Timers, talking: bool, playing: bool) -> Option<&'static str> {
    if timers.is_ringing() {
        return Some("Звонит будильник или таймер. Выключите его и повторите проверку");
    }
    if talking {
        return Some("Идёт разговор. Дождитесь, пока Джарвис закончит, и повторите проверку");
    }
    if playing {
        return Some("Играет музыка или звук. Остановите их: под музыку замер получится неточным");
    }
    None
}

/// 3 секунды с микрофона. Живое слово на это время выключено, чтобы не начался разговор.
fn record(engine: &Arc<Engine>) -> Result<Vec<i16>, String> {
    let _recording = engine.recording_word();
    engine.leds.show(Mode::Listening, "#2563eb", 65, Duration::from_secs(3));
    let (id, rx) = engine.mic.subscribe(64);
    let deadline = Instant::now() + DEADLINE;
    let mut pcm = Vec::with_capacity(LISTEN);
    let result = loop {
        if let Some(error) = busy(engine) {
            break Err(error.to_string());
        }
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break Err("Запись не завершилась. Повторите проверку".to_string());
        };
        let Ok(frame) = rx.recv_timeout(left) else {
            break Err("Микрофон не передал звук".to_string());
        };
        let n = frame.len().min(LISTEN - pcm.len());
        pcm.extend_from_slice(&frame[..n]);
        if pcm.len() >= LISTEN {
            break Ok(pcm);
        }
    };
    engine.mic.unsubscribe(id);
    // Кольцо звонка не гасим: будильник мог зазвонить посреди записи.
    if !engine.talking() && !engine.timers.is_ringing() {
        engine.leds.set(Mode::Off);
    }
    result
}

struct Measured {
    attempt: Attempt,
    thresholds: [f32; 10],
}

pub async fn probe(State(app): State<App>, Json(input): Json<ProbeInput>) -> Response {
    let mut attempts = clean(input.attempts);
    let Ok(guard) = app.wake_update.clone().try_lock_owned() else {
        return bad("Идёт другая запись или обучение слова. Попробуйте чуть позже");
    };
    if let Some(error) = busy(&app.engine) {
        return bad(error);
    }
    if !app.engine.mic.online() {
        return bad("Микрофон колонки недоступен");
    }
    if app.engine.mic.is_muted() {
        return bad("Микрофон выключен. Включите его и повторите проверку");
    }
    let engine = app.engine.clone();
    let data = app.data_dir.clone();
    let store = app.store.clone();
    let training = app.plugins.wake_training();
    let result = tokio::task::spawn_blocking(move || -> Result<Measured, String> {
        let _guard = guard;
        let mut det = crate::wake::load_detector(&data, &store, training).without_backup();
        let thresholds = det.default_thresholds().ok_or(ONLY_MAIN)?;
        let pcm = record(&engine)?;
        let peak = score(&mut det, &pcm);
        let (level_dbfs, peak_dbfs) = loudness(&pcm);
        Ok(Measured { attempt: Attempt { peak, level_dbfs, peak_dbfs }, thresholds })
    })
    .await;
    let measured = match result {
        Ok(Ok(measured)) => measured,
        Ok(Err(error)) => return bad(error),
        Err(_) => return bad("Проверка не завершилась"),
    };
    let Measured { attempt, thresholds } = measured;
    attempts.push(attempt);
    let sensitivity = app.store.wake_sensitivity();
    let gain_db = app.store.mic_gain_db();
    let gain_cap = if app.store.with(|s| s.standalone_no_alice) { NO_ALICE_GAIN_CAP } else { MIC_GAIN_DB.1 };
    log::info!(
        "слово активации: проверка слуха — уверенность {:.2}, голос {:.0} дБ, пик {:.0} дБ",
        attempt.peak, attempt.level_dbfs, attempt.peak_dbfs
    );
    reply(
        StatusCode::OK,
        json!({
            "attempt": attempt,
            "wakes_from": wakes_from(&thresholds, attempt.peak),
            "thresholds": thresholds,
            "sensitivity": sensitivity,
            "gain_db": gain_db,
            "advice": advise(&attempts, &thresholds, sensitivity, gain_db, gain_cap),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Как у моделей слова: чем выше чувствительность, тем ниже порог.
    const TH: [f32; 10] = [0.9, 0.85, 0.8, 0.75, 0.7, 0.6, 0.5, 0.4, 0.3, 0.2];

    fn tries(peaks: &[f32]) -> Vec<Attempt> {
        peaks.iter().map(|&peak| Attempt { peak, level_dbfs: -25.0, peak_dbfs: -12.0 }).collect()
    }

    #[test]
    fn no_advice_before_three_attempts() {
        assert_eq!(advise(&tries(&[0.99, 0.99]), &TH, 5, 0, 42), None);
        assert!(advise(&tries(&[0.99, 0.99, 0.99]), &TH, 5, 0, 42).is_some());
    }

    #[test]
    fn strong_attempts_never_go_below_the_usual_sensitivity() {
        // 0,98 проходит с уровня 1, но это имя, сказанное рядом: издалека оно слабее.
        let advice = advise(&tries(&[0.99, 0.98, 0.99]), &TH, 8, 6, 42).unwrap();
        assert_eq!((advice.kind, advice.sensitivity, advice.gain_db), ("ok", 5, 6));
        assert!(!advice.text.contains("высокая") && advice.text.contains("Ниже не нужно"));
        // Кому такой уровень и нужен, тому пояснение ни к чему: 0,76 проходит с уровня 4.
        let advice = advise(&tries(&[0.99, 0.76, 0.99]), &TH, 5, 6, 42).unwrap();
        assert_eq!(advice.sensitivity, 5);
        assert!(!advice.text.contains("Ниже не нужно"));
    }

    #[test]
    fn the_weakest_attempt_decides() {
        // 0,5 проходит с уровня 7 (порог 0,5), с запасом — 8.
        let advice = advise(&tries(&[0.99, 0.5, 0.95]), &TH, 5, 0, 42).unwrap();
        assert_eq!((advice.kind, advice.sensitivity), ("ok", 8));
        // 0,3 проходит с уровня 9, с запасом — 10, с предупреждением.
        let advice = advise(&tries(&[0.99, 0.3, 0.95]), &TH, 5, 0, 42).unwrap();
        assert_eq!((advice.kind, advice.sensitivity), ("ok", 10));
        assert!(advice.text.contains("высокая чувствительность"));
        assert!(advice.text.contains("с запасом"));
        // 0,2 проходит только на 10: запаса нет, и совет говорит об этом честно.
        let advice = advise(&tries(&[0.99, 0.2, 0.95]), &TH, 5, 0, 42).unwrap();
        assert_eq!((advice.kind, advice.sensitivity), ("ok", 10));
        assert!(advice.text.contains("без запаса"));
    }

    #[test]
    fn quiet_voice_that_misses_even_at_ten_asks_for_more_gain() {
        let mut list = tries(&[0.9, 0.9, 0.1]);
        list[2].level_dbfs = -45.0;
        let advice = advise(&list, &TH, 7, 12, 42).unwrap();
        assert_eq!((advice.kind, advice.sensitivity, advice.gain_db), ("louder", 7, 18));
        // Потолок общего усиления: 42 дБ.
        assert_eq!(advise(&list, &TH, 7, 39, 42).unwrap().gain_db, 42);
        // Без Алисы — не выше +12 дБ, а если уже столько, остаётся только подойти ближе.
        assert_eq!(advise(&list, &TH, 7, 9, 12).unwrap().gain_db, 12);
        assert_eq!(advise(&list, &TH, 7, 12, 12).unwrap().kind, "far");
        // Громкий голос, а имени не слышно: усиление не поможет.
        list[2].level_dbfs = -20.0;
        let advice = advise(&list, &TH, 7, 12, 42).unwrap();
        assert_eq!((advice.kind, advice.gain_db), ("far", 12));
    }

    #[test]
    fn overload_asks_for_less_gain_first() {
        let mut list = tries(&[0.99, 0.99, 0.99]);
        list[1].peak_dbfs = -1.0;
        let advice = advise(&list, &TH, 5, 12, 42).unwrap();
        assert_eq!((advice.kind, advice.sensitivity, advice.gain_db), ("quieter", 5, 6));
        assert_eq!(advise(&list, &TH, 5, 3, 42).unwrap().gain_db, 0);
        // Усиление уже на нуле: убавлять нечего, советуем чувствительность.
        assert_eq!(advise(&list, &TH, 5, 0, 42).unwrap().kind, "ok");
    }

    #[test]
    fn wakes_from_picks_the_lowest_level() {
        assert_eq!(wakes_from(&TH, 0.71), Some(5));
        assert_eq!(wakes_from(&TH, 0.95), Some(1));
        assert_eq!(wakes_from(&TH, 0.1), None);
        assert_eq!(wakes_from(&TH, 0.0), None);
        assert_eq!(wakes_from(&TH, f32::NAN), None);
        // Ровно на пороге — срабатывает, как в детекторе.
        assert_eq!(wakes_from(&TH, 0.7), Some(5));
    }

    /// Пороги основного слова встроенной модели, как их берёт проверка слуха.
    fn builtin_thresholds() -> [f32; 10] {
        let dir = std::env::temp_dir().join(format!("jarvis-wake-margin-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let thresholds = crate::wake::load_detector(&dir, &store, false).default_thresholds().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        thresholds
    }

    #[test]
    fn margin_is_counted_in_levels_on_the_builtin_model() {
        let th = builtin_thresholds();
        // Чёткие попытки 0,97–0,99 проходят уже на 5: совет не поднимает чувствительность выше 5.
        assert!(wakes_from(&th, 0.97).is_some_and(|level| level < 5), "{th:?}");
        let strong = advise(&tries(&[0.99, 0.97, 0.98]), &th, 5, 0, 42).unwrap();
        assert_eq!(strong.kind, "ok");
        assert!(strong.sensitivity <= 5, "{strong:?}, пороги {th:?}");
        // На Мини 2 по таким попыткам мастер советовал 4, и издалека колонка стала слышать имя хуже.
        assert_eq!((wakes_from(&th, 0.97), strong.sensitivity), (Some(3), 5));
        // Самая слабая попытка проходит лишь с 7: совет поднимает чувствительность выше 5, до 8.
        let weak_peak = (th[5] + th[6]) / 2.0;
        assert_eq!(wakes_from(&th, weak_peak), Some(7), "{th:?}");
        let weak = advise(&tries(&[0.99, weak_peak, 0.95]), &th, 5, 0, 42).unwrap();
        assert_eq!((weak.kind, weak.sensitivity), ("ok", 8));
    }

    #[test]
    fn any_ringing_signal_blocks_the_check() {
        use crate::timers::{Kind, Timers};
        let path = std::env::temp_dir().join(format!("jarvis-wake-check-timers-{}.json", crate::settings::rand_hex(6)));
        let timers = Timers::open(&path);
        assert_eq!(busy_reason(&timers, false, false), None);
        let now: jiff::Zoned = "2026-11-28T10:00:00+03:00[Europe/Moscow]".parse().unwrap();
        let at = now.timestamp().as_second();
        timers.try_add(Kind::Timer, at + 10, 10, "чай".into(), vec![]).unwrap();
        assert!(timers.check_due(at + 11, &now).is_some());
        // Таймер можно выключить голосом, но замер под звонок всё равно неверный.
        assert!(timers.ringing_dismiss_mode().is_some_and(|mode| mode.allows_voice()));
        assert!(busy_reason(&timers, false, false).is_some_and(|e| e.contains("Звонит")));
        assert!(timers.dismiss());
        assert_eq!(busy_reason(&timers, false, false), None);
        assert!(busy_reason(&timers, true, false).is_some_and(|e| e.contains("разговор")));
        assert!(busy_reason(&timers, false, true).is_some_and(|e| e.contains("музыка")));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn loudness_of_a_sine_matches_its_level() {
        // Синус 1 кГц с RMS −20 dBFS: амплитуда больше в √2 раз, пик ≈ −17 dBFS.
        let amplitude = 32768.0 * 10f64.powf(-20.0 / 20.0) * std::f64::consts::SQRT_2;
        let pcm: Vec<i16> = (0..RATE)
            .map(|i| (amplitude * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / RATE as f64).sin()) as i16)
            .collect();
        let (level, peak) = loudness(&pcm);
        assert!((level + 20.0).abs() < 0.5, "громкость {level}");
        assert!((peak + 17.0).abs() < 0.5, "пик {peak}");
        assert_eq!(loudness(&[0; 1000]), (FLOOR_DBFS, FLOOR_DBFS));
        assert_eq!(loudness(&[]), (FLOOR_DBFS, FLOOR_DBFS));
        assert_eq!(loudness(&[i16::MIN; WINDOW]).1, 0.0);
    }

    #[test]
    fn attempts_from_the_tab_are_bounded_and_clamped() {
        let list: Vec<Attempt> = (0..20)
            .map(|i| Attempt { peak: i as f32, level_dbfs: -200.0, peak_dbfs: 5.0 })
            .collect();
        let cleaned = clean(list);
        assert_eq!(cleaned.len(), MAX_ATTEMPTS - 1);
        assert!(cleaned.iter().all(|a| a.peak == 1.0 && a.level_dbfs == FLOOR_DBFS && a.peak_dbfs == 0.0));
        let input: ProbeInput = serde_json::from_str(r#"{"attempts":[{"peak":0.5}]}"#).unwrap();
        assert_eq!(clean(input.attempts), vec![Attempt { peak: 0.5, level_dbfs: 0.0, peak_dbfs: 0.0 }]);
        let empty: ProbeInput = serde_json::from_str("{}").unwrap();
        assert!(empty.attempts.is_empty());
    }

    #[test]
    fn score_reads_the_builtin_model_without_panicking() {
        let dir = std::env::temp_dir().join(format!("jarvis-wake-check-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let mut det = crate::wake::load_detector(&dir, &store, false);
        assert!(det.default_thresholds().is_some());
        let peak = score(&mut det, &vec![0; LISTEN]);
        assert!((0.0..=1.0).contains(&peak));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
