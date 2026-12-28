//! Тип плагина: что именно он добавляет. По типам фильтрует каталог.
//!
//! Новые плагины указывают `types` сами: в `plugin.json` своего репозитория, а официальные ещё и
//! в `plugins/index.json`. У вышедших раньше поля нет, их тип выводим из `provides`.
use super::{Manifest, newer};
use serde_json::Value;
use std::{collections::HashMap, sync::OnceLock};

/// id, название в панели, пояснение для авторов.
pub const TYPES: &[(&str, &str, &str)] = &[
    ("voice", "Разговор голосом", "живой разговор целиком: слышит, думает и отвечает голосом"),
    ("llm", "Нейросеть", "текстовая модель для ответов"),
    ("tts", "Озвучка ответов", "синтез речи"),
    ("stt", "Распознавание речи", "речь в текст"),
    ("music", "Источник музыки", "источник для плеера"),
    ("home", "Управление техникой", "управление техникой и датчиками"),
    ("tools", "Новые команды", "голосовые команды и инструменты ассистента"),
    ("widget", "Виджет на главной", "карточка на главной странице панели"),
    ("network", "VPN и сеть", "маршрут трафика и подключение"),
    ("wake", "Слово активации", "обучение и модели слова"),
    ("other", "Другое", "ничего из перечисленного"),
];
const MAX: usize = 3;
/// Плагин для этой версии ядра и новее обязан указать `types`.
pub const SINCE_CORE: &str = "0.11.9";
/// Репозиторий, созданный с этого дня, без `types` в каталог не попадает.
pub const SINCE_DATE: &str = "2027-01-15";

fn list() -> String {
    TYPES.iter().map(|t| t.0).collect::<Vec<_>>().join(", ")
}

/// От одного до трёх известных типов без повторов.
fn check(types: &[String]) -> Result<(), String> {
    let known = |t: &String| TYPES.iter().any(|x| x.0 == t);
    let repeats = types.iter().enumerate().any(|(i, t)| types[..i].contains(t));
    if types.is_empty() || types.len() > MAX || repeats || !types.iter().all(known) {
        return Err(format!("types плагина — от одного до трёх разных значений из: {}", list()));
    }
    Ok(())
}

