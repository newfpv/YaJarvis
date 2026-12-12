//! Standalone HTTP API для локальных подсистем без Алисы: таймеры/будильники, Bluetooth, Wi-Fi, биометрия, VQE и режим «Без Алисы».

use super::{App, bad, ok, reply};
use crate::timers::{
    DEFAULT_ALARM_FADE_IN_S, DEFAULT_ALARM_VOLUME, DismissMode, Item, Kind, MAX_ALARM_FADE_IN_S,
    MAX_ALARM_VOLUME, MIN_ALARM_VOLUME, item_clock_hm, next_clock_fire, next_repeat_fire,
    parse_hhmm,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn parse_repeat_days(v: &Value) -> Result<Vec<u8>, String> {
    let Some(arr) = v.as_array() else {
        return Err("Дни повтора должны быть массивом чисел 0..6".into());
    };
    let mut days = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(d) = entry.as_u64().and_then(|x| u8::try_from(x).ok()).filter(|x| *x < 7) else {
            return Err("Некорректный день недели (ожидается 0..6)".into());
        };
        if !days.contains(&d) {
            days.push(d);
        }
    }
    days.sort_unstable();
    Ok(days)
}

fn parse_alarm_volume(v: &Value) -> Result<u8, &'static str> {
    let Some(n) = v.as_i64() else {
        return Err("Укажите громкость будильника от 1 до 10");
    };
    if !(i64::from(MIN_ALARM_VOLUME)..=i64::from(MAX_ALARM_VOLUME)).contains(&n) {
        return Err("Укажите громкость будильника от 1 до 10");
    }
    Ok(n as u8)
}

fn clean_timer_label(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect::<String>()
        .trim()
        .to_string()
}

fn stream_providers_json(app: &App) -> Vec<Value> {
    app.engine
        .host
        .music_providers()
        .into_iter()
        .filter(|p| matches!(p.id.as_str(), "youtube" | "yandex-music"))
        .map(|p| json!({ "id": p.id, "name": p.name }))
        .collect()
}

fn validate_alarm_stream_url(app: &App, raw: &str) -> Result<String, String> {
    let target = crate::music::parse_alarm_stream_url(raw)?;
    if app.engine.host.music_provider(target.provider_id).is_none() {
        let name = if target.provider_id == "youtube" {
            "YouTube"
        } else {
            "Яндекс Музыка"
        };
        return Err(format!("Включите плагин «{name}» в разделе «Подключения»."));
    }
    Ok(target.canonical_url)
}

fn stream_status(app: &App, url: &str) -> (Option<&'static str>, bool) {
    if url.trim().is_empty() {
        return (None, false);
    }
    match crate::music::parse_alarm_stream_url(url) {
        Ok(t) => (
            Some(t.provider_id),
            app.engine.host.music_provider(t.provider_id).is_some(),
        ),
        Err(_) => (None, false),
    }
}

pub(crate) fn default_alarm_sound_json(app: &App) -> Value {
    let mut info = crate::sounds::alarm_sound_info(&app.data_dir);
    let stream_url = app.store.with(|s| s.alarm_stream_url.clone());
    let (stream_provider, stream_available) = stream_status(app, &stream_url);
    if let Some(obj) = info.as_object_mut() {
        obj.insert("stream_url".into(), json!(stream_url));
        obj.insert("stream_provider".into(), json!(stream_provider));
        obj.insert("stream_available".into(), json!(stream_available));
    }
    info
}

fn timer_item_json(app: &App, now_z: &jiff::Zoned, item: &Item) -> Value {
    let now_u = now_z.timestamp().as_second();
    let time = item_clock_hm(item.fire_at, now_z.time_zone())
        .map(|(h, m)| format!("{h:02}:{m:02}"))
        .unwrap_or_default();
    let sound = if item.kind == Kind::Alarm {
        crate::sounds::alarm_sound_info_for(&app.data_dir, Some(&item.id))
    } else {
        Value::Null
    };
    let (stream_provider, stream_available) = if item.kind == Kind::Alarm {
        stream_status(app, &item.stream_url)
    } else {
        (None, false)
    };
    json!({
        "id": item.id,
        "kind": item.kind,
        "fire_at": item.fire_at,
        "duration_s": item.duration_s,
        "label": item.label,
        "repeat_days": item.repeat_days,
        "enabled": item.enabled,
        "dismiss_mode": item.dismiss_mode,
        "fade_in_s": item.fade_in_s,
        "volume": item.effective_volume(),
        "stream_url": item.stream_url,
        "stream_provider": stream_provider,
        "stream_available": stream_available,
        "time": time,
        "remaining_s": (item.fire_at - now_u).max(0),
        "sound": sound,
    })
}

