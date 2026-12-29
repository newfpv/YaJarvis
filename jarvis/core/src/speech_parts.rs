//! Озвучка длинного ответа по частям: первое предложение звучит сразу, следующие готовятся, пока оно играет.
use std::{future::Future, sync::Mutex, time::{Duration, Instant}};

/// Короче ответ просим целиком: ждать почти нечего, а интонация цельнее.
const WHOLE: usize = 90;
/// Первая часть — не короче: обрывок вроде «Да.» кончится раньше, чем успеет подготовиться следующая.
const FIRST: usize = 25;
/// Вторая — средняя: она должна подготовиться, пока звучит короткая первая.
const SECOND: usize = 140;
/// Остальное — крупно: меньше запросов и ровнее речь.
const REST: usize = 280;
/// Столько речи держим готовой. Дальше не спешим: ответ могут перебить, а запросы стоят денег.
const AHEAD: Duration = Duration::from_secs(8);

/// После этих слов точка предложения не заканчивает.
const SHORTENED: &[&str] = &[
    "г", "гг", "в", "вв", "ул", "д", "кв", "корп", "стр", "рис", "им", "т", "е", "п", "к", "н", "э", "др", "пр", "см",
    "напр", "проф", "акад", "св", "оз", "обл", "пос", "mr", "mrs", "ms", "dr", "st", "vs", "no",
];

/// Кончается ли предложение знаком `mark` между `before` и `after`.
fn ends(before: &str, mark: char, after: &str) -> bool {
    let rest = after.trim_start_matches(['.', '!', '?', '…', '»', '"', '”', ')', '\'']);
    if !rest.starts_with(char::is_whitespace) {
        return false; // «3.14», «yandex.ru», «?!»
    }
    let quoted = before.matches('«').count() > before.matches('»').count();
    if quoted && !after[..after.len() - rest.len()].contains('»') {
        return false; // прямая речь внутри предложения
    }
    if rest.trim_start().starts_with(char::is_lowercase) {
        return false;
    }
    if mark != '.' {
        return true;
    }
    let word = before.rsplit(|c: char| !c.is_alphanumeric()).next().unwrap_or("");
    let line = before.rsplit('\n').next().unwrap_or("").trim();
    let initial = word.chars().count() == 1 && word.chars().all(char::is_uppercase);
    let numbering = word == line && word.len() <= 2 && word.chars().all(|c| c.is_ascii_digit());
    !(initial || numbering || SHORTENED.contains(&word.to_lowercase().as_str()))
}

fn sentences(text: &str) -> Vec<&str> {
    let (mut out, mut from) = (vec![], 0);
    for (i, c) in text.char_indices() {
        let next = i + c.len_utf8();
        let stop = c == '\n' || matches!(c, '.' | '!' | '?' | '…') && ends(&text[from..i], c, &text[next..]);
        if stop && next > from {
            // Кавычка или скобка после точки остаётся в своём предложении.
            let tail = text[next..].len() - text[next..].trim_start_matches(['.', '!', '?', '…', '»', '"', '”', ')', '\'']).len();
            let end = if c == '\n' { next } else { next + tail };
            out.push(&text[from..end]);
            from = end;
        }
    }
    out.push(text.get(from..).unwrap_or(""));
    out.retain(|s| s.chars().any(char::is_alphanumeric));
    out
}

/// Разбить ответ на части для озвучки. Слова не теряются и не переставляются.
pub fn split(text: &str) -> Vec<String> {
    let text = text.trim();
    let sentences = sentences(text);
    if text.chars().count() <= WHOLE || sentences.len() < 2 {
        return vec![text.to_owned()];
    }
    let mut parts: Vec<String> = vec![];
    for sentence in sentences {
        let sentence = sentence.trim();
        let long = |part: &str| part.chars().count();
        let count = parts.len();
        match parts.last_mut() {
            Some(part) if match count {
                1 => long(part) < FIRST,
                2 => long(part) + long(sentence) < SECOND,
                _ => long(part) + long(sentence) < REST,
            } => {
                part.push(' ');
                part.push_str(sentence);
            }
            _ => parts.push(sentence.to_owned()),
        }
    }
    parts
}

