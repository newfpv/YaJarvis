use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Start,
    Pause,
    Resume,
    Reset,
    Status,
}

pub fn parse(text: &str, watch: Option<&Stopwatch>) -> Option<Action> {
    let cmd = crate::fastcmd::canon_name(text);
    let cmd = cmd.strip_prefix("джарвис ").unwrap_or(&cmd);
    let cmd = cmd.strip_suffix(" пожалуйста").unwrap_or(cmd);
    let cmd = cmd.strip_prefix("пожалуйста ").unwrap_or(cmd);
    Some(match cmd {
        "запусти секундомер"
        | "запускай секундомер"
        | "поставь секундомер"
        | "включи секундомер"
        | "засеки время"
        | "засеки"
        | "начни отсчет"
        | "запусти отсчет"
        | "включи отсчет"
        | "старт секундомера"
        | "секундомер старт" => Action::Start,
        "поставь секундомер на паузу"
        | "поставь на паузу секундомер"
        | "поставь отсчет на паузу"
        | "поставь на паузу отсчет"
        | "приостанови секундомер"
        | "секундомер пауза" => Action::Pause,
        "продолжи секундомер"
        | "возобнови секундомер"
        | "продолжай секундомер"
        | "продолжи отсчет"
        | "сними с паузы секундомер"
        | "сними секундомер с паузы" => Action::Resume,
        "останови секундомер"
        | "выключи секундомер"
        | "секундомер стоп"
        | "стоп секундомер"
        | "останови отсчет"
        | "сбрось секундомер"
        | "сбрось отсчет"
        | "обнули отсчет"
        | "обнули секундомер"
        | "сброс секундомера"
        | "секундомер сброс" => Action::Reset,
        "секундомер" | "покажи секундомер" => Action::Status,
        _ if asks_elapsed(cmd, watch) => Action::Status,
        _ => return None,
    })
}

fn asks_elapsed(cmd: &str, watch: Option<&Stopwatch>) -> bool {
    let mut question = cmd;
    while let Some((word, rest)) = question.split_once(' ') {
        if !matches!(
            word,
            "а" | "ну" | "так" | "скажи" | "посмотри" | "проверь" | "покажи" | "пожалуйста"
        ) {
            break;
        }
        question = rest;
    }
    if matches!(question, "что на секундомере" | "что показывает секундомер")
    {
        return true;
    }
    if let Some(rest) = question.strip_prefix("сколько ") {
        for subject in [
            "на секундомере",
            "по секундомеру",
            "с запуска секундомера",
            "секундомер",
        ] {
            if let Some((before, after)) = rest.split_once(subject)
                && (before.is_empty() || before.ends_with(' '))
                && (after.is_empty() || after.starts_with(' '))
                && before
                    .split_whitespace()
                    .chain(after.split_whitespace())
                    .all(|word| {
                        matches!(
                            word,
                            "сейчас"
                                | "уже"
                                | "времени"
                                | "секунд"
                                | "минут"
                                | "часов"
                                | "прошло"
                                | "прошла"
                                | "прошли"
                                | "идет"
                                | "натикало"
                                | "показывает"
                        )
                    })
            {
                return true;
            }
        }
    }
    watch.is_some_and(Stopwatch::active)
        && matches!(
            question,
            "сколько прошло"
                | "сколько уже прошло"
                | "сколько времени прошло"
                | "сколько прошло времени"
                | "сколько времени уже прошло"
                | "сколько уже времени прошло"
                | "сколько уже прошло времени"
                | "сколько секунд прошло"
                | "сколько минут прошло"
        )
}

#[derive(Default)]
struct State {
    started: Option<Instant>,
    accumulated: Duration,
    paused: Option<Instant>,
}

impl State {
    fn elapsed(&self, now: Instant) -> Duration {
        self.accumulated + self.started.map_or(Duration::ZERO, |start| now - start)
    }

