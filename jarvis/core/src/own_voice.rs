//! Предохранитель самоперебивания. На незнакомой колонке эхоподавление может пропускать её же голос,
//! и ответы будут обрываться сами. Колонка считает такие обрывы и после третьего за сутки сама
//! отключает себе «Перебивать голосом» на время: «стоп» и имя при этом работают.

use crate::settings::write_atomic;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Mutex, atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering}},
    time::{Duration, Instant},
};

const DAY: i64 = 24 * 60 * 60;
const LIMIT: usize = 3;
/// Расшифровка опаздывает, но не больше чем на столько после того, как человек замолчал.
const WORDS_WAIT: Duration = Duration::from_secs(5);
/// Слова могли прийти чуть раньше обрыва: сервер прерывает ответ, уже начав расшифровку.
const WORDS_BEFORE: Duration = Duration::from_secs(1);
const LONGEST: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// До какого уровня колонка слышала сама себя, с запасом (см. `voice_input::OwnVoice`).
    level: f64,
    false_stops: Vec<i64>,
    paused_until: i64,
    pauses: u32,
}

struct Cut {
    at: Instant,
    /// Последний миг, когда детектор речи ещё слышал человека.
    heard: Instant,
}

#[derive(Default)]
struct State {
    saved: Saved,
    cut: Option<Cut>,
    excused: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Person,
    Itself,
    Paused,
}

pub struct Guard {
    path: PathBuf,
    st: Mutex<State>,
    waiting: AtomicBool,
    level: AtomicU64,
    paused_until: AtomicI64,
}

pub fn unix_now() -> i64 { jiff::Timestamp::now().as_second() }

impl Guard {
    pub fn load(path: PathBuf) -> Self {
        let saved: Saved = std::fs::read(&path).ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        Guard {
            path,
            waiting: AtomicBool::new(false),
            level: AtomicU64::new(saved.level.to_bits()),
            paused_until: AtomicI64::new(saved.paused_until),
            st: Mutex::new(State { saved, ..State::default() }),
        }
    }

    fn save(&self, saved: &Saved) {
        self.level.store(saved.level.to_bits(), Ordering::Relaxed);
        self.paused_until.store(saved.paused_until, Ordering::Relaxed);
        if let Ok(data) = serde_json::to_vec(saved)
            && let Err(e) = write_atomic(&self.path, &data, 0o600)
        {
            log::warn!("перебивание: не сохранил, чему научилась колонка: {e}");
        }
    }

    pub fn level(&self) -> f64 { f64::from_bits(self.level.load(Ordering::Relaxed)) }

    pub fn set_level(&self, level: f64) {
        let mut st = self.st.lock().unwrap();
        st.saved.level = level;
        self.save(&st.saved);
    }

    /// До какого времени «Перебивать голосом» выключено предохранителем.
    pub fn paused(&self, now: i64) -> Option<i64> {
        let until = self.paused_until.load(Ordering::Relaxed);
        // Часы колонки могли уехать: пауза длиннее недели — это не наша пауза.
        (now < until && until - now <= 7 * DAY).then_some(until)
    }

    /// Ответ прервали именем или кнопкой: ближайший обрыв не считаем.
    pub fn excuse(&self, now: Instant) {
        let mut st = self.st.lock().unwrap();
        st.excused = Some(now + Duration::from_millis(1500));
        st.cut = None;
        self.waiting.store(false, Ordering::Release);
    }

    /// Ответ оборвался, потому что кто-то вроде бы заговорил.
    pub fn cut(&self, now: Instant) {
        let mut st = self.st.lock().unwrap();
        if st.excused.is_some_and(|until| now < until) {
            return;
        }
        st.cut = Some(Cut { at: now, heard: now });
        self.waiting.store(true, Ordering::Release);
    }

    pub fn waiting(&self) -> bool { self.waiting.load(Ordering::Acquire) }