fn all_items_json(app: &App, now_z: &jiff::Zoned) -> Vec<Value> {
    app.timers
        .list()
        .iter()
        .map(|item| timer_item_json(app, now_z, item))
        .collect()
}

pub async fn timers_list(State(app): State<App>) -> Json<Value> {
    let now_z = app.store.with(|s| s.now());
    let now_u = now_z.timestamp().as_second();
    let ringing = app
        .timers
        .ringing_item()
        .map(|item| timer_item_json(&app, &now_z, &item));
    Json(json!({
        "ringing": ringing,
        "items": all_items_json(&app, &now_z),
        "default_sound": default_alarm_sound_json(&app),
        "stream_providers": stream_providers_json(&app),
        "now": now_u,
    }))
}

pub async fn timers_add(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let now_z = app.store.with(|s| s.now());
    let now_u = now_z.timestamp().as_second();
    let kind_str = v["kind"].as_str().unwrap_or("");
    let label = clean_timer_label(v["label"].as_str().unwrap_or(""));

    if kind_str == "alarm" || (kind_str.is_empty() && v["time"].is_string()) {
        let Some((h, m)) = v["time"].as_str().and_then(parse_hhmm) else {
            return bad("Укажите время будильника ЧЧ:ММ");
        };
        let days = match v.get("repeat_days") {
            Some(val) if !val.is_null() => match parse_repeat_days(val) {
                Ok(d) => d,
                Err(msg) => return bad(msg),
            },
            _ => vec![],
        };
        let dismiss_mode = match v.get("dismiss_mode").and_then(Value::as_str) {
            Some(raw) => match DismissMode::parse(raw) {
                Some(m) => m,
                None => return bad("Неверный режим выключения будильника"),
            },
            None => {
                if app.store.with(|s| s.alarm_button_only) {
                    DismissMode::Button
                } else {
                    DismissMode::Both
                }
            }
        };
        let fade_in_s = v
            .get("fade_in_s")
            .and_then(Value::as_u64)
            .map(|x| x.min(u64::from(MAX_ALARM_FADE_IN_S)) as u16)
            .unwrap_or(DEFAULT_ALARM_FADE_IN_S);
        let volume = match v.get("volume") {
            Some(val) if !val.is_null() => match parse_alarm_volume(val) {
                Ok(lvl) => lvl,
                Err(msg) => return bad(msg),
            },
            _ => DEFAULT_ALARM_VOLUME,
        };
        let enabled = v.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let stream_url = match v.get("stream_url").and_then(Value::as_str) {
            Some(raw) if !raw.trim().is_empty() => match validate_alarm_stream_url(&app, raw) {
                Ok(u) => u,
                Err(msg) => return bad(msg),
            },
            _ => String::new(),
        };
        let Some(fire_at) = next_clock_fire(&now_z, h, m, &days) else {
            return bad("Не удалось вычислить время будильника");
        };
        let item = app.timers.add_alarm_with_options(
            fire_at,
            label,
            days,
            dismiss_mode,
            fade_in_s,
            enabled,
            stream_url,
            volume,
        );
        return reply(
            StatusCode::OK,
            json!({
                "item": timer_item_json(&app, &now_z, &item),
                "items": all_items_json(&app, &now_z),
            }),
        );
    }

    if kind_str == "reminder" {
        let fire_at = if let Some(mins) = v["in_minutes"].as_i64().filter(|m| *m > 0) {
            now_u + mins * 60
        } else if let Some((h, m)) = v["time"].as_str().and_then(parse_hhmm) {
            let Some(ts) = next_clock_fire(&now_z, h, m, &[]) else {
                return bad("Не удалось вычислить время напоминания");
            };
            ts
        } else {
            return bad("Укажите time (ЧЧ:ММ) или in_minutes");
        };
        let item = app.timers.add(Kind::Reminder, fire_at, 0, label, vec![]);
        return reply(
            StatusCode::OK,
            json!({
                "item": timer_item_json(&app, &now_z, &item),
                "items": all_items_json(&app, &now_z),
            }),
        );
    }

    let secs = v["seconds"].as_i64().unwrap_or(0)
        + v["minutes"].as_i64().unwrap_or(0) * 60
        + v["hours"].as_i64().unwrap_or(0) * 3600;
    if !(1..=86400).contains(&secs) {
        return bad("Укажите длительность таймера от 1 секунды до 24 часов");
    }
    let item = app.timers.add(Kind::Timer, now_u + secs, secs, label, vec![]);
    reply(
        StatusCode::OK,
        json!({
            "item": timer_item_json(&app, &now_z, &item),
            "items": all_items_json(&app, &now_z),
        }),
    )
}

