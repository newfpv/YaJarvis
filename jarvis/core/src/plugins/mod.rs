//! Плагины. Лежат в <data>/plugins/<id>/, включённость и настройки — в <data>/plugins.json (0600).
//! Модули Rust включаются при сборке, Lua исполняется в песочнице внутри ядра.

pub mod access;
pub(crate) mod skills;
pub mod catalog;
mod notes;
pub mod card;
pub mod home_provider;
pub mod realtime;
pub mod types;
pub mod widget;
pub mod wake_access;
pub mod page;
pub mod dialog_access;
pub mod coresvc;
pub mod install;
mod builtin;
pub mod bridge;
mod system;
mod sources;
mod process;
mod llm_stream;
mod ring;
mod volume;
pub(crate) mod sync;
mod official;
pub(crate) mod modules;
#[cfg(feature = "native-plugins")]
mod native_addon;
#[cfg(feature = "lua")]
mod lua;
#[cfg(all(test, feature = "lua", unix))]
mod cleanup_tests;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    net::IpAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// Один замок на хранилища Lua-плагинов (`plugins-data/<id>.json`): их пишет плагин и стирает удаление.
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// Новейший протокол Rust-плагинов: 1 — запрос-ответ, 2 — двусторонний RPC (0.11.2+).
pub const PLUGIN_API: i64 = 2;

pub fn compiled_modules() -> Vec<String> { modules::manifests().into_iter().map(|m|m.id).collect() }

pub fn command_text(text: &str) -> String {
    let normalized = crate::fastcmd::norm_text(text);
    normalized
        .strip_prefix("джарвис ")
        .or_else(|| normalized.strip_prefix("jarvis "))
        .or_else(|| normalized.strip_prefix("алиса "))
        .unwrap_or(&normalized)
        .trim()
        .into()
}

pub fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    (2..=32).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub const CATEGORIES: &[(&str, &str, &str)] = &[
    ("assistant", "Ассистенты и голоса", "голосовые движки, нейросети, голоса"),
    ("home", "Умный дом", "свет, розетки, датчики, сценарии"),
    ("media", "Музыка и видео", "музыка, радио, подкасты, видео"),
    ("info", "Погода и справки", "погода, курсы, новости, транспорт"),
    ("productivity", "Дела и заметки", "списки, напоминания, календари, почта"),
    ("dev", "Кодинг и IT", "серверы, GitHub, мониторинг, сеть"),
    ("fun", "Игры и развлечения", "игры, шутки, викторины, случайности"),
    ("system", "Колонка и система", "подсветка, кнопки, слово активации, VPN"),
    ("other", "Другое", "всё, что не подошло выше"),
];

pub fn valid_category(id: &str) -> bool {
    CATEGORIES.iter().any(|c| c.0 == id)
}

pub fn categories_json() -> Value {
    CATEGORIES.iter().map(|c| json!({"id": c.0, "name": c.1, "hint": c.2})).collect()
}

/// Инструменты ядра: плагин не может их подменить.
pub const CORE_TOOLS: &[&str] = &[
    "smart_home", "play_music", "music_control", "alice_command", "recall_conversation", "edit_memory",
    // Старое имя остаётся зарезервированным для запросов из уже открытых сессий.
    "switch_profile", "review_current_wake", "not_for_me",
    "home_assistant", "xiaomi_home", "smart_life",
];

pub fn valid_tool_name(n: &str) -> bool {
    (1..=64).contains(&n.len()) && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') && !CORE_TOOLS.contains(&n)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingColumn {
    pub key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Setting {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
    /// Optional per-model descriptions for a shared Realtime profile field.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub model_hints: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub section: String,
    /// Соседние простые поля с одним `row` панель ставит в одну строку.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub row: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Подписи вариантов select: значение из `options` остаётся прежним.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub option_labels: BTreeMap<String, String>,
    /// Откуда панель берёт варианты для `text`: `wake_profiles`, `assistant_profiles` или `time`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub options_source: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub option_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<SettingColumn>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Setting>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub add_label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub item_label: String,
    /// `table`: ключ поля записи, по которому строки группируются в интерфейсе.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub group_by: String,
    /// `table`: название группы для записей с пустым значением `group_by`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub group_none_label: String,
    /// `table`: подпись кнопки создания группы.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub add_group_label: String,
    /// `table`: `false` — редактор записи в модальном окне (на мобильном — нижняя шторка); иначе — встроенная форма под строкой.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inline_editor: Option<bool>,
    /// `table`: переключатель слева от строки для bool-поля `enabled` (само поле скрыто в форме).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub row_toggle: bool,
    /// `table`: список записей прокручивается внутри ограниченной области.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub scroll: bool,
    /// Вложенное поле коллекции: не показывать в форме редактирования записи.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reorder: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    /// Поле только для чтения: панель показывает значение без возможности правки.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub readonly: bool,
    /// Разрешить сброс к явно заданному значению по умолчанию.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reset: bool,
    #[serde(skip_serializing_if="Vec::is_empty", deserialize_with = "conditions")]
    pub visible_if: Vec<Condition>,
    #[serde(skip_serializing_if="Vec::is_empty")]
    pub required_if: Vec<Condition>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    pub key: String,
    pub one_of: Vec<String>,
}

/// `visible_if` — список условий или короткая запись `"ключ"`: показать при включённом переключателе.
fn conditions<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Condition>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Rules { Switch(String), List(Vec<Condition>) }
    Ok(match Rules::deserialize(d)? {
        Rules::Switch(key) => vec![Condition { key, one_of: vec!["true".into()] }],
        Rules::List(rules) => rules,
    })
}

fn matches_all(rules: &[Condition], values: &Map<String, Value>) -> bool {
    rules.iter().all(|rule| {
        let is = |s: &str| rule.one_of.iter().any(|v| v == s);
        match values.get(&rule.key) {
            Some(Value::String(s)) => is(s),
            Some(Value::Bool(on)) => is(if *on { "true" } else { "false" }),
            None | Some(Value::Null) => is("false"), // переключатель ещё не трогали
            _ => false,
        }
    })
}

fn validate_candidate(fields: &[Setting], values: &Map<String, Value>) -> Result<(), String> {
    for s in fields {
        if s.readonly { continue; }
        // Keep legacy required fields as readiness hints, including explicit key removal.
        let required = (s.required && !s.visible_if.is_empty())
            || (!s.required_if.is_empty() && matches_all(&s.required_if, values));
        if required && matches_all(&s.visible_if, values)
            && values.get(&s.key).is_none_or(|v| match v {
                Value::Null => true,
                Value::String(text) => text.trim().is_empty(),
                Value::Array(rows) => rows.is_empty(),
                _ => false,
            }) {
            return Err(format!("Заполните поле «{}»", setting_title(s)));
        }
    }
    Ok(())
}

const MAX_SETTING_DEPTH: usize = 3;
const MAX_COLLECTION_ITEMS: usize = 200;
const MAX_COLLECTION_BYTES: usize = 256 * 1024;
const MAX_TEXT_SETTING_BYTES: usize = 64 * 1024;

fn valid_setting_key(key: &str) -> bool {
    (1..=64).contains(&key.len())
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

fn is_collection_kind(kind: &str) -> bool {
    matches!(kind, "table" | "repeater" | "sequence")
}

fn validate_settings(fields: &[Setting], depth: usize) -> Result<(), String> {
    if depth > MAX_SETTING_DEPTH {
        return Err(format!(
            "settings: глубина вложенности полей не должна превышать {MAX_SETTING_DEPTH}"
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for (index, s) in fields.iter().enumerate() {
        if !valid_setting_key(&s.key) {
            return Err(format!("settings: некорректный ключ поля «{}»", s.key));
        }
        if depth != 0 && !s.model_hints.is_empty() {
            return Err("model_hints доступен только для полей профиля Realtime".into());
        }
        for rules in [&s.visible_if, &s.required_if] {
            if rules.len()>3 { return Err("Слишком много условий".into()); }
            for (i,rule) in rules.iter().enumerate() {
                let controller = fields[..index].iter().find(|f| f.key == rule.key);
                if depth!=0 || rules[..i].iter().any(|r| r.key==rule.key)
                    || !(1..=16).contains(&rule.one_of.len())
                    || !controller.is_some_and(|f| match f.kind.as_str() {
                        "bool" => rule.one_of.iter().all(|v| v == "true" || v == "false"),
                        "select" => f.default.as_ref().and_then(Value::as_str).is_some_and(|d| f.options.iter().any(|o| o == d))
                            && rule.one_of.iter().all(|v| f.options.contains(v)),
                        _ => false,
                    }) {
                    return Err("Условие должно ссылаться на предыдущий переключатель или на варианты предыдущего поля select с default".into());
                }
            }
        }
        if !seen.insert(s.key.as_str()) {
            return Err(format!("settings: повторяющийся ключ «{}»", s.key));
        }
        if !s.row.is_empty() {
            let name = s.row.len() <= 32 && s.row.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'));
            let simple = matches!(s.kind.as_str(), "" | "text" | "select" | "bool" | "number");
            // Сколько полей этой строки стоят прямо перед этим полем.
            let run = fields[..index].iter().rev().take_while(|f| f.row == s.row).count();
            let apart = fields[..index - run].iter().any(|f| f.row == s.row);
            if depth != 0 || !name || !simple || run >= 4 || apart || (run > 0 && fields[index - 1].section != s.section) {
                return Err(format!(
                    "settings: «{}»: в одной строке (row) могут стоять только соседние простые поля, не больше четырёх",
                    s.key
                ));
            }
        }
        match s.kind.as_str() {
            "" | "text" | "bool" | "number" | "textarea" => {}
            "password" => {
                if depth > 0 {
                    return Err(format!(
                        "settings: «{}»: поле password внутри списка не поддерживается",
                        s.key
                    ));
                }
            }
            "select" => {}
            "range" => {
                if let Some(lo) = s.min
                    && !lo.is_finite()
                {
                    return Err(format!("settings: «{}»: некорректный min", s.key));
                }
                if let Some(hi) = s.max
                    && !hi.is_finite()
                {
                    return Err(format!("settings: «{}»: некорректный max", s.key));
                }
                if let (Some(lo), Some(hi)) = (s.min, s.max)
                    && hi <= lo
                {
                    return Err(format!("settings: «{}»: max должен быть больше min", s.key));
                }
                if let Some(st) = s.step
                    && (!st.is_finite() || st <= 0.0)
                {
                    return Err(format!("settings: «{}»: step должен быть > 0", s.key));
                }
            }
            kind if is_collection_kind(kind) => {
                if depth >= MAX_SETTING_DEPTH {
                    return Err(format!(
                        "settings: «{}»: глубина вложенности полей не должна превышать {MAX_SETTING_DEPTH}",
                        s.key
                    ));
                }
                if s.fields.is_empty() {
                    return Err(format!("settings: «{}» должен объявлять fields", s.key));
                }
                if s.max_items == Some(0) {
                    return Err(format!("settings: «{}»: max_items должен быть > 0", s.key));
                }
                if s.kind == "table" && !s.group_by.is_empty() {
                    let group_key = s.group_by.trim();
                    if s.group_by != group_key {
                        return Err(format!(
                            "settings: «{}»: group_by не должен содержать пробелы по краям",
                            s.key
                        ));
                    }
                    match s.fields.iter().find(|f| f.key == group_key) {
                        None => {
                            return Err(format!(
                                "settings: «{}»: group_by «{}» не найдено в fields",
                                s.key, group_key
                            ));
                        }
                        Some(field) if field.kind == "password" => {
                            return Err(format!("settings: «{}»: нельзя группировать по паролю", s.key));
                        }
                        Some(group_field) if is_collection_kind(&group_field.kind) => {
                            return Err(format!(
                                "settings: «{}»: group_by «{}» должно ссылаться на скалярное поле",
                                s.key, group_key
                            ));
                        }
                        Some(_) => {}
                    }
                }
                if s.kind == "table"
                    && s.row_toggle
                    && !s
                        .fields
                        .iter()
                        .any(|f| f.key == "enabled" && f.kind == "bool")
                {
                    return Err(format!(
                        "settings: «{}»: row_toggle требует поле enabled с типом bool",
                        s.key
                    ));
                }
                for col in &s.columns {
                    if !s.fields.iter().any(|f| f.key == col.key) {
                        return Err(format!(
                            "settings: «{}»: колонка «{}» не найдена в fields",
                            s.key, col.key
                        ));
                    }
                }
                validate_settings(&s.fields, depth + 1)?;
            }
            other => {
                return Err(format!("settings: «{}»: неизвестный тип «{other}»", s.key));
            }
        }
        if let Some(default) = &s.default
            && is_collection_kind(&s.kind)
        {
            validate_setting_value(s, default, depth)?;
        }
    }
    Ok(())
}

fn setting_title(s: &Setting) -> &str {
    if s.label.trim().is_empty() { &s.key } else { &s.label }
}

fn validate_setting_value(s: &Setting, v: &Value, depth: usize) -> Result<Value, String> {
    if depth > MAX_SETTING_DEPTH {
        return Err(format!(
            "«{}»: превышена глубина вложенности",
            setting_title(s)
        ));
    }
    match s.kind.as_str() {
        "select" => {
            if !s.options.is_empty()
                && !s.options.iter().any(|o| Some(o.as_str()) == v.as_str())
            {
                return Err(format!("«{}»: нет такого варианта", setting_title(s)));
            }
            Ok(v.clone())
        }
        "bool" => v
            .as_bool()
            .map(Value::Bool)
            .ok_or_else(|| format!("«{}»: ожидается логическое значение", setting_title(s))),
        "number" => {
            if v.is_null() || v.as_f64().is_some_and(f64::is_finite) {
                Ok(v.clone())
            } else {
                Err(format!("«{}»: ожидается число", setting_title(s)))
            }
        }
        "range" => {
            let num = v
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| format!("«{}»: ожидается число", setting_title(s)))?;
            let mut clamped = num;
            if let Some(lo) = s.min {
                clamped = clamped.max(lo);
            }
            if let Some(hi) = s.max {
                clamped = clamped.min(hi);
            }
            if clamped.fract() == 0.0 {
                Ok(json!(clamped as i64))
            } else {
                Ok(json!(clamped))
            }
        }
        kind if is_collection_kind(kind) => {
            let Some(arr) = v.as_array() else {
                return Err(format!("«{}»: ожидается массив записей", setting_title(s)));
            };
            let cap = s.max_items.unwrap_or(MAX_COLLECTION_ITEMS).min(MAX_COLLECTION_ITEMS);
            if arr.len() > cap {
                return Err(format!(
                    "«{}»: слишком много записей (максимум {cap})",
                    setting_title(s)
                ));
            }
            let mut rows = Vec::with_capacity(arr.len());
            for row in arr {
                let Some(map) = row.as_object() else {
                    return Err(format!(
                        "«{}»: каждая запись должна быть объектом",
                        setting_title(s)
                    ));
                };
                let mut out = map.clone();
                for sub in &s.fields {
                    if let Some(sub_val) = map.get(&sub.key) {
                        out.insert(sub.key.clone(), validate_setting_value(sub, sub_val, depth + 1)?);
                    }
                }
                rows.push(Value::Object(out));
            }
            let normalized = Value::Array(rows);
            if serde_json::to_vec(&normalized)
                .map_or(true, |b| b.len() > MAX_COLLECTION_BYTES)
            {
                return Err(format!(
                    "«{}»: превышен предельный размер списка настроек",
                    setting_title(s)
                ));
            }
            Ok(normalized)
        }
        "" | "text" | "textarea" => {
            if v.is_null() {
                return Ok(Value::String(String::new()));
            }
            let Some(text) = v.as_str() else {
                return Err(format!("«{}»: ожидается строка", setting_title(s)));
            };
            if text.len() > MAX_TEXT_SETTING_BYTES {
                return Err(format!("«{}»: слишком длинный текст", setting_title(s)));
            }
            Ok(Value::String(text.to_owned()))
        }
        _ => Ok(v.clone()),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Page {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub icon: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub group: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    #[serde(skip)]
    pub(crate) skills: Vec<std::sync::Arc<skills::Skill>>,
    /// A word already recognized by the station command spotter.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub wake_phrase: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command_prefixes: Vec<String>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub homepage: String,
    pub kind: String,
    pub main: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub arch: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub api: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub icon: String,
    pub category: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub provides: Vec<String>,
    /// Плагины, без которых этот работает не полностью: только подсказка и предупреждение в логе.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub depends: Vec<String>,
    /// Плагин принимает поток и не умеет искать музыку.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub music_receiver: bool,
    /// Что добавляет плагин (`types.rs`): по этому полю фильтрует каталог.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<Setting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realtime: Option<realtime::Catalogue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<card::CardAction>,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::settings::by_tree")]
    pub widgets: Vec<widget::WidgetSpec>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub min_core: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reboot_on_update: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<Page>,
    /// Плагин сам дополняет страницу своих настроек: варианты, подсказки, значения.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub live_page: bool,
    /// Права Lua-плагина (что ему можно): network, say, tools, commands…
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub network_allow: Vec<String>,
    /// Ключи текстовых настроек плагина без непустого default, значения которых содержат URL серверов.
    /// Для полных URL (`http`/`https`/`ws`/`wss`) добавляется только origin, для голого домена — только точный хост.
    /// Wildcard, CIDR и userinfo из настроек не принимаются.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub network_allow_from_settings: Vec<String>,
    /// Дополнительные корневые сертификаты для jarvis.fetch этого плагина. Пока только
    /// "russian_trusted" — корень Минцифры (GigaChat, Сбер, Госуслуги). Остальным плагинам и
    /// самому ядру он не доверяется.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tls_roots: Vec<String>,
    /// Плагин показывает собственные слайдеры громкости в плеере панели.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub volume_controls: bool,
}

/// Сколько удаление ждёт, пока плагин приберёт за собой: зависший плагин всё равно удалится.
const UNINSTALL_WAIT: Duration = Duration::from_secs(6);
/// Сколько сетевые плагины ждут сеть после включения. Дальше запускаются как есть.
const NETWORK_WAIT: Duration = Duration::from_secs(60);

/// Lua не отличает пустой список от пустого объекта: `required = {}` приходит как `{}`. Gemini из-за
/// одного такого инструмента отклоняет весь разговор («value at top-level must be a list»), поэтому
/// схемы плагинов приводим в порядок до отправки.
pub(crate) fn tidy_schema(schema: &mut Value) {
    let Some(map) = schema.as_object_mut() else { return };
    map.retain(|key, value| match key.as_str() {
        "required" => value.is_array(),
        "enum" | "anyOf" | "oneOf" | "allOf" | "prefixItems" => value.as_array().is_some_and(|list| !list.is_empty()),
        _ => true,
    });
    for (key, value) in map.iter_mut() {
        match key.as_str() {
            "properties" | "$defs" | "definitions" | "patternProperties" => {
                if !value.is_object() {
                    *value = json!({});
                }
                value.as_object_mut().into_iter().flat_map(|m| m.values_mut()).for_each(tidy_schema);
            }
            "anyOf" | "oneOf" | "allOf" | "prefixItems" => {
                value.as_array_mut().into_iter().flatten().for_each(tidy_schema);
            }
            "items" | "additionalProperties" | "not" => tidy_schema(value),
            _ => {}
        }
    }
}

/// Своя иконка плагина (#146) не больше этого.
pub const ICON_MAX: usize = 16 * 1024;

/// `icon` указывает на свой SVG в корне пакета: `имя.svg` (латиница, цифры, `-`, `_`).
pub fn icon_file(icon: &str) -> bool {
    icon.strip_suffix(".svg").is_some_and(|stem| {
        (1..=32).contains(&stem.len()) && stem.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    })
}

/// SVG без активного содержимого: без скриптов, обработчиков событий, вложенного HTML и внешних ссылок.
pub fn safe_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false };
    let low = text.to_ascii_lowercase();
    let head = low.trim_start_matches('\u{feff}').trim_start();
    if !(head.starts_with("<svg") || head.starts_with("<?xml")) || !low.contains("<svg") {
        return false;
    }
    const BANNED: &[&str] = &[
        "<script", "javascript:", "<foreignobject", "<iframe", "<object", "<embed", "<!entity", "<!doctype",
        "href=\"http", "href='http", "href=\"//", "href='//", "url(http", "url(//", "url(\"http", "url('http", "@import",
    ];
    if BANNED.iter().any(|b| low.contains(b)) {
        return false;
    }
    // Обработчики событий: on<буквы>= после пробела.
    let b = low.as_bytes();
    for i in 1..b.len().saturating_sub(2) {
        if b[i - 1].is_ascii_whitespace() && b[i] == b'o' && b[i + 1] == b'n' {
            let rest = &b[i + 2..];
            let letters = rest.iter().take_while(|c| c.is_ascii_lowercase()).count();
            let after = rest[letters..].iter().find(|c| !c.is_ascii_whitespace());
            if letters > 0 && after == Some(&b'=') {
                return false;
            }
        }
    }
    true
}

/// Корни, которые плагин может запросить в tls_roots.
pub const TLS_ROOTS: &[&str] = &["russian_trusted"];

fn is_zero(v: &i64) -> bool {
    *v == 0
}

/// Разбирает CIDR-правило `addr/prefix` (IPv4 или IPv6). None — не CIDR или синтаксис неверен.
fn parse_cidr(rule: &str) -> Option<(IpAddr, u8)> {
    let (addr, prefix) = rule.split_once('/')?;
    if addr.is_empty() || prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let addr: IpAddr = addr.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    let bits = match addr {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };
    (prefix <= bits).then_some((addr, prefix))
}

/// ip попадает в network/prefix; ручная маска, без зависимостей. Семейства не смешиваются.
fn ip_in_cidr(ip: IpAddr, network: IpAddr, prefix: u8) -> bool {
    match (ip, network) {
        (IpAddr::V4(ip), IpAddr::V4(net)) => {
            let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
            (u32::from(ip) & mask) == (u32::from(net) & mask)
        }
        (IpAddr::V6(ip), IpAddr::V6(net)) => {
            let mask = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix) };
            (u128::from(ip) & mask) == (u128::from(net) & mask)
        }
        _ => false,
    }
}

enum NetworkRule {
    Host(String),
    Origin(String),
    Suffix(String),
    Cidr(IpAddr, u8),
}

// Parse rules in exactly the same way when loading a manifest and checking a request.
fn network_rule(raw: &str) -> Option<NetworkRule> {
    let rule = raw.trim().to_ascii_lowercase();
    if rule.is_empty() || rule.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if let Some((addr, prefix)) = parse_cidr(&rule) {
        return Some(NetworkRule::Cidr(addr, prefix));
    }
    if let Some((scheme, authority)) = rule.split_once("://") {
        if !matches!(scheme, "http" | "https") || authority.is_empty()
            || authority.contains(['/', '\\', '@', '#', '?', '*', '%']) || authority.ends_with(':')
        {
            return None;
        }
        let url = reqwest::Url::parse(&rule).ok()?;
        return Some(NetworkRule::Origin(url.origin().ascii_serialization()));
    }
    let suffix = rule.strip_prefix("*.");
    let host = suffix.unwrap_or(&rule);
    if host.is_empty() || host.contains(['/', '\\', '@', '#', '?', '*', '%']) {
        return None;
    }
    if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
        return None;
    }
    let url = reqwest::Url::parse(&format!("https://{host}")).ok()?;
    let canonical = url.host_str()?;
    if canonical.split('.').any(|label| label.is_empty()) {
        return None;
    }
    if suffix.is_some() {
        canonical.parse::<IpAddr>().is_err().then(|| NetworkRule::Suffix(format!(".{canonical}")))
    } else {
        Some(NetworkRule::Host(canonical.into()))
    }
}

