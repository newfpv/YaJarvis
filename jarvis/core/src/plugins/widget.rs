//! Виджеты главной страницы от Lua- и Rust-плагинов.
//! Плагин объявляет виджеты в `plugin.json` (`widgets: [...]`) и отвечает на `panel.widget.render` / `panel.widget.action`.
use super::{Host, Runtime, valid_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_WIDGETS_PER_PLUGIN: usize = 8;
const MAX_BLOCKS: usize = 12;
const MAX_LIST_ITEMS: usize = 16;
const MAX_ACTIONS: usize = 6;

fn default_widget_size() -> String {
    "md".into()
}

fn default_refresh_s() -> u32 {
    60
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetSpec {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default = "default_widget_size")]
    pub default_size: String,
    #[serde(default = "default_refresh_s")]
    pub refresh_s: u32,
}

pub(super) fn validate(widgets: &[WidgetSpec]) -> Result<(), String> {
    if widgets.len() > MAX_WIDGETS_PER_PLUGIN {
        return Err(format!("Слишком много виджетов в плагине (максимум {MAX_WIDGETS_PER_PLUGIN})"));
    }
    for (i, w) in widgets.iter().enumerate() {
        if !valid_id(&w.id) {
            return Err(format!("Некорректный id виджета «{}»", w.id));
        }
        if w.title.trim().is_empty() || w.title.chars().count() > 80 {
            return Err(format!("Некорректный title у виджета «{}»", w.id));
        }
        if w.description.chars().count() > 200 {
            return Err(format!("Слишком длинное description у виджета «{}»", w.id));
        }
        if !matches!(w.default_size.as_str(), "" | "sm" | "md" | "lg" | "full") {
            return Err(format!("Некорректный default_size у виджета «{}»", w.id));
        }
        if widgets[..i].iter().any(|other| other.id == w.id) {
            return Err(format!("Повторяющийся id виджета «{}»", w.id));
        }
    }
    Ok(())
}

fn clip_str(s: &str, max_chars: usize) -> String {
    s.trim().chars().take(max_chars).collect()
}

pub(crate) fn valid_tone(raw: &str) -> &'static str {
    match raw {
        "ok" => "ok",
        "warn" => "warn",
        "bad" => "bad",
        "acc" => "acc",
        _ => "",
    }
}

