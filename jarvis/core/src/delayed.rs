//! Отложенные действия: «выключи свет через 30 минут», «в 23:00 выключи телевизор».
//! Простые фразы разбираются здесь, без модели; модель ставит то же инструментом delayed_action.
//! Список переживает перезапуск. Сильно просроченное (колонка была выключена) не выполняется,
//! о нём приходит напоминание.

use crate::{
    settings::{rand_hex, write_atomic},
    timers::{format_duration_spoken_ru, given, parse_duration_slice, reminder_fire, timer_clock},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

/// Опоздавшее сильнее не выполняем молча.
pub const LATE_LIMIT_S: i64 = 600;
const MAX_AHEAD_S: i64 = 7 * 86_400;
const MAX_ITEMS: usize = 30;

const DANGEROUS_REPLY: &str = "Ворота, гараж и замки по времени не трогаю.";

/// Ответ на выполненную команду говорит, что она не удалась: о таком молчать нельзя.
pub fn looks_failed(answer: &str) -> bool {
    let a = answer.to_lowercase().replace('ё', "е");
    ["не получилось", "не удалось", "не ответил", "не нашел", "не распознан", "не понял", "недоступ", "ответил 4",
        "ответил 5", "часть устройств не"].iter().any(|mark| a.contains(mark))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub id: String,
    pub fire_at: i64,
    /// Команда так, как её сказали бы прямо сейчас: «выключи свет на кухне».
    pub command: String,
}

impl Action {
    /// «выключить свет на кухне» — для ответов и списка.
    pub fn label(&self) -> String {
        label(&self.command)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Cmd {
    Set { command: String, fire_at: i64, relative_s: Option<i64> },
    List,
    /// `verbs` пуст — любое действие; `words` пуст и не `all` — «отмени отложенное».
    Cancel { verbs: &'static [&'static str], words: Vec<String>, all: bool },
    Clarify(&'static str),
}

pub struct Delayed {
    path: PathBuf,
    items: Mutex<Vec<Action>>,
}

static GLOBAL: OnceLock<Arc<Delayed>> = OnceLock::new();

pub fn install(store: Arc<Delayed>) {
    let _ = GLOBAL.set(store);
}

pub fn get() -> Option<&'static Arc<Delayed>> {
    GLOBAL.get()
}

impl Delayed {
    pub fn open(path: impl AsRef<Path>) -> Arc<Self> {
        let path = path.as_ref().to_path_buf();
        let items = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Arc::new(Self { path, items: Mutex::new(items) })
    }

    fn save(&self, items: &[Action]) -> Result<(), String> {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            write_atomic(&self.path, &serde_json::to_vec_pretty(items)?, 0o600)
        };
        write().map_err(|error| {
            log::warn!("Отложенные действия: ошибка записи: {error}");
            "Не удалось сохранить действие на колонке. Проверьте свободное место.".to_string()
        })
    }

    pub fn list(&self) -> Vec<Action> {
        self.items.lock().unwrap().clone()
    }

    pub fn add(&self, command: &str, fire_at: i64) -> Result<Action, String> {
        let mut items = self.items.lock().unwrap();
        if let Some(same) = items.iter().find(|a| a.command == command && (a.fire_at - fire_at).abs() < 5) {
            return Ok(same.clone());
        }
        if items.len() >= MAX_ITEMS {
            return Err("Слишком много отложенных действий. Отмените лишние.".into());
        }
        let action = Action { id: format!("d{}", rand_hex(4)), fire_at, command: command.into() };
        let mut next = items.clone();
        next.push(action.clone());
        next.sort_by_key(|a| a.fire_at);
        self.save(&next)?;
        *items = next;
        log::info!("Отложенные действия: «{command}», id={}, срок={fire_at}", action.id);
        Ok(action)
    }

    pub fn remove(&self, ids: &[String]) -> Result<Vec<Action>, String> {
        let mut items = self.items.lock().unwrap();
        let (gone, left): (Vec<_>, Vec<_>) = items.iter().cloned().partition(|a| ids.contains(&a.id));
        if !gone.is_empty() {
            self.save(&left)?;
            *items = left;
        }
        Ok(gone)
    }

    /// Забрать наступившие: (выполнить, пропущенные). Из файла они убираются до выполнения,
    /// чтобы сбой посреди команды не запустил её второй раз.
    pub fn take_due(&self, now: i64) -> (Vec<Action>, Vec<Action>) {
        let mut items = self.items.lock().unwrap();
        if !items.iter().any(|a| a.fire_at <= now) {
            return (vec![], vec![]);
        }
        let (due, left): (Vec<_>, Vec<_>) = items.drain(..).partition(|a| a.fire_at <= now);
        *items = left;
        let _ = self.save(&items);
        due.into_iter().partition(|a| now - a.fire_at <= LATE_LIMIT_S)
    }

    /// Выполнить разобранную фразу и вернуть ответ вслух.
    pub fn run(&self, cmd: Cmd, now: &jiff::Zoned) -> String {
        match cmd {
            Cmd::Clarify(question) => question.into(),
            Cmd::Set { command, fire_at, relative_s } => {
                if dangerous(&command) {
                    return DANGEROUS_REPLY.into();
                }
                match self.add(&command, fire_at) {
                    Ok(a) => set_reply(&a, relative_s, now),
                    Err(e) => e,
                }
            }
            Cmd::List => {
                let items = self.list();
                if items.is_empty() {
                    return "Отложенных действий нет.".into();
                }
                format!("Запланировано: {}.", describe(&items, now))
            }
            Cmd::Cancel { verbs, words, all } => {
                let items = self.list();
                if items.is_empty() {
                    return "Отложенных действий нет.".into();
                }
                let found: Vec<&Action> = items.iter().filter(|a| matches_query(&a.command, verbs, &words)).collect();
                if found.is_empty() {
                    return format!("Такого не запланировано. Есть: {}.", describe(&items, now));
                }
                if !all && verbs.is_empty() && words.is_empty() && found.len() > 1 {
                    return format!("Что отменить? Запланировано: {}.", describe(&items, now));
                }
                let ids: Vec<String> = found.iter().map(|a| a.id.clone()).collect();
                match self.remove(&ids) {
                    Ok(gone) => format!("Отменил: {}.", describe(&gone, now)),
                    Err(e) => e,
                }
            }
        }
    }

    /// Инструмент модели delayed_action.
    pub fn handle_tool(&self, args: &Value, now: &jiff::Zoned) -> String {
        match args["action"].as_str().unwrap_or("") {
            "set" => {
                let mut command = words_of(args["command"].as_str().unwrap_or("")).join(" ");
                // Модель иногда оставляет время внутри команды.
                if let Some(Cmd::Set { command: bare, .. }) = parse(&command, now) {
                    command = bare;
                }
                if command.is_empty() {
                    return "Укажи command: что сделать, например «выключи свет на кухне».".into();
                }
                if dangerous(&command) {
                    return DANGEROUS_REPLY.into();
                }
                let fire_at = match reminder_fire(now, args) {
                    Ok(at) => at,
                    Err(_) => return "Укажите время: через сколько (minutes, hours) или во сколько (time, будущее).".into(),
                };
                let ahead = fire_at - now.timestamp().as_second();
                if ahead > MAX_AHEAD_S {
                    return "Откладываю не дальше недели.".into();
                }
                self.run(Cmd::Set { command, fire_at, relative_s: given(args, "time").is_none().then_some(ahead) }, now)
            }
            "list" => json!(self.list().iter().map(|a| json!({
                "id": a.id, "command": a.command, "at": when(a.fire_at, now),
            })).collect::<Vec<_>>()).to_string(),
            "cancel" => {
                if let Some(id) = args["id"].as_str().filter(|v| !v.is_empty()) {
                    return match self.remove(&[id.to_string()]) {
                        Ok(gone) if gone.is_empty() => "Такого действия нет.".into(),
                        Ok(gone) => format!("Отменил: {}.", describe(&gone, now)),
                        Err(e) => e,
                    };
                }
                let query = words_of(args["command"].as_str().unwrap_or(""));
                let all = args["all"] == true;
                if query.is_empty() && !all && self.list().len() > 1 {
                    return "Уточни, что отменить: вызови list и передай id, или all=true.".into();
                }
                self.run(Cmd::Cancel { verbs: &[], words: query, all }, now)
            }
            _ => "Неизвестное действие delayed_action.".into(),
        }
    }
}

/// Фраза про отложенное действие (а не про то, что выполнить сейчас).
pub fn matches(text: &str, now: &jiff::Zoned) -> bool {
    get().is_some() && parse(text, now).is_some()
}

/// Разобрать фразу и выполнить; None — это не про отложенные действия.
pub fn handle(text: &str, now: &jiff::Zoned) -> Option<String> {
    let store = get()?;
    Some(store.run(parse(text, now)?, now))
}

/// Следит за сроками. `run` выполняет команду, `missed` сообщает о пропущенном.
pub fn start(
    store: Arc<Delayed>,
    now: impl Fn() -> jiff::Zoned + Send + 'static,
    run: impl Fn(Action) + Send + 'static,
    missed: impl Fn(String) + Send + 'static,
) {
    let _ = std::thread::Builder::new().name("delayed".into()).spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let z = now();
            let (due, late) = store.take_due(z.timestamp().as_second());
            for a in late {
                log::warn!("Отложенные действия: пропущено «{}»", a.command);
                missed(format!("пропущено и не выполнено: {} {}", a.label(), when(a.fire_at, &z)));
            }
            for a in due {
                run(a);
            }
        }
    });
}

