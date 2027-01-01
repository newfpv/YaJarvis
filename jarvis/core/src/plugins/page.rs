//! Живая страница плагина: плагин на ходу подставляет в свои настройки варианты, подсказки и значения.
//! Рисует всё панель, разметку плагин не присылает.
use super::{Host, Runtime, Setting};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::time::Duration;

const MAX_OPTIONS: usize = 500;
/// Больше этого панель за раз не присылает.
pub const REQUEST_MAX: usize = 300 * 1024;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    /// Что сейчас стоит в полях, даже если человек ещё не сохранил.
    values: Map<String, Value>,
    /// Какое поле только что поменяли.
    changed: String,
}

fn text(v: Option<&Value>, max: usize) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.trim().chars().take(max).collect()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Варианты списка: строки, числа или `{value, label}`.
fn options(raw: &Value) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    raw.as_array().into_iter().flatten()
        .filter_map(|o| {
            let value = text(o.get("value").or(Some(o)), 512)?;
            let label = text(o.get("label"), 120).filter(|l| !l.is_empty()).unwrap_or_else(|| value.clone());
            seen.insert(value.clone()).then(|| json!({"value": value, "label": label}))
        })
        .take(MAX_OPTIONS)
        .collect()
}

/// Оставить только то, что плагин вправе менять в уже объявленных полях.
fn fields(declared: &[Setting], raw: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    for s in declared {
        let Some(given) = raw.get(&s.key).and_then(Value::as_object) else { continue };
        let mut field = Map::new();
        for (key, max) in [("label", 120), ("hint", 400), ("unit", 16)] {
            if let Some(v) = text(given.get(key), max) { field.insert(key.into(), v.into()); }
        }
        for key in ["min", "max", "step"] {
            if let Some(v) = given.get(key).filter(|v| v.is_number()) { field.insert(key.into(), v.clone()); }
        }
        if let Some(hidden) = given.get("hidden").and_then(Value::as_bool) { field.insert("hidden".into(), hidden.into()); }
        // Цвет подсказки: только из набора темы.
        let tone = super::widget::valid_tone(given.get("tone").and_then(Value::as_str).unwrap_or(""));
        if !tone.is_empty() { field.insert("tone".into(), tone.into()); }
        if s.kind == "select" && let Some(list) = given.get("options") {
            field.insert("options".into(), options(list).into());
        }
        // Секрет в панель не попадает никогда.
        if s.kind != "password" && let Some(value) = given.get("value").filter(|v| !v.is_null()) {
            // Пустой список в Lua неотличим от пустого объекта.
            let empty = !s.fields.is_empty() && value.as_object().is_some_and(Map::is_empty);
            let value = if empty { json!([]) } else { value.clone() };
            if super::validate_setting_value(&Setting { options: vec![], ..s.clone() }, &value, 0).is_ok() {
                field.insert("value".into(), value);
            }
        }
        // A checklist edits a native repeater of {tool, enabled} rows.
        if s.kind == "repeater"
            && s.fields.iter().any(|field| field.key == "tool" && field.kind == "select")
            && s.fields.iter().any(|field| field.key == "enabled" && field.kind == "bool")
            && let Some(selected) = given.get("checklist").and_then(Value::as_array)
            && selected.len() <= s.max_items.unwrap_or(super::MAX_COLLECTION_ITEMS).min(super::MAX_COLLECTION_ITEMS)
            && selected.iter().all(|id| id.as_str().is_some_and(|id| !id.is_empty() && id.len() <= 512))
        {
            field.insert("checklist".into(), Value::Array(selected.clone()));
        }
        if !s.fields.is_empty() && let Some(inner) = given.get("fields") {
            field.insert("fields".into(), fields(&s.fields, inner).into());
        }
        out.insert(s.key.clone(), field.into());
    }
    out
}

fn checked(declared: &[Setting], raw: Value) -> Result<Value, String> {
    if !raw.is_null() && !raw.is_object() {
        return Err("Страница плагина должна быть таблицей".into());
    }
    let mut page = json!({"fields": fields(declared, &raw["fields"])});
    // Обновлять страницу само по себе, но не чаще раза в 2 с: колонка слабая.
    if let Some(every) = raw.get("refresh_s").and_then(Value::as_i64).filter(|s| *s > 0) {
        page["refresh_s"] = every.clamp(2, 300).into();
    }
    Ok(page)
}

