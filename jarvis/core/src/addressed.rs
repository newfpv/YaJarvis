//! Позвали ассистента или говорят о нём: «Джарвис, включи свет» и «у Джарвиса глючит звук».
//! Распознаватель слова слышит имя и там и там, поэтому решают звук до имени и текст фразы.
use crate::audio::MIC_RATE;
use crate::fastcmd::{NAME_SURE, norm_text};

const FRAME: usize = MIC_RATE as usize / 50;
/// Ближе этого к срабатыванию — само имя.
const NAME_FRAMES: usize = 50;
/// Такая пауза отделяет имя от сказанного раньше: дальше начинается новая фраза.
const PAUSE_FRAMES: usize = 23;
/// Столько речи перед именем — уже фраза, а не «эй».
const SPEECH_FRAMES: usize = 12;

/// Имя прозвучало внутри фразы: сколько отсчётов с конца записи занимает эта фраза.
/// `None` — перед именем была пауза или слышен только фон заметно тише голоса.
pub fn phrase_before(preroll: &[i16]) -> Option<usize> {
    let rms: Vec<f64> = preroll
        .rchunks(FRAME)
        .filter(|f| f.len() == FRAME)
        .map(|f| (f.iter().map(|&v| f64::from(v) * f64::from(v)).sum::<f64>() / FRAME as f64).sqrt())
        .collect(); // rms[0] — последний кадр
    if rms.len() <= NAME_FRAMES {
        return None;
    }
    let share = |frames: &[f64], part: usize| {
        let mut sorted = frames.to_vec();
        sorted.sort_by(f64::total_cmp);
        sorted[(sorted.len() * part / 10).min(sorted.len() - 1)]
    };
    let (floor, voice) = (share(&rms, 1), share(&rms[..NAME_FRAMES], 9));
    // Тише пятой части голоса — фон, даже если это чужая речь из телевизора.
    let speech = (floor * 2.2).max(floor + 90.0).clamp(voice * 0.2, voice * 0.5);
    let (mut run, mut spoken, mut end) = (0, 0, rms.len());
    for (i, level) in rms.iter().enumerate().skip(NAME_FRAMES * 7 / 10) {
        if *level > speech {
            run = 0;
            spoken += usize::from(i >= NAME_FRAMES);
        } else {
            run += 1;
            if run == PAUSE_FRAMES {
                end = i + 1 - run;
                break;
            }
        }
    }
    (spoken >= SPEECH_FRAMES).then(|| ((end + 3) * FRAME).min(preroll.len()))
}

/// Перед именем была тишина: так зовут, а в чужом разговоре оно слышится посреди речи.
/// Сомнительное имя засчитывают сразу или на 0,6 с позже самого слова: пробуем и с этим хвостом, и без него.
pub fn after_silence(heard: &[i16]) -> bool {
    [0, MIC_RATE as usize * 3 / 5].iter().any(|&tail| phrase_before(&heard[..heard.len().saturating_sub(tail)]).is_none())
}

/// О ком фраза с именем.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// Зовут: «Джарвис, …», «включи свет, Джарвис».
    Called,
    /// Говорят о нём: «у Джарвиса», «Джарвис опять тупит».
    About,
    /// По тексту не понять — пусть решает модель, она слышит интонацию.
    Unclear,
}

