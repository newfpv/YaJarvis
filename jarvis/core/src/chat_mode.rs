//! Режим общения (#609): долгий разговор, в котором «Джарвис» говорят один раз. Паузы и рассуждения вслух
//! его не закрывают, а после команды или обрыва связи разговор открывается снова сам.
use crate::fastcmd::norm_text;
use std::{
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// Сколько обрывов подряд, без единого ответа модели между ними, ещё пробуем открыть разговор заново.
const MAX_DROPS: u32 = 3;
/// Модель молчит столько — разговаривают не с ней: телевизор или гости.
const UNANSWERED: Duration = Duration::from_secs(15 * 60);
/// Договорили столько назад, а ответа нет: связь зависла, открываем разговор заново.
const STUCK: Duration = Duration::from_secs(45);
const LONGEST: Duration = Duration::from_secs(2 * 3600);

#[derive(Default)]
struct State {
    /// Идёт обычный разговор. Вне его и в разговоре плагина включать режим некому и незачем: он достался бы следующему.
    open: bool,
    /// Режим просит кнопка: включится вместе с разговором, который она начнёт.
    armed: bool,
    on: Option<Instant>,
    /// Разговор закрылся так, что его надо продолжить; внутри — сколько подождать.
    again: Option<Duration>,
    drops: u32,
    /// Музыка играла ещё до режима: своей она разговору не конец.
    music: bool,
}

#[derive(Default)]
pub struct ChatMode(Mutex<State>);

impl ChatMode {
    pub fn on(&self) -> bool {
        self.0.lock().unwrap().on.is_some()
    }

    /// Начался обычный разговор.
    pub fn begin(&self, now: Instant, music: bool) {
        let mut s = self.0.lock().unwrap();
        let on = s.armed.then_some(now);
        *s = State { open: true, on, music, ..State::default() };
    }

    /// Разговор кончился совсем. `true` — режим был включён.
    pub fn finish(&self) -> bool {
        std::mem::take(&mut *self.0.lock().unwrap()).on.is_some()
    }

    /// Включить режим вместе со следующим разговором, `false` — передумали.
    pub fn arm(&self, armed: bool) {
        self.0.lock().unwrap().armed = armed;
    }

    /// Включить в идущем разговоре. `true` — режим только что включился.
    pub fn start(&self, now: Instant, music: bool) -> bool {
        let mut s = self.0.lock().unwrap();
        if !s.open || s.on.is_some() {
            return false;
        }
        *s = State { open: true, on: Some(now), music, ..State::default() };
        true
    }

    /// Выключить режим, разговор идёт дальше обычным.
    pub fn stop(&self) {
        let mut s = self.0.lock().unwrap();
        *s = State { open: s.open, ..State::default() };
    }

    /// Модель ответила: связь есть, счёт обрывов сначала.
    pub fn answered(&self) {
        self.0.lock().unwrap().drops = 0;
    }

    /// Разговор кончился, `reason` — как в событии `dialog.ended`. После команды и обрыва продолжим,
    /// всё остальное (стоп, тишина) режим заканчивает.
    pub fn ended(&self, reason: &str) {
        let mut s = self.0.lock().unwrap();
        if s.on.is_none() {
            return;
        }
        match reason {
            "command" => s.again = Some(Duration::ZERO),
            "error" if s.drops < MAX_DROPS => {
                s.again = Some(Duration::from_secs(1 << s.drops));
                s.drops += 1;
            }
            _ => *s = State { open: s.open, ..State::default() },
        }
    }

    /// Открывать ли разговор снова и через сколько.
    pub fn take_again(&self) -> Option<Duration> {
        self.0.lock().unwrap().again.take()
    }

    /// Музыку включили в самом режиме: слушать её и разговаривать сразу незачем.
    pub fn music_began(&self, playing: bool) -> bool {
        let s = self.0.lock().unwrap();
        s.on.is_some() && playing && !s.music
    }

    /// Пора закончить, хотя в комнате говорят. `silent` — сколько модель молчит.
    pub fn over(&self, now: Instant, silent: Duration) -> Option<&'static str> {
        let on = self.0.lock().unwrap().on?;
        if now.saturating_duration_since(on) >= LONGEST {
            Some("разговор идёт два часа")
        } else if silent >= UNANSWERED {
            Some("четверть часа говорят не с ним")
        } else {
            None
        }
    }
}

/// Человек договорил давно, а модель так и не ответила. `since_words` — от последних его слов,
/// `since_voice` — от последнего голоса модели, `None` — она ещё не говорила.
pub fn stuck(busy: bool, turn_complete: bool, user_turns: usize, since_words: Duration, since_voice: Option<Duration>) -> bool {
    !busy && !turn_complete && user_turns > 0 && since_words >= STUCK && since_words < Duration::MAX
        && since_voice.is_none_or(|voice| voice > since_words)
}

