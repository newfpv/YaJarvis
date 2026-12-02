//! Локальный детерминированный парсер команд умного дома на русском языке (без LLM).

use crate::normal;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoverAction {
    Open,
    Close,
    Stop,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VacuumAction {
    Start,
    Pause,
    Stop,
    ReturnToBase,
    Status,
    CleanRoom,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HomeIntent {
    Power {
        on: bool,
        target: String,
        room: Option<String>,
        everywhere: bool,
    },
    Brightness {
        pct: Option<u8>,
        delta: Option<i8>,
        target: String,
        room: Option<String>,
        everywhere: bool,
    },
    Color {
        hex: Option<&'static str>,
        temp_k: Option<u16>,
        target: String,
        room: Option<String>,
        everywhere: bool,
    },
    Cover {
        action: CoverAction,
        target: String,
        room: Option<String>,
        everywhere: bool,
    },
    ClimateTemp {
        temp_c: i32,
        target: String,
        room: Option<String>,
    },
    ClimateMode {
        mode: &'static str,
        target: String,
        room: Option<String>,
    },
    FanSpeed {
        pct: Option<u8>,
        delta: Option<i8>,
        target: String,
        room: Option<String>,
    },
    Lock {
        lock: bool,
        target: String,
        room: Option<String>,
    },
    Scene {
        name: String,
    },
    Vacuum {
        action: VacuumAction,
        room: Option<String>,
    },
    Status {
        target: String,
        room: Option<String>,
    },
}

const LEAD_WORDS: &[&str] = &["эй", "слушай", "так", "ну", "джарвис", "jarvis", "пожалуйста"];
const FILLER_WORDS: &[&str] = &[
    "в", "во", "на", "у", "и", "пожалуйста", "джарвис", "мне", "там", "тут", "здесь", "дома",
];
const LIGHT_GENERIC: &[&str] = &[
    "свет", "освещение", "люстра", "люстру", "лампы", "лампу", "лампочка", "лампочку", "ламп",
];
const COVER_WORDS: &[&str] = &[
    "штор", "штора", "шторы", "занавес", "жалюз", "рольштор", "ролет", "рулон", "гардин", "тюл",
];
const BLOCKED_MEDIA: &[&str] = &[
    "музык", "песн", "трек", "плейлист", "альбом", "подкаст", "радио", "ютуб", "ютьюб", "youtube",
    "таймер", "будильник", "напомин", "блютуз", "bluetooth", "громкост", "громче", "тише", "видео",
    "ролик", "клип", "фильм", "кино",
];
const QUESTION_PREFIXES: &[&str] = &[
    "как ", "почему ", "зачем ", "расскажи ", "подскажи ", "объясни ", "что такое ",
    "сколько времени", "который час", "запомни ", "забудь ",
];
const BAD_ROOM_WORDS: &[&str] = &[
    "максимум", "минимум", "полную", "половину", "треть", "четверть", "базу", "зарядку",
    "паузу", "процентов", "процент", "градус", "градуса", "градусов", "свой",
];

pub fn strip_lead(text: &str) -> String {
    let n = normal(text);
    let mut words: Vec<&str> = n.split_whitespace().collect();
    while words.first().is_some_and(|w| LEAD_WORDS.contains(w)) {
        words.remove(0);
    }
    while words.last().is_some_and(|w| *w == "пожалуйста") {
        words.pop();
    }
    words.join(" ")
}

pub fn stems(text: &str) -> Vec<String> {
    normal(text)
        .split_whitespace()
        .filter(|w| !FILLER_WORDS.contains(w))
        .map(stem_word)
        .filter(|w| !w.is_empty())
        .collect()
}

pub fn stem_word(word: &str) -> String {
    let mut chars: Vec<char> = word.chars().collect();
    if chars.len() > 4 {
        chars.pop();
    }
    if chars.len() > 5 && chars.last().is_some_and(|c| "аеиоуыэюяйь".contains(*c)) {
        chars.pop();
    }
    chars.into_iter().collect()
}

pub fn same_stem(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    let length = ca.len().min(cb.len());
    let max_len = ca.len().max(cb.len());
    let shared = ca.iter().zip(cb.iter()).take_while(|(x, y)| x == y).count();
    (length >= 3 && max_len <= length + 1 && shared == length)
        || (length >= 4 && (shared == length || (length == 4 && shared >= 3)))
}

pub fn subset_stems(query: &[String], target: &[String]) -> bool {
    !query.is_empty() && query.iter().all(|q| target.iter().any(|t| same_stem(q, t)))
}

pub fn room_matches(known_room: &str, query: &str) -> bool {
    let kr = normal(known_room);
    let q = normal(query);
    if kr.is_empty() || q.is_empty() {
        return false;
    }
    if kr == q {
        return true;
    }
    let k_words: Vec<&str> = kr.split_whitespace().collect();
    let q_words: Vec<&str> = q.split_whitespace().collect();
    if k_words.len() != q_words.len() {
        return false;
    }
    k_words.iter().zip(q_words.iter()).all(|(a, b)| {
        *a == *b || {
            let sa = stem_word(a);
            let sb = stem_word(b);
            same_stem(&sa, &sb) || b.starts_with(&sa) || a.starts_with(&sb)
        }
    })
}

pub fn is_generic_light(target: &str) -> bool {
    let ws: Vec<&str> = target.split_whitespace().collect();
    !ws.is_empty()
        && ws.iter().all(|w| {
            LIGHT_GENERIC.contains(w)
                || ["свет", "освещ", "люстр", "ламп"]
                    .iter()
                    .any(|p| w.starts_with(p))
        })
}

pub fn is_cover_word(target: &str) -> bool {
    target.split_whitespace().any(|w| COVER_WORDS.iter().any(|c| w.starts_with(c)))
}

pub fn hex_to_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let s = hex.trim().trim_start_matches('#');
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some(((v >> 16) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8))
}

/// Возвращает (H 0..360, S 0..1000, V 0..1000) для локального RGB-преобразования.
pub fn hex_to_hsv(hex: &str) -> Option<(u16, u16, u16)> {
    let (r, g, b) = hex_to_rgb(hex)?;
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if (max - r).abs() < 1e-9 {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if (max - g).abs() < 1e-9 {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let s = if max == 0.0 { 0.0 } else { d / max };
    Some((h.round() as u16, (s * 1000.0).round() as u16, (max * 1000.0).round() as u16))
}

pub fn color_from_stem(word: &str) -> Option<(Option<&'static str>, Option<u16>)> {
    let w = word.trim();
    if w.starts_with("красн") {
        Some((Some("#FF0000"), None))
    } else if w.starts_with("оранжев") {
        Some((Some("#FF7A00"), None))
    } else if w.starts_with("желт") {
        Some((Some("#FFD000"), None))
    } else if w.starts_with("зелен") {
        Some((Some("#00FF20"), None))
    } else if w.starts_with("голуб") {
        Some((Some("#00C8FF"), None))
    } else if w.starts_with("син") {
        Some((Some("#0030FF"), None))
    } else if w.starts_with("фиолетов") {
        Some((Some("#8A00FF"), None))
    } else if w.starts_with("розов") {
        Some((Some("#FF3CA0"), None))
    } else if w.starts_with("тепл") {
        Some((None, Some(2700)))
    } else if w.starts_with("холодн") {
        Some((None, Some(6500)))
    } else if w.starts_with("бел") || w.starts_with("нейтральн") {
        Some((None, Some(4500)))
    } else {
        None
    }
}

pub fn parse_ru_number(words: &[&str]) -> Option<i32> {
    if words.is_empty() {
        return None;
    }
    if let Ok(n) = words[0].parse::<i32>() {
        return Some(n);
    }
    let val = |w: &str| -> Option<i32> {
        match w {
            "ноль" => Some(0),
            "один" | "одна" | "одну" => Some(1),
            "два" | "две" => Some(2),
            "три" => Some(3),
            "четыре" => Some(4),
            "пять" => Some(5),
            "шесть" => Some(6),
            "семь" => Some(7),
            "восемь" => Some(8),
            "девять" => Some(9),
            "десять" => Some(10),
            "одиннадцать" => Some(11),
            "двенадцать" => Some(12),
            "тринадцать" => Some(13),
            "четырнадцать" => Some(14),
            "пятнадцать" => Some(15),
            "шестнадцать" => Some(16),
            "семнадцать" => Some(17),
            "восемнадцать" => Some(18),
            "девятнадцать" => Some(19),
            "двадцать" => Some(20),
            "тридцать" => Some(30),
            "сорок" => Some(40),
            "пятьдесят" => Some(50),
            "шестьдесят" => Some(60),
            "семьдесят" => Some(70),
            "восемьдесят" => Some(80),
            "девяносто" => Some(90),
            "сто" => Some(100),
            "максимум" | "полную" | "максимальную" => Some(100),
            "половину" => Some(50),
            "треть" => Some(33),
            "четверть" => Some(25),
            "минимум" | "минимальную" => Some(5),
            _ => None,
        }
    };
    let a = val(words[0])?;
    if a >= 20 && a < 100 && a % 10 == 0 {
        if let Some(b) = words.get(1).and_then(|w| val(w)).filter(|b| (1..=9).contains(b)) {
            return Some(a + b);
        }
    }
    Some(a)
}

fn split_scope(raw: &str) -> (String, Option<String>, bool) {
    let clean = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let everywhere_phrases = [
        "во всем доме", "во всей квартире", "по всему дому", "по всей квартире",
        "весь дом", "в доме", "в квартире", "везде", "всюду",
    ];
    let mut everywhere = false;
    let mut work = clean.clone();
    for p in everywhere_phrases {
        if work.contains(p) {
            everywhere = true;
            work = work.replace(p, " ").split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
    let words: Vec<&str> = work.split_whitespace().collect();
    if words.iter().any(|w| matches!(*w, "весь" | "все" | "всё")) {
        everywhere = true;
    }
    let filtered: Vec<&str> = words
        .into_iter()
        .filter(|w| !matches!(*w, "весь" | "все" | "всё" | "всем"))
        .collect();
    if everywhere && filtered.is_empty() {
        return ("свет".into(), None, true);
    }
    // Check trailing `<prep> <1-2 words room>`
    if let Some(idx) = filtered.iter().rposition(|w| matches!(*w, "в" | "во" | "на")) {
        if idx > 0 && idx + 1 < filtered.len() && filtered.len() - idx <= 3 {
            let candidate = &filtered[idx + 1..];
            if !candidate
                .iter()
                .any(|w| BAD_ROOM_WORDS.contains(w) || w.chars().any(|c| c.is_ascii_digit()))
            {
                let target = filtered[..idx].join(" ");
                let room = candidate.join(" ");
                return (target, Some(room), everywhere);
            }
        }
    }
    // Check leading `<prep> <1 room word>` alone or followed by `<target>`
    if filtered.len() == 2 && matches!(filtered[0], "в" | "во" | "на") {
        let cand = filtered[1];
        if !BAD_ROOM_WORDS.contains(&cand) && !cand.chars().any(|c| c.is_ascii_digit()) {
            return (String::new(), Some(cand.into()), everywhere);
        }
    }
    if filtered.len() >= 3 && matches!(filtered[0], "в" | "во" | "на") {
        let cand = filtered[1];
        if !BAD_ROOM_WORDS.contains(&cand) && !cand.chars().any(|c| c.is_ascii_digit()) {
            let target = filtered[2..].join(" ");
            if !target.is_empty() {
                return (target, Some(cand.into()), everywhere);
            }
        }
    }
    (filtered.join(" "), None, everywhere)
}

fn clean_device_prefix(s: &str) -> &str {
    s.trim()
        .strip_prefix("устройство ")
        .or_else(|| s.trim().strip_prefix("группу "))
        .unwrap_or(s.trim())
}

fn parse_status_query(bare: &str) -> Option<(String, Option<String>)> {
    const PREFIXES: &[(&str, &str)] = &[
        ("что с ", ""),
        ("статус ", ""),
        ("проверь ", ""),
        ("включен ли ", ""),
        ("включена ли ", ""),
        ("включены ли ", ""),
        ("выключен ли ", ""),
        ("выключена ли ", ""),
        ("открыт ли ", ""),
        ("открыта ли ", ""),
        ("закрыт ли ", ""),
        ("закрыта ли ", ""),
        ("какая температура", "температура"),
        ("сколько градусов", "температура"),
        ("какая влажность", "влажность"),
        ("какая погода", "погода"),
        ("сколько ватт", "мощность"),
        ("какая мощность", "мощность"),
    ];
    for (pref, norm_target) in PREFIXES {
        let rest = if pref.ends_with(' ') {
            bare.strip_prefix(pref)
        } else if bare == *pref {
            Some("")
        } else {
            bare.strip_prefix(&format!("{pref} "))
        };
        if let Some(rest) = rest {
            let combined = if norm_target.is_empty() {
                rest.to_string()
            } else if rest.is_empty() {
                (*norm_target).to_string()
            } else {
                format!("{norm_target} {rest}")
            };
            let (target, room, _) = split_scope(clean_device_prefix(&combined));
            let target = if target.is_empty() { "датчик".into() } else { target };
            return Some((target, room));
        }
    }
    None
}

fn climate_mode_from_word(w: &str) -> Option<&'static str> {
    if w.starts_with("охлажд") || w.starts_with("охлад") || w.starts_with("холод") {
        Some("cool")
    } else if w.starts_with("обогрев") || w.starts_with("нагрев") || w.starts_with("отоп") {
        Some("heat")
    } else if w.starts_with("осуш") {
        Some("dry")
    } else if w.starts_with("вентиляц") || w.starts_with("проветр") {
        Some("fan_only")
    } else if w.starts_with("автореж") || w == "авто" || w.starts_with("автомат") {
        Some("auto")
    } else {
        None
    }
}

pub fn parse_intent(text: &str) -> Option<HomeIntent> {
    if text.chars().any(char::is_control) {
        return None;
    }
    let bare = strip_lead(text);
    if bare.is_empty() || bare.split_whitespace().count() > 16 {
        return None;
    }
    if QUESTION_PREFIXES.iter().any(|p| bare.starts_with(p)) {
        return None;
    }
    if BLOCKED_MEDIA.iter().any(|b| bare.contains(b)) {
        return None;
    }
    let padded = format!(" {bare} ");
    if [" через ", " потом ", " кроме ", " если ", " когда "]
        .iter()
        .any(|w| padded.contains(w))
    {
        return None;
    }

    // 1. Explicit scene
    for pref in ["запусти сценарий ", "включи сценарий ", "активируй сценарий ", "запусти режим "] {
        if let Some(name) = bare.strip_prefix(pref) {
            let name = name.trim();
            if !name.is_empty() {
                return Some(HomeIntent::Scene { name: name.into() });
            }
        }
    }

    // 2. Vacuum intent
    if ["пылесос", "пылик", "робот", "уборк"].iter().any(|w| bare.contains(w))
        || bare.starts_with("убери ")
        || bare.starts_with("пропылесось ")
        || bare == "уберись"
    {
        let action = if bare.contains("на баз") || bare.contains("на заряд") {
            VacuumAction::ReturnToBase
        } else if bare.contains("пауз") {
            VacuumAction::Pause
        } else if ["останови ", "выключи ", "выруби ", "отключи ", "прекрати "]
            .iter()
            .any(|v| bare.starts_with(v))
        {
            VacuumAction::Stop
        } else if ["где ", "что с ", "как там ", "статус "].iter().any(|v| bare.starts_with(v)) {
            VacuumAction::Status
        } else if bare.starts_with("убери ") || bare.starts_with("пропылесось ") || bare.contains(" в ") || bare.contains(" на ") {
            let (_, room, _) = split_scope(
                bare.strip_prefix("убери ")
                    .or_else(|| bare.strip_prefix("пропылесось "))
                    .unwrap_or(&bare),
            );
            return Some(HomeIntent::Vacuum {
                action: if room.is_some() { VacuumAction::CleanRoom } else { VacuumAction::Start },
                room,
            });
        } else {
            VacuumAction::Start
        };
        return Some(HomeIntent::Vacuum { action, room: None });
    }

    // 3. Status queries
    if let Some((target, room)) = parse_status_query(&bare) {
        return Some(HomeIntent::Status { target, room });
    }

    let words: Vec<&str> = bare.split_whitespace().collect();

    // 3b. Lock / Child-lock intent
    if let Some(first) = words.first().copied() {
        let mentions_lock = bare.contains("замок") || bare.contains("блокировк");
        let lock_dir = if matches!(first, "заблокируй" | "заблокировать")
            || (mentions_lock && matches!(first, "закрой" | "закрыть" | "включи" | "поставь"))
        {
            Some(true)
        } else if matches!(first, "разблокируй" | "разблокировать")
            || (mentions_lock && matches!(first, "открой" | "открыть" | "выключи" | "сними"))
        {
            Some(false)
        } else {
            None
        };
        if let Some(lock) = lock_dir {
            let rest = words[1..].join(" ");
            let (target, room, _) = split_scope(clean_device_prefix(&rest));
            let target = if target.is_empty() { "замок".into() } else { target };
            return Some(HomeIntent::Lock { lock, target, room });
        }
    }

    // 4. Climate temperature
    if ["градус", "температур", "кондиционер", "кондей", "кондер", "обогревател", "термостат", "климат"]
        .iter()
        .any(|k| bare.contains(k))
    {
        for i in 0..words.len() {
            if matches!(words[i], "до" | "на") || i + 1 < words.len() && words[i + 1].starts_with("градус") || words[i].chars().all(|c| c.is_ascii_digit()) {
                let slice = if matches!(words[i], "до" | "на") { &words[i + 1..] } else { &words[i..] };
                if let Some(t) = parse_ru_number(slice).filter(|t| (10..=35).contains(t)) {
                    let target_words: Vec<&str> = words
                        .iter()
                        .copied()
                        .filter(|w| {
                            !matches!(*w, "поставь" | "установи" | "сделай" | "включи" | "температуру" | "температура" | "на" | "до")
                                && !w.starts_with("градус")
                                && parse_ru_number(&[*w]).is_none()
                        })
                        .collect();
                    let (target, room, _) = split_scope(&target_words.join(" "));
                    let target = if target.is_empty() { "кондиционер".into() } else { target };
                    return Some(HomeIntent::ClimateTemp { temp_c: t, target, room });
                }
            }
        }
    }

    // 4b. Climate mode
    if ["включи", "поставь", "установи", "переключи", "переведи", "сделай"]
        .iter()
        .any(|v| words.first() == Some(v))
        && !is_generic_light(&bare)
    {
        let has_climate_noun = ["кондиционер", "кондей", "кондер", "климат"]
            .iter()
            .any(|k| bare.contains(k));
        if let Some((m_idx, mode)) = words
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(i, w)| climate_mode_from_word(w).map(|m| (i, m)))
        {
            if mode != "auto" || has_climate_noun {
                let rem: Vec<&str> = words
                    .iter()
                    .enumerate()
                    .skip(1)
                    .filter(|(i, w)| {
                        *i != m_idx
                            && !matches!(**w, "режим" | "режима")
                            && !(**w == "на" && *i + 1 == m_idx)
                    })
                    .map(|(_, w)| *w)
                    .collect();
                let (mut target, room, _) = split_scope(clean_device_prefix(&rem.join(" ")));
                target = target
                    .trim_start_matches("на ")
                    .trim_start_matches("в ")
                    .trim_start_matches("во ")
                    .trim()
                    .to_string();
                if target.is_empty() {
                    target = "кондиционер".into();
                }
                return Some(HomeIntent::ClimateMode { mode, target, room });
            }
        }
    }

    // 4c. Fan speed
    if ["вентилятор", "обдув"].iter().any(|k| bare.contains(k)) {
        let mut pct = None;
        for i in 0..words.len() {
            if let Some(n) = parse_ru_number(&words[i..]).filter(|n| (0..=100).contains(n)) {
                pct = Some(n as u8);
                break;
            }
        }
        let delta = if pct.is_some() {
            None
        } else if ["быстрее", "сильнее", "мощнее"].iter().any(|w| bare.contains(w))
            || words.first().is_some_and(|w| matches!(*w, "прибавь" | "увеличь"))
        {
            Some(25)
        } else if ["тише", "слабее", "медленнее"].iter().any(|w| bare.contains(w))
            || words.first().is_some_and(|w| matches!(*w, "убавь" | "уменьши"))
        {
            Some(-25)
        } else {
            None
        };
        if pct.is_some() || delta.is_some() {
            let cleaned: Vec<&str> = words
                .iter()
                .copied()
                .filter(|w| {
                    !matches!(
                        *w,
                        "сделай" | "поставь" | "установи" | "включи" | "прибавь" | "увеличь" | "убавь" | "уменьши"
                            | "скорость" | "вентилятор" | "вентилятора" | "вентиляторе" | "вентилятору" | "обдув" | "обдува"
                            | "быстрее" | "сильнее" | "мощнее" | "тише" | "слабее" | "медленнее"
                            | "процент" | "процента" | "процентов" | "до"
                    ) && parse_ru_number(&[*w]).is_none()
                })
                .collect();
            let raw = cleaned.join(" ");
            let raw = raw.trim().strip_suffix(" на").unwrap_or(raw.trim());
            let raw = if matches!(raw, "на" | "в" | "во" | "до") { "" } else { raw };
            let (mut target, room, _) = split_scope(clean_device_prefix(raw));
            if target.is_empty() || matches!(target.as_str(), "на" | "в" | "во" | "до") {
                target = "вентилятор".into();
            }
            return Some(HomeIntent::FanSpeed { pct, delta, target, room });
        }
    }

    // 5. Brightness
    let has_bright = bare.contains("ярк") || bare.contains("ярч") || bare.contains("тускл") || bare.contains("приглуш") || bare.contains("темнее");
    let has_pct_kw = bare.contains("процент") || bare.contains("половину") || bare.contains("максимум") || bare.contains("минимум") || text.contains('%');
    if has_bright || (has_pct_kw && ["сделай ", "поставь ", "установи ", "включи "].iter().any(|p| bare.starts_with(p))) {
        let mut pct = None;
        for i in 0..words.len() {
            if let Some(n) = parse_ru_number(&words[i..]).filter(|n| (0..=100).contains(n)) {
                pct = Some(n as u8);
                break;
            }
        }
        let delta = if pct.is_some() {
            None
        } else if bare.contains("ярче") || bare.contains("поярче") || bare.starts_with("прибавь") || bare.starts_with("увеличь") {
            Some(25)
        } else if bare.contains("тусклее") || bare.contains("темнее") || bare.contains("приглуш") || bare.starts_with("убавь") || bare.starts_with("уменьши") {
            Some(-25)
        } else {
            None
        };
        if pct.is_some() || delta.is_some() {
            let cleaned: Vec<&str> = words
                .iter()
                .copied()
                .filter(|w| {
                    !matches!(
                        *w,
                        "сделай" | "поставь" | "установи" | "включи" | "прибавь" | "увеличь" | "убавь" | "уменьши"
                            | "приглуши" | "яркость" | "ярче" | "поярче" | "тусклее" | "темнее"
                            | "процент" | "процента" | "процентов" | "до"
                    ) && parse_ru_number(&[*w]).is_none()
                })
                .collect();
            let raw = cleaned.join(" ").trim_end_matches(" на").trim().to_string();
            let (mut target, room, everywhere) = split_scope(clean_device_prefix(&raw));
            if target.is_empty() {
                target = "свет".into();
            }
            return Some(HomeIntent::Brightness { pct, delta, target, room, everywhere });
        }
    }

    // 6. Color / White temp
    if ["сделай", "поставь", "включи", "переключи", "измени", "смени", "зажги"]
        .iter()
        .any(|v| words.first() == Some(v))
    {
        if let Some((c_idx, (hex, temp_k))) = words.iter().enumerate().skip(1).find_map(|(i, w)| color_from_stem(w).map(|c| (i, c))) {
            let tail_is_color_noun = c_idx == words.len() - 1 || matches!(words.get(c_idx + 1), Some(&"цвет" | &"цвета" | &"свет"));
            let has_room_after = words.get(c_idx + 1).is_some_and(|w| matches!(*w, "в" | "во" | "на"));
            let lead_adj_light = words.get(c_idx + 1).is_some_and(|w| LIGHT_GENERIC.contains(w) || w.starts_with("подсвет"));
            if tail_is_color_noun || has_room_after || lead_adj_light {
                let mut rem = Vec::new();
                for (i, w) in words.iter().enumerate().skip(1) {
                    if i == c_idx || matches!(*w, "цвет" | "цвета") {
                        continue;
                    }
                    if *w == "на" && i + 1 == c_idx {
                        continue;
                    }
                    rem.push(*w);
                }
                let (mut target, room, everywhere) = split_scope(clean_device_prefix(&rem.join(" ")));
                if target.is_empty() {
                    target = "свет".into();
                }
                return Some(HomeIntent::Color { hex, temp_k, target, room, everywhere });
            }
        }
    }

    // 7. Cover open/close/stop
    let cover_verb = match *words.first()? {
        "открой" | "открыть" | "подними" | "поднять" => Some(CoverAction::Open),
        "закрой" | "закрыть" | "опусти" | "опустить" | "задвинь" => Some(CoverAction::Close),
        "останови" | "остановить" if is_cover_word(&bare) => Some(CoverAction::Stop),
        _ => None,
    };
    if let Some(action) = cover_verb {
        if is_cover_word(&bare) {
            let rest = words[1..].join(" ");
            let (target, room, everywhere) = split_scope(clean_device_prefix(&rest));
            let target = if target.is_empty() { "шторы".into() } else { target };
            return Some(HomeIntent::Cover { action, target, room, everywhere });
        }
    }

    // 8. Power on/off
    let on = match *words.first()? {
        "включи" | "включить" | "вкл" | "зажги" | "зажечь" | "вруби" | "запусти" => true,
        "выключи" | "выключить" | "выкл" | "погаси" | "потуши" | "отключи" | "выруби" | "останови" => false,
        _ => return None,
    };
    let rest = words[1..].join(" ");
    let (target, room, everywhere) = split_scope(clean_device_prefix(&rest));
    if target.is_empty() {
        return None;
    }
    Some(HomeIntent::Power { on, target, room, everywhere })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_power_rooms_and_everywhere() {
        assert_eq!(
            parse_intent("Джарвис, выключи свет на кухне please").is_some(),
            true
        );
        assert_eq!(
            parse_intent("Джарвис, выключи свет на кухне"),
            Some(HomeIntent::Power {
                on: false,
                target: "свет".into(),
                room: Some("кухне".into()),
                everywhere: false,
            })
        );
        assert_eq!(
            parse_intent("включи весь свет в доме"),
            Some(HomeIntent::Power {
                on: true,
                target: "свет".into(),
                room: None,
                everywhere: true,
            })
        );
    }

    #[test]
    fn parses_brightness_color_covers_climate_vacuum_and_scenes() {
        assert_eq!(
            parse_intent("поставь яркость люстры на 50%"),
            Some(HomeIntent::Brightness {
                pct: Some(50),
                delta: None,
                target: "люстры".into(),
                room: None,
                everywhere: false,
            })
        );
        assert_eq!(
            parse_intent("сделай свет на кухне ярче"),
            Some(HomeIntent::Brightness {
                pct: None,
                delta: Some(25),
                target: "свет".into(),
                room: Some("кухне".into()),
                everywhere: false,
            })
        );
        assert_eq!(
            parse_intent("сделай ленту в спальне красной"),
            Some(HomeIntent::Color {
                hex: Some("#FF0000"),
                temp_k: None,
                target: "ленту".into(),
                room: Some("спальне".into()),
                everywhere: false,
            })
        );
        assert_eq!(
            parse_intent("включи синий свет"),
            Some(HomeIntent::Color {
                hex: Some("#0030FF"),
                temp_k: None,
                target: "свет".into(),
                room: None,
                everywhere: false,
            })
        );
        assert_eq!(
            parse_intent("закрой шторы в спальне"),
            Some(HomeIntent::Cover {
                action: CoverAction::Close,
                target: "шторы".into(),
                room: Some("спальне".into()),
                everywhere: false,
            })
        );
        assert_eq!(
            parse_intent("поставь кондиционер на 22 градуса"),
            Some(HomeIntent::ClimateTemp {
                temp_c: 22,
                target: "кондиционер".into(),
                room: None,
            })
        );
        assert_eq!(
            parse_intent("запусти сценарий я дома"),
            Some(HomeIntent::Scene { name: "я дома".into() })
        );
        assert_eq!(
            parse_intent("убери на кухне"),
            Some(HomeIntent::Vacuum {
                action: VacuumAction::CleanRoom,
                room: Some("кухне".into()),
            })
        );
    }

    #[test]
    fn parses_climate_mode_fan_lock_and_extended_status() {
        assert_eq!(
            parse_intent("переключи кондиционер на охлаждение"),
            Some(HomeIntent::ClimateMode {
                mode: "cool",
                target: "кондиционер".into(),
                room: None,
            })
        );
        assert_eq!(
            parse_intent("включи обогрев на кондиционере в зале"),
            Some(HomeIntent::ClimateMode {
                mode: "heat",
                target: "кондиционере".into(),
                room: Some("зале".into()),
            })
        );
        assert_eq!(
            parse_intent("поставь скорость вентилятора на 60%"),
            Some(HomeIntent::FanSpeed {
                pct: Some(60),
                delta: None,
                target: "вентилятор".into(),
                room: None,
            })
        );
        assert_eq!(
            parse_intent("сделай вентилятор быстрее"),
            Some(HomeIntent::FanSpeed {
                pct: None,
                delta: Some(25),
                target: "вентилятор".into(),
                room: None,
            })
        );
        assert_eq!(
            parse_intent("включи вентилятор"),
            Some(HomeIntent::Power {
                on: true,
                target: "вентилятор".into(),
                room: None,
                everywhere: false,
            })
        );
        assert_eq!(
            parse_intent("заблокируй замок в коридоре"),
            Some(HomeIntent::Lock {
                lock: true,
                target: "замок".into(),
                room: Some("коридоре".into()),
            })
        );
        assert_eq!(
            parse_intent("какая влажность в зале"),
            Some(HomeIntent::Status {
                target: "влажность".into(),
                room: Some("зале".into()),
            })
        );
        assert_eq!(
            parse_intent("открыта ли дверь"),
            Some(HomeIntent::Status {
                target: "дверь".into(),
                room: None,
            })
        );
        assert_eq!(
            parse_intent("какая температура"),
            Some(HomeIntent::Status {
                target: "температура".into(),
                room: None,
            })
        );
    }

    #[test]
    fn rejects_questions_media_timers_and_deferred_commands() {
        for q in [
            "Расскажи как включить свет",
            "включи музыку",
            "поставь таймер на 5 минут",
            "включи блютуз",
            "выключи свет через 5 минут",
            "выключи весь свет кроме кухни",
            "поставь будильник на 7 утра",
        ] {
            assert!(parse_intent(q).is_none(), "must ignore: {q}");
        }
    }
}