/// С этих слов обращение только начинается: имя после них всё ещё первое.
const LEAD: &[&str] = &[
    "эй", "ей", "слушай", "послушай", "слышь", "так", "ну", "а", "и", "о", "ой", "ок", "окей", "привет", "алло",
    "хорошо", "спасибо", "да", "нет", "ладно", "пожалуйста", "стоп", "добрый", "доброе", "день", "вечер", "утро",
];
/// Предлоги: после них имя — не обращение, даже если расшифровка потеряла падеж.
const PREPOSITIONS: &[&str] = &["про", "о", "об", "обо", "у", "с", "со", "к", "ко", "от", "для", "без", "через"];
const POINTERS: &[&str] = &[
    "как", "типа", "будто", "словно", "чем", "этот", "наш", "ваш", "мой", "твой", "тот", "настоящий", "новый", "старый",
    "персонаж", "робот", "бот", "ассистент", "помощник", "дворецкий", "зовут", "звали", "называется", "назвали",
];
/// «Джарвис говорит»: к самому Джарвису обращаются на «ты», и глагол был бы другим.
const NOW: &[&str] = &[
    "говорит", "отвечает", "умеет", "понимает", "слышит", "тупит", "глючит", "реагирует", "управляет", "отзывается",
    "откликается", "молчит", "знает", "ошибается", "спрашивает", "болтает", "разговаривает", "срабатывает", "путает",
    "лагает", "виснет", "бесит", "помогает",
];
/// «Включил свет?» можно спросить и у него, поэтому прошедшее время считается только внутри фразы.
const PAST: &[&str] = &[
    "сказал", "говорил", "ответил", "отвечал", "включил", "выключил", "поставил", "сделал", "понял", "услышал",
    "слышал", "решил", "подумал", "завис", "тупил", "глючил", "управлял", "помогал", "помог", "реагировал",
    "отреагировал", "сработал", "написал", "показал", "рассказал", "спросил", "предложил", "нашел", "начал",
    "перестал", "стал", "молчал", "замолчал", "ошибся", "перепутал", "работал", "появился",
];
const FILLERS: &[&str] = &[
    "не", "уже", "опять", "снова", "тоже", "всегда", "вообще", "сам", "просто", "постоянно", "иногда", "вчера",
    "сегодня", "сейчас", "мне", "нам", "ему", "ей", "часто", "плохо", "хорошо", "все", "еще", "то",
];
const YOU: &[&str] = &["ты", "тебя", "тебе", "тобой"];
const REQUESTS: &[&str] = &[
    "включи", "включай", "выключи", "выключай", "поставь", "сделай", "скажи", "расскажи", "подскажи", "покажи",
    "найди", "напомни", "открой", "закрой", "останови", "переключи", "перемотай", "добавь", "запусти", "убавь",
    "прибавь", "ответь", "помоги", "переведи", "посчитай", "позвони", "напиши", "отправь", "проверь", "посмотри",
    "повтори", "продолжи", "продолжай", "давай", "спой", "сыграй", "запомни", "забудь", "отмени", "подключи",
    "отключи", "стоп", "хватит", "замолчи", "помолчи", "тихо", "тише", "громче", "дальше", "следующий", "пауза",
];

/// С этих слов после имени начинается вопрос.
const QUESTIONS: &[&str] = &[
    "что", "кто", "как", "какой", "какая", "какое", "какие", "сколько", "где", "когда", "куда", "откуда", "почему",
    "зачем", "чей", "который", "можешь", "можно", "есть", "будет", "это", "из",
];

/// О чём просят колонку одними словами: «погода на завтра», «таймер на пять минут».
const TOPICS: &[&str] = &[
    "погода", "погоду", "время", "курс", "новости", "таймер", "будильник", "напоминание", "музыка", "музыку", "песню",
    "радио", "громкость", "свет", "лампу", "расписание",
];

enum Form {
    /// «Джарвис»: так и зовут, и рассказывают.
    Plain,
    /// «Джарвиса», «Джарвису»: так не зовут.
    Other,
}

fn form(word: &str, name: &str, jarvis: bool) -> Option<Form> {
    let is_name = |w: &str| w == name || jarvis && NAME_SURE.iter().any(|s| w.contains(s)) && w.ends_with(['с', 'з', 's']);
    if is_name(word) {
        return Some(Form::Plain);
    }
    let stem = name.strip_suffix(['а', 'я']);
    let endings: &[&str] = if stem.is_some() {
        &["ы", "и", "е", "у", "ю", "ой", "ей", "ою"]
    } else {
        &["а", "у", "ом", "е", "ы", "ов", "ам", "ами", "ах"]
    };
    endings
        .iter()
        .filter_map(|end| word.strip_suffix(end))
        .any(|w| stem.map_or_else(|| is_name(w), |stem| w == stem))
        .then_some(Form::Other)
}

/// Похоже на просьбу или вопрос к нам: «какая погода», «включи свет», «ты слышишь?». «Жарко сегодня» — нет.
pub fn asks(text: &str) -> bool {
    text.contains('?') || norm_text(text).split_whitespace().take(4)
        .any(|w| REQUESTS.contains(&w) || QUESTIONS.contains(&w) || YOU.contains(&w) || TOPICS.contains(&w))
}

/// Есть ли в тексте имя, в любом падеже.
pub fn named(text: &str, phrase: &str) -> bool {
    let (text, name) = (norm_text(text), norm_text(phrase));
    let jarvis = name == norm_text(crate::wake_profiles::DEFAULT_PHRASE);
    name.contains(' ') || text.split_whitespace().any(|w| form(w, &name, jarvis).is_some())
}

/// То же, что `said`, но с учётом настройки: выключено — рассказ о нём считаем обращением, как раньше.
pub fn judged(text: &str, phrase: &str, ignore_mentions: bool) -> Said {
    match said(text, phrase) {
        Said::About if !ignore_mentions => Said::Called,
        said => said,
    }
}

