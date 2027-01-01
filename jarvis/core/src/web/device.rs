use super::{App,bad,ok,reply};
use axum::{extract::State,body::Bytes,http::StatusCode,response::Response,Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{path::Path,time::Duration};
use crate::led::Mode;
use crate::wake_profiles::{TUNED_MODEL, TUNED_PREV};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Preview {
    #[serde(alias = "Mode")]
    mode: String,
    #[serde(alias = "Color")]
    color: String,
    #[serde(alias = "Brightness")]
    brightness: i64,
    #[serde(alias = "Seconds")]
    seconds: f64,
    #[serde(alias = "Style")]
    style: String,
    animation: Option<crate::led_midi::Animation>,
    frames: Option<Vec<Vec<u8>>>,
    repeat: bool,
    smooth: bool,
}

pub async fn battery() -> Response {
    let (present, battery_percent, charger_connected) = tokio::task::spawn_blocking(|| {
        // USB presence is independent of charge level and serial response time.
        #[cfg(target_os = "linux")]
        let attached = crate::hardware::has_battery() && crate::cradle::riesling();
        #[cfg(not(target_os = "linux"))]
        let attached = false;
        let (level, plugged) = crate::hardware::request_battery();
        (attached || level.is_some(), level, plugged)
    }).await.unwrap_or_default();
    reply(StatusCode::OK, json!({
        "present": present, "battery_percent": battery_percent, "charger_connected": charger_connected
    }))
}

pub async fn leds(State(app):State<App>,Json(input):Json<Preview>)->Response{
    if !app.engine.leds.available(){return bad("у этой колонки нет подсветки, которой может управлять Джарвис");}
    if input.mode == "eyes" {
        let settings = app.store.led_for();
        if app.engine.leds.has_mini2_display() {
            // Мини 2: дисплея нет, глазки показываем на часах.
            return if app.engine.leds.preview_mini2_eyes(&settings.eye_style, Duration::from_secs(3)) {
                ok()
            } else {
                bad("Сейчас глазки на часах показать нельзя: выключена подсветка или микрофон, либо звенит будильник")
            };
        }
        let clip = crate::led::eye_preview(&settings.eye_style, settings.brightness.clamp(35, 100) as f64 / 100.0);
        let duration = clip.duration();
        return if app.engine.leds.show_display(Some(clip), duration) {
            ok()
        } else {
            bad("Не удалось вывести глаза на дисплей Миди")
        };
    }
    if matches!(input.mode.as_str(), "display" | "display_off") {
        let seconds = if input.seconds.is_finite() && input.seconds > 0.0 {
            input.seconds.clamp(1.0, 30.0)
        } else {
            30.0
        };
        let duration = Duration::from_secs_f64(seconds);
        let (clip, duration) = if input.mode == "display_off" {
            (None, Duration::ZERO)
        } else if let Some(frames) = input.frames {
            let Some(clip) = crate::led_midi::Clip::from_frames(frames) else {
                return bad("Нужно от 1 до 900 кадров по 45 сегментов с яркостью 0–100%");
            };
            let playback = if input.repeat { duration } else { clip.duration() };
            let clip = if input.smooth { clip.interpolate(input.repeat) } else { clip };
            (Some(clip), playback)
        } else if let Some(animation) = input.animation.filter(|p| p.valid()) {
            (Some(animation.clip(duration)), duration)
        } else {
            return bad("Добавьте кадры для дисплея");
        };
        return if app.engine.leds.show_display(clip, duration) {
            ok()
        } else {
            bad("Дисплей недоступен или драйвер не принял кадр")
        };
    }
    let mode=match input.mode.as_str(){"off"=>{app.engine.leds.set(Mode::Off);return ok();},"listening"=>Mode::Listening,"thinking"=>Mode::Thinking,"speaking"=>Mode::Speaking,"alarm"=>Mode::Alarm,"error"=>Mode::Error,"bluetooth"=>Mode::Bluetooth,_=>return bad("неизвестный режим")};
    let palette=app.store.with(|s|s.led_for());
    let style=match input.style.trim(){""=>None,v if crate::settings::LED_STYLES.contains(&v)=>Some(v),_=>return bad("неизвестный стиль подсветки")};
    let color=if input.color.len()==7 && input.color.starts_with('#') && input.color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit){input.color}else{match mode{Mode::Listening=>palette.listening,Mode::Thinking=>palette.thinking,Mode::Alarm=>"#ff4000".into(),Mode::Error=>"#ef4444".into(),Mode::Bluetooth=>"#2563eb".into(),_=>palette.speaking}};
    let brightness=if input.brightness>0{input.brightness.min(100)}else{palette.brightness};
    let seconds=if input.seconds.is_finite() && input.seconds>0.0{input.seconds.clamp(0.1,30.0)}else{3.0};
    app.engine.leds.show_with_style(mode,&color,brightness,style,Duration::from_secs_f64(seconds));ok()
}
fn validate(bytes:&[u8])->Result<(),String>{jarvis_dsp::kws::Kws::load(bytes,Box::new(||5)).map(|_|()).map_err(|e|format!("Это не модель слова: {e}"))}
fn replace(data:&Path,new:Option<&[u8]>)->Result<(),String>{
    let path=data.join(TUNED_MODEL);let previous=data.join(TUNED_PREV);
    let current=std::fs::read(&path).ok().filter(|bytes|validate(bytes).is_ok());
    let bytes=match new{Some(bytes)=>bytes.to_vec(),None=>std::fs::read(&previous).map_err(|_|"Прежней модели нет")?};validate(&bytes)?;
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e|e.to_string())?;
    crate::settings::write_atomic(&previous,current.as_deref().unwrap_or(crate::wake_profiles::BUILTIN_JARVIS),0o644).map_err(|e|e.to_string())?;
    crate::settings::write_atomic(&path,&bytes,0o644).map_err(|e|e.to_string())?;Ok(())
}
async fn apply(app:App,new:Option<Bytes>)->Response{
    let _lock=app.wake_update.lock().await;let path=app.data_dir.clone();
    if !app.plugins.wake_training(){return bad(super::wake_profiles::DISABLED);}
    match tokio::task::spawn_blocking(move||replace(&path,new.as_deref())).await{
        Ok(Ok(()))=>{app.engine.listener.request_reload();log::info!("слово активации: модель обновлена без перезапуска ядра");reply(StatusCode::OK,json!({"ok":true,"reloaded":true}))},
        Ok(Err(error))=>bad(error),Err(_)=>bad("Не удалось обновить модель"),
    }
}
pub async fn model(State(app):State<App>,body:Bytes)->Response{if body.is_empty(){return bad("Пустой файл");}apply(app,Some(body)).await}
pub async fn restore(State(app):State<App>)->Response{apply(app,None).await}

