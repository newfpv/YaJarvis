//! Совместимость прежней панели. Проверка подключения и команды выполняются выбранным модулем.
use super::{App, bad, ok, reply};
use axum::{Json, extract::{Path, State}, http::StatusCode, response::Response};
use serde_json::{Value, json};
use std::time::Duration;

async fn call(app: &App, op: &str, config: Value, extra: Value) -> Result<Value, String> {
    let mut params = json!({"op":op,"config":config});
    for (k, v) in extra.as_object().into_iter().flatten() {
        params[k] = v.clone();
    }
    app.plugins
        .provider("homeassistant")?
        .request("homeassistant", params, Duration::from_secs(20))
        .await
}
pub async fn get(State(app): State<App>) -> Response {
    let config = app.store.with(|s| s.home_assistant.clone());
    if !crate::settings::has_all(&config, &["url", "token"]) {
        return reply(StatusCode::OK, json!({"configured":false,"entities":[]}));
    }
    match call(&app, "catalog", config, json!({"args":true})).await {
        Ok(entities) => reply(
            StatusCode::OK,
            json!({"configured":true,"entities":entities}),
        ),
        Err(e) => bad(e),
    }
}
pub async fn create_scene(State(app): State<App>, Json(input): Json<Value>) -> Response {
    let config = app.store.with(|s| s.home_assistant.clone());
    match call(&app, "create_scene", config, json!({"args": input})).await {
        Ok(message) => reply(StatusCode::OK, json!({"message": message})),
        Err(e) => bad(e),
    }
}
/// Окно «Home Assistant» в панели: карточки с комнатами.
pub async fn panel(State(app): State<App>) -> Response {
    let config = app.store.with(|s| s.home_assistant.clone());
    if !crate::settings::has_all(&config, &["url", "token"]) {
        return reply(StatusCode::OK, json!({"entities": [], "areas": [], "live": false}));
    }
    match call(&app, "panel", config, Value::Null).await {
        Ok(mut v) => {
            if let Some(panel) = v.as_object_mut() {
                panel.insert("categories".into(), app.store.with(|s| json!(s.ha_categories)));
            }
            reply(StatusCode::OK, v)
        }
        Err(e) => bad(e),
    }
}
/// Кнопка на карточке: включить, выключить, запустить сценарий, отправить пылесос на базу…
pub async fn control(State(app): State<App>, Json(input): Json<Value>) -> Response {
    let config = app.store.with(|s| s.home_assistant.clone());
    let mut args = json!({"entity_id": input["entity_id"], "action": input["action"]});
    for key in ["brightness_pct", "temperature", "position", "color_temp_kelvin"] {
        if input[key].is_number() {
            args[key] = input[key].clone();
        }
    }
    if let Some(rgb) = input["rgb_color"].as_array()
        && rgb.len() == 3
        && rgb.iter().all(Value::is_number)
    {
        args["rgb_color"] = input["rgb_color"].clone();
    }
    if let Some(effect) = input["effect"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        args["effect"] = json!(effect);
    }
    match call(&app, "panel_control", config, json!({"args": args})).await {
        Ok(message) => reply(StatusCode::OK, json!({"message": message})),
        Err(e) => bad(e),
    }
}
/// Правка одного устройства со страницы «Умный дом»: скрыть, имя, комната, тип.
/// Модуль проверяет и возвращает новые настройки, ядро сохраняет их без токена в ответе.
pub async fn device(State(app): State<App>, Json(input): Json<Value>) -> Response {
    let before = app.store.with(|s| s.home_assistant.clone());
    if !crate::settings::has_all(&before, &["url", "token"]) {
        return bad("Сначала подключи Home Assistant");
    }
    let updated = match call(&app, "device.update", before.clone(), json!({"args": input})).await {
        Ok(v) => v,
        Err(e) => return bad(e),
    };
    match app.store.update(|s| -> Result<(), std::io::Error> {
        if s.home_assistant != before {
            return Err(std::io::Error::other("Настройки изменились; повтори"));
        }
        s.set_home_assistant(updated);
        Ok(())
    }) {
        Ok(()) => ok(),
        Err(e) => bad(e.to_string()),
    }
}
/// Плагин «Быстрые фразы»: установлен ли, найден ли сервер Vosk.
async fn vosk_state(app: &App, op: &str) -> Value {
    match app.engine.phrase_plugin() {
        None => json!({"installed": app.plugins.provider("vosk").is_ok()}),
        Some(plugin) => {
            let mut v = plugin.call(op, Value::Null).await.unwrap_or_else(|e| json!({"ok": false, "error": e}));
            v["installed"] = true.into();
            v
        }
    }
}

/// Раздел «Активаторы»: сценарии с голосовыми фразами.
pub async fn phrases(State(app): State<App>) -> Response {
    let config = app.store.with(|s| s.home_assistant.clone());
    if !crate::settings::has_all(&config, &["url", "token"]) {
        return reply(StatusCode::OK, json!({"scenarios": []}));
    }
    match call(&app, "phrases", config, Value::Null).await {
        Ok(v) => reply(StatusCode::OK, json!({"scenarios": v})),
        Err(e) => bad(e),
    }
}