pub(crate) fn permitted_host(host: &str, origin: &str, allowed: &[String]) -> bool {
    let host = host.to_ascii_lowercase();
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>().ok();
    allowed.iter().filter_map(|raw| network_rule(raw)).any(|rule| match rule {
        NetworkRule::Host(name) => name == host,
        NetworkRule::Origin(name) => name.eq_ignore_ascii_case(origin),
        NetworkRule::Suffix(suffix) => ip.is_none() && host.ends_with(&suffix),
        NetworkRule::Cidr(network, prefix) => ip.is_some_and(|x| ip_in_cidr(x, network, prefix)),
    })
}

/// Хосты/origin'ы, полученные из настроек плагина из `network_allow_from_settings`.
/// Для URL с `://` разрешены только `http`/`https`/`ws`/`wss` без userinfo, и добавляется
/// строго origin (без расширения на голый домен и другие порты). Для записи без схемы
/// принимается только `NetworkRule::Host` (без wildcard и CIDR).
pub(crate) fn hosts_from_settings(
    settings: &serde_json::Map<String, serde_json::Value>,
    keys: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    for key in keys {
        let Some(value) = settings.get(key).and_then(|v| v.as_str()) else { continue };
        for part in value.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
            let part = part.trim();
            if part.is_empty() || part.contains('*') {
                continue;
            }
            let entry = if part.contains("://") {
                let Ok(mut url) = reqwest::Url::parse(part) else { continue };
                if !url.username().is_empty() || url.password().is_some() || url.host_str().is_none() {
                    continue;
                }
                match url.scheme() {
                    "http" | "https" => {}
                    "ws" => {
                        if url.set_scheme("http").is_err() { continue; }
                    }
                    "wss" => {
                        if url.set_scheme("https").is_err() { continue; }
                    }
                    _ => continue,
                }
                let origin = url.origin().ascii_serialization();
                if origin == "null" || network_rule(&origin).is_none() {
                    continue;
                }
                origin
            } else {
                match network_rule(part) {
                    Some(NetworkRule::Host(h)) => h,
                    _ => continue,
                }
            };
            if !out.iter().any(|r: &String| r.eq_ignore_ascii_case(&entry)) {
                out.push(entry);
            }
        }
    }
    out
}

pub(crate) fn effective_network_allow(
    static_rules: &[String],
    from_settings: &[String],
    settings: &serde_json::Map<String, serde_json::Value>,
) -> Vec<String> {
    let mut out = static_rules.to_vec();
    for host in hosts_from_settings(settings, from_settings) {
        if !out.iter().any(|r| r.eq_ignore_ascii_case(&host)) {
            out.push(host);
        }
    }
    out
}

impl Manifest {
    fn supports_streaming_stt(&self) -> bool {
        self.kind == "rust" && self.api == 2 && self.provides("stt")
            && self.provides(jarvis_plugin_sdk::streaming_stt::CAPABILITY)
    }

    pub fn provides(&self, cap: &str) -> bool {
        self.provides.iter().any(|c| c == cap)
    }

    pub fn validate(&self) -> Result<(), String> {
        let integ = ["homeassistant", "xiaomi", "smartlife", "yandexhome"];
        if !valid_id(&self.id) {
            return Err("id плагина: латиница в нижнем регистре, цифры и дефис, 2–32 символа".into());
        }
        card::validate(&self.actions)?;
        home_provider::validate_manifest(self)?;
        widget::validate(&self.widgets)?;
        validate_settings(&self.settings, 0)?;
        if self.provides("llm_chatgpt") && (self.kind != "rust" || self.api != 2 || !self.provides("llm")
            || !self.settings.iter().any(|f| f.key == "use_chatgpt" && f.kind == "bool" && f.default == Some(Value::Bool(false))))
        {
            return Err("Для llm_chatgpt нужен Rust-плагин API 2 с llm и выключенным по умолчанию переключателем use_chatgpt".into());
        }
        self.validate_realtime()?;
        if self.name.trim().is_empty() {
            return Err("у плагина нет name".into());
        }
        if !["lua", "module", "rust"].contains(&self.kind.as_str()) {
            return Err(if matches!(self.kind.as_str(), "js" | "native") {
                "Это пакет для старого ядра. Возьмите Lua-версию плагина или установите Rust-модуль из каталога"
            } else {
                "В plugin.json укажите kind: lua или kind: rust"
            }.into());
        }
        if !self.wake_phrase.is_empty() {
            if self.wake_phrase.chars().count() > 48 || !self.wake_phrase.chars().any(char::is_alphabetic)
                || self.wake_phrase != crate::fastcmd::norm_text(&self.wake_phrase)
                || matches!(self.wake_phrase.as_str(), "джарвис" | "алиса")
            {
                return Err("wake_phrase должна содержать слово и совпадать с нормализованной фразой (до 48 знаков)".into());
            }
        }
        if self.command_prefixes.len() > 32 || self.command_prefixes.iter().any(|prefix|
            prefix.is_empty() || prefix.chars().count() > 64 || !prefix.chars().any(char::is_alphabetic)
            || *prefix != crate::fastcmd::norm_text(prefix)) {
            return Err("command_prefixes допускает до 32 нормализованных фраз длиной до 64 знаков".into());
        }
        if !valid_category(&self.category) {
            let ids: Vec<_> = CATEGORIES.iter().map(|c| c.0).collect();
            return Err(format!("category плагина — одна из: {}", ids.join(", ")));
        }
        self.validate_types()?;
        let official_rust_ok = self.kind == "rust"
            && (modules::official_rust(&self.id) || modules::official_lua_service(&self.id))
            && self.provides == [self.id.clone()];
        let official_lua_ok = self.kind == "lua"
            && modules::official_lua_service(&self.id)
            && self.provides == [self.id.clone()];
        if self.kind != "module"
            && (self.provides("vpn") || integ.iter().any(|c| self.provides(c)))
            && !(official_rust_ok || official_lua_ok)
        {
            return Err("Для этого подключения требуется официальный плагин".into());
        }
        if self.icon.ends_with(".svg") && !icon_file(&self.icon) {
            return Err("icon: имя встроенной иконки или свой файл вида icon.svg в корне пакета".into());
        }
        if self.main.is_empty() || self.main.contains("..") || self.main.starts_with('/') || self.main.contains('\\') {
            return Err("main плагина — имя файла внутри архива".into());
        }
        if self.kind == "rust" && (!cfg!(target_os = "linux") || self.arch != arch()
            || !(1..=PLUGIN_API).contains(&self.api) || self.main.contains('/')
            || matches!(self.main.as_str(), "data" | "data.json" | "plugin.json" | ".")
            || !self.main.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)))
        {
            return Err("Для Rust-пакета нужны подходящая архитектура, api: 1 или 2 и имя бинарника в корне ZIP".into());
        }
        if self.provides("llm_stream") && (self.kind != "rust" || self.api != 2 || !self.provides("llm")) {
            return Err("Для llm_stream нужен Rust-плагин с API 2 и поддержкой llm".into());
        }
        if self.provides(jarvis_plugin_sdk::streaming_stt::CAPABILITY)
            && !self.supports_streaming_stt()
        {
            return Err("Для stt_stream нужен Rust-плагин с API 2 и поддержкой stt".into());
        }
        if self.volume_controls && (self.kind != "rust" || self.api != 2) {
            return Err("volume_controls допустим только для Rust-плагина с api: 2".into());
        }
        if self.provides("realtime")
            && (self.kind != "rust" || self.api != 2 || crate::plugin_voice::RESERVED.contains(&self.id.as_str()))
        {
            return Err("Realtime-провайдер — Rust-плагин с api: 2 и собственным id".into());
        }
        if (self.provides(crate::audio_tap::CAPABILITY_TAP)
            || self.provides(crate::audio_tap::CAPABILITY_OUTPUTS))
            && (self.kind != "rust" || self.api != 2)
        {
            return Err("audio_tap и audio_outputs — Rust-плагин с api: 2".into());
        }
        if self.kind == "module" && (self.id != self.main || self.provides != [self.main.clone()]) {
            return Err("Манифест встроенного модуля должен указывать его собственные id, main и provides".into());
        }
        if let Some(root) = self.tls_roots.iter().find(|r| !TLS_ROOTS.contains(&r.as_str())) {
            return Err(format!("tls_roots: неизвестный корень «{root}», доступен только russian_trusted"));
        }
        if let Some(rule) = self.network_allow.iter().find(|r| network_rule(r.as_str()).is_none()) {
            return Err(format!("network_allow: некорректное правило «{rule}» — нужен хост, origin, *.домен или CIDR"));
        }
        for key in &self.network_allow_from_settings {
            let Some(setting) = self.settings.iter().find(|s| s.key == *key) else {
                return Err(format!("network_allow_from_settings: нет настройки «{key}»"));
            };
            if setting.kind != "text" {
                return Err(format!("network_allow_from_settings: настройка «{key}» должна иметь тип text"));
            }
            if setting.default.as_ref().and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty()) {
                return Err(format!("network_allow_from_settings: у настройки «{key}» не должно быть default — фиксированный адрес укажите в network_allow"));
            }
        }
        if self.api > PLUGIN_API {
            return Err(format!("плагин написан под API {}, а этот Джарвис знает {PLUGIN_API} — обновите Джарвиса", self.api));
        }
        Ok(())
    }

    pub fn needs_newer_core(&self) -> bool {
        let v = crate::version();
        !self.min_core.is_empty() && v != "dev" && newer(&self.min_core, v)
    }
}

