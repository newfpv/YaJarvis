//! Общая память Джарвиса: один разговор на все звонки и всех ассистентов, на годы.
//!   - Архив: каждая реплика с датой дописывается в chatgpt-chat-archive.jsonl (последние ~5000).
//!   - Досье «о хозяине»: имя, близкие, вкусы, привычки — копится всё время и переживает «Начать новый чат».
//!   - Конспект: договорённости и хронология недавних разговоров. Когда реплик вне конспекта набирается много,
//!     в паузе разговора текстовая модель дописывает старые реплики в досье и конспект.
//!   - Летопись: перед тем как старые реплики уходят из архива, модель сжимает их в запись месяца.
//!   - В начале звонка модель получает досье, конспект и последние реплики дословно, со временем.
//!   - Семейный слой: общие для всех профилей связи людей, события и договорённости. Хранится только
//!     в корневой памяти (chatgpt-chat.json) и подмешивается компактно к личной памяти профиля.
//!   - Жёсткий блок секретов: пароли, PIN/коды, токены и данные карт не попадают в память, архив и летопись.
//!   - recall_conversation ищет по архиву и летописи, edit_memory забывает и исправляет.
//!
//! «Начать новый чат» забывает конспект и недавние реплики (досье, летопись и архив остаются), «Стереть память» — всё.
//! Файлы те же, что у Go-версии: chatgpt-chat.json и chatgpt-chat-archive.jsonl.

use crate::plugins::BoxFut;
use jiff::{Timestamp, Zoned, civil::Date};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    io::{BufRead as _, Write as _},
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

/// В начале звонка: досье, конспект и последние реплики — не больше стольких букв.
pub const KEEP_CHARS: usize = 10000;
const COMPACT_AT: usize = 9000;
const COMPACT_KEEP: usize = 4500;
// Many short exchanges can be expensive even when they fit the character budget.
const COMPACT_MAX: usize = 8_000;
const COMPACT_TURNS: usize = 32;
const PROFILE_MAX: usize = 4000;
const SUMMARY_MAX: usize = 2500;
const CHRONICLE_MAX: usize = 1500;
/// Компактный семейный слой: связи, общие факты, события — короткими строками.
/// В системный промпт не подмешивается: чтобы не занимать контекст, его ищут через recall_conversation.
const FAMILY_MAX: usize = 2000;
const COMPACT_IDLE: Duration = Duration::from_secs(45);
// Both attempts must finish before the panel's three-minute request deadline.
const COMPACT_BUDGET: Duration = Duration::from_secs(165);
const RECALL_MAX: usize = 4000;
const ARCHIVE_HARD: usize = 8000;
const ARCHIVE_MAX: usize = 5000;
const RECENT_CAP: usize = 256;
const FORGET_QUIET: i64 = 600;
const TEXT_MAX: usize = 20000;

pub const NO_SUMMARIZER: &str = "конспект не делается: память выключена или нет ни подписки ChatGPT, ни ключей Gemini и OpenAI";
pub const BUSY: &str = "память уже обновляется — подождите минуту";

fn is_zero(n: &i64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ChatTurn {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub n: i64,
    #[serde(default)]
    pub ts: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bot: String,
}

impl ChatTurn {
    fn size(&self) -> usize {
        runes(&self.user) + runes(&self.bot)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChronMonth {
    pub month: String,
    pub text: String,
    pub turns: i64,
}

/// Что лежит в chatgpt-chat.json.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    id: String,
    since: i64,
    #[serde(skip_serializing_if = "is_zero")]
    from: i64,
    #[serde(skip_serializing_if = "is_zero")]
    next: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    profile: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    summary: String,
    #[serde(skip_serializing_if = "is_zero")]
    summary_upto: i64,
    #[serde(skip_serializing_if = "is_zero")]
    summary_at: i64,
    /// Семейный (общий) слой: связи людей, общие факты и события. Хранится только в общей
    /// памяти (chatgpt-chat.json), чтобы быть доступным всем профилям дома.
    #[serde(skip_serializing_if = "String::is_empty")]
    family: String,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::settings::nd")]
    chronicle: Vec<ChronMonth>,
    /// формат до 0.9.67: при загрузке переезжают в архив
    #[serde(skip_serializing, deserialize_with = "crate::settings::nd")]
    turns: Vec<ChatTurn>,
}

/// Текстовая модель без инструментов: (instructions, text) → ответ.
pub type Summarizer = Arc<dyn Fn(String, String) -> BoxFut<Result<String, String>> + Send + Sync>;

#[derive(Default)]
struct St {
    d: Saved,
    recent: Vec<ChatTurn>,
    archive_len: usize,
    archive_first_ts: Option<i64>,
    chat_turns: usize,
    compacting: bool,
    running: bool,
    again: bool,
    folding: bool,
    timer: u64,
    fail_until: i64,
    /// Сколько таймаутов конспекта подряд: каждый удваивает паузу.
    slow_fails: u32,
    profile_rev: u64,
    epoch: u64,
    edits: Vec<(String, String)>,
    forgets: Vec<(Vec<String>, i64)>,
}

pub struct Memory {
    path: PathBuf,
    profiles: Mutex<std::collections::HashMap<String, Arc<Memory>>>,
    /// Для профильной памяти — корневая (общая) память дома: оттуда берётся семейный слой.
    root: std::sync::OnceLock<Arc<Memory>>,
    st: Mutex<St>,
    enabled: Box<dyn Fn() -> bool + Send + Sync>,
    clock: Box<dyn Fn() -> Zoned + Send + Sync>,
    summarize: Mutex<Option<Summarizer>>,
    rt: Option<tokio::runtime::Handle>,
}

fn runes(s: &str) -> usize {
    s.chars().count()
}

pub fn clip(s: &str, n: usize) -> String {
    if runes(s) > n { format!("{}…", s.chars().take(n).collect::<String>()) } else { s.to_string() }
}

fn or<'a>(s: &'a str, def: &'a str) -> &'a str {
    if s.trim().is_empty() { def } else { s }
}

/// Последние реплики, всего не больше chars букв (но хотя бы одна).
fn tail(turns: &[ChatTurn], chars: usize) -> &[ChatTurn] {
    let (mut n, mut i) = (0, turns.len());
    while i > 0 {
        n += turns[i - 1].size();
        if n > chars && i < turns.len() {
            break;
        }
        i -= 1;
    }
    &turns[i..]
}

fn size(turns: &[ChatTurn]) -> usize {
    turns.iter().map(ChatTurn::size).sum()
}

pub(crate) fn summary_timeout(error: &str) -> bool {
    let message = error.to_lowercase();
    ["не ответил вовремя", "не ответила за 2 минуты", "таймаут", "timed out", "timeout"]
        .iter().any(|part| message.contains(part))
}

fn summary_input(saved: &Saved, family: &str, old: &[ChatTurn], now: &Zoned) -> String {
    // Прежний семейный слой нужен модели, чтобы обновлять и не терять старые общие факты:
    // слияние без него может принять новый факт про тех же людей за замену старого.
    format!(
        "Досье на хозяина (прежнее):\n{}\n\nПрежний конспект:\n{}\n\nПрежний семейный слой:\n{}\n\nНовые реплики (добавь их в досье, конспект и семейный слой):\n{}",
        or(&saved.profile, "пока пусто"),
        or(&saved.summary, "пока пусто"),
        or(family, "пока пусто"),
        transcript(old, now, false)
    )
}

const MONTHS_GEN: [&str; 12] = ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"];
const MONTHS: [&str; 12] = ["январь", "февраль", "март", "апрель", "май", "июнь", "июль", "август", "сентябрь", "октябрь", "ноябрь", "декабрь"];
const WEEKDAYS: [&str; 7] = ["воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота"];

/// «2026-11» → «ноябрь 2026».
pub fn month_label(m: &str) -> String {
    let mut it = m.splitn(2, '-');
    match (it.next().and_then(|y| y.parse::<i32>().ok()), it.next().and_then(|x| x.parse::<usize>().ok())) {
        (Some(y), Some(mo)) if (1..=12).contains(&mo) && m.len() == 7 => format!("{} {y}", MONTHS[mo - 1]),
        _ => m.to_string(),
    }
}

/// «вчера, пятница 14 ноября»; relative=false — без «сегодня/вчера» (для памяти, она живёт долго).
fn day_label(d: Date, now: &Zoned, relative: bool) -> String {
    let mut s = format!("{} {} {}", WEEKDAYS[d.weekday().to_sunday_zero_offset() as usize], d.day(), MONTHS_GEN[d.month() as usize - 1]);
    if d.year() != now.year() {
        s += &format!(" {}", d.year());
    }
    if relative {
        let days = d.until(now.date()).map(|x| x.get_days()).unwrap_or(-1);
        match days {
            0 => s = format!("сегодня, {s}"),
            1 => s = format!("вчера, {s}"),
            2 => s = format!("позавчера, {s}"),
            _ => {}
        }
    }
    s
}

fn at(ts: i64, now: &Zoned) -> Zoned {
    Timestamp::from_second(ts).unwrap_or(Timestamp::UNIX_EPOCH).to_zoned(now.time_zone().clone())
}

/// Реплики по дням: «— вчера, пятница 14 ноября —», «18:05 Человек: …», «18:05 Джарвис: …».
fn transcript(turns: &[ChatTurn], now: &Zoned, relative: bool) -> String {
    let mut b = String::new();
    let (mut day, mut prev) = (String::new(), 0i64);
    for t in turns {
        let tm = at(t.ts, now);
        let d = day_label(tm.date(), now, relative);
        if d != day {
            b += &format!("— {d} —\n");
            day = d;
        } else if prev != 0 && t.n > prev + 1 {
            b += "…\n";
        }
        prev = t.n;
        let hm = tm.strftime("%H:%M").to_string();
        if !t.user.is_empty() {
            b += &format!("{hm} Человек: {}\n", t.user);
        }
        if !t.bot.is_empty() {
            b += &format!("{hm} Джарвис: {}\n", t.bot);
        }
    }
    b.trim_end_matches('\n').to_string()
}

const MEMORY_RULES: &str = "Ты ведёшь долгую память голосового ассистента Джарвиса в умной колонке хозяина — на годы: через год Джарвис должен знать хозяина как близкий друг. \
«Человек» — хозяин (или кто-то в доме), «Джарвис» — ассистент; в квадратных скобках — что Джарвис сделал на колонке. \
По-русски, коротко, только факты из реплик — ничего не выдумывай. Всегда пиши, кто что сказал или сделал: «хозяин рассказал…», \
«хозяин просил…», «Джарвис посоветовал…». Даты — «14.11» (и время, если важно). Пропускай мелочи: громкость, свет, «спасибо», ошибки и повторы команд. \
Факты с пометкой «хозяин сам попросил запомнить» важнее всего и заменяют противоречащие им. Без вступлений и пояснений.\n\n";

static COMPACT_INSTRUCTIONS: LazyLock<String> = LazyLock::new(|| {
    MEMORY_RULES.to_string()
        + "Тебе дают досье на хозяина, прежний конспект, прежний СЕМЕЙНЫЙ слой (если есть) и новые реплики по дням. Верни ЦЕЛИКОМ обновлённые досье, конспект и семейный слой — они заменят прежние — \
строго в четырёх разделах, каждый заголовок на отдельной строке:\nО ХОЗЯИНЕ:\nСЕМЬЯ:\nДОГОВОРЁННОСТИ:\nХРОНОЛОГИЯ:\n\
- О ХОЗЯИНЕ — досье: имя, близкие и питомцы, работа и учёба, вкусы (музыка, еда, фильмы, игры), привычки и распорядок, \
здоровье (если сам рассказал), дом и устройства, планы и мечты, как с ним лучше говорить. Перенеси всё из прежнего досье и добавь новое. \
Досье — СПИСКОМ: каждый факт на отдельной строке, начиная с «- », одна мысль на строку; сплошным абзацем не пиши. \
Не длиннее 4000 знаков. Сохраняй ВСЕ факты из прежнего досье, включая локальные мемы, шутки, маты, особые фразы-реакции и пометки хозяина — ничего из прежнего досье не выкидывай и не цензурируй; когда места мало, сжимай формулировки, но смысл и детали не теряй.\n\
- ДОГОВОРЁННОСТИ — обещания, планы, напоминания с датами; прошедшее и выполненное убирай.\n\
- ХРОНОЛОГИЯ — по дням: о чём говорили и что решили. Свежие дни подробнее, старше недели — строка на день, старше месяца — строка на неделю. \
Не длиннее 2000 знаков.\n\
- СЕМЬЯ — общий семейный слой для всех людей дома: связи между людьми (кто кому кем приходится, пары, дети, родители, друзья), \
общие факты и совместные события (поездки, праздники, договорённости), а также то, что касается нескольких людей; \
короткими строками «- факт», одна мысль на строку. Личные вкусы и привычки одного человека сюда не переноси; \
ничего из прежнего семейного слоя не выкидывай, только дополняй и сжимай формулировки. Не длиннее 2000 знаков."
});

static CHRONICLE_INSTRUCTIONS: LazyLock<String> = LazyLock::new(|| {
    MEMORY_RULES.to_string()
        + "Тебе дают реплики за часть месяца (и прежнюю запись летописи за этот месяц, если она есть). Эти реплики уходят из архива навсегда, \
поэтому сохрани всё ценное. Верни запись летописи за месяц ЦЕЛИКОМ: о чём говорили, что хозяин рассказал о себе и близких, \
что решили и о чём договорились, что Джарвис советовал и делал — по датам. Не длиннее 1500 знаков."
});

const EDIT_INSTRUCTIONS: &str = "Ты правишь долгую память голосового ассистента Джарвиса по просьбе хозяина. Тебе дают, что забыть и что запомнить, \
и текущую память. Убери ВСЁ, что относится к забываемому (и прямые упоминания, и выводы из него), \
впиши то, что надо запомнить, с пометкой «хозяин сам попросил запомнить», остальное оставь как было, слово в слово. \
Верни память ЦЕЛИКОМ в том же виде, без пояснений.";

/// Семейный слой (общий для всех людей дома): короткие факты о связях, общих событиях и договорённостях.
fn sections_with_family(out: &str) -> (String, String, String, bool) {
    let cut = |l: &str, set: &str| l.trim().trim_matches(|c| set.contains(c)).to_string();
    let head = |l: &str| {
        let u = cut(l, "#*: ").to_uppercase();
        if u.starts_with("О ХОЗЯИНЕ") {
            "p"
        } else if u.starts_with("СЕМЬЯ") || u.starts_with("СЕМЕЙН") {
            "f"
        } else if u.starts_with("ДОГОВОР") || u.starts_with("ХРОНОЛОГ") {
            "s"
        } else {
            ""
        }
    };
    let (mut p, mut s, mut f) = (vec![], vec![], vec![]);
    let (mut cur, mut ok) = ("", false);
    for l in out.trim().split('\n') {
        let h = head(l);
        if !h.is_empty() && runes(l.trim()) < 40 {
            cur = h;
            ok |= h == "p";
            if h == "s" {
                s.push(cut(l, "#* "));
            }
            continue;
        }
        match cur {
            "p" => p.push(l.to_string()),
            "s" => s.push(l.to_string()),
            "f" => f.push(l.to_string()),
            _ => {}
        }
    }
    if !ok {
        return (String::new(), out.trim().to_string(), String::new(), false);
    }
    (
        p.join("\n").trim().to_string(),
        s.join("\n").trim().to_string(),
        f.join("\n").trim().to_string(),
        true,
    )
}

/// Ответ модели на три раздела: досье (О ХОЗЯИНЕ) и конспект (остальное). ok=false — разделов нет.
pub fn sections(out: &str) -> (String, String, bool) {
    let cut = |l: &str, set: &str| l.trim().trim_matches(|c| set.contains(c)).to_string();
    let head = |l: &str| {
        let u = cut(l, "#*: ").to_uppercase();
        if u.starts_with("О ХОЗЯИНЕ") {
            "p"
        } else if u.starts_with("ДОГОВОР") || u.starts_with("ХРОНОЛОГ") {
            "s"
        } else {
            ""
        }
    };
    let (mut p, mut s) = (vec![], vec![]);
    let (mut cur, mut ok) = ("", false);
    for l in out.trim().split('\n') {
        let h = head(l);
        if !h.is_empty() && runes(l.trim()) < 40 {
            cur = h;
            ok |= h == "p";
            if h == "s" {
                s.push(cut(l, "#* "));
            }
            continue;
        }
        match cur {
            "p" => p.push(l.to_string()),
            "s" => s.push(l.to_string()),
            _ => {}
        }
    }
    if !ok {
        return (String::new(), out.trim().to_string(), false);
    }
    (p.join("\n").trim().to_string(), s.join("\n").trim().to_string(), true)
}

/// Досье списком «- факт» по строке; сплошной абзац режется по предложениям.
pub fn profile_lines(s: &str) -> String {
    let mut out = vec![];
    for l in s.split('\n') {
        let l = l.trim().trim_start_matches(['-', '•', '*']).trim();
        if l.is_empty() {
            continue;
        }
        let r: Vec<char> = l.chars().collect();
        let mut start = 0;
        let mut i = 0;
        while i + 2 < r.len() {
            if matches!(r[i], '.' | '!' | '?') && r[i + 1] == ' ' && (r[i + 2].is_uppercase() || r[i + 2] == '«') {
                out.push(format!("- {}", r[start..=i].iter().collect::<String>().trim()));
                start = i + 2;
            }
            i += 1;
        }
        out.push(format!("- {}", r[start..].iter().collect::<String>().trim()));
    }
    out.join("\n")
}

fn profile_terms(line: &str) -> Vec<String> {
    let mut terms = recall_terms(line);
    if terms.is_empty() {
        for w in words(&line.to_lowercase().replace('ё', "е")) {
            if w.chars().count() >= 2 && !terms.contains(&w) {
                terms.push(w);
            }
        }
    }
    terms
}

fn line_covered_by(old_line: &str, new_lines: &[(String, Vec<String>)]) -> bool {
    let body = old_line.trim().trim_start_matches(['-', '•', '*']).trim().to_lowercase();
    if body.is_empty() {
        return true;
    }
    let old_terms = profile_terms(old_line);
    for (new_lower, new_words) in new_lines {
        if new_lower.contains(&body) || body.contains(new_lower.as_str()) {
            return true;
        }
        if !old_terms.is_empty() {
            let need = if old_terms.len() <= 2 { old_terms.len() } else { old_terms.len().div_ceil(2) };
            let matched = old_terms
                .iter()
                .filter(|t| new_words.iter().any(|w| w.starts_with(t.as_str())))
                .count();
            if matched >= need {
                return true;
            }
        }
    }
    false
}

/// Объединить прежнее досье с обновлённым, не теряя факты, которые модель не упомянула.
fn merge_profile(old: &str, new: &str, forget_terms: &[Vec<String>], max_chars: usize) -> String {
    let old_norm = profile_lines(old);
    let new_norm = profile_lines(new);
    let new_entries: Vec<String> = new_norm.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    let new_index: Vec<(String, Vec<String>)> = new_entries
        .iter()
        .map(|l| {
            let body = l.trim().trim_start_matches(['-', '•', '*']).trim().to_lowercase();
            let ws = words(&body.replace('ё', "е"));
            (body, ws)
        })
        .collect();

    let mut combined: Vec<String> = vec![];
    for line in old_norm.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !forget_terms.is_empty() && forget_terms.iter().any(|t| !t.is_empty() && score_text(line, t) >= t.len()) {
            continue;
        }
        if !line_covered_by(line, &new_index) {
            combined.push(line.to_string());
        }
    }
    for line in new_entries {
        if !forget_terms.is_empty() && forget_terms.iter().any(|t| !t.is_empty() && score_text(&line, t) >= t.len()) {
            continue;
        }
        if !combined.iter().any(|existing| existing == &line) {
            combined.push(line);
        }
    }
    let total_len = |lines: &[String]| lines.iter().map(|l| runes(l)).sum::<usize>() + lines.len().saturating_sub(1);
    while combined.len() > 1 && total_len(&combined) > max_chars {
        if let Some(pos) = combined.iter().position(|l| !l.to_lowercase().contains("попросил запомнить")) {
            combined.remove(pos);
        } else {
            break;
        }
    }
    clip(&combined.join("\n"), max_chars)
}

/// Убрать строки, где есть все слова.
fn drop_lines(text: &str, terms: &[String]) -> String {
    if terms.is_empty() {
        return text.to_string();
    }
    text.split('\n').filter(|l| score_text(l, terms) < terms.len()).collect::<Vec<_>>().join("\n")
}

// ---- «вспомни»

static RECALL_STOP: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    "что как про мне мной меня тебе тебя это этот эта эти этом был была было были какой какая какое какие когда где там тут \
все всё весь вся его её она они оно так уже ещё или для при над под без ним ней них кто чем чём нибудь либо тоже свой своя мой моя мои твой твоя твои \
говорил говорила говорили сказал сказала сказали советовал советовала спрашивал спрашивала рассказывал рассказывала рассказал рассказала \
вспомни вспомнить помнишь напомни разговор разговоре разговаривали обсуждали говорили беседа забудь забыть запомни запомнить \
вчера сегодня позавчера утром днём днем вечером ночью неделе недавно прошлой прошлый раньше тогда давно \
джарвис хозяин хозяина хозяину человек нас нам наш наша наши ваш день"
        .split_whitespace()
        .collect()
});

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
}

