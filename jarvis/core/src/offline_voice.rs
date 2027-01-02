//! Локальные ответы: что считать вопросом о времени и что — выполненным действием.

pub fn asks_time(text: &str) -> bool {
    let n = crate::fastcmd::strip_lead(&crate::fastcmd::norm_text(text));
    // «А время подскажешь?», «давай цифрами, сколько времени» (#515).
    let mut words: Vec<&str> = n.split_whitespace().collect();
    while words.len() > 1 && matches!(words[0], "а" | "ну" | "слушай" | "скажи" | "подскажи" | "давай" | "цифрами" | "точно" | "мне" | "пожалуйста") {
        words.remove(0);
    }
    if words.len() > 2 && words[..2] == ["не", "подскажешь"] {
        words.drain(..2);
    }
    while words.len() > 1 && matches!(words[words.len() - 1], "пожалуйста" | "подскажешь" | "скажешь" | "подскажи" | "скажи") {
        words.pop();
    }
    matches!(
        words.join(" ").as_str(),
        "время"
            | "который час"
            | "который сейчас час"
            | "который час сейчас"
            | "которой час"
            | "сколько время"
            | "сколько времени"
            | "сколько сейчас времени"
            | "сколько времени сейчас"
            | "сколько сейчас время"
            | "какое сейчас время"
            | "время сейчас"
            | "текущее время"
            | "назови время"
    )
}

// Do not substitute an acknowledgement for a question, error, remaining
// duration, or an alarm list. Match only successful local mutations.
pub fn confirmed_action(answer: &str) -> bool {
    let text = answer.trim().trim_end_matches('.');
    (text.starts_with("Хорошо, ") && text.ends_with("отсчёт пошёл"))
        || ["Поставил будильник на ", "Будильник поставлен на ", "Напомню ", "Отложил на ",
            "Продлил таймер на "].iter().any(|p| text.starts_with(p))
        || matches!(text, "Отменил таймер" | "Отменил будильник" | "Удалил напоминание" | "Запустил заново"
            | "Продолжаю отсчёт" | "Таймер на паузе" | "Выключил сигнал" | "Сигнал выключен")
}

#[cfg(test)]
#[test]
fn natural_questions_about_time_are_understood() {
    for text in ["Который час?", "А время подскажешь?", "давай цифрами, сколько времени", "не подскажешь, сколько времени?", "скажи время, пожалуйста", "сколько сейчас времени", "Джарвис, сколько времени?", "Ну, Джарвис, скажи, который сейчас час, пожалуйста."] {
        assert!(asks_time(text), "{text}");
    }
    for text in ["не время", "сколько времени варить яйцо", "подскажи время отправления", "давай", "время вышло", "скажи", "Джарвис, сколько времени до будильника?", "Который час в Токио?"] {
        assert!(!asks_time(text), "{text}");
    }
}

#[cfg(test)]
#[test]
fn short_answers_do_not_replace_details() {
    assert!(confirmed_action("Хорошо, 5 минут, отсчёт пошёл."));
    assert!(confirmed_action("Поставил будильник на 18:23."));
    assert!(confirmed_action("Напомню через 5 минут в 18:30 — снять чайник."));
    assert!(confirmed_action("Таймер на паузе."));
    for text in ["Осталось 2 минуты.", "Сейчас 17:00.", "До будильника осталось 6 часов.",
                 "Уточните время будильника.", "Не удалось поставить таймер.", "Нет таймеров."] {
        assert!(!confirmed_action(text));
    }
}