/// Озвучить части по порядку. Следующую просим, пока играет прошлая. `play` вернёт длительность отданного звука или
/// `None`, если ответ перебили: тогда начатый запрос тоже отменяется.
/// Ошибка — только если не прозвучало ничего; не удалась одна из следующих частей — пробуем ещё раз и замолкаем.
pub async fn speak<S, P>(parts: Vec<String>, synth: impl Fn(String) -> S, mut play: impl FnMut(Vec<i16>) -> P) -> Result<(), String>
where
    S: Future<Output = Result<Vec<i16>, String>>,
    P: Future<Output = Result<Option<Duration>, String>>,
{
    let (ready, mut sounds) = tokio::sync::mpsc::channel(1);
    let until = Mutex::new(Instant::now());
    let make = async {
        for (n, part) in parts.into_iter().enumerate() {
            while until.lock().unwrap().saturating_duration_since(Instant::now()) > AHEAD {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let mut sound = synth(part.clone()).await;
            if n > 0 && sound.is_err() {
                sound = synth(part).await;
            }
            let failed = sound.is_err();
            if ready.send(sound).await.is_err() || failed {
                break;
            }
        }
        drop(ready);
        std::future::pending::<()>().await;
    };
    let sound = async {
        let mut played = false;
        while let Some(sound) = sounds.recv().await {
            let pcm = match sound {
                Ok(pcm) => pcm,
                Err(why) if !played => return Err(why),
                Err(why) => {
                    log::warn!("озвучка: конец ответа не прозвучал ({why})");
                    return Ok(());
                }
            };
            let Some(long) = play(pcm).await? else { return Ok(()) };
            played = true;
            let mut until = until.lock().unwrap();
            *until = (*until).max(Instant::now()) + long;
        }
        Ok(())
    };
    tokio::select! {
        result = sound => result,
        () = make => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_first_sentence_goes_alone_and_the_rest_in_large_parts() {
        let text = "Завтра в Москве облачно и прохладно. Днём около минус пяти градусов. К вечеру пойдёт небольшой снег. Возьмите шапку!";
        assert_eq!(split(text), [
            "Завтра в Москве облачно и прохладно.",
            "Днём около минус пяти градусов. К вечеру пойдёт небольшой снег. Возьмите шапку!",
        ]);
        let long = format!("Начинаем рассказ про город. {}", "Это ещё одно предложение средней длины. ".repeat(20));
        let parts = split(&long);
        assert!(parts.len() > 3 && parts[1].chars().count() <= SECOND && parts[2..].iter().all(|p| p.chars().count() <= REST), "{parts:?}");
        assert_eq!(parts.join(" "), long.trim(), "слова не теряются");
    }

    #[test]
    fn short_answers_and_single_sentences_are_not_torn() {
        for text in ["Да. Сейчас минус пять.", "", "Просто очень длинное предложение без единой точки внутри, которое тянется и тянется, пока не кончится само собой"] {
            assert_eq!(split(text), [text]);
        }
        let text = "Да. Сейчас минус пять градусов, ветер слабый. Завтра будет теплее, но пойдёт дождь, поэтому возьмите зонт.";
        assert_eq!(split(text)[0], "Да. Сейчас минус пять градусов, ветер слабый.", "обрывок присоединяем к следующему");
    }

    #[test]
    fn dots_inside_a_sentence_do_not_end_it() {
        for text in [
            "Число пи примерно равно 3.14 или чуть больше",
            "Музей им. Пушкина на ул. Волхонка, д. 12 открыт",
            "Стихи написал А. С. Пушкин в деревне",
            "Подробности на yandex.ru и в приложении",
            "Он спросил: «Уже? Правда?» и ушёл",
            "Подождите… сейчас проверю",
        ] {
            assert_eq!(sentences(text), [text]);
        }
        assert_eq!(sentences("1. Молоко\n2. Хлеб"), ["1. Молоко\n", "2. Хлеб"]);
        assert_eq!(sentences("Он сказал: «Пора.» Все ушли."), ["Он сказал: «Пора.»", " Все ушли."]);
    }

    /// Синтез по 60 мс на часть; звук каждой части длится 100 мс.
    async fn run(parts: usize, fail: &'static [usize], stop_after: usize) -> (Result<(), String>, Vec<String>, Vec<(Duration, i16)>) {
        let (asked, heard) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
        let start = Instant::now();
        let result = speak(
            (0..parts).map(|n| n.to_string()).collect(),
            |part| {
                asked.lock().unwrap().push(part.clone());
                async move {
                    tokio::time::sleep(ms(60)).await;
                    let n: usize = part.parse().unwrap();
                    if fail.contains(&n) { Err("лимит".into()) } else { Ok(vec![n as i16]) }
                }
            },
            |pcm| {
                let heard = heard.clone();
                async move {
                    let mut heard = heard.lock().unwrap();
                    heard.push((start.elapsed(), pcm[0]));
                    Ok((heard.len() < stop_after).then_some(ms(100)))
                }
            },
        ).await;
        let (asked, heard) = (asked.lock().unwrap().clone(), heard.lock().unwrap().clone());
        (result, asked, heard)
    }

    #[tokio::test]
    async fn the_first_part_sounds_before_the_others_are_ready() {
        let (result, _, heard) = run(4, &[], 9).await;
        assert!(result.is_ok());
        assert_eq!(heard.iter().map(|h| h.1).collect::<Vec<_>>(), [0, 1, 2, 3], "по порядку");
        assert!(heard[0].0 < ms(150) && heard[3].0 >= ms(200), "{heard:?}");
    }

    #[tokio::test]
    async fn an_interrupted_answer_asks_for_nothing_more() {
        let (result, asked, heard) = run(9, &[], 1).await;
        assert!(result.is_ok());
        assert_eq!(heard.len(), 1);
        tokio::time::sleep(ms(150)).await;
        assert!(asked.len() <= 2, "{asked:?}");
    }

    #[tokio::test]
    async fn only_a_silent_answer_is_a_failure() {
        let (result, asked, heard) = run(3, &[0], 9).await;
        assert_eq!((result, asked.len(), heard.len()), (Err("лимит".into()), 1, 0));
        let (result, asked, heard) = run(3, &[1], 9).await;
        assert!(result.is_ok(), "начало уже прозвучало");
        assert_eq!((asked, heard.len()), (vec!["0".to_owned(), "1".into(), "1".into()], 1), "вторую часть просили дважды");
    }

    #[tokio::test]
    async fn a_long_answer_is_not_prepared_too_early() {
        let asked = Mutex::new(0);
        let work = speak(vec![String::new(); 9], |_| { *asked.lock().unwrap() += 1; async { Ok(vec![0]) } }, |_| async { Ok(Some(AHEAD)) });
        assert!(tokio::time::timeout(ms(300), work).await.is_err());
        assert!(*asked.lock().unwrap() <= 3, "{}", asked.lock().unwrap());
    }
}