/// Нижний регистр, ё → е, без знаков; двоеточие во времени сохраняется.
fn words_of(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.to_lowercase().replace('ё', "е").chars().collect();
    let digit = |i: usize| chars.get(i).is_some_and(char::is_ascii_digit);
    let clean: String = chars.iter().enumerate().map(|(i, &c)| {
        let inside = i > 0 && digit(i - 1) && digit(i + 1);
        match c {
            ':' | '.' if inside => ':',
            c if c.is_alphanumeric() || c.is_whitespace() => c,
            _ => ' ',
        }
    }).collect();
    clean.split_whitespace().map(str::to_string).collect()
}

const VERBS: &[(&str, &str)] = &[
    ("включи", "включить"), ("выключи", "выключить"), ("отключи", "отключить"), ("погаси", "погасить"),
    ("потуши", "потушить"), ("зажги", "зажечь"), ("выруби", "вырубить"), ("запусти", "запустить"),
    ("останови", "остановить"), ("открой", "открыть"), ("закрой", "закрыть"), ("сделай", "сделать"),
    ("поставь", "поставить"), ("убавь", "убавить"), ("прибавь", "прибавить"), ("увеличь", "увеличить"),
    ("уменьши", "уменьшить"), ("приглуши", "приглушить"), ("отправь", "отправить"), ("верни", "вернуть"),
    ("пропылесось", "пропылесосить"), ("помой", "помыть"), ("убери", "убрать"), ("начни", "начать"),
    ("опусти", "опустить"), ("подними", "поднять"), ("задерни", "задернуть"), ("раздвинь", "раздвинуть"),
];

