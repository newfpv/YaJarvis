//! A single authorised, short-lived measurement of the same frames as People.
use super::App;
use crate::{
    engine::{RATE, VOICE_MIN, VOICE_PEAK, VOICE_WINDOW, loud},
    led::Mode,
};
use axum::{body::Body, extract::State, response::Response};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const LENGTH: usize = RATE * 5;
const QUIET: usize = RATE;

fn db(value: f64) -> f64 {
    (20.0 * (value / 32768.0).log10()).max(-96.0)
}

fn peak(pcm: &[i16]) -> u16 {
    pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0)
}

fn rms(pcm: &[i16]) -> f64 {
    let energy = pcm.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>();
    db((energy / pcm.len().max(1) as f64).sqrt())
}

#[derive(Default)]
struct Gate {
    captured: usize,
    audible: usize,
}

impl Gate {
    fn push(&mut self, frame: &[i16]) {
        if self.captured >= VOICE_WINDOW {
            return;
        }
        if loud(frame) {
            self.audible += frame.len();
        } else if self.captured == 0 {
            return;
        }
        self.captured += frame.len();
    }
}

fn measure(app: &App, tx: &mpsc::Sender<Value>) -> Result<Value, &'static str> {
    let e = &app.engine;
    let check = || {
        if e.mic.is_muted() {
            return Err("Включите микрофоны на колонке.");
        }
        if e.mic.is_external_override() {
            return Err("Завершите разговор через телефон.");
        }
        if !e.mic.online() {
            return Err("Нет сигнала от микрофона колонки.");
        }
        if e.talking() || e.player.playing() || e.music.playing() {
            return Err("Остановите разговор или музыку и повторите проверку.");
        }
        Ok(())
    };
    let _lock = app
        .wake_update
        .clone()
        .try_lock_owned()
        .map_err(|_| "Идёт запись или обучение.")?;
    let _recording = e.try_recording().ok_or("Уже идёт запись.")?;
    check()?;
    let gain = app.store.mic_gain_db();
    let (id, rx) = e.mic.subscribe(64);
    e.leds
        .show(Mode::Listening, "#2563eb", 65, Duration::from_secs(8));
    let result = (|| {
        let mut pcm = Vec::with_capacity(LENGTH);
        let mut gate = Gate::default();
        let deadline = Instant::now() + Duration::from_secs(7);
        let mut last = 0;
        let mut background_hit = false;
        while pcm.len() < LENGTH {
            if tx.is_closed() {
                return Err("Проверка остановлена.");
            }
            if Instant::now() >= deadline {
                return Err("Микрофон не передал пять секунд звука.");
            }
            let Ok(frame) = rx.recv_timeout(Duration::from_millis(150)) else {
                continue;
            };
            check()?;
            if app.store.mic_gain_db() != gain {
                return Err("Усиление изменилось. Повторите проверку.");
            }
            let chunk = &frame[..frame.len().min(LENGTH - pcm.len())];
            let split = QUIET.saturating_sub(pcm.len()).min(chunk.len());
            background_hit |= loud(&chunk[..split]);
            gate.push(&chunk[split..]);
            pcm.extend_from_slice(chunk);
            if pcm.len() - last >= RATE / 12 || pcm.len() == LENGTH {
                let level = db(peak(&pcm[last..]) as f64);
                let _ = tx.try_send(json!({"ms":pcm.len()*1000/RATE,"level":level,
                    "threshold":db(VOICE_PEAK as f64),"audible":gate.audible*1000/RATE}));
                last = pcm.len();
            }
        }
        let speech = &pcm[QUIET..];
        Ok(
            json!({"wav":STANDARD.encode(crate::classic_voice::wav(&pcm)),
            "gain":gain, "noise":rms(&pcm[..QUIET]),"voice":rms(speech),
            "peak":db(peak(speech) as f64),"overload":peak(&pcm)>=32760,
            "background_hit":background_hit,"passed":gate.audible>=VOICE_MIN,
            "audible":gate.audible*1000/RATE, "required":VOICE_MIN*1000/RATE}),
        )
    })();
    e.mic.unsubscribe(id);
    if !e.talking() {
        e.leds.set(Mode::Off);
    }
    result
}

pub(super) async fn start(State(app): State<App>) -> Response {
    let (tx, rx) = mpsc::channel(12);
    tokio::task::spawn_blocking(move || {
        let end = measure(&app, &tx).unwrap_or_else(|message| json!({"error":message}));
        let _ = tx.blocking_send(end);
    });
    let lines = futures_util::stream::unfold(rx, |mut rx| async move {
        let event = rx.recv().await?;
        Some((Ok::<_, std::convert::Infallible>(format!("{event}\n")), rx))
    });
    Response::builder()
        .header("Content-Type", "application/x-ndjson")
        .header("Cache-Control", "private, no-store")
        .header("X-Accel-Buffering", "no")
        .body(Body::from_stream(lines))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_people_threshold_and_duration() {
        let mut gate = Gate::default();
        for _ in 0..100 {
            gate.push(&[600; 320]);
        }
        assert_eq!(gate.captured, 0);
        for _ in 0..24 {
            gate.push(&[-601; 320]);
        }
        assert!(gate.audible < VOICE_MIN);
        gate.push(&[601; 320]);
        assert_eq!(gate.audible, VOICE_MIN);
    }
    #[test]
    fn window_starts_at_first_loud_frame() {
        let mut gate = Gate::default();
        gate.push(&[700; 320]);
        for _ in 0..124 {
            gate.push(&[0; 320]);
        }
        gate.push(&[800; 320]);
        assert_eq!(gate.audible, 320);
        assert_eq!(gate.captured, VOICE_WINDOW);
    }
    #[test]
    fn meter_handles_silence_and_negative_full_scale() {
        assert_eq!(rms(&[0; 320]), -96.0);
        assert_eq!(db(peak(&[i16::MIN]) as f64), 0.0);
        assert!((rms(&[16384; 320]) + 6.02).abs() < 0.01);
    }
}