pub async fn timers_update(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(v): Json<Value>,
) -> Response {
    let now_z = app.store.with(|s| s.now());
    let now_u = now_z.timestamp().as_second();

    let new_label = v
        .get("label")
        .and_then(Value::as_str)
        .map(clean_timer_label);
    let new_days = match v.get("repeat_days") {
        Some(val) if !val.is_null() => match parse_repeat_days(val) {
            Ok(d) => Some(d),
            Err(msg) => return bad(msg),
        },
        _ => None,
    };
    let new_dismiss = match v.get("dismiss_mode") {
        Some(val) if !val.is_null() => match val.as_str().and_then(DismissMode::parse) {
            Some(m) => Some(m),
            None => return bad("Неверный режим выключения будильника"),
        },
        _ => None,
    };
    let new_fade = match v.get("fade_in_s") {
        Some(val) if !val.is_null() => match val.as_u64() {
            Some(n) => Some(n.min(u64::from(MAX_ALARM_FADE_IN_S)) as u16),
            None => return bad("Некорректное время плавного нарастания"),
        },
        _ => None,
    };
    let new_volume = match v.get("volume") {
        Some(val) if !val.is_null() => match parse_alarm_volume(val) {
            Ok(lvl) => Some(lvl),
            Err(msg) => return bad(msg),
        },
        _ => None,
    };
    let new_time = match v.get("time") {
        Some(val) if !val.is_null() => match val.as_str().and_then(parse_hhmm) {
            Some(hm) => Some(hm),
            None => return bad("Укажите время будильника ЧЧ:ММ"),
        },
        _ => None,
    };
    let shift_mins = match v.get("shift_minutes") {
        Some(val) if !val.is_null() => match val.as_i64() {
            Some(m) if (-720..=720).contains(&m) && m != 0 => Some(m),
            _ => return bad("Укажите перенос от -720 до +720 минут"),
        },
        _ => None,
    };
    let new_enabled = v.get("enabled").and_then(Value::as_bool);
    let new_stream_url = match v.get("stream_url") {
        Some(val) if val.is_null() => Some(String::new()),
        Some(val) => match val.as_str() {
            Some(raw) if raw.trim().is_empty() => Some(String::new()),
            Some(raw) => match validate_alarm_stream_url(&app, raw) {
                Ok(u) => Some(u),
                Err(msg) => return bad(msg),
            },
            None => return bad("Некорректная ссылка будильника"),
        },
        None => None,
    };

    let updated = app.timers.update(&id, |it| {
        if let Some(l) = &new_label {
            it.label = l.clone();
        }
        let days_changed = new_days.is_some();
        if let Some(days) = &new_days {
            it.repeat_days = days.clone();
        }
        if let Some(mode) = new_dismiss {
            it.dismiss_mode = mode;
        }
        if let Some(fade) = new_fade {
            it.fade_in_s = fade;
        }
        if let Some(vol) = new_volume {
            it.volume = vol;
        }
        if let Some(en) = new_enabled {
            it.enabled = en;
        }
        if let Some(su) = &new_stream_url {
            it.stream_url = su.clone();
        }

        if let Some(shift) = shift_mins {
            let base = it.fire_at.max(now_u);
            let shifted = base + shift * 60;
            if shifted <= now_u {
                return Err("Нельзя перенести будильник в прошлое.".into());
            }
            it.fire_at = shifted;
            if shift > 0 && new_enabled.is_none() {
                it.enabled = true;
            }
        } else if let Some((h, m)) = new_time {
            let fire_at = next_clock_fire(&now_z, h, m, &it.repeat_days)
                .ok_or_else(|| "Не удалось вычислить время будильника.".to_string())?;
            it.fire_at = fire_at;
        } else if it.kind == Kind::Alarm && (days_changed || (it.enabled && it.fire_at <= now_u)) {
            if let Some(next) = next_repeat_fire(&now_z, it.fire_at, &it.repeat_days) {
                it.fire_at = next;
            }
        }
        Ok(())
    });

    match updated {
        Ok(item) => {
            if !item.stream_url.is_empty() {
                let _ = crate::sounds::delete_alarm_sound_for(&app.data_dir, Some(&id));
            }
            reply(
                StatusCode::OK,
                json!({
                    "item": timer_item_json(&app, &now_z, &item),
                    "items": all_items_json(&app, &now_z),
                }),
            )
        }
        Err(msg) => bad(msg),
    }
}