fn is_verb(word: &str) -> bool {
    VERBS.iter().any(|(a, b)| word == *a || word == *b)
}

fn label(command: &str) -> String {
    command.split_whitespace()
        .map(|w| VERBS.iter().find(|(a, _)| w == *a).map_or(w, |(_, b)| b))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Ворота, калитку, гараж и замки по времени не открываем и не закрываем; свет в гараже можно.
pub(crate) fn dangerous(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    let has = |prefixes: &[&str]| words.iter().any(|w| prefixes.iter().any(|p| w.starts_with(p)));
    has(&["ворот", "калитк", "замок", "замк"])
        || has(&["гараж"]) && !has(&["свет", "ламп", "люстр", "подсвет", "розетк", "обогрев", "вентиля"])
}

/// Слова с общим началом: «света» — «свет», «кухне» — «кухню».
fn same_word(a: &str, b: &str) -> bool {
    let n = a.chars().count().min(b.chars().count()).saturating_sub(1).clamp(3, 6);
    a == b || a.chars().count() >= n && b.chars().count() >= n && a.chars().take(n).eq(b.chars().take(n))
}

fn matches_query(command: &str, verbs: &[&str], query: &[String]) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    (verbs.is_empty() || words.iter().any(|w| verbs.contains(w)))
        && query.iter().all(|q| words.iter().any(|w| same_word(w, q)))
}