#[cfg(test)]mod tests{
    use super::*;
    #[test]fn valid_model_can_be_installed_and_restored(){
        let original=include_bytes!("../../../../models/wake.bin");let mut next=original.to_vec();let end=next.len();let weight=f32::from_le_bytes(next[end-4..].try_into().unwrap());next[end-4..].copy_from_slice(&(weight+0.125).to_le_bytes());
        let dir=std::env::temp_dir().join(format!("jarvis-wake-{}",crate::settings::rand_hex(8)));std::fs::create_dir_all(&dir).unwrap();std::fs::write(dir.join("wake.bin"),original).unwrap();
        replace(&dir,Some(&next)).unwrap();assert_eq!(std::fs::read(dir.join(TUNED_MODEL)).unwrap(),next);assert_eq!(std::fs::read(dir.join(TUNED_PREV)).unwrap(),original);replace(&dir,None).unwrap();assert_eq!(std::fs::read(dir.join(TUNED_MODEL)).unwrap(),original);assert_eq!(std::fs::read(dir.join(TUNED_PREV)).unwrap(),next);assert_eq!(std::fs::read(dir.join("wake.bin")).unwrap(),original);std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]fn invalid_model_never_replaces_active_or_previous_model(){
        let dir=std::env::temp_dir().join(format!("jarvis-wake-{}",crate::settings::rand_hex(8)));std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(dir.join(TUNED_MODEL).parent().unwrap()).unwrap();std::fs::write(dir.join(TUNED_MODEL),b"current").unwrap();std::fs::write(dir.join(TUNED_PREV),b"previous").unwrap();
        assert!(replace(&dir,Some(b"invalid")).is_err());assert!(replace(&dir,None).is_err());
        assert_eq!(std::fs::read(dir.join(TUNED_MODEL)).unwrap(),b"current");assert_eq!(std::fs::read(dir.join(TUNED_PREV)).unwrap(),b"previous");std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Анимации дисплея Миди под события: список, чтение, сохранение, удаление и проба.
pub async fn display_events(State(app): State<App>) -> Response {
    let dir = crate::led_midi::events_dir(&app.data_dir);
    let events: Vec<_> = crate::led_midi::EVENTS.iter().map(|(id, label)| {
        let saved = std::fs::read(dir.join(format!("{id}.json"))).ok()
            .and_then(|raw| serde_json::from_slice::<crate::led_midi::SavedClip>(&raw).ok());
        json!({
            "id": id,
            "label": label,
            "saved": saved.is_some(),
            "frames": saved.as_ref().map_or(0, |c| c.frames.len()),
            "repeat": saved.as_ref().is_some_and(|c| c.repeat),
        })
    }).collect();
    reply(StatusCode::OK, json!({"available": app.engine.leds.display_available(), "events": events}))
}

pub async fn display_event_get(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    if !crate::led_midi::event_known(&id) {
        return bad("Неизвестное событие");
    }
    let path = crate::led_midi::events_dir(&app.data_dir).join(format!("{id}.json"));
    match std::fs::read(&path).ok().and_then(|raw| serde_json::from_slice::<crate::led_midi::SavedClip>(&raw).ok()) {
        Some(clip) => reply(StatusCode::OK, json!({"fps": crate::led_midi::FPS, "frames": clip.frames, "repeat": clip.repeat, "smooth": clip.smooth})),
        None => reply(StatusCode::NOT_FOUND, json!({"error": "Для этого события анимации нет"})),
    }
}

pub async fn display_event_put(
    State(app): State<App>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(clip): Json<crate::led_midi::SavedClip>,
) -> Response {
    if !crate::led_midi::event_known(&id) {
        return bad("Неизвестное событие");
    }
    if clip.compile().is_none() {
        return bad("Нужно от 1 до 900 кадров по 45 сегментов с яркостью 0–100%");
    }
    let dir = crate::led_midi::events_dir(&app.data_dir);
    let body = match serde_json::to_vec(&clip) {
        Ok(body) => body,
        Err(error) => return bad(error.to_string()),
    };
    let tmp = dir.join(format!(".{id}.json.tmp"));
    let saved = std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::write(&tmp, &body))
        .and_then(|_| std::fs::rename(&tmp, dir.join(format!("{id}.json"))));
    if let Err(error) = saved {
        let _ = std::fs::remove_file(&tmp);
        return bad(format!("Не удалось сохранить анимацию: {error}"));
    }
    app.engine.leds.set_display_events(crate::led_midi::load_events(&dir));
    ok()
}