/// a новее b (0.9.10 > 0.9.9; хвост «-rs» и т.п. не считается).
pub fn newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim_start_matches('v').split(['-', '+']).next().unwrap_or("").split('.').map(|x| x.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parse(a), parse(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginState {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dialog_memory_allowed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dialog_tools_allowed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dialog_capture_allowed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dialog_prompt_allowed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dialog_start_allowed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_access: Option<wake_access::Grant>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub approved_prefixes: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
    pub enabled: bool,
    pub source: String,
    pub official: bool,
    pub installed_at: String,
    /// Ночью ставить новые версии этого плагина сообщества. Официальные обновляет общая настройка.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_update: bool,
    /// Что решить владельцу: новая версия просит больше доступа.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub access_note: String,
    /// Статус проверки целостности установленного пакета: "official", "sha256sums", "github_digest", "none".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verified: String,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub settings: Map<String, Value>,
}

impl Default for PluginState {
    fn default() -> Self {
        PluginState { dialog_memory_allowed: false, dialog_tools_allowed: false, dialog_capture_allowed: false, dialog_prompt_allowed: false, dialog_start_allowed: false, approved_prefixes: Vec::new(), wake_access: None, removed: false, enabled: true, source: "file".into(), official: false, installed_at: now_rfc3339(), auto_update: false, access_note: String::new(), verified: String::new(), settings: Map::new() }
    }
}

pub fn now_rfc3339() -> String {
    jiff::Timestamp::now().to_string()
}

pub struct Rephrase {
    pub prompt: String,
    pub text: String,
    pub profile: Option<String>,
    pub use_persona: bool,
}

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    Handled(String),
    Passthrough,
    None,
}

impl CommandOutcome {
    pub fn into_option(self) -> Option<String> {
        match self {
            Self::Handled(answer) => Some(answer),
            Self::Passthrough | Self::None => None,
        }
    }
}

fn parse_command_value(value: Value) -> CommandOutcome {
    match value {
        Value::String(s) => CommandOutcome::Handled(s),
        v if v["handled"].as_bool() == Some(true) => {
            CommandOutcome::Handled(v["answer"].as_str().unwrap_or("").into())
        }
        v if v["passthrough"].as_bool() == Some(true) => CommandOutcome::Passthrough,
        _ => CommandOutcome::None,
    }
}

/// Отложенное уведомление плагина (`jarvis.notify`, RPC `notify.add`), доступно с 0.11.10.
pub enum Note<'a> {
    Add { text: &'a str, key: Option<&'a str>, ttl_s: Option<i64> },
    Cancel(&'a str),
    /// Плагин удалён.
    Forget,
}

#[cfg(feature = "lua")]
type StationDiagnostics = dyn Fn(&str, Option<&str>, Option<u32>) -> Result<Value, &'static str> + Send + Sync;

/// Что ядро даёт плагинам.
pub struct Hooks {
    #[cfg(feature = "lua")]
    pub station_diagnostics: Box<StationDiagnostics>,
    pub network: Box<dyn Fn(&str) -> Value + Send + Sync>,
    /// Сервисы ядра для плагина: (id, method, params) → ответ.
    pub request: Box<dyn Fn(String, String, Value) -> BoxFut<Result<Value, String>> + Send + Sync>,
    /// Событие плагина; "exit" — процесс завершился.
    pub event: Box<dyn Fn(&Manifest, &str, Value) + Send + Sync>,
    pub say: Box<dyn Fn(String) + Send + Sync>,
    /// Уведомления плагина до вопроса «что нового»: (id, имя из манифеста, что сделать).
    /// Add: `true` — запись новая; Cancel и Forget: `true` — что-то убрали. Ошибка — короткая причина.
    pub notify: Box<dyn Fn(&str, &str, Note<'_>) -> Result<bool, &'static str> + Send + Sync>,
    /// `dialog.announce` и `dialog.cancel_announcement`.
    pub announce: Box<dyn Fn(Value) -> BoxFut<Result<Value, String>> + Send + Sync>,
    /// Послушать ответ на объявление плагина (id плагина, необязательный id ассистента). `false`: сейчас нельзя.
    pub listen: Box<dyn Fn(&str, Option<&str>) -> Result<bool, String> + Send + Sync>,
    /// Один запрос к текстовой модели без истории и инструментов.
    pub rephrase: Box<dyn Fn(Rephrase) -> BoxFut<Result<String, String>> + Send + Sync>,
    /// Закончить текущий разговор с ассистентом (`true`: сразу). false, если разговора нет.
    pub dialog_close: Box<dyn Fn(&str, bool) -> bool + Send + Sync>,
    /// Сыграть звук из плагина. Ошибка — почему сейчас нельзя.
    pub sound: Box<dyn Fn(&str, Vec<u8>) -> Result<(), &'static str> + Send + Sync>,
    /// Идёт ли сейчас разговор с ассистентом.
    pub dialog_active: Box<dyn Fn() -> bool + Send + Sync>,
    /// Начать разговор с первой реплики плагина (id, текст, необязательные инструкции). При отказе вернуть причину.
    pub dialog_start: Box<dyn Fn(&str, &str, Option<&str>, dialog_access::PromptOptions, Option<&Value>) -> Result<(), &'static str> + Send + Sync>,
    /// Добавить в ленту чата запись от плагина (id, имя, метка, текст) без истории и памяти LLM.
    pub journal_append: Box<dyn Fn(&str, &str, &str, &str) -> Result<i64, String> + Send + Sync>,
    pub alice: Box<dyn Fn(String, bool) -> BoxFut<bool> + Send + Sync>,
    pub info: Box<dyn Fn() -> Value + Send + Sync>,
    /// Минимальный список ассистентов (`id`, `name`, `active`) без ключей и текстов характеров.
    pub profiles: Box<dyn Fn() -> Vec<Value> + Send + Sync>,
    pub ask: Box<dyn Fn(String, String, bool) -> BoxFut<Result<String, String>> + Send + Sync>,
    pub transcribe: Box<dyn Fn(String, String, Option<String>) -> BoxFut<Result<String, String>> + Send + Sync>,
    /// Подать кадр PCM (16 кГц моно s16le) с внешнего микрофона.
    pub feed_mic: Box<dyn Fn(Vec<i16>) + Send + Sync>,
    /// Управление воспроизведением с пульта аудиомоста.
    pub tap_media: Box<dyn Fn(&str) + Send + Sync>,
    pub mdns: Option<Arc<crate::mdns::MdnsResponder>>,
    pub system_volume: Box<dyn Fn(crate::speakervol::plugin::Request) -> Result<crate::speakervol::plugin::State, String> + Send + Sync>,
    pub share_volume: Box<dyn Fn(i64) + Send + Sync>,
    pub source_status: Box<dyn Fn() -> Value + Send + Sync>,
}

impl Default for Hooks {
    fn default() -> Self {
        Hooks {
            #[cfg(feature = "lua")]
            station_diagnostics: Box::new(|_, _, _| Err("Диагностика станции недоступна")),
            network: Box::new(|_| json!({})),
            request: Box::new(|_, _, _| Box::pin(async { Err("метод ядра недоступен".to_string()) })),
            event: Box::new(|_, _, _| {}),
            say: Box::new(|_| {}),
            notify: Box::new(|_, _, _| Err("unavailable")),
            announce: Box::new(|_| Box::pin(async { Err("Озвучка недоступна".into()) })),
            listen: Box::new(|_, _| Ok(false)),
            rephrase: Box::new(|_| Box::pin(async { Err("Модель недоступна".into()) })),
            dialog_close: Box::new(|_, _| false),
            sound: Box::new(|_, _| Err("busy")),
            dialog_active: Box::new(|| false),
            dialog_start: Box::new(|_, _, _, _, _| Err("unavailable")),
            journal_append: Box::new(|_, _, _, _| Err("Журнал недоступен".into())),
            alice: Box::new(|_, _| Box::pin(async { false })),
            info: Box::new(|| json!({})),
            profiles: Box::new(Vec::new),
            ask: Box::new(|_, _, _| Box::pin(async { Err("Запросы к ассистенту недоступны".to_string()) })),
            transcribe: Box::new(|_, _, _| Box::pin(async { Err("Распознавание речи недоступно".to_string()) })),
            feed_mic: Box::new(|_| {}),
            tap_media: Box::new(|_| {}),
            mdns: None,
            system_volume: Box::new(|_| Err("Громкость колонки недоступна".into())),
            share_volume: Box::new(|_| {}),
            source_status: Box::new(|| json!({})),
        }
    }
}

#[derive(Clone)]
pub enum Runtime {
    Builtin(Arc<builtin::Builtin>),
    Official(Arc<official::Official>),
    Process(Arc<process::Process>),
    #[cfg(feature = "native-plugins")]
    Native(Arc<native_addon::Native>),
    #[cfg(feature = "lua")]
    Lua(Arc<lua::Script>),
}

impl Runtime {
    pub fn tools(&self) -> Vec<Value> {
        match self {
            Runtime::Builtin(_) | Runtime::Official(_) => vec![],
            Runtime::Process(n) => n.tools(),
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.tools(),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.tools(),
        }
    }
    pub async fn call_tool(&self, name: &str, args: &str, speaker: Option<&crate::bio::SpeakerMatch>, turn: Option<&crate::session::UserTurnSnapshot>) -> Option<String> {
        match self {
            Runtime::Builtin(_) | Runtime::Official(_) => None,
            Runtime::Process(n) => n.call_tool(name, args, speaker, turn).await,
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.call_tool(name, args).await,
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.call_tool(name, args, speaker).await,
        }
    }
    /// Инструмент со структурным ответом для другого плагина. `ctx`: `{caller, request_id}`.
    /// None — у этого исполнителя такого инструмента нет.
    pub async fn call_tool_value(
        &self,
        name: &str,
        args: Value,
        ctx: Value,
        timeout: Duration,
    ) -> Option<Result<Value, bridge::CallError>> {
        if !self.tools().iter().any(|t| t["name"] == name) {
            return None;
        }
        let params = json!({"name": name, "arguments": args.clone(), "caller": ctx["caller"], "request_id": ctx["request_id"]});
        let out = match self {
            Runtime::Builtin(_) | Runtime::Official(_) => return None,
            Runtime::Process(n) => n.request("tool", params, timeout).await,
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.request("tool", params, timeout).await,
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.call_tool_ctx(name, args, ctx, timeout).await,
        };
        Some(out.map_err(bridge::CallError::from_runtime))
    }
    pub async fn command_outcome(&self, text: &str) -> CommandOutcome {
        match self {
            Runtime::Builtin(_) | Runtime::Official(_) => CommandOutcome::None,
            Runtime::Process(n) => n
                .request("command", command_text(text).into(), Duration::from_secs(2))
                .await
                .map(parse_command_value)
                .unwrap_or(CommandOutcome::None),
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n
                .request("command", command_text(text).into(), Duration::from_secs(2))
                .await
                .map(parse_command_value)
                .unwrap_or(CommandOutcome::None),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.command_outcome(text).await,
        }
    }
    pub async fn command(&self, text: &str) -> Option<String> {
        self.command_outcome(text).await.into_option()
    }
    /// Как command_outcome, плюс `state` из ответа: музыкальный плагин сообщает, что включил сам (#58).
    pub async fn command_outcome_state(&self, text: &str) -> (CommandOutcome, Option<Value>) {
        self.command_outcome_state_with_speaker(text, None).await
    }
    pub async fn command_outcome_state_with_speaker(
        &self,
        text: &str,
        speaker: Option<&crate::bio::SpeakerMatch>,
    ) -> (CommandOutcome, Option<Value>) {
        let raw = match self {
            Runtime::Process(n) => n.request("command", command_text(text).into(), Duration::from_secs(2)).await.ok(),
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.request("command", command_text(text).into(), Duration::from_secs(2)).await.ok(),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => return (n.command_outcome_with_speaker(text, speaker).await, None),
            _ => return (self.command_outcome(text).await, None),
        };
        match raw {
            Some(v) => {
                let state = v.get("state").filter(|s| s.is_object()).cloned();
                (parse_command_value(v), state)
            }
            None => (CommandOutcome::None, None),
        }
    }
    pub fn configure(&self, settings: Map<String, Value>) {
        match self {
            Runtime::Builtin(_) => {},
            Runtime::Official(n) => n.configure(settings),
            Runtime::Process(n) => n.configure(settings),
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.configure(settings),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.configure(settings),
        }
    }
    pub fn emit_event(&self, payload: &Value) {
        match self {
            Runtime::Process(n) => n.emit_event(payload.clone()),
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.emit_event(payload.clone()),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.emit_event(payload.clone()),
            Runtime::Builtin(_) | Runtime::Official(_) => {}
        }
    }
    /// Событие системного API для Rust-плагина `api: 2` (без ожидания ответа).
    pub fn push_event(&self, method: &'static str, params: Value) {
        match self {
            Runtime::Process(n) => n.push_event(method, params),
            Runtime::Official(n) => n.push_event(method, params),
            _ => {}
        }
    }
    pub fn status(&self) -> String {
        match self {
            Runtime::Builtin(_) => "Встроен в ядро".into(),
            Runtime::Official(n) => if n.running() { "Официальный Rust-плагин".into() } else { "Процесс Rust-плагина завершился".into() },
            Runtime::Process(n) => if n.running() { "Rust-пакет".into() } else { "Процесс Rust-пакета завершился".into() },
            #[cfg(feature = "native-plugins")]
            Runtime::Native(_) => "Нативное расширение Rust".into(),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.status(),
        }
    }
    pub async fn stop(&self) {
        match self {
            Runtime::Builtin(b) => b.stop().await,
            Runtime::Official(n) => n.stop().await,
            Runtime::Process(n) => n.stop().await,
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.stop(),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.stop().await,
        }
    }
    /// Сказать плагину, что его сейчас удалят. Старые Rust-плагины (`api: 1`) этого вызова не знают.
    pub async fn uninstall(&self, api: i64) -> Result<(), String> {
        match self {
            Self::Process(n) if api >= 2 => n.request("uninstall", Value::Null, UNINSTALL_WAIT).await.map(|_| ()),
            Self::Official(n) if api >= 2 => n.request("uninstall", Value::Null, UNINSTALL_WAIT).await.map(|_| ()),
            #[cfg(feature = "lua")]
            Self::Lua(n) => n.uninstall().await.map(|_| ()),
            _ => Ok(()),
        }
    }
    pub async fn request(&self, method:&str, params:Value, timeout:Duration)->Result<Value,String> {
        match self {
            Self::Builtin(b)=>b.request(method,params,timeout).await,
            Self::Official(n)=>n.request(method,params,timeout).await,
            Self::Process(n)=>n.request(method,params,timeout).await,
            #[cfg(feature = "native-plugins")]
            Self::Native(n)=>n.request(method,params,timeout).await,
            #[cfg(feature="lua")]
            Self::Lua(s) if method == "voice.command" => s.voice_command(params, timeout).await,
            #[cfg(feature="lua")]
            Self::Lua(s) if s.supports_service() => s.service(method, params, timeout).await,
            #[cfg(feature="lua")]
            Self::Lua(s) if method == "music" && s.supports_music() => s.music(params, timeout).await,
            #[cfg(feature="lua")]
            Self::Lua(s) if method == "volume" && s.supports_music() => {
                s.music_volume(params).await.map(|()| Value::Null)
            }
            #[cfg(feature="lua")]
            Self::Lua(_)=>Err("Lua-плагин не является провайдером подключения".into()),
        }
    }
    /// Речь Gemini по мере готовности. Умеет только встроенный провайдер.
    pub async fn speak(&self, params: Value, timeout: Duration, sound: impl FnMut(Vec<u8>) + Send) -> Result<(), String> {
        match self {
            Self::Builtin(b) => b.speak(params, timeout, sound).await,
            _ => Err("Провайдер не отдаёт речь потоком".into()),
        }
    }
    /// Потоковое WebSocket-распознавание речи (`elevenlabs`, `gemini`). Умеет только встроенный провайдер.
    pub async fn stt_socket(&self, key: &str, model: &str, language: &str, keyterms: &[String], timeout: Duration) -> Result<jarvis_cloud::Socket, String> {
        match self {
            Self::Builtin(b) => b.stt_socket(key, model, language, keyterms, timeout).await,
            _ => Err("Провайдер не поддерживает потоковое распознавание".into()),
        }
    }
    /// Потоковый запрос к встроенному LLM-провайдеру; для внешних процессов/Lua работает как обычный `request`.
    pub async fn request_stream(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        on_delta: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> Result<Value, String> {
        match self {
            Self::Builtin(b) => b.request_stream(method, params, timeout, on_delta).await,
            _ => self.request(method, params, timeout).await,
        }
    }
    /// Потоковый TTS-ответ (PCM 24 кГц) для встроенных провайдеров (`openai`, `elevenlabs`).
    pub async fn tts_stream(
        &self,
        params: Value,
        timeout: Duration,
    ) -> Result<Option<(reqwest::Response, usize)>, String> {
        match self {
            Self::Builtin(b) => b.tts_stream(params, timeout).await,
            _ => Ok(None),
        }
    }
    pub async fn notify(&self, method:&str, params:Value)->Result<(),String> {
        match self {
            _=>self.request(method,params,Duration::from_secs(3)).await.map(|_|()),
        }
    }

    fn supports_music(&self, manifest: &Manifest) -> bool {
        match self {
            Self::Builtin(_) => manifest.provides("youtube") || manifest.provides("music"),
            Self::Official(n) => {
                n.running() && (manifest.provides("youtube") || manifest.provides("music"))
            }
            Self::Process(n) => n.supports_music(),
            #[cfg(feature = "native-plugins")]
            Self::Native(n) => n.supports_music(),
            #[cfg(feature = "lua")]
            Self::Lua(s) => s.supports_music(),
        }
    }

    fn pushes_music_state(&self) -> bool {
        matches!(self, Self::Official(_) | Self::Builtin(_))
    }

    fn supports_chat(&self) -> bool {
        match self {
            Runtime::Process(n) => n.supports_chat(),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.supports_chat(),
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.supports_chat(),
            _ => false,
        }
    }

    fn supports_stt(&self) -> bool {
        match self {
            Runtime::Process(n) => n.supports_stt(),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.supports_stt(),
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.supports_stt(),
            _ => false,
        }
    }

    fn supports_tts(&self) -> bool {
        match self {
            Runtime::Process(n) => n.supports_tts(),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.supports_tts(),
            #[cfg(feature = "native-plugins")]
            Runtime::Native(n) => n.supports_tts(),
            _ => false,
        }
    }

    fn running(&self) -> bool {
        match self {
            Runtime::Builtin(_) => true,
            Runtime::Process(n) => n.running(),
            Runtime::Official(n) => n.running(),
            #[cfg(feature = "lua")]
            Runtime::Lua(n) => n.running(),
            #[cfg(feature = "native-plugins")]
            _ => true,
        }
    }

    pub fn is_service(&self) -> bool {
        match self {
            Self::Builtin(_) => true,
            Self::Official(n) => n.running(),
            #[cfg(feature = "lua")]
            Self::Lua(s) => s.supports_service(),
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct MusicProvider {
    pub id: String,
    pub name: String,
    pub runtime: Runtime,
    pub pushes_state: bool,
    /// Обязательные настройки (вход, токен) заполнены.
    pub ready: bool,
    /// Пассивный приёмник (`music_receiver: true`):
    /// не показывается в списке плееров и не выбирается по умолчанию, но работает при активном потоке.
    pub hidden: bool,
}

pub struct Plugin {
    pub manifest: Manifest,
    pub dir: PathBuf,
    pub rt: Option<Runtime>,
    pub err: String,
}

#[derive(Default)]
pub struct Inner {
    capture: Option<Arc<dialog_access::CaptureLease>>,
    pub plugins: BTreeMap<String, Plugin>,
    pub state: BTreeMap<String, PluginState>,
}

pub struct Host {
    pub data_dir: PathBuf,
    pub hooks: Hooks,
    system: system::System,
    sources: sources::Registry,
    pub inner: Mutex<Inner>,
    install_lock: tokio::sync::Mutex<()>,
    /// Архив, который ждёт согласия владельца: его SHA-256, чей он и статус проверки целостности.
    waiting: Mutex<Option<(String, (String, String), Option<access::Integrity>)>>,
    pub catalog: catalog::Cache,
    wake_training_cached: AtomicBool,
    pub(crate) wake_access_active: AtomicBool,
    self_weak: std::sync::OnceLock<std::sync::Weak<Host>>,
    builtins: Mutex<BTreeMap<String, Arc<builtin::Builtin>>>,
    tts_clients: Mutex<BTreeMap<String, (Value, reqwest::Client)>>,
    tts_stream_plugins: Mutex<std::collections::BTreeSet<String>>,
    yandex_accounts: Mutex<Option<Value>>,
    /// Плагин VPN запустился или остановился: адрес туннеля уже другой.
    pub(crate) vpn_changed: tokio::sync::Notify,
    volume_cache: tokio::sync::Mutex<volume::Cache>,
}

/// Открытый потоковый HTTP-ответ TTS-плагина (PCM или WAV).
pub struct PluginTtsStream {
    pub response: reqwest::Response,
    pub rate: usize,
    pub format: crate::tts_stream::PcmFormat,
}

/// Ошибка открытия потокового TTS-запроса от плагина.
pub enum PluginTtsOpenError {
    /// Сервер ответил HTTP-ошибкой до начала звука (плагин может переключить ключ/модель через fallback).
    HttpStatus { status: u16, message: String },
    /// Сетевая, политическая (`network_allow`) или форматная ошибка.
    Other(String),
}

impl PluginTtsOpenError {
    pub fn into_message(self) -> String {
        match self {
            Self::HttpStatus { message, .. } | Self::Other(message) => message,
        }
    }
}

/// Аккаунты Яндекс Музыки, как их видит плагин.
pub enum YandexAccounts {
    Known(Value),
    /// Плагин занят (например, грузит трек), а список ещё ни разу не приходил.
    Busy,
    /// Плагина нет или его версия хранит один вход в настройках.
    Single,
}

pub fn arch() -> &'static str {
    if cfg!(target_arch = "arm") { "armv7" } else if cfg!(target_arch = "aarch64") { "arm64" } else { std::env::consts::ARCH }
}

impl Inner {
    pub fn state_mut(&mut self, id: &str) -> &mut PluginState {
        self.state.entry(id.to_string()).or_default()
    }

    /// Значения настроек плагина с умолчаниями из манифеста.
    pub fn settings_of(&mut self, id: &str) -> Map<String, Value> {
        let mut out = Map::new();
        if let Some(p) = self.plugins.get(id) {
            for s in &p.manifest.settings {
                if let Some(d) = &s.default {
                    out.insert(s.key.clone(), d.clone());
                }
            }
        }
        for (k, v) in &self.state_mut(id).settings {
            out.insert(k.clone(), v.clone());
        }
        out
    }
}

impl Host {
    pub async fn install_module(self:&Arc<Self>,id:&str)->Result<Manifest,String> {
        let raw=modules::archive(id)?;
        self.install(&raw,"core",true).await.map(|result| result.manifest)
    }
    pub fn new(data_dir: PathBuf, hooks: Hooks) -> Arc<Host> {
        let host = Arc::new(Host {
            data_dir,
            hooks,
            system: Default::default(),
            sources: Default::default(),
            inner: Mutex::default(),
            install_lock: tokio::sync::Mutex::new(()),
            waiting: Mutex::default(),
            catalog: catalog::Cache::default(),
            wake_training_cached: AtomicBool::new(false),
            wake_access_active: AtomicBool::new(false),
            self_weak: std::sync::OnceLock::new(),
            builtins: Mutex::default(),
            tts_clients: Mutex::default(),
            tts_stream_plugins: Mutex::default(),
            yandex_accounts: Mutex::default(),
            vpn_changed: tokio::sync::Notify::new(),
            volume_cache: tokio::sync::Mutex::default(),
        });
        let _ = host.self_weak.set(Arc::downgrade(&host));
        host
    }

    /// Lua-плагин выполняет запросы по одному. Пока он занят, отдаём прошлый список —
    /// панель и начало разговора не ждут загрузку трека.
    pub async fn yandex_accounts(&self, wait: Duration) -> YandexAccounts {
        let Some(plugin) = self.music_provider("yandex-music") else { return YandexAccounts::Single };
        let request = plugin.runtime.request("music", json!({"op": "accounts_list", "args": {}}), Duration::from_secs(10));
        match tokio::time::timeout(wait, request).await {
            Ok(Ok(reply)) if reply["value"]["accounts"].is_array() => {
                let list = reply["value"].clone();
                *self.yandex_accounts.lock().unwrap() = Some(list.clone());
                YandexAccounts::Known(list)
            }
            Ok(Err(error)) if error.contains("занят") => self.last_yandex_accounts(),
            Err(_) => self.last_yandex_accounts(),
            Ok(_) => {
                *self.yandex_accounts.lock().unwrap() = None;
                YandexAccounts::Single
            }
        }
    }

    pub(super) fn last_yandex_accounts(&self) -> YandexAccounts {
        self.yandex_accounts.lock().unwrap().clone().map_or(YandexAccounts::Busy, YandexAccounts::Known)
    }

    fn builtin_provider(&self, id: &str) -> Result<Runtime, String> {
        if let Some(existing) = self.builtins.lock().unwrap().get(id).cloned() {
            return Ok(Runtime::Builtin(existing));
        }
        let weak = self.self_weak.get().cloned().ok_or("Ядро не инициализировано")?;
        let created = builtin::Builtin::start(id, weak)?;
        let mut builtins = self.builtins.lock().unwrap();
        let entry = builtins.entry(id.to_owned()).or_insert(created).clone();
        Ok(Runtime::Builtin(entry))
    }

    pub(crate) fn sync_wake_training(&self, g: &Inner) {
        let on = g.state.get("training").is_some_and(|s| s.enabled)
            && g.plugins.get("training").is_some_and(|p| {
                p.manifest.provides("training") && p.rt.as_ref().is_some_and(Runtime::is_service)
            });
        self.wake_training_cached.store(on, Ordering::Release);
        self.sync_wake_access(g);
    }

    pub(crate) fn refresh_wake_training(&self) {
        let g = self.inner.lock().unwrap();
        self.sync_wake_training(&g);
    }

    pub fn dir(&self) -> PathBuf {
        self.data_dir.join("plugins")
    }

    fn state_path(&self) -> PathBuf {
        self.data_dir.join("plugins.json")
    }

    /// Записать состояние плагинов ещё раз: ключи на диске станут открытыми или зашифрованными, смотря что сейчас нужно.
    pub fn resave(&self) {
        self.save(&self.inner.lock().unwrap());
    }

    pub fn save(&self, inner: &Inner) {
        let result = serde_json::to_value(&inner.state)
            .map_err(std::io::Error::other)
            .and_then(|value| crate::secrets::write_encrypted(&self.data_dir, &self.state_path(), &value, false));
        if let Err(error) = result {
            log::warn!("плагины: не удалось сохранить {}: {error}", self.state_path().display());
        }
    }

    pub fn official(&self, id: &str) -> bool {
        modules::is_embedded(id) || self.inner.lock().unwrap().state.get(id).is_some_and(|s| s.official)
    }

    /// Прочитать установленные плагины и запустить включённые.
    pub async fn load(self: &Arc<Self>) {
        for id in self.scan_clean().await {
            self.start(&id).await;
        }
    }

    /// То же при включении колонки. Wi-Fi и часы появляются позже ядра, и плагины, которые сразу идут в
    /// интернет, падали с ошибкой или просили войти заново (#211). Такие запускаем, когда появится сеть.
    pub async fn load_at_boot(self: &Arc<Self>) {
        let mut waiting = vec![];
        for id in self.scan_clean().await {
            if !crate::net::ready() && self.needs_network(&id) {
                if let Some(p) = self.inner.lock().unwrap().plugins.get_mut(&id) {
                    p.err = "запустится, когда появится сеть".into();
                }
                waiting.push(id);
            } else {
                self.start(&id).await;
            }
        }
        if waiting.is_empty() {
            return;
        }
        log::info!("плагины: ждут сеть: {}", waiting.join(", "));
        let host = self.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            while !crate::net::ready() && started.elapsed() < NETWORK_WAIT {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            let _operation = host.install_lock.lock().await;
            for id in waiting {
                // Пока ждали, плагин могли выключить, удалить или включить руками.
                if host.fallen().contains(&id) {
                    host.start(&id).await;
                }
            }
        });
    }

    async fn scan_clean(self: &Arc<Self>) -> Vec<String> {
        let _operation = self.install_lock.lock().await; // установка пользуется теми же временными папками
        self.sweep_packages();
        self.scan()
    }

    fn needs_network(&self, id: &str) -> bool {
        self.inner.lock().unwrap().plugins.get(id).is_some_and(|p| p.manifest.permissions.iter().any(|x| x == "network"))
    }

    /// Стереть всё, что плагин хранит вне своей папки.
    fn forget_data(&self, id: &str) -> std::io::Result<()> {
        let _lock = STORE_LOCK.lock().unwrap();
        let data = self.data_dir.join("plugins-data");
        for name in [format!("{id}.json"), format!("{id}.json.tmp")] {
            match std::fs::remove_file(data.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Убрать следы оборванной установки: недокачанные архивы и временные папки. Обновление, прерванное
    /// между переименованиями, сначала довести обратно: пакет остался в `.old`, его данные могли уехать в `.tmp`.
    fn sweep_packages(&self) {
        let dir = self.dir();
        let entries: Vec<_> = std::fs::read_dir(&dir).map(|r| r.flatten().collect()).unwrap_or_default();
        for entry in &entries {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(id) = name.strip_suffix(".old").filter(|id| valid_id(id)) else { continue };
            let (old, dst) = (entry.path(), dir.join(id));
            if dst.exists() || read_manifest(&old).is_err() {
                continue;
            }
            for data in ["data.json", "data"] {
                let staged = dir.join(format!("{id}.tmp")).join(data);
                if staged.exists() && !old.join(data).exists() {
                    let _ = std::fs::rename(staged, old.join(data));
                }
            }
            match std::fs::rename(&old, &dst) {
                Ok(()) => log::info!("плагины: {id}: обновление было прервано, вернул прежнюю версию"),
                Err(e) => log::warn!("плагины: {id}: не вернул прежнюю версию: {e}"),
            }
        }
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            if name.ends_with(".dl.zip") {
                let _ = std::fs::remove_file(path);
            } else if let Some(id) = name.strip_suffix(".tmp") {
                // не вернувшейся прежней версии её данные ещё нужны
                if dir.join(id).exists() || !dir.join(format!("{id}.old")).exists() {
                    let _ = std::fs::remove_dir_all(path);
                }
            } else if let Some(id) = name.strip_suffix(".old") {
                // без рабочей папки это единственная копия: не трогаем
                if dir.join(id).exists() {
                    let _ = std::fs::remove_dir_all(path);
                }
            }
        }
    }

    /// Хранилища плагинов, которых больше нет: прежние версии не стирали их при удалении.
    fn sweep_data(&self, keep: impl Fn(&str) -> bool) {
        let _lock = STORE_LOCK.lock().unwrap();
        for entry in std::fs::read_dir(self.data_dir.join("plugins-data")).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(id) = name.strip_suffix(".json").or_else(|| name.strip_suffix(".json.tmp")) else { continue };
            if valid_id(id) && !keep(id) {
                log::info!("плагины: {id}: удаляю данные удалённого плагина");
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Прочитать установленные плагины; вернуть те, что пора запустить.
    fn scan(self: &Arc<Self>) -> Vec<String> {
        let state: BTreeMap<String, Option<PluginState>> =
            crate::secrets::read_decrypted_migrating(&self.data_dir, &self.state_path())
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_default();
        for entry in std::fs::read_dir(self.data_dir.join("plugins-data")).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|ext| ext == "json") {
                crate::secrets::migrate_file_if_plaintext(&self.data_dir, &entry.path());
            }
        }
        let builtins = modules::manifests();
        let mut to_start = vec![];
        {
            let mut g = self.inner.lock().unwrap();
            for (id, st) in state {
                if let Some(mut st) = st {
                    if st.official
                        && st.source != "core"
                        && !st.source.eq_ignore_ascii_case(crate::PLUGINS_REPO)
                    {
                        log::info!(
                            "плагины: {id}: обновляю официальный источник {} -> {}",
                            st.source,
                            crate::PLUGINS_REPO
                        );
                        st.source = crate::PLUGINS_REPO.into();
                    }
                    g.state.insert(id, st);
                }
            }
            let listed = std::fs::read_dir(self.dir());
            // без списка папок нельзя судить, какие плагины удалены
            let readable = listed.as_ref().map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |_| true);
            let mut dirs: Vec<_> = listed.map(|r| r.flatten().collect()).unwrap_or_default();
            dirs.sort_by_key(|e| e.file_name());
            for e in dirs {
                let name = e.file_name().to_string_lossy().to_string();
                if !e.path().is_dir() || name.ends_with(".tmp") || name.ends_with(".old") {
                    continue;
                }
                let dir = e.path();
                if modules::is_embedded(&name) {
                    log::info!("плагины: {name} теперь встроен в ядро — удаляю старый пакет");
                    for path in [dir, self.dir().join(format!("{name}.tmp")), self.dir().join(format!("{name}.old"))] {
                        let _ = std::fs::remove_dir_all(path);
                    }
                    g.state.remove(&name);
                    continue;
                }
                let (mut m, broken) = match read_manifest(&dir) {
                    Ok(m) if m.id == name => (m, String::new()),
                    res => {
                        let why = match &res {
                            Ok(m) => format!("id в plugin.json ({}) не совпадает с папкой", m.id),
                            Err(e) => e.clone(),
                        };
                        if !valid_id(&name) {
                            log::info!("плагины: папка {name} пропущена: {why}");
                            continue;
                        }
                        log::info!("плагины: {name}: плагин повреждён: {why}");
                        let old = res.ok().unwrap_or_default();
                        let nm = if old.name.trim().is_empty() { name.clone() } else { old.name };
                        (
                            Manifest { id: name.clone(), name: nm, version: old.version, description: old.description, kind: old.kind, category: "other".into(), ..Default::default() },
                            format!("плагин повреждён: {why}"),
                        )
                    }
                };
                let builtin = if broken.is_empty() && m.kind == "module" {
                    builtins.iter().find(|manifest| manifest.id == m.id)
                } else { None };
                let builtin_state = builtin.is_some();
                if let Some(manifest) = builtin { m = manifest.clone(); }
                let later = broken.is_empty() && m.needs_newer_core();
                let err = if later { format!("заработает после обновления Джарвиса до {}", m.min_core) } else { broken.clone() };
                let state = g.state_mut(&m.id);
                if builtin_state {
                    state.source = "core".into();
                    state.official = true;
                }
                let enabled = state.enabled;
                if enabled && !later && broken.is_empty() {
                    to_start.push(m.id.clone());
                }
                g.plugins.insert(m.id.clone(), Plugin { manifest: m, dir, rt: None, err });
            }
            let pending_restore: std::collections::BTreeSet<String> = std::fs::read(
                self.data_dir.join(jarvis_station::backup::RESTORE_PLUGINS_FILE),
            )
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<jarvis_station::backup::BackupPlugin>>(&b).ok())
            .into_iter()
            .flatten()
            .map(|p| p.id)
            .collect();
            let ids: Vec<String> = g.state.keys().cloned().collect();
            for id in ids {
                // папку плагина удалили — забыть (кроме отметки «удалён руками» и отложенного восстановления бэкапа)
                if modules::is_embedded(&id)
                    || (!g.plugins.contains_key(&id)
                        && !g.state[&id].removed
                        && !pending_restore.contains(&id))
                {
                    g.state.remove(&id);
                }
            }
            if readable {
                self.sweep_data(|id| {
                    g.plugins.contains_key(id) || pending_restore.contains(id) || self.dir().join(format!("{id}.old")).exists()
                });
            }
            self.save(&g);
            self.sync_wake_training(&g);
        }
        to_start
    }

    pub async fn start(self: &Arc<Self>, id: &str) {
        let (m, dir, settings) = {
            let mut g = self.inner.lock().unwrap();
            let Some(p) = g.plugins.get(id) else { return };
            let (m, dir) = (p.manifest.clone(), p.dir.clone());
            if m.needs_newer_core() {
                g.plugins.get_mut(id).unwrap().err = format!("заработает после обновления Джарвиса до {}", m.min_core);
                return;
            }
            let mut seen = std::collections::HashSet::new();
            let missing: Vec<String> = m.depends.iter().filter_map(|dep| {
                if dep == id || !valid_id(dep) || !seen.insert(dep) {
                    return None;
                }
                if !g.plugins.contains_key(dep) {
                    Some(format!("{dep} (не установлен)"))
                } else if g.state.get(dep).is_none_or(|s| !s.enabled) {
                    Some(format!("{dep} (выключен)"))
                } else {
                    None
                }
            }).collect();
            if !missing.is_empty() {
                log::warn!("плагины: {id}: требует {}", missing.join(", "));
            }
            let settings = g.settings_of(id);
            (m, dir, settings)
        };
        let mut initial = None;
        let mut m = m;
        m.skills = if ["tools", "tools.skills"].iter().all(|right| m.permissions.iter().any(|p| p == right)) {
            skills::load(&dir, id)
        } else { Vec::new() };
        let res: Result<Runtime, String> = match m.kind.as_str() {
            "rust" if modules::built_in(&m.id) => {
                if self.official(id) {
                    official::Official::start(m.clone(), &dir, Arc::downgrade(self), settings).await.map(Runtime::Official)
                } else {
                    Err("Это имя зарезервировано для официального плагина".into())
                }
            }
            "rust" => {
                if m.api == process::RPC_API as i64 {
                    initial = Some(settings.clone());
                }
                process::Process::start(&m, &dir, Arc::downgrade(self), (self.hooks.info)(), settings).await.map(Runtime::Process)
            }
            "module" => {
                #[cfg(feature = "native-plugins")]
                let custom = native_addon::entries().find(|(manifest, _)| manifest.id == id).map(|(_, entry)| entry);
                #[cfg(feature = "native-plugins")]
                if let Some(entry) = custom {
                    native_addon::Native::start(entry, &m, self, id, dir, settings).map(|n| Runtime::Native(Arc::new(n)))
                } else {
                    Err("Эта сборка не включает встроенный модуль".into())
                }
                #[cfg(not(feature = "native-plugins"))]
                Err("Эта сборка не включает встроенный модуль".into())
            },
            #[cfg(feature = "lua")]
            "lua" if modules::official_lua_service(&m.id) && !self.official(id) => {
                Err("Это имя зарезервировано для официального плагина".into())
            }
            #[cfg(feature = "lua")]
            "lua" => lua::Script::start(self.clone(), m.clone(), dir, settings).await.map(Runtime::Lua),
            #[cfg(not(feature = "lua"))]
            "lua" => Err("Эта сборка не включает Lua: включите модуль lua при сборке".into()),
            k => Err(format!("неизвестный вид плагина {k}")),
        };
        let mut g = self.inner.lock().unwrap();
        // Settings can change during init, including a start deferred until the
        // network is ready. Queue configure before publishing the RPC peer.
        if let (Ok(Runtime::Process(process)), Some(initial)) = (&res, initial)
            && g.plugins.contains_key(id)
        {
            let current = g.settings_of(id);
            if current != initial {
                process.configure(current);
            }
        }
        let Some(p) = g.plugins.get_mut(id) else { return };
        match res {
            Ok(rt) => {
                p.manifest = m.clone();
                p.rt = Some(rt);
                p.err.clear();
                log::info!("плагины: {id} {} запущен", m.version);
            }
            Err(e) => {
                p.rt = None;
                log::info!("плагины: {id} не запустился: {e}");
                p.err = e;
            }
        }
        self.sync_wake_training(&g);
        if m.provides("vpn") {
            self.vpn_changed.notify_one();
        }
    }

    /// Ночное обслуживание: поднять включённые, но не работающие плагины и убрать недокачанные архивы.
    /// Возвращает поднятые и так и не поднявшиеся.
    pub async fn night_care(self: &Arc<Self>) -> (Vec<String>, Vec<String>) {
        let _operation = self.install_lock.lock().await;
        for entry in std::fs::read_dir(self.dir()).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().ends_with(".dl.zip") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        let (mut revived, mut dead) = (Vec::new(), Vec::new());
        for id in self.fallen() {
            self.stop(&id).await;
            self.start(&id).await;
            if self.fallen().contains(&id) { dead.push(id) } else { revived.push(id) }
        }
        (revived, dead)
    }

    /// Включённые плагины, которые должны работать, но не работают.
    fn fallen(&self) -> Vec<String> {
        let g = self.inner.lock().unwrap();
        g.plugins
            .iter()
            .filter(|(id, p)| {
                g.state.get(*id).is_some_and(|s| s.enabled)
                    && !p.manifest.needs_newer_core()
                    && !p.err.starts_with("плагин повреждён")
                    && !p.rt.as_ref().is_some_and(Runtime::running)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub async fn stop(&self, id: &str) {
        let (rt, music_manifest, vpn) = {
            let mut g = self.inner.lock().unwrap();
            let vpn = g.plugins.get(id).is_some_and(|p| p.manifest.provides("vpn"));
            let (rt, music_manifest) = match g.plugins.get_mut(id) {
                Some(p) => {
                    let rt = p.rt.take();
                    let mm = (p.manifest.provides("music") || p.manifest.provides("youtube"))
                        .then(|| p.manifest.clone());
                    (rt, mm)
                }
                None => (None, None),
            };
            self.sync_wake_training(&g);
            if g.capture.as_ref().is_some_and(|c| c.plugin == id) {
                g.capture = None;
            }
            (rt, music_manifest, vpn)
        };
        if let Some(rt) = rt {
            rt.stop().await;
            if let Some(manifest) = music_manifest {
                (self.hooks.event)(&manifest, "exit", Value::Null);
            }
        }
        self.tts_clients.lock().unwrap().remove(id);
        self.tts_stream_plugins.lock().unwrap().remove(id);
        if vpn {
            self.vpn_changed.notify_one();
        }
    }

    pub fn running_ids(&self) -> Vec<String> {
        self.inner.lock().unwrap().plugins.iter()
            .filter(|(_, p)| p.rt.as_ref().is_some_and(Runtime::running))
            .map(|(id, _)| id.clone()).collect()
    }

    pub async fn stop_all(&self) {
        let rts: Vec<Runtime> = {
            let mut g = self.inner.lock().unwrap();
            let rts = g.plugins.values_mut().filter_map(|p| p.rt.take()).collect();
            self.sync_wake_training(&g);
            rts
        };
        for rt in rts {
            rt.stop().await;
        }
        let builtins: Vec<_> = std::mem::take(&mut *self.builtins.lock().unwrap()).into_values().collect();
        for rt in builtins {
            rt.stop().await;
        }
        self.tts_clients.lock().unwrap().clear();
        self.tts_stream_plugins.lock().unwrap().clear();
    }

    /// Добавить подписанную запись плагина в ленту чата веб-панели.
    pub fn append_journal(&self, m: &Manifest, text: &str, label: Option<&str>) -> Result<i64, String> {
        let name = if m.name.trim().is_empty() { m.id.as_str() } else { m.name.as_str() };
        (self.hooks.journal_append)(&m.id, name, label.unwrap_or_default(), text)
    }

    /// Запущенные плагины по алфавиту id (при одинаковых именах инструментов побеждает первый).
    pub fn profile_directory(&self) -> Vec<Value> {
        (self.hooks.profiles)()
    }

    pub fn running(&self) -> Vec<Runtime> {
        self.inner.lock().unwrap().plugins.values().filter_map(|p| p.rt.clone()).collect()
    }

    // Scenarios must never fall through to a different plugin or the assistant.
    fn scenario_target(p: &Plugin) -> Option<&Runtime> {
        let commands = p.manifest.provides("commands")
            || p.manifest.permissions.iter().any(|perm| perm == "commands");
        p.rt.as_ref().filter(|rt| commands && rt.running())
    }

    /// Подписи плагинов по id — без обхода диска.
    pub fn plugin_names(&self) -> Vec<(String, String)> {
        self.inner.lock().unwrap().plugins.iter().map(|(id, p)| (id.clone(), p.manifest.name.clone())).collect()
    }

    pub fn scenario_targets(&self) -> Vec<Value> {
        self.inner.lock().unwrap().plugins.iter()
            .filter(|(_, p)| Self::scenario_target(p).is_some())
            .map(|(id, p)| json!({"id": id, "name": p.manifest.name})).collect()
    }

    pub async fn scenario_command(&self, id: &str, text: &str) -> Result<Option<Value>, String> {
        let rt = self.inner.lock().unwrap().plugins.get(id)
            .and_then(Self::scenario_target).cloned()
            .ok_or_else(|| format!("Плагин {id} выключен или не поддерживает команды"))?;
        match rt.command_outcome_state(text).await {
            (CommandOutcome::Handled(_), state) => Ok(state),
            _ => Err(format!("Плагин {id} не принял команду")),
        }
    }

    pub fn wake_training(&self) -> bool {
        self.wake_training_cached.load(Ordering::Acquire)
    }

    /// Только явный выбор владельца. Токены и запрос остаются у штатного провайдера.
    pub(crate) fn subscription_model(&self, id: &str) -> Option<String> {
        let g = self.inner.lock().unwrap();
        let plugin = g.plugins.get(id)?;
        if !plugin.manifest.provides("llm_chatgpt") || !plugin.rt.as_ref()?.supports_chat() {
            return None;
        }
        let settings = &g.state.get(id)?.settings;
        if settings.get("use_chatgpt") != Some(&Value::Bool(true)) {
            return None;
        }
        let model = plugin.manifest.settings.iter().find(|f| f.key == "chatgpt_model" && f.kind == "text")
            .and_then(|_| settings.get("chatgpt_model")?.as_str()).unwrap_or("").trim();
        Some(model.to_owned())
    }

    pub fn supports_chat(&self, id: &str) -> bool {
        self.inner.lock().unwrap().plugins.get(id)
            .and_then(|plugin| plugin.rt.as_ref())
            .is_some_and(Runtime::supports_chat)
    }

    pub fn supports_stt(&self, id: &str) -> bool {
        self.inner.lock().unwrap().plugins.get(id)
            .and_then(|plugin| plugin.rt.as_ref())
            .is_some_and(Runtime::supports_stt)
    }

    pub fn supports_tts(&self, id: &str) -> bool {
        self.inner.lock().unwrap().plugins.get(id)
            .and_then(|plugin| plugin.rt.as_ref())
            .is_some_and(Runtime::supports_tts)
    }

    /// Своя SVG-иконка установленного плагина, если она есть и безопасна.
    pub fn icon_svg(&self, id: &str) -> Option<Vec<u8>> {
        let (dir, icon) = {
            let g = self.inner.lock().unwrap();
            let p = g.plugins.get(id)?;
            (p.dir.clone(), p.manifest.icon.clone())
        };
        if !icon_file(&icon) {
            return None;
        }
        let path = dir.join(&icon);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > ICON_MAX as u64 {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        safe_svg(&bytes).then_some(bytes)
    }

    /// Запущенный плагин-провайдер Realtime (#137).
    pub fn realtime_provider(&self, id: &str) -> Result<Runtime, String> {
        let g = self.inner.lock().unwrap();
        let p = g.plugins.get(id).ok_or_else(|| format!("Плагин «{id}» не установлен"))?;
        if !p.manifest.provides("realtime") {
            return Err(format!("Плагин «{}» не умеет Realtime", p.manifest.name));
        }
        p.rt.clone()
            .filter(Runtime::running)
            .ok_or_else(|| format!("Включите плагин «{}» в «Плагинах»", p.manifest.name))
    }

    pub fn supports_realtime(&self, id: &str) -> bool {
        self.realtime_provider(id).is_ok()
    }

    /// Установленные Realtime-провайдеры для выбора движка (и выключенные: профиль их помнит).
    pub fn realtime_plugins(&self) -> Vec<Value> {
        let installed = self.inner.lock().unwrap();
        installed.plugins.values().filter(|plugin| plugin.manifest.provides("realtime"))
            .map(|plugin| json!({
                "id": plugin.manifest.id,
                "name": plugin.manifest.name,
                "running": plugin.rt.as_ref().is_some_and(Runtime::running),
                "catalogue": installed.state.get(&plugin.manifest.id).and_then(|st| plugin.manifest.catalogue(&st.settings)),
            }))
            .collect()
    }

    pub fn text_plugins(&self) -> Vec<Value> {
        self.provider_plugins(Runtime::supports_chat, "model")
    }

    pub fn stt_plugins(&self) -> Vec<Value> {
        self.provider_plugins(Runtime::supports_stt, "stt_model")
    }

    /// Плагины-провайдеры для выпадающих списков в профиле. Если в манифесте есть select-настройка
    /// с ключом `model_key` (`model` для LLM, `stt_model` для STT), её варианты отдаются панели
    /// как `models` и `default` (сохранённое значение, иначе из манифеста) — панель рисует список.
    fn provider_plugins(&self, supports: fn(&Runtime) -> bool, model_key: &str) -> Vec<Value> {
        let mut inner = self.inner.lock().unwrap();
        let rows: Vec<(String, String)> = inner
            .plugins
            .values()
            .filter(|plugin| plugin.rt.as_ref().is_some_and(supports))
            .map(|plugin| (plugin.manifest.id.clone(), plugin.manifest.name.clone()))
            .collect();
        let mut out = Vec::with_capacity(rows.len());
        for (id, name) in rows {
            let mut item = json!({"id": id, "name": name});
            let field = inner
                .plugins
                .get(&id)
                .and_then(|p| p.manifest.settings.iter().find(|s| {
                    s.key == model_key && s.kind == "select" && !s.options.is_empty()
                }))
                .cloned();
            if let Some(field) = field {
                let saved = inner.settings_of(&id).get(model_key).and_then(Value::as_str).map(str::to_owned);
                let default = saved
                    .filter(|v| field.options.iter().any(|o| o == v))
                    .or_else(|| field.default.as_ref().and_then(Value::as_str)
                        .filter(|v| field.options.iter().any(|o| o == v))
                        .map(str::to_owned))
                    .unwrap_or_else(|| field.options[0].clone());
                item["models"] = json!(field.options);
                item["default"] = json!(default);
            }
            out.push(item);
        }
        out
    }

    pub fn tts_plugins(&self) -> Vec<Value> {
        let installed = self.inner.lock().unwrap();
        installed.plugins.values().filter(|plugin| plugin.rt.as_ref().is_some_and(Runtime::supports_tts))
            .map(|plugin| json!({"id": plugin.manifest.id, "name": plugin.manifest.name})).collect()
    }

    /// Все запущенные музыкальные провайдеры, включая пассивные приёмники (`hidden: true`).
    pub fn all_music_providers(&self) -> Vec<MusicProvider> {
        let installed = self.inner.lock().unwrap();
        let mut out: Vec<MusicProvider> = installed
            .plugins
            .values()
            .filter_map(|plugin| {
                let runtime = plugin.rt.as_ref()?;
                if !runtime.supports_music(&plugin.manifest) {
                    return None;
                }
                let saved = installed.state.get(&plugin.manifest.id).map(|s| &s.settings);
                let ready = plugin.manifest.settings.iter().filter(|s| s.required && !s.readonly).all(|s| {
                    saved.and_then(|v| v.get(&s.key)).or(s.default.as_ref()).is_some_and(|v| match v {
                        Value::Null => false,
                        Value::String(text) => !text.trim().is_empty(),
                        _ => true,
                    })
                });
                let hidden = plugin.manifest.music_receiver;
                Some(MusicProvider {
                    id: plugin.manifest.id.clone(),
                    name: plugin.manifest.name.clone(),
                    runtime: runtime.clone(),
                    pushes_state: runtime.pushes_music_state(),
                    ready,
                    hidden,
                })
            })
            .collect();
        out.sort_by(|a, b| (a.id != "youtube").cmp(&(b.id != "youtube")).then_with(|| a.id.cmp(&b.id)));
        out
    }

    /// Видимые музыкальные провайдеры для списка плееров, поиска и выбора по умолчанию.
    pub fn music_providers(&self) -> Vec<MusicProvider> {
        self.all_music_providers().into_iter().filter(|p| !p.hidden).collect()
    }

    pub fn has_music_provider(&self) -> bool {
        let installed = self.inner.lock().unwrap();
        installed.plugins.values().any(|p| {
            !p.manifest.music_receiver && p.rt.as_ref().is_some_and(|rt| rt.supports_music(&p.manifest))
        })
    }

    pub fn music_provider(&self, id: &str) -> Option<MusicProvider> {
        self.all_music_providers().into_iter().find(|p| p.id == id)
    }

    pub async fn plugin_chat(
        &self, id: &str, request: Value, on_delta: Option<&tokio::sync::mpsc::UnboundedSender<String>>,
    ) -> Result<Value, String> {
        let runtime = {
            let installed = self.inner.lock().unwrap();
            installed.plugins.get(id).and_then(|plugin| plugin.rt.as_ref())
                .filter(|runtime| runtime.supports_chat()).cloned()
                .ok_or_else(|| format!("Включите текстовый плагин «{id}» в «Подключениях»"))?
        };
        let result = match runtime {
            Runtime::Process(plugin) => plugin.chat(request, on_delta).await,
            #[cfg(feature = "lua")]
            Runtime::Lua(script) => script.chat(request).await,
            #[cfg(feature = "native-plugins")]
            Runtime::Native(plugin) => plugin.request("llm.chat", request, Duration::from_secs(30)).await,
            _ => return Err("Плагин не поддерживает текстовые запросы".into()),
        };
        result.map_err(|error| clip(&error, 300))
    }

    pub(crate) fn supports_streaming_stt(&self, id: &str) -> bool {
        self.inner.lock().is_ok_and(|installed| {
            installed.plugins.get(id).is_some_and(|plugin| plugin.manifest.supports_streaming_stt())
        })
    }

    pub(crate) fn stt_stream_peer(&self, id: &str) -> Option<process::Connection> {
        let installed = self.inner.lock().ok()?;
        let plugin = installed.plugins.get(id)?;
        if !plugin.manifest.supports_streaming_stt() {
            return None;
        }
        match plugin.rt.as_ref()? {
            Runtime::Process(process) if process.supports_stt() => process.stream_connection(),
            _ => None,
        }
    }

    pub async fn plugin_stt(&self, id: &str, request: Value) -> Result<Value, String> {
        let runtime = {
            let installed = self.inner.lock().unwrap();
            installed.plugins.get(id).and_then(|plugin| plugin.rt.as_ref())
                .filter(|runtime| runtime.supports_stt()).cloned()
                .ok_or_else(|| format!("Включите плагин распознавания «{id}» в «Подключениях»"))?
        };
        let result = match runtime {
            Runtime::Process(plugin) => plugin.request("stt.transcribe", request, Duration::from_secs(45)).await,
            #[cfg(feature = "lua")]
            Runtime::Lua(script) => script.transcribe(request).await,
            #[cfg(feature = "native-plugins")]
            Runtime::Native(plugin) => plugin.request("stt.transcribe", request, Duration::from_secs(45)).await,
            _ => return Err("Плагин не поддерживает распознавание речи".into()),
        };
        result.map_err(|error| clip(&error, 300))
    }

    pub async fn plugin_tts(&self, id: &str, request: Value) -> Result<Value, String> {
        let runtime = {
            let installed = self.inner.lock().unwrap();
            installed.plugins.get(id).and_then(|plugin| plugin.rt.as_ref())
                .filter(|runtime| runtime.supports_tts()).cloned()
                .ok_or_else(|| format!("Включите плагин озвучки «{id}» в «Подключениях»"))?
        };
        let result = match runtime {
            Runtime::Process(plugin) => plugin.request("tts.speak", request, Duration::from_secs(60)).await,
            #[cfg(feature = "lua")]
            Runtime::Lua(script) => script.speak(request).await,
            #[cfg(feature = "native-plugins")]
            Runtime::Native(plugin) => plugin.request("tts.speak", request, Duration::from_secs(60)).await,
            _ => return Err("Плагин не поддерживает озвучку".into()),
        };
        result.map_err(|error| clip(&error, 300))
    }

    /// Подтвердил ли загруженный TTS-плагин поддержку потокового контракта `stream`.
    pub fn plugin_supports_tts_stream(&self, id: &str) -> bool {
        self.tts_stream_plugins.lock().unwrap().contains(id)
    }

    /// Запомнить, что TTS-плагин `id` поддерживает потоковый контракт `stream` (сбрасывается при перезапуске/удалении плагина).
    pub fn mark_plugin_tts_stream(&self, id: &str) {
        self.tts_stream_plugins.lock().unwrap().insert(id.to_owned());
    }

    /// Открывает потоковый HTTP-запрос TTS по дескриптору `{ url, method?, headers?, body? | body_base64?, rate?, format?, timeout_ms? }`,
    /// который вернул TTS-плагин. Строго проверяет права `network`, `network_allow`, редиректы и маршрут VPN.
    pub async fn open_plugin_tts_stream(&self, id: &str, spec: &Value) -> Result<PluginTtsStream, PluginTtsOpenError> {
        let (allowed, tls_roots) = {
            let mut installed = self.inner.lock().unwrap();
            let plugin = installed
                .plugins
                .get(id)
                .ok_or_else(|| PluginTtsOpenError::Other(format!("Плагин озвучки «{id}» не найден")))?;
            if !plugin.manifest.permissions.iter().any(|p| p == "network") {
                return Err(PluginTtsOpenError::Other("У плагина нет права network для потокового TTS".into()));
            }
            let static_rules = plugin.manifest.network_allow.clone();
            let from_settings = plugin.manifest.network_allow_from_settings.clone();
            let tls_roots = plugin.manifest.tls_roots.clone();
            let allowed = effective_network_allow(&static_rules, &from_settings, &installed.settings_of(id));
            (allowed, tls_roots)
        };
        let url_str = spec["url"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginTtsOpenError::Other("Потоковый TTS: не указан url".into()))?;
        let mut url = reqwest::Url::parse(url_str)
            .map_err(|_| PluginTtsOpenError::Other("Потоковый TTS: неверный url".into()))?;
        let url_ok = |u: &reqwest::Url| -> bool {
            matches!(u.scheme(), "http" | "https")
                && u.username().is_empty()
                && u.password().is_none()
                && u.host_str().is_some_and(|h| permitted_host(h, &u.origin().ascii_serialization(), &allowed))
        };
        if !url_ok(&url) {
            return Err(PluginTtsOpenError::Other("Потоковый TTS: домен не разрешён в network_allow".into()));
        }
        let method_str = spec["method"].as_str().unwrap_or("POST");
        let method = reqwest::Method::from_bytes(method_str.as_bytes())
            .map_err(|_| PluginTtsOpenError::Other("Потоковый TTS: неверный HTTP метод".into()))?;
        if !matches!(method, reqwest::Method::POST | reqwest::Method::GET) {
            return Err(PluginTtsOpenError::Other("Потоковый TTS поддерживает только GET и POST".into()));
        }
        let rate = spec["rate"].as_u64().unwrap_or(24000) as usize;
        if !matches!(rate, 16000 | 24000 | 48000) {
            return Err(PluginTtsOpenError::Other("Потоковый TTS: неверная частота rate".into()));
        }
        let format = crate::tts_stream::PcmFormat::parse(spec["format"].as_str())
            .map_err(PluginTtsOpenError::Other)?;
        let req_timeout = Duration::from_millis(
            spec["timeout_ms"].as_u64().unwrap_or(20_000).clamp(1_000, 30_000),
        );
        let raw_body: Vec<u8> = if let Some(b) = spec.get("body").filter(|v| !v.is_null()) {
            let s = b
                .as_str()
                .ok_or_else(|| PluginTtsOpenError::Other("Потоковый TTS: body должен быть строкой".into()))?;
            if s.len() > 1024 * 1024 {
                return Err(PluginTtsOpenError::Other("Потоковый TTS: body больше 1 МБ".into()));
            }
            s.as_bytes().to_vec()
        } else if let Some(b) = spec.get("body_base64").filter(|v| !v.is_null()) {
            use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
            let s = b
                .as_str()
                .ok_or_else(|| PluginTtsOpenError::Other("Потоковый TTS: body_base64 должен быть строкой".into()))?;
            let bytes = B64
                .decode(s)
                .map_err(|_| PluginTtsOpenError::Other("Потоковый TTS: неверный body_base64".into()))?;
            if bytes.len() > 1024 * 1024 {
                return Err(PluginTtsOpenError::Other("Потоковый TTS: body_base64 больше 1 МБ".into()));
            }
            bytes
        } else {
            Vec::new()
        };
        let headers: BTreeMap<String, String> = spec
            .get("headers")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|_| PluginTtsOpenError::Other("Потоковый TTS: неверные headers".into()))?
            .unwrap_or_default();

        let route = (self.hooks.network)(id);
        if let Some(error) = route["error"].as_str().filter(|s| !s.is_empty()) {
            return Err(PluginTtsOpenError::Other(error.to_owned()));
        }
        let client = self
            .plugin_tts_http_client(id, &route, &tls_roots)
            .map_err(PluginTtsOpenError::Other)?;

        for _ in 0..4 {
            let mut req = client.request(method.clone(), url.clone());
            for (k, v) in &headers {
                if k.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
                    || v.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
                {
                    return Err(PluginTtsOpenError::Other("Потоковый TTS: недопустимый символ в заголовке".into()));
                }
                req = req.header(k.as_str(), v.as_str());
            }
            if !raw_body.is_empty() {
                req = req.body(raw_body.clone());
            }
            let response = match tokio::time::timeout(req_timeout, req.send()).await {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => {
                    self.tts_clients.lock().unwrap().remove(id);
                    return Err(PluginTtsOpenError::Other(format!(
                        "Потоковый TTS ({id}): {}",
                        crate::net::short(&e)
                    )));
                }
                Err(_) => {
                    self.tts_clients.lock().unwrap().remove(id);
                    return Err(PluginTtsOpenError::Other(format!(
                        "Потоковый TTS ({id}): сервис не ответил вовремя"
                    )));
                }
            };
            if response.status().is_redirection()
                && let Some(loc) = response.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
            {
                let next = url
                    .join(loc)
                    .map_err(|_| PluginTtsOpenError::Other("Потоковый TTS: неверный redirect".into()))?;
                if !url_ok(&next) {
                    return Err(PluginTtsOpenError::Other("Потоковый TTS: redirect вне network_allow".into()));
                }
                if url.scheme() == "https" && next.scheme() != "https" {
                    return Err(PluginTtsOpenError::Other("Потоковый TTS: небезопасный HTTP redirect".into()));
                }
                if next.origin() != url.origin() && !headers.is_empty() {
                    return Err(PluginTtsOpenError::Other("Потоковый TTS: redirect с заголовками на другой домен".into()));
                }
                url = next;
                continue;
            }
            let status = response.status();
            if !status.is_success() {
                return Err(PluginTtsOpenError::HttpStatus {
                    status: status.as_u16(),
                    message: format!("Потоковый TTS ({id}): HTTP {}", status.as_u16()),
                });
            }
            return Ok(PluginTtsStream { response, rate, format });
        }
        Err(PluginTtsOpenError::Other("Потоковый TTS: слишком много redirect".into()))
    }

    fn plugin_tts_http_client(&self, id: &str, route: &Value, tls_roots: &[String]) -> Result<reqwest::Client, String> {
        let mut g = self.tts_clients.lock().unwrap();
        if let Some((prev, client)) = g.get(id)
            && prev == route
        {
            return Ok(client.clone());
        }
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(2)
            .tcp_keepalive(Duration::from_secs(20))
            .http2_keep_alive_interval(Some(Duration::from_secs(15)))
            .http2_keep_alive_timeout(Duration::from_secs(8))
            .http2_keep_alive_while_idle(true);
        for name in tls_roots {
            match name.as_str() {
                "russian_trusted" => {
                    const RUSSIAN_TRUSTED_ROOT: &[u8] = include_bytes!("../../certs/russian_trusted_root_ca.pem");
                    let cert = reqwest::Certificate::from_pem(RUSSIAN_TRUSTED_ROOT).map_err(|e| e.to_string())?;
                    builder = builder.add_root_certificate(cert);
                }
                other => return Err(format!("неизвестный корень сертификатов «{other}»")),
            }
        }
        if let Some(socks) = route["socks"].as_str() {
            let address: std::net::SocketAddr = socks.parse().map_err(|_| "неверный SOCKS VPN".to_string())?;
            let user = route["user"].as_str().unwrap_or("");
            let pass = route["pass"].as_str().unwrap_or("");
            if !address.ip().is_loopback() || address.port() == 0 {
                return Err("неверный SOCKS VPN".into());
            }
            builder = builder.proxy(
                reqwest::Proxy::all(format!("socks5h://{socks}"))
                    .map_err(|e| e.to_string())?
                    .basic_auth(user, pass),
            );
        }
        let client = builder.build().map_err(|e| e.to_string())?;
        g.insert(id.to_owned(), (route.clone(), client.clone()));
        Ok(client)
    }

    pub async fn plugin_tts_voices(&self, id: &str) -> Result<Value, String> {
        let runtime = {
            let installed = self.inner.lock().unwrap();
            installed.plugins.get(id).and_then(|plugin| plugin.rt.as_ref())
                .filter(|runtime| runtime.supports_tts()).cloned()
                .ok_or_else(|| format!("Включите плагин озвучки «{id}» в «Подключениях»"))?
        };
        let result = match runtime {
            Runtime::Process(plugin) => plugin.request("tts.voices", Value::Null, Duration::from_secs(20)).await,
            #[cfg(feature = "lua")]
            Runtime::Lua(script) => script.voices().await,
            #[cfg(feature = "native-plugins")]
            Runtime::Native(plugin) => plugin.request("tts.voices", Value::Null, Duration::from_secs(20)).await,
            _ => return Ok(json!([])),
        };
        match result {
            Ok(Value::Array(items)) => Ok(Value::Array(items)),
            Ok(v) if v["voices"].is_array() => Ok(v["voices"].clone()),
            Ok(_) => Ok(json!([])),
            Err(error) => {
                let lower = error.to_ascii_lowercase();
                if lower.contains("не поддерживает") || lower.contains("unsupported") || lower.contains("unknown method") {
                    Ok(json!([]))
                } else {
                    Err(clip(&error, 300))
                }
            }
        }
    }

    pub fn tools(&self) -> Vec<Value> {
        self.tools_except(None)
    }

    pub fn tools_except(&self, skip_id: Option<&str>) -> Vec<Value> {
        self.tools_excluding(skip_id, None)
    }

    // Исключаем и голосовой движок, и автора инструкций. Отбираем исполнителей
    // до устранения дублей по имени инструмента, в том же порядке, что при вызове.
    fn tool_providers(&self, skip_id: Option<&str>, initiator: Option<&str>) -> Vec<Runtime> {
        let g = self.inner.lock().unwrap();
        g.plugins.iter()
            .filter(|(id, _)| skip_id != Some(id.as_str()) && initiator != Some(id.as_str()))
            .filter_map(|(_, p)| p.rt.clone())
            .collect()
    }

    pub(crate) fn tools_excluding(&self, skip_id: Option<&str>, initiator: Option<&str>) -> Vec<Value> {
        let mut seen = std::collections::HashSet::new();
        let mut out = vec![];
        for rt in self.tool_providers(skip_id, initiator) {
            for mut t in rt.tools() {
                tidy_schema(&mut t["parameters"]);
                let name = t.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                if !name.is_empty() && seen.insert(name) {
                    out.push(t);
                }
            }
        }
        out
    }

    pub async fn call_tool(&self, name: &str, args: &str) -> Option<String> {
        self.call_tool_by(name, args, None, None).await
    }

    /// `speaker` — кто попросил, если голос узнан. `turn` — реплика, из-за которой модель позвала инструмент.
    pub async fn call_tool_by(
        &self, name: &str, args: &str,
        speaker: Option<&crate::bio::SpeakerMatch>, turn: Option<&crate::session::UserTurnSnapshot>,
    ) -> Option<String> {
        self.call_tool_excluding(name, args, speaker, turn, None, None).await
    }

    pub(crate) async fn call_tool_excluding(
        &self, name: &str, args: &str, speaker: Option<&crate::bio::SpeakerMatch>,
        turn: Option<&crate::session::UserTurnSnapshot>, skip_id: Option<&str>, initiator: Option<&str>,
    ) -> Option<String> {
        for rt in self.tool_providers(skip_id, initiator) {
            if let Some(r) = rt.call_tool(name, args, speaker, turn).await {
                return Some(r);
            }
        }
        None
    }

    /// Список выходов и команду переключения обслуживает одно соединение.
    /// После перезапуска плагина прежний список нельзя применять к новому.
    pub(crate) fn audio_outputs_peer(&self) -> Option<jarvis_plugin_sdk::process::rpc::Peer> {
        let g = self.inner.lock().unwrap();
        g.plugins.values().find_map(|p| {
            if !p.manifest.provides(crate::audio_tap::CAPABILITY_OUTPUTS)
                || !p.manifest.permissions.iter().any(|perm| perm == crate::audio_tap::PERMISSION)
            {
                return None;
            }
            match p.rt.as_ref() {
                Some(Runtime::Process(proc)) if proc.running() => proc.peer().map(|(peer, _)| peer),
                _ => None,
            }
        })
    }

    /// Быстрые команды плагинов: Some(ответ) — фраза разобрана без модели.
    pub async fn command(&self, text: &str) -> Option<String> {
        self.command_outcome(text, None).await.into_option()
    }

    pub async fn command_except(&self, text: &str, skip_id: Option<&str>) -> Option<String> {
        self.command_outcome(text, skip_id).await.into_option()
    }

    pub async fn command_outcome(&self, text: &str, skip_id: Option<&str>) -> CommandOutcome {
        self.command_outcome_detail(text, skip_id).await.0
    }

    /// Быстрая команда плагинов и кто её выполнил: (id плагина, его `state`, если прислал).
    pub async fn command_outcome_detail(
        &self,
        text: &str,
        skip_id: Option<&str>,
    ) -> (CommandOutcome, Option<(String, Option<Value>)>) {
        self.command_outcome_detail_with_speaker(text, skip_id, None).await
    }

    pub async fn command_outcome_detail_with_speaker(
        &self,
        text: &str,
        skip_id: Option<&str>,
        speaker: Option<&crate::bio::SpeakerMatch>,
    ) -> (CommandOutcome, Option<(String, Option<Value>)>) {
        let running: Vec<(String, Runtime)> = {
            let g = self.inner.lock().unwrap();
            g.plugins
                .iter()
                .filter_map(|(id, p)| (skip_id != Some(id.as_str())).then(|| p.rt.clone().map(|rt| (id.clone(), rt))).flatten())
                .collect()
        };
        let mut passthrough = false;
        for (id, rt) in running {
            let request = if id == "weather" {
                crate::fastcmd::home_weather(text).unwrap_or(text)
            } else { text };
            match rt.command_outcome_state_with_speaker(request, speaker).await {
                (CommandOutcome::Handled(a), state) => {
                    if id == "weather" {
                        crate::led::show_weather_text(&a);
                    }
                    return (CommandOutcome::Handled(a), Some((id, state)));
                }
                (CommandOutcome::Passthrough, _) => passthrough = true,
                (CommandOutcome::None, _) => {}
            }
        }
        if passthrough {
            (CommandOutcome::Passthrough, None)
        } else {
            (CommandOutcome::None, None)
        }
    }

    pub(crate) fn dialog_recipient(&self, source: &str) -> Option<Runtime> {
        let id = source.strip_prefix("plugin:")?;
        if !self.dialog_listen_allowed(id) { return None; }
        let inner = self.inner.lock().unwrap();
        let p = inner.plugins.get(id)?;
        if !p.manifest.provides("dialog_answer") { return None; }
        Self::scenario_target(p).filter(|rt| matches!(rt, Runtime::Process(_))).cloned()
    }

    /// Объявляем показ эмоций только при наличии работающего получателя.
    pub fn has_mood_listener(&self) -> bool {
        let g = self.inner.lock().unwrap();
        g.plugins.values().any(|p| {
            let m = &p.manifest;
            if !m.permissions.iter().any(|right| right == "led.mood") {
                return false;
            }
            match p.rt.as_ref() {
                #[cfg(feature = "lua")]
                Some(Runtime::Lua(script)) => script.listens_for_events(),
                Some(Runtime::Process(process)) => process.running()
                    && (m.provides("events") || m.permissions.iter().any(|right| right == "events")),
                #[cfg(feature = "native-plugins")]
                Some(Runtime::Native(plugin)) => plugin.listens_for_events(),
                _ => false,
            }
        })
    }

    /// Разослать событие всем запущенным подписчикам без блокировки. dialog.* — всем с правом events,
    /// остальные типы (speaker.volume) — только тем, кто назвал тип в permissions: старые плагины их не ждут.
    pub fn emit_event(&self, payload: Value) {
        let kind = payload.get("type").and_then(Value::as_str).unwrap_or_default();
        let wanted = |m: &Manifest| kind.starts_with("dialog.") || m.permissions.iter().any(|p| p == kind);
        let runtimes: Vec<Runtime> = {
            let g = self.inner.lock().unwrap();
            g.plugins
                .values()
                .filter(|p| wanted(&p.manifest))
                .filter_map(|p| p.rt.clone())
                .filter(|rt| rt.running())
                .collect()
        };
        for rt in runtimes {
            rt.emit_event(&payload);
        }
    }

    /// Запущенный провайдер cap: отдельный процесс или выбранный встроенный Rust-модуль.
    pub fn provider(&self, cap: &str) -> Result<Runtime, String> {
        self.provider_named(cap).map(|(_,runtime)|runtime)
    }
    pub(crate) fn provider_named(&self,cap:&str)->Result<(String,Runtime),String> {
        if modules::is_embedded(cap) {
            return Ok((cap.to_owned(), self.builtin_provider(cap)?));
        }
        let g = self.inner.lock().unwrap();
        // Выбранный отдельный модуль владеет подключением и после выключения:
        // старый объединённый плагин не должен незаметно включать его обратно.
        let dedicated = g.plugins.contains_key(cap) || g.state.get(cap).is_some_and(|s|s.removed);
        let mut found = None;
        let mut rank = None;
        for p in g.plugins.values() {
            if dedicated && p.manifest.id != cap {continue;}
            if !p.manifest.provides(cap) {
                continue;
            }
            if let Some(rt) = p.rt.as_ref().filter(|r| r.is_service()) {
                let current=(p.manifest.id==cap,p.manifest.kind=="module",g.state.get(&p.manifest.id).is_some_and(|s|s.official));
                if rank.is_none_or(|r|current>r) {
                    rank=Some(current);
                    found = Some((p.manifest.id.clone(),rt.clone()));
                }
            }
        }
        found.ok_or_else(|| format!("нет запущенного плагина «{cap}»"))
    }
    /// Панели нужен выбранный провайдер, включая намеренно выключенный отдельный модуль.
    pub fn service_providers(&self)->Value {
        let mut out=Map::new();
        for (service,cap) in [("yandex","yandexhome"),("homeassistant","homeassistant"),("xiaomi","xiaomi"),("smartlife","smartlife")] {
            let selected=self.provider_named(cap).ok().map(|(id,_)|id);
            let available=selected.is_some();
            let plugin=selected.unwrap_or_else(||{let g=self.inner.lock().unwrap();if g.plugins.contains_key(cap) || g.state.get(cap).is_some_and(|s|s.removed) {cap.into()}else{"home".into()}});
            out.insert(service.into(),json!({"plugin":plugin,"available":available}));
        }
        Value::Object(out)
    }

    pub async fn set_enabled(self: &Arc<Self>, id: &str, on: bool) -> Result<(), String> {
        let _operation = self.install_lock.lock().await;
        let was = {
            let mut g = self.inner.lock().unwrap();
            if !g.plugins.contains_key(id) {
                return Err("нет такого плагина".into());
            }
            let st = g.state_mut(id);
            let was = st.enabled;
            st.enabled = on;
            if on {
                st.access_note.clear(); // владелец посмотрел и решил
            }
            self.save(&g);
            self.sync_wake_training(&g);
            was
        };
        if on && !was {
            self.start(id).await;
        }
        if !on && was {
            self.stop(id).await;
            let _ = (self.hooks.notify)(id, "", Note::Forget);
        }
        Ok(())
    }

    /// Сохранить настройки плагина. Пустой пароль — оставить прежний (панель не видит ключи целиком).
    /// Настройки плагина с умолчаниями из манифеста (официальным плагинам ядро передаёт их в запросах).
    pub fn settings(&self, id: &str) -> Map<String, Value> {
        self.inner.lock().unwrap().settings_of(id)
    }

    pub fn set_settings(&self, id: &str, input: &Map<String, Value>) -> Result<(), String> {
        let (settings, rt) = {
            let mut g = self.inner.lock().unwrap();
            let Some(p) = g.plugins.get(id) else { return Err("нет такого плагина".into()) };
            let defs = p.manifest.settings.clone();
            let catalogue = p.manifest.realtime.clone();
            if catalogue.as_ref().is_some_and(|c| input.keys().any(|key| c.owns(key))) {
                return Err("Настройки разговора находятся в профиле ассистента".into());
            }
            let conditional = defs.iter().any(|s| !s.visible_if.is_empty() || !s.required_if.is_empty());
            let mut updates = Vec::new();
            for s in &defs {
                let Some(v) = input.get(&s.key) else { continue };
                if s.readonly {
                    return Err(format!("Поле «{}» доступно только для чтения", setting_title(s)));
                }
                if s.kind == "password" {
                    if conditional && !v.is_null() && v.as_str().is_none_or(|x| x.len()>MAX_TEXT_SETTING_BYTES) {
                        return Err("Неверный тип или размер пароля".into());
                    }
                    if v.is_null() {
                        updates.push((s.key.clone(), None));
                        continue;
                    }
                    if let Some(text) = v.as_str() {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            updates.push((s.key.clone(), Some(Value::String(trimmed.to_string()))));
                        }
                    }
                    continue;
                }
                if s.kind == "text" && s.options_source == "time" && v.as_str().and_then(crate::settings::hhmm).is_none() {
                    return Err(format!("«{}»: укажите время в формате ЧЧ:ММ", setting_title(s)));
                }
                if s.kind == "text" && s.options_source == "wake_profiles" {
                    let phrase = v.as_str().ok_or("Ожидается фраза активации")?;
                    if !phrase.is_empty() && !crate::wake_profiles::list(&self.data_dir)
                        .iter().any(|p| !p.id.is_empty() && p.phrase == phrase)
                    {
                        return Err(format!("«{}»: нет такого обученного слова", setting_title(s)));
                    }
                }
                if conditional || is_collection_kind(&s.kind) {
                    updates.push((s.key.clone(), Some(validate_setting_value(s, v, 0)?)));
                    continue;
                }
                if s.kind == "range" {
                    updates.push((s.key.clone(), Some(validate_setting_value(s, v, 0)?)));
                    continue;
                }
                if s.kind == "select" && !s.options.is_empty() && !s.options.iter().any(|o| Some(o.as_str()) == v.as_str()) {
                    return Err(format!("«{}»: нет такого варианта", s.label));
                }
                updates.push((s.key.clone(), Some(v.clone())));
            }
            if conditional {
                let mut candidate = g.settings_of(id);
                for (k, val) in &updates {
                    if let Some(v)=val { candidate.insert(k.clone(), v.clone()); }
                    else { candidate.remove(k); }
                }
                for s in &defs {
                    if input.contains_key(&s.key) && !matches_all(&s.visible_if, &candidate) {
                        return Err(format!("Поле «{}» сейчас скрыто", setting_title(s)));
                    }
                }
                // The connection must not require fields owned by the profile.
                for field in &defs {
                    if !catalogue.as_ref().is_some_and(|c| c.owns(&field.key)) {
                        validate_candidate(std::slice::from_ref(field), &candidate)?;
                    }
                }
            }
            let st = g.state_mut(id);
            for (k, val) in updates {
                match val {
                    Some(v) => { st.settings.insert(k, v); }
                    None => { st.settings.remove(&k); }
                }
            }
            self.save(&g);
            let rt = g.plugins.get(id).and_then(|p| p.rt.clone());
            let settings = g.settings_of(id);
            // Enqueue in the same order as the writes. Process::configure
            // never waits for the peer while holding the registry lock.
            if let Some(Runtime::Process(process)) = &rt {
                process.configure(settings);
                return Ok(());
            }
            (settings, rt)
        };
        if let Some(rt) = rt {
            rt.configure(settings);
        }
        Ok(())
    }

    pub async fn uninstall(&self, id: &str) -> Result<(), String> {
        let _operation = self.install_lock.lock().await;
        let (dir, rt, api) = self.inner.lock().unwrap().plugins.get(id)
            .map(|p| (p.dir.clone(), p.rt.clone(), p.manifest.api)).ok_or("нет такого плагина")?;
        if let Some(rt) = rt
            && let Err(error) = rt.uninstall(api).await
        {
            log::info!("плагин {id}: уборка перед удалением: {}", clip(&error, 200));
        }
        self.stop(id).await;
        let _ = (self.hooks.notify)(id, "", Note::Forget);
        for path in [dir, self.dir().join(format!("{id}.old")), self.dir().join(format!("{id}.tmp"))] {
            std::fs::remove_dir_all(path).or_else(|error| {
                if error.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(error) }
            }).map_err(|error| error.to_string())?;
        }
        // Недокачанный архив этого плагина: стартовая уборка убрала бы его только после перезагрузки.
        // Ошибка здесь не должна срывать завершение удаления уже стёртой папки и рассинхронизировать plugins.json.
        if let Err(error) = std::fs::remove_file(self.dir().join(format!("{id}.dl.zip")))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("плагин {id}: не удалось удалить недокачанный архив: {error}");
        }
        self.forget_data(id).map_err(|error| error.to_string())?;
        let mut g = self.inner.lock().unwrap();
        g.plugins.remove(id);
        for state in g.state.values_mut() {
            if state.wake_access.as_ref().is_some_and(|grant| grant.stt == id) {
                state.wake_access = None;
            }
        }
        match g.state.get(id).cloned() {
            Some(st) if st.official => {
                g.state.insert(id.into(), PluginState { removed: true, enabled: false, source: st.source, official: true, ..Default::default() });
            }
            _ => {
                g.state.remove(id);
            }
        }
        self.save(&g);
        self.sync_wake_training(&g);
        log::info!("плагины: удалён {id}");
        Ok(())
    }

    /// Список установленных плагинов для манифеста резервной копии.
    pub fn backup_plugins(&self) -> Vec<jarvis_station::backup::BackupPlugin> {
        let g = self.inner.lock().unwrap();
        g.plugins
            .values()
            .filter(|p| !modules::is_embedded(&p.manifest.id))
            .map(|p| {
                let st = g.state.get(&p.manifest.id);
                jarvis_station::backup::BackupPlugin {
                    id: p.manifest.id.clone(),
                    kind: p.manifest.kind.clone(),
                    source: st.map(|s| s.source.clone()).unwrap_or_default(),
                    official: st.is_some_and(|s| s.official),
                    version: p.manifest.version.clone(),
                    enabled: st.is_some_and(|s| s.enabled),
                    access: st.is_some_and(|s| !s.official).then(|| access::of_dir(&p.manifest, &p.dir).keys()),
                }
            })
            .collect()
    }

    /// Переустановить недостающие Rust-плагины, сохранённые в restore-plugins.json после восстановления бэкапа.
    pub async fn restore_pending_plugins(self: &Arc<Self>) {
        let path = self.data_dir.join(jarvis_station::backup::RESTORE_PLUGINS_FILE);
        let Ok(raw) = std::fs::read(&path) else {
            return;
        };
        let Ok(mut pending) =
            serde_json::from_slice::<Vec<jarvis_station::backup::BackupPlugin>>(&raw)
        else {
            let _ = std::fs::remove_file(&path);
            return;
        };
        if pending.is_empty() {
            let _ = std::fs::remove_file(&path);
            return;
        }
        // VPN ставим первым, чтобы последующие загрузки могли идти через настроенный туннель при необходимости.
        pending.sort_by_key(|p| if p.id == "vpn" { (0, p.id.clone()) } else { (1, p.id.clone()) });

        let mut remaining = Vec::new();
        for p in pending {
            let already = self.inner.lock().unwrap().plugins.contains_key(&p.id);
            if already {
                continue;
            }
            let res: Result<(), String> = if compiled_modules().iter().any(|m| m == &p.id) {
                self.install_module(&p.id).await.map(|_| ())
            } else if catalog::valid_repo(&p.source) {
                let req = install::InstallRequest {
                    id: p.id.clone(),
                    repo: p.source.clone(),
                    ..Default::default()
                };
                self.restore_repo(&req, p.access.as_deref()).await.map(|_| ())
            } else {
                Err("нет репозитория источника".into())
            };
            match res {
                Ok(()) => {
                    if !p.enabled {
                        let _ = self.set_enabled(&p.id, false).await;
                    }
                    log::info!("бэкап: переустановлен плагин {}", p.id);
                    if p.id == "vpn" {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
                Err(err) => {
                    log::warn!("бэкап: не удалось переустановить плагин {}: {}", p.id, err);
                    remaining.push(p);
                }
            }
        }
        if remaining.is_empty() {
            let _ = std::fs::remove_file(&path);
        } else if let Ok(data) = serde_json::to_vec_pretty(&remaining) {
            let _ = crate::settings::write_atomic(&path, &data, 0o600);
        }
    }

    /// Для панели: установленные плагины, их настройки (ключи — только хвостом) и состояние.
    pub fn list(&self) -> Vec<Value> {
        let mut rows = vec![];
        {
            let mut g = self.inner.lock().unwrap();
            let ids: Vec<String> = g.plugins.keys().cloned().collect();
            for id in ids {
                let mut vals = g.settings_of(&id);
                let st = g.state_mut(&id).clone();
                let p = &g.plugins[&id];
                for s in p.manifest.settings.iter().filter(|s| s.kind == "password") {
                    if let Some(v) = vals.get(&s.key).and_then(Value::as_str).filter(|v| !v.is_empty()) {
                        let chars: Vec<char> = v.chars().collect();
                        let tail: String = if chars.len() <= 8 {
                            String::new()
                        } else {
                            chars[chars.len() - 4..].iter().collect()
                        };
                        vals.insert(s.key.clone(), format!("•••{tail}").into());
                    }
                }
                let mut manifest = p.manifest.clone();
                if let Some(c) = manifest.realtime.take() {
                    manifest.settings.retain(|f| !c.owns(&f.key));
                    vals.retain(|k,_| !c.owns(k));
                }
                rows.push((manifest, st, p.rt.clone(), p.err.clone(), p.dir.clone(), vals));
            }
        }
        let mut out: Vec<Value> = rows
            .into_iter()
            .map(|(m, st, rt, err, dir, vals)| {
                let mut v = serde_json::to_value(&m).unwrap_or(json!({}));
                let o = v.as_object_mut().unwrap();
                o.insert("types".into(), json!(m.plugin_types()));
                o.insert("enabled".into(), st.enabled.into());
                o.insert("dialog_start_allowed".into(), st.dialog_start_allowed.into());
                o.insert("dialog_prompt_allowed".into(), st.dialog_prompt_allowed.into());
                o.insert("dialog_memory_allowed".into(), st.dialog_memory_allowed.into());
                o.insert("dialog_tools_allowed".into(), st.dialog_tools_allowed.into());
                o.insert("dialog_capture_allowed".into(), st.dialog_capture_allowed.into());
                o.insert("running".into(), rt.as_ref().is_some_and(Runtime::running).into());
                o.insert("auto_update".into(), st.auto_update.into());
                if !st.access_note.is_empty() {
                    o.insert("access_note".into(), st.access_note.into());
                }
                if !st.verified.is_empty() {
                    o.insert("verified".into(), st.verified.into());
                }
                o.insert("official".into(), st.official.into());
                o.insert("source".into(), st.source.into());
                if !err.is_empty() {
                    o.insert("error".into(), err.into());
                }
                if let Some(s) = rt.map(|r| r.status()).filter(|s| !s.is_empty()) {
                    o.insert("status".into(), s.into());
                }
                o.insert("values".into(), Value::Object(vals));
                o.insert("size".into(), dir_size(&dir).into());
                v
            })
            .collect();
        out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        out
    }

    /// Коротко для /api/state: какие плагины стоят и включены.
    pub fn summary(&self) -> Value {
        let g = self.inner.lock().unwrap();
        let inst: Vec<&String> = g.plugins.keys().collect();
        let on: Vec<&String> = g.plugins.keys().filter(|id| g.state.get(*id).is_some_and(|s| s.enabled)).collect();
        json!({"installed": inst, "enabled": on, "builtin": modules::EMBEDDED_VOICE_IDS})
    }

    /// Сторонние плагины с правом `network` (для индивидуальных переключателей VPN).
    pub fn network_plugins(&self) -> Vec<(String, String)> {
        let g = self.inner.lock().unwrap();
        let mut out: Vec<(String, String)> = g
            .plugins
            .values()
            .filter(|p| {
                !modules::official_lua_service(&p.manifest.id)
                    && !matches!(p.manifest.id.as_str(), "youtube" | "chatgpt" | "openai" | "gemini" | "grok" | "elevenlabs" | "homeassistant" | "xiaomi" | "smartlife" | "yandexhome")
                    && p.manifest.permissions.iter().any(|perm| perm == "network")
            })
            .map(|p| (p.manifest.id.clone(), p.manifest.name.clone()))
            .collect();
        out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()).then_with(|| a.0.cmp(&b.0)));
        out
    }


}

pub fn read_manifest(dir: &Path) -> Result<Manifest, String> {
    let b = std::fs::read(dir.join("plugin.json")).map_err(|e| e.to_string())?;
    let m = parse_manifest(&b)?;
    m.validate()?;
    Ok(m)
}

/// plugin.json → манифест. Вместо сырой ошибки serde подсказываем, как записать поле (#461).
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, String> {
    serde_json::from_slice(bytes).map_err(|e| {
        serde_json::from_slice::<Value>(bytes).ok().and_then(|v| manifest_hint(&v)).unwrap_or_else(|| format!("plugin.json: {e}"))
    })
}

fn manifest_hint(v: &Value) -> Option<String> {
    fn options(fields: &Value) -> Option<String> {
        for f in fields.as_array()? {
            let strings = |o: &Value| o.as_array().is_some_and(|o| o.iter().all(Value::is_string));
            if f.get("options").is_some_and(|o| !strings(o)) {
                let key = f.get("key").and_then(Value::as_str).unwrap_or("?");
                return Some(format!(
                    "plugin.json: settings «{key}»: options — список строк-значений, например [\"off\", \"auto\"]. \
                     Подписи задайте отдельно: \"option_labels\": {{\"off\": \"Выключено\", \"auto\": \"Сам\"}}"
                ));
            }
            if let Some(hint) = f.get("fields").and_then(options) {
                return Some(hint);
            }
        }
        None
    }
    if let Some(hint) = v.get("settings").and_then(options) {
        return Some(hint);
    }
    let actions = v.get("actions")?;
    let Some(list) = actions.as_array() else {
        return Some("plugin.json: actions — список кнопок вида {\"id\": \"login\", \"label\": \"Войти\"}".into());
    };
    list.iter().position(|a| !(a.get("id").is_some_and(Value::is_string) && a.get("label").is_some_and(Value::is_string)))
        .map(|i| format!("plugin.json: actions[{i}]: нужна кнопка вида {{\"id\": \"login\", \"label\": \"Войти\"}}"))
}

pub fn dir_size(dir: &Path) -> u64 {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => n += dir_size(&e.path()),
                Ok(_) => n += e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => {}
            }
        }
    }
    n
}

pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "…" }
}

pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

#[cfg(test)]
mod tests {
    #[test]
    fn empty_lua_lists_do_not_break_tool_schemas() {
        let mut schema = json!({"type":"object","required":{},"properties":{
            "required":{"type":"string","enum":{}},
            "kind":{"type":"string","enum":["a","b"]},
            "list":{"type":"array","items":{"type":"object","properties":[],"required":{}}}
        },"anyOf":[]});
        tidy_schema(&mut schema);
        assert_eq!(schema, json!({"type":"object","properties":{
            "required":{"type":"string"},
            "kind":{"type":"string","enum":["a","b"]},
            "list":{"type":"array","items":{"type":"object","properties":{}}}
        }}));
        let good = json!({"type":"object","properties":{"q":{"type":"string"}},"required":["q"],"additionalProperties":false});
        let mut same = good.clone();
        tidy_schema(&mut same);
        assert_eq!(same, good);
    }

    #[test]
    fn plugin_svg_icons_are_names_in_root_and_inert() {
        assert!(icon_file("icon.svg") && icon_file("tree-lights_2.svg"));
        assert!(!icon_file("../icon.svg") && !icon_file("Icon.svg") && !icon_file(".svg") && !icon_file("bolt"));
        let ok = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 2l3 7h-6z"/></svg>"#;
        assert!(safe_svg(ok));
        assert!(safe_svg(b"<?xml version=\"1.0\"?>\n<svg viewBox=\"0 0 24 24\"><circle cx=\"12\" cy=\"12\" r=\"4\" fill=\"none\" stroke-width=\"1.5\"/></svg>"));
        for bad in [
            &b"<svg><script>alert(1)</script></svg>"[..],
            b"<svg onload=\"alert(1)\"></svg>",
            b"<svg><a href=\"javascript:alert(1)\">x</a></svg>",
            b"<svg><image href=\"https://evil.example/x.png\"/></svg>",
            b"<svg><foreignObject><div/></foreignObject></svg>",
            b"<html><svg/></html>",
        ] {
            assert!(!safe_svg(bad), "{}", String::from_utf8_lossy(bad));
        }
    }
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn subscription_requires_explicit_opt_in() {
        let mut m = Manifest {
            id: "sample-llm".into(), name: "Sample".into(), category: "assistant".into(),
            kind: "rust".into(), api: 2, arch: arch().into(), main: "plugin".into(),
            provides: vec!["llm".into(), "llm_chatgpt".into()], ..Default::default()
        };
        assert!(m.validate().is_err());
        m.settings.push(Setting { key: "use_chatgpt".into(), kind: "bool".into(),
            label: "ChatGPT".into(), default: Some(json!(true)), ..Default::default() });
        assert!(m.validate().is_err());
        m.settings[0].default = Some(json!(false));
        m.validate().unwrap();
        m.api = 1;
        assert!(m.validate().is_err());
        m.api = 2;
        m.provides.remove(0);
        assert!(m.validate().is_err());
    }