/// Корни слов запроса: «пиццу» и «пицца» → «пицц».
pub fn recall_terms(q: &str) -> Vec<String> {
    let mut out = vec![];
    let mut seen = HashSet::new();
    for w in words(&q.to_lowercase()) {
        let r: Vec<char> = w.replace('ё', "е").chars().collect();
        if r.len() < 3 || RECALL_STOP.contains(w.as_str()) {
            continue;
        }
        let r = if r.len() > 4 { &r[..6.min(4.max(r.len() - 2))] } else { &r[..] };
        let s: String = r.iter().collect();
        if seen.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

/// Сколько корней из terms есть в тексте (как начало слова).
fn score_text(text: &str, terms: &[String]) -> usize {
    let ws = words(&text.to_lowercase().replace('ё', "е"));
    terms.iter().filter(|t| ws.iter().any(|w| w.starts_with(t.as_str()))).count()
}

fn score(t: &ChatTurn, terms: &[String]) -> usize {
    score_text(&format!("{} {}", t.user, t.bot), terms)
}

/// День из параметра date («2026-11-15») или из слов «сегодня/вчера/позавчера» в запросе.
fn recall_day(date: &str, q: &str, now: &Zoned) -> Option<Date> {
    if let Ok(d) = date.trim().parse::<Date>() {
        return Some(d);
    }
    let q = format!("{q} {date}").to_lowercase();
    let back = |n: i64| now.date().checked_sub(jiff::Span::new().days(n)).ok();
    if q.contains("позавчера") {
        back(2)
    } else if q.contains("вчера") {
        back(1)
    } else if q.contains("сегодня") {
        Some(now.date())
    } else {
        None
    }
}

/// Ответ без модели стоит запомнить: ошибки не запоминаем, иначе модель потом повторяет их.
pub fn worthy(answer: &str) -> bool {
    let a = answer.to_lowercase();
    ![
        "недоступ", "не подключ", "ошибк", "не удалось", "не получилось", "не отвеча", "не нашл",
        // модель назвала себя не Джарвисом — в память не берём, иначе следующий разговор повторит
        "я chatgpt", "я — chatgpt", "я gpt", "я gemini", "я — gemini", "я grok", "я языковая модель", "я большая языковая модель", "я — языковая модель",
    ]
    .iter()
    .any(|b| a.contains(b))
}

/// Реплика архива для панели.
#[derive(Serialize)]
pub struct PanelTurn {
    pub n: i64,
    pub ts: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bot: String,
    pub day: String,
}

pub const SECRET_REFUSAL: &str =
    "Пароли, PIN-коды, токены, ключи, кодовые слова и данные карт я не запоминаю — так безопаснее. Скажи, что нужно сохранить, без секрета.";

fn memory_text(s: &str) -> Result<String, String> {
    let s = s.replace("\r\n", "\n").trim().to_string();
    if runes(&s) > TEXT_MAX {
        return Err("слишком длинно: память должна быть короткой, иначе Джарвис будет путаться".into());
    }
    Ok(s)
}

/// Номер банковской карты: 13–19 цифр подряд или группами через пробел/дефис.
fn card_number_like(lower: &str) -> bool {
    let mut digits = 0usize;
    for c in lower.chars() {
        if c.is_ascii_digit() {
            digits += 1;
            if digits > 19 {
                digits = 0;
            }
        } else if c == ' ' || c == '-' || c == '—' {
            continue;
        } else {
            if (13..=19).contains(&digits) {
                return true;
            }
            digits = 0;
        }
    }
    (13..=19).contains(&digits)
}

/// Похоже ли сказанное на секрет: пароль, PIN, код двери, токен, номер карты. Нужен сам секрет, а не разговор
/// о нём: «как сбросить пароль» и «серия 2024 года» помнить можно.
pub fn looks_like_secret(s: &str) -> bool {
    s.lines().any(secret_line)
}

fn secret_line(line: &str) -> bool {
    let lower = line.to_lowercase().replace('ё', "е");
    if card_number_like(&lower) {
        return true;
    }
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let has = |keys: &[&str]| words.iter().any(|w| keys.contains(w));
    let starts = |keys: &[&str]| words.iter().any(|w| keys.iter().any(|k| w.starts_with(k)));
    let digits = |n: usize| lower.split(|c: char| !c.is_ascii_digit()).any(|run| run.len() >= n);
    // «пароль от вайфая: qwerty» — значение сразу за словом. «Пароль меняется в настройках: …» — уже рассказ.
    let named = |keys: &[&str]| {
        lower.split_once([':', '=']).is_some_and(|(before, after)| {
            !after.trim().is_empty()
                && before.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).rev().take(3).any(|w| keys.iter().any(|k| w.starts_with(k)))
        })
    };
    let owned = has(&["мой", "моя", "мое", "мои", "наш", "наша", "запомни", "запиши", "сохрани"]);
    let password = ["парол", "password", "passwd", "passphrase", "пинкод", "кодовое", "codeword"];
    if starts(&password) && (owned || digits(3) || named(&password)) {
        return true;
    }
    let key = ["токен", "token", "apikey", "логин", "login", "pwd"];
    if has(&key) && (digits(3) || named(&key)) {
        return true;
    }
    if has(&["pin", "пин", "cvv", "cvc"]) && (owned || digits(3)) {
        return true;
    }
    let phrases = ["код от", "код двери", "код домофона", "код замка", "код сигнализации", "код доступа", "ключ от", "ключ доступа"];
    if phrases.iter().any(|p| lower.contains(p)) && (digits(1) || named(&["код", "ключ"])) {
        return true;
    }
    (has(&["код", "code", "iban", "снилс"]) || starts(&["паспорт", "домофон", "сигнализац"])) && digits(4)
}

/// Есть ли секрет в том, что добавили. Записанное раньше остаётся: его можно править и удалять.
fn adds_secret(old: &str, new: &str) -> bool {
    let bare = |l: &str| l.trim().trim_start_matches("- ").trim().to_string();
    let known: std::collections::HashSet<String> = old.lines().map(bare).collect();
    new.lines().any(|l| looks_like_secret(l) && !known.contains(&bare(l)))
}

/// Секретная ли реплика (вопрос или ответ): такие не попадают в архив и память.
fn is_secret_turn(t: &ChatTurn) -> bool {
    looks_like_secret(&t.user) || looks_like_secret(&t.bot)
}

/// Служебная область для гостя/неузнанного голоса: память в ней выключена наглухо.
pub const GUEST_SCOPE: &str = "guest";

/// Область личной памяти для текущего разговора.
/// В режиме «по людям» — по уверенно узнанному голосовому слепку (один ассистент на всех);
/// неузнанный/неуверенный голос в голосовом разговоре — гость без памяти (не общая корневая!).
/// Иначе — как раньше: отдельная память профиля при `separate`, либо общая корневая.
pub fn memory_scope(store: &crate::settings::Store, s: &crate::settings::Settings, profile_id: &str) -> Option<String> {
    if s.memory.people {
        if store.dialog_voice_active() {
            if let Some(sp) = store
                .dialog_speaker()
                .filter(|m| m.confident && !m.id.trim().is_empty() && m.memory)
            {
                return Some(format!("person/{}", sp.id));
            }
            return Some(GUEST_SCOPE.to_string());
        }
        // Текст в панели/кнопка без голосового узнавания — не гость, обычная память по настройкам ниже.
        return None;
    }
    s.memory.separate.then(|| profile_id.to_string())
}

impl St {
    fn from_n(&self, n: i64) -> &[ChatTurn] {
        let i = self.recent.partition_point(|t| t.n < n);
        &self.recent[i..]
    }

    /// Реплики текущего чата, ещё не попавшие в конспект.
    fn pending(&self) -> &[ChatTurn] {
        self.from_n(self.d.from.max(self.d.summary_upto + 1))
    }

    fn push_recent(&mut self, t: ChatTurn) {
        self.recent.push(t);
        if self.recent.len() > RECENT_CAP {
            let drop = self.recent.len() - RECENT_CAP;
            self.recent.drain(..drop);
        }
    }

    fn set_month(&mut self, month: &str, text: String, turns: i64) {
        if let Some(m) = self.d.chronicle.iter_mut().find(|m| m.month == month) {
            m.text = text;
            m.turns += turns;
            return;
        }
        self.d.chronicle.push(ChronMonth { month: month.into(), text, turns });
        self.d.chronicle.sort_by(|a, b| a.month.cmp(&b.month));
    }

    fn reset(&mut self) {
        self.timer += 1;
        self.d.id = crate::chatgpt::new_id();
        self.d.since = Timestamp::now().as_second();
        self.d.from = self.d.next;
        self.chat_turns = 0;
        self.d.summary.clear();
        self.d.summary_upto = 0;
    }
}

fn stream_archive<F: FnMut(ChatTurn) -> bool>(path: &std::path::Path, mut f: F) {
    let Ok(file) = std::fs::File::open(path) else { return };
    let mut rd = std::io::BufReader::with_capacity(8192, file);
    let mut line = Vec::with_capacity(512);
    loop {
        line.clear();
        match rd.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if let Ok(t) = serde_json::from_slice::<ChatTurn>(&line)
                    && (!t.user.is_empty() || !t.bot.is_empty())
                    && !f(t)
                {
                    break;
                }
            }
        }
    }
}

