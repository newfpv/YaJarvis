//! Раздел «Люди»: профили людей (голосовые слепки), их личная память и настройки.

use super::{App, bad, reply};
use crate::memory::Memory;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

fn person_mem(app: &App, id: &str) -> Option<Arc<Memory>> {
    let root = app.engine.tools.memory.as_ref()?;
    Some(root.scoped(Some(&format!("person/{id}"))))
}

fn body<T: for<'de> Deserialize<'de>>(b: &Bytes) -> Option<T> {
    serde_json::from_slice(b).ok()
}

/// Список людей (голосовых слепков) + ассистенты, пороги и глобальные настройки узнавания.
pub async fn list(State(app): State<App>) -> axum::Json<Value> {
    let s = app.store.get();
    let mut view = app.bio.list_view();
    if let Some(arr) = view["voiceprints"].as_array_mut() {
        for p in arr {
            let pid = p["profile_id"].as_str().unwrap_or("");
            let key = if pid.is_empty() { s.active_profile().id } else { pid.to_string() };
            let thr = crate::bio::profile_threshold(&s, &key) * 100.0;
            p["threshold"] = json!(thr);
        }
    }
    let assistants: Vec<Value> = s.profiles.iter().map(|p| json!({"id": p.id, "name": p.name})).collect();
    view["assistants"] = json!(assistants);
    // Только названия: текст характера на странице человека не нужен.
    view["characters"] = json!(s.prompts.iter().map(|p| json!({"id": p.id, "name": p.name})).collect::<Vec<_>>());
    view["active"] = json!(s.active_profile().id);
    view["people_mode"] = json!(s.memory.people);
    view["memory_off"] = json!(s.memory.off);
    axum::Json(view)
}

pub async fn memory_get(State(app): State<App>, Path(id): Path<String>) -> Response {
    let Some(m) = person_mem(&app, &id) else { return bad("память выключена в этой сборке") };
    let mut st = m.state();
    if let Some(o) = st.as_object_mut() {
        o.remove("recent");
    }
    reply(StatusCode::OK, json!({"memory": st}))
}

pub async fn memory_put(State(app): State<App>, Path(id): Path<String>, b: Bytes) -> Response {
    #[derive(Deserialize)]
    struct Req {
        profile: Option<String>,
        base_profile: Option<String>,
        summary: Option<String>,
    }
    let (Some(m), Some(req)) = (person_mem(&app, &id), body::<Req>(&b)) else { return bad("пустой запрос") };
    if let Some(p) = req.profile {
        let result = match req.base_profile {
            Some(base) => m.set_profile_if_current(Some(&base), &p),
            None => m.set_profile(&p),
        };
        if let Err(e) = result {
            return bad(e);
        }
        log::info!("память: досье человека изменено в панели");
    }
    if let Some(s) = req.summary {
        if let Err(e) = m.set_summary(&s) {
            return bad(e);
        }
        log::info!("память: конспект человека изменён в панели");
    }
    memory_get(State(app), Path(id)).await
}

pub async fn memory_clear(State(app): State<App>, Path(id): Path<String>) -> Response {
    let Some(m) = person_mem(&app, &id) else { return bad("память выключена в этой сборке") };
    m.erase();
    log::info!("память: личная память человека очищена в панели");
    reply(StatusCode::OK, json!({"ok": true}))
}

/// Включить/выключить запоминание конкретного человека.
pub async fn settings(State(app): State<App>, Path(id): Path<String>, b: Bytes) -> Response {
    #[derive(Deserialize)]
    struct Req {
        #[serde(default)]
        memory: Option<bool>,
        #[serde(default)]
        recognize: Option<bool>,
        #[serde(default)]
        auto_assistant: Option<bool>,
        #[serde(default)]
        character: Option<String>,
        #[serde(default)]
        say_name: Option<bool>,
        #[serde(default)]
        child: Option<bool>,
        #[serde(default)]
        child_volume: Option<u8>,
    }
    let Some(req) = body::<Req>(&b) else { return bad("пустой запрос") };
    if let Some(enabled) = req.memory {
        if let Err(e) = app.bio.set_memory(&id, enabled) {
            return bad(e);
        }
        log::info!("люди: память человека {} в панели", if enabled { "включена" } else { "выключена" });
    }
    if let Some(enabled) = req.recognize {
        if let Err(e) = app.bio.set_recognize(&id, enabled) {
            return bad(e);
        }
        log::info!("люди: узнавание человека {} в панели", if enabled { "включено" } else { "выключено" });
    }
    if let Some(enabled) = req.auto_assistant {
        if let Err(e) = app.bio.set_auto_assistant(&id, enabled) {
            return bad(e);
        }
        log::info!("люди: выбор ассистента по голосу для человека {} в панели", if enabled { "включён" } else { "выключен" });
    }
    if let Some(character) = req.character {
        let character = character.trim();
        if !character.is_empty() && !app.store.with(|s| s.prompts.iter().any(|p| p.id == character)) {
            return bad("Такого характера нет, обновите страницу");
        }
        if let Err(e) = app.bio.set_character(&id, character) {
            return bad(e);
        }
        log::info!("люди: характер для человека {} в панели", if character.is_empty() { "сброшен" } else { "выбран" });
    }
    if let Some(enabled) = req.say_name {
        if let Err(e) = app.bio.set_say_name(&id, enabled) {
            return bad(e);
        }
        log::info!("люди: обращение по имени для человека {} в панели", if enabled { "включено" } else { "выключено" });
    }
    if req.child.is_some() || req.child_volume.is_some() {
        if let Err(e) = app.bio.set_child(&id, req.child, req.child_volume) {
            return bad(e);
        }
        match req.child {
            Some(on) => log::info!("люди: детский режим {} в панели", if on { "включён" } else { "выключен" }),
            None => log::info!("люди: предел громкости ребёнка изменён в панели"),
        }
    }
    reply(StatusCode::OK, json!({"ok": true}))
}

/// Перенести общую (корневую) память в личную память выбранного человека.
pub async fn import_shared(State(app): State<App>, b: Bytes) -> Response {
    #[derive(Deserialize)]
    struct Req {
        #[serde(default)]
        person_id: String,
    }
    let Some(req) = body::<Req>(&b) else { return bad("пустой запрос") };
    if req.person_id.trim().is_empty() {
        return bad("Не выбран человек");
    }
    let Some(root) = app.engine.tools.memory.as_ref() else { return bad("память недоступна") };
    let dst = root.scoped(Some(&format!("person/{}", req.person_id.trim())));
    let copied = dst.import_shared_from(root);
    log::info!("память: общая память перенесена в личную память человека ({} слоёв)", copied);
    reply(StatusCode::OK, json!({"ok": true}))
}
