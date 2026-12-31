use super::{App, bad, reply};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::Response,
};
use serde_json::{Value, json};
use std::collections::HashMap;

pub fn infer_web_music_source(action: &str, query: &str, id: &str) -> Option<&'static str> {
    match action {
        "play" | "queue" => crate::music::parse_alarm_stream_url(query)
            .ok()
            .map(|target| target.provider_id),
        "id" => {
            if query.len() == 11
                && query
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && !query.chars().all(|c| c.is_ascii_digit())
            {
                Some("youtube")
            } else {
                None
            }
        }
        "playlist" => {
            let trimmed = id.trim();
            let bare = trimmed.strip_prefix("VL").unwrap_or(trimmed);
            if trimmed.contains("youtube.com")
                || trimmed.contains("youtu.be")
                || [
                    "PL", "RD", "LL", "LM", "UU", "OLAK5uy_", "FL", "WL", "VL", "SS", "EC", "EL",
                    "PU", "TL", "LP", "CL", "SE",
                ]
                .iter()
                .any(|prefix| bare.starts_with(prefix))
            {
                Some("youtube")
            } else {
                None
            }
        }
        _ => None,
    }
}

pub async fn get(State(app): State<App>) -> Json<Value> {
    Json(app.engine.music.snapshot(&app.plugins).await)
}