pub async fn display_event_delete(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    if !crate::led_midi::event_known(&id) {
        return bad("Неизвестное событие");
    }
    let dir = crate::led_midi::events_dir(&app.data_dir);
    match std::fs::remove_file(dir.join(format!("{id}.json"))) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return bad(format!("Не удалось удалить анимацию: {error}")),
    }
    app.engine.leds.set_display_events(crate::led_midi::load_events(&dir));
    ok()
}

#[derive(Deserialize)]
pub struct MoodPreview {
    mood: String,
    #[serde(default)]
    seconds: Option<f64>,
}

/// Примерка настроения из панели: то же, что делает инструмент модели.
pub async fn leds_mood(State(app): State<App>, Json(input): Json<MoodPreview>) -> Response {
    let Some(mood) = crate::led_face::Mood::parse(&input.mood) else {
        return bad("Неизвестное настроение");
    };
    let seconds = input.seconds.filter(|s| s.is_finite()).unwrap_or(5.0).clamp(1.0, 15.0);
    if app.engine.leds.mood(mood, Duration::from_secs_f64(seconds)) {
        ok()
    } else {
        bad("Подсветка выключена или на этой колонке нечем показать настроение")
    }
}

fn lamp_state(app: &App) -> Value {
    serde_json::json!({
        "available": !app.engine.leds.lamps().is_empty(),
        "lamps": app.engine.leds.lamps().iter().map(|l| l.id()).collect::<Vec<_>>(),
        "lamp": app.engine.leds.lamp().map(|l| l.id()),
        "light_sensor": app.engine.leds.has_light_sensor(),
        "alice_owns_clock": crate::alice::alice_owns_clock(),
        "ambient": app.engine.leds.ambient_reading().map(|(lux, percent)| serde_json::json!({"lux":lux, "percent":percent})),
    })
}

/// Ночник, лава-лампа и свеча: что горит сейчас.
pub async fn leds_lamp_get(State(app): State<App>) -> Response {
    reply(StatusCode::OK, lamp_state(&app))
}

/// Включить ночник, лава-лампу или свечу (`{"lamp":"night"|"lava"|"candle"|"off"}`).
pub async fn leds_lamp(State(app): State<App>, Json(input): Json<Value>) -> Response {
    let raw = input["lamp"].as_str().unwrap_or("").trim();
    let lamp = match raw {
        "off" | "" => None,
        other => match crate::led_scene::Lamp::parse(other) {
            Some(lamp) => Some(lamp),
            None => return bad("Неизвестная лампа"),
        },
    };
    if !app.engine.leds.set_lamp(lamp) {
        return bad("На этой колонке такой лампы нет");
    }
    reply(StatusCode::OK, lamp_state(&app))
}

pub async fn display_event_play(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    if !crate::led_midi::event_known(&id) {
        return bad("Неизвестное событие");
    }
    if app.engine.leds.fire(&id) {
        ok()
    } else {
        bad("Анимации нет, подсветка выключена или дисплей занят превью")
    }
}