static START: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
    regex_lite::Regex::new(concat!(
        r"^(?:ну )?(?:",
        r"(?:включи |давай |начни )?режим (?:общения|разговора|беседы)",
        r"|(?:поговори|поболтай|пообщайся|побеседуй) со мной(?: (?:немного|просто так|о|об|обо|про|на) ?.*)?",
        r"|давай (?:просто |немного |с тобой )?(?:пообщаемся|поговорим|поболтаем|побеседуем|порассуждаем)",
        r"(?: (?:о|об|обо|про|на|немного|просто|вместе|с тобой)(?: .*)?)?",
        r")$"
    ))
    .unwrap()
});
static END: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
    regex_lite::Regex::new(concat!(
        r"^(?:ну |ладно |все )?(?:(?:выключи|закончи|заверши|останови) (?:режим (?:общения|разговора|беседы)|разговор|беседу)",
        r"|(?:давай )?(?:закончим|закругляемся)(?: разговор| беседу| на этом)?|конец разговора",
        r"|хватит (?:болтать|общаться|разговаривать)|пока|до свидания|спокойной ночи)(?: джарвис)?$"
    ))
    .unwrap()
});

/// «Давай пообщаемся», «режим общения», «поговори со мной о кино». «Давай поговорим позже» — наоборот.
pub fn starts(text: &str) -> bool {
    let text = norm_text(text);
    START.is_match(&text) && !text.split(' ').any(|word| matches!(word, "потом" | "позже" | "попозже" | "завтра" | "вечером" | "утром" | "не"))
}

/// Прощание. Слушать только в самом режиме: в обычном разговоре его решает модель.
pub fn ends(text: &str) -> bool {
    END.is_match(&norm_text(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn phrases_start_and_end_the_mode() {
        for text in ["Давай пообщаемся", "давай поговорим", "Ну давай поболтаем о космосе", "режим общения", "включи режим общения", "Поговори со мной", "поговори со мной про кино", "давай просто поговорим"] {
            assert!(starts(text), "{text}");
        }
        for text in ["давай поговорим потом", "давай завтра поговорим", "поговори с Алисой", "давай", "режим сна", "мы поговорим вечером", "давай поговорим завтра", "давай поговорим с тобой завтра", "давай поговорим немного позже"] {
            assert!(!starts(text), "{text}");
        }
        for text in ["Пока", "закончим разговор", "хватит болтать", "выключи режим общения", "ладно, до свидания", "Спокойной ночи, Джарвис"] {
            assert!(ends(text), "{text}");
        }
        for text in ["пока не знаю", "закончи таймер", "хватит музыки", "пока я думал, он ушёл"] {
            assert!(!ends(text), "{text}");
        }
    }

    #[test]
    fn a_command_and_a_drop_continue_the_talk_and_a_stop_ends_it() {
        let (mode, t) = (ChatMode::default(), Instant::now());
        mode.ended("command");
        assert_eq!(mode.take_again(), None, "режим не включали");
        assert!(!mode.start(t, false), "разговора нет: включать нечего");
        mode.begin(t, false);
        assert!(!mode.on());
        assert!(mode.start(t, false) && !mode.start(t, false));
        mode.ended("command");
        assert_eq!((mode.take_again(), mode.take_again()), (Some(S(0)), None));
        for wait in [1, 2, 4] {
            mode.ended("error");
            assert_eq!(mode.take_again(), Some(S(wait)));
        }
        mode.answered();
        mode.ended("error");
        assert_eq!(mode.take_again(), Some(S(1)), "после ответа попытки считаем заново");
        for reason in ["stop", "idle", "false_wake"] {
            mode.start(t, false);
            assert!(mode.on(), "разговор ещё идёт, режим можно включить снова");
            mode.ended(reason);
            assert!(!mode.on() && mode.take_again().is_none(), "{reason}");
        }
    }

    #[test]
    fn the_button_works_only_with_a_talk_it_has_begun() {
        let (mode, t) = (ChatMode::default(), Instant::now());
        mode.arm(true);
        assert!(!mode.on());
        mode.begin(t, false);
        assert!(mode.on() && mode.finish() && !mode.on());
        // Разговор не начался: следующий, обычный, режима не получит.
        mode.arm(true);
        mode.arm(false);
        mode.begin(t, false);
        assert!(!mode.on());
        mode.finish();
        assert!(!mode.start(t, false));
    }

    #[test]
    fn a_dead_link_does_not_restart_forever() {
        let mode = ChatMode::default();
        mode.begin(Instant::now(), false);
        mode.start(Instant::now(), false);
        let tries = std::iter::repeat_with(|| { mode.ended("error"); mode.take_again() }).take_while(Option::is_some).count();
        assert_eq!(tries, MAX_DROPS as usize);
        assert!(!mode.on());
    }

    #[test]
    fn a_television_does_not_keep_the_mode_on() {
        let (mode, t) = (ChatMode::default(), Instant::now());
        assert_eq!(mode.over(t, S(9999)), None);
        mode.begin(t, false);
        mode.start(t, false);
        assert_eq!(mode.over(t + S(600), S(60)), None);
        assert!(mode.over(t + S(1000), S(900)).is_some());
        assert!(mode.over(t + S(7200), S(1)).is_some());
        assert!(mode.music_began(true) && !mode.music_began(false));
        mode.stop();
        mode.start(t, true);
        assert!(!mode.music_began(true), "музыка играла и раньше");
    }

    #[test]
    fn a_long_monologue_is_not_a_dead_link() {
        assert!(!stuck(false, false, 1, S(1), Some(S(300))), "человек рассуждает вслух пять минут");
        assert!(!stuck(false, true, 1, S(120), Some(S(100))), "ответили, теперь оба молчат");
        assert!(!stuck(false, false, 0, Duration::MAX, None));
        assert!(!stuck(true, false, 1, S(60), None), "работает инструмент");
        assert!(stuck(false, false, 1, S(45), Some(S(80))));
    }
}