pub async fn post(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let action = v["action"].as_str().unwrap_or("");
    let query = v["query"].as_str().unwrap_or("").trim();
    let source = v["source"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let account = v["account"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let (op, mut args) = match action {
        "start" => {
            let music = &app.engine.music;
            return match crate::multiroom::house::start_from_panel(&app).await {
                Ok(()) => reply(StatusCode::OK, music.snapshot(&app.plugins).await),
                Err(error) => bad(error),
            };
        }
        "play" | "queue" if query.is_empty() => return bad("Что включить?"),
        "play" => ("play", json!({"query":query})),
        "id" if !query.is_empty() => (
            "play_id",
            json!({"id":query,"title":v["title"],"author":v["author"]}),
        ),
        "queue" => (
            "enqueue",
            json!({"id":v["id"],"query":query,"title":v["title"],"author":v["author"]}),
        ),
        "like" | "unlike" => (
            "like",
            json!({
                "id": v["id"],
                "liked": action == "like",
                "title": v["title"],
                "author": v["author"]
            }),
        ),
        "mark_censored" => {
            let music = &app.engine.music;
            let args = json!({"id": v["id"], "marked": v["marked"], "replacement": v["replacement"]});
            return match music.call_provider(&app.plugins, "youtube", action, args).await {
                Ok(_) => reply(StatusCode::OK, music.snapshot(&app.plugins).await),
                Err(error) => bad(error),
            };
        }
        "dont_recommend" | "allow_recommend" => {
            let args = json!({
                "kind": v["kind"], "id": v["id"], "name": v["name"],
                "title": v["title"], "account": account,
            });
            return match app.engine.music.recommendation(&app.plugins, source, action, args).await {
                Ok(message) => {
                    let mut snap = app.engine.music.snapshot(&app.plugins).await;
                    if let Some(obj) = snap.as_object_mut() {
                        obj.insert("message".into(), json!(message));
                    }
                    reply(StatusCode::OK, snap)
                }
                Err(error) => bad(error),
            };
        }
        "liked" => (
            "play_liked",
            json!({
                "index": v.get("index").and_then(Value::as_u64),
                "shuffle": v["shuffle"] == true,
                "queue": v["queue"] == true
            }),
        ),
        "playlist" => {
            let id = v["id"].as_str().unwrap_or("").trim();
            if id.is_empty() && query.is_empty() {
                return bad("Укажите плейлист");
            }
            (
                "play_playlist",
                json!({
                    "id": id,
                    "query": query,
                    "index": v.get("index").and_then(Value::as_u64),
                    "shuffle": v["shuffle"] == true,
                    "queue": v["queue"] == true
                }),
            )
        }
        "album" => {
            let id = v["id"].as_str().unwrap_or("").trim();
            if id.is_empty() {
                return bad("Укажите альбом");
            }
            (
                "play_album",
                json!({
                    "id": id,
                    "shuffle": v["shuffle"] == true,
                    "queue": v["queue"] == true
                }),
            )
        }
        "pause" | "resume" | "next" | "prev" | "stop" => (action, Value::Null),
        "related" => ("related", json!({"play": true})),
        "seek" => match v["sec"].as_f64().filter(|s| s.is_finite() && *s >= 0.0) {
            Some(sec) => ("seek", json!({"delta":sec,"abs":true})),
            None => return bad("Неверная позиция"),
        },
        "queue_move" => {
            let (Some(index), Some(to), Some(expected), Some(target)) = (
                v["index"].as_u64(), v["to"].as_u64(), v["expected"].as_str(), v["target"].as_str(),
            ) else {
                return bad("Укажите обе позиции и идентификаторы треков");
            };
            (action, json!({"index":index, "to":to, "expected":expected, "target":target}))
        }
        "queue_play" | "unqueue" => match v["index"].as_u64() {
            Some(i) => (action, json!({"index":i, "expected":v["expected"]})),
            None => return bad("Неверный номер в очереди"),
        },
        "repeat" if v.get("mode").is_some() => match v["mode"].as_str() {
            Some(mode @ ("off" | "all" | "one")) => ("repeat", json!({"mode":mode, "on":mode == "one"})),
            _ => return bad("Неизвестный режим повтора"),
        },
        "repeat" => match v["on"].as_bool() {
            Some(on) => ("repeat", json!({"on": on})),
            None => return bad("Нужно указать on"),
        },
        "radio" => {
            let Some(on) = v["on"].as_bool() else {
                return bad("Нужно указать on");
            };
            let music = &app.engine.music;
            match music.resolve_provider(&app.plugins, source) {
                Ok(target) if target.id != "youtube" => {
                    if let Err(error) = music
                        .call_provider(&app.plugins, &target.id, "radio", json!({"on": on}))
                        .await
                    {
                        return bad(error);
                    }
                }
                Err(error) if source.is_some() => return bad(error),
                _ => {
                    if let Err(error) = app.store.update(|s| -> Result<(), std::io::Error> {
                        s.radio_off = !on;
                        Ok(())
                    }) {
                        return bad(error.to_string());
                    }
                }
            }
            return reply(StatusCode::OK, music.snapshot(&app.plugins).await);
        }
        _ => return bad("Неизвестная команда"),
    };
    if let Some(account) = account
        && matches!(action, "play" | "id" | "queue" | "liked" | "playlist" | "album")
        && let Some(obj) = args.as_object_mut()
    {
        obj.insert("account".into(), Value::String(account.to_string()));
    }
    let inferred_source = source.or_else(|| {
        infer_web_music_source(action, query, v["id"].as_str().unwrap_or("").trim())
            .filter(|id| app.plugins.music_provider(id).is_some() || app.plugins.provider(id).is_ok())
    });
    match app
        .engine
        .music
        .transport_with_source(&app.plugins, inferred_source, op, args)
        .await
    {
        Ok(_) => reply(
            StatusCode::OK,
            app.engine.music.snapshot(&app.plugins).await,
        ),
        Err(e) => bad(e),
    }
}

pub async fn youtube_state(app: &App) -> Value {
    let plugin = app.plugins.provider("youtube").is_ok();
    if !plugin {
        return json!({"plugin":false});
    }
    let mut state = app.engine.music.call_provider(&app.plugins, "youtube", "account", Value::Null).await
        .unwrap_or_else(|_| json!({}));
    if !state.is_object() {
        state = json!({});
    }
    state["plugin"] = true.into();
    state
}

async fn youtube_op(app: App, op: &str, args: Value) -> Response {
    match app.engine.music.call_provider(&app.plugins, "youtube", op, args).await {
        Ok(_) => reply(StatusCode::OK, youtube_state(&app).await),
        Err(error) => bad(error),
    }
}

pub async fn set_cookies(State(app): State<App>, Json(value): Json<Value>) -> Response {
    let Some(cookies) = value["cookies"].as_str().filter(|v| !v.is_empty() && v.len() <= 200 << 10) else {
        return bad("Нужен файл cookies.txt (до 200 КБ)");
    };
    youtube_op(app, "cookies_set", json!({"cookies":cookies})).await
}

pub async fn clear_cookies(State(app): State<App>) -> Response {
    youtube_op(app, "cookies_clear", Value::Null).await
}

pub async fn youtube_login(State(app): State<App>) -> Response {
    youtube_op(app, "account_begin", Value::Null).await
}

pub async fn youtube_logout(State(app): State<App>) -> Response {
    youtube_op(app, "account_logout", Value::Null).await
}

pub async fn youtube_library(
    State(app): State<App>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let refresh = q.get("refresh").is_some_and(|v| v == "1" || v == "true");
    let offset = q.get("offset").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let limit = q.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50).clamp(1, 50);
    match app
        .engine
        .music
        .call_provider(&app.plugins, "youtube", "library", json!({"refresh": refresh, "offset": offset, "limit": limit}))
        .await
    {
        Ok(value) => reply(StatusCode::OK, value),
        Err(error) => bad(error),
    }
}

/// Медиатека любого музыкального плагина (`?source=yandex-music`): его плейлисты.
pub async fn library(State(app): State<App>, Query(q): Query<HashMap<String, String>>) -> Response {
    let refresh = q.get("refresh").is_some_and(|v| v == "1" || v == "true");
    let Some(source) = q.get("source").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return bad("Укажите источник");
    };
    let mut args = json!({"refresh": refresh});
    if let Some(account) = q.get("account").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        args["account"] = Value::String(account.to_string());
    }
    match app.engine.music.call_provider(&app.plugins, source, "library", args).await {
        Ok(value) => reply(StatusCode::OK, value),
        Err(error) => bad(error),
    }
}

