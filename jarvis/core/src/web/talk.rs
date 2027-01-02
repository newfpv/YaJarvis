//! Разговор из панели: «Поговорить», «Стоп», переписка последних реплик.

use super::{App, ok, reply};
use crate::engine::ReplySet;
use axum::{extract::State, http::StatusCode, response::Response};
use serde_json::json;

pub async fn preview(
    State(app): State<App>,
    axum::Json(request): axum::Json<crate::engine::voice_preview::Request>,
) -> Response {
    match app.engine.clone().preview(request).await {
        Ok(cached) => reply(StatusCode::OK, json!({"ok": true, "cached": cached})),
        Err(error) if error == crate::engine::voice_preview::NO_DEMO =>
            reply(StatusCode::OK, json!({"ok": true, "unavailable": true})),
        Err(error) if error == crate::engine::INTERRUPTED =>
            reply(StatusCode::OK, json!({"ok": true, "interrupted": true})),
        Err(error) => super::bad(error),
    }
}

pub async fn preview_status(State(app): State<App>) -> Response {
    reply(StatusCode::OK, app.engine.preview_status())
}

pub async fn preview_cancel(State(app): State<App>) -> Response {
    app.engine.preview_cancel();
    ok()
}

type ProfileQuery = axum::extract::Query<std::collections::HashMap<String, String>>;

fn profile_arg(query: &ProfileQuery) -> &str {
    query.get("profile").map(String::as_str).unwrap_or("")
}

fn reply_set(_query: &ProfileQuery) -> ReplySet {
    ReplySet::Wake
}

fn voice_key(query: &ProfileQuery) -> &str {
    query.get("voice_key").map(String::as_str).unwrap_or("")
}

pub async fn wake_replies(State(app): State<App>, query: ProfileQuery) -> Response {
    reply(StatusCode::OK, app.engine.reply_status_for(profile_arg(&query), reply_set(&query)))
}

pub async fn wake_replies_generate(State(app): State<App>, query: ProfileQuery) -> Response {
    match app.engine.clone().start_reply_generation(profile_arg(&query), reply_set(&query), voice_key(&query)) {
        Ok(status) => reply(StatusCode::OK, status),
        Err(error) => super::bad(error),
    }
}

pub async fn wake_replies_cancel(State(app): State<App>, query: ProfileQuery) -> Response {
    app.engine.cancel_reply_set(profile_arg(&query), reply_set(&query));
    reply(StatusCode::OK, app.engine.reply_status_for(profile_arg(&query), reply_set(&query)))
}

pub async fn wake_replies_clear(State(app): State<App>, query: ProfileQuery) -> Response {
    let removed = match app.engine.clear_reply_cache(profile_arg(&query), reply_set(&query), voice_key(&query)) {
        Ok(n) => n,
        Err(error) => return super::bad(error),
    };
    let mut status = app.engine.reply_status_for(profile_arg(&query), reply_set(&query));
    if let Some(obj) = status.as_object_mut() {
        obj.insert("removed".into(), json!(removed));
    }
    reply(StatusCode::OK, status)
}
pub async fn say(State(app):State<App>,axum::Json(value):axum::Json<serde_json::Value>)->Response {
    let Some(text)=value["text"].as_str().map(str::trim).filter(|t|!t.is_empty() && t.len()<=16000)else{return super::bad("Текст: от 1 до 16000 байт");};
    let text=text.to_string();let speak=value["speak"].as_bool().unwrap_or(true);let engine=app.engine.clone();
    engine.reset_last_profile();
    // `wait` — дождаться настоящего ответа: по нему панель говорит, получилось или нет.
    if value["wait"].as_bool()==Some(true){
        return match engine.text_turn_reply(text,speak,None).await{
            Ok(answer)=>super::reply(StatusCode::OK,json!({"ok":true,"reply":answer})),
            Err(error)=>super::bad(error),
        };
    }
    tokio::spawn(async move{engine.text_turn(text,speak).await;});ok()
}

/// «Поговорить», а с `?mode=chat` — режим общения: в идущем разговоре он просто включается.
pub async fn talk(State(app): State<App>, query: ProfileQuery) -> Response {
    if query.get("mode").map(String::as_str) == Some("chat") {
        return if app.engine.start_chat("кнопка в настройках") { ok() } else { super::bad("Сейчас начать разговор не получается: колонка занята или микрофон выключен") };
    }
    app.engine.trigger("кнопка в настройках", 1.0);
    ok()
}