fn when(fire_at: i64, now: &jiff::Zoned) -> String {
    let Ok(t) = jiff::Timestamp::from_second(fire_at) else { return String::new() };
    let t = t.to_zoned(now.time_zone().clone());
    let day = if t.date() == now.date() {
        "сегодня".to_string()
    } else if now.date().tomorrow().ok() == Some(t.date()) {
        "завтра".to_string()
    } else {
        t.strftime("%d.%m").to_string()
    };
    format!("{day} в {:02}:{:02}", t.hour(), t.minute())
}

fn describe(items: &[Action], now: &jiff::Zoned) -> String {
    items.iter().take(5).map(|a| format!("{} {}", a.label(), when(a.fire_at, now))).collect::<Vec<_>>().join("; ")
}

fn set_reply(a: &Action, relative_s: Option<i64>, now: &jiff::Zoned) -> String {
    let at = when(a.fire_at, now);
    match relative_s {
        Some(secs) if secs < 86_400 => {
            format!("Запланировал: {} через {}.", a.label(), spoken_after(secs))
        }
        _ => format!("Запланировал: {} {at}.", a.label()),
    }
}

/// «через 1 минуту», а не «через 1 минута».
fn spoken_after(secs: i64) -> String {
    format_duration_spoken_ru(secs).replace("минута", "минуту").replace("секунда", "секунду")
}

const CANCEL: &[&str] = &["отмени", "отменить", "отмена", "удали", "убери", "сбрось"];
const OTHER_SCHEDULE: &[&str] = &["таймер", "будильник", "напомин", "напомни", "разбуди", "засек",
    // повторяющееся — это сценарий колонки, а не разовое действие
    "сценари", "кажд", "ежедневн", "будням", "выходным"];
const QUESTIONS: &[&str] = &["как", "что", "почему", "зачем", "сколько", "когда", "расскажи", "объясни",
    "скажи", "если", "какой", "какая", "какое", "какие", "кто"];

pub fn parse(text: &str, now: &jiff::Zoned) -> Option<Cmd> {
    let mut all = words_of(text);
    while all.first().is_some_and(|w| matches!(w.as_str(),
        "эй" | "слушай" | "так" | "ну" | "а" | "и" | "джарвис" | "jarvis" | "алиса" | "пожалуйста" | "можешь" | "давай")) {
        all.remove(0);
    }
    while all.last().is_some_and(|w| w == "пожалуйста") {
        all.pop();
    }
    let words: Vec<&str> = all.iter().map(String::as_str).collect();
    let first = *words.first()?;
    if first == "не" || words.iter().any(|w| OTHER_SCHEDULE.iter().any(|p| w.starts_with(p))) {
        return None;
    }
    let planned = |w: &str| w.starts_with("отложен") || w.starts_with("запланир");
    if words.iter().any(|w| planned(w))
        && matches!(first, "что" | "какие" | "какое" | "покажи" | "список" | "есть" | "перечисли" | "проверь")
    {
        return Some(Cmd::List);
    }
    if CANCEL.contains(&first)
        && let Some(cancel) = parse_cancel(&words[1..])
    {
        return Some(cancel);
    }
    if words.iter().any(|w| QUESTIONS.contains(w)) {
        return None;
    }
    parse_set(&words, now)
}

fn parse_cancel(rest: &[&str]) -> Option<Cmd> {
    let planned = |w: &str| w.starts_with("отложен") || w.starts_with("запланир");
    let all = rest.iter().any(|w| matches!(*w, "все" | "всех" | "отложенные" | "запланированные"));
    let noun = rest.iter().position(|w| !planned(w) && !matches!(*w, "все" | "всех"));
    let verbs: &'static [&'static str] = match noun.map(|i| rest[i]) {
        Some(w) if w.starts_with("выключен") || w.starts_with("отключен") => &["выключи", "выключить", "отключи", "отключить", "погаси", "выруби", "потуши"],
        Some(w) if w.starts_with("включен") => &["включи", "включить", "зажги"],
        Some(w) if w.starts_with("запуск") => &["запусти", "запустить", "включи"],
        Some(w) if w.starts_with("открыт") => &["открой", "открыть"],
        Some(w) if w.starts_with("закрыт") => &["закрой", "закрыть"],
        _ => &[],
    };
    if verbs.is_empty() && !rest.iter().any(|w| planned(w)) {
        return None;
    }
    let words = rest.iter().enumerate()
        .filter(|(i, w)| !planned(w) && !(!verbs.is_empty() && Some(*i) == noun)
            && !matches!(**w, "все" | "всех" | "в" | "на" | "через" | "действие" | "действия" | "команду" | "команды"
                | "задачу" | "задачи" | "пожалуйста"))
        .map(|(_, w)| w.to_string())
        .collect();
    Some(Cmd::Cancel { verbs, words, all })
}