pub async fn yandex_music_state(app: &App) -> Value {
    let ym_settings = app.plugins.settings("yandex-music");
    let ym_token = ym_settings.get("token").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let ym_quality = ym_settings.get("quality").and_then(Value::as_str).unwrap_or("high").to_string();
    let ym_status = app.plugins.list().into_iter()
        .find(|p| p["id"] == "yandex-music")
        .and_then(|p| p["status"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let plugin = app.plugins.music_provider("yandex-music").is_some();
    if let crate::plugins::YandexAccounts::Known(mut state) = app.plugins.yandex_accounts(std::time::Duration::from_millis(400)).await {
        let accounts_len = state.get("accounts").and_then(Value::as_array).map_or(0, Vec::len);
        state["plugin"] = json!(true);
        state["configured"] = json!(accounts_len > 0 || !ym_token.is_empty());
        state["quality"] = json!(ym_quality);
        if state.get("status").and_then(Value::as_str).is_none_or(str::is_empty) {
            state["status"] = json!(ym_status);
        }
        state["token_tail"] = json!(super::state::mask(&ym_token));
        return state;
    }
    json!({
        "plugin": plugin,
        "configured": !ym_token.is_empty(),
        "token_tail": super::state::mask(&ym_token),
        "quality": ym_quality,
        "status": ym_status,
        "accounts": [],
        "active_account_id": "",
        "default_account_id": "",
    })
}

pub async fn yandex_music_accounts_get(State(app): State<App>) -> Response {
    reply(StatusCode::OK, yandex_music_state(&app).await)
}

const YM_NOT_CONFIRMED: &str = "Вход сохранён, но Яндекс Музыка его не подтвердила. Проверьте связь или войдите заново.";

/// Плагин до 1.1.4: один вход, токен лежит в настройках плагина.
async fn yandex_music_single_account(app: &App, action: &str, v: &Value) -> Response {
    if app.plugins.music_provider("yandex-music").is_none() {
        return bad("Установите и включите плагин «Яндекс Музыка» на странице «Плагины».");
    }
    let mut message = Value::Null;
    match action {
        "add" => {
            let mut map = serde_json::Map::new();
            map.insert("token".into(), json!(v["token"].as_str().unwrap_or("").trim()));
            if let Err(error) = app.plugins.set_settings("yandex-music", &map) {
                return bad(error);
            }
            message = match app.plugins.card_action("yandex-music", "check", Default::default()).await {
                Ok(checked) => checked["message"].clone(),
                Err(_) => json!(YM_NOT_CONFIRMED),
            };
        }
        "check" | "wave" => match app.plugins.card_action("yandex-music", action, Default::default()).await {
            Ok(checked) => message = checked["message"].clone(),
            Err(error) => return bad(error),
        },
        "clear" => clear_legacy_ym_token(app),
        _ => return bad("Несколько аккаунтов появятся после обновления плагина «Яндекс Музыка» в каталоге"),
    }
    let mut state = yandex_music_state(app).await;
    if message.is_string() {
        state["message"] = message;
    }
    reply(StatusCode::OK, state)
}

fn clear_legacy_ym_token(app: &App) {
    let mut map = serde_json::Map::new();
    map.insert("token".into(), Value::Null);
    let _ = app.plugins.set_settings("yandex-music", &map);
}

pub async fn yandex_music_accounts_post(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let action = v["action"].as_str().unwrap_or("").trim();
    let (op, args, clear_legacy) = match action {
        "add" => {
            let token = v["token"].as_str().unwrap_or("").trim();
            if token.is_empty() {
                return bad("Нужен токен Яндекс Музыки");
            }
            (
                "account_add",
                json!({
                    "token": token,
                    "label": v["label"].as_str().unwrap_or("").trim(),
                    "aliases": v["aliases"],
                    "voiceprint_id": v["voiceprint_id"].as_str().unwrap_or("").trim(),
                    "select": v.get("set_active").or_else(|| v.get("select")).and_then(Value::as_bool),
                }),
                true,
            )
        }
        "select" => {
            let id = v["id"].as_str().unwrap_or("").trim();
            if id.is_empty() {
                return bad("Укажите аккаунт");
            }
            ("account_select", json!({"id": id}), false)
        }
        "update" => {
            let id = v["id"].as_str().unwrap_or("").trim();
            if id.is_empty() {
                return bad("Укажите аккаунт");
            }
            let mut obj = json!({"id": id});
            for key in ["label", "aliases", "voiceprint_id", "token"] {
                if let Some(val) = v.get(key) {
                    obj[key] = val.clone();
                }
            }
            ("account_update", obj, false)
        }
        "remove" => {
            let id = v["id"].as_str().unwrap_or("").trim();
            if id.is_empty() {
                return bad("Укажите аккаунт");
            }
            ("account_remove", json!({"id": id}), true)
        }
        "clear" => ("account_clear", Value::Null, true),
        "check" => (
            "account_check",
            json!({"id": v["id"].as_str().unwrap_or("").trim()}),
            false,
        ),
        "wave" => (
            "account_wave",
            json!({"id": v["id"].as_str().unwrap_or("").trim()}),
            false,
        ),
        _ => return bad("Неизвестное действие с аккаунтом"),
    };
    if matches!(app.plugins.yandex_accounts(std::time::Duration::from_secs(10)).await, crate::plugins::YandexAccounts::Single) {
        return yandex_music_single_account(&app, action, &v).await;
    }
    let music = &app.engine.music;
    let mut result = match music.call_provider(&app.plugins, "yandex-music", op, args).await {
        Ok(r) => r,
        Err(error) => return bad(error),
    };
    if clear_legacy {
        clear_legacy_ym_token(&app);
    }
    if action == "add" {
        // Плагин только сохраняет токен — сразу проверяем, что Яндекс его принимает.
        let id = result["account"]["id"].clone();
        result["message"] = match music.call_provider(&app.plugins, "yandex-music", "account_check", json!({"id": id})).await {
            Ok(checked) => {
                if checked["account"].is_object() {
                    result["account"] = checked["account"].clone();
                }
                checked["message"].clone()
            }
            Err(_) => json!(YM_NOT_CONFIRMED),
        };
    }
    let mut state = yandex_music_state(&app).await;
    if let Some(msg) = result.get("message").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        state["message"] = Value::String(msg.to_string());
    }
    if let Some(acc) = result.get("account") {
        state["account"] = acc.clone();
    }
    reply(StatusCode::OK, state)
}

/// Треки плейлиста музыкального плагина.
pub async fn playlist(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let refresh = q.get("refresh").is_some_and(|v| v == "1" || v == "true");
    let offset = q.get("offset").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let limit = q.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50).clamp(1, 50);
    let Some(source) = q.get("source").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return bad("Укажите источник");
    };
    match app.engine.music.call_provider(&app.plugins, source, "playlist_items", json!({"id": id, "refresh": refresh, "offset": offset, "limit": limit})).await {
        Ok(value) => reply(StatusCode::OK, value),
        Err(error) => bad(error),
    }
}