pub async fn stop(State(app): State<App>) -> Response {
    let e = app.engine.clone();
    let _ = tokio::task::spawn_blocking(move || e.stop("кнопка в настройках")).await;
    ok()
}

/// Без target — громкость колонки: `percent` 0..100 или старое `level` 0..10.
pub async fn volume(State(app): State<App>, body: axum::body::Bytes) -> Response {
    let input: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    let percent = match input.get("percent").and_then(|v| v.as_f64()) {
        Some(p) => p.round() as i64,
        None => match input.get("level").or(input.get("Level")).and_then(|v| v.as_i64()) {
            Some(lvl) => lvl.clamp(0, 10) * 10,
            None => return super::bad("пустой запрос"),
        },
    };
    if let Some(target) = input.get("target") {
        use crate::speakervol::{Channel, ChannelVolume};
        let channel = match target.as_str() {
            Some("music") => Channel::Music,
            Some("voice") => Channel::Voice,
            _ => return super::bad("неизвестный канал громкости"),
        };
        let result = tokio::task::spawn_blocking(move || {
            ChannelVolume::Set(channel, percent).apply_for(&app.store, input["profile"].as_str())
        }).await.unwrap_or_else(|e| Err(std::io::Error::other(e)));
        return match result {
            Ok(level) => reply(StatusCode::OK, json!({"percent": level})),
            Err(e) => super::bad(e.to_string()),
        };
    }
    let button = input["button"] == true;
    match tokio::task::spawn_blocking(move || {
        crate::speakervol::note_user_volume_change();
        let previous = if button { crate::speakervol::speaker_percent() } else { None };
        crate::speakervol::set_volume_percent(percent).map(|pct| (pct, pct - previous.unwrap_or(pct)))
    })
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
    {
        Ok((pct, dir)) => {
            if button {
                app.engine.volume_step_feedback(pct as f64 / 10.0, dir);
            }
            reply(StatusCode::OK, json!({"volume": (pct + 5) / 10, "percent": pct}))
        }
        Err(e) => super::bad(e),
    }
}

#[derive(serde::Deserialize)]
pub struct JournalQuery {
    before: Option<i64>,
}

pub async fn journal(State(app): State<App>, axum::extract::Query(query): axum::extract::Query<JournalQuery>) -> Response {
    let (items, has_more) = app.engine.journal.page(query.before);
    if query.before.is_some() {
        return reply(StatusCode::OK, json!({"items":items, "has_more":has_more}));
    }
    let ((vol, pct), sys) = tokio::join!(
        async { tokio::task::spawn_blocking(super::vol_pair).await.unwrap_or((-1, -1)) },
        app.telemetry.live_system(),
    );
    let e = &app.engine;
    let talking = e.talking();
    let phase = if talking { e.leds.phase().name() } else { "" };
    let (music, profile, voice) = app.store.with(|s| {
        let (id, voice) = s.voice_volume_target(app.store.dialog_profile_id().as_deref());
        (s.music_volume, id.to_owned(), voice)
    });
    reply(
        StatusCode::OK,
        json!({"items": items, "has_more": has_more, "mic": e.mic.online(), "muted": e.mic.is_muted(), "mic_why": e.mic.why(), "talking": talking, "chat": talking && e.chat.on(), "phase": phase,
               "active": app.store.with(|s| s.active.clone()), "last_profile": e.last_profile(),
               "sys": sys, "volume": vol, "volume_pct": pct, "music_volume": music, "voice_volume_set": voice, "voice_volume_profile": profile,
               "theme_revision": app.store.with(|s| s.panel.theme.revision), "eq_bands": app.store.with(|s| s.eq_bands()), "version": crate::version()}),
    )
}

/// «Послушать»: что ушло в облако на этой реплике (WAV), пока запись не вытеснена новыми разговорами.
pub async fn heard(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<i64>) -> Response {
    let clip = app.engine.journal.get(id).and_then(|turn| turn.heard_clip);
    match clip.and_then(|clip| crate::heard::store().wav(clip)) {
        Some(wav) => Response::builder()
            .header(axum::http::header::CONTENT_TYPE, "audio/wav")
            .header(axum::http::header::CACHE_CONTROL, "no-store")
            .body(axum::body::Body::from(wav))
            .unwrap(),
        None => reply(StatusCode::NOT_FOUND, json!({"error": "Записи уже нет: колонка хранит звук только последних разговоров"})),
    }
}