/// Проверяет и нормализует декларативный ответ виджета (без сырого HTML).
pub fn checked_render(raw: Value) -> Result<Value, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "Виджет должен вернуть JSON-объект".to_string())?;
    let title = obj.get("title").and_then(Value::as_str).map(|s| clip_str(s, 80)).unwrap_or_default();
    let subtitle = obj.get("subtitle").and_then(Value::as_str).map(|s| clip_str(s, 160)).unwrap_or_default();
    let badge = obj.get("badge").and_then(Value::as_str).map(|s| clip_str(s, 40)).unwrap_or_default();
    let accent = valid_tone(obj.get("accent").and_then(Value::as_str).unwrap_or(""));

    let mut blocks = Vec::new();
    if let Some(arr) = obj.get("blocks").and_then(Value::as_array) {
        for b in arr.iter().take(MAX_BLOCKS) {
            let Some(bo) = b.as_object() else { continue };
            let kind = bo.get("type").and_then(Value::as_str).unwrap_or("");
            match kind {
                "stat" => {
                    let value = bo.get("value").and_then(|v| match v {
                        Value::String(s) => Some(clip_str(s, 48)),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    }).unwrap_or_default();
                    if value.is_empty() { continue; }
                    blocks.push(json!({
                        "type": "stat",
                        "value": value,
                        "label": bo.get("label").and_then(Value::as_str).map(|s| clip_str(s, 80)).unwrap_or_default(),
                        "hint": bo.get("hint").and_then(Value::as_str).map(|s| clip_str(s, 120)).unwrap_or_default(),
                        "tone": valid_tone(bo.get("tone").and_then(Value::as_str).unwrap_or("")),
                    }));
                }
                "list" => {
                    let mut items = Vec::new();
                    if let Some(list) = bo.get("items").and_then(Value::as_array) {
                        for it in list.iter().take(MAX_LIST_ITEMS) {
                            let Some(io) = it.as_object() else { continue };
                            let label = io.get("label").and_then(Value::as_str).map(|s| clip_str(s, 100)).unwrap_or_default();
                            if label.is_empty() { continue; }
                            items.push(json!({
                                "label": label,
                                "value": io.get("value").and_then(|v| match v {
                                    Value::String(s) => Some(clip_str(s, 80)),
                                    Value::Number(n) => Some(n.to_string()),
                                    _ => None,
                                }).unwrap_or_default(),
                                "hint": io.get("hint").and_then(Value::as_str).map(|s| clip_str(s, 100)).unwrap_or_default(),
                                "tone": valid_tone(io.get("tone").and_then(Value::as_str).unwrap_or("")),
                            }));
                        }
                    }
                    blocks.push(json!({ "type": "list", "items": items }));
                }
                "progress" => {
                    let value = bo.get("value").and_then(Value::as_f64).filter(|x| x.is_finite()).unwrap_or(0.0);
                    let max = bo.get("max").and_then(Value::as_f64).filter(|x| x.is_finite() && *x > 0.0).unwrap_or(100.0);
                    blocks.push(json!({
                        "type": "progress",
                        "label": bo.get("label").and_then(Value::as_str).map(|s| clip_str(s, 80)).unwrap_or_default(),
                        "value": value.clamp(0.0, max),
                        "max": max,
                        "hint": bo.get("hint").and_then(Value::as_str).map(|s| clip_str(s, 80)).unwrap_or_default(),
                        "tone": valid_tone(bo.get("tone").and_then(Value::as_str).unwrap_or("")),
                    }));
                }
                "toggle" => {
                    let action = bo.get("action").and_then(Value::as_str).unwrap_or("");
                    if !valid_id(action) { continue; }
                    blocks.push(json!({
                        "type": "toggle",
                        "label": bo.get("label").and_then(Value::as_str).map(|s| clip_str(s, 80)).unwrap_or_default(),
                        "hint": bo.get("hint").and_then(Value::as_str).map(|s| clip_str(s, 120)).unwrap_or_default(),
                        "action": action,
                        "checked": bo.get("checked").and_then(Value::as_bool).unwrap_or(false),
                    }));
                }
                "actions" => {
                    let mut items = Vec::new();
                    if let Some(list) = bo.get("items").and_then(Value::as_array) {
                        for it in list.iter().take(MAX_ACTIONS) {
                            let Some(io) = it.as_object() else { continue };
                            let action = io.get("action").and_then(Value::as_str).unwrap_or("");
                            let label = io.get("label").and_then(Value::as_str).map(|s| clip_str(s, 48)).unwrap_or_default();
                            if !valid_id(action) || label.is_empty() { continue; }
                            items.push(json!({
                                "label": label,
                                "action": action,
                                "payload": io.get("payload").cloned().unwrap_or(Value::Null),
                                "primary": io.get("primary").and_then(Value::as_bool).unwrap_or(false),
                                "danger": io.get("danger").and_then(Value::as_bool).unwrap_or(false),
                            }));
                        }
                    }
                    if !items.is_empty() {
                        blocks.push(json!({ "type": "actions", "items": items }));
                    }
                }
                "text" => {
                    let text = bo.get("text").and_then(Value::as_str).map(|s| clip_str(s, 400)).unwrap_or_default();
                    if text.is_empty() { continue; }
                    blocks.push(json!({
                        "type": "text",
                        "text": text,
                        "muted": bo.get("muted").and_then(Value::as_bool).unwrap_or(false),
                    }));
                }
                _ => {}
            }
        }
    }

    Ok(json!({
        "title": title,
        "subtitle": subtitle,
        "badge": badge,
        "accent": accent,
        "blocks": blocks,
    }))
}

struct CachedView {
    at: Instant,
    data: Value,
}

fn render_cache() -> &'static Mutex<HashMap<(String, String), CachedView>> {
    static C: OnceLock<Mutex<HashMap<(String, String), CachedView>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

impl Host {
    /// Список всех виджетов от включённых и запущенных плагинов.
    pub fn list_widgets(&self) -> Vec<Value> {
        let g = self.inner.lock().unwrap();
        let mut out = Vec::new();
        for (pid, plugin) in &g.plugins {
            if !g.state.get(pid).is_some_and(|s| s.enabled) || plugin.rt.is_none() {
                continue;
            }
            for w in &plugin.manifest.widgets {
                out.push(json!({
                    "id": format!("plugin:{pid}:{}", w.id),
                    "plugin_id": pid,
                    "plugin_name": plugin.manifest.name,
                    "widget_id": w.id,
                    "title": w.title,
                    "description": w.description,
                    "default_size": if w.default_size.is_empty() { "md" } else { &w.default_size },
                    "refresh_s": w.refresh_s,
                    "icon": plugin.manifest.icon,
                }));
            }
        }
        out
    }

