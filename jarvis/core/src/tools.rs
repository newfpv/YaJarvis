//! Инструменты для модели: умный дом (Яндекс, Home Assistant, Xiaomi, Smart Life — всё живёт в плагине
//! «Умный дом»), команды Алисе, инструменты плагинов. Простые команды колонка делает без модели (fastcmd).

use crate::{fastcmd, plugins::Host, settings::Store};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::{
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

static DEFS: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("tooldefs.json")).unwrap());

fn def(name: &str) -> Value {
    DEFS.get(name).cloned().unwrap_or(Value::Null)
}

const MAX_DISPLAY: &str = "max-display-preview";

fn max_controls(host: &Host) -> bool {
    crate::music::max_playback_policy(host)
        && host.running_ids().iter().any(|id| id == MAX_DISPLAY)
}

type LightingSettings = serde_json::Map<String, Value>;

const RING_TARGETS: &[&str] = &["музыкальное кольцо", "кольцо под музыку", "подсветку кольца", "подсветку под музыку", "кольцо", "подсветку"];

fn lighting_target<'a>(command: &'a str, targets: &[&str]) -> Option<&'a str> {
    let value = targets.iter().find_map(|target| command.strip_prefix(target)?.strip_prefix(' '))?;
    Some(value.strip_prefix("на ").or_else(|| value.strip_prefix("в ")).or_else(|| value.strip_prefix("до ")).unwrap_or(value))
}

fn lighting_color(value: &str) -> Option<&'static str> {
    let value = value.strip_suffix(" цвет").unwrap_or(value);
    match value {
        "переливание" | "радуга" | "радугу" | "радугой" | "радужный" | "радужную" => Some("Переливание"),
        "голубой" | "голубую" | "голубым" | "синий" | "синюю" | "синим" => Some("Голубой"),
        "фиолетовый" | "фиолетовую" | "фиолетовым" => Some("Фиолетовый"),
        "розовый" | "розовую" | "розовым" => Some("Розовый"),
        "красный" | "красную" | "красным" => Some("Красный"),
        "янтарный" | "янтарную" | "янтарным" | "оранжевый" | "оранжевую" | "оранжевым" => Some("Янтарный"),
        "зеленый" | "зеленую" | "зеленым" => Some("Зелёный"),
        "белый" | "белую" | "белым" => Some("Белый"),
        _ => None,
    }
}

fn lighting_pattern(value: &str) -> Option<&'static str> {
    match value.trim_start_matches("режим ") {
        "пульсация" | "пульсацию" | "пульсацией" => Some("Пульсация"),
        "комета" | "комету" | "кометой" => Some("Комета"),
        "две волны" | "двумя волнами" => Some("Две волны"),
        "фоновый свет" | "фоновым светом" => Some("Фоновый свет"),
        _ => None,
    }
}

fn lighting_level(value: &str) -> Option<u8> {
    let value = [" процентов", " процента", " процент"].iter()
        .find_map(|suffix| value.strip_suffix(suffix)).unwrap_or(value);
    let level = match value {
        "максимум" | "полную" | "сто" => 100,
        "минимум" => 10,
        _ => value.parse().ok().or_else(|| {
            let (tens, units) = value.split_once(' ').unwrap_or((value, ""));
            let tens = ["", "десять", "двадцать", "тридцать", "сорок", "пятьдесят", "шестьдесят", "семьдесят", "восемьдесят", "девяносто"]
                .iter().position(|word| *word == tens)? as u8;
            let units = ["", "один", "два", "три", "четыре", "пять", "шесть", "семь", "восемь", "девять"]
                .iter().position(|word| *word == units)? as u8;
            (tens >= 2 || units == 0).then_some(tens * 10 + units)
        })?,
    };
    (10..=100).contains(&level).then_some(level)
}

fn parse_max_lighting(text: &str) -> Option<LightingSettings> {
    if text.trim_end().ends_with('?') {
        return None;
    }
    let command = fastcmd::strip_lead(&fastcmd::norm_text(text));
    let command = command.strip_prefix("пожалуйста ").unwrap_or(&command);
    let command = command.strip_suffix(" пожалуйста").unwrap_or(command);
    let (verb, target) = command.split_once(' ')?;
    let enable = match verb {
        "включи" | "включите" => Some(true),
        "выключи" | "отключи" | "выключите" | "отключите" => Some(false),
        _ => None,
    };
    if let Some(enable) = enable {
        let key = match target {
            "стробоскоп" | "стробоскопы" | "стробоскоп на кольце" | "стробоскопы на кольце"
            | "белые вспышки" | "белые вспышки на кольце" | "белые вспышки под музыку" => "music_flash",
            "лицо" | "лицо на табло" | "лицо джарвиса" | "лицо на экране" => "screen",
            "кольцо диалога" | "кольцо разговора" | "подсветку диалога" => "ring",
            "кольцо под музыку" | "музыкальное кольцо" | "подсветку под музыку" => "music_ring",
            "танец лица" | "танец лица под музыку" | "танец лица при вызове" => "music_dance",
            _ => "",
        };
        if !key.is_empty() {
            let mut changes = LightingSettings::from_iter([(key.into(), Value::Bool(enable))]);
            if enable && key == "music_flash" {
                changes.insert("music_ring".into(), Value::Bool(true));
            }
            return Some(changes);
        }
        if !enable {
            return None;
        }
    } else if !matches!(verb, "поменяй" | "измени" | "смени" | "переключи" | "поставь" | "установи" | "выставь" | "сделай") {
        return None;
    }
    let (key, value) = if let Some(value) = lighting_target(target, &["яркость кольца под музыку", "яркость музыкального кольца", "яркость кольца", "яркость подсветки"]) {
        ("music_brightness", Value::from(lighting_level(value)?))
    } else if let Some(value) = lighting_target(target, &["яркость анимации", "яркость экрана", "яркость табло", "яркость лица"]) {
        ("brightness", Value::from(lighting_level(value)?))
    } else if let Some(value) = lighting_target(target, &["лицо джарвиса", "лицо на табло", "лицо", "скин"]) {
        let value = match value {
            "классика" | "классику" | "классическое" => "classic",
            "мочи" | "моти" => "mochi",
            "бубу" => "bubu",
            "нико" => "niko",
            "луми" => "lumi",
            "нова" | "нову" => "nova",
            "орбит" => "orbit",
            "ретро" => "retro",
            "аура" | "ауру" => "aura",
            value => value,
        };
        ("skin", lighting_option("skin", value)?)
    } else if let Some(value) = lighting_target(target, &["цвет музыкального кольца", "цвет кольца", "цвет подсветки"]) {
        ("music_color", Value::from(lighting_color(value)?))
    } else if let Some(value) = lighting_target(target, &["режим музыкального кольца", "режим кольца", "режим подсветки", "рисунок кольца"]) {
        ("music_pattern", Value::from(lighting_pattern(value)?))
    } else if let Some(value) = target.strip_prefix("режим ") {
        ("music_pattern", Value::from(lighting_pattern(value)?))
    } else {
        let value = lighting_target(target, RING_TARGETS)
            .or_else(|| target.strip_suffix(" подсветку"))?;
        match lighting_color(value) {
            Some(color) => ("music_color", Value::from(color)),
            None => ("music_pattern", Value::from(lighting_pattern(value)?)),
        }
    };
    Some(LightingSettings::from_iter([(key.into(), value)]))
}

pub(crate) fn max_lighting_command(host: &Host, text: &str) -> Option<String> {
    let mut changes = parse_max_lighting(text)?;
    if !max_controls(host) {
        return None;
    }
    let started = std::time::Instant::now();
    let current = host.settings(MAX_DISPLAY);
    if changes.keys().any(|key| !current.contains_key(key)) {
        return Some("Обнови модуль индикации Макса.".into());
    }
    changes.retain(|key, value| current.get(key) != Some(value));
    if !changes.is_empty() && let Err(error) = host.set_settings(MAX_DISPLAY, &changes) {
        return Some(format!("Не удалось изменить индикацию. {error}"));
    }
    log::info!("Макс: подсветка применена локально за {} мс", started.elapsed().as_millis());
    Some("Готово.".into())
}

fn lighting_option(key: &str, value: &str) -> Option<Value> {
    let manifest = DISPLAY_SETTINGS["settings"].as_array()?;
    let options = manifest.iter().find(|field| field["key"] == key)?["options"].as_array()?;
    options.iter().find(|option| option.as_str().is_some_and(|s| fastcmd::norm_text(s) == fastcmd::norm_text(value))).cloned()
}

fn lighting_changes(args: &Value) -> Option<serde_json::Map<String, Value>> {
    let mut changes = serde_json::Map::new();
    for item in args.get("changes")?.as_array()? {
        let key = item.get("key")?.as_str()?;
        let raw = item.get("value")?.as_str()?.trim();
        let value = match key {
            "music_ring" | "music_flash" | "music_dance" | "screen" | "ring" =>
                Value::Bool(raw.parse().ok()?),
            "music_brightness" | "brightness" => {
                let level = raw.parse::<u8>().ok()?;
                if !(10..=100).contains(&level) { return None; }
                Value::from(level)
            }
            "music_color" | "music_pattern" | "skin" => lighting_option(key, raw)?,
            _ => return None,
        };
        if changes.insert(key.to_owned(), value).is_some() { return None; }
    }
    Some(changes)
}

static DISPLAY_SETTINGS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../station/max-android/display.json")).unwrap()
});

fn max_lighting(host: &Host, args: &Value) -> String {
    if !max_controls(host) {
        return "Индикация Макса недоступна.".into();
    }
    let Some(change) = lighting_changes(args) else { return "Уточни настройки подсветки.".into() };
    let current = host.settings(MAX_DISPLAY);
    if change.keys().any(|key| !current.contains_key(key)) {
        return "Обнови модуль индикации Макса.".into();
    }
    if !change.is_empty() && let Err(error) = host.set_settings(MAX_DISPLAY, &change) {
        return format!("Не удалось изменить индикацию. {error}");
    }
    let mut settings = host.settings(MAX_DISPLAY);
    settings.retain(|key, _| DISPLAY_SETTINGS["settings"].as_array().unwrap().iter().any(|s| s["key"] == key.as_str()));
    Value::Object(settings).to_string()
}

#[test]
fn lighting_edits_are_partial_and_validated_as_a_group() {
    let mut args = json!({"changes":[{"key":"music_color","value":"фиолетовый"},{"key":"music_brightness","value":"45"}]});
    assert_eq!(Value::Object(lighting_changes(&args).unwrap()), json!({"music_color":"Фиолетовый","music_brightness":45}));
    args["changes"][1]["value"] = json!("120");
    assert!(lighting_changes(&args).is_none());
}

