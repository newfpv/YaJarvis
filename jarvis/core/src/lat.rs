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
