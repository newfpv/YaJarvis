//! Standalone HTTP API для локальных подсистем без Алисы: таймеры/будильники, Bluetooth, Wi-Fi, биометрия, VQE и режим «Без Алисы».

use super::{App, bad, ok, reply};
use crate::timers::{
    DEFAULT_ALARM_FADE_IN_S, DEFAULT_ALARM_VOLUME, DismissMode, Item, Kind, MAX_ALARM_FADE_IN_S,
    MAX_ALARM_VOLUME, MIN_ALARM_VOLUME, item_clock_hm, next_clock_fire, next_repeat_fire,
    next_reminder_repeat, parse_hhmm, parse_repeat_days, reminder_schedule,
};
use axum::{
    Json,
    extract::{FromRequest, Path, Query, Request, State},
    http::StatusCode,
    response::Response,
};
use serde_json::{Value, json};
use std::time::Duration;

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
        "date": jiff::Timestamp::from_second(item.fire_at).ok()
            .map(|t| t.to_zoned(now_z.time_zone().clone()).date().to_string()),
        "duration_s": item.duration_s,
        "label": item.label,
        "repeat_days": item.repeat_days,
        "repeat_seconds": item.reminder_interval.as_ref().map(|r| r.seconds),
        "repeat_until": item.reminder_interval.as_ref().and_then(|r| r.until_at)
            .and_then(|at| item_clock_hm(at, now_z.time_zone()))
            .map(|(h, m)| format!("{h:02}:{m:02}")),
        "enabled": item.enabled,
        "dismiss_mode": item.dismiss_mode,
        "fade_in_s": item.fade_in_s,
        "volume": item.effective_volume(),
        "stream_url": item.stream_url,
        "stream_provider": stream_provider,
        "stream_available": stream_available,
        "time": time,
        "remaining_s": item.remaining(now_u),
        "paused": item.paused_s.is_some(),
        "snooze_at": item.snooze_at,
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

/// Отложенные действия для того же списка «Расписание».
fn delayed_json(now_z: &jiff::Zoned) -> Vec<Value> {
    let now_u = now_z.timestamp().as_second();
    let Some(store) = crate::delayed::get() else { return vec![] };
    store.list().iter().map(|a| {
        let at = jiff::Timestamp::from_second(a.fire_at).ok().map(|t| t.to_zoned(now_z.time_zone().clone()));
        json!({
            "id": a.id, "kind": "action", "label": a.label(), "enabled": true,
            "time": at.as_ref().map(|z| format!("{:02}:{:02}", z.hour(), z.minute())),
            "date": at.map(|z| z.date().to_string()),
            "remaining_s": (a.fire_at - now_u).max(0),
        })
    }).collect()
}

pub async fn stopwatch(State(app): State<App>, Json(action): Json<crate::stopwatch::Action>) -> Response {
    app.timers.stopwatch.apply(action);
    ok()
}