    fn apply(&mut self, action: Action, now: Instant) -> String {
        match action {
            Action::Reset => {
                *self = Self::default();
                "Секундомер сброшен.".into()
            }
            Action::Start | Action::Resume if self.started.is_some() => {
                "Секундомер уже идёт.".into()
            }
            Action::Resume | Action::Pause | Action::Status
                if self.started.is_none() && self.paused.is_none() =>
            {
                "Секундомер не запущен.".into()
            }
            Action::Start | Action::Resume => {
                self.started = Some(now);
                if self.paused.take().is_some() {
                    "Продолжаю отсчёт.".into()
                } else {
                    "Секундомер запущен.".into()
                }
            }
            Action::Pause | Action::Status => {
                let elapsed = self.elapsed(now);
                if action == Action::Pause || self.paused.is_some() {
                    self.accumulated = elapsed;
                    self.started = None;
                    self.paused = Some(now);
                }
                let time = crate::timers::format_duration_spoken_ru(elapsed.as_secs() as i64);
                if self.paused.is_some() {
                    format!("Секундомер на паузе. {time}.")
                } else {
                    format!("На секундомере {time}.")
                }
            }
        }
    }

    fn digits(&self, now: Instant) -> Option<(u8, u8)> {
        if self.started.is_some()
            || self
                .paused
                .is_some_and(|at| now - at < Duration::from_secs(5))
        {
            Some(crate::led_midi::elapsed_digits(
                self.elapsed(now).as_secs_f64(),
            ))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Light {
    Running(Instant),
    Paused,
}

#[derive(Default)]
pub struct Stopwatch(Mutex<State>);

impl Stopwatch {
    pub fn command(&self, text: &str) -> Option<Action> {
        parse(text, Some(self))
    }

    pub fn active(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.started.is_some() || state.paused.is_some()
    }

    pub fn light(&self) -> Option<Light> {
        let state = self.0.lock().unwrap();
        if let Some(start) = state.started {
            Some(Light::Running(start - state.accumulated))
        } else {
            state.paused.map(|_| Light::Paused)
        }
    }

    pub fn paused_at(&self) -> Option<Instant> {
        self.0.lock().unwrap().paused
    }

    pub fn resume_paused(&self, expected: Option<Instant>) -> Option<String> {
        let mut state = self.0.lock().unwrap();
        let paused = state.paused?;
        if expected.is_some_and(|at| at != paused) {
            return None;
        }
        Some(state.apply(Action::Resume, Instant::now()))
    }

    pub fn pause_running(&self) -> Option<String> {
        let mut state = self.0.lock().unwrap();
        state.started?;
        Some(state.apply(Action::Pause, Instant::now()))
    }

    pub fn short_stop(&self, phrase: &str) -> Option<String> {
        let cmd = crate::fastcmd::canon_name(phrase);
        match cmd.strip_prefix("джарвис ").unwrap_or(&cmd) {
            "стоп" | "stop" | "остановись" => self.reset_active(),
            _ => None,
        }
    }

    pub fn reset_active(&self) -> Option<String> {
        let mut state = self.0.lock().unwrap();
        state.started.or(state.paused)?;
        Some(state.apply(Action::Reset, Instant::now()))
    }

    pub fn apply(&self, action: Action) -> String {
        self.0.lock().unwrap().apply(action, Instant::now())
    }

    pub fn digits(&self) -> Option<(u8, u8)> {
        self.0.lock().unwrap().digits(Instant::now())
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let state = self.0.lock().unwrap();
        serde_json::json!({
            "running": state.started.is_some(),
            "paused": state.paused.is_some(),
            "elapsed_ms": state.elapsed(Instant::now()).as_millis(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_keeps_the_position_across_a_pause() {
        let watch = Stopwatch::default();
        assert_eq!(watch.light(), None);
        watch.apply(Action::Start);
        watch.pause_running().unwrap();
        assert_eq!(watch.light(), Some(Light::Paused));
        watch.0.lock().unwrap().accumulated = Duration::from_secs(17);
        watch.resume_paused(None).unwrap();
        let Some(Light::Running(start)) = watch.light() else { panic!() };
        assert_eq!(start.elapsed().as_secs(), 17);
        watch.reset_active().unwrap();
        assert_eq!(watch.light(), None);
    }

    #[test]
    fn elapsed_question_uses_only_an_active_stopwatch() {
        let watch = Stopwatch::default();
        assert_eq!(watch.command("Сколько уже прошло?"), None);
        for text in [
            "Джарвис, сколько идёт секундомер?",
            "Джарвис, сколько уже секундомер идёт",
            "Джарвис, посмотри, сколько сейчас времени на секундомере прошло",
            "А проверь, сколько секундомер сейчас показывает",
            "Сколько уже прошло на секундомере?",
        ] {
            assert_eq!(watch.command(text), Some(Action::Status), "{text}");
        }
        watch.apply(Action::Start);
        for text in [
            "Скажи, сколько времени на секундомере?",
            "Сколько уже прошло",
            "Джарвис, сколько времени прошло?",
            "Скажи, сколько прошло времени",
            "А сколько уже прошло времени?",
            "Сколько времени уже прошло по секундомеру?",
        ] {
            assert_eq!(watch.command(text), Some(Action::Status), "{text}");
        }
        for text in [
            "Сколько времени?",
            "Сколько осталось на таймере?",
            "Сколько было на секундомере в прошлый раз?",
            "Сколько стоит секундомер?",
            "Сколько секундомер измеряет максимум?",
            "Сколько уже прошло с понедельника?",
            "Сколько прошло времени с начала фильма?",
        ] {
            assert_eq!(watch.command(text), None, "{text}");
        }
        watch.apply(Action::Pause);
        assert_eq!(watch.command("Сколько прошло?"), Some(Action::Status));
        watch.apply(Action::Reset);
        assert_eq!(watch.command("Сколько прошло?"), None);
    }

    #[test]
    fn stopwatch_voice_and_display() {
        let parse = |text| super::parse(text, None);
        let mut state = State::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        for text in [
            "Джарвис, запусти секундомер!",
            "Джарвис , запускай секундомер",
            "Джарвис , поставь секундомер",
        ] {
            assert_eq!(parse(text), Some(Action::Start), "{text}");
        }
        assert_eq!(parse("Джарвис, начни отсчёт"), Some(Action::Start));
        assert_eq!(parse("начни отсчет"), Some(Action::Start));
        assert_eq!(parse("Засеки время"), Some(Action::Start));
        assert_eq!(parse("засеки пять минут"), None);
        assert_eq!(parse("начни отсчёт на пять минут"), None);
        assert_eq!(
            parse("Джарвис. Поставь на паузу секундомер"),
            Some(Action::Pause)
        );
        assert_eq!(parse("Сбрось секундомер"), Some(Action::Reset));
        assert_eq!(parse("Сбрось отсчёт"), Some(Action::Reset));
        assert_eq!(parse("стоп секундомер"), Some(Action::Reset));
        assert_eq!(parse("секундомер стоп"), Some(Action::Reset));
        assert_eq!(parse("стоп"), None);
        assert_eq!(parse("не запускай секундомер"), None);
        assert_eq!(parse("останови таймер"), None);
        state.apply(parse("запусти секундомер").unwrap(), start);
        state.apply(Action::Start, at(10));
        let reply = state.apply(Action::Status, at(13));
        assert_eq!(reply, "На секундомере 13 секунд.");
        assert!(!crate::offline_voice::confirmed_action(&reply));
        assert_eq!(state.digits(at(65)), Some((1, 5)));
        state.apply(parse("поставь секундомер на паузу").unwrap(), at(65));
        assert_eq!(state.digits(at(69)), Some((1, 5)));
        assert_eq!(state.digits(at(70)), None);
        assert!(
            state
                .apply(parse("сколько на секундомере").unwrap(), at(80))
                .contains("1 минута 5 секунд")
        );
        state.apply(parse("продолжи секундомер").unwrap(), at(90));
        assert_eq!(state.digits(at(91)), Some((1, 6)));
        assert_eq!(state.digits(at(3625)), Some((1, 0)));
        state.apply(parse("останови секундомер").unwrap(), at(3626));
        assert_eq!(state.digits(at(3626)), None);
        assert_eq!(state.elapsed(at(3627)), Duration::ZERO);
    }
}