/// Зовут ассистента с именем `phrase` или говорят о нём. Ошибиться в сторону «зовут» не страшно:
/// `About` — только когда иначе прочитать фразу нельзя.
pub fn said(text: &str, phrase: &str) -> Said {
    let (text, name) = (norm_text(text), norm_text(phrase));
    if name.is_empty() || name.contains(' ') {
        return Said::Unclear;
    }
    let jarvis = name == norm_text(crate::wake_profiles::DEFAULT_PHRASE);
    let words: Vec<&str> = text.split_whitespace().collect();
    let names: Vec<(usize, Form)> =
        words.iter().enumerate().filter_map(|(i, w)| form(w, &name, jarvis).map(|f| (i, f))).collect();
    let Some(&(last, _)) = names.last() else { return Said::Unclear };
    let you = words.iter().any(|w| YOU.contains(w));
    let start = words.iter().position(|w| !LEAD.contains(w)).unwrap_or(0);
    let (mut called, mut about) = (false, false);
    for (i, form) in names {
        // Перед именем только «эй», «слушай» — или вообще ничего.
        let first = i <= start;
        let before = i.checked_sub(1).map_or("", |i| words[i]);
        let next = words[i + 1..].iter().position(|w| !FILLERS.contains(w)).map_or(words.len(), |skip| i + 1 + skip);
        let verb = words.get(next).copied().unwrap_or("");
        let asks = words.get(next + 1) == Some(&"ли");
        match form {
            // «Джарвис, а включи» расшифровка иногда пишет как «Джарвиса включи».
            Form::Other if first => {}
            Form::Other => about = true,
            Form::Plain if PREPOSITIONS.contains(&before) => about = true,
            // «Включи свет, Джарвис».
            Form::Plain if i + 1 == words.len() && REQUESTS.contains(&words[start]) => called = true,
            Form::Plain if you || asks => called |= first,
            Form::Plain if NOW.contains(&verb) || !first && (PAST.contains(&verb) || POINTERS.contains(&before)) => about = true,
            // «Мы тут думали, Джарвис, включи музыку».
            Form::Plain if words[i + 1..].iter().take(2).any(|w| REQUESTS.contains(w)) => called = true,
            // «Джарвис», «Джарвис, погода» или вопрос. «Джарвис вчера такое учудил» пусть рассудит модель.
            Form::Plain => {
                called |= first && (words.len() <= i + 3 || words[next..].iter().take(2).any(|w| QUESTIONS.contains(w))
                    || words[i + 1..].iter().any(|w| REQUESTS.contains(w)));
            }
        }
    }
    if called {
        Said::Called
    } else if about && !words[last + 1..].iter().any(|w| REQUESTS.contains(w)) {
        Said::About
    } else {
        Said::Unclear
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_is_found_in_any_form() {
        for text in ["Джарвис, какая погода", "спроси у Джарвиса", "ну джарвиз включи"] {
            assert!(named(text, "Джарвис"), "{text}");
        }
        for text in ["а Серёжа что сказал?", "сервис закрыт", ""] {
            assert!(!named(text, "Джарвис"), "{text}");
        }
        assert!(named("спроси Алису", "Алиса") && !named("алиса", "Пятница"));
        assert!(named("что угодно", "Эй друг"), "имя из двух слов в тексте не ищем");
    }

    #[test]
    fn switched_off_mentions_count_as_calls() {
        let talk = "Джарвис опять тупит";
        assert_eq!(judged(talk, "Джарвис", true), Said::About);
        assert_eq!(judged(talk, "Джарвис", false), Said::Called);
        assert_eq!(judged("Джарвис, включи свет", "Джарвис", false), Said::Called);
    }

    #[test]
    fn requests_and_questions_are_told_from_talk() {
        for text in ["Какая сегодня погода", "включи свет на кухне", "А сколько времени", "Уже поздно?", "ты меня слышишь", "погода на завтра"] {
            assert!(asks(text), "{text}");
        }
        for text in ["Жарко сегодня", "Я жарила котлеты", "Он пришёл домой вчера вечером", "", "..."] {
            assert!(!asks(text), "{text}");
        }
    }

    #[test]
    fn calls_are_never_taken_for_talk_about_him() {
        for text in [
            "Джарвис", "Джарвис!", "Эй, Джарвис", "Джарвис, включи свет", "Слушай, Джарвис, сколько времени?",
            "Включи свет, Джарвис", "Выключи это, Джарвис", "Спасибо, Джарвис", "Ну что, Джарвис",
            "Джарвис, который час?", "Джарвис, это что за песня?", "Джарвис, из какого фильма эта музыка?",
            "Джарвис, включил свет?", "Джарвис, ты меня понял?", "Джарвис, может, включишь музыку?",
            "Джарвис, будет завтра дождь?", "Джарвис, работает ли метро?", "Джарвис, говорит ли он по-русски?",
            "Джарвис, расскажи про Джарвиса из «Железного человека»", "Джарвиса включи свет",
            "Мы тут про Джарвиса говорили. Джарвис, включи музыку", "Кто это, Джарвис?", "Как тебя зовут, Джарвис?",
            "Про Джарвиса расскажи", "Сделай потише, Джарвис", "Jarvis, turn on the light",
            "какая завтра погода", "",
        ] {
            assert_ne!(said(text, "Джарвис"), Said::About, "{text}");
        }
        for text in ["Джарвис, включи свет", "Эй, Джарвис", "Включи свет, Джарвис", "Джарвис, расскажи про Джарвиса",
            "Джарвис", "Джарвис, эээ", "Джарвис, погода", "Джарвис, а который сейчас час?", "Джарвис, ты меня слышишь вообще?",
            "Мы тут думали, Джарвис, включи музыку", "Джарвис, пожалуйста, ещё раз повтори"] {
            assert_eq!(said(text, "Джарвис"), Said::Called, "{text}");
        }
    }

    #[test]
    fn talk_about_him_is_not_a_call() {
        for text in [
            "Я тебе говорю, Джарвиса надо перенастроить", "Она спросила у Джарвиса, какая погода",
            "Я вчера полдня болтал с Джарвисом про музыку", "Мне кажется, Джарвис опять не понял, что я сказал",
            "Джарвис говорит, что завтра дождь", "Джарвис опять тупит", "Джарвис не слышит",
            "Это как Джарвис в «Железном человеке»", "Наш Джарвис умеет ставить музыку", "Колонку зовут Джарвис",
            "Посмотрел обзор про Джарвис", "Я сказал Джарвису включить свет", "Вчера Джарвис сам включил музыку",
            "Скажи ему, что у Джарвиса глючит звук", "У Джарвиса спроси погоду",
        ] {
            assert_eq!(said(text, "Джарвис"), Said::About, "{text}");
        }
    }

    #[test]
    fn unsure_phrases_are_left_to_the_model() {
        for text in ["А у нас дома теперь есть Джарвис", "Вчера смотрели фильм, там Джарвис такой умный", "Кто такой Джарвис?",
            "Джарвис вчера такое учудил", "Джарвис, свет на кухне пожалуйста"] {
            assert_eq!(said(text, "Джарвис"), Said::Unclear, "{text}");
        }
    }

    #[test]
    fn other_names_work_too() {
        assert_eq!(said("Алиса, включи свет", "Алиса"), Said::Called);
        assert_eq!(said("Я вчера Алису настраивал", "Алиса"), Said::About);
        assert_eq!(said("Спроси у Алисы", "Алиса"), Said::About);
        assert_eq!(said("Сегодня пятница", "Пятница"), Said::Unclear);
        assert_eq!(said("Окей компьютер, привет", "Окей компьютер"), Said::Unclear);
    }

    /// Куски: сколько кадров по 20 мс и насколько громко.
    fn sound(parts: &[(usize, i16)]) -> Vec<i16> {
        let mut seed = 7u32;
        parts.iter().flat_map(|&(frames, level)| std::iter::repeat_n(level, frames * FRAME)).map(|level| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let noise = (seed >> 16) as i32 % 201 - 100;
            (i32::from(level) * noise / 100 + noise / 5) as i16
        }).collect()
    }

    #[test]
    fn pause_before_the_name_means_a_new_phrase() {
        // Тишина или разговор, пауза 0,6 с, имя.
        assert_eq!(phrase_before(&sound(&[(110, 0), (40, 6000)])), None);
        assert_eq!(phrase_before(&sound(&[(80, 6000), (30, 0), (40, 6000)])), None);
        // Телевизор вдалеке: говорит без пауз, но намного тише человека.
        assert_eq!(phrase_before(&sound(&[(110, 600), (40, 6000)])), None);
        // «Эй, Джарвис».
        assert_eq!(phrase_before(&sound(&[(95, 0), (10, 6000), (5, 0), (40, 6000)])), None);
        assert_eq!(phrase_before(&[]), None);
    }

    #[test]
    fn name_inside_a_phrase_takes_the_whole_phrase() {
        // «Я вчера настраивал [вдох] Джарвиса»: фраза 1,2 с, перед ней тишина.
        let tail = phrase_before(&sound(&[(42, 0), (60, 6000), (8, 0), (40, 6000)])).unwrap();
        assert!((108 * FRAME..=114 * FRAME).contains(&tail), "{}", tail / FRAME);
        // Говорили без остановки все три секунды.
        let clip = sound(&[(150, 6000)]);
        assert_eq!(phrase_before(&clip), Some(clip.len()));
    }
}