pub async fn youtube_playlist(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let refresh = q.get("refresh").is_some_and(|v| v == "1" || v == "true");
    let offset = q.get("offset").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let limit = q.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50).clamp(1, 50);
    match app
        .engine
        .music
        .call_provider(
            &app.plugins,
            "youtube",
            "playlist_items",
            json!({"id": id, "refresh": refresh, "offset": offset, "limit": limit}),
        )
        .await
    {
        Ok(value) => reply(StatusCode::OK, value),
        Err(error) => bad(error),
    }
}

pub async fn youtube_replacements(State(app): State<App>) -> Response {
    youtube_replacements_op(app, "censored_list", Value::Null).await
}

pub async fn save_youtube_replacement(State(app): State<App>, Json(value): Json<Value>) -> Response {
    youtube_replacements_op(app, "save_censored", value).await
}

async fn youtube_replacements_op(app: App, op: &str, args: Value) -> Response {
    match app.engine.music.call_provider(&app.plugins, "youtube", op, args).await {
        Ok(value) => reply(StatusCode::OK, value),
        Err(error) => bad(error),
    }
}

pub async fn youtube_like(State(app): State<App>, Json(v): Json<Value>) -> Response {
    match app.engine.music.call_provider(&app.plugins, "youtube", "like", v).await {
        Ok(value) => reply(
            StatusCode::OK,
            json!({
                "ok": true,
                "id": value["id"],
                "liked": value["liked"],
                "track": value["track"],
                "music": app.engine.music.snapshot(&app.plugins).await,
            }),
        ),
        Err(error) => bad(error),
    }
}