const DAYPARTS: &[&str] = &["утра", "дня", "вечера", "ночи"];

fn number(word: &str) -> bool {
    word.parse::<u32>().is_ok() || matches!(word, "один" | "два" | "три" | "четыре" | "пять" | "шесть" | "семь"
        | "восемь" | "девять" | "десять" | "одиннадцать" | "двенадцать" | "тринадцать" | "четырнадцать"
        | "пятнадцать" | "шестнадцать" | "семнадцать" | "восемнадцать" | "девятнадцать" | "двадцать")
}

/// Время на часах после «в»: (час, минута, сколько слов). Нужен явный признак времени,
/// чтобы «в 2 комнате» или «яркость в 5» временем не стали.
fn clock(tail: &[&str]) -> Option<(u8, u8, usize)> {
    match *tail.first()? {
        "полночь" => return Some((0, 0, 1)),
        "полдень" => return Some((12, 0, 1)),
        _ => {}
    }
    let mut tail = tail.to_vec();
    if tail[0] == "час" && tail.get(1).is_some_and(|w| DAYPARTS.contains(w)) {
        tail[0] = "один";
    }
    let marked = tail[0].contains(':')
        || number(tail[0]) && tail.iter().skip(1).take(2).any(|w| w.starts_with("час") || DAYPARTS.contains(w))
        || tail[0].parse::<u32>().is_ok() && tail.get(1).is_some_and(|m| m.len() == 2 && m.parse::<u32>().is_ok());
    if !marked {
        return None;
    }
    let (mut hour, minute, mut used) = timer_clock(&tail)?;
    // Разбор часов забирает «ночи» только после двенадцати; «11 ночи» — это 23:00.
    if tail.get(used) == Some(&"ночи") {
        used += 1;
        if (9..12).contains(&hour) {
            hour += 12;
        }
    }
    Some((hour, minute, used))
}

/// «через …»: (секунды, начало, конец). Err — число без единицы: фраза не договорена.
fn after(words: &[&str]) -> Option<Result<(i64, usize, usize), ()>> {
    let unit = |w: &str| match w {
        "секунд" | "секунды" => Some(1),
        "минут" | "минуты" => Some(60),
        "часов" | "часа" | "часика" => Some(3600),
        _ => None,
    };
    for (i, w) in words.iter().enumerate() {
        if !matches!(*w, "через" | "спустя") {
            continue;
        }
        let tail: Vec<&str> = words[i + 1..].iter().map(|&w| match w {
            "пару" => "две",
            "часик" => "час",
            "минутку" | "минуточку" => "минуту",
            w => w,
        }).collect();
        // «через минуты две» не бывает, а «минуты через две» — бывает.
        let before = i.checked_sub(1).and_then(|j| unit(words[j]));
        if let Some((secs, used)) = parse_duration_slice(&tail) {
            return Some(Ok((secs, i, i + 1 + used)));
        }
        let Some(&next) = tail.first() else { continue };
        if !number(next) && next != "две" {
            continue;
        }
        if let Some(seconds) = before
            && let Some((secs, 2)) = parse_duration_slice(&[next, "секунд"])
        {
            return Some(Ok((secs * seconds, i - 1, i + 2)));
        }
        if tail.len() == 1 {
            return Some(Err(()));
        }
    }
    None
}