    #[test]
    fn manifest_errors_explain_options_and_actions() {
        let parse = |v: Value| parse_manifest(v.to_string().as_bytes()).map(|m| m.id);
        let select = json!({"key":"unit","type":"select","options":[{"value":"c","label":"Цельсий"}]});
        let err = parse(json!({"id":"x1","settings":[{"key":"list","type":"table","fields":[select]}]})).unwrap_err();
        assert!(err.contains("«unit»") && err.contains("option_labels"), "{err}");
        let err = parse(json!({"id":"x1","actions":[{"id":"login","label":"Войти"},{"id":"reset"}]})).unwrap_err();
        assert!(err.starts_with("plugin.json: actions[1]"), "{err}");
        // Прочие ошибки остаются ошибками serde.
        assert!(parse(json!({"id":1})).unwrap_err().starts_with("plugin.json: invalid type"));
        assert_eq!(parse(json!({"id":"x1","settings":[{"key":"unit","type":"select","options":["c","f"]}]})).unwrap(), "x1");
    }

    #[test]
    fn tls_roots_accept_only_the_known_root() {
        let mut m = Manifest {
            id: "gigachat".into(),
            name: "GigaChat".into(),
            kind: "lua".into(),
            main: "main.lua".into(),
            category: "assistant".into(),
            tls_roots: vec!["russian_trusted".into()],
            ..Default::default()
        };
        assert_eq!(m.validate(), Ok(()));
        m.tls_roots = vec!["any".into()];
        assert!(m.validate().unwrap_err().contains("tls_roots"));
        let parsed: Manifest = serde_json::from_value(json!({"id":"x1","tls_roots":["russian_trusted"]})).unwrap();
        assert_eq!(parsed.tls_roots, ["russian_trusted"]);
    }