pub async fn vosk_status(State(app): State<App>) -> Response {
    reply(StatusCode::OK, json!({"vosk": vosk_state(&app, "status").await}))
}

/// Поискать Vosk-сервер в домашней сети заново.
pub async fn vosk_discover(State(app): State<App>) -> Response {
    reply(StatusCode::OK, json!({"vosk": vosk_state(&app, "discover").await}))
}

/// Принимает ли сервер новые сценарии и сцены. Серверы, повторяющие API Home Assistant
/// (без config API), принимают только команды — кнопки создания там не работают.
async fn accepts_configs(config: &Value) -> bool {
    let (Some(url), Some(token)) = (config["url"].as_str(), config["token"].as_str()) else { return true };
    let request = crate::net::direct()
        .get(format!("{}/api/config", url.trim_end_matches('/')))
        .bearer_auth(token)
        .timeout(Duration::from_secs(5))
        .send();
    let Ok(response) = request.await else { return true };
    let Ok(body) = response.json::<Value>().await else { return true };
    has_config_api(&body)
}

fn has_config_api(config: &Value) -> bool {
    // Нет списка компонентов — не прячем: судить не по чему.
    config["components"].as_array().is_none_or(|list| list.iter().any(|c| c == "config"))
}

#[derive(serde::Deserialize)]
pub struct AutomationQuery {
    local: Option<bool>,
}

/// Список сценариев-автоматизаций для визуального конструктора «ЕСЛИ → ТО».
pub async fn automations(State(app): State<App>, axum::extract::Query(query): axum::extract::Query<AutomationQuery>) -> Response {
    let config = app.store.with(|s| s.home_assistant.clone());
    if !crate::settings::has_all(&config, &["url", "token"]) {
        return reply(StatusCode::OK, json!({"automations": [], "rooms": []}));
    }
    let rooms = config["rooms"].clone();
    let editable = accepts_configs(&config).await;
    match call(&app, "automations", config, json!({"local_only": query.local.unwrap_or(false)})).await {
        Ok(list) => reply(StatusCode::OK, json!({"automations": list, "rooms": rooms, "editable": editable})),
        Err(e) => bad(e),
    }
}