pub async fn timers_delete(State(app): State<App>, Path(id): Path<String>) -> Response {
    app.engine.stop_alarm_preview();
    if app.timers.remove(&id) {
        let _ = crate::sounds::delete_alarm_sound_for(&app.data_dir, Some(&id));
        ok()
    } else {
        bad("Таймер или будильник не найден")
    }
}

pub async fn timers_dismiss(State(app): State<App>) -> Json<Value> {
    let dismissed = app.engine.dismiss_timer_force("панель");
    Json(json!({"dismissed": dismissed}))
}

#[derive(serde::Deserialize)]
pub struct AlarmSoundQuery {
    name: Option<String>,
}

pub async fn alarm_sound_get(State(app): State<App>) -> Json<Value> {
    Json(default_alarm_sound_json(&app))
}

pub async fn alarm_sound_set_stream(State(app): State<App>, Json(v): Json<Value>) -> Response {
    app.engine.stop_alarm_preview();
    let raw = v
        .get("stream_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if raw.is_empty() {
        if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
            s.alarm_stream_url.clear();
            Ok(())
        }) {
            return bad(e.to_string());
        }
        return reply(StatusCode::OK, default_alarm_sound_json(&app));
    }
    let canonical = match validate_alarm_stream_url(&app, &raw) {
        Ok(u) => u,
        Err(msg) => return bad(msg),
    };
    if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
        s.alarm_stream_url = canonical;
        Ok(())
    }) {
        return bad(e.to_string());
    }
    let _ = crate::sounds::delete_alarm_sound(&app.data_dir);
    reply(StatusCode::OK, default_alarm_sound_json(&app))
}

pub async fn alarm_sound_upload(
    State(app): State<App>,
    Query(query): Query<AlarmSoundQuery>,
    bytes: axum::body::Bytes,
) -> Response {
    app.engine.stop_alarm_preview();
    let name = query.name.unwrap_or_default();
    let dir = app.data_dir.clone();
    match tokio::task::spawn_blocking(move || crate::sounds::save_alarm_sound(&dir, &name, &bytes)).await {
        Ok(Ok(_info)) => {
            if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
                s.alarm_stream_url.clear();
                Ok(())
            }) {
                return bad(e.to_string());
            }
            reply(StatusCode::OK, default_alarm_sound_json(&app))
        }
        Ok(Err(msg)) => bad(msg),
        Err(e) => bad(e.to_string()),
    }
}

pub async fn alarm_sound_delete(State(app): State<App>) -> Response {
    app.engine.stop_alarm_preview();
    if let Err(e) = crate::sounds::delete_alarm_sound(&app.data_dir) {
        return bad(e);
    }
    if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
        s.alarm_stream_url.clear();
        Ok(())
    }) {
        return bad(e.to_string());
    }
    reply(StatusCode::OK, default_alarm_sound_json(&app))
}

fn parse_preview_stream_url(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|v| v.get("stream_url").and_then(Value::as_str).map(|s| s.trim().to_string()))
}

pub async fn alarm_sound_test(State(app): State<App>, bytes: axum::body::Bytes) -> Response {
    if app.engine.is_alarm_previewing() {
        app.engine.stop_alarm_preview();
        return reply(StatusCode::OK, json!({"ok": true, "playing": false}));
    }
    let url = match parse_preview_stream_url(&bytes) {
        Some(u) => u,
        None => app.store.with(|s| s.alarm_stream_url.clone()),
    };
    if !url.trim().is_empty() {
        return match app.engine.start_alarm_stream_preview(&url).await {
            Ok(playing) => reply(StatusCode::OK, json!({"ok": true, "playing": playing})),
            Err(msg) => bad(msg),
        };
    }
    match app.engine.toggle_alarm_preview() {
        Ok(playing) => reply(StatusCode::OK, json!({"ok": true, "playing": playing})),
        Err(msg) => bad(msg),
    }
}