pub async fn timers_list(State(app): State<App>) -> Json<Value> {
    let now_z = app.store.with(|s| s.now());
    let now_u = now_z.timestamp().as_second();
    let ringing = app
        .timers
        .ringing_item()
        .map(|item| timer_item_json(&app, &now_z, &item));
    Json(json!({
        "stopwatch": app.timers.stopwatch.snapshot(),
        "ringing": ringing,
        "items": all_items_json(&app, &now_z),
        "delayed": delayed_json(&now_z),
        "default_sound": default_alarm_sound_json(&app),
        "stream_providers": stream_providers_json(&app),
        "now": now_u,
        "today": now_z.date().to_string(),
        "next_hour": (now_z.clone() + jiff::Span::new().hours(1)).strftime("%Y-%m-%dT%H:%M").to_string(),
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
        let item = match app.timers.try_add_alarm_with_options(
            fire_at,
            label,
            days,
            dismiss_mode,
            fade_in_s,
            enabled,
            stream_url,
            volume,
        ) {
            Ok(item) => item,
            Err(e) => return bad(e),
        };
        return reply(
            StatusCode::OK,
            json!({
                "item": timer_item_json(&app, &now_z, &item),
                "items": all_items_json(&app, &now_z),
            }),
        );
    }

    if kind_str == "reminder" {
        if label.is_empty() { return bad("О чём напомнить?"); }
        let schedule = match reminder_schedule(&now_z, &v) {
            Ok(schedule) => schedule,
            Err(e) => return bad(e),
        };
        let item = match app.timers.try_add_reminder(schedule, label) {
            Ok(item) => item,
            Err(e) => return bad(e),
        };
        return reply(
            StatusCode::OK,
            json!({
                "item": timer_item_json(&app, &now_z, &item),
                "items": all_items_json(&app, &now_z),
            }),
        );
    }

    let secs = crate::timers::duration_arg(&v);
    if !(1..=86400).contains(&secs) {
        return bad("Укажите длительность таймера от 1 секунды до 24 часов");
    }
    let item = match app.timers.try_add(Kind::Timer, now_u + secs, secs, label, vec![]) {
        Ok(item) => item,
        Err(e) => return bad(e),
    };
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

    if let Some(action) = v["action"].as_str() {
        return match app.timers.timer_action(&id,action,now_u) {
            Ok(_) => reply(StatusCode::OK,json!({"items":all_items_json(&app,&now_z)})),
            Err(e) => bad(e),
        };
    }
    if app.timers.get(&id).is_some_and(|i| i.kind == Kind::Timer) {
        return bad("Укажите действие таймера.");
    }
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
        if it.kind == Kind::Reminder {
            if it.label.is_empty() { return Err("О чём напомнить?".into()); }
            if ["time", "date", "in_minutes", "minutes", "seconds", "hours", "repeat_days",
                "repeat_seconds", "repeat_until"].iter().any(|key| !v[*key].is_null()) {
                reminder_schedule(&now_z, &v)?.apply(it);
                it.enabled = new_enabled.unwrap_or(true);
                it.snooze_at = None;
                return Ok(());
            }
            if let Some(enabled) = new_enabled {
                if enabled && it.fire_at <= now_u && shift_mins.is_none() {
                    it.fire_at = next_reminder_repeat(it, &now_z)
                        .ok_or("Укажите новое время напоминания.")?;
                }
                it.enabled = enabled;
            }
            if shift_mins.is_none() { return Ok(()); }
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
            it.snooze_at = None;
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
            if it.reminder_interval.as_ref().and_then(|r| r.until_at).is_some_and(|end| shifted > end) {
                return Err("Новое время позже окончания повторов.".into());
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
    if let Some(store) = crate::delayed::get() {
        match store.remove(std::slice::from_ref(&id)) {
            Ok(gone) if !gone.is_empty() => return ok(),
            Ok(_) => {}
            Err(e) => return bad(e),
        }
    }
    match app.timers.remove(&id) {
        Ok(true) => {
            let _ = crate::sounds::delete_alarm_sound_for(&app.data_dir, Some(&id));
            ok()
        }
        Ok(false) => bad("Запись в расписании не найдена"),
        Err(e) => bad(e),
    }
}

pub async fn timers_snooze(State(app): State<App>) -> Response {
    match app.engine.snooze_alarm() {
        Ok(()) => reply(StatusCode::OK,json!({"ok":true})),
        Err(e) => bad(e),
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

pub async fn bt_get(State(app): State<App>) -> Json<Value> {
    let s = app.store.get();
    let st = tokio::task::spawn_blocking(move || crate::bluetooth::status_for(&s))
        .await
        .unwrap_or_default();
    let mut v = json!(st);
    v["name"] = json!(app.store.with(|s| s.bt_name.clone()));
    Json(v)
}

pub async fn bt_post(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let action = v["action"].as_str().unwrap_or("").to_string();
    let name = v["name"].as_str().map(str::to_string);
    let mac = v["mac"].as_str().and_then(crate::bluetooth::normalize_mac);
    let reply_status = |msg: String| {
        let s = app.store.get();
        let mut st = crate::bluetooth::status_for(&s);
        let mut val = json!(st);
        val["name"] = json!(s.bt_name);
        let _ = &mut st;
        reply(StatusCode::OK, json!({"ok": true, "message": msg, "status": val}))
    };

    match action.as_str() {
        "name" => {
            let Some(clean) = name.as_deref().and_then(crate::bluetooth::clean_name) else {
                return bad("Имя должно быть от 1 до 32 символов");
            };
            if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
                s.bt_name.clone_from(&clean);
                Ok(())
            }) {
                return bad(e.to_string());
            }
            let c2 = clean.clone();
            match tokio::task::spawn_blocking(move || crate::bluetooth::set_alias(&c2)).await {
                Ok(Ok(msg)) => {
                    let s = app.store.get();
                    let st = tokio::task::spawn_blocking(move || crate::bluetooth::status_for(&s)).await.unwrap_or_default();
                    let mut sv = json!(st);
                    sv["name"] = json!(clean);
                    reply(StatusCode::OK, json!({"ok": true, "message": msg, "status": sv}))
                }
                Ok(Err(e)) => bad(e),
                Err(e) => bad(e.to_string()),
            }
        }
        "pair" | "on" | "off" => {
            let act_copy = action.clone();
            let res = tokio::task::spawn_blocking(move || match act_copy.as_str() {
                "pair" | "on" => crate::bluetooth::enable_pairing(name.as_deref()),
                _ => crate::bluetooth::disable(),
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            match res {
                Ok(msg) => {
                    if action != "off" {
                        app.engine.leds.flash_bluetooth();
                    }
                    let s = app.store.get();
                    let st = tokio::task::spawn_blocking(move || crate::bluetooth::status_for(&s)).await.unwrap_or_default();
                    let mut sv = json!(st);
                    sv["name"] = json!(app.store.with(|s| s.bt_name.clone()));
                    reply(StatusCode::OK, json!({"ok": true, "message": msg, "status": sv}))
                }
                Err(e) => bad(e),
            }
        }
        "mode" => {
            let mode = v["mode"].as_str().unwrap_or("").trim().to_string();
            if !matches!(mode.as_str(), "sink" | "source") {
                return bad("Нужно mode: sink или source");
            }
            if mode != "source" {
                app.engine.mic.set_external_override(false);
            }
            if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
                s.bt_mode = mode.clone();
                crate::bluetooth::sync_settings(s);
                Ok(())
            }) {
                return bad(e.to_string());
            }
            let s = app.store.get();
            let q = s.bt_codec_quality.clone();
            let with_mic = s.bt_route_mic;
            let m2 = mode.clone();
            let res = tokio::task::spawn_blocking(move || crate::bluetooth::ensure_bluealsa_mode(&m2, &q, with_mic))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            match res {
                Ok(_) => {
                    let s2 = app.store.get();
                    let st = tokio::task::spawn_blocking(move || crate::bluetooth::status_for(&s2)).await.unwrap_or_default();
                    let mut sv = json!(st);
                    sv["name"] = json!(app.store.with(|s| s.bt_name.clone()));
                    let msg = if mode == "source" {
                        "Включён режим передачи на Bluetooth-устройство"
                    } else {
                        "Включён режим колонки"
                    };
                    reply(StatusCode::OK, json!({"ok": true, "message": msg, "status": sv}))
                }
                Err(e) => bad(e),
            }
        }
        "routes" => {
            let mut need_daemon_reload = false;
            if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
                if let Some(m) = v["mic"].as_bool() && s.bt_route_mic != m {
                    s.bt_route_mic = m;
                    need_daemon_reload = true;
                }
                if let Some(val) = v["voice"].as_bool() { s.bt_route_voice = val; }
                if let Some(val) = v["music"].as_bool() { s.bt_route_music = val; }
                if let Some(val) = v["sounds"].as_bool() { s.bt_route_sounds = val; }
                if let Some(val) = v["auto_connect"].as_bool() { s.bt_auto_connect = val; }
                if let Some(val) = v["sync_volume"].as_bool() { s.bt_sync_volume = val; }
                if let Some(q) = v["codec_quality"].as_str() {
                    let q = q.trim();
                    if matches!(q, "auto" | "xq+" | "xq" | "high" | "medium") && s.bt_codec_quality != q {
                        s.bt_codec_quality = q.to_string();
                        need_daemon_reload = true;
                    }
                }
                crate::bluetooth::sync_settings(s);
                Ok(())
            }) {
                return bad(e.to_string());
            }
            let s = app.store.get();
            if !s.bt_route_mic {
                app.engine.mic.set_external_override(false);
            }
            if s.bt_mode == "source" && need_daemon_reload {
                let q = s.bt_codec_quality.clone();
                let with_mic = s.bt_route_mic;
                let active_mac = crate::bluetooth::normalize_mac(&s.bt_active_mac);
                let need_music = s.bt_route_music || !with_mic;
                if let Err(e) = tokio::task::spawn_blocking(move || {
                    let res = crate::bluetooth::ensure_bluealsa_mode("source", &q, with_mic)?;
                    if let Some(mac) = active_mac {
                        let _ = crate::bluetooth::connect_device(&mac, need_music);
                    }
                    Ok::<_, String>(res)
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
                {
                    return bad(e);
                }
            }
            let s2 = app.store.get();
            let st = tokio::task::spawn_blocking(move || crate::bluetooth::status_for(&s2)).await.unwrap_or_default();
            let mut sv = json!(st);
            sv["name"] = json!(app.store.with(|s| s.bt_name.clone()));
            reply(StatusCode::OK, json!({"ok": true, "message": "Настройки Bluetooth сохранены", "status": sv}))
        }
        "scan" => {
            let saved = app.store.with(|s| s.bt_devices.clone());
            let saved_set: std::collections::HashSet<String> = saved
                .iter()
                .filter_map(|d| crate::bluetooth::normalize_mac(&d.mac))
                .collect();
            let res = tokio::task::spawn_blocking(move || crate::bluetooth::scan_devices(&saved))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            match res {
                Ok(_) => {
                    let s2 = app.store.get();
                    let st = tokio::task::spawn_blocking(move || crate::bluetooth::status_for(&s2)).await.unwrap_or_default();
                    let nearby_count = st
                        .devices
                        .iter()
                        .filter(|d| !d.connected && !d.paired && !saved_set.contains(&d.mac))
                        .count();
                    let msg = if nearby_count > 0 {
                        format!("Найдено устройств: {nearby_count}")
                    } else {
                        "Новых устройств рядом не найдено. Переведите Bluetooth-устройство в режим сопряжения и повторите.".to_string()
                    };
                    let mut sv = json!(st);
                    sv["name"] = json!(app.store.with(|s| s.bt_name.clone()));
                    reply(StatusCode::OK, json!({"ok": true, "message": msg, "nearby_count": nearby_count, "status": sv}))
                }
                Err(e) => bad(e),
            }
        }
        "connect" => {
            let Some(mac) = mac else {
                return bad("Укажите корректный MAC-адрес устройства");
            };
            let label = name.unwrap_or_default().trim().to_string();
            let s0 = app.store.get();
            let (q, with_mic) = (s0.bt_codec_quality.clone(), s0.bt_route_mic);
            let need_music = s0.bt_route_music || !with_mic;
            let m2 = mac.clone();
            let res = tokio::task::spawn_blocking(move || {
                crate::bluetooth::ensure_bluealsa_mode("source", &q, with_mic)?;
                let result = crate::bluetooth::connect_device(&m2, need_music);
                if result.is_err() && s0.bt_mode != "source" {
                    let _ = crate::bluetooth::ensure_bluealsa_mode("sink", &q, with_mic);
                }
                result
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            match res {
                Ok(msg) => {
                    let _ = app.store.update(|s| -> Result<(), std::io::Error> {
                        s.bt_mode = "source".into();
                        s.bt_active_mac = mac.clone();
                        let devs = crate::bluetooth::list_devices(&s.bt_devices);
                        let resolved_name = devs
                            .into_iter()
                            .find(|d| d.mac == mac)
                            .map(|d| d.name)
                            .filter(|n| !n.is_empty() && n != &mac)
                            .unwrap_or_else(|| if label.is_empty() { mac.clone() } else { label });
                        if let Some(existing) = s.bt_devices.iter_mut().find(|d| crate::bluetooth::normalize_mac(&d.mac).as_deref() == Some(mac.as_str())) {
                            if !resolved_name.is_empty() { existing.name = resolved_name; }
                            existing.mac = mac.clone();
                        } else {
                            s.bt_devices.push(crate::settings::BtSavedDevice { mac: mac.clone(), name: resolved_name, auto_connect: true });
                        }
                        crate::bluetooth::sync_settings(s);
                        Ok(())
                    });
                    let s2 = app.store.get();
                    let st = tokio::task::spawn_blocking(move || crate::bluetooth::status_for(&s2)).await.unwrap_or_default();
                    let mut sv = json!(st);
                    sv["name"] = json!(app.store.with(|s| s.bt_name.clone()));
                    reply(StatusCode::OK, json!({"ok": true, "message": msg, "status": sv}))
                }
                Err(e) => bad(e),
            }
        }
        "disconnect" => {
            let Some(mac) = mac else {
                return bad("Укажите MAC-адрес устройства");
            };
            app.engine.mic.set_external_override(false);
            let m2 = mac.clone();
            match tokio::task::spawn_blocking(move || crate::bluetooth::disconnect_device(&m2)).await {
                Ok(Ok(msg)) => {
                    let s2 = app.store.get();
                    let st = tokio::task::spawn_blocking(move || crate::bluetooth::status_for(&s2)).await.unwrap_or_default();
                    let mut sv = json!(st);
                    sv["name"] = json!(app.store.with(|s| s.bt_name.clone()));
                    reply(StatusCode::OK, json!({"ok": true, "message": msg, "status": sv}))
                }
                Ok(Err(e)) => bad(e),
                Err(e) => bad(e.to_string()),
            }
        }
        "forget" => {
            let Some(mac) = mac else {
                return bad("Укажите MAC-адрес устройства");
            };
            app.engine.mic.set_external_override(false);
            let _ = app.store.update(|s| -> Result<(), std::io::Error> {
                s.bt_devices.retain(|d| crate::bluetooth::normalize_mac(&d.mac).as_deref() != Some(mac.as_str()));
                if crate::bluetooth::normalize_mac(&s.bt_active_mac).as_deref() == Some(mac.as_str()) {
                    s.bt_active_mac.clear();
                }
                crate::bluetooth::sync_settings(s);
                Ok(())
            });
            let m2 = mac.clone();
            let _ = tokio::task::spawn_blocking(move || crate::bluetooth::forget_device(&m2)).await;
            reply_status("Устройство удалено".into())
        }
        "device_auto" => {
            let Some(mac) = mac else {
                return bad("Укажите MAC-адрес устройства");
            };
            let on = v["auto_connect"].as_bool().unwrap_or(true);
            let label = v["name"].as_str().unwrap_or("").trim().to_string();
            if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
                if let Some(d) = s.bt_devices.iter_mut().find(|d| crate::bluetooth::normalize_mac(&d.mac).as_deref() == Some(mac.as_str())) {
                    d.auto_connect = on;
                    if (d.name.is_empty() || d.name == d.mac) && !label.is_empty() {
                        d.name = label.clone();
                    }
                } else {
                    s.bt_devices.push(crate::settings::BtSavedDevice {
                        mac: mac.clone(),
                        name: if label.is_empty() { mac.clone() } else { label.clone() },
                        auto_connect: on,
                    });
                }
                crate::bluetooth::sync_settings(s);
                Ok(())
            }) {
                return bad(e.to_string());
            }
            let s2 = app.store.get();
            let st = tokio::task::spawn_blocking(move || crate::bluetooth::status_for(&s2)).await.unwrap_or_default();
            let mut sv = json!(st);
            sv["name"] = json!(app.store.with(|s| s.bt_name.clone()));
            reply(StatusCode::OK, json!({"ok": true, "message": if on { "Автоподключение включено" } else { "Автоподключение выключено" }, "status": sv}))
        }
        _ => bad("Неизвестное действие Bluetooth"),
    }
}

pub async fn wifi_get(State(app): State<App>, req: Request) -> Json<Value> {
    let https = super::tls::is_https(&req);
    let result = tokio::task::spawn_blocking(|| {
        let s = crate::wifi_manager::snapshot()?;
        let (add_supported, policy) = crate::wifi_manager::view_features(&s);
        Ok::<_, String>((s, add_supported, policy))
    }).await;
    let operation = app.wifi_setup.wifi_manager.operation();
    match result {
        Ok(Ok((s, add_supported, policy))) => Json(json!({"status":s.status,"networks":s.networks,"revision":s.revision(),"manager_supported":true,"add_supported":add_supported && https,"add_https_required":add_supported && !https,"policy":policy,"operation":operation})),
        _ => Json(json!({"status":crate::wifi::WifiStatus::default(),"networks":[],"revision":"","manager_supported":false,"add_supported":false,"add_https_required":false,"policy":crate::wifi_manager::PolicyView::unsupported(),"operation":operation})),
    }
}

pub async fn wifi_policy_reconcile(State(app):State<App>,Json(v):Json<crate::wifi_manager::PolicyRequest>)->Response {
    let guard=match app.wifi_setup.reserve_wifi(){Ok(x)=>x,Err(e)=>return reply(StatusCode::CONFLICT,json!({"error":e}))};
    match tokio::task::spawn_blocking(move || {let _guard=guard;crate::wifi_manager::reconcile_policy(&v)}).await {
        Ok(Ok(()))=>ok(),
        Ok(Err(e))=>reply(StatusCode::CONFLICT,json!({"error":e})),
        Err(_)=>bad("Не удалось подтвердить изменение автоподключения"),
    }
}

pub async fn wifi_scan(State(app): State<App>) -> Response {
    let guard=match app.wifi_setup.reserve_wifi(){Ok(x)=>x,Err(e)=>return reply(StatusCode::CONFLICT,json!({"error":e}))};
    match tokio::task::spawn_blocking(move || {let _guard=guard;crate::wifi::scan()}).await {
        Ok(Ok(list)) => reply(StatusCode::OK, json!({"networks": list})),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

#[derive(serde::Deserialize)]
pub struct WifiSelect { id:u32, revision:String }
#[derive(serde::Deserialize)]
pub struct WifiForget { revision:String, confirm:bool }

pub async fn wifi_select(State(app): State<App>, Json(v):Json<WifiSelect>)->Response {
    match app.wifi_setup.select_saved(v.id,v.revision).await {
        Ok(op)=>reply(StatusCode::ACCEPTED,json!({"ok":true,"operation":op})),
        Err(e)=>reply(StatusCode::CONFLICT,json!({"error":e})),
    }
}
pub async fn wifi_confirm(State(app): State<App>,Path(id):Path<u64>)->Response {
    match app.wifi_setup.wifi_manager.decide(id,true){Ok(op)=>reply(StatusCode::OK,json!({"ok":true,"operation":op})),Err(e)=>bad(e)}
}
pub async fn wifi_cancel(State(app): State<App>,Path(id):Path<u64>)->Response {
    match app.wifi_setup.wifi_manager.decide(id,false){Ok(op)=>reply(StatusCode::OK,json!({"ok":true,"operation":op})),Err(e)=>bad(e)}
}

// Only the actual TLS listener can set this request extension. Deny before
// reading or deserializing a password-bearing body; forwarded headers are not TLS.
async fn decode_direct_wifi_request(req: Request) -> Result<crate::wifi_manager::AddRequest, Response> {
    if !super::tls::is_https(&req) {
        return Err(reply(StatusCode::UPGRADE_REQUIRED, json!({"error":"Для добавления Wi-Fi откройте панель по HTTPS или используйте YaJarvis-Setup"})));
    }
    match Json::<crate::wifi_manager::AddRequest>::from_request(req, &()).await {
        Ok(Json(v)) => Ok(v),
        Err(e) => Err(reply(e.status(), json!({"error":"Некорректный запрос добавления Wi-Fi"}))),
    }
}

pub async fn wifi_connect(State(app): State<App>, req: Request) -> Response {
    let v = match decode_direct_wifi_request(req).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    match app.wifi_setup.add_saved(v).await {
        Ok(op) => reply(StatusCode::ACCEPTED, json!({"ok":true,"operation":op})),
        Err(e) => reply(StatusCode::CONFLICT, json!({"error":e})),
    }
}

#[cfg(test)]
mod wifi_transport_tests {
    use super::*;
    use axum::body::Body;

    fn request(tls: Option<bool>, body: &'static str) -> Request {
        let mut req = Request::builder()
            .method("POST")
            .header("content-type", "application/json")
            .header("x-forwarded-proto", "https")
            .header("forwarded", "proto=https")
            .body(Body::from(body)).unwrap();
        if let Some(tls) = tls {
            req.extensions_mut().insert(super::super::tls::IsHttps(tls));
        }
        req
    }

    #[tokio::test]
    async fn direct_wifi_refuses_plain_transport_before_json() {
        for tls in [None, Some(false)] {
            let response = decode_direct_wifi_request(request(tls, "not-json")).await.err().unwrap();
            assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
            let response = decode_direct_wifi_request(request(tls, r#"{"ssid":"fixture","psk":"fixture-secret","revision":"x","security":"wpa-psk"}"#)).await.err().unwrap();
            assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
        }
    }

    #[tokio::test]
    async fn direct_wifi_real_tls_marker_reaches_typed_json_without_hardware() {
        let good = decode_direct_wifi_request(request(Some(true), r#"{"ssid":"fixture","psk":"","revision":"x","security":"open"}"#)).await;
        assert!(good.is_ok());
        let malformed = decode_direct_wifi_request(request(Some(true), "not-json")).await.err().unwrap();
        assert_ne!(malformed.status(), StatusCode::UPGRADE_REQUIRED);
        assert!(malformed.status().is_client_error());
    }
}

pub async fn wifi_delete(State(app):State<App>,Path(id): Path<u32>,Json(v):Json<WifiForget>) -> Response {
    let guard=match app.wifi_setup.reserve_wifi(){Ok(x)=>x,Err(e)=>return reply(StatusCode::CONFLICT,json!({"error":e}))};
    match tokio::task::spawn_blocking(move || {let _guard=guard;crate::wifi_manager::forget(id,&v.revision,v.confirm)}).await {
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
        return reply(StatusCode::OK,json!({"ok":true,"ssid":crate::wifi_ap::AP_SSID,"already_active":true}));
    }
    match app.wifi_setup.start_ap_from_panel(){
        Ok(())=>reply(StatusCode::OK,json!({"ok":true,"ssid":crate::wifi_ap::AP_SSID})),
        Err(e)=>reply(StatusCode::CONFLICT,json!({"error":e})),
    }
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
    let replace = v["replace"].as_str().map(str::to_owned);
    if name.is_empty() {
        return bad("Введите имя");
    }
    if let Err(e) = app.bio.can_enroll(&name, replace.as_deref()) {
        return bad(e);
    }
    let res = tokio::task::spawn_blocking(move || {
        let analysis = app.engine.capture_voice()?;
        app.bio.enroll(&name, &profile_id, analysis, replace.as_deref())
    })
    .await;
    match res {
        Ok(Ok(view)) => reply(StatusCode::OK, json!({"ok": true, "voiceprint": view})),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

/// Кого узнаёт колонка с порогом ассистента. Запись не сохраняется.
pub async fn bio_check(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let threshold = app.store.with(|s| crate::bio::profile_threshold(s, v["profile_id"].as_str().unwrap_or(&s.active)));
    if !app.bio.has_prints() {
        return bad("Сначала запишите образец голоса");
    }
    let res = tokio::task::spawn_blocking(move || {
        let analysis = app.engine.capture_voice()?;
        app.bio.check(&analysis, threshold)
    })
    .await;
    match res {
        Ok(Ok(view)) => reply(StatusCode::OK, json!({"ok": true, "result": view})),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

/// Привязать голос к ассистенту или отвязать его, не записывая новые образцы.
pub async fn bio_set_profile(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(v): Json<Value>,
) -> Response {
    let profile_id = v["profile_id"].as_str().unwrap_or("").trim().to_string();
    if !profile_id.is_empty() && !app.store.with(|s| s.profiles.iter().any(|p| p.id == profile_id)) {
        return bad("Ассистент не найден");
    }
    match app.bio.set_profile(&id, &profile_id) {
        Ok(()) => ok(),
        Err(e) => bad(e),
    }
}

pub async fn bio_rename(State(app): State<App>, Path(id): Path<String>, Json(v): Json<Value>) -> Response {
    let name = v["name"].as_str().unwrap_or("");
    match app.bio.rename(&id, name) {
        Ok(()) => ok(),
        Err(e) => bad(e),
    }
}

pub async fn bio_delete(State(app): State<App>, Path(id): Path<String>) -> Response {
    match app.bio.remove(&id) {
        Ok(()) => ok(),
        Err(e) => bad(e),
    }
}

pub async fn bio_sample_delete(State(app): State<App>, Path((id, sample)): Path<(String, String)>) -> Response {
    match app.bio.remove_sample(&id, &sample) {
        Ok(()) => ok(),
        Err(e) => bad(e),
    }
}

pub async fn room_eq(State(app):State<App>) -> Response {
    match crate::music_meter::measure_room(&app.engine).await {
        Some(eq)=>reply(StatusCode::OK,json!({"eq":eq})),
        None=>bad("Нужно 9 секунд непрерывной музыки и включённый микрофон Midi."),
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

pub async fn no_alice(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let Some(enabled) = v["enabled"].as_bool() else {
        return bad("Нужно enabled: true/false");
    };
    let (restarting, reboot_required) = match set_no_alice(&app, enabled).await {
        Ok(res) => res,
        Err(e) => return bad(e),
    };
    reply(
        StatusCode::OK,
        json!({
            "ok": true,
            "standalone_no_alice": enabled,
            "restarting": restarting,
            "reboot_required": reboot_required,
        }),
    )
}

pub(crate) async fn set_no_alice(app: &App, enabled: bool) -> Result<(bool, bool), String> {
    if enabled && let Err(msg) = crate::vqe_ctl::verify_no_alice_ready(&app.data_dir) {
        return Err(msg);
    }
    app.engine.music.stop_all(&app.plugins).await;
    app.engine.player.stop(true);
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
                    return Err(format!("Служба запуска не переключила режим без Алисы ({status})"));
                }
                Err(e) => {
                    return Err(format!("Не удалось запустить jarvisd.sh: {e}"));
                }
            }
            let marker = app.data_dir.join("no-alice");
            if enabled && !marker.exists() {
                return Err("Служба запуска jarvisd.sh не создала флаг no-alice — обновите Джарвиса".into());
            }
            if !enabled && marker.exists() {
                if let Err(e) = std::fs::remove_file(&marker) {
                    return Err(format!("Не удалось убрать флаг no-alice: {e}"));
                }
            }
        }
    }
    if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
        s.standalone_no_alice = enabled;
        Ok(())
    }) {
        return Err(e.to_string());
    }
    #[cfg(unix)]
    {
        let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        let needs_apply = enabled == crate::alice::voice_daemon_running()
            || (enabled && (!crate::vqe_ctl::is_standalone_vqe() || !mounts.contains("empty-launch.json")));
        if needs_apply {
            if !crate::vqe_ctl::script_supports(&app.data_dir, "apply_mode") {
                log::warn!("no-alice: требуется перезагрузка колонки (jarvisd.sh не поддерживает apply_mode)");
                return Ok((false, true));
            } else if !std::path::Path::new("/system/vendor/quasar/run.sh").is_file() {
                log::warn!("no-alice: требуется перезагрузка колонки (/system/vendor/quasar/run.sh не найден)");
                return Ok((false, true));
            } else {
                if !enabled {
                    crate::home::stop_station2().await;
                }
                // Режим меняется сразу: скрипт в отдельном сеансе перезапускает Алису и Джарвиса.
                let launched = detached_script(&app.data_dir, &["no-alice", "apply"]);
                return Ok((launched, !launched));
            }
        }
    }
    Ok((false, false))
}

/// Запустить jarvisd.sh в отдельном сеансе: он переживает остановку ядра.
#[cfg(unix)]
fn detached_script(data_dir: &std::path::Path, args: &[&str]) -> bool {
    let script = data_dir.join("jarvisd.sh");
    if !script.is_file() {
        return false;
    }
    let mut cmd = std::process::Command::new("start-stop-daemon");
    cmd.args(["-S", "-b", "-x", "/bin/sh", "--"]).arg(&script).args(args);
    match cmd.status() {
        Ok(status) if status.success() => true,
        Ok(status) => {
            log::warn!("jarvisd.sh {}: {status}", args.join(" "));
            false
        }
        Err(e) => {
            log::warn!("jarvisd.sh {}: {e}", args.join(" "));
            false
        }
    }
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
            // Скрипт сам дожмёт перезагрузку, если штатная зависнет на остановке служб.
            let data_dir = std::path::Path::new("/data/opt/jarvisd");
            if !crate::vqe_ctl::script_supports(data_dir, "reboot)")
                || !detached_script(data_dir, &["reboot"])
            {
                let _ = tokio::process::Command::new("/sbin/reboot").status().await;
            }
        });
        return reply(StatusCode::OK, json!({"ok": true, "rebooting": true}));
    }
    #[cfg(not(target_os = "linux"))]
    bad("Перезагрузка доступна только на колонке")
}