    /// `words`: сколько прошло с последних слов человека в расшифровке.
    pub fn watch(&self, now: Instant, unix: i64, human: bool, words: Duration) -> Option<Verdict> {
        let mut st = self.st.lock().unwrap();
        let cut = st.cut.as_mut()?;
        let passed = now.saturating_duration_since(cut.at);
        if words <= passed + WORDS_BEFORE {
            return Some(self.decide(&mut st, unix, true));
        }
        if human {
            cut.heard = now;
        }
        if passed > LONGEST {
            st.cut = None;
            self.waiting.store(false, Ordering::Release);
            return None;
        }
        (now.saturating_duration_since(cut.heard) >= WORDS_WAIT).then(|| self.decide(&mut st, unix, false))
    }

    /// Разговор закончился. Тишиной — значит, после обрыва так никто и не заговорил.
    pub fn ended(&self, reason: &str, unix: i64) {
        let mut st = self.st.lock().unwrap();
        if reason == "idle" && st.cut.is_some() {
            self.decide(&mut st, unix, false);
        }
        st.cut = None;
        self.waiting.store(false, Ordering::Release);
    }

    /// Человек сам включил или выключил «Перебивать голосом»: начинаем заново.
    pub fn reset(&self) {
        let mut st = self.st.lock().unwrap();
        st.cut = None;
        self.waiting.store(false, Ordering::Release);
        if st.saved != Saved::default() {
            st.saved = Saved::default();
            self.save(&st.saved);
        }
    }

    pub fn report(&self, now: i64) -> String {
        let st = self.st.lock().unwrap();
        let paused = self.paused(now).map_or("нет".into(), |until| format!("ещё {} мин", (until - now) / 60));
        format!("порог {:.0}, ложных обрывов {}, пауз {}, пауза: {paused}", st.saved.level, st.saved.false_stops.len(), st.saved.pauses)
    }