pub async fn alarm_item_sound_upload(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<AlarmSoundQuery>,
    bytes: axum::body::Bytes,
) -> Response {
    if !app.timers.get(&id).is_some_and(|it| it.kind == Kind::Alarm) {
        return bad("Будильник не найден");
    }
    app.engine.stop_alarm_preview();
    let name = query.name.unwrap_or_default();
    let dir = app.data_dir.clone();
    let item_id = id.clone();
    match tokio::task::spawn_blocking(move || {
        crate::sounds::save_alarm_sound_for(&dir, Some(&item_id), &name, &bytes)
    })
    .await
    {
        Ok(Ok(info)) => {
            let _ = app.timers.update(&id, |it| {
                it.stream_url.clear();
                Ok(())
            });
            reply(StatusCode::OK, info)
        }
        Ok(Err(msg)) => bad(msg),
        Err(e) => bad(e.to_string()),
    }
}

pub async fn alarm_item_sound_delete(State(app): State<App>, Path(id): Path<String>) -> Response {
    if !app.timers.get(&id).is_some_and(|it| it.kind == Kind::Alarm) {
        return bad("Будильник не найден");
    }
    app.engine.stop_alarm_preview();
    match crate::sounds::delete_alarm_sound_for(&app.data_dir, Some(&id)) {
        Ok(()) => reply(StatusCode::OK, json!({"custom": false})),
        Err(e) => bad(e),
    }
}

pub async fn alarm_item_sound_test(
    State(app): State<App>,
    Path(id): Path<String>,
    bytes: axum::body::Bytes,
) -> Response {
    let Some(item) = app.timers.get(&id).filter(|it| it.kind == Kind::Alarm) else {
        return bad("Будильник не найден");
    };
    if app.engine.is_alarm_previewing() {
        app.engine.stop_alarm_preview();
        return reply(StatusCode::OK, json!({"ok": true, "playing": false}));
    }
    let body_json = (!bytes.is_empty())
        .then(|| serde_json::from_slice::<Value>(&bytes).ok())
        .flatten();
    if body_json
        .as_ref()
        .and_then(|v| v.get("use_default").and_then(Value::as_bool))
        .unwrap_or(false)
    {
        let global_url = app.store.with(|s| s.alarm_stream_url.clone());
        if !global_url.trim().is_empty() {
            return match app.engine.start_alarm_stream_preview(&global_url).await {
                Ok(playing) => reply(StatusCode::OK, json!({"ok": true, "playing": playing})),
                Err(msg) => bad(msg),
            };
        }
        return match app.engine.toggle_alarm_preview() {
            Ok(playing) => reply(StatusCode::OK, json!({"ok": true, "playing": playing})),
            Err(msg) => bad(msg),
        };
    }
    let explicit_url = body_json.as_ref().and_then(|v| {
        v.get("stream_url")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
    });
    let effective_url = match explicit_url {
        Some(u) => u,
        None if !item.stream_url.trim().is_empty() => item.stream_url.clone(),
        None if !crate::sounds::has_custom_alarm_sound_for(&app.data_dir, Some(&id)) => {
            app.store.with(|s| s.alarm_stream_url.clone())
        }
        None => String::new(),
    };
    if !effective_url.trim().is_empty() {
        return match app.engine.start_alarm_stream_preview(&effective_url).await {
            Ok(playing) => reply(StatusCode::OK, json!({"ok": true, "playing": playing})),
            Err(msg) => bad(msg),
        };
    }
    match app.engine.toggle_alarm_preview_for(Some(id)) {
        Ok(playing) => reply(StatusCode::OK, json!({"ok": true, "playing": playing})),
        Err(msg) => bad(msg),
    }
}

static MAX_WIFI_CONNECT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static MAX_BT_CHANGE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn max_display(
    State(app): State<App>,
    headers: axum::http::HeaderMap,
    gif: axum::body::Bytes,
) -> Response {
    if max_network_script(&app.data_dir).is_none() {
        return reply(StatusCode::NOT_FOUND, json!({"error": "Загрузка GIF доступна на Максе"}));
    }
    if !(14..=24_576).contains(&gif.len())
        || !matches!(&gif[..6], b"GIF87a" | b"GIF89a")
        || gif[6..10] != [25, 0, 16, 0]
    {
        return bad("Нужен GIF размером 25 × 16, не больше 24 КБ");
    }
    let Some(cookie) = headers.get(axum::http::header::COOKIE) else {
        return reply(StatusCode::UNAUTHORIZED, json!({"error": "Войдите в панель Джарвиса"}));
    };
    let message = "Макс не подтвердил показ GIF";
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
    else {
        return bad(message);
    };
    match client.post("http://127.0.0.1:8081/show")
        .header("Content-Type", "image/gif")
        .header("Origin", "http://127.0.0.1:8081")
        .header("Cookie", cookie)
        .body(gif)
        .send().await
    {
        Ok(response) if response.status().is_success() => {
            reply(StatusCode::OK, json!({"ok": true, "message": "GIF отправлен на табло"}))
        }
        Ok(response) if response.status() == StatusCode::SERVICE_UNAVAILABLE => {
            bad("Сначала настройте локальное подключение Макса")
        }
        _ => bad(message),
    }
}