    #[test]
    fn network_allow_normalizes_ports_and_checks_extreme_prefixes() {
        let permit = |host, rule: &str| permitted_host(host, "https://example.org", &[rule.into()]);
        assert!(permit("example.org", "https://example.org:443"));
        assert!(!permit("example.org", "http://example.org:80"));
        assert!(permit("192.0.2.4", "0.0.0.0/0"));
        assert!(!permit("example.org", "0.0.0.0/0"));
        assert!(!permit("192.0.2.5", "192.0.2.4/32"));
        assert!(permit("[2001:db8::4]", "::/0"));
        assert!(permit("[2001:db8::4]", "2001:db8::4/128"));
        assert!(!permit("[2001:db8::5]", "2001:db8::4/128"));
        for bad in ["not*a.host", "example.org:443", "https://me@example.org",
                    "https://example.org/../", "*.example..org", "https://*.example.org"] {
            assert!(network_rule(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn network_allow_accepts_hosts_origins_wildcards_and_cidr() {
        let manifest = |rules: Vec<&str>| Manifest {
            id: "demo".into(),
            name: "Demo".into(),
            kind: "lua".into(),
            main: "main.lua".into(),
            category: "fun".into(),
            network_allow: rules.into_iter().map(Into::into).collect(),
            ..Default::default()
        };
        let ok = manifest(vec![
            "api.example.com",
            "*.example.com",
            "https://api.example.com:8443",
            "10.0.0.0/8",
            "192.168.0.0/16",
            "fd00::/8",
            "::1/128",
        ]);
        assert_eq!(ok.validate(), Ok(()));
        for rule in ["192.168.0.0/33", "1.2.3.4/", "/24", "2001:db8::/129", "10.0.0.0/x",
                     "*", "*.", "https://", "https://api.example.com/v1"] {
            assert!(
                manifest(vec![rule]).validate().unwrap_err().contains("network_allow"),
                "{rule}"
            );
        }
        assert_eq!(manifest(Vec::new()).validate(), Ok(()));
        let parsed: Manifest = serde_json::from_value(json!({"id":"x1","network_allow":["192.168.0.0/16"]})).unwrap();
        assert_eq!(parsed.network_allow, ["192.168.0.0/16"]);
    }

    #[test]
    fn network_allow_from_settings_validates_manifest_and_keeps_origins_strict() {
        let base_manifest = |settings: Vec<Setting>, keys: Vec<&str>| Manifest {
            id: "demo".into(),
            name: "Demo".into(),
            kind: "lua".into(),
            main: "main.lua".into(),
            category: "media".into(),
            settings,
            network_allow_from_settings: keys.into_iter().map(Into::into).collect(),
            ..Default::default()
        };
        let text_setting = |key: &str, default: Option<&str>| Setting {
            key: key.into(),
            kind: "text".into(),
            default: default.map(|d| json!(d)),
            ..Default::default()
        };
        assert_eq!(base_manifest(vec![text_setting("server_url", None)], vec!["server_url"]).validate(), Ok(()));
        assert_eq!(base_manifest(vec![text_setting("server_url", Some("  "))], vec!["server_url"]).validate(), Ok(()));
        assert!(base_manifest(vec![], vec!["missing"]).validate().unwrap_err().contains("нет настройки"));
        let non_text = Setting { key: "flag".into(), kind: "bool".into(), ..Default::default() };
        assert!(base_manifest(vec![non_text], vec!["flag"]).validate().unwrap_err().contains("text"));
        assert!(base_manifest(vec![text_setting("server_url", Some("https://fixed.example"))], vec!["server_url"])
            .validate().unwrap_err().contains("default"));

        let mut cfg = serde_json::Map::new();
        cfg.insert("server_url".into(), json!(
            "https://music.example:8443/subsonic, wss://ws.example:9443/hub; ws://lan.example:8080/live, \
             plain.example *.wild.example 10.0.0.0/8 file:///etc/passwd https://user:pass@secret.example ftp://ftp.example"
        ));
        let eff = effective_network_allow(&["static.example".into()], &["server_url".into()], &cfg);
        assert!(permitted_host("static.example", "https://static.example", &eff));
        assert!(permitted_host("music.example", "https://music.example:8443", &eff));
        assert!(!permitted_host("music.example", "https://music.example:443", &eff));
        assert!(!permitted_host("music.example", "http://music.example:8443", &eff));
        assert!(permitted_host("ws.example", "https://ws.example:9443", &eff));
        assert!(permitted_host("lan.example", "http://lan.example:8080", &eff));
        assert!(permitted_host("plain.example", "https://plain.example:9999", &eff));
        assert!(!permitted_host("sub.wild.example", "https://sub.wild.example", &eff));
        assert!(!permitted_host("10.1.2.3", "http://10.1.2.3", &eff));
        assert!(!permitted_host("secret.example", "https://secret.example", &eff));
        assert!(!permitted_host("ftp.example", "ftp://ftp.example", &eff));
    }

    #[test]
    fn manifest_volume_controls_requires_rust_api2() {
        let mut m = Manifest {
            id: "bt".into(),
            name: "BT".into(),
            kind: "lua".into(),
            main: "main.lua".into(),
            arch: String::new(),
            api: 0,
            category: "media".into(),
            ..Default::default()
        };
        // volume_controls=true -> lua/api0 rejected
        m.volume_controls = true;
        let err = m.validate().unwrap_err();
        assert!(err.contains("volume_controls"), "{err}");
        assert!(err.contains("api: 2"), "{err}");

        // Вне Linux проверка платформы отклоняет любой Rust-пакет раньше проверки флага.
        m.kind = "rust".into();
        m.arch = arch().into();
        m.main = "bt".into();
        m.api = 1;
        let err = m.validate().unwrap_err();
        m.api = 2;
        if cfg!(target_os = "linux") {
            assert!(err.contains("volume_controls"), "{err}");
            m.validate().unwrap();
        } else {
            assert!(err.contains("архитектура"), "{err}");
            assert_eq!(m.validate().unwrap_err(), err);
        }
        assert_eq!(serde_json::to_value(&m).unwrap()["volume_controls"], true);
        m.volume_controls = false;
        assert!(serde_json::to_value(&m).unwrap().get("volume_controls").is_none());
    }

    #[test]
    fn ids_and_versions() {
        assert!(valid_id("vpn") && valid_id("my-plugin2") && !valid_id("A") && !valid_id("-x") && !valid_id("x"));
        assert!(newer("0.9.10", "0.9.9") && !newer("0.9.71", "0.9.71-rs") && newer("v1.0.0", "0.9.99"));
        assert!(!valid_tool_name("smart_home") && valid_tool_name("coin_flip"));
    }

    #[tokio::test]
    async fn embedded_voice_providers_work_and_clean_legacy_plugins() {
        let dir = std::env::temp_dir().join(format!("jarvis-builtin-{}", crate::settings::rand_hex(6)));
        for id in ["chatgpt", "gemini"] {
            let legacy = dir.join("plugins").join(id);
            std::fs::create_dir_all(&legacy).unwrap();
            std::fs::write(
                legacy.join("plugin.json"),
                json!({"id":id,"name":id,"version":"0.1.0","kind":"rust","category":"assistant","main":"plugin","api":1,"provides":[id]}).to_string(),
            ).unwrap();
            std::fs::write(legacy.join("plugin"), b"old-binary").unwrap();
        }
        let mut st = BTreeMap::new();
        st.insert("chatgpt", PluginState { official: true, ..Default::default() });
        std::fs::write(dir.join("plugins.json"), serde_json::to_vec(&st).unwrap()).unwrap();

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        assert!(!dir.join("plugins/chatgpt").exists());
        assert!(!dir.join("plugins/gemini").exists());
        assert!(host.list().is_empty());

        for id in modules::EMBEDDED_VOICE_IDS {
            let rt = host.provider(id).unwrap();
            assert!(rt.running());
            assert!(rt.is_service());
            assert!(host.official(id));
        }
        assert_eq!(host.provider("chatgpt").unwrap().request("login.status", Value::Null, Duration::from_secs(2)).await.unwrap(), Value::Null);
        assert_eq!(host.summary()["builtin"], json!(modules::EMBEDDED_VOICE_IDS));

        let fake_zip = install::tests::make_zip(&[
            ("plugin.json", r#"{"id":"chatgpt","name":"Old","version":"0.2.5","kind":"rust","category":"assistant","main":"plugin","api":1,"provides":["chatgpt"]}"#),
            ("plugin", "stub"),
        ]);
        match host.install(&fake_zip, crate::PLUGINS_REPO, true).await {
            Err(err) => assert!(err.contains("встроен"), "{err}"),
            Ok(_) => panic!("embedded provider zip must be rejected"),
        }

        host.stop_all().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn host_load_migrates_legacy_official_plugin_sources() {
        let dir = std::env::temp_dir().join(format!("jarvis-migrate-{}", crate::settings::rand_hex(6)));
        for id in ["yandexhome", "weather", "custom"] {
            let pdir = dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            let (kind, main, provides) = if id == "yandexhome" {
                ("lua", "main.lua", vec![id])
            } else {
                ("lua", "main.lua", vec![])
            };
            std::fs::write(
                pdir.join("plugin.json"),
                json!({
                    "id": id,
                    "name": id,
                    "version": "0.1.0",
                    "kind": kind,
                    "category": "other",
                    "main": main,
                    "provides": provides
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(pdir.join("main.lua"), "return {}").unwrap();
        }
        let mut st = BTreeMap::new();
        st.insert(
            "yandexhome",
            PluginState { official: true, source: "newfpv/YaJavis".into(), ..Default::default() },
        );
        st.insert(
            "weather",
            PluginState { official: true, source: "newfpv/YaJarvisTest".into(), ..Default::default() },
        );
        st.insert(
            "custom",
            PluginState { official: false, source: "other/repo".into(), ..Default::default() },
        );
        std::fs::write(dir.join("plugins.json"), serde_json::to_vec(&st).unwrap()).unwrap();

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let listed = host.list();
        let src_of = |id: &str| -> String {
            listed
                .iter()
                .find(|p| p["id"] == id)
                .unwrap()["source"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(src_of("yandexhome"), crate::PLUGINS_REPO);
        assert_eq!(src_of("weather"), crate::PLUGINS_REPO);
        assert_eq!(src_of("custom"), "other/repo");

        let saved: BTreeMap<String, PluginState> =
            serde_json::from_slice(&std::fs::read(dir.join("plugins.json")).unwrap()).unwrap();
        assert_eq!(saved["yandexhome"].source, crate::PLUGINS_REPO);
        assert_eq!(saved["weather"].source, crate::PLUGINS_REPO);
        assert_eq!(saved["custom"].source, "other/repo");

        host.stop_all().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn table_repeater_and_sequence_manifest_validation() {
        let mut m = Manifest {
            id: "android-tv".into(),
            name: "Android TV".into(),
            kind: "lua".into(),
            main: "main.lua".into(),
            category: "home".into(),
            settings: serde_json::from_value(json!([{
                "key": "commands",
                "label": "Команды",
                "type": "table",
                "reorder": true,
                "max_items": 50,
                "columns": [
                    {"key": "phrase", "label": "Фраза"},
                    {"key": "reply", "label": "Ответ"}
                ],
                "fields": [
                    {"key": "phrase", "label": "Голосовая команда", "type": "text", "section": "Распознавание"},
                    {"key": "reply", "label": "Ответ", "type": "text", "section": "Ответ"},
                    {
                        "key": "steps",
                        "label": "Последовательность шагов",
                        "type": "sequence",
                        "section": "Действия",
                        "reorder": true,
                        "fields": [
                            {"key": "kind", "label": "Тип", "type": "select", "options": ["key", "launch", "sleep"]},
                            {"key": "arg", "label": "Параметр", "type": "text"}
                        ]
                    }
                ]
            }])).unwrap(),
            ..Default::default()
        };
        assert_eq!(m.validate(), Ok(()));

        // Missing fields on table is rejected.
        let mut bad = m.clone();
        bad.settings[0].fields.clear();
        assert!(bad.validate().unwrap_err().contains("fields"));

        // Password inside collection is rejected.
        let mut bad_pw = m.clone();
        bad_pw.settings[0].fields.push(Setting {
            key: "secret".into(),
            label: "Secret".into(),
            kind: "password".into(),
            ..Default::default()
        });
        assert!(bad_pw.validate().unwrap_err().contains("password"));

        // Unknown column key is rejected.
        let mut bad_col = m.clone();
        bad_col.settings[0].columns.push(SettingColumn { key: "missing".into(), label: "X".into() });
        assert!(bad_col.validate().unwrap_err().contains("колонка"));

        // Exceeding nesting depth (4 levels of collections) is rejected.
        m.settings[0].fields[2].fields.push(serde_json::from_value(json!({
            "key": "deep1",
            "type": "repeater",
            "fields": [{
                "key": "deep2",
                "type": "repeater",
                "fields": [{"key": "x", "type": "text"}]
            }]
        })).unwrap());
        assert!(m.validate().unwrap_err().contains("глубина"));
    }

    #[test]
    fn table_group_controls_manifest_validation_and_backward_compatible_serialization() {
        let mut m = Manifest {
            id: "android-tv".into(),
            name: "Android TV".into(),
            kind: "lua".into(),
            main: "main.lua".into(),
            category: "home".into(),
            settings: serde_json::from_value(json!([{
                "key": "commands",
                "label": "Команды",
                "type": "table",
                "reorder": true,
                "max_items": 50,
                "group_by": "group",
                "group_none_label": "Без группы",
                "add_group_label": "Создать группу",
                "inline_editor": false,
                "row_toggle": true,
                "scroll": true,
                "columns": [{"key": "name", "label": "Название"}],
                "fields": [
                    {"key": "name", "label": "Название", "type": "text"},
                    {"key": "group", "label": "Группа", "type": "text", "hidden": true},
                    {"key": "enabled", "label": "Включено", "type": "bool", "hidden": true}
                ]
            }])).unwrap(),
            ..Default::default()
        };
        assert_eq!(m.validate(), Ok(()));
        let table = &m.settings[0];
        assert_eq!(table.group_by, "group");
        assert_eq!(table.group_none_label, "Без группы");
        assert_eq!(table.add_group_label, "Создать группу");
        assert_eq!(table.inline_editor, Some(false));
        assert!(table.row_toggle && table.scroll);
        assert!(table.fields.iter().any(|f| f.key == "group" && f.hidden));
        assert!(table.fields.iter().any(|f| f.key == "enabled" && f.hidden));
        // Явный inline_editor: false должен сохраняться в JSON (так его задаёт android-tv 0.10.2).
        let table_json = serde_json::to_value(table).unwrap();
        assert_eq!(table_json.get("inline_editor"), Some(&json!(false)));

        // Старые манифесты без новых ключей сериализуются как раньше.
        let legacy: Setting = serde_json::from_value(json!({
            "key": "title",
            "label": "Заголовок",
            "type": "text"
        })).unwrap();
        let legacy_json = serde_json::to_value(&legacy).unwrap();
        for key in [
            "group_by", "group_none_label", "add_group_label",
            "inline_editor", "row_toggle", "scroll", "hidden",
        ] {
            assert!(legacy_json.get(key).is_none(), "лишний ключ {key}");
        }

        // group_by должен ссылаться на существующее скалярное поле.
        let mut missing = m.clone();
        missing.settings[0].group_by = " ".into();
        assert!(missing.validate().unwrap_err().contains("group_by"));
        missing.settings[0].group_by = "missing".into();
        assert!(missing.validate().unwrap_err().contains("group_by"));

        let mut collection_target: Vec<Setting> = serde_json::from_value(json!([{
            "key": "commands",
            "label": "Команды",
            "type": "table",
            "group_by": "nested",
            "fields": [
                {"key": "nested", "type": "repeater", "fields": [{"key": "x", "type": "text"}]}
            ]
        }])).unwrap();
        m.settings = std::mem::take(&mut collection_target);
        assert!(m.validate().unwrap_err().contains("скалярное поле"));

        let no_enabled: Manifest = serde_json::from_value(json!({
            "id": "test", "name": "Test", "kind": "lua", "main": "main.lua", "category": "home",
            "settings": [{
                "key": "commands", "label": "Команды", "type": "table", "row_toggle": true,
                "fields": [{"key": "enabled", "type": "text"}]
            }]
        })).unwrap();
        assert!(no_enabled.validate().unwrap_err().contains("row_toggle"));
    }

    #[tokio::test]
    async fn table_and_sequence_settings_persist_edit_reorder_delete_with_20_rows() {
        let dir = std::env::temp_dir().join(format!("jarvis-sdk-table-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins").join("android-tv");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("plugin.json"),
            json!({
                "id": "android-tv",
                "name": "Android TV",
                "version": "1.0.0",
                "kind": "lua",
                "main": "main.lua",
                "category": "home",
                "settings": [{
                    "key": "commands",
                    "label": "Команды",
                    "type": "table",
                    "reorder": true,
                    "columns": [
                        {"key": "phrase", "label": "Команда"},
                        {"key": "reply", "label": "Ответ"}
                    ],
                    "fields": [
                        {"key": "phrase", "label": "Фраза", "type": "text", "section": "Распознавание"},
                        {"key": "reply", "label": "Ответ", "type": "text", "section": "Ответ"},
                        {
                            "key": "steps",
                            "label": "Шаги",
                            "type": "sequence",
                            "section": "Действия",
                            "reorder": true,
                            "fields": [
                                {"key": "kind", "label": "Тип", "type": "select", "options": ["key", "launch", "sleep"]},
                                {"key": "arg", "label": "Аргумент", "type": "text"}
                            ]
                        }
                    ]
                }]
            }).to_string(),
        ).unwrap();
        std::fs::write(pdir.join("main.lua"), "return {}").unwrap();

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;

        let mut rows: Vec<Value> = (1..=20)
            .map(|i| json!({
                "id": format!("cmd-{i}"),
                "phrase": format!("Команда {i}"),
                "reply": format!("Готово {i}"),
                "steps": [
                    {"kind": "key", "arg": "HOME"},
                    {"kind": "launch", "arg": "youtube"}
                ]
            }))
            .collect();

        let mut input = Map::new();
        input.insert("commands".into(), Value::Array(rows.clone()));
        host.set_settings("android-tv", &input).unwrap();

        // Edit one section of row 5, reorder its sequence steps, delete 2 rows.
        rows[4]["reply"] = json!("Включаю YouTube");
        rows[4]["steps"] = json!([
            {"kind": "launch", "arg": "youtube"},
            {"kind": "key", "arg": "HOME"}
        ]);
        rows.remove(18);
        rows.remove(0);

        let mut updated = Map::new();
        updated.insert("commands".into(), Value::Array(rows));
        host.set_settings("android-tv", &updated).unwrap();

        // Invalid select option inside sequence is rejected without corrupting saved state.
        let mut invalid = Map::new();
        invalid.insert("commands".into(), json!([{"phrase": "x", "steps": [{"kind": "bad"}]}]));
        assert!(host.set_settings("android-tv", &invalid).is_err());

        host.stop_all().await;

        let reloaded = Host::new(dir.clone(), Hooks::default());
        reloaded.load().await;
        let saved = reloaded.settings("android-tv");
        let saved_rows = saved["commands"].as_array().unwrap();
        assert_eq!(saved_rows.len(), 18);
        // Original row 5 moved to index 3 after removing row 0; untouched fields & metadata stay intact.
        assert_eq!(saved_rows[3]["id"], "cmd-5");
        assert_eq!(saved_rows[3]["phrase"], "Команда 5");
        assert_eq!(saved_rows[3]["reply"], "Включаю YouTube");
        assert_eq!(saved_rows[3]["steps"][0]["kind"], "launch");
        assert_eq!(saved_rows[3]["steps"][1]["kind"], "key");

        reloaded.stop_all().await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn conditional_settings_are_bounded_and_typed() {
    let val=json!([{"key":"model","type":"select","options":["A","B"],"default":"A"},
        {"key":"workspace","type":"text","required_if":[{"key":"model","one_of":["B"]}]}]);
    let fields: Vec<Setting>=serde_json::from_value(val.clone()).unwrap();
    validate_settings(&fields,0).unwrap();
    for (m,ok) in [("A",true),("B",false)] {
        assert_eq!(validate_candidate(&fields,json!({"model":m}).as_object().unwrap()).is_ok(),ok);
    }
    assert!(validate_candidate(&fields,json!({"model":"B","workspace":"x"}).as_object().unwrap()).is_ok());
    for r in [json!({"key":"unknown","one_of":["A"]}), json!({"key":"model","one_of":["X"]}),
        json!({"key":"model","one_of":[]}), json!({"key":"workspace","one_of":["A"]})] {
        let mut v=val.clone();
        v[1]["visible_if"]=json!([r]);
        let fields:Vec<Setting>=serde_json::from_value(v).unwrap();
        assert!(validate_settings(&fields,0).is_err());
    }
    assert!(serde_json::from_value::<Condition>(json!({"key":"model","one_of":["A"],"eval":"x"})).is_err());
    // Короткая запись: поле видно, пока включён переключатель выше.
    let hours = json!([{"key":"quiet","type":"bool"},{"key":"from","type":"text","options_source":"time","visible_if":"quiet"}]);
    let switch: Vec<Setting> = serde_json::from_value(hours.clone()).unwrap();
    assert!(validate_settings(&switch, 0).is_ok());
    let seen = |values: Value| matches_all(&switch[1].visible_if, values.as_object().unwrap());
    assert!(seen(json!({"quiet": true})));
    assert!(!seen(json!({"quiet": false})) && !seen(json!({})));
    let mut lost = hours;
    lost[1]["visible_if"] = json!("nothing");
    let lost: Vec<Setting> = serde_json::from_value(lost).unwrap();
    assert!(validate_settings(&lost, 0).is_err());
    assert!(validate_setting_value(&fields[1], &json!({}),0).is_err());
}

#[test]
fn row_joins_only_neighbouring_simple_fields() {
    let ok = |v: Value| validate_settings(&serde_json::from_value::<Vec<Setting>>(v).unwrap(), 0);
    let link = json!([
        {"key": "persona", "type": "select", "row": "link"},
        {"key": "account", "type": "select", "row": "link"},
        {"key": "linked", "type": "bool", "row": "link"},
        {"key": "note", "type": "text"},
    ]);
    ok(link.clone()).unwrap();
    for (i, patch) in [
        (3usize, json!({"key": "note", "type": "text", "row": "link"})), // не рядом: между ними поле без row
        (1, json!({"key": "account", "type": "textarea", "row": "link"})),
        (1, json!({"key": "account", "type": "select", "row": "link", "section": "Ещё"})),
        (1, json!({"key": "account", "type": "select", "row": "Связь"})),
    ] {
        let mut v = link.clone();
        v[i] = patch;
        if i == 3 { v[2]["row"] = json!(""); }
        assert!(ok(v).is_err(), "{i}");
    }
    let five: Vec<Value> = (0..5).map(|i| json!({"key": format!("f{i}"), "type": "text", "row": "wide"})).collect();
    assert!(ok(Value::Array(five[..4].to_vec())).is_ok());
    assert!(ok(Value::Array(five)).is_err());
    let nested = json!([{"key": "rows", "type": "table", "fields": [{"key": "a", "type": "text", "row": "r"}]}]);
    assert!(ok(nested).is_err());
    assert!(serde_json::to_value(&serde_json::from_value::<Setting>(json!({"key": "a"})).unwrap()).unwrap().get("row").is_none());
}

#[tokio::test]
async fn volume_controls_skip_plugins_without_flag_or_stopped() {
    let host = Host::new(std::env::temp_dir().join("jarvis-test-volume"), Hooks::default());
    {
        let mut g = host.inner.lock().unwrap();
        g.plugins.insert(
            "plain".into(),
            Plugin {
                manifest: Manifest {
                    id: "plain".into(),
                    name: "Plain".into(),
                    kind: "rust".into(),
                    main: "plain".into(),
                    arch: arch().into(),
                    api: 2,
                    category: "media".into(),
                    ..Default::default()
                },
                dir: std::path::PathBuf::from("/tmp/plain"),
                rt: None,
                err: String::new(),
            },
        );
        g.plugins.insert(
            "bt".into(),
            Plugin {
                manifest: Manifest {
                    id: "bt".into(),
                    name: "BT".into(),
                    kind: "rust".into(),
                    main: "bt".into(),
                    arch: arch().into(),
                    api: 2,
                    category: "media".into(),
                    volume_controls: true,
                    ..Default::default()
                },
                dir: std::path::PathBuf::from("/tmp/bt"),
                rt: None,
                err: String::new(),
            },
        );
    }
    let controls = host.player_volume_controls().await;
    assert!(controls.is_empty());
    // no volume_controls flag -> set_player_volume rejects
    let err = host.set_player_volume("plain", "x", 10.0).await.unwrap_err();
    assert!(err.contains("no volume controls"), "{err}");
    // has flag but not running -> rejects
    let err = host.set_player_volume("bt", "x", 10.0).await.unwrap_err();
    assert!(err.contains("not running"), "{err}");
    // missing plugin
    let err = host.set_player_volume("missing", "x", 10.0).await.unwrap_err();
    assert!(err.contains("not found"), "{err}");
    // non-finite
    let err = host.set_player_volume("bt", "x", f64::NAN).await.unwrap_err();
    assert!(err.contains("finite"), "{err}");
}

#[tokio::test]
async fn conditional_section_is_atomic_and_retains_password_and_collection() {
    let dir = std::env::temp_dir().join(format!("jarvis-section-{}", crate::settings::rand_hex(6)));
    let path = dir.join("plugins/fixture");
    std::fs::create_dir_all(&path).unwrap();
    let m = json!({"id":"fixture","name":"Demo","version":"1.0.0","kind":"lua","main":"main.lua",
        "category":"home","settings":[
        {"key":"mode","type":"select","default":"A","options":["A","B"]},
        {"key":"secret","type":"password","section":"Advanced",
            "visible_if":[{"key":"mode","one_of":["B"]}],"required_if":[{"key":"mode","one_of":["B"]}]},
        {"key":"items","type":"repeater","section":"Advanced","required":true,
            "visible_if":[{"key":"mode","one_of":["B"]}],"fields":[{"key":"title","type":"text","section":"Text"}]}
    ]});
    std::fs::write(path.join("plugin.json"),m.to_string()).unwrap();
    std::fs::write(path.join("main.lua"),"return {}").unwrap();
    let h = Host::new(dir.clone(), Hooks::default());
    h.load().await;
    let save = |v: Value| h.set_settings("fixture", v.as_object().unwrap());
    assert!(save(json!({"mode":"B","items":[]})).is_err());
    assert_eq!(h.settings("fixture")["mode"],"A");
    save(json!({"mode":"B","items":[{"title":"one"}],"secret":"synthetic-only"})).unwrap();
    assert!(!json!(h.list()).to_string().contains("synthetic-only"));
    save(json!({"secret":""})).unwrap();
    assert!(save(json!({"secret":null})).is_err());
    assert!(save(json!({"items":[]})).is_err());
    save(json!({"mode":"A"})).unwrap();
    assert!(save(json!({"items":[]})).is_err());
    assert!(save(json!({"secret":null})).is_err());
    save(json!({"mode":"B"})).unwrap();
    let saved = h.settings("fixture");
    assert_eq!(saved["items"][0]["title"],"one");
    assert_eq!(saved["secret"],"synthetic-only");
    h.stop_all().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn readonly_setting_roundtrips_and_is_omitted_when_false() {
    let fields: Vec<Setting> = serde_json::from_value(json!([
        {"key": "status", "label": "Статус", "type": "text", "readonly": true, "default": "ok"},
        {"key": "editable", "type": "text", "readonly": false},
        {"key": "implicit", "type": "text"},
        {"key": "rows", "type": "table", "readonly": true, "default": [],
            "fields": [{"key": "name", "type": "text", "readonly": true}]}
    ])).unwrap();
    assert!(fields[0].readonly);
    assert!(!fields[1].readonly && !fields[2].readonly && fields[3].readonly);
    assert!(fields[3].fields[0].readonly);
    validate_settings(&fields, 0).unwrap();

    let encoded = serde_json::to_value(&fields).unwrap();
    assert_eq!(encoded[0]["readonly"], json!(true));
    assert!(encoded[1].get("readonly").is_none());
    assert!(encoded[2].get("readonly").is_none());
    assert_eq!(encoded[3]["fields"][0]["readonly"], json!(true));

    // Значение readonly-поля валидируется и нормализуется как обычное.
    assert_eq!(validate_setting_value(&fields[0], &json!("ready"), 0).unwrap(), json!("ready"));
    assert_eq!(validate_setting_value(&fields[3], &json!([]), 0).unwrap(), json!([]));
    let mut values = Map::new();
    values.insert("status".into(), json!("ready"));
    values.insert("rows".into(), json!([]));
    validate_candidate(&fields, &values).unwrap();
}

#[test]
fn reset_setting_roundtrips_and_is_omitted_when_false() {
    let fields: Vec<Setting> = serde_json::from_value(json!([
        {"key": "port", "label": "HTTP-порт UPnP", "type": "number", "reset": true, "default": 49152},
        {"key": "enabled", "type": "bool", "reset": false, "default": false},
        {"key": "implicit", "type": "text"},
        {"key": "rows", "type": "table", "reset": true, "default": [],
            "fields": [
                {"key": "name", "type": "text", "reset": true, "default": "x"},
                {"key": "plain", "type": "text"}
            ]}
    ])).unwrap();
    assert!(fields[0].reset);
    assert!(!fields[1].reset && !fields[2].reset && fields[3].reset);
    assert!(fields[3].fields[0].reset && !fields[3].fields[1].reset);
    validate_settings(&fields, 0).unwrap();

    let encoded = serde_json::to_value(&fields).unwrap();
    assert_eq!(encoded[0]["reset"], json!(true));
    assert!(encoded[1].get("reset").is_none());
    assert!(encoded[2].get("reset").is_none());
    assert_eq!(encoded[3]["reset"], json!(true));
    assert_eq!(encoded[3]["fields"][0]["reset"], json!(true));
    assert!(encoded[3]["fields"][1].get("reset").is_none());

    // reset — только флаг UI: значение валидируется и нормализуется как обычное.
    assert_eq!(validate_setting_value(&fields[0], &json!(49153), 0).unwrap(), json!(49153));
    assert_eq!(validate_setting_value(&fields[3], &json!([]), 0).unwrap(), json!([]));
}

#[tokio::test]
async fn readonly_settings_cannot_be_overwritten_with_a_partial_save() {
    let dir = std::env::temp_dir().join(format!("jarvis-readonly-{}", crate::settings::rand_hex(6)));
    let host = Host::new(dir.clone(), Hooks::default());
    std::fs::create_dir_all(&dir).unwrap();
    let fields = serde_json::from_value(json!([
        {"key":"active","type":"bool","readonly":true,"default":true},
        {"key":"info","type":"text","readonly":true,"required":true,"visible_if":"active"},
        {"key":"level","type":"number","reset":true,"default":0,"visible_if":"active"}
    ])).unwrap();
    host.inner.lock().unwrap().plugins.insert("view".into(), Plugin {
        manifest: Manifest { id:"view".into(), settings:fields, ..Manifest::default() },
        dir:dir.clone(), rt:None, err:String::new(),
    });
    let save = |values:Value| host.set_settings("view", values.as_object().unwrap());
    save(json!({"level":10})).unwrap();
    assert!(save(json!({"active":false,"level":0})).is_err());
    assert!(save(json!({"info":null})).is_err());
    assert_eq!(host.settings("view")["level"],10);
    assert_eq!(host.settings("view")["active"],true);
    save(json!({"level":0})).unwrap();
    assert_eq!(host.settings("view")["level"],0);
    std::fs::remove_dir_all(dir).unwrap();
}