/// Убрать обращение и вежливые слова перед командой. Имя колонки распознаётся и латиницей, и с ошибкой:
/// «tarros tarros можешь пожалуйста мне свет выключить». «tv выключи» остаётся как есть.
fn strip_address(rest: &mut Vec<&str>) {
    const POLITE: &[&str] = &["и", "а", "ну", "можешь", "можете", "можно", "мне", "нам", "ты", "вы", "бы", "давай"];
    rest.retain(|w| *w != "пожалуйста");
    let latin = |w: &str| w.chars().all(|c| c.is_ascii_alphabetic());
    let doubled = rest.len() > 2 && rest[0] == rest[1];
    if doubled {
        rest.remove(0);
    }
    // «Свет, свет выключи» — оговорка, слово нужно; дважды сказанное латиницей или перед «можешь» — имя.
    if rest.len() > 2 && (doubled && latin(rest[0]) || matches!(rest[1], "можешь" | "можете" | "можно" | "ты") && !is_verb(rest[0])) {
        rest.remove(0);
    }
    while rest.len() > 1 && POLITE.contains(&rest[0]) {
        rest.remove(0);
    }
}

fn parse_set(words: &[&str], now: &jiff::Zoned) -> Option<Cmd> {
    let day = words.iter().position(|w| matches!(*w, "сегодня" | "завтра" | "послезавтра"));
    let relative = after(words);
    let absolute = words.iter().enumerate()
        .filter(|(_, w)| matches!(**w, "в" | "к"))
        .find_map(|(i, _)| clock(&words[i + 1..]).map(|(h, m, n)| (h, m, i, i + 1 + n)));
    let (start, end) = match (&relative, absolute) {
        (Some(Ok((_, start, end))), _) => (*start, *end),
        (_, Some((_, _, start, end))) => (start, end),
        (Some(Err(())), None) => (words.len(), words.len()),
        (None, None) => return None,
    };
    let mut rest: Vec<&str> = words.iter().enumerate()
        .filter(|(i, _)| !(start..end).contains(i) && Some(*i) != day)
        .map(|(_, w)| *w)
        .collect();
    let verbs = rest.iter().filter(|w| is_verb(w)).count();
    if verbs == 0 {
        return None;
    }
    if relative == Some(Err(())) && absolute.is_none() {
        return Some(Cmd::Clarify("Через сколько — секунд, минут или часов? Повторите команду целиком."));
    }
    // «Включи свет и через час выключи» — два действия в разное время.
    if verbs > 1 && !rest.iter().any(|w| matches!(*w, "поставь" | "сделай")) {
        return Some(Cmd::Clarify("Скажите команды по одной, каждую со своим временем."));
    }
    strip_address(&mut rest);
    while rest.last().is_some_and(|w| matches!(*w, "и" | "а")) {
        rest.pop();
    }
    let mut command = rest.join(" ");
    // «Выключи через 30 минут» — это про то, что играет.
    if matches!(command.as_str(), "выключи" | "выключить" | "выруби" | "останови" | "остановить" | "отключи" | "отключить") {
        command.push_str(" музыку");
    }
    let current = now.timestamp().as_second();
    let (fire_at, relative_s) = if let Some(Ok((secs, ..))) = relative {
        if !(1..=MAX_AHEAD_S).contains(&secs) {
            return Some(Cmd::Clarify("Откладываю не дальше недели."));
        }
        (current + secs, Some(secs))
    } else {
        let (hour, minute, ..) = absolute?;
        let mut args = json!({"time": format!("{hour:02}:{minute:02}")});
        if let Some(i) = day {
            let ahead = match words[i] { "сегодня" => 0, "завтра" => 1, _ => 2 };
            args["date"] = json!(now.date().checked_add(jiff::Span::new().days(ahead)).ok()?.to_string());
        }
        match reminder_fire(now, &args) {
            Ok(at) => (at, None),
            Err("Это время уже прошло") => return Some(Cmd::Clarify("Это время уже прошло.")),
            Err(_) => return Some(Cmd::Clarify("Проверьте время.")),
        }
    };
    Some(Cmd::Set { command, fire_at, relative_s })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> jiff::Zoned {
        "2026-12-22T14:05:00+03:00[Europe/Moscow]".parse().unwrap()
    }

    fn set(text: &str) -> (String, i64) {
        match parse(text, &now()) {
            Some(Cmd::Set { command, fire_at, .. }) => (command, fire_at - now().timestamp().as_second()),
            other => panic!("{text}: {other:?}"),
        }
    }

    fn file() -> PathBuf {
        std::env::temp_dir().join(format!("delayed-{}.json", rand_hex(6)))
    }

    #[test]
    fn relative_time() {
        for (text, command, secs) in [
            ("Джарвис, выключи свет через 30 минут.", "выключи свет", 1800),
            ("через час выключи свет в спальне", "выключи свет в спальне", 3600),
            ("выключи телевизор через полчаса пожалуйста", "выключи телевизор", 1800),
            ("выключи свет минут через пять", "выключи свет", 300),
            ("часа через два включи увлажнитель", "включи увлажнитель", 7200),
            ("через 1 час 30 минут выключи кондиционер", "выключи кондиционер", 5400),
            ("через пару минут выключи свет", "выключи свет", 120),
            ("выключи через 30 минут", "выключи музыку", 1800),
            ("выключи музыку через 20 минут", "выключи музыку", 1200),
            ("через полтора часа запусти пылесос на кухне", "запусти пылесос на кухне", 5400),
            ("можешь выключить свет через 10 секунд", "выключить свет", 10),
            ("Tarros, Tarros, можешь пожалуйста мне свет выключить через 30 секунд?", "свет выключить", 30),
            ("Charles, можешь выключить пожалуйста свет через час", "выключить свет", 3600),
            ("ты можешь мне через час включить чайник", "включить чайник", 3600),
            ("свет, свет выключи через час", "свет выключи", 3600),
            ("Чарльз, Чарльз, можешь выключить свет через час", "выключить свет", 3600),
            ("свет и телевизор выключи через час", "свет и телевизор выключи", 3600),
            ("tv выключи через час", "tv выключи", 3600),
            ("led ленту выключи через час", "led ленту выключи", 3600),
            ("свет на кухне выключи через час", "свет на кухне выключи", 3600),
        ] {
            assert_eq!(set(text), (command.to_string(), secs), "{text}");
        }
    }

    #[test]
    fn clock_time() {
        for (text, command, secs) in [
            ("выключи свет в 23:00", "выключи свет", 32_100),
            ("в 23:00 выключи свет на кухне", "выключи свет на кухне", 32_100),
            ("выключи телевизор в одиннадцать вечера", "выключи телевизор", 32_100),
            ("выключи телевизор в 11 ночи", "выключи телевизор", 32_100),
            ("завтра в 7 утра включи свет", "включи свет", 60_900),
            ("включи чайник в 7 часов", "включи чайник", 60_900),
            ("в полночь выключи все", "выключи все", 35_700),
            ("сегодня в 15 часов 30 минут открой шторы", "открой шторы", 5100),
            ("выключи свет в час ночи", "выключи свет", 39_300),
        ] {
            assert_eq!(set(text), (command.to_string(), secs), "{text}");
        }
    }

    #[test]
    fn leaves_other_phrases_alone() {
        for text in [
            "создай сценарий в 23:00 выключай свет", "каждый день в 23:00 выключи свет",
            "выключи свет", "поставь таймер на 30 минут", "таймер через 5 минут", "напомни через час выключить свет",
            "разбуди меня через 8 часов", "что будет через час", "выключи свет в 2 комнате",
            "поставь яркость на 30", "выключи музыку через колонку", "перемотай вперед на 5 минут",
            "какая погода в 15:00", "выключи музыку после этой песни", "не выключай свет через час",
            "отмени таймер", "отмени будильник на 7", "убери на кухне",
        ] {
            assert_eq!(parse(text, &now()), None, "{text}");
        }
        assert!(matches!(parse("выключи свет через 30", &now()), Some(Cmd::Clarify(_))));
        assert!(matches!(parse("включи свет и через час выключи", &now()), Some(Cmd::Clarify(_))));
        assert!(matches!(parse("выключи свет сегодня в 9 утра", &now()), Some(Cmd::Clarify(_))));
    }

    #[test]
    fn set_list_cancel_and_restart() {
        let path = file();
        let store = Delayed::open(&path);
        let say = |store: &Delayed, text: &str| store.run(parse(text, &now()).unwrap(), &now());
        assert_eq!(say(&store, "выключи свет через 30 минут"), "Запланировал: выключить свет через 30 минут.");
        assert_eq!(say(&store, "в 23:00 выключи телевизор"), "Запланировал: выключить телевизор сегодня в 23:00.");
        assert_eq!(say(&store, "через 1 минуту включи свет на кухне"), "Запланировал: включить свет на кухне через 1 минуту.");
        let store = Delayed::open(&path);
        assert_eq!(store.list().len(), 3);
        assert_eq!(say(&store, "что запланировано"),
            "Запланировано: включить свет на кухне сегодня в 14:06; выключить свет сегодня в 14:35; выключить телевизор сегодня в 23:00.");
        assert!(say(&store, "отмени отложенное").starts_with("Что отменить?"));
        assert_eq!(say(&store, "отмени выключение света"), "Отменил: выключить свет сегодня в 14:35.");
        assert!(say(&store, "отмени выключение пылесоса").starts_with("Такого не запланировано."));
        assert!(say(&store, "отмени все отложенные").starts_with("Отменил: "));
        assert!(Delayed::open(&path).list().is_empty());
        assert_eq!(say(&store, "отмени выключение света"), "Отложенных действий нет.");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn failed_answers_are_noticed() {
        for bad in ["Не получилось: сервер молчит.", "Home Assistant ответил 500", "Локальный режим: команда не распознана.",
            "Часть устройств не ответила."] {
            assert!(looks_failed(bad), "{bad}");
        }
        for good in ["", "Готово.", "Выключил свет.", "Уборка запущена."] {
            assert!(!looks_failed(good), "{good}");
        }
    }

    #[test]
    fn gates_and_locks_are_never_scheduled() {
        let path = file();
        let store = Delayed::open(&path);
        for text in ["открой ворота через 5 минут", "через час открой гараж", "в 23:00 закрой замок", "открой калитку через минуту"] {
            assert_eq!(store.run(parse(text, &now()).unwrap(), &now()), DANGEROUS_REPLY, "{text}");
        }
        assert_eq!(store.handle_tool(&json!({"action":"set","command":"открой ворота","minutes":1}), &now()), DANGEROUS_REPLY);
        assert!(store.list().is_empty());
        assert!(store.run(parse("выключи свет в гараже через час", &now()).unwrap(), &now()).starts_with("Запланировал"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn due_once_and_late_is_not_run() {
        let path = file();
        let store = Delayed::open(&path);
        let t = now().timestamp().as_second();
        store.add("выключи свет", t + 60).unwrap();
        store.add("выключи телевизор", t + 3600).unwrap();
        assert_eq!(store.take_due(t + 59), (vec![], vec![]));
        let (due, late) = store.take_due(t + 61);
        assert_eq!((due.len(), late.len()), (1, 0));
        assert_eq!(Delayed::open(&path).list().len(), 1, "выполненное не возвращается после перезапуска");
        let (due, late) = store.take_due(t + 3600 + LATE_LIMIT_S + 1);
        assert_eq!((due.len(), late.len()), (0, 1));
        assert!(store.list().is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn model_tool_with_every_field_filled() {
        // Аргументы из журнала #350: ChatGPT по подписке присылает и пустые поля.
        let path = file();
        let store = Delayed::open(&path);
        for (seconds, minutes) in [(60, 0), (0, 1)] {
            assert_eq!(store.handle_tool(&json!({"action":"set","command":"закрой окно в зимнем саду","seconds":seconds,"minutes":minutes,
                "hours":0,"time":"","date":"","id":"","all":false}), &now()), "Запланировал: закрыть окно в зимнем саду через 1 минуту.");
        }
        assert_eq!(store.list().len(), 1, "та же команда на то же время не двоится");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn model_tool() {
        let path = file();
        let store = Delayed::open(&path);
        let call = |v: Value| store.handle_tool(&v, &now());
        assert_eq!(call(json!({"action":"set","command":"Выключи свет","minutes":30})), "Запланировал: выключить свет через 30 минут.");
        assert_eq!(call(json!({"action":"set","command":"выключи телевизор через час","time":"23:00"})),
            "Запланировал: выключить телевизор сегодня в 23:00.");
        assert!(call(json!({"action":"set","command":"выключи свет"})).starts_with("Укажите время"));
        assert!(call(json!({"action":"cancel"})).starts_with("Уточни"));
        let id = store.list()[0].id.clone();
        assert!(call(json!({"action":"list"})).contains(&id));
        assert!(call(json!({"action":"cancel","id":id})).starts_with("Отменил"));
        assert!(call(json!({"action":"cancel","all":true})).starts_with("Отменил"));
        assert!(store.list().is_empty());
        let _ = std::fs::remove_file(path);
    }
}