impl Memory {
    pub fn load(path: PathBuf, enabled: Box<dyn Fn() -> bool + Send + Sync>, clock: Box<dyn Fn() -> Zoned + Send + Sync>) -> Arc<Memory> {
        let mut st = St { d: read_chat(&path), ..Default::default() };
        let m = Memory { path, profiles: Mutex::default(), root: std::sync::OnceLock::new(), st: Mutex::default(), enabled, clock, summarize: Mutex::default(), rt: tokio::runtime::Handle::try_current().ok() };
        let mut dirty = false;
        st.d.next = st.d.next.max(1);
        st.d.from = st.d.from.max(1);
        if st.d.id.is_empty() {
            st.d.id = crate::chatgpt::new_id();
            st.d.since = Timestamp::now().as_second();
            dirty = true;
        }
        let mut recent_q: VecDeque<ChatTurn> = VecDeque::with_capacity(RECENT_CAP);
        let mut sorted_valid = true;
        let mut prev_n = 0i64;
        stream_archive(&m.archive_path(), |t| {
            if t.n == 0 || t.n < prev_n {
                sorted_valid = false;
            }
            prev_n = prev_n.max(t.n);
            if t.n >= st.d.next {
                st.d.next = t.n + 1;
            }
            if st.archive_first_ts.is_none() {
                st.archive_first_ts = Some(t.ts);
            }
            if t.n >= st.d.from {
                st.chat_turns += 1;
            }
            st.archive_len += 1;
            if recent_q.len() == RECENT_CAP {
                recent_q.pop_front();
            }
            recent_q.push_back(t);
            true
        });
        st.recent = recent_q.into_iter().collect();

        let mut legacy = Vec::new();
        if !st.d.turns.is_empty() && st.archive_len == 0 {
            legacy = std::mem::take(&mut st.d.turns);
            dirty = true;
        } else if !st.d.turns.is_empty() {
            st.d.turns.clear();
            dirty = true;
        }

        if !legacy.is_empty() || !sorted_valid {
            let mut all = if !legacy.is_empty() {
                legacy
            } else {
                let mut v = Vec::with_capacity(st.archive_len);
                stream_archive(&m.archive_path(), |t| {
                    v.push(t);
                    true
                });
                v.sort_by_key(|t| t.n);
                v
            };
            st.d.next = 1;
            for t in all.iter_mut() {
                if t.n == 0 {
                    t.n = st.d.next;
                }
                if t.n >= st.d.next {
                    st.d.next = t.n + 1;
                }
            }
            if all.len() > ARCHIVE_HARD {
                let from = all.len() - ARCHIVE_MAX;
                all.drain(..from);
            }
            m.write_archive_slice(&all);
            m.sync_stats(&mut st, &all);
        } else if st.archive_len > ARCHIVE_HARD {
            let drop_n = st.archive_len - ARCHIVE_MAX;
            m.filter_rewrite_archive(&mut st, drop_n, |_| true);
        }
        if dirty {
            m.save(&st);
        }
        *m.st.lock().unwrap() = st;
        Arc::new(m)
    }

    fn now(&self) -> Zoned {
        (self.clock)()
    }