#[test]
fn explicit_max_lighting_commands_are_local() {
    for (text, expected) in [
        ("Алиса, поменяй цвет кольца на оранжевый", json!({"music_color":"Янтарный"})),
        ("Сделай фиолетовую подсветку", json!({"music_color":"Фиолетовый"})),
        ("Переключи кольцо на две волны", json!({"music_pattern":"Две волны"})),
        ("Включи режим комета", json!({"music_pattern":"Комета"})),
        ("Выставь яркость кольца под музыку на 45%", json!({"music_brightness":45})),
        ("Установи яркость лица на 35 процентов", json!({"brightness":35})),
        ("Сделай яркость кольца сорок пять процентов", json!({"music_brightness":45})),
        ("Смени лицо Джарвиса на Нову", json!({"skin":"nova"})),
        ("Отключи лицо на экране", json!({"screen":false})),
        ("Выключи кольцо диалога", json!({"ring":false})),
        ("Включи кольцо под музыку", json!({"music_ring":true})),
        ("Отключи танец лица", json!({"music_dance":false})),
        ("Включи стробоскоп на кольце", json!({"music_flash":true,"music_ring":true})),
    ] {
        assert_eq!(parse_max_lighting(text).map(Value::Object), Some(expected), "{text}");
    }
    for text in [
        "Включи музыку",
        "Включи фиолетовую лампу",
        "Сделай что-нибудь с радужной подсветкой на свой вкус",
        "Поменяй цвет кольца на белый и поставь музыку",
        "Установи яркость кольца на 101%",
        "Включи стробоскоп?",
    ] {
        assert_eq!(parse_max_lighting(text), None, "{text}");
    }
}

pub type MusicPlayFn = Arc<dyn Fn(String, Option<String>) -> crate::plugins::BoxFut<String> + Send + Sync>;
pub type MusicFn = Arc<dyn Fn(String) -> crate::plugins::BoxFut<String> + Send + Sync>;
pub type MusicFastFn=Arc<dyn Fn(String)->crate::plugins::BoxFut<Option<String>>+Send+Sync>;

#[derive(Clone)]
pub struct ActiveWake {
    pub wake_id: String,
    pub clip: Vec<i16>,
    pub prob: f32,
}

pub type StopIntentVerifier = Arc<dyn Fn(String) -> crate::plugins::BoxFut<Result<bool, String>> + Send + Sync>;

#[derive(Clone)]
pub struct VoiceSessionContext {
    pub close_after_reply: Arc<dyn Fn() + Send + Sync>,
    pub stop_session: Arc<dyn Fn() + Send + Sync>,
    pub stop_requested: Arc<std::sync::atomic::AtomicBool>,
    pub user_turn: Arc<dyn Fn() -> crate::session::UserTurnSnapshot + Send + Sync>,
    pub verify_stop_intent: Option<StopIntentVerifier>,
    pub wake: Option<ActiveWake>,
}

pub struct VoiceSessionGuard {
    slot: Arc<Mutex<Option<VoiceSessionContext>>>,
    denied: Arc<Mutex<Option<(i64, String)>>>,
}

impl Drop for VoiceSessionGuard {
    fn drop(&mut self) {
        *self.slot.lock().unwrap() = None;
        *self.denied.lock().unwrap() = None;
    }
}

pub struct Tools {
    pub host: Arc<Host>,
    pub store: Store,
    /// Включить музыку через плагин (None — нельзя).
    pub music: Option<MusicPlayFn>,
    /// Управлять тем, что играет в плеере.
    pub music_ctl: Option<MusicFn>,
    pub music_fast:Option<MusicFastFn>,
    /// Добавить в очередь музыкального плагина.
    pub music_queue: Option<MusicPlayFn>,
    /// Отменить незавершённый запуск музыки (например, по тайм-ауту инструмента).
    pub music_cancel: Option<Arc<dyn Fn() -> crate::plugins::BoxFut<()> + Send + Sync>>,
    /// Вызывается после переключения профиля голосом (например, для обновления подсветки).
    pub on_profile_switch: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Общая память: «вспомни», «забудь/запомни».
    pub memory: Option<Arc<crate::memory::Memory>>,
    /// Локальные таймеры, будильники и напоминания.
    pub timers: Option<Arc<crate::timers::Timers>>,
    /// Поставить текущую играющую песню стандартной мелодией будильника.
    pub set_default_alarm_music: Option<Arc<dyn Fn() -> crate::plugins::BoxFut<String> + Send + Sync>>,
    session_ctx: Arc<Mutex<Option<VoiceSessionContext>>>,
    last_stop_denied: Arc<Mutex<Option<(i64, String)>>>,
}

const DAYS: [&str; 7] = ["воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота"];

fn room_line(room: &str) -> String {
    format!(
        "\nКолонка стоит в комнате «{room}». Если хозяин не назвал комнату («выключи свет», «включи кондиционер») — \
имеется в виду эта комната; «весь свет» — все лампы и выключатели света во всём доме."
    )
}

fn as_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn clean_profile_query(query: &str) -> String {
    let norm = fastcmd::norm_text(query);
    let cleaned = norm
        .split_whitespace()
        .filter(|w| {
            !matches!(
                *w,
                "профиль"
                    | "профиля"
                    | "профилю"
                    | "профиле"
                    | "режим"
                    | "режима"
                    | "режиме"
                    | "ассистент"
                    | "ассистента"
                    | "ассистенту"
                    | "на"
                    | "в"
                    | "для"
                    | "пожалуйста"
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() { norm } else { cleaned }
}

fn shared_stem_match(a: &str, b: &str) -> bool {
    let wa: Vec<&str> = a.split_whitespace().collect();
    let wb: Vec<&str> = b.split_whitespace().collect();
    if wa.is_empty() || wb.is_empty() {
        return false;
    }
    wa.iter().all(|pa| {
        let ca: Vec<char> = pa.chars().collect();
        wb.iter().any(|pb| {
            let cb: Vec<char> = pb.chars().collect();
            if ca == cb {
                return true;
            }
            let common = ca.iter().zip(&cb).take_while(|(x, y)| x == y).count();
            common >= 4 && common + 3 >= ca.len().max(cb.len())
        })
    })
}

fn match_profile<'a>(
    profiles: &'a [crate::settings::Profile],
    query: &str,
) -> Result<&'a crate::settings::Profile, String> {
    let q_trim = query.trim();
    if q_trim.is_empty() {
        return Err("Скажи, на какой профиль переключить.".into());
    }
    if let Some(p) = profiles.iter().find(|p| p.id.eq_ignore_ascii_case(q_trim)) {
        return Ok(p);
    }
    let clean_q = clean_profile_query(q_trim);
    if let Some(p) = profiles.iter().find(|p| fastcmd::norm_text(&p.name) == clean_q) {
        return Ok(p);
    }
    let partial: Vec<&crate::settings::Profile> = profiles
        .iter()
        .filter(|p| {
            let pn = fastcmd::norm_text(&p.name);
            !pn.is_empty()
                && (pn.contains(&clean_q)
                    || clean_q.contains(&pn)
                    || shared_stem_match(&clean_q, &pn))
        })
        .collect();
    match partial.as_slice() {
        [only] => Ok(*only),
        [] => {
            let names = profiles
                .iter()
                .map(|p| format!("«{}»", p.name))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!("Профиль «{q_trim}» не найден. Доступны: {names}."))
        }
        many => {
            let names = many
                .iter()
                .map(|p| format!("«{}»", p.name))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!("Подойдут несколько профилей: {names}. Уточни название."))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FastHomeReply {
    pub route: &'static str,
    pub answer: String,
    pub ok: bool,
    pub silent: bool,
}

fn fast_answer_is_error(answer: &str) -> bool {
    answer.starts_with("Не ")
        || answer.starts_with("Ошибка")
        || answer.starts_with("Команда не")
        || answer.starts_with("Устройство ")
        || answer.starts_with("Такое ")
        || answer.starts_with("Сценарий ")
        || answer.starts_with("Часть ")
        || answer.starts_with("Xiaomi не")
}

pub(crate) fn parse_fast_reply(route: &'static str, v: &Value) -> Option<FastHomeReply> {
    if !v.get("handled").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let answer = as_str(&v["answer"]);
    let ok = v
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| !fast_answer_is_error(&answer));
    let silent = v
        .get("silent")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| ok && answer == "Готово.");
    Some(FastHomeReply {
        route,
        answer,
        ok,
        silent,
    })
}

pub(crate) fn split_compound_home(text: &str) -> Option<(&str, &str)> {
    const VERBS: &[&str] = &[
        "включи",
        "выключи",
        "погаси",
        "отключи",
        "зажги",
        "запусти",
        "останови",
        "сделай",
        "поставь",
        "убавь",
        "прибавь",
        "увеличь",
        "уменьши",
        "открой",
        "закрой",
        "отправь",
        "верни",
        "переключи",
        "измени",
        "смени",
    ];
    let mut split_at = None;
    for (i, ch) in text.char_indices() {
        if ch == ' ' {
            let rest = &text[i + 1..];
            if let Some(next) = rest.chars().next()
                && (next == 'и' || next == 'И')
                && rest[next.len_utf8()..].starts_with(' ')
            {
                if split_at.is_some() {
                    return None;
                }
                split_at = Some((i, 1 + next.len_utf8() + 1));
            }
        }
    }
    let (pos, sep_len) = split_at?;
    let a = text[..pos].trim();
    let b = text[pos + sep_len..].trim();
    if a.split_whitespace().count() < 2 || b.split_whitespace().count() < 2 {
        return None;
    }
    let norm_a = fastcmd::strip_lead(&fastcmd::norm_text(a));
    let norm_b = fastcmd::norm_text(b);
    let first_a = norm_a.split_whitespace().next()?;
    let first_b = norm_b.split_whitespace().next()?;
    (VERBS.contains(&first_a) && VERBS.contains(&first_b)).then_some((a, b))
}

pub(crate) fn combine_fast_replies(r1: FastHomeReply, r2: FastHomeReply) -> FastHomeReply {
    let route = if r1.route == r2.route { r1.route } else { "Умный дом" };
    let ok = r1.ok && r2.ok;
    let silent = ok && r1.silent && r2.silent;
    let a1 = r1.answer.trim();
    let a2 = r2.answer.trim();
    let answer = if a1.is_empty() {
        a2.to_string()
    } else if a2.is_empty() || a1 == a2 {
        a1.to_string()
    } else {
        format!("{a1} {a2}")
    };
    FastHomeReply {
        route,
        answer,
        ok,
        silent,
    }
}

