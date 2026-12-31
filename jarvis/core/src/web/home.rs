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

fn with_zigbee_flags(mut v: Value, enabled: bool, enabled_at_start: bool) -> Value {
    v["zigbee"]["enabled"] = json!(enabled);
    v["zigbee"]["restart_required"] = json!(enabled != enabled_at_start);
    v
}

pub async fn get(State(app): State<App>) -> Response {
    match home() {
        Ok(h) => {
            let enabled = app.store.with(|s| s.zigbee_enabled);
            let mut v = with_zigbee_flags(h.snapshot(), enabled, h.zigbee_enabled_at_start());
            v["templates"] = home::scenarios::templates();
            v["command_plugins"] = json!(app.plugins.scenario_targets());
            v["double_tap_used"] = json!(home::scenarios::has_double_tap(&h.scenarios()));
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
    let seconds = match h.permit_seconds(&input) {
        Ok(seconds) => seconds,
        Err(e) => return bad(e),
    };
    match blocking(move || h.permit(seconds).map(|_| h.snapshot())).await {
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

#[derive(serde::Deserialize)]
pub struct ForgetDevice {
    nwk: u16,
    last_seen: i64,
    confirm: bool,
}

pub async fn forget_device(Path(id): Path<String>, Json(input): Json<ForgetDevice>) -> Response {
    if !input.confirm {
        return bad("Подтвердите удаление из YaJarvis");
    }
    let h = match home() {
        Ok(h) => h,
        Err(r) => return r,
    };
    match blocking(move || h.forget_device(&id, input.nwk, input.last_seen)).await {
        Ok(Ok(())) => super::ok(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zigbee_flags_show_enabled_and_restart_required() {
        let base = json!({
            "zigbee": {"available": true, "running": false, "permit_left": 0, "note": "Встроенный Zigbee выключен в настройках."},
            "devices": [], "scenarios": [], "log": []
        });
        let v = with_zigbee_flags(base.clone(), false, false);
        assert_eq!(v["zigbee"]["enabled"], false);
        assert_eq!(v["zigbee"]["restart_required"], false);
        assert_eq!(v["zigbee"]["available"], true);
        assert_eq!(v["zigbee"]["running"], false);
        assert_eq!(v["zigbee"]["permit_left"], 0);
        assert_eq!(v["zigbee"]["note"], "Встроенный Zigbee выключен в настройках.");

        let v = with_zigbee_flags(base.clone(), false, true);
        assert_eq!(v["zigbee"]["enabled"], false);
        assert_eq!(v["zigbee"]["restart_required"], true);

        let v = with_zigbee_flags(base, true, true);
        assert_eq!(v["zigbee"]["enabled"], true);
        assert_eq!(v["zigbee"]["restart_required"], false);
    }
}