pub async fn youtube_search(
    State(app): State<App>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let args = json!({
        "query": q.get("q").map(String::as_str).unwrap_or(""),
        "type": q.get("type").map(String::as_str).unwrap_or("video"),
        "sort": q.get("sort").map(String::as_str).unwrap_or("relevance"),
        "date": q.get("date").map(String::as_str).unwrap_or(""),
        "duration": q.get("duration").map(String::as_str).unwrap_or(""),
        "live": q.get("live").is_some_and(|v| v == "1" || v == "true"),
    });
    match app.engine.music.call_provider(&app.plugins, "youtube", "search", args).await {
        Ok(value) => reply(StatusCode::OK, value),
        Err(error) => bad(error),
    }
}

pub async fn music_suggest(
    State(app): State<App>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let query = q.get("q").map(|s| s.trim()).unwrap_or("");
    if query.is_empty() {
        return reply(StatusCode::OK, json!({ "suggestions": [] }));
    }
    let requested = q
        .get("source")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let Ok(target) = app.engine.music.resolve_provider(&app.plugins, requested) else {
        return reply(StatusCode::OK, json!({ "suggestions": [] }));
    };
    let args = json!({ "query": query });
    match app
        .engine
        .music
        .call_provider(&app.plugins, &target.id, "suggest", args)
        .await
    {
        Ok(value) => {
            let suggestions = value
                .get("suggestions")
                .and_then(|v| v.as_array())
                .cloned()
                .or_else(|| value.as_array().cloned())
                .unwrap_or_default();
            reply(
                StatusCode::OK,
                json!({ "source": target.id, "query": query, "suggestions": suggestions }),
            )
        }
        Err(_) => reply(
            StatusCode::OK,
            json!({ "source": target.id, "query": query, "suggestions": [] }),
        ),
    }
}