/// Создать или обновить автоматизацию из панели и сразу обновить быстрые фразы.
pub async fn save_automation(State(app): State<App>, Json(mut input): Json<Value>) -> Response {
    if input["steps"].as_array().is_some_and(|steps| steps.iter().any(|s| s.get("sound").is_some())) {
        let sounds = crate::sounds::scenario_sounds(&app.data_dir);
        for id in input["steps"].as_array().into_iter().flatten().filter_map(|s| s.get("sound")) {
            if !sounds.iter().any(|s| s["id"] == *id) { return bad("Выберите сигнал колонки."); }
        }
        if let Err(e) = app.store.update(|s| -> std::io::Result<()> {
            if s.ha_sound_target.is_empty() { s.ha_sound_target = crate::settings::rand_hex(12); }
            Ok(())
        }) { return bad(e.to_string()); }
        let target = app.store.with(|s| s.ha_sound_target.clone());
        for step in input["steps"].as_array_mut().into_iter().flatten() {
            if step.get("sound").is_some() { step["sound_target"] = target.clone().into(); }
        }
    }
    let config = app.store.with(|s| s.home_assistant.clone());
    match call(&app, "save_automation", config, json!({"args": input})).await {
        Ok(v) => {
            let added: Vec<String> = input["triggers"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|t| t["phrases"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            app.engine.add_local_phrases(&added);
            app.engine.refresh_phrases(true);
            app.engine.refresh_phrases_delayed(Duration::from_secs(3));
            reply(StatusCode::OK, v)
        }
        Err(e) => bad(e),
    }
}

pub async fn sounds(State(app): State<App>) -> Response {
    reply(StatusCode::OK, json!({"sounds": crate::sounds::scenario_sounds(&app.data_dir)}))
}
#[derive(serde::Deserialize)]
pub struct SoundName { name: String }
pub async fn upload_sound(
    State(app): State<App>, axum::extract::Query(query): axum::extract::Query<SoundName>,
    bytes: axum::body::Bytes,
) -> Response {
    match tokio::task::spawn_blocking(move || crate::sounds::save_scenario_sound(&app.data_dir, &query.name, &bytes)).await {
        Ok(Ok(sound)) => reply(StatusCode::OK, sound),
        Ok(Err(msg)) => bad(msg),
        Err(e) => bad(e.to_string()),
    }
}
pub async fn delete_sound(State(app): State<App>, Path(id): Path<String>) -> Response {
    match crate::sounds::delete_scenario_sound(&app.data_dir, &id) {
        Ok(()) => ok(),
        Err(e) => bad(e),
    }
}
pub async fn play_sound(State(app): State<App>, Json(input): Json<Value>) -> Response {
    let Some(id) = input["sound"].as_str().map(str::to_string) else { return bad("Выберите сигнал."); };
    let volume = crate::sounds::scenario_volume(&input);
    match tokio::task::spawn_blocking(move || app.engine.play_scenario_sound(&id, volume)).await {
        Ok(Ok(())) => ok(),
        Ok(Err(msg)) => bad(msg),
        Err(e) => bad(e.to_string()),
    }
}
/// Удалить автоматизацию по её config id и сразу обновить быстрые фразы.
pub async fn delete_automation(State(app): State<App>, Path(id): Path<String>) -> Response {
    let config = app.store.with(|s| s.home_assistant.clone());
    match call(&app, "delete_automation", config, json!({"args": id})).await {
        Ok(v) => {
            app.engine.refresh_phrases(true);
            app.engine.refresh_phrases_delayed(Duration::from_secs(2));
            reply(StatusCode::OK, v)
        }
        Err(e) => bad(e),
    }
}
pub async fn rooms(State(app): State<App>) -> Response {
    let config = app.store.with(|s| s.home_assistant.clone());
    match call(&app, "rooms", config, Value::Null).await {
        Ok(rooms) => reply(StatusCode::OK, json!({"rooms":rooms})),
        Err(e) => bad(e),
    }
}
fn view(config: &Value, bridge_token: &str) -> Value {
    json!({
        "url": config["url"],
        "configured": crate::settings::has_all(config, &["url", "token"]),
        "insecure_tls": config["insecure_tls"].as_bool().unwrap_or(false),
        "rooms": config["rooms"],
        "aliases": config["aliases"],
        "default_vacuum": config["default_vacuum"],
        "exclude_entities": config["exclude_entities"],
        "bridge_token_set": !bridge_token.is_empty(),
        "bridge_token_tail": super::state::mask(bridge_token),
    })
}

pub async fn info(State(app): State<App>) -> Response {
    let config = app.store.with(|s| s.home_assistant.clone());
    if !crate::settings::has_all(&config, &["url", "token"]) {
        return reply(StatusCode::OK, json!({"ws_connected": false, "entities": 0, "areas": 0, "scripts": 0}));
    }
    match call(&app, "info", config, Value::Null).await {
        Ok(v) => reply(StatusCode::OK, v),
        Err(e) => bad(e),
    }
}

pub async fn rotate_bridge_token(State(app): State<App>) -> Response {
    let token = crate::settings::rand_hex(32);
    let tail = super::state::mask(&token);
    match app.store.update(|s| -> Result<(), std::io::Error> {
        s.ha_bridge_token = token.clone();
        Ok(())
    }) {
        Ok(()) => reply(StatusCode::OK, json!({"ok": true, "token": token, "tail": tail})),
        Err(e) => bad(e.to_string()),
    }
}

pub async fn clear_bridge_token(State(app): State<App>) -> Response {
    match app.store.update(|s| -> Result<(), std::io::Error> {
        s.ha_bridge_token.clear();
        Ok(())
    }) {
        Ok(()) => ok(),
        Err(e) => bad(e.to_string()),
    }
}
pub async fn put(State(app): State<App>, Json(config): Json<Value>) -> Response {
    let before = app.store.with(|s| s.home_assistant.clone());
    let validated = match call(
        &app,
        "settings.validate",
        config,
        json!({"previous":before}),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return bad(e),
    };
    let bridge_token = app.store.with(|s| s.ha_bridge_token.clone());
    let response = view(&validated, &bridge_token);
    match app.store.update(|s| -> Result<(), std::io::Error> {
        if s.home_assistant != before {
            return Err(std::io::Error::other(
                "Настройки подключения изменились; повторите сохранение",
            ));
        }
        let was = s.home_connected("homeassistant");
        s.set_home_assistant(validated);
        if !was {
            s.home_use.remove("homeassistant");
        }
        Ok(())
    }) {
        Ok(()) => reply(StatusCode::OK, response),
        Err(e) => bad(e.to_string()),
    }
}
pub async fn delete(State(app): State<App>) -> Response {
    match app.store.update(|s| -> Result<(), std::io::Error> {
        s.set_home_assistant(json!({}));
        Ok(())
    }) {
        Ok(()) => {
            let _ = call(&app, "stop", json!({}), Value::Null).await;
            ok()
        }
        Err(e) => bad(e.to_string()),
    }
}

#[cfg(test)]
mod config_api_tests {
    use super::*;

    #[test]
    fn server_without_config_component_cannot_save_scenarios() {
        assert!(has_config_api(&json!({"components": ["config", "light"]})));
        assert!(!has_config_api(&json!({"components": ["api", "homeassistant", "light"]})));
        assert!(has_config_api(&json!({"message": "Unauthorized"})));
    }
}