impl Tools {
    pub fn new(host: Arc<Host>, store: Store) -> Tools {
        Tools {
            host,
            store,
            music: None,
            music_ctl: None,
            music_fast: None,
            music_queue: None,
            music_cancel: None,
            on_profile_switch: None,
            memory: None,
            timers: None,
            set_default_alarm_music: None,
            session_ctx: Arc::default(),
            last_stop_denied: Arc::default(),
        }
    }

    pub fn enter_voice_session(&self, ctx: VoiceSessionContext) -> VoiceSessionGuard {
        *self.last_stop_denied.lock().unwrap() = None;
        *self.session_ctx.lock().unwrap() = Some(ctx);
        VoiceSessionGuard {
            slot: self.session_ctx.clone(),
            denied: self.last_stop_denied.clone(),
        }
    }

    pub fn has_voice_session(&self) -> bool {
        self.session_ctx.lock().unwrap().is_some()
    }

    pub fn is_stop_requested(&self) -> bool {
        self.session_ctx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|ctx| ctx.stop_requested.load(std::sync::atomic::Ordering::SeqCst))
    }

    fn request_close_after_reply(&self) {
        let cb = self
            .session_ctx
            .lock()
            .unwrap()
            .as_ref()
            .map(|ctx| ctx.close_after_reply.clone());
        if let Some(cb) = cb {
            cb();
        }
    }

    pub fn switch_profile(&self, query: &str) -> Result<String, String> {
        let (target_id, target_name, already_active) = self.store.with(|s| {
            if s.profiles.len() <= 1 {
                return Err(String::from("На колонке настроен только один профиль."));
            }
            let target = match_profile(&s.profiles, query)?;
            Ok((target.id.clone(), target.name.clone(), s.active == target.id))
        })?;
        if already_active {
            return Ok(format!("Профиль «{target_name}» уже активен."));
        }
        self.store
            .update(|s| -> std::io::Result<()> {
                if s.profiles.iter().any(|p| p.id == target_id) {
                    s.active = target_id.clone();
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        if let Some(cb) = &self.on_profile_switch {
            cb();
        }
        self.request_close_after_reply();
        log::info!("профиль переключён голосом: «{target_name}» ({target_id})");
        Ok(format!("Переключил на профиль «{target_name}»."))
    }

    pub fn has_active_wake_review(&self) -> bool {
        self.store.train_voice_review()
            && self.host.provider("training").is_ok()
            && self
                .session_ctx
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|ctx| ctx.wake.is_some())
    }
    pub async fn cancel_loading_music(&self) {
        if let Some(cancel) = &self.music_cancel {
            cancel().await;
        }
    }
    /// Каталог из контекста определяет доступность инструментов уже в первой реплике.
    pub async fn prepare(&self)->(String,Vec<Value>) {
        self.prepare_except(None).await
    }

    pub async fn prepare_except(&self, skip_plugin: Option<&str>) -> (String, Vec<Value>) {
        let context = self.context().await;
        let definitions = self.definitions_except(skip_plugin).await;
        (context, definitions)
    }

    /// Запрос к плагину, который даёт возможность cap.
    pub async fn service(&self, cap: &str, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let n = self.host.provider(cap)?;
        n.request(method, params, timeout).await
    }

    /// Галочка «через что управлять домом» и плагин на месте.
    pub fn use_ch(&self, ch: &str) -> bool {
        if ch == "yandex" && self.host.provider("yandexhome").is_err() {
            return false;
        }
        self.store.with(|s| s.use_home(ch))
    }

    fn ready(&self, ch: &str) -> bool {
        let cap = match ch {
            "homeassistant" | "xiaomi" | "smartlife" => ch,
            _ => return false,
        };
        self.store.with(|s| s.home_connected(ch)) && self.host.provider(cap).is_ok()
    }

    fn room(&self) -> String {
        self.store.with(|s| s.speaker_room.trim().to_string())
    }

    async fn yandex(&self, op: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        let (token, alice) = (self.store.with(|s| s.yandex_token.clone()), self.use_ch("alice"));
        self.service("yandexhome", "yandexhome", json!({"op": op, "args": args, "token": token, "room": self.room(), "alice": alice}), timeout).await
    }

    async fn vendor(&self, ch: &str, op: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        let mut p = json!({"op": op, "args": args, "room": self.room()});
        if ch == "homeassistant" {
            p["config"] = self.store.with(|s| s.home_assistant.clone());
        }
        self.service(ch, ch, p, timeout).await
    }

    fn has_token(&self) -> bool {
        self.store.with(|s| !s.yandex_token.is_empty())
    }

    async fn has_catalog(&self) -> bool {
        self.yandex("has-catalog", Value::Null, Duration::from_secs(1)).await.ok().and_then(|v| v.as_bool()).unwrap_or(false)
    }

    pub async fn prewarm(&self) {
        if self.has_token() && self.use_ch("yandex") {
            let _ = self.yandex("prewarm", Value::Null, Duration::from_secs(6)).await;
        }
    }

    /// Быстрая команда Яндекс Умного дома без модели.
    pub async fn fast(&self, text: &str) -> Option<FastHomeReply> {
        if !self.has_token() || !self.use_ch("yandex") {
            return None;
        }
        let v = self.yandex("fast", text.into(), Duration::from_secs(6)).await.ok()?;
        parse_fast_reply("Яндекс Умный дом", &v)
    }

    /// Smart Life без модели.
    pub async fn smartlife_fast(&self, text: &str) -> Option<FastHomeReply> {
        if !self.ready("smartlife") || !self.use_ch("smartlife") {
            return None;
        }
        match self.vendor("smartlife", "fast", text.into(), Duration::from_secs(6)).await {
            Err(e) => Some(FastHomeReply {
                route: "Smart Life",
                answer: e,
                ok: false,
                silent: false,
            }),
            Ok(v) => parse_fast_reply("Smart Life", &v),
        }
    }

    /// Home Assistant без модели.
    pub async fn ha_fast(&self, text: &str) -> Option<FastHomeReply> {
        if !self.ready("homeassistant") || !self.use_ch("homeassistant") {
            return None;
        }
        let v = self.vendor("homeassistant", "fast", text.into(), Duration::from_secs(6)).await.ok()?;
        parse_fast_reply("Home Assistant", &v)
    }

    /// Xiaomi Home без модели.
    pub async fn xiaomi_fast(&self, text: &str) -> Option<FastHomeReply> {
        if !self.ready("xiaomi") || !self.use_ch("xiaomi") {
            return None;
        }
        let v = self.vendor("xiaomi", "fast", text.into(), Duration::from_secs(6)).await.ok()?;
        parse_fast_reply("Xiaomi Home", &v)
    }

    async fn fast_local_single(&self, text: &str) -> Option<FastHomeReply> {
        if let Some(r) = self.ha_fast(text).await {
            return Some(r);
        }
        if let Some(r) = self.smartlife_fast(text).await {
            return Some(r);
        }
        if let Some(r) = self.xiaomi_fast(text).await {
            return Some(r);
        }
        None
    }

    /// Локальный быстрый путь умного дома без Яндекса/Алисы: HA -> Smart Life -> Xiaomi (+ безопасный split по «и»).
    pub async fn fast_local_smart_home(&self, text: &str) -> Option<FastHomeReply> {
        if let Some(r) = self.fast_local_single(text).await {
            return Some(r);
        }
        if let Some((a, b)) = split_compound_home(text)
            && let Some(r1) = self.fast_local_single(a).await
            && let Some(r2) = self.fast_local_single(b).await
        {
            return Some(combine_fast_replies(r1, r2));
        }
        None
    }

    async fn fast_smart_home_single(&self, text: &str) -> Option<FastHomeReply> {
        if let Some(r) = self.fast_local_single(text).await {
            return Some(r);
        }
        if let Some(r) = self.fast(text).await {
            return Some(r);
        }
        None
    }

    /// Последовательный локальный быстрый путь умного дома без LLM: HA -> Smart Life -> Xiaomi -> Яндекс.
    pub async fn fast_smart_home(&self, text: &str) -> Option<FastHomeReply> {
        if let Some(r) = self.fast_smart_home_single(text).await {
            return Some(r);
        }
        if let Some((a, b)) = split_compound_home(text)
            && let Some(r1) = self.fast_smart_home_single(a).await
            && let Some(r2) = self.fast_smart_home_single(b).await
        {
            return Some(combine_fast_replies(r1, r2));
        }
        None
    }

    pub async fn ha_alive(&self) -> bool {
        self.ready("homeassistant")
            && self.vendor("homeassistant", "alive", Value::Null, Duration::from_secs(2)).await.ok().and_then(|v| v.as_bool()).unwrap_or(false)
    }

    /// Сценарии HA с фразами-активаторами: [{entity_id, name, phrases}].
    pub async fn ha_phrases(&self, force: bool) -> Result<Value, String> {
        if !self.ready("homeassistant") {
            return Err("Home Assistant не подключён".into());
        }
        self.vendor("homeassistant", "phrases", json!(force), Duration::from_secs(20)).await
    }

    pub async fn ha_local_phrases(&self) -> Result<Value, String> {
        if !self.ready("homeassistant") { return Ok(json!([])); }
        self.vendor("homeassistant", "local_phrases", Value::Null, Duration::from_secs(4)).await
    }

    pub async fn ha_sounds(&self, target: &str) -> Result<Value, String> {
        self.vendor("homeassistant", "sounds", target.into(), Duration::from_secs(2)).await
    }

    /// Выполнить фразу-активатор: Home Assistant сам запустит сценарий с этим предложением.
    pub async fn ha_run_phrase(&self, phrase: &str) -> Result<(String, bool), String> {
        let v = self.vendor("homeassistant", "run_phrase", phrase.into(), Duration::from_secs(8)).await?;
        Ok((v["speech"].as_str().unwrap_or("").to_string(), v["feedback"] == true))
    }

    /// Пылесос в Home Assistant — быстрым путём, без модели.
    pub async fn ha_vacuum(&self, text: &str) -> Option<String> {
        if !self.ready("homeassistant") || !self.use_ch("homeassistant") {
            return None;
        }
        let intent = self.vendor("homeassistant", "intent", text.into(), Duration::from_secs(1)).await.ok().and_then(|v| v.as_bool()).unwrap_or(false);
        if !intent || !self.ha_alive().await {
            return None;
        }
        Some(match self.vendor("homeassistant", "command", text.into(), Duration::from_secs(20)).await {
            Ok(v) => as_str(&v),
            Err(e) => e,
        })
    }

    /// Короткая команда умного дома или фраза сценария — её можно отдать Алисе целиком.
    pub async fn home_command(&self, text: &str) -> Option<String> {
        if fastcmd::youtube_request(text) || fastcmd::clarification(text).is_some() {
            return None;
        }
        if self.direct_home_owns(text).await {
            return None;
        }
        if let Some(b) = fastcmd::home_command_local(text) {
            return Some(b);
        }
        let bare = fastcmd::strip_lead(&fastcmd::norm_text(text));
        if bare.is_empty() || bare.split_whitespace().count() > 9 || !self.has_token() {
            return None;
        }
        let m = self.yandex("scenario-match", bare.clone().into(), Duration::from_secs(6)).await.ok()?;
        (m.as_bool() == Some(true)).then_some(bare)
    }

    async fn direct_home_owns(&self, text: &str) -> bool {
        if self.ready("xiaomi") && self.use_ch("xiaomi") {
            if let Ok(Value::Array(devices)) =
                self.vendor("xiaomi", "devices", Value::Null, Duration::from_millis(600)).await
                && devices.iter().any(|d| device_matches_command(text, d))
            {
                return true;
            }
        }
        if self.use_ch("homeassistant") && self.ha_alive().await {
            if let Ok(Value::Array(entities)) =
                self.vendor("homeassistant", "catalog", json!(false), Duration::from_millis(600)).await
                && entities.iter().any(|d| device_matches_command(text, d))
            {
                return true;
            }
        }
        false
    }

    /// Текст для инструкций бэкенда: время, устройства с возможностями, сценарии с фразами.
    pub async fn context(&self) -> String {
        let now = self.store.with(|s| s.now());
        let mut b = format!("\n\nСейчас {}, {}.", now.strftime("%d.%m.%Y %H:%M"), DAYS[now.weekday().to_sunday_zero_offset() as usize]);
        // Independent providers must not add their cold-start delays together.
        // Definitions are still prepared after context, so their first catalog is ready.
        let ha=async{if self.use_ch("homeassistant") && self.ha_alive().await{as_str(&self.vendor("homeassistant","context",Value::Null,Duration::from_secs(4)).await.unwrap_or_default())}else{String::new()}};
        let vendor=|ch|async move{if self.use_ch(ch) && self.ready(ch){as_str(&self.vendor(ch,"context",Value::Null,Duration::from_secs(5)).await.unwrap_or_default())}else{String::new()}};
        let yandex=async{if self.use_ch("yandex"){self.yandex("context",Value::Null,Duration::from_secs(5)).await.map(|v|as_str(&v)).unwrap_or_default()}else{String::new()}};
        let (ha,xiaomi,smartlife,yandex)=tokio::join!(ha,vendor("xiaomi"),vendor("smartlife"),yandex);
        b+=&ha;b+=&xiaomi;b+=&smartlife;
        let profile_line = self.store.with(|s| {
            if s.profiles.len() > 1 {
                let list = s
                    .profiles
                    .iter()
                    .map(|p| {
                        if p.id == s.active {
                            format!("«{}» (id={}, активен)", p.name, p.id)
                        } else {
                            format!("«{}» (id={})", p.name, p.id)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("\nПрофили ассистента (переключение через switch_profile): {list}.")
            } else {
                String::new()
            }
        });
        if !self.use_ch("yandex") {
            let room = self.room();
            if !room.is_empty() {
                b += &room_line(&room);
            }
            b += &profile_line;
            return b;
        }
        b+=&yandex;
        b += &profile_line;
        b
    }

    pub async fn definitions(&self) -> Vec<Value> {
        self.definitions_except(None).await
    }

    pub async fn definitions_except(&self, skip_plugin: Option<&str>) -> Vec<Value> {
        let mut defs = vec![def("set_speaker_volume")];
        if max_controls(&self.host) {
            defs.push(def("max_lighting"));
        }
        let available=|ch|async move {self.ready(ch) && self.use_ch(ch) && self.vendor(ch,"devices",Value::Null,Duration::from_secs(5)).await.ok().and_then(|v|v.as_array().map(Vec::len)).unwrap_or(0)>0};
        let (ha,xiaomi,smartlife)=tokio::join!(async{self.use_ch("homeassistant") && self.ha_alive().await},available("xiaomi"),available("smartlife"));
        if ha {
            defs.push(def("home_assistant"));
        }
        for (available,name) in [(xiaomi,"xiaomi_home"),(smartlife,"smart_life")] {
            if available{defs.push(def(name));}
        }
        let music_providers = self.host.music_providers();
        let has_music = !music_providers.is_empty();
        let only_youtube = music_providers.len() == 1 && music_providers[0].id == "youtube";
        let standalone = self.store.with(|s| s.standalone_no_alice);
        let has_yandex_music = music_providers.iter().any(|p| p.id == "yandex-music");
        if self.music.is_some() && has_music {
            let who = if crate::music::max_playback_policy(&self.host) && has_yandex_music {
                "На Максе используй play_music с source: yandex-music для музыки, песен, альбомов и конкретных треков, если человек не назвал другой источник. На «включи музыку» передай query: моя волна и source: yandex-music. Для видео, подкастов, интервью и другого немузыкального контента передавай source: youtube. Если человек явно просит YouTube, всегда выбирай youtube, даже для музыки. Для обычного «расскажи» ответь сам голосом. Штатной Алисе воспроизведение не передавай.".to_string()
            } else if standalone {
                if has_yandex_music {
                    "Режим без Алисы: для любой музыки, «Моей волны», лайков и плейлистов используй play_music (по умолчанию — «Яндекс Музыка»; если просят YouTube — передай source: \"youtube\").".to_string()
                } else {
                    "Режим без Алисы: любую музыку, песню или радио включай только инструментом play_music.".to_string()
                }
            } else if self.use_ch("yandexmusic") {
                if only_youtube {
                    "Обычную музыку по названию включает Алиса. Но если просят YouTube, свои лайки/понравившиеся или плейлист (и не упомянули Яндекс/Алису), всегда используй play_music, а не alice_command.".to_string()
                } else {
                    "Обычную музыку на Яндексе включает Алиса. Но если просят любой установленный музыкальный плагин, свои лайки/понравившиеся или плейлист (и не упомянули Яндекс/Алису), всегда используй play_music, а не alice_command.".to_string()
                }
            } else {
                "Яндекс Музыка выключена в настройках: любую музыку, песню или радио включай только этим инструментом, сразу, запрос придумай сам, если не назвали.".to_string()
            };
            let (desc, props) = if only_youtube {
                (
                    format!("Найти по всему YouTube и включить звук видео, плейлиста или лайков аккаунта на колонке: любой ролик, кавер, ремикс, концерт, подкаст, песню, сохранённый/публичный плейлист или понравившиеся треки. {who} Для любимых треков / раздела «Мне нравится» / «моё любимое» / «избранное» передавай в query \"мои лайки\" (или \"мои лайки вперемешку\"). Если просят включить плейлист — ОБЯЗАТЕЛЬНО сохраняй слово «плейлист» в начале query (например, \"плейлист В дорогу\"), иначе найдётся отдельный трек. На общую просьбу «включи музыку» / «включи мне музыку» передавай \"моя волна\" или \"мои лайки\". Если сказали только «включи на YouTube трек», сначала спроси название или исполнителя. Подбирай сам, когда об этом попросили. Не обещай «сейчас поищу» без вызова. Включай только когда хозяин прямо просит что-то включить или поставить (музыку, песню, видео, подкаст, YouTube). «Расскажи что-нибудь», «поговори со мной», «давай пообщаемся» — это просьба рассказать самому, голосом: ничего не включай. «Следующий», «дальше», «другой трек», «переключи», пока музыка играет, — это music_control «следующее», а не play_music."),
                    json!({
                        "query": {"type": "string", "description": "что искать или включить: исполнитель и название, «мои лайки» / «мои лайки вперемешку» (для «Мне нравится», «моё любимое», «избранное»), «моя волна», или ОБЯЗАТЕЛЬНО с префиксом «плейлист <название>» при запросе плейлиста (не отбрасывай слово «плейлист»!)"},
                        "queue": {"type": "boolean", "description": "true — не включать сразу, а добавить в очередь после того, что играет («добавь в очередь», «потом включи»)"},
                        "keep_talking": {"type": "boolean", "description": "true — если кроме включения музыки хозяин попросил ещё о чём-то (ответить на вопрос, рассказать, не отключаться)"}
                    }),
                )
            } else {
                let sources_list: Vec<String> = music_providers
                    .iter()
                    .map(|p| format!("{} (id: {})", p.name, p.id))
                    .collect();
                let ids_list: Vec<&str> = music_providers.iter().map(|p| p.id.as_str()).collect();
                (
                    format!(
                        "Найти и включить трек, песню, подкаст, плейлист или понравившиеся треки на колонке через установленные музыкальные плагины ({}). {who} Для любимых треков / раздела «Мне нравится» / «моё любимое» / «избранное» передавай в query \"мои лайки\" (или \"мои лайки вперемешку\"). Если просят включить плейлист — ОБЯЗАТЕЛЬНО сохраняй слово «плейлист» в начале query (например, \"плейлист В дорогу\"), иначе вместо плейлиста найдётся отдельный трек с похожим названием. На общую просьбу «включи музыку» / «включи мне музыку» передавай \"моя волна\" или \"мои лайки\". Если пользователь указал конкретный сервис (например, YouTube или другой плагин), передай его id в source. Если попросили просто «включи трек», сначала спроси название или исполнителя. Подбирай сам, когда об этом попросили. Не обещай «сейчас поищу» без вызова. Включай только когда хозяин прямо просит что-то включить или поставить (музыку, песню, видео, подкаст, YouTube). «Расскажи что-нибудь», «поговори со мной», «давай пообщаемся» — это просьба рассказать самому, голосом: ничего не включай. «Следующий», «дальше», «другой трек», «переключи», пока музыка играет, — это music_control «следующее», а не play_music.",
                        sources_list.join(", ")
                    ),
                    json!({
                        "query": {"type": "string", "description": "что искать или включить: исполнитель и название, «мои лайки» / «мои лайки вперемешку» (для «Мне нравится», «моё любимое», «избранное»), «моя волна», или ОБЯЗАТЕЛЬНО с префиксом «плейлист <название>» при запросе плейлиста (не отбрасывай слово «плейлист»!)"},
                        "source": {"type": "string", "description": format!("id источника музыки, если указан конкретный сервис (доступны: {})", ids_list.join(", "))},
                        "queue": {"type": "boolean", "description": "true — не включать сразу, а добавить в очередь после того, что играет («добавь в очередь», «потом включи»)"},
                        "keep_talking": {"type": "boolean", "description": "true — если кроме включения музыки хозяин попросил ещё о чём-то (ответить на вопрос, рассказать, не отключаться)"}
                    }),
                )
            };
            defs.push(json!({
                "type": "function",
                "name": "play_music",
                "description": desc,
                "parameters": {"type": "object", "properties": props, "required": ["query"]}
            }));
        }
        if self.music_ctl.is_some() && has_music {
            let desc = if only_youtube {
                "Управлять тем, что сейчас играет с YouTube: пауза, продолжить, перемотка вперёд/назад, с начала, следующее видео, похожее (радио), повтор (на репит), поставь лайк, убери лайк, выключить, что играет. ВАЖНО: в русском языке «перемотай на N секунд/минут» без слова «назад»/«отмотай» ВСЕГДА означает перемотку ВПЕРЁД — передавай «перемотай вперёд на N секунд/минут»; передавай «назад на ...» только если явно сказали «назад», «обратно» или «отмотай»."
            } else {
                "Управлять тем, что сейчас играет в музыкальном плеере (YouTube или музыкальные плагины): пауза, продолжить, перемотка вперёд/назад, с начала, следующее, похожее (радио), повтор (на репит), поставь лайк, убери лайк, выключить, что играет. ВАЖНО: в русском языке «перемотай на N секунд/минут» без слова «назад»/«отмотай» ВСЕГДА означает перемотку ВПЕРЁД — передавай «перемотай вперёд на N секунд/минут»; передавай «назад на ...» только если явно сказали «назад», «обратно» или «отмотай»."
            };
            defs.push(json!({"type": "function", "name": "music_control",
                "description": desc,
                "parameters": {"type": "object", "properties": {
                    "command": {"type": "string", "description": "команда по-русски, например «пауза», «продолжи», «перемотай вперёд на 10 секунд», «перемотай вперёд на 2 минуты», «назад на 30 секунд» (ТОЛЬКО если сказали «назад»/«отмотай»/«обратно»), «сначала», «следующее», «включи похожее», «включи повтор», «выключи повтор», «поставь лайк», «убери лайк», «выключи музыку», «что играет»"}},
                    "required": ["command"]}}));
        }
        let local_timers = self.timers.is_some() && self.store.with(|s| s.native_timers || s.standalone_no_alice);
        if local_timers {
            defs.push(def("schedule"));
        }
        if cfg!(unix) || self.store.with(|s| s.standalone_no_alice) {
            defs.push(def("bluetooth"));
        }
        if !self.store.with(|s| s.standalone_no_alice) && self.use_ch("alice") {
            let mut alice_tool = def("alice_command");
            if local_timers {
                alice_tool["description"] = Value::String(
                    "Передать команду штатной Алисе на этой колонке — она выполнит то, что подключено к Яндексу: свет, шторы, розетки, сценарии. Таймеры, будильники и напоминания сюда НЕ передавай — они работают локально через инструмент schedule. Пиши команду коротко, как её сказали бы Алисе: «закрой шторы».".to_string(),
                );
            }
            if self.music.is_some()
                && has_music
                && let Some(desc) = alice_tool.get("description").and_then(Value::as_str)
            {
                let hint = if only_youtube {
                    "Лайки и плейлисты YouTube не передавай сюда — для них используй play_music."
                } else {
                    "Музыку из установленных музыкальных плагинов, лайки и плейлисты не передавай сюда — для них используй play_music."
                };
                alice_tool["description"] = Value::String(format!("{desc} {hint}"));
            }
            defs.push(alice_tool);
        }
        if self.memory.as_ref().is_some_and(|m| m.enabled()) {
            defs.push(def("recall_conversation"));
            defs.push(def("edit_memory"));
        }
        if self.store.with(|s| s.profiles.len() > 1) {
            defs.push(def("switch_profile"));
        }
        if self.has_active_wake_review() {
            defs.push(def("review_current_wake"));
        }
        if self.has_voice_session() {
            defs.push(def("end_conversation"));
        }
        defs.extend(self.host.tools_except(skip_plugin));
        if self.has_token() && self.use_ch("yandex") && self.has_catalog().await {
            defs.push(def("smart_home"));
        }
        defs
    }

    pub async fn call(&self, name: &str, args: &str) -> String {
        let a: Value = serde_json::from_str(args).unwrap_or(Value::Null);
        if name == "max_lighting" {
            return max_lighting(&self.host, &a);
        }
        if name == "set_speaker_volume" {
            let Some(level) = a["level"].as_i64().filter(|n| (0..=10).contains(n)) else {
                return "Выберите целый уровень громкости от 0 до 10.".into();
            };
            return match tokio::task::spawn_blocking(move || crate::speakervol::set_alice_volume(level)).await {
                Ok(Ok(())) => format!("Громкость колонки {level} из 10."),
                Ok(Err(err)) => format!("Не удалось изменить громкость: {err}"),
                Err(_) => "Не удалось изменить громкость.".into(),
            };
        }
        let field = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let ch = match name {
            "home_assistant" => Some("homeassistant"),
            "xiaomi_home" => Some("xiaomi"),
            "smart_life" => Some("smartlife"),
            _ => None,
        };
        if let Some(ch) = ch
            && self.ready(ch)
            && (ch != "homeassistant" || self.use_ch(ch))
        {
            let timeout = Duration::from_secs(if ch == "homeassistant" { 25 } else { 15 });
            return match self.vendor(ch, "control", args.into(), timeout).await {
                Ok(v) => as_str(&v),
                Err(e) => e,
            };
        }
        if name == "play_music"
            && let Some(m) = &self.music
        {
            let q = field("query");
            let user_text = self
                .session_ctx
                .lock()
                .unwrap()
                .as_ref()
                .map(|ctx| (ctx.user_turn)().text);
            if user_text.as_deref().is_some_and(crate::music::is_spoken_story_request) {
                return "Пользователь просит рассказать историю голосом. Ответь сам.".into();
            }
            let src = field("source");
            let queued = a.get("queue").and_then(Value::as_bool) == Some(true);
            if !queued
                && let Some((source, query)) = crate::music::max_plain_music_target(
                    &self.host, user_text.as_deref().unwrap_or(&q),
                )
            {
                return m(query.into(), Some(source.into())).await;
            }
            if q.is_empty() {
                return "Не понял, что включить.".into();
            }
            let normalized = normalize_play_music_query(&q, user_text.as_deref());
            if normalized != q
                && let Some(u) = user_text.as_deref()
            {
                log::info!(
                    "play_music: модель передала «{q}», но пользователь сказал «{}» — уточняю запрос («{normalized}»)",
                    crate::plugins::clip(u, 80)
                );
            }
            let source = crate::music::voice_playback_source(&self.host, user_text.as_deref(), &src);
            if queued
                && let Some(mq) = &self.music_queue
            {
                return mq(normalized, source).await;
            }
            return m(normalized, source).await;
        }
        if name == "music_control"
            && let Some(m) = &self.music_ctl
        {
            let c = field("command");
            if c.is_empty() {
                return "Не понял команду для музыки.".into();
            }
            let user_text = self
                .session_ctx
                .lock()
                .unwrap()
                .as_ref()
                .map(|ctx| (ctx.user_turn)().text);
            if user_text.as_deref().is_some_and(crate::music::is_spoken_story_request) {
                return "Пользователь просит рассказать историю голосом. Ответь сам.".into();
            }
            let normalized = normalize_music_control_command(&c, user_text.as_deref());
            if normalized != c
                && let Some(u) = user_text.as_deref()
            {
                log::info!(
                    "music_control: модель передала «{c}», но пользователь сказал «{}» без «назад» — перематываю вперёд («{normalized}»)",
                    crate::plugins::clip(u, 80)
                );
            }
            return m(normalized).await;
        }
        if let Some(m) = &self.memory {
            if name == "recall_conversation" {
                let (q, d) = (field("query"), field("date"));
                if q.is_empty() && d.is_empty() {
                    return "Скажи, что вспомнить: ключевые слова или день.".into();
                }
                return m.search(&q, &d);
            }
            if name == "edit_memory" {
                let words: Vec<String> = a.get("words").and_then(Value::as_array).map(|w| w.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default();
                return m.edit(&field("forget"), &field("remember"), &words);
            }
        }
        if name == "end_conversation" {
            let ctx = self.session_ctx.lock().unwrap().clone();
            let Some(ctx) = ctx else {
                return "Завершение разговора доступно только во время голосового диалога.".into();
            };
            const DENIED: &str = "Отказ: в последней реплике пользователя нет просьбы остановиться или завершить разговор. Завершать разговор по своей инициативе запрещено — продолжай отвечать пользователю.";
            let mut snap = (ctx.user_turn)();
            if !snap.user_finalized && !snap.turn_complete {
                if snap.text.is_empty() && snap.has_recent_input {
                    for _ in 0..7 {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        snap = (ctx.user_turn)();
                        if !snap.text.is_empty() || snap.user_finalized || snap.turn_complete {
                            break;
                        }
                    }
                }
                if !snap.text.is_empty()
                    && !fastcmd::has_user_stop_intent(&snap.text)
                    && !fastcmd::has_stop_negation(&snap.text)
                    && snap.since_last_user_chunk < Duration::from_millis(200)
                {
                    tokio::time::sleep(Duration::from_millis(180)).await;
                    snap = (ctx.user_turn)();
                }
            }
            if snap.user_turns == 0
                || snap.text.is_empty()
                || snap.turn_complete
                || snap.since_last_user_chunk > Duration::from_secs(15)
                || fastcmd::has_stop_negation(&snap.text)
            {
                log::info!(
                    "end_conversation отклонён (turn={}, turns={}, complete={}, text=«{}»)",
                    snap.turn_id,
                    snap.user_turns,
                    snap.turn_complete,
                    crate::plugins::clip(&snap.text, 120)
                );
                return DENIED.into();
            }
            let approved = if fastcmd::has_user_stop_intent(&snap.text) {
                true
            } else if self
                .last_stop_denied
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(id, t)| *id == snap.turn_id && t == &snap.text)
            {
                false
            } else if let Some(verify) = &ctx.verify_stop_intent {
                match verify(snap.text.clone()).await {
                    Ok(true) => true,
                    Ok(false) => {
                        *self.last_stop_denied.lock().unwrap() = Some((snap.turn_id, snap.text.clone()));
                        false
                    }
                    Err(e) => {
                        log::warn!("end_conversation: проверка реплики не удалась ({e}) — отклоняю");
                        false
                    }
                }
            } else {
                false
            };
            if approved {
                log::info!(
                    "end_conversation подтверждён по реплике пользователя: «{}»",
                    crate::plugins::clip(&snap.text, 120)
                );
                ctx.stop_requested.store(true, std::sync::atomic::Ordering::SeqCst);
                (ctx.stop_session)();
                return "Разговор остановлен по просьбе пользователя. Молчи.".into();
            }
            log::info!(
                "end_conversation отклонён: реплика пользователя «{}» не содержит просьбы остановиться",
                crate::plugins::clip(&snap.text, 120)
            );
            return DENIED.into();
        }
        if name == "switch_profile" {
            return match self.switch_profile(&field("profile")) {
                Ok(msg) => format!(
                    "{msg} Коротко подтверди — следующий разговор пойдёт уже с новым профилем."
                ),
                Err(e) => e,
            };
        }
        if name == "review_current_wake" {
            if !self.store.train_voice_review() {
                return "Голосовая разметка срабатываний отключена в настройках обучения.".into();
            }
            let label = field("label");
            if !matches!(label.as_str(), "false" | "pos") {
                return "Укажи label: \"false\" или \"pos\".".into();
            }
            let Some(wake) = self
                .session_ctx
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|ctx| ctx.wake.clone())
            else {
                return "Сейчас нет активного пробуждения по слову активации — отмечать нечего.".into();
            };
            if self.host.provider("training").is_err() {
                return "Плагин «Обучение слова» не включён.".into();
            }
            if std::path::Path::new("/data/opt/jarvisd/no-mic").exists() {
                return "Сохранение записей отключено (no-mic).".into();
            }
            let mut bytes = Vec::with_capacity(wake.clip.len() * 2);
            for sample in &wake.clip {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
            let pcm_b64 = B64.encode(&bytes);
            let limit = self.store.train_limit_mb();
            return match crate::training_io::call(
                &self.host,
                "training.review_wake",
                json!({
                    "wake_id": wake.wake_id,
                    "label": label,
                    "pcm": pcm_b64,
                    "prob": wake.prob,
                    "limit": limit,
                }),
                Duration::from_secs(10),
            )
            .await
            {
                Ok(_) => {
                    log::info!("голосовая разметка wake word: {} -> {}", wake.wake_id, label);
                    if label == "false" {
                        self.request_close_after_reply();
                        "Пометил текущее пробуждение как ложное срабатывание. Коротко подтверди — разговор сразу закроется после твоего ответа.".into()
                    } else {
                        "Подтвердил текущее пробуждение как правильное срабатывание. Коротко подтверди пользователю.".into()
                    }
                }
                Err(e) => format!(
                    "Не удалось сохранить разметку: {e}. Скажи об этом честно и не утверждай, что срабатывание отмечено."
                ),
            };
        }
        if name == "schedule" {
            if field("action") == "set_default_alarm_music" {
                return match &self.set_default_alarm_music {
                    Some(f) => f().await,
                    None => "Сейчас нельзя обновить стандартную музыку будильника.".into(),
                };
            }
            if let Some(tm) = &self.timers {
                let mut sched_args = a.clone();
                let user_text = self
                    .session_ctx
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|ctx| (ctx.user_turn)().text);
                if normalize_schedule_args(&mut sched_args, user_text.as_deref()) {
                    log::info!(
                        "schedule: перенаправляю ошибочный set_timer → set_alarm (фраза: «{}»)",
                        crate::plugins::clip(user_text.as_deref().unwrap_or(""), 80)
                    );
                }
                let (now, alarm_button_only) = self.store.with(|s| (s.now(), s.alarm_button_only));
                let default_dismiss = if alarm_button_only {
                    crate::timers::DismissMode::Button
                } else {
                    crate::timers::DismissMode::Both
                };
                let reply = tm.handle_tool_with(&sched_args, &now, default_dismiss);
                // «Хорошо, напомню» — и разговор закрывается; текст напоминания озвучится в фоне
                if field("action") == "set_reminder" && reply == "Напоминание сохранено." {
                    self.request_close_after_reply();
                    return "Напоминание сохранено. Коротко подтверди (например «Хорошо, напомню»), разговор закроется после ответа.".into();
                }
                return reply;
            }
        }
        if name == "bluetooth" {
            return match field("action").as_str() {
                "pair" => {
                    let name = a.get("name").and_then(Value::as_str).and_then(crate::bluetooth::clean_name);
                    if let Some(name) = &name {
                        let _ = self.store.update(|s| -> Result<(), std::io::Error> {
                            s.bt_name.clone_from(name);
                            Ok(())
                        });
                    }
                    crate::bluetooth::enable_pairing(name.as_deref()).unwrap_or_else(|e| format!("Bluetooth: {e}"))
                }
                "off" => crate::bluetooth::disable().unwrap_or_else(|e| format!("Bluetooth: {e}")),
                "status" => serde_json::to_string(&crate::bluetooth::status()).unwrap_or_default(),
                _ => "Неизвестное действие bluetooth.".into(),
            };
        }
        if name == "alice_command" && self.use_ch("alice") && !self.store.with(|s| s.standalone_no_alice) {
            let cmd = field("command");
            if cmd.is_empty() {
                return "Не понял команду для Алисы.".into();
            }
            if let Some(question) = fastcmd::clarification(&cmd) {
                return question.into();
            }
            if let Some((source, query)) = crate::music::max_media_request(&self.host, &cmd)
                && let Some(m) = &self.music
            {
                return m(query, Some(source)).await;
            }
            if fastcmd::youtube_request(&cmd) {
                return if self.host.provider("youtube").is_ok() {
                    "Для просьбы включить с YouTube вызови play_music.".into()
                } else {
                    "Для этой команды нужен установленный и включённый плагин YouTube.".into()
                };
            }
            let music = fastcmd::alice_music_request(&fastcmd::strip_lead(&fastcmd::norm_text(&cmd)));
            if music {
                let providers = self.host.music_providers();
                if !crate::music::allow_alice_music(&providers, self.use_ch("yandexmusic"), &cmd) {
                    return if self.music.is_some() && !providers.is_empty() {
                        "Для этого запроса используй play_music с нужным источником.".into()
                    } else {
                        "Для музыки подключите музыкальный плагин или включите Яндекс Музыку в настройках.".into()
                    };
                }
            }
            let schedule = fastcmd::alice_schedule(&cmd);
            if self.timers.is_some()
                && self.store.with(|s| s.native_timers)
                && schedule != fastcmd::AliceSchedule::None
            {
                return "Включены локальные таймеры, будильники и напоминания — для них используй инструмент schedule вместо alice_command.".into();
            }
            let c2 = cmd.clone();
            let is_schedule = schedule == fastcmd::AliceSchedule::Ready;
            let alice_responds = music || is_schedule;
            return match tokio::task::spawn_blocking(move || crate::alice::text(&c2, !alice_responds)).await.unwrap_or_else(|e| Err(e.to_string())) {
                Err(e) => format!("Алиса недоступна: {e}"),
                Ok(()) => {
                    log::info!("инструмент: «{cmd}» → Алисе");
                    if alice_responds {
                        "Команда передана. Алиса ответит своим голосом. Не утверждай, что команда выполнена.".into()
                    } else {
                        format!("Передал Алисе: «{cmd}». Она выполняет — скажи коротко, что сделано.")
                    }
                }
            };
        }
        if name != "smart_home" {
            if let Some(res) = self.host.call_tool(name, args).await {
                log::info!("инструмент плагина {name} → {}", crate::plugins::clip(&res, 200));
                return res;
            }
            return "Нет такого инструмента.".into();
        }
        if !self.use_ch("yandex") {
            return "Управление через Яндекс Умный дом выключено.".into();
        }
        match self.yandex("control", args.into(), Duration::from_secs(15)).await {
            Ok(v) => as_str(&v),
            Err(e) => e,
        }
    }
}

const CMD_VERB_STOPWORDS: &[&str] = &[
    "джарвис",
    "пожалуйста",
    "конкретно",
    "включи",
    "выключи",
    "погаси",
    "отключи",
    "зажги",
    "запусти",
    "останови",
    "сделай",
    "поставь",
    "убавь",
    "прибавь",
    "увеличь",
    "уменьши",
    "открой",
    "закрой",
    "отправь",
    "верни",
];

fn device_matches_command(text: &str, device: &Value) -> bool {
    let norm_cmd = fastcmd::norm_text(text);
    if norm_cmd.is_empty() {
        return false;
    }
    let name_raw = device["name"]
        .as_str()
        .or_else(|| device["attributes"]["friendly_name"].as_str())
        .unwrap_or("");
    let name = fastcmd::norm_text(name_raw);
    let kind = device["type"].as_str().unwrap_or("").to_lowercase();
    let model = device["model"].as_str().unwrap_or("").to_lowercase();
    let domain = device["domain"]
        .as_str()
        .or_else(|| device["entity_id"].as_str().and_then(|id| id.split('.').next()))
        .unwrap_or("")
        .to_lowercase();
    let meta = format!("{} {} {} {}", name, kind, model, domain);

    const PAIRS: &[(&[&str], &[&str])] = &[
        (&["пылесос", "пылик", "робот"], &["vacuum"]),
        (&["свет", "ламп", "люстр", "лент", "торшер", "подсвет"], &["light", "lamp", "bulb", "ceiling", "strip"]),
        (&["розетк", "выключат"], &["outlet", "plug", "switch", "relay"]),
        (&["кондиц", "кондей", "кондер"], &["air-conditioner", "air_conditioner", "climate"]),
        (&["увлажнит"], &["humidifier"]),
        (&["очистит"], &["air-purifier", "purifier"]),
        (&["чайник"], &["kettle"]),
        (&["штор", "занавес"], &["curtain", "cover", "blind"]),
        (&["обогрев", "бойлер", "водонагрев"], &["heater", "water_heater"]),
        (&["вентилятор"], &["fan"]),
        (&["телевизор"], &["television", "media_player"]),
        (&["комп", "пк"], &["pc_", "computer", "desktop"]),
        (&["принтер"], &["printer", "bambu", "3d_"]),
        (&["вайфай", "wi-fi", "wifi", "роутер"], &["wifi", "router", "openwrt", "keenetic", "wan"]),
        (&["замок", "двер"], &["lock", "door"]),
        (&["датчик", "температур", "влажност", "мощност", "ватт"], &["sensor", "temperature", "humidity", "power"]),
        (&["погод"], &["weather"]),
        (&["сценари", "скрипт"], &["scene", "script"]),
    ];

    for (cmd_stems, dev_tokens) in PAIRS {
        if cmd_stems.iter().any(|stem| norm_cmd.contains(stem))
            && dev_tokens.iter().any(|tok| meta.contains(tok))
        {
            return true;
        }
    }

    if !name.is_empty() {
        let name_words: Vec<&str> = name.split_whitespace().collect();
        for cw in norm_cmd.split_whitespace() {
            if cw.chars().count() < 4 || CMD_VERB_STOPWORDS.contains(&cw) {
                continue;
            }
            if name_words.iter().any(|nw| {
                nw.chars().count() >= 4
                    && (*nw == cw || nw.starts_with(cw) || cw.starts_with(nw))
            }) {
                return true;
            }
        }
    }
    false
}

/// Исправляет типичную ошибку англоязычных LLM: «перемотай на N секунд» модели переводят как "rewind"
/// и шлют в `music_control` команду «назад на N секунд». Если в последней реплике пользователя
/// просили перемотку без «назад/обратно/отмотай», меняем направление на «вперёд».
pub(crate) fn normalize_music_control_command(command: &str, user_text: Option<&str>) -> String {
    let trimmed = command.trim();
    let cmd_norm = trimmed.to_lowercase().replace('ё', "е");
    let has_back = cmd_norm.contains("назад") || cmd_norm.contains("отмотай");
    if !has_back {
        return trimmed.to_string();
    }
    let Some(user) = user_text.map(str::trim).filter(|s| !s.is_empty()) else {
        return trimmed.to_string();
    };
    let user_norm = fastcmd::norm_text(user);
    let user_mentions_seek = ["перемот", "промот", "мотни", "пропуст", "секунд", "минут"]
        .iter()
        .any(|k| user_norm.contains(k));
    let user_explicitly_back = [
        "назад",
        "обратн",
        "отмот",
        "верни",
        "раньше",
        "предыдущ",
        "прошл",
        "back",
        "rewind",
    ]
    .iter()
    .any(|k| user_norm.contains(k));
    if !user_mentions_seek || user_explicitly_back {
        return trimmed.to_string();
    }

    let has_seek_verb =
        cmd_norm.contains("перемот") || cmd_norm.contains("промот") || cmd_norm.contains("мотни");
    let forward = if has_seek_verb {
        "вперёд"
    } else {
        "перемотай вперёд"
    };
    let fixed = cmd_norm
        .replace("отмотай", "перемотай вперёд")
        .replace("назад", forward);
    fixed.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Не даёт модели потерять признак плейлиста или раздела любимых треков при передаче `query` в `play_music`.
pub(crate) fn normalize_play_music_query(query: &str, user_text: Option<&str>) -> String {
    let trimmed = query.trim();
    if trimmed.is_empty() || crate::music::parse_query_intent(trimmed).is_some() {
        return trimmed.to_string();
    }
    let Some(user) = user_text.map(str::trim).filter(|s| !s.is_empty()) else {
        return trimmed.to_string();
    };
    let Some(intent) = crate::music::parse_play_intent_any_source(user) else {
        return trimmed.to_string();
    };
    let query_norm = fastcmd::norm_text(trimmed);
    if query_norm.is_empty() {
        return trimmed.to_string();
    }
    match intent {
        crate::music::PlayIntent::Playlist {
            query: user_pl,
            shuffle,
        } => {
            if !user_pl.is_empty()
                && (query_norm == user_pl
                    || query_norm.contains(&user_pl)
                    || user_pl.contains(&query_norm))
                && !query_norm.starts_with("плейлист ")
                && !query_norm.starts_with("мой плейлист ")
            {
                let mut out = format!("плейлист {trimmed}");
                if shuffle
                    && !query_norm.contains("перемеш")
                    && !query_norm.contains("случайном порядке")
                    && !query_norm.contains("рандом")
                {
                    out.push_str(" вперемешку");
                }
                return out;
            }
        }
        crate::music::PlayIntent::Liked { shuffle } => {
            let has_artist_sep =
                trimmed.contains(" - ") || trimmed.contains(" — ") || trimmed.contains(" – ");
            let liked_or_generic = [
                "лайк",
                "понравивш",
                "любим",
                "мне нравится",
                "избран",
                "музыка",
                "музыку",
                "favorites",
                "liked",
            ]
            .iter()
            .any(|k| query_norm.contains(k));
            if !has_artist_sep && liked_or_generic {
                return if shuffle {
                    "мои лайки вперемешку".to_string()
                } else {
                    "мои лайки".to_string()
                };
            }
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_voice_ctx(
        close_after_reply: Arc<dyn Fn() + Send + Sync>,
        wake: Option<ActiveWake>,
    ) -> VoiceSessionContext {
        VoiceSessionContext {
            close_after_reply,
            stop_session: Arc::new(|| {}),
            stop_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            user_turn: Arc::new(|| crate::session::UserTurnSnapshot {
                turn_id: 0,
                text: String::new(),
                user_turns: 0,
                turn_complete: false,
                user_finalized: false,
                since_last_user_chunk: Duration::MAX,
                has_recent_input: false,
            }),
            verify_stop_intent: None,
            wake,
        }
    }

    #[test]
    fn defs_load() {
        for n in ["home_assistant", "xiaomi_home", "smart_life", "alice_command", "smart_home", "recall_conversation", "edit_memory", "switch_profile", "review_current_wake", "end_conversation", "schedule", "bluetooth"] {
            assert_eq!(super::def(n)["name"], n, "{n}");
        }
    }

    #[test]
    fn device_matches_command_routes_xiaomi_and_ha_away_from_alice() {
        let vacuum = json!({
            "name": "Mijia Robot Vacuum 5",
            "room": "",
            "type": "urn:miot-spec-v2:device:vacuum:0000A006:xiaomi-ov31:1",
            "model": "xiaomi.vacuum.ov31"
        });
        assert!(device_matches_command("включи пылесос в спальне конкретно в спальне", &vacuum));
        assert!(!device_matches_command("выключи свет на кухне", &vacuum));

        let ha_light = json!({
            "entity_id": "light.kitchen_ceiling",
            "attributes": {"friendly_name": "Люстра кухня"}
        });
        assert!(device_matches_command("выключи свет на кухне", &ha_light));
        assert!(!device_matches_command("включи кондиционер", &ha_light));
    }

    #[tokio::test]
    async fn switch_profile_matches_name_id_declension_and_triggers_callbacks() {
        let dir = std::env::temp_dir().join(format!("jarvis-prof-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());

        // With a single profile, switch_profile stays hidden from definitions and refuses gracefully.
        let mut tools = Tools::new(host.clone(), store.clone());
        assert!(!tools.definitions().await.iter().any(|d| d["name"] == "switch_profile"));
        assert!(tools.switch_profile("детский").is_err());

        // Add second profile ("Детский", id="p2").
        store
            .update(|s| -> std::io::Result<()> {
                s.profiles.push(crate::settings::Profile {
                    id: "p2".into(),
                    name: "Детский".into(),
                    prompt: "kid".into(),
                    ..Default::default()
                });
                Ok(())
            })
            .unwrap();

        let switched_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let close_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        tools.on_profile_switch = Some({
            let f = switched_flag.clone();
            Arc::new(move || f.store(true, std::sync::atomic::Ordering::SeqCst))
        });
        let _guard = tools.enter_voice_session(test_voice_ctx(
            {
                let f = close_flag.clone();
                Arc::new(move || f.store(true, std::sync::atomic::Ordering::SeqCst))
            },
            None,
        ));

        assert!(tools.definitions().await.iter().any(|d| d["name"] == "switch_profile"));
        assert!(tools.context().await.contains("Детский"));

        // Switch via inflected Russian query ("на детский профиль").
        let msg = tools.switch_profile("на детский профиль").unwrap();
        assert!(msg.contains("Детский"));
        assert_eq!(store.with(|s| s.active.clone()), "p2");
        assert!(switched_flag.load(std::sync::atomic::Ordering::SeqCst));
        assert!(close_flag.load(std::sync::atomic::Ordering::SeqCst));

        // Switch back by exact profile id ("p1").
        let msg_back = tools.call("switch_profile", r#"{"profile":"p1"}"#).await;
        assert!(msg_back.contains("Джарвис"));
        assert_eq!(store.with(|s| s.active.clone()), "p1");

        // Ambiguous partial match reports all candidates instead of guessing.
        store
            .update(|s| -> std::io::Result<()> {
                s.profiles.push(crate::settings::Profile {
                    id: "p3".into(),
                    name: "Взрослый 1".into(),
                    ..Default::default()
                });
                s.profiles.push(crate::settings::Profile {
                    id: "p4".into(),
                    name: "Взрослый 2".into(),
                    ..Default::default()
                });
                Ok(())
            })
            .unwrap();
        let err = tools.switch_profile("взрослый").unwrap_err();
        assert!(err.contains("Взрослый 1") && err.contains("Взрослый 2"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn review_current_wake_respects_toggle_and_non_wake_sessions() {
        let dir = std::env::temp_dir().join(format!("jarvis-wake-tool-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Tools::new(host.clone(), store.clone());

        // Disabled by default (train_voice_review == false): tool is hidden and call refuses honestly.
        assert!(!tools.has_active_wake_review());
        assert!(!tools.definitions().await.iter().any(|d| d["name"] == "review_current_wake"));
        let res_off = tools.call("review_current_wake", r#"{"label":"false"}"#).await;
        assert!(res_off.contains("отключена"));

        // Enabled setting, but no wake context (e.g. button/panel session): still hidden and refuses.
        store
            .update(|s| -> std::io::Result<()> {
                s.train_voice_review = true;
                Ok(())
            })
            .unwrap();
        let _guard = tools.enter_voice_session(test_voice_ctx(Arc::new(|| {}), None));
        assert!(!tools.has_active_wake_review());
        let res_no_wake = tools.call("review_current_wake", r#"{"label":"false"}"#).await;
        assert!(res_no_wake.contains("отмечать нечего"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fast_reply_parsing_and_compound_home_split() {
        let ok_rep = parse_fast_reply(
            "Home Assistant",
            &json!({"handled": true, "ok": true, "silent": true, "answer": "Свет зал: включено."}),
        )
        .unwrap();
        assert_eq!(ok_rep.route, "Home Assistant");
        assert!(ok_rep.ok && ok_rep.silent);

        let err_rep = parse_fast_reply(
            "Smart Life",
            &json!({"handled": true, "answer": "Не получилось: Лампа."}),
        )
        .unwrap();
        assert!(!err_rep.ok && !err_rep.silent);

        assert!(parse_fast_reply("Xiaomi Home", &json!({"handled": false, "answer": ""})).is_none());

        assert_eq!(
            split_compound_home("выключи свет на кухне и закрой шторы"),
            Some(("выключи свет на кухне", "закрой шторы"))
        );
        assert_eq!(split_compound_home("включи свет на кухне и в спальне"), None);
        assert_eq!(split_compound_home("включи свет и музыки и закрой шторы"), None);

        let combined = combine_fast_replies(
            FastHomeReply {
                route: "Home Assistant",
                answer: "Готово.".into(),
                ok: true,
                silent: true,
            },
            FastHomeReply {
                route: "Smart Life",
                answer: "Готово.".into(),
                ok: true,
                silent: true,
            },
        );
        assert_eq!(combined.route, "Умный дом");
        assert!(combined.ok && combined.silent);
        assert_eq!(combined.answer, "Готово.");
    }

    #[tokio::test]
    async fn end_conversation_guards_against_self_initiated_stop() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("jarvis-stop-guard-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Tools::new(host, store);

        // 1. Hidden outside voice session and refused on direct call.
        assert!(!tools.definitions().await.iter().any(|d| d["name"] == "end_conversation"));
        let out_res = tools.call("end_conversation", "{}").await;
        assert!(out_res.contains("только во время голосового"));

        let mk_snap = |turn_id: i64, text: &str| crate::session::UserTurnSnapshot {
            turn_id,
            text: text.to_string(),
            user_turns: 1,
            turn_complete: false,
            user_finalized: true,
            since_last_user_chunk: Duration::from_millis(400),
            has_recent_input: true,
        };

        let snap_state = Arc::new(Mutex::new(mk_snap(1, "")));
        let stop_fired = Arc::new(AtomicBool::new(false));
        let stop_requested = Arc::new(AtomicBool::new(false));
        let verifier_calls = Arc::new(AtomicUsize::new(0));
        let verifier_result = Arc::new(Mutex::new(Ok(false)));

        let _guard = tools.enter_voice_session(VoiceSessionContext {
            close_after_reply: Arc::new(|| {}),
            stop_session: {
                let sf = stop_fired.clone();
                Arc::new(move || sf.store(true, Ordering::SeqCst))
            },
            stop_requested: stop_requested.clone(),
            user_turn: {
                let s = snap_state.clone();
                Arc::new(move || s.lock().unwrap().clone())
            },
            verify_stop_intent: Some({
                let calls = verifier_calls.clone();
                let res = verifier_result.clone();
                Arc::new(move |_text| {
                    let calls = calls.clone();
                    let res = res.clone();
                    Box::pin(async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        res.lock().unwrap().clone()
                    })
                })
            }),
            wake: None,
        });
        assert!(tools.definitions().await.iter().any(|d| d["name"] == "end_conversation"));

        // 2. Explicit slang stop phrase approved by Layer 1 with 0 Layer-2 calls.
        *snap_state.lock().unwrap() = mk_snap(2, "Бля, ебало завали своё.");
        let r2 = tools.call("end_conversation", "{}").await;
        assert!(r2.contains("остановлен"), "{r2}");
        assert!(stop_requested.load(Ordering::SeqCst));
        assert!(stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 0);

        // Reset session flags for subsequent subcases.
        stop_requested.store(false, Ordering::SeqCst);
        stop_fired.store(false, Ordering::SeqCst);

        // 3. Creative phrase approved by Layer 2 verifier.
        *snap_state.lock().unwrap() = mk_snap(3, "давай закругляться на сегодня");
        *verifier_result.lock().unwrap() = Ok(true);
        let r3 = tools.call("end_conversation", "{}").await;
        assert!(r3.contains("остановлен"), "{r3}");
        assert!(stop_requested.load(Ordering::SeqCst));
        assert!(stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 1);

        // 4. Non-stop insults/words rejected even with spoofed tool args, and cached for same turn.
        stop_requested.store(false, Ordering::SeqCst);
        stop_fired.store(false, Ordering::SeqCst);
        *verifier_result.lock().unwrap() = Ok(false);
        *snap_state.lock().unwrap() = mk_snap(4, "правша");
        let r4a = tools.call("end_conversation", r#"{"reason":"пользователь сказал замолчи"}"#).await;
        assert!(r4a.starts_with("Отказ:"), "{r4a}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 2);

        *snap_state.lock().unwrap() = mk_snap(5, "ты тупой");
        let r4b = tools.call("end_conversation", r#"{"reason":"пользователь сказал замолчи"}"#).await;
        assert!(r4b.starts_with("Отказ:"), "{r4b}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 3);

        // 5. Repeat retry on same (turn_id, text) hits denial cache without calling Layer 2 again.
        let r5 = tools.call("end_conversation", "{}").await;
        assert!(r5.starts_with("Отказ:"), "{r5}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 3);

        // 6. Negated stop ("не замолкай") rejected immediately without calling Layer 2.
        *verifier_result.lock().unwrap() = Ok(true);
        *snap_state.lock().unwrap() = mk_snap(6, "не замолкай");
        let r6 = tools.call("end_conversation", "{}").await;
        assert!(r6.starts_with("Отказ:"), "{r6}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 3);

        // 7. Reject turn_complete == true, empty transcript, user_turns == 0, or stale chunk (>15s).
        for mut bad in [
            mk_snap(7, "замолчи"),
            mk_snap(8, ""),
            mk_snap(9, "замолчи"),
            mk_snap(10, "замолчи"),
        ] {
            match bad.turn_id {
                7 => bad.turn_complete = true,
                9 => bad.user_turns = 0,
                10 => bad.since_last_user_chunk = Duration::from_secs(20),
                _ => {}
            }
            *snap_state.lock().unwrap() = bad;
            let r7 = tools.call("end_conversation", "{}").await;
            assert!(r7.starts_with("Отказ:"), "{r7}");
            assert!(!stop_fired.load(Ordering::SeqCst));
        }

        // 8. Layer 2 error fails closed.
        *snap_state.lock().unwrap() = mk_snap(11, "хмм интересно");
        *verifier_result.lock().unwrap() = Err("timeout".into());
        let r8 = tools.call("end_conversation", "{}").await;
        assert!(r8.starts_with("Отказ:"), "{r8}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 4);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn native_timers_blocks_schedule_in_alice_command_def_and_call() {
        let dir = std::env::temp_dir().join(format!("jarvis-native-timers-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        store
            .update(|s| -> std::io::Result<()> {
                s.native_timers = true;
                s.standalone_no_alice = false;
                Ok(())
            })
            .unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let mut tools = Tools::new(host, store);
        tools.timers = Some(crate::timers::Timers::open(dir.join("timers.json")));

        let defs = tools.definitions().await;
        let alice_def = defs.iter().find(|d| d["name"] == "alice_command").unwrap();
        let desc = alice_def["description"].as_str().unwrap();
        assert!(!desc.contains("ставятся только так"), "{desc}");
        assert!(desc.contains("schedule"), "{desc}");

        let redirect = tools
            .call(
                "alice_command",
                r#"{"command":"напомни погулять с собакой через 15 минут"}"#,
            )
            .await;
        assert!(redirect.contains("schedule"), "{redirect}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn normalize_music_control_turns_implied_rewind_into_forward() {
        assert_eq!(
            normalize_music_control_command("назад на 10 секунд", Some("Джарвис, перемотай на 10 секунд")),
            "перемотай вперёд на 10 секунд"
        );
        assert_eq!(
            normalize_music_control_command("перемотай назад на 20 секунд", Some("перемотай на 20 секунд")),
            "перемотай вперёд на 20 секунд"
        );
        assert_eq!(
            normalize_music_control_command("отмотай на минуту", Some("промотай на минуту")),
            "перемотай вперёд на минуту"
        );
        assert_eq!(
            normalize_music_control_command("назад на 10 секунд", Some("перемотай назад на 10 секунд")),
            "назад на 10 секунд"
        );
        assert_eq!(
            normalize_music_control_command("отмотай на 10 секунд", Some("отмотай на 10 секунд")),
            "отмотай на 10 секунд"
        );
        assert_eq!(
            normalize_music_control_command("назад на 10 секунд", None),
            "назад на 10 секунд"
        );
    }

    #[test]
    fn normalize_play_music_preserves_playlist_and_liked_intents() {
        assert_eq!(
            normalize_play_music_query("В дорогу", Some("Джарвис, включи плейлист В дорогу")),
            "плейлист В дорогу"
        );
        assert_eq!(
            normalize_play_music_query("Кино", Some("включи плейлист Кино вперемешку")),
            "плейлист Кино вперемешку"
        );
        assert_eq!(
            normalize_play_music_query(
                "Елена Темникова - Моё любимое",
                Some("включи Елена Темникова Моё любимое")
            ),
            "Елена Темникова - Моё любимое"
        );
        assert_eq!(
            normalize_play_music_query("Rammstein Sonne", Some("включи плейлист В дорогу")),
            "Rammstein Sonne"
        );
        assert_eq!(
            normalize_play_music_query("музыка", Some("Джарвис, включи моё любимое")),
            "мои лайки"
        );
    }

    #[test]
    fn normalize_schedule_args_coerces_wakeup_timer_into_alarm() {
        let mut wake = json!({"action": "set_timer", "hours": 10});
        assert!(normalize_schedule_args(&mut wake, Some("Jarvis, разбуди меня через 10 часов.")));
        assert_eq!(wake["action"], "set_alarm");

        let mut timer = json!({"action": "set_timer", "hours": 10});
        assert!(!normalize_schedule_args(&mut timer, Some("поставь таймер на 10 часов")));
        assert_eq!(timer["action"], "set_timer");

        let mut labeled = json!({"action": "set_timer", "hours": 1, "label": "разбуди меня"});
        assert!(normalize_schedule_args(&mut labeled, None));
        assert_eq!(labeled["action"], "set_alarm");
    }
}

pub(crate) fn normalize_schedule_args(args: &mut Value, user_text: Option<&str>) -> bool {
    if args["action"].as_str() != Some("set_timer") {
        return false;
    }
    let label = args["label"].as_str().unwrap_or("");
    if crate::timers::wants_alarm_not_timer(label) || user_text.is_some_and(crate::timers::wants_alarm_not_timer) {
        args["action"] = json!("set_alarm");
        return true;
    }
    false
}