pub async fn music_search(
    State(app): State<App>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let query = q.get("q").map(|s| s.trim()).unwrap_or("");
    let continuation = q.get("continuation").map(|s| s.trim()).unwrap_or("");
    if query.is_empty() && continuation.is_empty() {
        return bad("Введите поисковый запрос");
    }
    let requested = q
        .get("source")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let target = match app.engine.music.resolve_provider(&app.plugins, requested) {
        Ok(p) => p,
        Err(err) => return bad(err),
    };
    let default_type = if target.id == "youtube" {
        "video"
    } else if target.id == "yandex-music" {
        "track"
    } else {
        ""
    };
    let args = json!({
        "query": query,
        "type": q.get("type").map(String::as_str).filter(|s| !s.trim().is_empty()).unwrap_or(default_type),
        "sort": q.get("sort").map(String::as_str).unwrap_or("relevance"),
        "date": q.get("date").map(String::as_str).unwrap_or(""),
        "duration": q.get("duration").map(String::as_str).unwrap_or(""),
        "live": q.get("live").is_some_and(|v| v == "1" || v == "true"),
        "hd": q.get("hd").is_some_and(|v| v == "1" || v == "true"),
        "subtitles": q.get("subtitles").is_some_and(|v| v == "1" || v == "true"),
        "params": q.get("params").map(String::as_str).unwrap_or(""),
        "continuation": continuation,
    });
    match app
        .engine
        .music
        .call_provider(&app.plugins, &target.id, "search", args)
        .await
    {
        Ok(mut value) => {
            if let Some(obj) = value.as_object_mut() {
                obj.entry("source").or_insert_with(|| json!(target.id));
                obj.entry("source_name").or_insert_with(|| json!(target.name));
                if !obj.contains_key("items") {
                    obj.insert("items".into(), json!([]));
                }
            } else if value.is_array() {
                value = json!({
                    "source": target.id,
                    "source_name": target.name,
                    "items": value,
                });
            } else {
                value = json!({
                    "source": target.id,
                    "source_name": target.name,
                    "items": [],
                });
            }
            reply(StatusCode::OK, value)
        }
        Err(error) => bad(error),
    }
}

#[cfg(test)]
mod tests {
    use super::infer_web_music_source;

    #[test]
    fn infers_youtube_from_id_and_playlist_prefixes() {
        assert_eq!(infer_web_music_source("id", "dQw4w9WgXcQ", ""), Some("youtube"));
        assert_eq!(infer_web_music_source("id", "12345678901", ""), None);
        assert_eq!(infer_web_music_source("id", "98765", ""), None);
        assert_eq!(infer_web_music_source("playlist", "", "PL12345678"), Some("youtube"));
        assert_eq!(infer_web_music_source("playlist", "", "VLPL12345678"), Some("youtube"));
        assert_eq!(infer_web_music_source("playlist", "", "https://www.youtube.com/playlist?list=PL123"), Some("youtube"));
        assert_eq!(infer_web_music_source("playlist", "", "OLAK5uy_abc"), Some("youtube"));
        assert_eq!(infer_web_music_source("playlist", "", "1003"), None);
    }

    #[test]
    fn infers_provider_from_stream_urls_for_play_and_queue() {
        assert_eq!(
            infer_web_music_source("play", "https://youtu.be/dQw4w9WgXcQ", ""),
            Some("youtube")
        );
        assert_eq!(
            infer_web_music_source("queue", "https://music.yandex.ru/track/12345", ""),
            Some("yandex-music")
        );
        assert_eq!(infer_web_music_source("play", "моя волна", ""), None);
    }
}
