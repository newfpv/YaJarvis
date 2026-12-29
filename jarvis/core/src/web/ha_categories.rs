//! Категория меняет только расположение карточки на странице «Умный дом».
use super::{App, bad, reply};
use crate::settings::{HaCategories, has_all, rand_hex};
use axum::{Json, extract::State, http::StatusCode, response::Response};
use serde::Deserialize;
use serde_json::json;
use std::io;

// Идентификаторы встроенных разделов из model.js.
const BUILTIN: [(&str, &str); 9] = [
    ("light", "Свет"),
    ("climate", "Климат"),
    ("power", "Розетки и реле"),
    ("cover", "Шторы"),
    ("vacuum", "Уборка"),
    ("media", "Медиа"),
    ("security", "Безопасность"),
    ("sensor", "Датчики"),
    ("other", "Прочее"),
];

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
    Create { name: String, key: Option<String>, icon: Option<String> },
    Rename { id: String, name: String, icon: Option<String> },
    Icon { id: String, icon: String },
    Delete { id: String },
    Assign { key: String, id: String },
}

fn assign(layout: &mut HaCategories, key: String, id: String) -> Result<(), &'static str> {
    // Ключ buildUnits: device_id для прибора, e:entity_id для отдельного канала.
    if key.is_empty() || key.len() > 256 || key.contains(char::is_whitespace) || key.contains(char::is_control) {
        return Err("Некорректный ключ карточки");
    }
    if id.is_empty() {
        layout.assignments.remove(&key);
    } else {
        if !BUILTIN.iter().any(|(key, _)| *key == id) && !layout.custom.contains_key(&id) {
            return Err("Категория не найдена");
        }
        if layout.assignments.len() >= 2048 && !layout.assignments.contains_key(&key) {
            return Err("Достигнут лимит назначений");
        }
        layout.assignments.insert(key, id);
    }
    Ok(())
}

// Пустая строка восстанавливает штатную иконку, отсутствие поля оставляет выбор без изменений.
fn set_icon(layout: &mut HaCategories, id: &str, icon: &str) -> Result<(), &'static str> {
    if icon.is_empty() {
        layout.icons.remove(id);
    } else {
        if !matches!(
            icon,
            "folder" | "home" | "coffee" | "washer" | "paw" | "plant" | "monitor" | "wifi"
                | "bulb" | "main" | "sun" | "sunrise" | "thermo" | "fan" | "drop" | "blinds"
                | "plug" | "bolt" | "battery" | "gauge" | "sensor" | "clock" | "vacuum" | "sparkles"
                | "lock" | "door" | "camera" | "motion" | "tv" | "speaker" | "mic" | "dots"
        ) {
            return Err("Неизвестная иконка");
        }
        layout.icons.insert(id.to_owned(), icon.to_owned());
    }
    Ok(())
}

fn apply(layout: &mut HaCategories, change: Change) -> Result<(), &'static str> {
    let label = |raw: &str, except: &str| {
        let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() || name.chars().count() > 40 || name.contains(char::is_control) {
            return Err("Введите название от 1 до 40 символов");
        }
        let folded = name.to_lowercase();
        if BUILTIN.iter().any(|(_, n)| n.to_lowercase() == folded)
            || layout.custom.iter().any(|(id, n)| id != except && n.to_lowercase() == folded)
        {
            return Err("Такая категория уже есть");
        }
        Ok(name)
    };
    match change {
        Change::Create { name, key, icon } => {
            if layout.custom.len() >= 32 {
                return Err("Можно создать до 32 категорий");
            }
            let name = label(&name, "")?;
            let id = format!("custom-{}", rand_hex(8));
            if let Some(icon) = icon {
                set_icon(layout, &id, &icon)?;
            }
            layout.custom.insert(id.clone(), name);
            if let Some(key) = key {
                assign(layout, key, id)?;
            }
        }
        Change::Rename { id, name, icon } => {
            let name = label(&name, &id)?;
            if !layout.custom.contains_key(&id) {
                return Err("Категория не найдена");
            }
            if let Some(icon) = icon {
                set_icon(layout, &id, &icon)?;
            }
            layout.custom.insert(id, name);
        }
        Change::Icon { id, icon } => {
            if !BUILTIN.iter().any(|(key, _)| *key == id) {
                return Err("Встроенная категория не найдена");
            }
            set_icon(layout, &id, &icon)?;
        }
        Change::Delete { id } => {
            layout.custom.remove(&id).ok_or("Категория не найдена")?;
            layout.icons.remove(&id);
            layout.assignments.retain(|_, cat| cat != &id);
        }
        Change::Assign { key, id } => assign(layout, key, id)?,
    }
    Ok(())
}