    /// Keep the shared chat untouched when the user opts in. Personal
    /// archives use stable internal ids, never an assistant's display name.
    pub fn scoped(self: &Arc<Self>, id: Option<&str>) -> Arc<Self> {
        let Some(id) = id else { return self.clone() };
        let mut profiles = self.profiles.lock().unwrap();
        profiles.entry(id.to_owned()).or_insert_with(|| {
            use sha2::{Digest, Sha256};
            let dir = self.path.with_file_name("profile-memory");
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("{:x}.json", Sha256::digest(id.as_bytes())));
            let (enabled, clock) = (Arc::downgrade(self), Arc::downgrade(self));
            let guest = id == GUEST_SCOPE;
            let m = Self::load(
                path,
                Box::new(move || !guest && enabled.upgrade().is_some_and(|m| m.enabled())),
                Box::new(move || clock.upgrade().map_or_else(Zoned::now, |m| (m.clock)())),
            );
            if !guest {
                m.set_summarizer(self.summarize.lock().unwrap().clone());
            }
            let _ = m.root.set(self.clone());
            m
        }).clone()
    }

    /// Галочка «Запоминать разговоры».
    pub fn enabled(&self) -> bool {
        (self.enabled)()
    }

    /// Чем сжимать старые реплики (None — не сжимать).
    pub fn set_summarizer(self: &Arc<Self>, f: Option<Summarizer>) {
        *self.summarize.lock().unwrap() = f;
        let mut st = self.st.lock().unwrap();
        self.schedule(&mut st);
    }

    fn archive_path(&self) -> PathBuf {
        let stem = self.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        self.path.with_file_name(format!("{stem}-archive.jsonl"))
    }

    fn write_archive_slice(&self, turns: &[ChatTurn]) {
        let p = self.archive_path();
        let tmp = p.with_extension("jsonl.tmp");
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        if let Ok(file) = o.open(&tmp) {
            let mut wr = std::io::BufWriter::with_capacity(8192, file);
            for t in turns {
                let _ = serde_json::to_writer(&mut wr, t);
                let _ = wr.write_all(b"\n");
            }
            if wr.flush().is_ok() && wr.get_ref().sync_all().is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }

    fn sync_stats(&self, st: &mut St, turns: &[ChatTurn]) {
        st.archive_len = turns.len();
        st.archive_first_ts = turns.first().map(|t| t.ts);
        st.chat_turns = turns.iter().filter(|t| t.n >= st.d.from).count();
        let start = turns.len().saturating_sub(RECENT_CAP);
        st.recent = turns[start..].to_vec();
    }

    fn filter_rewrite_archive<F: FnMut(&ChatTurn) -> bool>(
        &self,
        st: &mut St,
        skip_first: usize,
        mut keep: F,
    ) -> usize {
        let p = self.archive_path();
        let tmp = p.with_extension("jsonl.tmp");
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let Ok(file) = o.open(&tmp) else { return 0 };
        let mut wr = std::io::BufWriter::with_capacity(8192, file);
        let mut seen = 0usize;
        let mut kept = 0usize;
        let mut removed = 0usize;
        let mut first_ts = None;
        let mut chat_turns = 0usize;
        let mut recent_q = VecDeque::with_capacity(RECENT_CAP);
        stream_archive(&p, |t| {
            let drop = seen < skip_first || !keep(&t);
            seen += 1;
            if drop {
                removed += 1;
                return true;
            }
            let _ = serde_json::to_writer(&mut wr, &t);
            let _ = wr.write_all(b"\n");
            kept += 1;
            if first_ts.is_none() {
                first_ts = Some(t.ts);
            }
            if t.n >= st.d.from {
                chat_turns += 1;
            }
            if recent_q.len() == RECENT_CAP {
                recent_q.pop_front();
            }
            recent_q.push_back(t);
            true
        });
        if wr.flush().is_ok() && wr.get_ref().sync_all().is_ok() && std::fs::rename(&tmp, &p).is_ok() {
            st.archive_len = kept;
            st.archive_first_ts = first_ts;
            st.chat_turns = chat_turns;
            st.recent = recent_q.into_iter().collect();
        } else {
            let _ = std::fs::remove_file(&tmp);
            return 0;
        }
        removed
    }

    fn append_archive(&self, st: &mut St, t: &ChatTurn) {
        let mut o = std::fs::OpenOptions::new();
        o.append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        if let Ok(mut f) = o.open(self.archive_path()) {
            let mut line = serde_json::to_vec(t).unwrap_or_default();
            line.push(b'\n');
            let _ = f.write_all(&line);
        }
        st.archive_len += 1;
        if st.archive_first_ts.is_none() {
            st.archive_first_ts = Some(t.ts);
        }
        if t.n >= st.d.from {
            st.chat_turns += 1;
        }
        st.push_recent(t.clone());
        if st.archive_len > ARCHIVE_HARD {
            // сжимать в летопись нечем (нет модели) — старое выкидываем, раз в несколько тысяч реплик
            let drop = st.archive_len - ARCHIVE_MAX;
            self.filter_rewrite_archive(st, drop, |_| true);
            log::info!("память: архив переполнен, а сжать в летопись нечем — {drop} старых реплик удалено");
        }
    }

    fn backup(&self) {
        if let Ok(bytes) = std::fs::read(&self.path)
            && !bytes.is_empty()
        {
            let _ = crate::settings::write_atomic(&self.path.with_extension("bak.json"), &bytes, 0o600);
        }
    }

    fn save(&self, st: &St) {
        let Ok(b) = serde_json::to_vec(&st.d) else { return };
        let _ = crate::settings::write_atomic(&self.path, &b, 0o600);
    }

    /// Номер беседы для ChatGPT (один на все звонки).
    pub fn thread(&self) -> String {
        self.st.lock().unwrap().d.id.clone()
    }

    /// Реплика закончилась: запомнить вопрос и ответ.
    pub fn add(self: &Arc<Self>, user: &str, bot: &str) {
        let (user, bot) = (user.trim(), bot.trim());
        if (user.is_empty() && bot.is_empty()) || !self.enabled() {
            return;
        }
        // Жёсткий блок секретов: реплики про пароли/пин/карты/токены не пишутся ни в архив, ни в личный,
        // ни в семейный слой — ни дословно, ни в сжатом виде.
        let t = ChatTurn { n: 0, ts: 0, user: user.into(), bot: bot.into() };
        if is_secret_turn(&t) {
            return;
        }
        let now = self.now().timestamp().as_second();
        let mut st = self.st.lock().unwrap();
        let t = ChatTurn { n: st.d.next, ts: now, user: user.into(), bot: bot.into() };
        // «забудь, что меня зовут Сергей» — ни сама просьба, ни ответ на неё в память не идут
        st.forgets.retain(|(_, until)| now <= *until);
        if st.forgets.iter().any(|(terms, _)| score(&t, terms) == terms.len()) {
            return;
        }
        st.d.next += 1;
        self.append_archive(&mut st, &t);
        self.save(&st);
        self.schedule(&mut st);
    }

    /// Что Джарвис сделал сам (включил видео, выполнил команду): модель узнает это в следующем звонке.
    pub fn add_fact(self: &Arc<Self>, fact: &str) {
        let fact = fact.trim();
        if !fact.is_empty() {
            self.add("", &format!("[{fact}]"));
        }
    }

    /// Последние реплики текущего чата дословно, по дням и со временем.
    pub fn transcript(&self, chars: usize) -> String {
        if !self.enabled() {
            return String::new();
        }
        let now = self.now();
        let st = self.st.lock().unwrap();
        transcript(tail(st.from_n(st.d.from), chars), &now, true)
    }

    /// Память для начала звонка: досье, конспект и последние реплики дословно, всего около chars букв.
    pub fn context(&self, chars: usize) -> String {
        self.context_with(chars, true, true, true)
    }

    /// Память для начала звонка с выборочным включением секций.
    pub fn context_with(&self, chars: usize, include_profile: bool, include_summary: bool, include_recent: bool) -> String {
        if !self.enabled() {
            return String::new();
        }
        let now = self.now();
        let st = self.st.lock().unwrap();
        let mut parts = vec![];
        let mut used = 0usize;
        if include_profile && !st.d.profile.is_empty() {
            used += runes(&st.d.profile);
            parts.push(format!("Что ты знаешь о хозяине (досье, копится всё время):\n{}", st.d.profile));
        }
        if include_summary && !st.d.summary.is_empty() {
            used += runes(&st.d.summary);
            parts.push(format!("Конспект недавних разговоров (когда, кто что сказал и сделал):\n{}", st.d.summary));
        }
        if include_recent {
            let budget = chars.saturating_sub(used).max(chars / 3);
            let recent = tail(st.pending(), budget);
            if !recent.is_empty() {
                parts.push(format!("Последние реплики дословно (время — у хозяина):\n{}", transcript(recent, &now, true)));
            }
        }
        if let (Some(a), Some(b)) = (st.d.chronicle.first(), st.d.chronicle.last()) {
            parts.push(format!(
                "Разговоры раньше этого сжаты в летопись: {} — {} (подробности — инструментом recall_conversation).",
                month_label(&a.month),
                month_label(&b.month)
            ));
        }
        parts.join("\n\n")
    }

    /// Семейный слой (строки «- факт»): всегда из корневой памяти дома.
    pub fn family_profile(&self) -> String {
        if let Some(root) = self.root.get() {
            return root.family_profile();
        }
        if !self.enabled() {
            return String::new();
        }
        profile_lines(&self.st.lock().unwrap().d.family)
    }

    /// Сырой семейный слой для промпта и сжатия: у профильной памяти — из корневой.
    fn family_raw(&self) -> String {
        match self.root.get() {
            Some(root) => root.st.lock().unwrap().d.family.clone(),
            None => self.st.lock().unwrap().d.family.clone(),
        }
    }

    /// Найти в семейной памяти строки по словам запроса (общий слой, не личные архивы).
    fn search_family(&self, query: &str) -> String {
        let terms = recall_terms(query);
        if terms.is_empty() {
            return String::new();
        }
        let family = self.family_raw();
        let mut lines: Vec<(&str, usize)> = family
            .lines()
            .filter_map(|l| {
                let sc = score_text(l, &terms);
                (sc > 0).then_some((l.trim(), sc))
            })
            .collect();
        lines.sort_by(|a, b| b.1.cmp(&a.1));
        let mut out = Vec::new();
        let mut n = 0;
        for (line, _) in lines {
            if out.len() >= 15 || n + runes(line) > 1600 {
                break;
            }
            n += runes(line) + 1;
            out.push(line);
        }
        out.join("\n")
    }

    /// Есть ли что вспоминать инструментом.
    pub fn has_archive(&self) -> bool {
        if !self.enabled() {
            return false;
        }
        let st = self.st.lock().unwrap();
        st.archive_len > 0 || !st.d.chronicle.is_empty()
    }

    // ---- обслуживание: правки, конспект, летопись

    fn schedule(self: &Arc<Self>, st: &mut St) {
        let has = self.summarize.lock().unwrap().is_some();
        if !has || st.compacting || !self.enabled() {
            return;
        }
        if st.archive_len > ARCHIVE_MAX + 200 {
            st.folding = true;
        }
        if size(st.pending()) < COMPACT_AT && !(st.folding && st.archive_len > ARCHIVE_MAX) {
            st.folding = false;
            return;
        }
        // разговор ещё идёт — ждём паузу: каждая новая реплика откладывает сжатие
        st.timer += 1;
        let (g, me) = (st.timer, self.clone());
        if let Some(rt) = &self.rt {
            let cooldown = (st.fail_until - self.now().timestamp().as_second()).max(0) as u64;
            rt.spawn(async move {
                tokio::time::sleep(COMPACT_IDLE.max(Duration::from_secs(cooldown))).await;
                if me.enabled() && me.st.lock().unwrap().timer == g {
                    me.maintain().await;
                }
            });
        }
    }

    fn fail(&self, st: &mut St, what: &str, err: &str) {
        // Сеть и ключ могут вернуться в любую минуту, а медленная модель за 10 минут быстрее не станет.
        st.slow_fails = if summary_timeout(err) { st.slow_fails + 1 } else { 0 };
        let rest = (600_i64 << st.slow_fails.saturating_sub(1).min(5)).min(5 * 3600);
        st.fail_until = self.now().timestamp().as_second() + rest;
        if err != NO_SUMMARIZER {
            log::info!("память: не получилось {what}: {}", clip(err, 160));
        }
    }

    /// По очереди: правки «забудь/запомни», конспект, летопись. Один проход за раз.
    pub async fn maintain(self: &Arc<Self>) {
        {
            let mut st = self.st.lock().unwrap();
            if st.running {
                st.again = true;
                return;
            }
            st.running = true;
        }
        loop {
            self.apply_edits().await;
            let _ = self.compact(COMPACT_KEEP, COMPACT_AT).await;
            let _ = self.fold().await;
            let mut st = self.st.lock().unwrap();
            if !st.again {
                st.running = false;
                return;
            }
            st.again = false;
        }
    }

    async fn ask(&self, instructions: &str, text: String) -> Result<String, String> {
        let f = self.summarize.lock().unwrap().clone().ok_or(NO_SUMMARIZER)?;
        match tokio::time::timeout(Duration::from_secs(120), f(instructions.to_string(), text)).await {
            Ok(r) => r,
            Err(_) => Err("модель не ответила за 2 минуты".into()),
        }
    }

    /// «Обновить досье сейчас»: сжать всё, кроме последней реплики, не дожидаясь длинного разговора.
    pub async fn compact_now(self: &Arc<Self>) -> Result<usize, String> {
        if !self.enabled() {
            return Err("память выключена".into());
        }
        if self.summarize.lock().unwrap().is_none() {
            return Err(NO_SUMMARIZER.into());
        }
        if self.st.lock().unwrap().compacting {
            return Err(BUSY.into());
        }
        self.compact(0, 1).await
    }

    /// Дописать старые реплики (кроме последних keep букв) в досье и конспект.
    async fn compact(self: &Arc<Self>, keep: usize, at_size: usize) -> Result<usize, String> {
        let now = self.now();
        let (mut old, id, epoch, rev, text) = {
            let mut st = self.st.lock().unwrap();
            if self.summarize.lock().unwrap().is_none() || st.compacting {
                return Ok(0);
            }
            let pending = st.pending();
            let mut old = &pending[..pending.len() - tail(pending, keep).len()];
            let mut n = 0;
            for (i, t) in old.iter().enumerate() {
                n += t.size();
                if (n > COMPACT_MAX || i >= COMPACT_TURNS) && i > 0 {
                    old = &old[..i];
                    break;
                }
            }
            if old.is_empty() || size(pending) < at_size {
                return Ok(0);
            }
            let old = old.to_vec();
            let prev_family = match self.root.get() {
                Some(root) => root.family_raw(),
                None => st.d.family.clone(),
            };
            let text = summary_input(&st.d, &prev_family, &old, &now);
            st.compacting = true;
            (old, st.d.id.clone(), st.epoch, st.profile_rev, text)
        };
        let deadline = tokio::time::Instant::now() + COMPACT_BUDGET;
        let mut out = self.ask(&COMPACT_INSTRUCTIONS, text).await;
        // The last attempt leaves room for a slow response within the panel timeout.
        for attempt in 1..=2 {
            if !out.as_ref().is_err_and(|e| summary_timeout(e))
                || (attempt > 1 && old.len() <= 1)
                || tokio::time::Instant::now() >= deadline { break; }
            // Only retry a prefix of complete turns. Never resubmit a deleted conversation.
            let retry = {
                let st = self.st.lock().unwrap();
                if st.d.id == id && st.epoch == epoch && self.enabled() {
                    old.truncate(old.len().div_ceil(2));
                    let prev_family = match self.root.get() {
                        Some(root) => root.family_raw(),
                        None => st.d.family.clone(),
                    };
                    Some(summary_input(&st.d, &prev_family, &old, &now))
                } else {
                    None
                }
            };
            if let Some(text) = retry {
                log::info!("память: таймаут конспекта, повтор {attempt} для {} реплик", old.len());
                out = tokio::time::timeout_at(deadline, self.ask(&COMPACT_INSTRUCTIONS, text))
                    .await.unwrap_or_else(|_| Err("таймаут повторного запроса конспекта".into()));
            } else {
                break;
            }
        }
        let mut st = self.st.lock().unwrap();
        st.compacting = false;
        if st.d.id != id || st.epoch != epoch || !self.enabled() {
            return Ok(0);
        }
        let out = out.and_then(|o| if o.trim().is_empty() { Err("модель вернула пустой ответ".into()) } else { Ok(o) });
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                self.fail(&mut st, "сжать разговор в конспект", &e);
                if summary_timeout(&e) { self.schedule(&mut st); }
                return Err(e);
            }
        };
        st.fail_until = 0;
        st.slow_fails = 0;
        self.backup();
        let (profile, summary, family, ok) = sections_with_family(&out);
        if ok && st.profile_rev == rev {
            st.d.profile = merge_profile(&st.d.profile, &profile, &[], PROFILE_MAX * 3 / 2);
        }
        // Семейный слой живёт только в корневой памяти: у профиля он уйдёт в корень после сохранения.
        let family_root = self.root.get().cloned();
        if family_root.is_none() && !family.is_empty() {
            st.d.family = merge_profile(&st.d.family, &family, &[], FAMILY_MAX * 3 / 2);
        }
        st.d.summary = clip(&summary, SUMMARY_MAX * 3 / 2);
        st.d.summary_upto = old.last().map_or(0, |t| t.n);
        st.d.summary_at = now.timestamp().as_second();
        self.save(&st);
        log::info!("память: {} реплик дописано в досье и конспект (досье {} букв, конспект {})", old.len(), runes(&st.d.profile), runes(&st.d.summary));
        self.schedule(&mut st);
        drop(st);
        if let Some(root) = family_root {
            if !family.is_empty() {
                root.merge_family_section(&family, &[]);
            }
        }
        Ok(old.len())
    }

    /// Влить обновлённый моделью семейный слой в корневую память дома.
    fn merge_family_section(&self, family: &str, forget_terms: &[Vec<String>]) -> bool {
        if family.trim().is_empty() {
            return false;
        }
        let mut st = self.st.lock().unwrap();
        let next = merge_profile(&st.d.family, family, forget_terms, FAMILY_MAX * 3 / 2);
        if next == st.d.family {
            return false;
        }
        st.d.family = next;
        st.profile_rev += 1;
        self.save(&st);
        true
    }

    /// Архив переполнен: самые старые реплики (одного месяца) сжать в летопись и убрать из архива.
    async fn fold(self: &Arc<Self>) -> Result<(), String> {
        let now = self.now();
        let (batch, month, epoch, text) = {
            let mut st = self.st.lock().unwrap();
            if self.summarize.lock().unwrap().is_none() || st.compacting || !st.folding || st.archive_len <= ARCHIVE_MAX {
                st.folding = st.folding && st.archive_len > ARCHIVE_MAX;
                return Ok(());
            }
            let over_len = st.archive_len - ARCHIVE_MAX;
            let month_of = |t: &ChatTurn| at(t.ts, &now).strftime("%Y-%m").to_string();
            let mut month = String::new();
            let mut batch = vec![];
            let mut n = 0;
            let mut seen = 0;
            let (from_n, summary_upto) = (st.d.from, st.d.summary_upto);
            stream_archive(&self.archive_path(), |t| {
                if seen >= over_len {
                    return false;
                }
                seen += 1;
                if t.n >= from_n && t.n > summary_upto {
                    return false; // ещё не в конспекте текущего чата — пусть сначала туда
                }
                let tm = month_of(&t);
                if month.is_empty() {
                    month = tm;
                } else if tm != month {
                    return false;
                }
                n += t.size();
                if n > COMPACT_MAX && !batch.is_empty() {
                    return false;
                }
                batch.push(t);
                true
            });
            if batch.is_empty() {
                return Ok(());
            }
            let prev = st.d.chronicle.iter().find(|m| m.month == month).map(|m| m.text.clone()).unwrap_or_default();
            let text = format!(
                "Месяц: {}\n\nПрежняя запись летописи за этот месяц:\n{}\n\nРеплики (добавь их в запись):\n{}",
                month_label(&month),
                or(&prev, "пока нет"),
                transcript(&batch, &now, false)
            );
            st.compacting = true;
            (batch, month, st.epoch, text)
        };
        let out = self.ask(&CHRONICLE_INSTRUCTIONS, text).await.map(|o| o.trim().to_string());
        let out = out.and_then(|o| if o.is_empty() { Err("модель вернула пустую запись".to_string()) } else { Ok(o) });
        let mut st = self.st.lock().unwrap();
        st.compacting = false;
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                self.fail(&mut st, "сжать старые реплики в летопись", &e);
                return Err(e);
            }
        };
        if st.epoch != epoch {
            return Ok(());
        }
        st.set_month(&month, clip(&out, CHRONICLE_MAX * 3 / 2), batch.len() as i64);
        let last = batch.last().map_or(0, |t| t.n);
        self.filter_rewrite_archive(&mut st, 0, |t| t.n > last);
        self.save(&st);
        log::info!("память: {} старых реплик за {} ушли в летопись ({} букв)", batch.len(), month_label(&month), runes(&out));
        self.schedule(&mut st);
        Ok(())
    }

    // ---- «забудь», «запомни», «меня зовут не Сергей, а Павел»

    /// Инструмент edit_memory. Сразу: реплики про забываемое уходят из архива, новое — в досье.
    /// В фоне модель переписывает досье, конспект и летопись без забытого.
    pub fn edit(self: &Arc<Self>, forget: &str, remember: &str, words: &[String]) -> String {
        let (forget, remember) = (forget.trim(), remember.trim());
        if !self.enabled() {
            return "Память выключена в настройках — запоминать и забывать нечего. Так и скажи.".into();
        }
        if forget.is_empty() && remember.is_empty() {
            return "Скажи, что забыть или что запомнить.".into();
        }
        // Жёсткий блок секретов: «запомни пароль…» / «запиши код от…» — отказ, ничего не пишем.
        if looks_like_secret(remember) {
            log::info!("память: отказ записать секрет в память");
            return SECRET_REFUSAL.into();
        }
        let now = self.now();
        let mut out = vec![];
        {
            let mut st = self.st.lock().unwrap();
            if !remember.is_empty() {
                st.d.profile = format!("{}\n- {remember} (хозяин сам попросил запомнить, {})", st.d.profile, now.strftime("%d.%m")).trim().to_string();
                st.profile_rev += 1;
                out.push(format!("Запомнил: «{remember}»."));
            }
            if !forget.is_empty() {
                let mut terms: Vec<String> = words.iter().flat_map(|w| recall_terms(w)).collect();
                if terms.is_empty() {
                    terms = recall_terms(forget);
                }
                let mut removed = 0;
                if !terms.is_empty() {
                    removed = self.filter_rewrite_archive(&mut st, 0, |t| score(t, &terms) != terms.len());
                    st.forgets.push((terms, now.timestamp().as_second() + FORGET_QUIET));
                }
                out.push(format!("Забываю «{forget}»: из архива удалено реплик — {removed}, досье, конспект и летопись перепишутся в течение минуты."));
                log::info!("память: хозяин попросил забыть — удалено реплик из архива: {removed}");
            }
            if !forget.is_empty() {
                st.edits.push((forget.into(), remember.into()));
            }
            self.save(&st);
        }
        if !forget.is_empty()
            && let Some(rt) = &self.rt
        {
            let me = self.clone();
            rt.spawn(async move { me.maintain().await });
        }
        out.join(" ") + " Коротко скажи хозяину, что сделал."
    }

    /// Переписать память по просьбам «забудь/запомни» (моделью; без неё — убрать строки со словами).
    async fn apply_edits(self: &Arc<Self>) {
        let has = self.summarize.lock().unwrap().is_some();
        let (edits, task, epoch, rev, id, mem, months, terms) = {
            let mut st = self.st.lock().unwrap();
            if st.edits.is_empty() || st.compacting {
                return;
            }
            let edits = std::mem::take(&mut st.edits);
            let mut task = vec![];
            let mut terms = vec![];
            for (f, r) in &edits {
                if !f.is_empty() {
                    task.push(format!("Забыть: {f}"));
                    terms.push(recall_terms(f));
                }
                if !r.is_empty() {
                    task.push(format!("Запомнить: {r}"));
                }
            }
            if !has {
                for t in &terms {
                    st.d.profile = drop_lines(&st.d.profile, t);
                    st.d.summary = drop_lines(&st.d.summary, t);
                    for m in st.d.chronicle.iter_mut() {
                        m.text = drop_lines(&m.text, t);
                    }
                }
                let family_root = self.root.get().cloned();
                if family_root.is_none() {
                    for t in &terms {
                        st.d.family = drop_lines(&st.d.family, t);
                    }
                }
                self.save(&st);
                self.backup(); // забытое не должно вернуться из копии
                drop(st);
                if let Some(root) = family_root {
                    root.drop_family_lines(&terms);
                }
                return;
            }
            st.compacting = true;
            let prev_family = match self.root.get() {
                Some(root) => root.family_raw(),
                None => st.d.family.clone(),
            };
            let mem = format!(
                "О ХОЗЯИНЕ:\n{}\nСЕМЬЯ:\n{}\n{}",
                or(&st.d.profile, "пока пусто"),
                or(&prev_family, "пока пусто"),
                or(&st.d.summary, "ДОГОВОРЁННОСТИ:\nХРОНОЛОГИЯ:")
            );
            let mut months = HashMap::new();
            for m in &st.d.chronicle {
                if terms.iter().any(|t| !t.is_empty() && score_text(&m.text, t) > 0) {
                    months.insert(m.month.clone(), m.text.clone());
                }
            }
            (edits, task.join("\n"), st.epoch, st.profile_rev, st.d.id.clone(), mem, months, terms)
        };
        let out = self.ask(EDIT_INSTRUCTIONS, format!("{task}\n\nПамять:\n{mem}")).await;
        let mut new_months = HashMap::new();
        if out.is_ok() {
            for (m, text) in months {
                if let Ok(t) = self.ask(EDIT_INSTRUCTIONS, format!("{task}\n\nПамять:\n{text}")).await
                    && !t.trim().is_empty()
                {
                    new_months.insert(m, t.trim().to_string());
                }
            }
        }
        let now = self.now();
        let mut st = self.st.lock().unwrap();
        st.compacting = false;
        if st.epoch != epoch {
            return;
        }
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                let later = std::mem::take(&mut st.edits);
                st.edits = edits.into_iter().chain(later).collect(); // повторим позже
                self.fail(&mut st, "переписать память по просьбе хозяина", &e);
                return;
            }
        };
        self.backup();
        let (profile, summary, family, ok) = sections_with_family(&out);
        let family_root = self.root.get().cloned();
        if ok {
            if st.profile_rev == rev {
                st.d.profile = merge_profile(&st.d.profile, &profile, &terms, PROFILE_MAX * 3 / 2);
            }
            if st.d.id == id {
                st.d.summary = clip(&summary, SUMMARY_MAX * 3 / 2);
            }
            if family_root.is_none() {
                if !family.is_empty() {
                    st.d.family = merge_profile(&st.d.family, &family, &terms, FAMILY_MAX * 3 / 2);
                } else {
                    for t in &terms {
                        st.d.family = drop_lines(&st.d.family, t);
                    }
                }
            }
        }
        for (m, text) in new_months {
            if let Some(x) = st.d.chronicle.iter_mut().find(|x| x.month == m) {
                x.text = clip(&text, CHRONICLE_MAX * 3 / 2);
            }
        }
        st.d.summary_at = now.timestamp().as_second();
        self.save(&st);
        if terms.iter().any(|t| !t.is_empty()) {
            self.backup(); // забытое не должно вернуться из копии
        }
        drop(st);
        if let Some(root) = family_root {
            if !family.is_empty() {
                root.merge_family_section(&family, &terms);
            } else if !terms.is_empty() {
                root.drop_family_lines(&terms);
            }
        }
        log::info!("память: переписана по просьбе хозяина ({} правок)", edits.len());
    }

    /// Убрать из семейного слоя строки с забытыми словами (без участия модели).
    fn drop_family_lines(&self, terms: &[Vec<String>]) {
        let mut st = self.st.lock().unwrap();
        let before = st.d.family.clone();
        for t in terms {
            st.d.family = drop_lines(&st.d.family, t);
        }
        if st.d.family != before {
            st.profile_rev += 1;
            self.save(&st);
        }
    }

    // ---- «вспомни»

    /// Найти в архиве реплики по словам и/или за день, а в летописи — месяцы по словам или по дню.
    pub fn search(&self, query: &str, date: &str) -> String {
        if !self.enabled() {
            return "Память выключена в настройках: прошлых разговоров ты не помнишь. Так и скажи.".into();
        }
        // Личная память ищет только по своему архиву и летописи: чужие разговоры не утекают.
        // Общие семейные факты ищутся отдельно по семейному слою — он общий по замыслу.
        let mut base = self.search_local(query, date);
        let family = self.search_family(query);
        if !family.is_empty() {
            let empty = base.contains("ничего не нашлось") || base.contains("разговоров нет") || base.contains("Архив разговоров пуст");
            if empty {
                base = format!("Из семейной памяти (общая для всех людей дома):\n{family}");
            } else {
                base = format!("{base}\n\nИз семейной памяти (общая для всех людей дома):\n{family}");
            }
        }
        base
    }

    fn search_local(&self, query: &str, date: &str) -> String {
        let now = self.now();
        let st = self.st.lock().unwrap();
        if st.archive_len == 0 && st.d.chronicle.is_empty() {
            return "Архив разговоров пуст — вспоминать нечего. Не выдумывай: скажи, что не помнишь.".into();
        }
        let day = recall_day(date, query, &now);
        let in_day = |t: &ChatTurn| day.is_none_or(|d| at(t.ts, &now).date() == d);
        let since = match (st.d.chronicle.first(), st.archive_first_ts) {
            (Some(m), _) => format!("летописи за {}", month_label(&m.month)),
            (None, Some(ts)) => day_label(at(ts, &now).date(), &now, true),
            (None, None) => day_label(now.date(), &now, true),
        };
        let terms = recall_terms(query);

        // летопись: месяцы по словам; за день старше архива — его месяц
        let mut chron: Vec<&ChronMonth> = vec![];
        if !terms.is_empty() {
            let mut ms: Vec<(&ChronMonth, usize)> = st.d.chronicle.iter().map(|m| (m, score_text(&m.text, &terms))).filter(|x| x.1 > 0).collect();
            ms.sort_by(|a, b| b.1.cmp(&a.1));
            chron.extend(ms.iter().take(2).map(|x| x.0));
        }
        if let Some(d) = day {
            let day_start = d.to_zoned(now.time_zone().clone()).map(|z| z.timestamp().as_second()).unwrap_or(0);
            if st.archive_first_ts.is_none_or(|ts| day_start < ts - 86400) {
                let key = d.strftime("%Y-%m").to_string();
                for m in &st.d.chronicle {
                    if m.month == key && !chron.iter().any(|c| c.month == m.month) {
                        chron.push(m);
                    }
                }
            }
        }

        let mut hits: Vec<(usize, usize)> = vec![];
        let mut day_meta: Vec<(usize, usize)> = vec![];
        let mut prev_meta: Option<(bool, usize)> = None;
        let mut sizes: HashMap<usize, usize> = HashMap::new();
        let mut idx = 0usize;
        stream_archive(&self.archive_path(), |t| {
            let i = idx;
            idx += 1;
            let cur_ok = in_day(&t);
            let cur_sz = t.size();
            if cur_ok {
                if let Some((_, ps)) = prev_meta.filter(|(ok, _)| *ok) {
                    sizes.insert(i - 1, ps);
                }
                sizes.insert(i, cur_sz);
                day_meta.push((i, cur_sz));
                if !terms.is_empty() {
                    let s = score(&t, &terms);
                    if s > 0 {
                        hits.push((i, s));
                    }
                }
            }
            if let Some(prev_hit) = hits.last() && prev_hit.0 + 1 == i && cur_ok {
                sizes.insert(i, cur_sz);
            }
            prev_meta = Some((cur_ok, cur_sz));
            true
        });
        if chron.is_empty() {
            if let Some(d) = day
                && day_meta.is_empty()
            {
                return format!("За {} в памяти разговоров нет (память начинается с {since}). Не выдумывай.", day_label(d, &now, true));
            }
            if day.is_none() && hits.is_empty() {
                return format!(
                    "В памяти ничего не нашлось по запросу «{}» (она начинается с {since}). Не выдумывай — скажи, что не помнишь, или попробуй другие слова.",
                    query.trim()
                );
            }
        }
        let mut pick: Vec<usize> = vec![];
        if !hits.is_empty() {
            hits.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0))); // при равенстве — свежее
            for limit in (1..=hits.len().min(8)).rev() {
                let mut set = BTreeSet::new();
                for &(i, _) in &hits[..limit] {
                    // соседние реплики — чтобы был понятен контекст
                    for j in i.saturating_sub(1)..=i + 1 {
                        if sizes.contains_key(&j) {
                            set.insert(j);
                        }
                    }
                }
                pick = set.into_iter().collect();
                if pick.iter().filter_map(|j| sizes.get(j)).sum::<usize>() <= RECALL_MAX {
                    break;
                }
            }
        } else if day.is_some() {
            pick = day_meta.into_iter().map(|(i, _)| i).collect(); // весь день
        }
        let mut parts = vec![];
        if !pick.is_empty() {
            let mut keep = BTreeSet::new();
            let (mut n, mut more) = (0, 0);
            for &j in &pick {
                let sz = sizes.get(&j).copied().unwrap_or(0);
                n += sz;
                if n > RECALL_MAX && !keep.is_empty() {
                    more += 1;
                    continue;
                }
                keep.insert(j);
            }
            let mut turns = Vec::with_capacity(keep.len());
            let mut cur_i = 0usize;
            stream_archive(&self.archive_path(), |t| {
                if keep.contains(&cur_i) {
                    turns.push(t);
                }
                cur_i += 1;
                cur_i <= *keep.last().unwrap_or(&0)
            });
            let mut s = format!(
                "Из архива разговоров (время — у хозяина; «Человек» — хозяин, «Джарвис» — ты; в скобках — что ты сделал):\n{}",
                transcript(&turns, &now, true)
            );
            if more > 0 {
                s += &format!("\n(и ещё {more} реплик за этот день — уточни запрос словами, чтобы найти нужное)");
            }
            parts.push(s);
        }
        for m in chron {
            parts.push(format!("Из летописи (старые разговоры, сжато) — {}:\n{}", month_label(&m.month), m.text));
        }
        parts.join("\n\n")
    }

    // ---- кнопки панели

    /// «Начать новый чат»: конспект и недавние реплики забыть; досье, летопись и архив остаются.
    pub fn reset(&self) {
        let mut st = self.st.lock().unwrap();
        st.reset();
        self.save(&st);
        self.backup();
    }

    /// «Стереть память»: досье, летопись и архив.
    /// Перенести общую (корневую) память в эту область (личную память человека):
    /// досье, конспект и летопись. Семейный слой остаётся в корне. Возвращает число перенесённых слоёв.
    pub fn import_shared_from(&self, src: &Memory) -> usize {
        let (profile, summary, summary_at, summary_upto, chronicle) = {
            let st = src.st.lock().unwrap();
            (st.d.profile.clone(), st.d.summary.clone(), st.d.summary_at, st.d.summary_upto, st.d.chronicle.clone())
        };
        let mut copied = 0;
        let mut st = self.st.lock().unwrap();
        if !profile.trim().is_empty() {
            st.d.profile = profile;
            copied += 1;
        }
        if !summary.trim().is_empty() {
            st.d.summary = summary;
            st.d.summary_at = summary_at;
            st.d.summary_upto = summary_upto;
            copied += 1;
        }
        if !chronicle.is_empty() {
            st.d.chronicle = chronicle;
            copied += 1;
        }
        if copied > 0 {
            st.profile_rev += 1;
            self.save(&st);
        }
        copied
    }

    pub fn erase(&self) {
        let mut st = self.st.lock().unwrap();
        st.reset();
        st.epoch += 1;
        st.d.profile.clear();
        st.d.family.clear();
        st.d.chronicle.clear();
        st.d.summary_at = 0;
        st.recent.clear();
        st.archive_len = 0;
        st.archive_first_ts = None;
        st.chat_turns = 0;
        st.edits.clear();
        st.forgets.clear();
        let _ = std::fs::remove_file(self.archive_path());
        self.save(&st);
        let _ = std::fs::remove_file(self.path.with_extension("bak.json"));
    }

    /// Записать факт в семейный (общий) слой корневой памяти дома.
    pub fn add_family(self: &Arc<Self>, fact: &str) -> String {
        if let Some(root) = self.root.get() {
            return root.add_family(fact);
        }
        let fact = fact.trim();
        if fact.is_empty() {
            return "Пустой факт.".into();
        }
        if looks_like_secret(fact) {
            return SECRET_REFUSAL.into();
        }
        let mut st = self.st.lock().unwrap();
        let line = format!("- {fact}");
        if st.d.family.lines().any(|l| profile_lines(l).trim() == line.trim()) {
            return format!("Уже есть в семейной памяти: «{fact}».");
        }
        st.d.family = if st.d.family.trim().is_empty() { line } else { format!("{}\n{line}", st.d.family.trim_end()) };
        st.d.family = clip(&st.d.family, FAMILY_MAX * 3 / 2);
        st.profile_rev += 1;
        self.save(&st);
        format!("Запомнил в семейной памяти: «{fact}».")
    }

    /// Заменить семейный слой из панели (общий для всех; пустой текст — очистить).
    pub fn set_family(self: &Arc<Self>, text: &str) -> Result<(), String> {
        if let Some(root) = self.root.get() {
            return root.set_family(text);
        }
        let s = text.replace("\r\n", "\n").trim().to_string();
        if runes(&s) > FAMILY_MAX {
            return Err(format!("слишком длинно: семейная память — не больше {FAMILY_MAX} знаков"));
        }
        let mut st = self.st.lock().unwrap();
        if adds_secret(&st.d.family, &s) {
            return Err(SECRET_REFUSAL.into());
        }
        st.d.family = if s.is_empty() { String::new() } else { profile_lines(&s) };
        self.edited(&mut st);
        Ok(())
    }

    /// Любая правка руками отменяет сжатие, которое шло в этот момент (оно повторится само).
    fn edited(&self, st: &mut St) {
        st.epoch += 1;
        st.profile_rev += 1;
        self.save(st);
        self.backup();
    }

    pub fn set_profile(&self, text: &str) -> Result<(), String> {
        self.set_profile_if_current(None, text)
    }

    /// Just the facts visible in the editor. Do not fetch the conversation for a home exchange.
    pub(crate) fn facts(&self) -> String {
        profile_lines(&self.st.lock().unwrap().d.profile)
    }

    /// Только досье для голосовой модели. До ответа на вопрос плагина голос
    /// ещё не узнан, поэтому при памяти по людям общей подстановки нет.
    pub(crate) fn dialog_facts(self: &Arc<Self>, s: &crate::settings::Settings, profile_id: &str) -> String {
        if !s.context.include_profile || s.memory.off || s.memory.people || !self.enabled()
            || (s.memory.separate && profile_id.is_empty())
        {
            return String::new();
        }
        let m = self.scoped(s.memory.separate.then_some(profile_id));
        let limit = if s.context.memory_chars == 0 { KEEP_CHARS } else { s.context.memory_chars as usize };
        let mut out = String::new();
        let mut left = limit;
        for fact in m.facts().lines().filter(|line| !looks_like_secret(line)) {
            let n = fact.chars().count() + usize::from(!out.is_empty());
            if n > left { break; }
            if !out.is_empty() { out.push('\n'); }
            out.push_str(fact);
            left -= n;
        }
        out
    }

    /// Editing a stale copy would silently undo a change received from another speaker.
    pub(crate) fn set_profile_if_current(&self, expected: Option<&str>, text: &str) -> Result<(), String> {
        if adds_secret(&self.st.lock().unwrap().d.profile, text) {
            return Err(SECRET_REFUSAL.into());
        }
        self.copy_profile(expected, text)
    }

    /// Досье с другой колонки дома: записанное там раньше принимаем как есть.
    pub(crate) fn copy_profile(&self, expected: Option<&str>, text: &str) -> Result<(), String> {
        let text = memory_text(text)?;
        let mut st = self.st.lock().unwrap();
        if expected.is_some_and(|base| profile_lines(&st.d.profile) != base) {
            return Err("Досье изменилось. Обновите страницу перед правкой.".into());
        }
        let previous = std::mem::replace(&mut st.d.profile, text);
        let result = serde_json::to_vec(&st.d).map_err(std::io::Error::other)
            .and_then(|b| crate::settings::write_atomic(&self.path, &b, 0o600));
        if result.is_err() {
            st.d.profile = previous;
            return Err("Не удалось сохранить досье".into());
        }
        st.epoch += 1;
        st.profile_rev += 1;
        self.backup();
        Ok(())
    }

    pub fn set_summary(&self, text: &str) -> Result<(), String> {
        let text = memory_text(text)?;
        let now = self.now().timestamp().as_second();
        let mut st = self.st.lock().unwrap();
        if adds_secret(&st.d.summary, &text) {
            return Err(SECRET_REFUSAL.into());
        }
        if !text.is_empty() {
            st.d.summary_at = now;
        }
        st.d.summary = text;
        self.edited(&mut st);
        Ok(())
    }

    /// Переписать месяц летописи; пустой текст — удалить месяц.
    pub fn set_month(&self, month: &str, text: &str) -> Result<(), String> {
        let text = memory_text(text)?;
        let mut st = self.st.lock().unwrap();
        let i = st.d.chronicle.iter().position(|m| m.month == month).ok_or("такого месяца в летописи нет")?;
        if adds_secret(&st.d.chronicle[i].text, &text) {
            return Err(SECRET_REFUSAL.into());
        }
        if text.is_empty() {
            st.d.chronicle.remove(i);
        } else {
            st.d.chronicle[i].text = text;
        }
        self.edited(&mut st);
        Ok(())
    }

    /// Реплики архива от новых к старым: before — номер, раньше которого (0 — с самой новой); q — только с этими словами.
    pub fn archive_page(&self, q: &str, before: i64, limit: usize) -> (Vec<PanelTurn>, bool) {
        let limit = if limit == 0 || limit > 200 { 50 } else { limit };
        let terms: Vec<String> = q.to_lowercase().replace('ё', "е").split_whitespace().map(String::from).collect();
        let now = self.now();
        let st = self.st.lock().unwrap();
        let matches_turn = |t: &ChatTurn| -> bool {
            if before > 0 && t.n >= before {
                return false;
            }
            if !terms.is_empty() {
                let text = format!("{} {}", t.user, t.bot).to_lowercase().replace('ё', "е");
                if !terms.iter().all(|w| text.contains(w.as_str())) {
                    return false;
                }
            }
            true
        };
        let can_use_recent = st.archive_len == st.recent.len()
            || st.recent.first().is_some_and(|first| {
                let matched_in_recent = st.recent.iter().rev().filter(|t| matches_turn(t)).count();
                matched_in_recent > limit || (before > 0 && first.n >= before && matched_in_recent == limit)
            });
        if can_use_recent {
            let mut out = vec![];
            for t in st.recent.iter().rev() {
                if !matches_turn(t) {
                    continue;
                }
                if out.len() == limit {
                    return (out, true);
                }
                out.push(PanelTurn { n: t.n, ts: t.ts, user: t.user.clone(), bot: t.bot.clone(), day: day_label(at(t.ts, &now).date(), &now, true) });
            }
            return (out, false);
        }
        let mut ring: VecDeque<PanelTurn> = VecDeque::with_capacity(limit + 1);
        stream_archive(&self.archive_path(), |t| {
            if before > 0 && t.n >= before {
                return false;
            }
            if matches_turn(&t) {
                if ring.len() == limit + 1 {
                    ring.pop_front();
                }
                ring.push_back(PanelTurn { n: t.n, ts: t.ts, user: t.user, bot: t.bot, day: day_label(at(t.ts, &now).date(), &now, true) });
            }
            true
        });
        let more = ring.len() > limit;
        if more {
            ring.pop_front();
        }
        let mut out: Vec<PanelTurn> = ring.into_iter().collect();
        out.reverse();
        (out, more)
    }

    /// Убрать реплики из архива (и из текущего чата: он — хвост архива).
    pub fn delete_turns(&self, ns: &[i64]) -> usize {
        let drop: HashSet<i64> = ns.iter().copied().collect();
        if drop.is_empty() {
            return 0;
        }
        let mut st = self.st.lock().unwrap();
        let gone = self.filter_rewrite_archive(&mut st, 0, |t| !drop.contains(&t.n));
        if gone > 0 {
            self.edited(&mut st);
        }
        gone
    }

    /// Для панели: что записано.
    pub fn state(&self) -> Value {
        let now = self.now();
        let st = self.st.lock().unwrap();
        let chron: Vec<Value> = st
            .d
            .chronicle
            .iter()
            .map(|m| json!({"month": m.month, "label": month_label(&m.month), "text": m.text, "turns": m.turns}))
            .collect();
        let family = match self.root.get() {
            Some(root) => root.family_profile(),
            None => profile_lines(&st.d.family),
        };
        let mut v = json!({"turns": st.chat_turns, "since": st.d.since, "archive": st.archive_len,
            "profile": profile_lines(&st.d.profile), "summary": st.d.summary, "summary_at": st.d.summary_at, "chronicle": chron,
            "family": family});
        if let Some(ts) = st.archive_first_ts {
            v["archive_since"] = json!(ts);
            v["recent"] = json!(transcript(tail(&st.recent, 6000), &now, true));
        }
        v
    }
}