impl Host {
    pub async fn plugin_page(&self, id: &str, request: Request) -> Result<Value, String> {
        let (runtime, declared) = {
            let g = self.inner.lock().unwrap();
            let plugin = g.plugins.get(id).ok_or("Плагин не установлен")?;
            if !plugin.manifest.live_page {
                return Err("Плагин не меняет свою страницу".into());
            }
            (plugin.rt.clone().ok_or("Плагин не запущен")?, plugin.manifest.settings.clone())
        };
        let mut values = request.values;
        values.retain(|key, _| declared.iter().any(|s| s.key == *key && s.kind != "password" && !s.readonly));
        let mut params = json!({"values": values});
        if !request.changed.is_empty() {
            params["changed"] = request.changed.into();
        }
        let raw = match runtime {
            Runtime::Process(p) => p.request("panel.page.render", params, Duration::from_secs(15)).await?,
            #[cfg(feature = "lua")]
            Runtime::Lua(p) => p.page(params).await?,
            _ => return Err("Этот тип плагина не поддерживает живую страницу".into()),
        };
        checked(&declared, raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checklist_passes_only_for_a_matching_repeater_and_within_its_limit() {
        let declared: Vec<Setting> = serde_json::from_value(json!([
            {"key":"rows","type":"repeater","max_items":1,
             "fields":[{"key":"tool","type":"select"},{"key":"enabled","type":"bool"}]},
            {"key":"ordinary","type":"text"},
        ])).unwrap();
        let response = |selected| checked(&declared, json!({"fields":{
            "rows":{"checklist":selected},
            "ordinary":{"checklist":["one"]},
        }})).unwrap();
        assert_eq!(response(json!(["one"]))["fields"]["rows"]["checklist"], json!(["one"]));
        assert!(response(json!(["one"]))["fields"]["ordinary"]["checklist"].is_null());
        assert!(response(json!(["one","two"]))["fields"]["rows"]["checklist"].is_null());
        assert!(response(json!([{"label":"one"}]))["fields"]["rows"]["checklist"].is_null());
    }

    #[test]
    fn a_page_changes_only_declared_fields_and_never_secrets() {
        let declared: Vec<Setting> = serde_json::from_value(json!([
            {"key": "city", "type": "select"},
            {"key": "token", "type": "password"},
            {"key": "volume", "type": "range", "min": 0, "max": 10},
            {"key": "rows", "type": "table", "fields": [{"key": "room", "type": "select"}]},
        ])).unwrap();
        let page = checked(&declared, json!({
            "html": "<b>",
            "fields": {
                "city": {"options": ["Москва", {"value": 7, "label": "Казань"}, "Москва", {"label": "без значения"}, null], "value": "Москва", "evil": 1},
                "token": {"value": "секрет", "hint": "Где взять", "tone": "warn"},
                "volume": {"max": 5, "value": "много", "tone": "red"},
                "rows": {"value": {}, "fields": {"room": {"options": ["Кухня"]}, "none": {}}},
                "unknown": {"label": "x"},
            },
        })).unwrap();
        assert_eq!(page, json!({"fields": {
            "city": {"options": [{"value": "Москва", "label": "Москва"}, {"value": "7", "label": "Казань"}], "value": "Москва"},
            "token": {"hint": "Где взять", "tone": "warn"},
            "volume": {"max": 5},
            "rows": {"value": [], "fields": {"room": {"options": [{"value": "Кухня", "label": "Кухня"}]}}},
        }}));
        assert!(checked(&declared, json!("текст")).is_err());
        assert_eq!(checked(&declared, Value::Null).unwrap()["fields"], json!({}));
        let refresh = |every: Value| checked(&declared, json!({"refresh_s": every})).unwrap().get("refresh_s").cloned();
        assert_eq!(refresh(json!(5)), Some(json!(5)));
        assert_eq!(refresh(json!(1)), Some(json!(2)));
        assert_eq!(refresh(json!(999)), Some(json!(300)));
        for bad in [json!(0), json!(-3), json!("5"), json!(2.5)] { assert_eq!(refresh(bad), None); }
        let many: Vec<_> = (0..900).collect();
        assert_eq!(options(&json!(many)).len(), MAX_OPTIONS);
    }
}