pub async fn update(State(app): State<App>, Json(change): Json<Change>) -> Response {
    // Store применяет правку к копии актуальных настроек под блокировкой.
    match app.store.update(|s| -> io::Result<()> {
        if !has_all(&s.home_assistant, &["url", "token"]) {
            return Err(io::Error::other("Сначала подключите Home Assistant"));
        }
        apply(&mut s.ha_categories, change).map_err(io::Error::other)
    }) {
        Ok(()) => reply(StatusCode::OK, app.store.with(|s| json!(s.ha_categories))),
        Err(e) => bad(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_keeps_assignments_and_delete_restores_auto() {
        let mut layout = HaCategories::default();
        let card = "kettle".to_string();
        apply(&mut layout, Change::Create { name: "  Бытовая   техника ".into(), key: Some(card.clone()), icon: Some("coffee".into()) })
            .unwrap();
        let id = layout.assignments[&card].clone();
        assert_eq!(layout.custom[&id], "Бытовая техника");
        apply(&mut layout, Change::Rename { id: id.clone(), name: "Кухня".into(), icon: None }).unwrap();
        assert_eq!(layout.custom[&layout.assignments[&card]], "Кухня");
        assert_eq!(layout.icons[&id], "coffee");
        let rename = |icon: &str| Change::Rename { id: id.clone(), name: "Приборы".into(), icon: Some(icon.into()) };
        assert!(apply(&mut layout, rename("<svg>")).is_err());
        assert_eq!(layout.custom[&id], "Кухня");
        apply(&mut layout, rename("washer")).unwrap();
        assert_eq!(layout.icons[&id], "washer");
        let channel = "e:switch.fan".to_string();
        apply(&mut layout, Change::Assign { key: channel.clone(), id: "climate".into() }).unwrap();
        apply(&mut layout, Change::Delete { id }).unwrap();
        assert!(layout.icons.is_empty());
        assert!(!layout.assignments.contains_key(&card));
        assert_eq!(layout.assignments[&channel], "climate");
        apply(&mut layout, Change::Assign { key: channel, id: String::new() }).unwrap();
        assert!(layout.assignments.is_empty());
    }

    #[test]
    fn builtin_icon_can_be_changed_and_reset_without_custom_categories() {
        let mut layout = HaCategories::default();
        let change = |id: &str, icon: &str| Change::Icon { id: id.into(), icon: icon.into() };
        assert!(apply(&mut layout, change("unknown", "bulb")).is_err());
        assert!(apply(&mut layout, change("light", "unknown")).is_err());
        apply(&mut layout, change("light", "sun")).unwrap();
        let saved: crate::settings::Settings = serde_json::from_value(json!({"ha_categories": layout})).unwrap();
        assert_eq!(json!(saved)["ha_categories"]["icons"]["light"], "sun");
        apply(&mut layout, change("light", "")).unwrap();
        assert!(layout.icons.is_empty());
    }

    #[test]
    fn persists_separately_and_resets_only_when_switching_homes() {
        use crate::settings::{Settings, Store};
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(json!(old).get("ha_categories").is_none());
        let dir = std::env::temp_dir().join(format!("jarvis-categories-{}", rand_hex(6)));
        let path = dir.join("settings.json");
        let store = Store::open(&path).unwrap();
        let config = json!({"url":"https://ha.example.org"});
        let change = serde_json::from_value(json!({"op":"create", "key":"dev", "name":"Техника", "icon":"coffee"})).unwrap();
        store
            .update(|s| -> io::Result<()> {
                s.set_home_assistant(config.clone());
                apply(&mut s.ha_categories, change).map_err(io::Error::other)
            })
            .unwrap();
        let mut settings = Store::open(&path).unwrap().get();
        assert_eq!(settings.home_assistant, config);
        settings.set_home_assistant(json!({"url":"https://ha.example.org","rooms":[]}));
        let layout = &settings.ha_categories;
        assert_eq!(layout.custom[&layout.assignments["dev"]], "Техника");
        assert_eq!(layout.icons[&layout.assignments["dev"]], "coffee");
        settings.set_home_assistant(json!({"url":"https://other.example.org"}));
        assert!(settings.ha_categories.custom.is_empty());
        assert!(settings.ha_categories.icons.is_empty());
        assert!(settings.ha_categories.assignments.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_invalid_changes() {
        let mut layout = HaCategories::default();
        let create = |s: &str| Change::Create { name: s.into(), key: None, icon: None };
        apply(&mut layout, create("Питомцы")).unwrap();
        for name in [" ", " питомЦЫ ", " свет ", &"a".repeat(41)] {
            assert!(apply(&mut layout, create(name)).is_err());
        }
        assert!(apply(&mut layout, Change::Delete { id: "light".into() }).is_err());
        assert!(apply(&mut layout, Change::Assign { key: "card".into(), id: "missing".into() }).is_err());
        assert_eq!(layout.custom.len(), 1);
        assert!(layout.assignments.is_empty());
    }
}