pub(super) fn max_network_script(data_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    data_dir.parent()
        .map(|dir| dir.join("bin/max-network"))
        .filter(|script| script.is_file())
}

async fn max_network(script: std::path::PathBuf, action: &str, body: Value) -> Result<Value, String> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let result = tokio::time::timeout(Duration::from_secs(22), async {
        let mut child = tokio::process::Command::new(script)
            .arg(action)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(mut input) = child.stdin.take() {
            input.write_all(body.to_string().as_bytes()).await?;
        }
        child.wait_with_output().await
    })
    .await
    .map_err(|_| "Служба Android не ответила вовремя")?
    .map_err(|_| "Не удалось вызвать службу Android")?;

    if !result.status.success() {
        return Err("Не удалось выполнить команду Android".into());
    }
    let value: Value = serde_json::from_slice(&result.stdout)
        .map_err(|_| "Служба Android вернула некорректный ответ")?;
    if let Some(error) = value["error"].as_str() {
        return Err(error.to_string());
    }
    Ok(value)
}

fn android_reply(result: Result<Value, String>) -> Response {
    match result {
        Ok(value) => reply(StatusCode::OK, value),
        Err(error) => bad(error),
    }
}

pub async fn bt_get(State(app): State<App>) -> Response {
    if let Some(script) = max_network_script(&app.data_dir) {
        return android_reply(max_network(script, "bt-status", Value::Null).await);
    }
    let st = tokio::task::spawn_blocking(crate::bluetooth::status)
        .await
        .unwrap_or_default();
    let mut v = json!(st);
    v["name"] = json!(app.store.with(|s| s.bt_name.clone()));
    Json(v).into_response()
}