    pub async fn render_widget(
        &self,
        plugin_id: &str,
        widget_id: &str,
        config: Value,
        fresh: bool,
    ) -> Result<Value, String> {
        let (runtime, spec) = {
            let g = self.inner.lock().unwrap();
            let plugin = g.plugins.get(plugin_id).ok_or("Плагин не установлен")?;
            let spec = plugin
                .manifest
                .widgets
                .iter()
                .find(|w| w.id == widget_id)
                .cloned()
                .ok_or("Виджет не объявлен плагином")?;
            if !g.state.get(plugin_id).is_some_and(|s| s.enabled) {
                return Err("Плагин выключен".into());
            }
            let rt = plugin.rt.clone().ok_or("Плагин не запущен")?;
            (rt, spec)
        };

        let ttl = Duration::from_secs(u64::from(spec.refresh_s.clamp(5, 3600)));
        let key = (plugin_id.to_string(), widget_id.to_string());
        if !fresh {
            let c = render_cache().lock().unwrap();
            if let Some(hit) = c.get(&key)
                && hit.at.elapsed() < ttl
            {
                return Ok(hit.data.clone());
            }
        }

        let req = json!({ "id": widget_id, "config": config });
        let raw = match runtime {
            Runtime::Process(p) => p.request("panel.widget.render", req, Duration::from_secs(10)).await?,
            #[cfg(feature = "lua")]
            Runtime::Lua(p) => p.widget_render(req).await?,
            _ => return Err("Этот тип плагина не поддерживает виджеты".into()),
        };
        let checked = checked_render(raw)?;
        render_cache().lock().unwrap().insert(key, CachedView { at: Instant::now(), data: checked.clone() });
        Ok(checked)
    }

    pub async fn widget_action(
        &self,
        plugin_id: &str,
        widget_id: &str,
        action: &str,
        payload: Value,
    ) -> Result<Value, String> {
        if !valid_id(action) {
            return Err("Некорректный идентификатор действия".into());
        }
        let runtime = {
            let g = self.inner.lock().unwrap();
            let plugin = g.plugins.get(plugin_id).ok_or("Плагин не установлен")?;
            if !plugin.manifest.widgets.iter().any(|w| w.id == widget_id) {
                return Err("Виджет не объявлен плагином".into());
            }
            if !g.state.get(plugin_id).is_some_and(|s| s.enabled) {
                return Err("Плагин выключен".into());
            }
            plugin.rt.clone().ok_or("Плагин не запущен")?
        };
        let req = json!({ "id": widget_id, "action": action, "payload": payload });
        let raw = match runtime {
            Runtime::Process(p) => p.request("panel.widget.action", req, Duration::from_secs(15)).await?,
            #[cfg(feature = "lua")]
            Runtime::Lua(p) => p.widget_action(req).await?,
            _ => return Err("Этот тип плагина не поддерживает виджеты".into()),
        };
        render_cache().lock().unwrap().remove(&(plugin_id.to_string(), widget_id.to_string()));
        let message = raw
            .get("message")
            .and_then(Value::as_str)
            .map(|s| clip_str(s, 200))
            .unwrap_or_default();
        let view = if raw.get("blocks").is_some() {
            checked_render(raw).ok()
        } else {
            None
        };
        Ok(json!({ "ok": true, "message": message, "view": view }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_widget_specs_and_declarative_blocks() {
        assert!(validate(&[WidgetSpec {
            id: "weather-now".into(),
            title: "Погода".into(),
            description: "Текущая погода".into(),
            default_size: "md".into(),
            refresh_s: 300,
        }])
        .is_ok());
        assert!(validate(&[WidgetSpec {
            id: "BAD ID".into(),
            title: "X".into(),
            ..Default::default()
        }])
        .is_err());

        let view = checked_render(json!({
            "title": "Погода",
            "badge": "+5°",
            "accent": "ok",
            "blocks": [
                { "type": "stat", "value": "+5°C", "label": "Москва" },
                { "type": "progress", "label": "Влажность", "value": 64, "max": 100 },
                { "type": "actions", "items": [{ "label": "Обновить", "action": "refresh", "primary": true }] },
                { "type": "html", "html": "<script>alert(1)</script>" }
            ]
        }))
        .unwrap();
        assert_eq!(view["blocks"].as_array().unwrap().len(), 3);
    }
}