    fn decide(&self, st: &mut State, unix: i64, person: bool) -> Verdict {
        st.cut = None;
        self.waiting.store(false, Ordering::Release);
        let saved = &mut st.saved;
        let known = saved.false_stops.len();
        saved.false_stops.retain(|at| (0..DAY).contains(&(unix - at)));
        if person {
            if !saved.false_stops.is_empty() {
                saved.false_stops.remove(0);
            }
            if saved.false_stops.len() != known {
                self.save(saved);
            }
            return Verdict::Person;
        }
        saved.false_stops.push(unix);
        crate::health::self_stop();
        let count = saved.false_stops.len();
        let verdict = if count >= LIMIT {
            let days = if saved.pauses == 0 { 1 } else { 7 };
            saved.pauses += 1;
            saved.false_stops.clear();
            saved.paused_until = unix + days * DAY;
            log::warn!("перебивание: колонка {LIMIT} раза оборвала ответ сама. «Перебивать голосом» выключено на {} ч, «стоп» и имя работают", days * 24);
            Verdict::Paused
        } else {
            log::info!("перебивание: ответ оборвался, а слов не было ({count} из {LIMIT} за сутки)");
            Verdict::Itself
        };
        self.save(saved);
        verdict
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_798_540_000;
    const SILENT: Duration = Duration::MAX;

    fn guard(name: &str) -> Guard {
        let dir = std::env::temp_dir().join(format!("own-voice-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Guard::load(dir.join("own-voice.json"))
    }

    /// Обрыв в `unix`; через сколько мс пришли слова; сколько мс детектор речи слышал человека.
    fn cut(g: &Guard, unix: i64, words: Option<u64>, human: u64) -> Option<(u64, Verdict)> {
        let t0 = Instant::now();
        g.cut(t0);
        (0..1300u64).map(|i| i * 20).find_map(|ms| {
            let said = words.filter(|w| ms >= *w).map_or(SILENT, |w| Duration::from_millis(ms - w));
            g.watch(t0 + Duration::from_millis(ms), unix, ms < human, said).map(|v| (ms, v))
        })
    }

    #[test]
    fn three_false_stops_pause_barge_in() {
        let g = guard("three");
        assert_eq!(g.paused(NOW), None);
        assert_eq!(cut(&g, NOW, None, 0), Some((5000, Verdict::Itself)));
        assert_eq!(cut(&g, NOW + 60, None, 4000), Some((8980, Verdict::Itself)), "детектор речи ошибся: считаем с тишины");
        assert_eq!(g.paused(NOW + 60), None);
        assert_eq!(cut(&g, NOW + 120, None, 0).unwrap().1, Verdict::Paused);
        assert_eq!(g.paused(NOW + 121), Some(NOW + 120 + DAY));
        assert_eq!(g.paused(NOW + 121 + DAY), None, "через сутки пробуем снова");

        let later = NOW + 2 * DAY;
        for i in 0..3 { cut(&g, later + i, None, 0); }
        assert_eq!(g.paused(later + 3), Some(later + 2 + 7 * DAY), "второй раз на неделю");
        assert_eq!(g.paused(NOW - 30 * DAY), None, "неверные часы колонку не запирают");

        let g = guard("rare");
        for day in 0..6 { assert_eq!(cut(&g, NOW + day * DAY, None, 0).unwrap().1, Verdict::Itself, "раз в сутки — не повод"); }

        // Разговор закончился тишиной раньше срока: слов так и не было.
        let g = guard("idle");
        for _ in 0..3 { g.cut(Instant::now()); g.ended("idle", NOW); }
        assert!(g.paused(NOW).is_some());
    }

    #[test]
    fn real_interruptions_are_not_false_stops() {
        let g = guard("real");
        assert_eq!(cut(&g, NOW, Some(1200), 900), Some((1200, Verdict::Person)));
        assert_eq!(cut(&g, NOW, Some(9000), 8000), Some((9000, Verdict::Person)), "говорил долго, слова пришли в конце");
        let t0 = Instant::now();
        g.cut(t0);
        assert_eq!(g.watch(t0, NOW, false, Duration::from_millis(400)), Some(Verdict::Person), "слова пришли раньше обрыва");

        for reason in ["stop", "command", "error", "false_wake", "single_reply"] {
            for _ in 0..3 { g.cut(Instant::now()); assert!(g.waiting()); g.ended(reason, NOW); assert!(!g.waiting()); }
        }
        let t0 = Instant::now();
        g.excuse(t0);
        g.cut(t0 + Duration::from_millis(100));
        assert!(!g.waiting(), "ответ прервали именем");
        g.cut(t0 + Duration::from_secs(2));
        assert!(g.waiting());
        g.ended("stop", NOW);
        assert_eq!(g.paused(NOW), None);

        // Настоящий обрыв снимает один ложный.
        let g = guard("mixed");
        for i in 0..10 {
            assert_eq!(cut(&g, NOW + i, None, 0).unwrap().1, Verdict::Itself);
            assert_eq!(cut(&g, NOW + i, Some(500), 0).unwrap().1, Verdict::Person);
        }
        assert_eq!(cut(&g, NOW, None, 60_000), None, "двадцать секунд речи без слов: вывода нет");
        assert!(!g.waiting());
    }

    #[test]
    fn the_guard_survives_a_restart() {
        let g = guard("restart");
        g.set_level(333.0);
        cut(&g, NOW, None, 0);
        cut(&g, NOW, None, 0);
        let g = Guard::load(g.path.clone());
        assert_eq!(g.level(), 333.0);
        assert!(g.report(NOW).contains("порог 333, ложных обрывов 2"), "{}", g.report(NOW));
        assert_eq!(cut(&g, NOW + 5, None, 0).unwrap().1, Verdict::Paused);
        let g = Guard::load(g.path.clone());
        assert!(g.paused(NOW + 6).is_some());
        std::fs::write(&g.path, b"not json").unwrap();
        assert_eq!(Guard::load(g.path.clone()).paused(NOW), None);
    }

    #[test]
    fn turning_barge_in_on_again_resets_the_guard() {
        let g = guard("reset");
        g.set_level(400.0);
        for _ in 0..3 { cut(&g, NOW, None, 0); }
        assert!(g.paused(NOW).is_some());
        g.reset();
        assert_eq!((g.paused(NOW), g.level()), (None, 0.0));
        let g = Guard::load(g.path.clone());
        assert_eq!((g.paused(NOW), g.level()), (None, 0.0));
    }
}