pub async fn bt_post(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let action = v["action"].as_str().unwrap_or("").to_string();
    if let Some(script) = max_network_script(&app.data_dir) {
        let command = match action.as_str() {
            "pair" | "on" => "bt-pair",
            "off" => "bt-off",
            "name" => "bt-name",
            _ => return bad("Неизвестное действие Bluetooth"),
        };
        let Ok(_lock) = MAX_BT_CHANGE.try_lock() else {
            return bad("Подождите завершения текущей команды Bluetooth");
        };
        return android_reply(max_network(script, command, v).await);
    }
    let name = v["name"].as_str().map(str::to_string);
    if action == "name" {
        let Some(name) = name.as_deref().and_then(crate::bluetooth::clean_name) else {
            return bad("Имя должно быть от 1 до 32 символов");
        };
        if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
            s.bt_name.clone_from(&name);
            Ok(())
        }) {
            return bad(e.to_string());
        }
    }
    let act_copy = action.clone();
    let res = tokio::task::spawn_blocking(move || match act_copy.as_str() {
        "pair" | "on" => crate::bluetooth::enable_pairing(name.as_deref()),
        "name" => crate::bluetooth::set_alias(name.as_deref().unwrap_or_default()),
        "off" => crate::bluetooth::disable(),
        _ => Err("Неизвестное действие Bluetooth".into()),
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match res {
        Ok(msg) => {
            if matches!(action.as_str(), "pair" | "on") {
                app.engine.leds.flash_bluetooth();
            }
            let st = tokio::task::spawn_blocking(crate::bluetooth::status)
                .await
                .unwrap_or_default();
            reply(StatusCode::OK, json!({"ok": true, "message": msg, "status": st}))
        }
        Err(e) => bad(e),
    }
}

pub async fn wifi_get(State(app): State<App>) -> Response {
    if let Some(script) = max_network_script(&app.data_dir) {
        return android_reply(max_network(script, "wifi-status", Value::Null).await);
    }
    let (status, networks) = tokio::task::spawn_blocking(|| {
        (
            crate::wifi::status(),
            crate::wifi::list_networks().unwrap_or_default(),
        )
    })
    .await
    .unwrap_or_default();
    Json(json!({"status": status, "networks": networks})).into_response()
}

pub async fn wifi_scan(State(app): State<App>) -> Response {
    if let Some(script) = max_network_script(&app.data_dir) {
        let Ok(_lock) = MAX_WIFI_CONNECT.try_lock() else {
            return bad("Подождите завершения текущей команды Wi-Fi");
        };
        return android_reply(max_network(script, "wifi-scan", Value::Null).await);
    }
    match tokio::task::spawn_blocking(crate::wifi::scan).await {
        Ok(Ok(list)) => reply(StatusCode::OK, json!({"networks": list})),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

pub async fn wifi_connect(State(app): State<App>, Json(v): Json<Value>) -> Response {
    if let Some(script) = max_network_script(&app.data_dir) {
        let Ok(_lock) = MAX_WIFI_CONNECT.try_lock() else {
            return bad("Подождите завершения текущей команды Wi-Fi");
        };
        return android_reply(max_network(script, "wifi-connect", v).await);
    }
    let ssid = v["ssid"].as_str().unwrap_or("").to_string();
    let psk = v["psk"].as_str().unwrap_or("").to_string();
    match tokio::task::spawn_blocking(move || crate::wifi::connect(&ssid, &psk)).await {
        Ok(Ok(msg)) => reply(StatusCode::OK, json!({"ok": true, "message": msg})),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

pub async fn wifi_delete(Path(id): Path<u32>) -> Response {
    match tokio::task::spawn_blocking(move || crate::wifi::remove(id)).await {
        Ok(Ok(())) => ok(),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

pub async fn wifi_setup_get(State(app): State<App>) -> Json<Value> {
    Json(json!(app.wifi_setup.state()))
}

pub async fn wifi_setup_start(State(app): State<App>) -> Response {
    if !cfg!(target_os = "linux") {
        return bad("Точка доступа Wi-Fi доступна только на колонке");
    }
    if app.wifi_setup.is_active() {
        return reply(
            StatusCode::OK,
            json!({"ok": true, "ssid": crate::wifi_ap::AP_SSID, "already_active": true}),
        );
    }
    let mgr = app.wifi_setup.clone();
    let eng = app.engine.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        if let Err(e) = mgr.start_ap(true).await {
            log::warn!("wifi_ap: не удалось запустить точку доступа из панели: {e}");
            eng.leds.flash_error();
        }
    });
    reply(StatusCode::OK, json!({"ok": true, "ssid": crate::wifi_ap::AP_SSID}))
}

pub async fn wifi_setup_stop(State(app): State<App>) -> Response {
    match app.wifi_setup.stop_ap().await {
        Ok(()) => ok(),
        Err(e) => bad(e),
    }
}

pub async fn bio_list(State(app): State<App>) -> Json<Value> {
    Json(app.bio.list_view())
}

pub async fn bio_enroll(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let name = v["name"].as_str().unwrap_or("").trim().to_string();
    let profile_id = v["profile_id"].as_str().unwrap_or("").trim().to_string();
    if name.is_empty() {
        return bad("Введите имя");
    }
    if !app.bio.available() {
        return bad("Модуль биометрии jarvis-bio недоступен на этой системе");
    }
    let res = tokio::task::spawn_blocking(move || {
        let (sub_id, rx) = app.engine.mic.subscribe(300);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut pcm: Vec<i16> = Vec::with_capacity(48000);
        while pcm.len() < 40000 && Instant::now() < deadline {
            if let Ok(frame) = rx.recv_timeout(Duration::from_millis(200)) {
                pcm.extend_from_slice(&frame);
            }
        }
        app.engine.mic.unsubscribe(sub_id);
        let Some(analysis) = app.bio.analyze(&pcm) else {
            return Err("Не удалось снять голосовой слепок — говорите 2–3 секунды во время записи".into());
        };
        app.bio.enroll(&name, &profile_id, analysis.emb)
    })
    .await;
    match res {
        Ok(Ok(view)) => reply(StatusCode::OK, json!({"ok": true, "voiceprint": view})),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

pub async fn bio_delete(State(app): State<App>, Path(id): Path<String>) -> Response {
    if app.bio.remove(&id) {
        ok()
    } else {
        bad("Слепок не найден")
    }
}

pub async fn vqe_get() -> Json<Value> {
    let st = tokio::task::spawn_blocking(crate::vqe_ctl::status)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    Json(json!(st))
}

pub async fn hw_loopback() -> Response {
    match tokio::task::spawn_blocking(crate::vqe_ctl::loopback_test).await {
        Ok(Ok(v)) => reply(StatusCode::OK, v),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

async fn max_assistant_command(script: std::path::PathBuf, command: &'static str) -> Result<Value, String> {
    let output = tokio::process::Command::new("/system/bin/sh")
        .arg(script)
        .arg(command)
        .kill_on_drop(command == "status")
        .output()
        .await
        .map_err(|_| "Не удалось запустить переключение микрофона Макса")?;
    let result = String::from_utf8_lossy(&output.stdout);
    let status = result.lines().last().unwrap_or("").trim();
    if output.status.success() && matches!(status, "alice" | "jarvis" | "unavailable") {
        return Ok(json!({"mode": status}));
    }
    let diagnostic = format!("{}\n{}", result, String::from_utf8_lossy(&output.stderr));
    let message = if diagnostic.contains("Switch in progress") {
        "Переключение уже идёт"
    } else if diagnostic.contains("microphone switch is off") {
        "Включите микрофон кнопкой на колонке и повторите"
    } else if diagnostic.contains("Alice restored") {
        "Джарвис не смог получить микрофон. Микрофон возвращён Алисе"
    } else {
        "Не удалось получить подтверждение от микрофона Макса"
    };
    Err(message.into())
}

pub async fn max_assistant_get(State(app): State<App>) -> Response {
    let Some(script) = crate::hardware::max_assistant_script(&app.data_dir) else {
        return reply(StatusCode::NOT_FOUND, json!({"error": "Переключатель микрофона доступен на Максе"}));
    };
    match tokio::time::timeout(Duration::from_secs(8), max_assistant_command(script, "status")).await {
        Ok(Ok(value)) => reply(StatusCode::OK, value),
        Ok(Err(message)) => bad(message),
        Err(_) => bad("Макс не сообщил состояние микрофона вовремя"),
    }
}

pub async fn max_assistant_set(State(app): State<App>, Json(body): Json<Value>) -> Response {
    let Some(script) = crate::hardware::max_assistant_script(&app.data_dir) else {
        return reply(StatusCode::NOT_FOUND, json!({"error": "Переключатель микрофона доступен на Максе"}));
    };
    let target = match body["mode"].as_str() {
        Some("alice") => "alice",
        Some("jarvis") => "jarvis",
        _ => return bad("Выберите Алису или Джарвиса"),
    };
    // Finish the handoff even if the browser leaves the page.
    match tokio::spawn(max_assistant_command(script, target)).await {
        Ok(Ok(value)) => reply(StatusCode::OK, value),
        Ok(Err(message)) => bad(message),
        Err(_) => bad("Не удалось переключить микрофон Макса"),
    }
}

pub async fn no_alice(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let Some(enabled) = v["enabled"].as_bool() else {
        return bad("Нужно enabled: true/false");
    };
    if enabled && let Err(msg) = crate::vqe_ctl::verify_no_alice_ready(&app.data_dir) {
        return bad(msg);
    }
    #[cfg(unix)]
    {
        let script = app.data_dir.join("jarvisd.sh");
        if script.is_file() {
            let arg = if enabled { "on" } else { "off" };
            match tokio::process::Command::new("sh")
                .arg(&script)
                .args(["no-alice", arg])
                .status()
                .await
            {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    return bad(format!("Служба запуска не переключила режим без Алисы ({status})"));
                }
                Err(e) => {
                    return bad(format!("Не удалось запустить jarvisd.sh: {e}"));
                }
            }
            let marker = app.data_dir.join("no-alice");
            if enabled && !marker.exists() {
                return bad("Служба запуска jarvisd.sh не создала флаг no-alice — обновите Джарвиса");
            }
            if !enabled && marker.exists() {
                if let Err(e) = std::fs::remove_file(&marker) {
                    return bad(format!("Не удалось убрать флаг no-alice: {e}"));
                }
            }
        }
    }
    if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
        s.standalone_no_alice = enabled;
        Ok(())
    }) {
        return bad(e.to_string());
    }
    reply(StatusCode::OK, json!({"ok": true, "standalone_no_alice": enabled}))
}

pub async fn reboot() -> Response {
    #[cfg(target_os = "linux")]
    {
        if !std::path::Path::new("/sbin/reboot").exists() {
            return bad("Команда /sbin/reboot не найдена");
        }
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            log::info!("веб-настройки: перезагрузка колонки по запросу из панели");
            let _ = tokio::process::Command::new("/sbin/reboot").status().await;
        });
        return reply(StatusCode::OK, json!({"ok": true, "rebooting": true}));
    }
    #[cfg(not(target_os = "linux"))]
    bad("Перезагрузка доступна только на колонке")
}