fn infer(provides: &[String], widgets: bool) -> Vec<String> {
    let mut out: Vec<&str> = Vec::new();
    for cap in provides {
        let kind = match cap.as_str() {
            "realtime" | "chatgpt" | "openai" | "gemini" | "grok" => "voice",
            "llm" => "llm",
            "tts" | "elevenlabs" => "tts",
            "stt" | "local_stt" | "vosk" => "stt",
            "music" | "youtube" | "yandex-music" => "music",
            "homeassistant" | "xiaomi" | "smartlife" | "yandexhome" => "home",
            "vpn" => "network",
            "training" => "wake",
            _ => continue,
        };
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    // Команды и инструменты есть почти у всех: типом они становятся, когда ничего точнее нет.
    if out.is_empty() && provides.iter().any(|c| matches!(c.as_str(), "tools" | "commands" | "events")) {
        out.push("tools");
    }
    if widgets {
        out.push("widget");
    }
    if out.is_empty() {
        out.push("other");
    }
    out.truncate(MAX);
    out.into_iter().map(str::to_owned).collect()
}

/// Типы официальных плагинов: каталог на GitHub может быть ещё без них.
fn bundled(id: &str) -> Option<Vec<String>> {
    static INDEX: OnceLock<HashMap<String, Vec<String>>> = OnceLock::new();
    INDEX
        .get_or_init(|| {
            let index: Value = serde_json::from_str(include_str!("../../../../plugins/index.json")).unwrap_or_default();
            index["plugins"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| Some((p["id"].as_str()?.to_owned(), declared(p)?)))
                .collect()
        })
        .get(id)
        .cloned()
}

/// Типы из записи каталога или манифеста, если они там есть и верны.
fn declared(item: &Value) -> Option<Vec<String>> {
    let types: Vec<String> = serde_json::from_value(item["types"].clone()).ok()?;
    check(&types).ok().map(|()| types)
}

pub fn official(item: &Value) -> Vec<String> {
    declared(item).or_else(|| bundled(item["id"].as_str()?)).unwrap_or_else(|| vec!["other".into()])
}

/// Типы плагина сообщества. `Err` — он новый, а поля нет: в каталог такой не берём.
pub fn community(manifest: &Value, created: &str) -> Result<Vec<String>, ()> {
    if let Some(types) = declared(manifest) {
        return Ok(types);
    }
    let modern = manifest["min_core"].as_str().is_some_and(needs_types);
    if modern || created >= SINCE_DATE || !manifest["types"].is_null() {
        return Err(());
    }
    let provides: Vec<String> = serde_json::from_value(manifest["provides"].clone()).unwrap_or_default();
    Ok(infer(&provides, manifest["widgets"].as_array().is_some_and(|w| !w.is_empty())))
}

fn needs_types(min_core: &str) -> bool {
    !min_core.is_empty() && !newer(SINCE_CORE, min_core)
}

impl Manifest {
    pub fn plugin_types(&self) -> Vec<String> {
        if self.types.is_empty() { infer(&self.provides, !self.widgets.is_empty()) } else { self.types.clone() }
    }

    pub(super) fn validate_types(&self) -> Result<(), String> {
        if !self.types.is_empty() {
            return check(&self.types);
        }
        if self.kind != "module" && needs_types(&self.min_core) {
            return Err(format!("Плагину для Джарвиса {SINCE_CORE} и новее нужно поле types: что он добавляет, из списка {}", list()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn types(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn older_plugins_get_a_type_from_what_they_do() {
        for (provides, want) in [
            (&["tools", "commands", "music"][..], &["music"][..]),
            (&["stt", "tts"], &["stt", "tts"]),
            (&["stt", "local_stt"], &["stt"]),
            (&["llm", "commands"], &["llm"]),
            (&["commands"], &["tools"]),
            (&["yandexhome"], &["home"]),
            (&["vpn"], &["network"]),
            (&["realtime"], &["voice"]),
            (&[], &["other"]),
        ] {
            assert_eq!(infer(&types(provides), false), want, "{provides:?}");
        }
        assert_eq!(infer(&types(&["tools"]), true), ["tools", "widget"]);
    }

    #[test]
    fn new_plugins_must_name_their_type() {
        let manifest = |min_core: &str, list: &[&str]| Manifest {
            kind: "lua".into(), min_core: min_core.into(), types: types(list), provides: types(&["tts"]), ..Default::default()
        };
        for old in ["", "0.10.35", "0.11.8"] {
            assert_eq!(manifest(old, &[]).validate_types(), Ok(()), "{old}");
            assert_eq!(manifest(old, &[]).plugin_types(), ["tts"]);
        }
        for new in ["0.11.9", "0.12", "1.0.0"] {
            assert!(manifest(new, &[]).validate_types().unwrap_err().contains("types"), "{new}");
            assert_eq!(manifest(new, &["music", "tts"]).validate_types(), Ok(()));
        }
        // Указанный неверно тип — ошибка у любого плагина.
        for bad in [&["musik"][..], &["tts", "tts"], &["tts", "stt", "llm", "music"]] {
            assert!(manifest("", bad).validate_types().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn catalogue_hides_new_repositories_without_a_type() {
        let old = json!({"provides": ["stt"], "min_core": "0.11.0"});
        assert_eq!(community(&old, "2026-10-01T10:00:00Z"), Ok(types(&["stt"])));
        assert_eq!(community(&old, "2027-01-15T00:00:01Z"), Err(()));
        assert_eq!(community(&json!({"provides": ["stt"], "min_core": "0.11.9"}), "2026-10-01"), Err(()));
        assert_eq!(community(&json!({"types": ["tts"], "provides": ["stt"]}), "2028-01-01"), Ok(types(&["tts"])));
        assert_eq!(community(&json!({"types": ["нет"], "provides": ["stt"]}), "2026-10-01"), Err(()));
    }

    /// Каждая запись каталога и каждый пример называют тип явно: так же, как требуем от авторов.
    #[test]
    fn index_and_examples_name_every_type() {
        let index: Value = serde_json::from_str(include_str!("../../../../plugins/index.json")).unwrap();
        for item in index["plugins"].as_array().unwrap() {
            assert!(declared(item).is_some(), "в plugins/index.json у «{}» нет верного types", item["id"]);
        }
        for example in [include_str!("../../../../plugins/examples/lua-coin/plugin.json"), include_str!("../../../../plugins/examples/lua-openrouter/plugin.json")] {
            assert!(declared(&serde_json::from_str(example).unwrap()).is_some(), "{example}");
        }
        assert_eq!(official(&json!({"id": "weather"})), ["tools"], "каталог на GitHub ещё без types");
        assert_eq!(official(&json!({"id": "unknown"})), ["other"]);
    }
}
