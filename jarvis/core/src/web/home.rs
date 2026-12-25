//! Свой умный дом в панели: Zigbee-устройства, поиск новых, сценарии.
use super::{App, bad, reply};
use crate::home::{self, Home, scenarios::Scenario};
use axum::{Json, extract::{Path, State}, http::StatusCode, response::Response};
use serde_json::{Value, json};
use std::sync::Arc;

fn home() -> Result<Arc<Home>, Response> {
    home::get().ok_or_else(|| bad("Умный дом ещё запускается."))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, Response> {
    tokio::task::spawn_blocking(f).await.map_err(|_| bad("внутренняя ошибка"))
}

pub async fn get(State(app): State<App>) -> Response {
    match home() {
        Ok(h) => {
            let mut v = h.snapshot();
            v["templates"] = home::scenarios::templates();
            v["command_plugins"] = json!(app.plugins.scenario_targets());
            reply(StatusCode::OK, v)
        }
        Err(r) => r,
    }
}

pub async fn permit(State(_app): State<App>, Json(input): Json<Value>) -> Response {
    let h = match home() {
        Ok(h) => h,
        Err(r) => return r,
    };
    let (seconds, retry) = match home::zigbee::permit_options(&input, home::zigbee::is_station2()) {
        Ok((seconds, retry)) => (seconds, retry.map(str::to_owned)),
        Err(e) => return bad(e),
    };
    match blocking(move || h.permit(seconds, retry.as_deref()).map(|_| h.snapshot())).await {
        Ok(Ok(v)) => reply(StatusCode::OK, v),
        Ok(Err(e)) => bad(e),
        Err(r) => r,
    }
}

pub async fn update_device(State(_app): State<App>, Path(id): Path<String>, Json(input): Json<Value>) -> Response {
    match home().map(|h| h.update_device(&id, &input)) {
        Ok(Ok(d)) => reply(StatusCode::OK, json!(d)),
        Ok(Err(e)) => bad(e),
        Err(r) => r,
    }
}

pub async fn delete_device(State(_app): State<App>, Path(id): Path<String>) -> Response {
    let h = match home() {
        Ok(h) => h,
        Err(r) => return r,
    };
    match blocking(move || h.remove_device(&id)).await {
        Ok(Ok(())) => reply(StatusCode::OK, json!({"ok": true})),
        Ok(Err(e)) => bad(e),
        Err(r) => r,
    }
}

pub async fn control(State(_app): State<App>, Path(id): Path<String>, Json(input): Json<Value>) -> Response {
    let h = match home() {
        Ok(h) => h,
        Err(r) => return r,
    };
    match blocking(move || h.control(&id, &input).map(|_| h.device(&id))).await {
        Ok(Ok(d)) => reply(StatusCode::OK, json!(d)),
        Ok(Err(e)) => bad(e),
        Err(r) => r,
    }
}

pub async fn save_scenario(State(_app): State<App>, Json(input): Json<Value>) -> Response {
    let h = match home() {
        Ok(h) => h,
        Err(r) => return r,
    };
    let s: Scenario = match serde_json::from_value(input) {
        Ok(s) => s,
        Err(e) => return bad(format!("Сценарий заполнен неверно: {e}")),
    };
    match h.save_scenario(s) {
        Ok(s) => reply(StatusCode::OK, json!(s)),
        Err(e) => bad(e),
    }
}

pub async fn delete_scenario(State(_app): State<App>, Path(id): Path<String>) -> Response {
    match home().map(|h| h.delete_scenario(&id)) {
        Ok(Ok(())) => reply(StatusCode::OK, json!({"ok": true})),
        Ok(Err(e)) => bad(e),
        Err(r) => r,
    }
}

pub async fn run_scenario(State(_app): State<App>, Path(id): Path<String>) -> Response {
    match home().map(|h| h.run_scenario(&id, "из панели")) {
        Ok(Ok(name)) => reply(StatusCode::OK, json!({"ok": true, "name": name})),
        Ok(Err(e)) => bad(e),
        Err(r) => r,
    }
}

/// Кнопка «Проверить» в редакторе сценария: выполнить действие, не сохраняя сценарий.
pub async fn try_action(State(_app): State<App>, Json(action): Json<home::scenarios::Action>) -> Response {
    if !matches!(action, home::scenarios::Action::Ha { .. }) {
        return bad("Проверить можно только действие с устройствами Home Assistant.");
    }
    let h = match home() {
        Ok(h) => h,
        Err(r) => return r,
    };
    match blocking(move || home::scenarios::try_action(&h, &action)).await {
        Ok(Ok(())) => reply(StatusCode::OK, json!({"ok": true})),
        Ok(Err(e)) => bad(e),
        Err(r) => r,
    }
}

/// Для отладки новых устройств: кадры модуля, которые мы не поняли.
pub async fn debug(State(_app): State<App>) -> Response {
    match home() {
        Ok(h) => reply(StatusCode::OK, json!({"unknown": h.zigbee_unknown()})),
        Err(r) => r,
    }
}
