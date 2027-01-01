//! Метки времени отклика: от активации до первого звука. Только лог (`⏱ +N мс …`), на работу не влияет.
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Дальше это уже не ответ на активацию, а посторонний запрос (чат панели, автоматика).
const MAX_AGE: Duration = Duration::from_secs(180);

static ANCHOR: Mutex<Option<Instant>> = Mutex::new(None);

/// Начало отсчёта (момент активации).
pub fn start(at: Instant) {
    *ANCHOR.lock().unwrap() = Some(at);
}

/// Сколько прошло с активации, если она была недавно.
pub fn age() -> Option<Duration> {
    let at = *ANCHOR.lock().unwrap();
    at.map(|at| at.elapsed()).filter(|age| *age < MAX_AGE)
}

/// Записать в лог, сколько прошло с активации.
pub fn mark(label: &str) {
    if let Some(age) = age() {
        log::info!("⏱ +{} мс {label}", age.as_millis());
    }
}

// GPT-Live uses concurrent socket, microphone and playback threads. Keep one
// monotonic timeline per live session. Never accept arbitrary provider strings.
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct Reply {
    first_text: bool,
    last_input: Option<Instant>,
    audio: Option<Instant>,
    played: Option<Instant>,
    received: u64,
    written: u64,
}

#[derive(Default)]
struct Counters {
    turn: u32,
    reply: Reply,
    sent: u64,
    padding: u64,
    last_sent: u64,
    vad_start: Option<Instant>,
    vad_end: Option<Instant>,
}

pub(crate) struct LiveTrace {
    id: u64,
    origin: Instant,
    state: Mutex<Counters>,
}

fn elapsed_ms(start: Option<Instant>, end: Instant) -> i64 {
    start
        .and_then(|t| end.checked_duration_since(t))
        .map_or(-1, |d| d.as_millis() as i64)
}

impl LiveTrace {
    pub fn new() -> Self {
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            origin: Instant::now(),
            state: Mutex::default(),
        }
    }

    pub fn mark(&self, event: &'static str) {
        self.emit(event, format_args!(""));
    }

    pub fn emit(&self, event: &'static str, values: std::fmt::Arguments<'_>) {
        log::info!(
            "⏱ Тайминг #{}-{} +{} мс | {event} {values}",
            std::process::id(),
            self.id,
            self.origin.elapsed().as_millis()
        );
    }

    pub fn activated(&self, wake: Instant) {
        self.emit(
            "от активации до открытия",
            format_args!("wake_to_open_ms={}", elapsed_ms(Some(wake), self.origin)),
        );
    }

    pub fn vad(&self, started: bool) {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        if started {
            state.vad_start = Some(now);
            state.vad_end = None;
            self.mark("начало речи (VAD)");
        } else {
            state.vad_end = Some(now);
            self.emit(
                "конец речи (VAD)",
                format_args!("segment_ms={}", elapsed_ms(state.vad_start.take(), now)),
            );
        }
    }

    // Count the original 16 kHz frames only after the transport accepted them.
    pub fn sent(&self, samples: usize, padding: bool) {
        let mut state = self.state.lock().unwrap();
        if state.sent == 0 {
            self.mark("первый пакет микрофона отправлен");
        }
        state.sent += samples as u64;
        if padding {
            state.padding += samples as u64;
        }
    }

    pub fn transcript(&self) {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        if state.reply.last_input.is_none() {
            self.emit(
                "первый фрагмент вопроса",
                format_args!("turn={}", state.turn + 1),
            );
        }
        state.reply.last_input = Some(now);
    }

    pub fn output_text(&self) {
        let mut state = self.state.lock().unwrap();
        if !state.reply.first_text {
            state.reply.first_text = true;
            self.emit(
                "первый текст ответа",
                format_args!("turn={}", state.turn + 1),
            );
        }
    }

    pub fn received(&self, samples: usize, audible: bool) {
        let mut state = self.state.lock().unwrap();
        if state.reply.received == 0 {
            self.emit("первый аудиопакет", format_args!("turn={}", state.turn + 1));
        }
        state.reply.received += samples as u64;
        if audible && state.reply.audio.is_none() {
            let now = Instant::now();
            state.reply.audio = Some(now);
            self.emit(
                "первый звук от модели",
                format_args!(
                    "turn={} from_transcript_ms={} from_vad_ms={}",
                    state.turn + 1,
                    elapsed_ms(state.reply.last_input, now),
                    elapsed_ms(state.vad_end, now)
                ),
            );
        }
    }

    pub fn player(&self, samples: usize, audible: bool, delay: Duration) {
        let mut state = self.state.lock().unwrap();
        state.reply.written += samples as u64;
        if audible && state.reply.played.is_none() {
            let now = Instant::now();
            state.reply.played = Some(now);
            self.emit(
                "первый звук передан плееру",
                format_args!(
                    "turn={} from_pcm_ms={} from_vad_ms={} sink_delay_ms={}",
                    state.turn + 1,
                    elapsed_ms(state.reply.audio, now),
                    elapsed_ms(state.vad_end, now),
                    delay.as_millis()
                ),
            );
        }
    }

    pub fn finish_turn(&self, input_chars: usize, output_chars: usize) {
        let mut state = self.state.lock().unwrap();
        state.turn += 1;
        // An overlapping new utterance may already have ended during playback.
        if state.reply.played.is_none() || state.vad_end <= state.reply.played {
            state.vad_end = None;
        }
        let sent = state.sent - state.last_sent;
        state.last_sent = state.sent;
        let r = std::mem::take(&mut state.reply);
        self.emit("итог реплики", format_args!(
            "turn={} input_chars={} output_chars={} stream_ms={} rx_ms={} player_ms={} played={}",
            state.turn, input_chars, output_chars, sent / 16, r.received / 16, r.written / 16, r.played.is_some()));
    }
}

impl Drop for LiveTrace {
    fn drop(&mut self) {
        let state = self.state.lock().unwrap();
        self.emit(
            "конец сессии",
            format_args!(
                "turns={} sent_ms={} padding_ms={}",
                state.turn,
                state.sent / 16,
                state.padding / 16
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_or_late_marker_is_not_zero_latency() {
        let now = Instant::now();
        assert_eq!(elapsed_ms(None, now), -1);
        assert_eq!(elapsed_ms(Some(now + Duration::from_millis(1)), now), -1);
        assert_eq!(elapsed_ms(Some(now), now + Duration::from_millis(72)), 72);
    }

    #[test]
    fn silence_and_followups_are_separate() {
        let trace = LiveTrace::new();
        trace.sent(640, true);
        trace.sent(1600, false);
        trace.transcript();
        trace.received(640, false);
        trace.player(640, false, Duration::ZERO);
        assert!(trace.state.lock().unwrap().reply.audio.is_none());
        trace.received(640, true);
        trace.player(640, true, Duration::ZERO);
        assert!(trace.state.lock().unwrap().reply.played.is_some());
        trace.finish_turn(5, 10);
        let state = trace.state.lock().unwrap();
        assert_eq!((state.turn, state.sent, state.padding), (1, 2240, 640));
        assert!(state.reply.played.is_none() && state.reply.last_input.is_none());
        assert_eq!(state.reply.received, 0);
    }
}