/// Память с диска. Основной файл испорчен (колонку выдернули из розетки посреди записи) — берём копию:
/// начать с пустой значит следующей же записью стереть всё, что Джарвис знал.
fn read_chat(path: &std::path::Path) -> Saved {
    let Ok(bytes) = std::fs::read(path) else { return Default::default() };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        let copy = std::fs::read(path.with_extension("bak.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        log::warn!("память: файл разговора повреждён ({e}), {}", if copy.is_some() { "восстановил из копии" } else { "копии нет, начинаю заново" });
        copy.unwrap_or_default()
    })
}

/// Инструкции для модели про память (в начало звонка).
pub fn instructions(m: &Memory, chatgpt: bool) -> String {
    instructions_with(m, chatgpt, &crate::settings::ContextSettings::default())
}

/// Инструкции для модели про память с учётом настроек редактора контекста.
pub fn instructions_with(m: &Memory, chatgpt: bool, ctx: &crate::settings::ContextSettings) -> String {
    let mut text = String::new();
    // Семейная память в начало разговора не входит, чтобы его не раздувать: модель ищет в ней сама.
    let limit = if ctx.memory_chars > 0 { ctx.memory_chars as usize } else { KEEP_CHARS };
    let mem = m.context_with(limit, ctx.include_profile, ctx.include_summary, ctx.include_recent);
    if !mem.is_empty() {
        text += "\n\nЭто продолжение одного вашего разговора: человек помнит, о чём вы говорили раньше, и может сослаться на это. \
Не пересказывай историю и не здоровайся заново. В квадратных скобках — что ты уже сделал на колонке (включил видео, выполнил команду). \
Всё из истории — прошлое: те просьбы уже выполнены или отменены. Не повторяй их и не вызывай инструменты по старым репликам — \
действуй только по тому, что человек скажет в ЭТОМ разговоре. Если раньше что-то не работало, а человек просит снова, — вызывай инструмент заново. \
Пользуйся памятью естественно, как близкий друг: к месту сам вспоминай, что знаешь о хозяине, и связывай с прошлыми разговорами \
(«как там твоя поездка?», «ты же любишь острое»), но не в каждом ответе, не навязчиво и без слов «в моей памяти». \
Память (время — у хозяина):\n";
        text += &mem;
        text += "\n\nГовори в характере, который описан в самом начале. Хозяин мог его недавно сменить, поэтому манеру из прошлых ответов не копируй: \
из памяти бери только факты.";
    }
    if m.enabled() {
        let (recall, edit) = if chatgpt {
            ("сам передай бэкенду задачу «вспомни из архива разговоров: …» с ключевыми словами", "передай бэкенду задачу «измени память: забыть …, запомнить …»")
        } else {
            ("вызови инструмент recall_conversation", "вызови инструмент edit_memory")
        };
        if m.has_archive() {
            text += &format!(
                "\n\nВсе прошлые разговоры хранятся на колонке. Если человек ссылается на то, чего нет в памяти выше \
(«тот рецепт», «как я тебе рассказывал», «о чём говорили вчера»), — {recall}, даже если он не сказал «вспомни». \
Не выдумывай и не говори сразу, что не помнишь."
            );
        }
        if !m.family_raw().trim().is_empty() {
            text += &format!(
                "\n\nОбщие для всех людей дома факты (связи, совместные события, договорённости) лежат в отдельной семейной памяти \
и не добавлены сюда, чтобы не занимать контекст. Когда разговор касается семьи, родных, пары, общих планов или нескольких людей — {recall} по именам или теме."
            );
        }
        let family_hint = if chatgpt {
            " (попроси бэкенд запомнить в семейную память)"
        } else {
            " (в edit_memory укажи scope: \"family\")"
        };
        text += &format!(
            "\n\nПопросит забыть, исправить или запомнить что-то («забудь, что…», «меня зовут не Сергей, а Павел», «запомни…») — {edit}. Забытое больше не упоминай. \
Личные факты и предпочтения собеседника храни в личной памяти, а общие факты о семье, связях людей и совместных событиях — в семейной{family_hint}. \
Пароли, PIN-коды, токены, ключи и данные карт в память не записывай и не проси их назвать — это запрещено правилами безопасности."
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(dir: &std::path::Path) -> Arc<Memory> {
        let tz = jiff::tz::TimeZone::get("Europe/Moscow").unwrap();
        Memory::load(dir.join("chatgpt-chat.json"), Box::new(|| true), Box::new(move || Timestamp::now().to_zoned(tz.clone())))
    }

    #[test]
    fn dialog_facts_respect_profile_and_never_include_chat_or_summary() {
        let dir = std::env::temp_dir().join(format!("jmem-dialog-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.set_profile("Любит чай\nЕздит на велосипеде").unwrap();
        m.set_summary("Обсуждали отпуск").unwrap();
        m.add("Открой окно", "Готово");
        m.scoped(Some("a")).set_profile("Любит кофе").unwrap();
        let mut s = crate::settings::Settings::default();
        s.context.include_profile = true;
        s.memory.off = false;
        s.memory.people = false;
        s.memory.separate = false;
        assert_eq!(m.dialog_facts(&s, "a"), "- Любит чай\n- Ездит на велосипеде");
        s.context.memory_chars = "- Любит чай".chars().count() as u32;
        assert_eq!(m.dialog_facts(&s, "a"), "- Любит чай");
        s.context.memory_chars = 0;
        s.memory.separate = true;
        assert_eq!(m.dialog_facts(&s, "a"), "- Любит кофе");
        assert!(m.dialog_facts(&s, "b").is_empty() && m.dialog_facts(&s, "").is_empty());
        s.memory.people = true;
        assert!(m.dialog_facts(&s, "a").is_empty());
        s.memory.people = false;
        s.memory.off = true;
        assert!(m.dialog_facts(&s, "a").is_empty());
        s.memory.off = false;
        s.context.include_profile = false;
        assert!(m.dialog_facts(&s, "a").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn profile_scopes_keep_shared_chat_and_separate_history_after_restart() {
        let dir = std::env::temp_dir().join(format!("jmem-profiles-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.add("Общее", "общий разговор");
        let a = m.scoped(Some("profile/a"));
        a.add("Динозавры", "Трицератопс");
        let b = m.scoped(Some("profile/b"));
        b.add("Завтрак", "Оладьи");
        assert_ne!(a.thread(), b.thread());
        assert!(!b.context(KEEP_CHARS).contains("Трицератопс"));
        assert!(!a.transcript(4000).contains("Оладьи"));
        assert!(!a.context(KEEP_CHARS).contains("общий разговор"));
        let thread = a.thread();
        drop((a, b, m));
        let m = mem(&dir);
        let a = m.scoped(Some("profile/a"));
        assert_eq!(thread, a.thread());
        assert!(a.search("Динозавры", "").contains("Трицератопс"));
        assert!(m.scoped(None).context(KEEP_CHARS).contains("общий разговор"));
        assert!(!m.scoped(None).context(KEEP_CHARS).contains("Оладьи"));
    }

    /// Колонку выдернули из розетки: файл пустой, а память должна вернуться из копии.
    #[test]
    fn broken_chat_file_is_restored_from_the_copy() {
        let dir = std::env::temp_dir().join(format!("jmem-broken-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.st.lock().unwrap().d.profile = "Любит острое".into();
        m.add("привет", "и тебе");
        let thread = m.thread();
        m.backup();
        drop(m);
        std::fs::write(dir.join("chatgpt-chat.json"), b"").unwrap();
        let m = mem(&dir);
        assert_eq!(m.thread(), thread);
        assert!(m.context(KEEP_CHARS).contains("Любит острое"));
        // Удалили факт в панели, а потом стёрли всё: из копии ничего не возвращается.
        m.set_profile("Любит чай").unwrap();
        drop(m);
        std::fs::write(dir.join("chatgpt-chat.json"), b"").unwrap();
        let m = mem(&dir);
        assert!(m.facts().contains("чай") && !m.facts().contains("острое"));
        m.erase();
        drop(m);
        std::fs::write(dir.join("chatgpt-chat.json"), b"").unwrap();
        assert!(mem(&dir).facts().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn archive_roundtrip_and_search() {
        let dir = std::env::temp_dir().join(format!("jmem-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.add("Как приготовить пиццу?", "Тесто, соус, сыр.");
        m.add("Включи свет", "[Готово.]");
        m.add_fact("включил на YouTube: «Лекция»");
        let id = m.thread();
        drop(m);
        let m = mem(&dir);
        assert_eq!(m.thread(), id);
        assert_eq!(m.st.lock().unwrap().archive_len, 3);
        assert!(m.search("тот рецепт пиццы", "").contains("пиццу"));
        assert!(m.search("квантовая физика", "").contains("ничего не нашлось"));
        assert!(m.search("", "сегодня").contains("Включи свет"));
        assert!(m.context(KEEP_CHARS).contains("Человек: Как приготовить пиццу?"));
        let r = m.edit("рецепт пиццы", "хозяина зовут Павел", &["пицца".into()]);
        assert!(r.contains("удалено реплик — 1"), "{r}");
        assert!(m.state()["profile"].as_str().unwrap().contains("Павел"));
        m.add("про пиццу ещё раз", "ок");
        assert_eq!(m.st.lock().unwrap().archive_len, 2, "после «забудь» реплики про это не пишутся");
        let (page, more) = m.archive_page("свет", 0, 10);
        assert_eq!((page.len(), more), (1, false));
        assert_eq!(m.delete_turns(&[page[0].n]), 1);
        m.reset();
        assert_ne!(m.thread(), id);
        m.erase();
        assert_eq!(m.state()["archive"], 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn helpers() {
        assert_eq!(recall_terms("Что ты говорил про пиццу вчера?"), vec!["пицц"]);
        assert_eq!(month_label("2026-11"), "ноябрь 2026");
        let (p, s, ok) = sections("О ХОЗЯИНЕ:\n- зовут Павел\nДОГОВОРЁННОСТИ:\n- нет\nХРОНОЛОГИЯ:\n- 14.11 пицца");
        assert!(ok && p == "- зовут Павел" && s.starts_with("ДОГОВОРЁННОСТИ:"));
        assert_eq!(profile_lines("Зовут Павел. Любит пиццу."), "- Зовут Павел.\n- Любит пиццу.");
        assert!(!worthy("Яндекс недоступен") && worthy("Готово."));
    }

    #[tokio::test]
    async fn compact_preserves_existing_facts_when_llm_drops_them() {
        let dir = std::env::temp_dir().join(format!("jmem-compact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.set_profile("- Любит арбуз с солью\n- Старая шутка: ну ты даёшь (хозяин сам попросил запомнить, 21.11)\n- Договорились на фразу ёлки-палки").unwrap();
        m.add("Привет, включи свет", "Окей");
        m.add("Ну как там?", "Нормально");
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = calls.clone();
        m.set_summarizer(Some(Arc::new(move |_instr, _text| {
            calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {
                Ok("О ХОЗЯИНЕ:\n- Собирает модели самолётов\nДОГОВОРЁННОСТИ:\n- нет\nХРОНОЛОГИЯ:\n- сегодня болтали".into())
            })
        })));
        let n = m.compact_now().await.unwrap();
        assert_eq!(n, 1);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let prof = m.state()["profile"].as_str().unwrap().to_string();
        assert!(prof.contains("арбуз с солью"), "{prof}");
        assert!(prof.contains("ну ты даёшь"), "{prof}");
        assert!(prof.contains("фразу ёлки-палки"), "{prof}");
        assert!(prof.contains("Собирает модели самолётов"), "{prof}");
        assert!(dir.join("chatgpt-chat.bak.json").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn compact_retries_timeout_and_only_advances_past_summarized_turns() {
        let dir = std::env::temp_dir().join(format!("jmem-retry-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.set_profile("- Живёт в Минске").unwrap();
        for word in ["первый", "второй", "третий", "четвёртый", "последний"] {
            m.add(word, "Ответ");
        }
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        m.set_summarizer(Some(Arc::new(move |_, text| {
            let mut seen = seen.lock().unwrap();
            seen.push(text);
            let first = seen.len() == 1;
            Box::pin(async move {
                if first { Err("Провайдер не ответил вовремя".into()) }
                else { Ok("ДОГОВОРЁННОСТИ:\n- нет\nХРОНОЛОГИЯ:\n- разговор".into()) }
            })
        })));
        assert_eq!(m.compact_now().await.unwrap(), 2);
        {
            let sent = requests.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert!(sent[0].contains("четвёртый") && !sent[0].contains("последний"));
            assert!(sent[1].contains("Живёт в Минске") && sent[1].contains("второй") && !sent[1].contains("третий"));
            let st = m.st.lock().unwrap();
            assert_eq!(st.pending()[0].user, "третий");
            assert_eq!(st.fail_until, 0);
        }
        assert_eq!(m.compact_now().await.unwrap(), 2);
        assert_eq!(m.st.lock().unwrap().pending()[0].user, "последний");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn long_history_retries_in_small_batches_and_keeps_unsent_turns() {
        let dir = std::env::temp_dir().join(format!("jmem-long-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        for n in 1..=209 { m.add(&format!("turn-{n:03}"), "ok"); }
        let sizes = Arc::new(Mutex::new(Vec::new()));
        let seen = sizes.clone();
        m.set_summarizer(Some(Arc::new(move |_, text| {
            let count = text.matches("turn-").count();
            seen.lock().unwrap().push(count);
            Box::pin(async move {
                if count > 8 { Err("Провайдер не ответил вовремя".into()) }
                else { Ok("ДОГОВОРЁННОСТИ:\n- нет\nХРОНОЛОГИЯ:\n- разговор".into()) }
            })
        })));
        assert_eq!(m.compact_now().await.unwrap(), 8);
        assert_eq!(*sizes.lock().unwrap(), vec![32, 16, 8]);
        assert_eq!(m.st.lock().unwrap().pending().len(), 201);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn compact_bounds_retries_preserves_queue_and_respects_reset() {
        let dir = std::env::temp_dir().join(format!("jmem-fail-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.add("Вопрос", "Ответ");
        m.add("Ещё", "Да");
        for (error, expected) in [("Провайдер не ответил вовремя", 2), ("Нужна авторизация", 1)] {
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let count = calls.clone();
            m.set_summarizer(Some(Arc::new(move |_, _| {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async move { Err(error.into()) })
            })));
            assert_eq!(m.compact_now().await.unwrap_err(), error);
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), expected);
            let st = m.st.lock().unwrap();
            assert!(!st.compacting);
            assert_eq!(st.pending().len(), 2);
        }
        let weak = Arc::downgrade(&m);
        m.set_summarizer(Some(Arc::new(move |_, _| {
            let memory = weak.upgrade().unwrap();
            assert_eq!(memory.st.lock().unwrap().pending().len(), 2);
            memory.reset();
            Box::pin(async { Err("Провайдер не ответил вовремя".into()) })
        })));
        assert_eq!(m.compact_now().await.unwrap(), 0);
        assert!(m.st.lock().unwrap().pending().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn new_character_beats_old_answers_in_memory() {
        let dir = std::env::temp_dir().join(format!("jmem-persona-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        assert!(!instructions(&m, false).contains("характер"), "без истории напоминать не о чем");
        m.add("Как дела?", "Здорово, бро!");
        for chatgpt in [false, true] {
            let text = instructions(&m, chatgpt);
            let (history, rule) = (text.find("Здорово, бро!").unwrap(), text.find("манеру из прошлых ответов не копируй"));
            assert!(rule.is_some_and(|rule| rule > history), "правило идёт после истории: {text}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn every_timeout_in_a_row_makes_the_rest_longer() {
        let dir = std::env::temp_dir().join(format!("jmem-rest-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        for n in 0..12 { m.add(&format!("Вопрос {n}"), "Ответ"); }
        let answer = Arc::new(Mutex::new(Err::<String, String>("Провайдер не ответил вовремя".into())));
        let say = answer.clone();
        m.set_summarizer(Some(Arc::new(move |_, _| { let r = say.lock().unwrap().clone(); Box::pin(async move { r }) })));
        let rest = || (m.st.lock().unwrap().fail_until - m.now().timestamp().as_second() + 5) / 60;
        for minutes in [10, 20, 40, 80, 160, 300, 300] {
            m.compact_now().await.unwrap_err();
            assert_eq!(rest(), minutes);
        }
        *answer.lock().unwrap() = Ok("ДОГОВОРЁННОСТИ:\n- нет\nХРОНОЛОГИЯ:\n- разговор".into());
        m.compact_now().await.unwrap();
        assert_eq!(m.st.lock().unwrap().fail_until, 0);
        for n in 0..12 { m.add(&format!("Ещё {n}"), "Ответ"); }
        *answer.lock().unwrap() = Err("Нет соединения с ChatGPT".into());
        for _ in 0..3 { m.compact_now().await.unwrap_err(); assert_eq!(rest(), 10, "сеть вернётся в любую минуту"); }
        *answer.lock().unwrap() = Err("Провайдер не ответил вовремя".into());
        m.compact_now().await.unwrap_err();
        assert_eq!(rest(), 10);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn remember_only_edit_appends_without_calling_summarizer() {
        let dir = std::env::temp_dir().join(format!("jmem-rem-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.set_profile("- Старая шутка про кота").unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = calls.clone();
        m.set_summarizer(Some(Arc::new(move |_instr, _text| {
            calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok("О ХОЗЯИНЕ:\n- обрезано\nДОГОВОРЁННОСТИ:\nХРОНОЛОГИЯ:".into()) })
        })));
        let res = m.edit("", "говорить доброе утро", &[]);
        assert!(res.contains("Запомнил"), "{res}");
        tokio::time::sleep(Duration::from_millis(20)).await;
        m.maintain().await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        let prof = m.state()["profile"].as_str().unwrap().to_string();
        assert!(prof.contains("Старая шутка про кота"), "{prof}");
        assert!(prof.contains("говорить доброе утро"), "{prof}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn forget_edit_removes_only_matching_facts_and_preserves_rest() {
        let dir = std::env::temp_dir().join(format!("jmem-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.set_profile("- Любит арбуз с солью\n- Играет в шахматы с соседом\n- Шутит на фразу ёлки-палки").unwrap();
        m.set_summarizer(Some(Arc::new(move |_instr, _text| {
            Box::pin(async {
                Ok("О ХОЗЯИНЕ:\n- Играет в шахматы с соседом\nДОГОВОРЁННОСТИ:\nХРОНОЛОГИЯ:".into())
            })
        })));
        let _ = m.edit("арбуз", "", &["арбуз".into()]);
        m.maintain().await;
        let prof = m.state()["profile"].as_str().unwrap().to_string();
        assert!(!prof.contains("арбуз"), "{prof}");
        assert!(prof.contains("шахматы с соседом"), "{prof}");
        assert!(prof.contains("фразу ёлки-палки"), "{prof}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn context_with_respects_section_flags_and_custom_limit() {
        let dir = std::env::temp_dir().join(format!("jmem-ctx-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.set_profile("- Зовут Максим").unwrap();
        m.set_summary("28.12: Обсуждали Tidal.").unwrap();
        m.add("Привет, включи музыку пожалуйста сейчас на полную громкость", "Включаю плейлист с любимыми песнями для тебя.");
        m.add("А какая погода завтра", "Будет солнечно.");

        let full = m.context_with(KEEP_CHARS, true, true, true);
        assert!(full.contains("Зовут Максим"));
        assert!(full.contains("Обсуждали Tidal"));
        assert!(full.contains("включи музыку"));

        let no_recent = m.context_with(KEEP_CHARS, true, true, false);
        assert!(no_recent.contains("Зовут Максим"));
        assert!(no_recent.contains("Обсуждали Tidal"));
        assert!(!no_recent.contains("включи музыку"));

        let only_summary = m.context_with(KEEP_CHARS, false, true, false);
        assert!(!only_summary.contains("Зовут Максим"));
        assert!(only_summary.contains("Обсуждали Tidal"));
        assert!(!only_summary.contains("включи музыку"));

        let none = m.context_with(KEEP_CHARS, false, false, false);
        assert!(none.is_empty());

        let short = m.context_with(90, false, false, true);
        assert!(short.contains("погода завтра") || short.contains("солнечно"));
        assert!(!short.contains("Привет, включи музыку"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn secrets_are_never_saved_to_memory_or_archive() {
        let dir = std::env::temp_dir().join(format!("jmem-secret-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        m.add("Мой пароль от банка 1234", "Запомнил");
        m.add("PIN-код карты 8899", "Хорошо");
        m.add("Запомни пароль от вайфая: qwerty123", "Запомнил пароль qwerty123");
        m.add("Мой номер карты 4276 3800 1234 5678", "Не буду запоминать");
        m.add("Как приготовить пиццу?", "Тесто, соус, сыр.");
        m.add("Меня зовут Иван", "Привет, Иван");
        {
            let st = m.st.lock().unwrap();
            let all = format!("{} {} {}", st.d.profile, st.d.summary, st.d.family);
            for secret in ["1234", "8899", "qwerty123", "4276", "5678"] {
                assert!(!all.contains(secret), "секрет {secret} попал в память: {all}");
            }
            assert_eq!(st.archive_len, 2, "реплики с секретами не должны попадать в архив: {}", st.archive_len);
        }
        let archive = std::fs::read_to_string(m.archive_path()).unwrap();
        assert!(!archive.contains("1234") && !archive.contains("qwerty123") && !archive.contains("4276"), "архив: {archive}");
        assert!(archive.contains("пицц") && archive.contains("Иван"));
        // «Запомни пароль …» через edit_memory — отказ, ничего не записано.
        let r = m.edit("", "мой пароль 5566", &[]);
        assert!(r.contains("не запоминаю"), "{r}");
        assert!(!m.state()["profile"].as_str().unwrap().contains("5566"));
        // Панель и семейная память тоже не принимают секреты.
        assert!(m.set_profile("- мой пароль 5566").is_err());
        assert!(m.set_family("- код от двери 7788").is_err());
        assert!(m.add_family("мой пин 9999").contains("не запоминаю"));
        assert!(!m.family_profile().contains("9999"));
        // Поиск не отдаёт секреты.
        let hit = m.search("пароль", "");
        assert!(!hit.contains("1234") && !hit.contains("5566"), "{hit}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_made_before_the_secret_filter_stay() {
        let dir = std::env::temp_dir().join(format!("jmem-secret-old-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let saved = json!({
            "id": "old", "next": 3, "since": 1,
            "profile": "- Мой пароль от банка 1234\n- любит футбол",
            "summary": "токен abc123def456\n- обсуждали пиццу",
            "family": "- код от домофона 5678\n- Иван и Мария — пара",
            "chronicle": [{"month": "2026-11", "text": "- пароль 0000\n- ездили в Сочи", "turns": 2}]
        });
        std::fs::write(dir.join("chatgpt-chat.json"), serde_json::to_vec(&saved).unwrap()).unwrap();
        let archive = [
            r#"{"n":1,"ts":1,"user":"Мой пароль 4321","bot":"Запомнил"}"#,
            r#"{"n":2,"ts":2,"user":"Как дела?","bot":"Отлично"}"#,
        ]
        .join("\n") + "\n";
        std::fs::write(dir.join("chatgpt-chat-archive.jsonl"), archive).unwrap();
        let m = mem(&dir);
        let state = m.state();
        let all = format!("{} {} {}", state["profile"], state["summary"], state["family"]);
        for old in ["Мой пароль от банка 1234", "abc123def456", "код от домофона 5678", "Иван и Мария", "футбол"] {
            assert!(all.contains(old), "пропала старая запись {old}: {all}");
        }
        assert!(state["chronicle"][0]["text"].as_str().unwrap().contains("Сочи"));
        let archive = std::fs::read_to_string(m.archive_path()).unwrap();
        assert!(archive.contains("4321") && archive.contains("Как дела?"), "архив: {archive}");
        // Досье со старой записью можно править дальше, новый секрет в него не попадёт.
        m.set_profile("- Мой пароль от банка 1234\n- любит хоккей").unwrap();
        assert!(m.set_profile("- Мой пароль от банка 1234\n- мой пин 9999").is_err());
        m.set_family("- код от домофона 5678\n- Иван и Мария — семья").unwrap();
        assert!(m.set_family("- код от домофона 8765").is_err());
        assert!(m.state()["profile"].as_str().unwrap().contains("хоккей"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn looks_like_secret_detects_main_kinds() {
        for s in [
            "мой пароль от вайфая 12345",
            "PIN-код 4444",
            "токен abc123def456",
            "номер карты 4276 3800 1234 5678",
            "4276 3800 1234 5678",
            "cvv 123",
            "кодовое слово: закат",
            "пароль: qwerty",
            "запомни код от домофона 5678",
            "ключ от квартиры 1234",
        ] {
            assert!(looks_like_secret(s), "не распознан секрет: {s}");
        }
        for s in [
            "Как приготовить пиццу?",
            "Включи свет",
            "Меня зовут Иван, я люблю футбол",
            "Позвони маме",
            "Ключевой игрок — Месси",
            "Код города Москвы 495",
            "Я играю в карты по пятницам",
            "У меня день рождения 12 марта",
            "Пиноккио — мой любимый герой",
            "Как сбросить пароль на роутере?",
            "Пароль меняется в настройках панели: откройте «Доступ»",
            "Доступно три варианта: утром, днём и вечером",
            "Дверь открывали: датчик сработал в 10:45",
            "Картина 1889 года, серия 2024",
            "Номер телефона мамы 89161234567",
            "В запрос помещается 128000 токенов",
        ] {
            assert!(!looks_like_secret(s), "ложное срабатывание: {s}");
        }
    }

    #[test]
    fn profile_memory_context_includes_personal_and_compact_family() {
        let dir = std::env::temp_dir().join(format!("jmem-family-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = mem(&dir);
        // Семейный слой в общей памяти дома.
        root.add_family("Иван и Мария — пара, живут вместе");
        root.add_family("У Ивана день рождения 12 марта");
        assert!(root.family_profile().contains("Иван и Мария"));
        let vlad = root.scoped(Some("profile/vlad"));
        vlad.set_profile("- Иван любит футбол").unwrap();
        assert!(vlad.family_profile().contains("Иван и Мария"), "семейный слой доступен из личной памяти");
        // Личный факт, добавленный из профиля, уходит в общий семейный слой.
        vlad.add_family("Мария любит кошек");
        let fam = root.family_profile();
        assert!(fam.contains("Иван и Мария") && fam.contains("Мария любит кошек"), "{fam}");
        // Семейный слой хранится только в корневой памяти, не в профильной,
        // и НЕ подмешивается в системный промпт — контекст остаётся прежнего размера.
        let vctx = vlad.context(KEEP_CHARS);
        assert!(!vctx.contains("Иван и Мария"), "личный контекст не содержит семейный слой: {vctx}");
        let vtext = instructions(&vlad, false);
        assert!(vtext.contains("Иван любит футбол"), "{vtext}");
        assert!(!vtext.contains("Мария любит кошек"), "семейный слой занял промпт: {vtext}");
        assert!(!vtext.contains("Иван и Мария"), "семейный слой занял промпт: {vtext}");
        assert!(vtext.contains("семейной памяти") && vtext.contains("recall_conversation"), "нет подсказки про recall: {vtext}");
        assert!(vtext.contains("scope: \"family\""), "{vtext}");
        // Другой человек не видит чужие личные факты в промпте; семейный слой — по recall.
        let katya = root.scoped(Some("profile/katya"));
        katya.set_profile("- Мария любит вязать").unwrap();
        let ktext = instructions(&katya, false);
        assert!(ktext.contains("Мария любит вязать"), "{ktext}");
        assert!(!ktext.contains("Иван любит футбол"), "чужое досье утекло: {ktext}");
        assert!(!ktext.contains("Мария любит кошек"), "семейный факт занял промпт: {ktext}");
        // В общей памяти (mode=shared) промпт тоже без семейного слоя.
        let rtext = instructions(&root, false);
        assert!(!rtext.contains("Мария любит кошек"), "{rtext}");
        assert!(rtext.contains("recall_conversation"), "{rtext}");
        // Личный поиск не уходит в чужие разговоры из корневого архива.
        root.add("Мария пекла вишнёвый пирог", "очень личный ответ");
        vlad.add("Иван спросил про машину", "ответ про машину");
        let hit = vlad.search("вишнёвый пирог", "");
        assert!(!hit.contains("очень личный ответ"), "чужой разговор утёк в личный поиск: {hit}");
        // Общие факты из семейного слоя доступны через recall_conversation.
        let fam_hit = vlad.search("кошек", "");
        assert!(fam_hit.contains("Мария любит кошек"), "семейный факт не найден через recall: {fam_hit}");
        // Память без семейного слоя работает как раньше.
        let empty = std::env::temp_dir().join(format!("jmem-family-empty-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&empty).unwrap();
        let plain = mem(&empty);
        assert!(!instructions(&plain, false).contains("Семейная память"));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[tokio::test]
    async fn compact_fills_family_layer_in_root_from_profile_or_shared() {
        let dir = std::env::temp_dir().join(format!("jmem-familyc-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = mem(&dir);
        root.add_family("Иван и Мария — пара");
        let vlad = root.scoped(Some("profile/vlad"));
        vlad.add("У нас с Марией годовщина 5 июня", "Запомнил");
        vlad.add("Мы едем в Сочи вдвоём", "Отлично");
        let seen_input = Arc::new(Mutex::new(String::new()));
        let seen = seen_input.clone();
        vlad.set_summarizer(Some(Arc::new(move |_i, t| {
            *seen.lock().unwrap() = t;
            Box::pin(async {
                Ok("О ХОЗЯИНЕ:\n- Иван любит море\nСЕМЬЯ:\n- Иван и Мария — пара\n- У Ивана и Марии годовщина 5 июня\n- Поездка в Сочи вдвоём\nДОГОВОРЁННОСТИ:\n- нет\nХРОНОЛОГИЯ:\n- сегодня болтали".into())
            })
        })));
        assert_eq!(vlad.compact_now().await.unwrap(), 1);
        // В запрос на сжатие личной памяти попал прежний семейный слой из корня — чтобы модель его не потеряла.
        assert!(seen_input.lock().unwrap().contains("Иван и Мария — пара"));
        let fam = root.state()["family"].as_str().unwrap().to_string();
        assert!(fam.contains("Иван и Мария — пара"), "старый семейный факт потерян: {fam}");
        assert!(fam.contains("годовщина 5 июня"), "{fam}");
        assert!(fam.contains("Поездка в Сочи"), "{fam}");
        assert_eq!(vlad.state()["family"], root.state()["family"]);
        // В файле личной памяти семейного слоя нет — он только в корне.
        assert!(vlad.st.lock().unwrap().d.family.is_empty());
        let root_json = std::fs::read_to_string(dir.join("chatgpt-chat.json")).unwrap();
        assert!(root_json.contains("Поездка в Сочи"));
        // Повторное сжатие без семейного раздела не затирает накопленный семейный слой.
        vlad.set_summarizer(Some(Arc::new(move |_i, _t| {
            Box::pin(async { Ok("О ХОЗЯИНЕ:\n- любит море\nДОГОВОРЁННОСТИ:\n- нет\nХРОНОЛОГИЯ:\n- сегодня".into()) })
        })));
        vlad.add("Ещё разговор", "Ок");
        let _ = vlad.compact_now().await;
        assert!(root.state()["family"].as_str().unwrap().contains("годовщина 5 июня"));
        // В общей памяти (mode=shared) сжатие тоже наполняет семейный слой.
        let shared = mem(&dir);
        shared.add("Мы с Марией едем в Казань", "Отлично");
        shared.add("Купили билеты", "Здорово");
        shared.set_summarizer(Some(Arc::new(move |_i, _t| {
            Box::pin(async {
                Ok("О ХОЗЯИНЕ:\n- любит путешествия\nСЕМЬЯ:\n- Поездка в Казань\nДОГОВОРЁННОСТИ:\n- нет\nХРОНОЛОГИЯ:\n- сегодня".into())
            })
        })));
        let _ = shared.compact_now().await;
        assert!(shared.state()["family"].as_str().unwrap().contains("Казань"), "{}", shared.state()["family"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn family_prompt_is_compact_and_details_available_via_recall() {
        let dir = std::env::temp_dir().join(format!("jmem-family-cap-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = mem(&dir);
        for i in 0..30 {
            m.add_family(&format!("Общий факт {i}: семья любит собираться вместе по выходным"));
        }
        m.add_family("В семье есть альпака по кличке Лаки");
        // Семейный слой вообще не попадает в системный промпт — только короткая подсказка,
        // что он есть и ищется через recall_conversation.
        let text = instructions(&m, false);
        assert!(text.contains("семейной памяти") && text.contains("recall_conversation"), "{text}");
        assert!(!text.contains("Общий факт"), "семейные факты заняли промпт: {text}");
        assert!(!text.contains("альпака"), "семейный факт занял промпт: {text}");
        assert!(runes(&text) < 2500, "промпт разросся: {}", runes(&text));
        // А по запросу нужные семейные факты локально находятся через recall.
        let hit = m.search("альпака", "");
        assert!(hit.contains("альпака по кличке Лаки"), "{hit}");
        let hit2 = m.search("выходным", "");
        assert!(hit2.contains("Общий факт") && hit2.contains("Из семейной памяти"), "{hit2}");
        assert!(runes(&hit2) <= 2300, "recall отдаёт слишком много: {}", runes(&hit2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_memory_can_be_imported_into_person() {
        let dir = std::env::temp_dir().join(format!("jmem-import-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = mem(&dir);
        root.set_profile("- любит футбол").unwrap();
        root.add("Как дела?", "Отлично");
        let dst = root.scoped(Some("person/vp1"));
        let copied = dst.import_shared_from(&root);
        assert!(copied >= 1);
        let st = dst.state();
        assert!(st["profile"].as_str().unwrap().contains("футбол"), "{st}");
        assert!(st["summary"].as_str().unwrap().contains("Отлично") || st["profile"].as_str().unwrap().contains("футбол"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn people_memory_scope_uses_confident_voiceprint_and_keeps_old_modes() {
        let dir = std::env::temp_dir().join(format!("jmem-people-{}", crate::chatgpt::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let mut s = crate::settings::Settings::default();
        let matched = crate::bio::SpeakerMatch {
            id: "vp1".into(),
            name: "Иван".into(),
            profile_id: "p1".into(),
            score: 0.9,
            confident: true,
            memory: true,
            auto_assistant: false,
            character: String::new(),
            child: 0,
        };
        // По умолчанию — старое поведение: общая память.
        assert_eq!(memory_scope(&store, &s, "p1"), None);
        s.memory.separate = true;
        assert_eq!(memory_scope(&store, &s, "p1").as_deref(), Some("p1"));
        // Режим «по людям»: уверенно узнанный человек получает свою область памяти.
        s.memory.people = true;
        s.memory.separate = false;
        store.set_dialog_speaker(Some(matched.clone()));
        store.set_dialog_voice_active(true);
        assert_eq!(memory_scope(&store, &s, "p1").as_deref(), Some("person/vp1"));
        // Память конкретного человека можно выключить — тогда он гость без памяти.
        store.set_dialog_speaker(Some(crate::bio::SpeakerMatch { memory: false, ..matched.clone() }));
        assert_eq!(memory_scope(&store, &s, "p1").as_deref(), Some(GUEST_SCOPE));
        store.set_dialog_speaker(Some(matched.clone()));
        // Неуверенное совпадение и неузнанный голос в голосовом разговоре — гость без памяти.
        store.set_dialog_speaker(Some(crate::bio::SpeakerMatch { confident: false, ..matched.clone() }));
        assert_eq!(memory_scope(&store, &s, "p1").as_deref(), Some(GUEST_SCOPE));
        store.set_dialog_speaker(None);
        assert_eq!(memory_scope(&store, &s, "p1").as_deref(), Some(GUEST_SCOPE));
        // Текст в панели (не голосовой разговор) в режиме «по людям» — обычная общая память.
        store.set_dialog_voice_active(false);
        assert_eq!(memory_scope(&store, &s, "p1"), None);
        // Конец разговора (профиль сброшен) очищает и говорящего.
        store.set_dialog_speaker(Some(matched));
        store.set_dialog_profile(Some("p1".into()));
        assert!(store.dialog_speaker().is_some());
        store.set_dialog_profile(None);
        assert!(store.dialog_speaker().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
