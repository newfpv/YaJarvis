//! Двусторонний мост Home Assistant → YaJarvis (/api/ha/*).
//! Защищён Bearer-токеном (`ha_bridge_token`) или сессионной cookie панели; всегда подчиняется `lan_only`.

use super::{App, bad, reply};
use crate::{led::Mode, sounds::Sound, timers::Kind};
use axum::{Json, extract::State, http::StatusCode, response::Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

/// Границы ползунка «Громкость голоса» в панели.
const VOICE_MIN: i64 = 10;
const VOICE_MAX: i64 = 100;

/// Где хранится громкость голоса, которую сейчас слышно: у активного ассистента своя
/// (если задана) или общая. Возвращает индекс профиля (None — общая) и значение без ночного режима.
fn voice_volume_target(s: &crate::settings::Settings) -> (Option<usize>, i64) {
    let idx = s
        .profiles
        .iter()
        .position(|p| p.id == s.active)
        .or(if s.profiles.is_empty() { None } else { Some(0) });
    match idx {
        Some(i) if s.profiles[i].volume > 0 => (Some(i), s.profiles[i].volume),
        _ => (None, s.volume),
    }
}

pub async fn status(State(app): State<App>) -> Json<Value> {
    let (vol, music, sys) = tokio::join!(
        async { tokio::task::spawn_blocking(super::vol).await.unwrap_or(-1) },
        app.engine.music.snapshot(&app.plugins),
        app.telemetry.live_system(),
    );
    let s = app.store.get();
    let tz = app.store.timezone();
    let active_prof = s.active_profile();
    let model = crate::hardware::station_model();
    let e = &app.engine;
    let talking = e.talking();
    let phase = if talking { e.leds.phase().name() } else { "idle" };
    let last_turn = e.journal.items(1).into_iter().next();
    let profiles: Vec<Value> = s
        .profiles
        .iter()
        .map(|p| json!({"id": p.id, "name": p.name}))
        .collect();
    Json(json!({
        "ok": true,
        "version": crate::version(),
        "model": model.name,
        "model_id": model.id,
        "speaker_room": s.speaker_room,
        "talking": talking,
        "phase": phase,
        "mic_online": e.mic.online(),
        "muted": e.mic.is_muted(),
        "volume": vol,
        "voice_volume": s.voice_volume_in(&tz),
        "voice_volume_set": voice_volume_target(&s).1,
        "night_mode": s.is_night_in(&tz),
        "wake_enabled": s.wake_enabled,
        "active_profile": active_prof.id,
        "active_profile_name": active_prof.name,
        "profiles": profiles,
        "music": {
            "playing": music["playing"].as_bool().unwrap_or(false),
            "paused": music["paused"].as_bool().unwrap_or(false),
            "title": music["cur"]["title"].as_str().unwrap_or(""),
            "author": music["cur"]["author"].as_str().unwrap_or(""),
            "source": music["source"].as_str().unwrap_or(""),
        },
        "timers_count": app.timers.list().into_iter().filter(|i| i.enabled).count(),
        "timers_ringing": app.timers.is_ringing(),
        "uptime_s": app.started.elapsed().as_secs(),
        "sys": sys,
        "last_user_text": last_turn.as_ref().map(|t| t.text.as_str()).unwrap_or(""),
        "last_jarvis_answer": last_turn.as_ref().map(|t| t.answer.as_str()).unwrap_or(""),
    }))
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct AnnounceReq {
    pub text: String,
    pub chime: bool,
    pub sound: String,
    pub volume: Option<i64>,
    pub led_color: String,
    pub led_seconds: Option<f64>,
    pub respect_night: Option<bool>,
    pub rewrite_as_jarvis: bool,
    pub force: bool,
    pub wait: bool,
}

fn sound_from_name(name: &str) -> Option<Sound> {
    match name.trim() {
        "" => None,
        "turn_on" => Some(Sound::TurnOn),
        "turn_off" => Some(Sound::TurnOff),
        "error" => Some(Sound::Error),
        "volume" => Some(Sound::Volume),
        "timer" => Some(Sound::Timer),
        _ => None,
    }
}

fn valid_hex_color(s: &str) -> Option<String> {
    let t = s.trim();
    if t.len() == 7 && t.starts_with('#') && t.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit) {
        Some(t.to_string())
    } else {
        None
    }
}

pub async fn announce(State(app): State<App>, Json(req): Json<AnnounceReq>) -> Response {
    let text = req.text.trim().to_string();
    if text.is_empty() || text.len() > 4000 {
        return bad("Текст объявления: от 1 до 4000 байт");
    }
    if req.respect_night.unwrap_or(true) && app.store.is_night() {
        return reply(
            StatusCode::OK,
            json!({"ok": true, "skipped": "night_mode"}),
        );
    }
    if app.engine.talking() && !req.force {
        return reply(
            StatusCode::OK,
            json!({"ok": false, "busy": true, "error": "Колонка сейчас разговаривает"}),
        );
    }

    let slot = match app.ha_announce_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return reply(
                StatusCode::TOO_MANY_REQUESTS,
                json!({"ok": false, "busy": true, "error": "Очередь объявлений заполнена"}),
            );
        }
    };

    let final_text = if req.rewrite_as_jarvis {
        let prompt = format!(
            "Коротко, в 1-2 фразах, в своём стиле озвучь хозяину уведомление от умного дома: {text}"
        );
        app.engine
            .clone()
            .text_turn_reply(prompt, false, None)
            .await
            .unwrap_or_else(|_| text.clone())
    } else {
        text.clone()
    };

    let chime_kind = sound_from_name(&req.sound).or_else(|| req.chime.then_some(Sound::TurnOn));
    let led_color = valid_hex_color(&req.led_color);
    let led_dur = Duration::from_secs_f64(req.led_seconds.unwrap_or(3.0).clamp(0.2, 30.0))
        .max(Duration::from_secs(25));
    let target_vol = req.volume.map(|v| v.clamp(1, 10));
    let force = req.force;

    struct RestoreLed<'a>(&'a super::Web);
    impl Drop for RestoreLed<'_> {
        fn drop(&mut self) {
            self.0.engine.leds.configure(&self.0.store.led_for());
        }
    }
    struct RestoreVol(Option<i64>);
    impl Drop for RestoreVol {
        fn drop(&mut self) {
            if let Some(old) = self.0.take() {
                let _ = crate::speakervol::set_alice_volume(old);
            }
        }
    }
    enum AnnounceOutcome {
        Spoken,
        Busy,
    }

    let app_run = app.clone();
    let spoken = final_text.clone();
    let raw_for_journal = text.clone();
    let task = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let _announce_guard = app_run.ha_announce_lock.blocking_lock();
        let engine = &app_run.engine;
        if engine.talking() && !force {
            return Ok(AnnounceOutcome::Busy);
        }
        let _led_guard = if let Some(color) = led_color
            && engine.leds.available()
        {
            let bright = app_run.store.led_for().brightness;
            engine.leds.show(Mode::Speaking, &color, bright, led_dur);
            Some(RestoreLed(&app_run))
        } else {
            None
        };
        let _vol_guard = if let Some(v) = target_vol {
            let old = crate::speakervol::speaker_volume();
            let _ = crate::speakervol::set_alice_volume(v);
            Some(RestoreVol(old))
        } else {
            None
        };
        if let Some(kind) = chime_kind {
            engine.play_sound(kind);
        }
        let say_res = engine.say_aloud(&spoken, Duration::from_secs(25));
        engine.journal.note("Home Assistant", &raw_for_journal, &spoken);
        say_res.map(|()| AnnounceOutcome::Spoken)
    });

    if req.wait {
        match task.await {
            Ok(Ok(AnnounceOutcome::Spoken)) => {
                reply(StatusCode::OK, json!({"ok": true, "spoken_text": final_text}))
            }
            Ok(Ok(AnnounceOutcome::Busy)) => reply(
                StatusCode::OK,
                json!({"ok": false, "busy": true, "error": "Колонка сейчас разговаривает"}),
            ),
            Ok(Err(e)) => bad(e),
            Err(e) => bad(e.to_string()),
        }
    } else {
        drop(task);
        reply(
            StatusCode::OK,
            json!({"ok": true, "queued": true, "spoken_text": final_text}),
        )
    }
}

pub async fn ask(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let Some(text) = v["text"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty() && t.len() <= 16000)
    else {
        return bad("Текст: от 1 до 16000 байт");
    };
    let speak = v["speak"].as_bool().unwrap_or(false);
    match app
        .engine
        .clone()
        .text_turn_reply(text.to_string(), speak, None)
        .await
    {
        Ok(answer) => reply(StatusCode::OK, json!({"ok": true, "answer": answer})),
        Err(e) => bad(e),
    }
}

pub async fn action(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let act = v["action"].as_str().unwrap_or("").trim();
    match act {
        "volume" => {
            let level = v["level"].as_i64();
            let delta = v["delta"].as_i64();
            if level.is_none() && delta.is_none() {
                return bad("Укажите level от 0 до 10 или delta (например, 1 или -1)");
            }
            let leds = app.engine.leds.clone();
            match tokio::task::spawn_blocking(move || {
                let lvl = match level {
                    Some(l) => l,
                    None => {
                        let cur = crate::speakervol::speaker_volume()
                            .ok_or_else(|| "Не удалось узнать текущую громкость колонки".to_string())?;
                        cur + delta.unwrap_or(0)
                    }
                }
                .clamp(0, 10);
                crate::speakervol::set_alice_volume(lvl)?;
                leds.flash_volume(lvl);
                Ok::<i64, String>(lvl)
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
            {
                Ok(lvl) => reply(StatusCode::OK, json!({"ok": true, "volume": lvl})),
                Err(e) => bad(e),
            }
        }
        "voice_volume" => {
            let level = v["level"].as_i64();
            let delta = v["delta"].as_i64();
            if level.is_none() && delta.is_none() {
                return bad("Укажите level от 10 до 100 или delta (например, 10 или -10)");
            }
            let mut set = 0;
            if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
                let (idx, cur) = voice_volume_target(s);
                set = level.unwrap_or(cur + delta.unwrap_or(0)).clamp(VOICE_MIN, VOICE_MAX);
                match idx {
                    Some(i) => s.profiles[i].volume = set,
                    None => s.volume = set,
                }
                Ok(())
            }) {
                return bad(e.to_string());
            }
            reply(
                StatusCode::OK,
                json!({"ok": true, "voice_volume_set": set, "voice_volume": app.store.voice_volume()}),
            )
        }
        "mute" => {
            let Some(muted) = v["muted"].as_bool() else {
                return bad("Укажите muted: true/false");
            };
            let e = app.engine.clone();
            match tokio::task::spawn_blocking(move || {
                e.mic.set_muted(muted);
                e.leds.set_muted(muted);
                let _ = crate::speakervol::set_mute(muted);
            })
            .await
            {
                Ok(()) => reply(StatusCode::OK, json!({"ok": true, "muted": muted})),
                Err(e) => bad(e.to_string()),
            }
        }
        "talk" => {
            app.engine.trigger("Home Assistant", 1.0);
            reply(StatusCode::OK, json!({"ok": true, "action": "talk"}))
        }
        "stop" => {
            let e = app.engine.clone();
            let _ = tokio::task::spawn_blocking(move || e.stop("Home Assistant")).await;
            reply(StatusCode::OK, json!({"ok": true, "action": "stop"}))
        }
        "profile" => {
            let prof = v["profile"].as_str().unwrap_or("").trim();
            if prof.is_empty() {
                return bad("Укажите profile (id или название)");
            }
            match app.engine.tools.switch_profile(prof) {
                Ok(msg) => reply(StatusCode::OK, json!({"ok": true, "message": msg})),
                Err(e) => bad(e),
            }
        }
        "led" => {
            if !app.engine.leds.available() {
                return bad("У этой колонки нет управляемой подсветки");
            }
            let mode_str = v["mode"].as_str().unwrap_or("thinking");
            if mode_str == "off" {
                app.engine.leds.set(Mode::Off);
                return reply(StatusCode::OK, json!({"ok": true, "mode": "off"}));
            }
            let mode = match mode_str {
                "listening" => Mode::Listening,
                "thinking" => Mode::Thinking,
                "speaking" => Mode::Speaking,
                "alarm" => Mode::Alarm,
                "error" => Mode::Error,
                "bluetooth" => Mode::Bluetooth,
                _ => return bad("Неизвестный режим подсветки"),
            };
            let palette = app.store.led_for();
            let style = v["style"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(st) = style
                && !crate::settings::LED_STYLES.contains(&st)
            {
                return bad("Неизвестный стиль подсветки");
            }
            let color = valid_hex_color(v["color"].as_str().unwrap_or(""))
                .unwrap_or_else(|| palette.thinking.clone());
            let brightness = v["brightness"]
                .as_i64()
                .filter(|b| *b > 0)
                .map(|b| b.min(100))
                .unwrap_or(palette.brightness);
            let secs = v["seconds"]
                .as_f64()
                .filter(|s| s.is_finite() && *s > 0.0)
                .unwrap_or(3.0)
                .clamp(0.1, 30.0);
            app.engine
                .leds
                .show_with_style(mode, &color, brightness, style, Duration::from_secs_f64(secs));
            reply(StatusCode::OK, json!({"ok": true, "mode": mode_str, "color": color}))
        }
        "sound" => {
            let kind = match sound_from_name(v["kind"].as_str().unwrap_or("turn_on")) {
                Some(k) => k,
                None => return bad("Неизвестный звук (turn_on, turn_off, error, volume, timer)"),
            };
            let e = app.engine.clone();
            let _ = tokio::task::spawn_blocking(move || e.play_sound(kind)).await;
            reply(StatusCode::OK, json!({"ok": true}))
        }
        "music" => {
            let op = v["op"].as_str().unwrap_or("").trim();
            let query = v["query"].as_str().unwrap_or("").trim();
            let source = v["source"].as_str().map(str::trim).filter(|s| !s.is_empty());
            let (music_op, args) = match op {
                "play" | "enqueue" | "queue" => {
                    if query.is_empty() {
                        return bad("Укажите query для воспроизведения");
                    }
                    (if op == "play" { "play" } else { "enqueue" }, json!({"query": query}))
                }
                "pause" | "resume" | "next" | "prev" | "stop" => (op, Value::Null),
                _ => return bad("Неизвестная операция music"),
            };
            match app
                .engine
                .music
                .transport_with_source(&app.plugins, source, music_op, args)
                .await
            {
                Ok(_) => reply(
                    StatusCode::OK,
                    json!({"ok": true, "music": app.engine.music.snapshot(&app.plugins).await}),
                ),
                Err(e) => bad(e),
            }
        }
        "timer" => {
            let op = v["op"].as_str().unwrap_or("list").trim();
            match op {
                "dismiss" => {
                    let dismissed = app.engine.dismiss_timer("Home Assistant");
                    reply(StatusCode::OK, json!({"ok": true, "dismissed": dismissed}))
                }
                "delete" => {
                    let id = v["id"].as_str().unwrap_or("").trim();
                    if id.is_empty() {
                        return bad("Укажите id таймера");
                    }
                    reply(StatusCode::OK, json!({"ok": true, "removed": app.timers.remove(id)}))
                }
                "add" => {
                    let now_u = app.store.with(|s| s.now().timestamp().as_second());
                    let secs = v["seconds"].as_i64().unwrap_or(0)
                        + v["minutes"].as_i64().unwrap_or(0) * 60
                        + v["hours"].as_i64().unwrap_or(0) * 3600;
                    if !(1..=86400).contains(&secs) {
                        return bad("Укажите длительность таймера от 1 секунды до 24 часов");
                    }
                    let label = v["label"].as_str().unwrap_or("").trim().to_string();
                    let item = app.timers.add(Kind::Timer, now_u + secs, secs, label, vec![]);
                    reply(StatusCode::OK, json!({"ok": true, "item": item}))
                }
                _ => reply(StatusCode::OK, json!({"ok": true, "items": app.timers.list()})),
            }
        }
        "night" => {
            let Some(enabled) = v["enabled"].as_bool() else {
                return bad("Укажите enabled: true/false");
            };
            if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
                s.night.enabled = enabled;
                Ok(())
            }) {
                return bad(e.to_string());
            }
            app.engine.leds.configure(&app.store.led_for());
            reply(StatusCode::OK, json!({"ok": true, "night_mode": enabled}))
        }
        "wake" => {
            let Some(enabled) = v["enabled"].as_bool() else {
                return bad("Укажите enabled: true/false");
            };
            if let Err(e) = app.store.update(|s| -> Result<(), std::io::Error> {
                s.wake_enabled = enabled;
                Ok(())
            }) {
                return bad(e.to_string());
            }
            reply(StatusCode::OK, json!({"ok": true, "wake_enabled": enabled}))
        }
        _ => bad("Неизвестное действие моста Home Assistant"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use crate::{
        audio::{Mic, Player, RawMicBuf},
        bio::BioStore,
        engine::Engine,
        journal::Journal,
        led::Leds,
        music::Music,
        plugins::{Hooks, Host},
        settings::{Store, default_led, rand_hex},
        timers::Timers,
        tools::Tools,
        vpn::Proxy,
        wake::Listener,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn test_app() -> (App, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-ha-bridge-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        store
            .update(|s| -> std::io::Result<()> {
                s.ha_bridge_token = "bridge-secret-token-1234".into();
                s.night.enabled = true;
                s.night.from = "00:00".into();
                s.night.to = "23:59".into();
                Ok(())
            })
            .unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        let proxy = Proxy::new(store.clone());
        let mic = Mic::new(dir.join("mic.sock"), Box::new(|| 0));
        let player = Player::new(std::path::Path::new(""), Box::new(|| 40), Box::new(|| 1.0));
        let leds = Leds::new(Box::new(default_led));
        let journal = Arc::new(Journal::default());
        let tools = Arc::new(Tools::new(host.clone(), store.clone()));
        let (listener, _) = Listener::new(&dir, &store, false);
        let music = Arc::new(Music::default());
        let timers = Timers::open(dir.join("timers.json"));
        let bio = Arc::new(BioStore::open(&dir));
        let raw_mic = RawMicBuf::new(16000 * 3);
        let engine = Engine::new(
            tokio::runtime::Handle::current(),
            store.clone(),
            host.clone(),
            proxy.clone(),
            mic,
            player,
            leds,
            journal,
            tools,
            listener,
            dir.clone(),
            music,
            timers.clone(),
            bio.clone(),
            raw_mic,
        );
        let app = super::super::Web::new(store, host, proxy, dir.clone(), engine, timers, bio);
        (app, dir)
    }

    #[tokio::test]
    async fn bridge_requires_bearer_enforces_lan_and_handles_status_and_night() {
        let (app, dir) = test_app();
        let router = super::super::router(app.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server_task = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // Missing auth -> 401
        let unauth = client.get(format!("{base}/api/ha/status")).send().await.unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Wrong Bearer on POST -> 403 (X-Jarvis / bearer check)
        let bad_post = client
            .post(format!("{base}/api/ha/action"))
            .bearer_auth("wrong-token")
            .json(&json!({"action": "talk"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_post.status(), reqwest::StatusCode::FORBIDDEN);

        // Valid Bearer GET /api/ha/status -> 200
        let ok_status = client
            .get(format!("{base}/api/ha/status"))
            .bearer_auth("bridge-secret-token-1234")
            .send()
            .await
            .unwrap();
        assert_eq!(ok_status.status(), reqwest::StatusCode::OK);
        let body: Value = ok_status.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["active_profile"], "p1");

        // Announce skips during night mode when respect_night=true
        let skip_res = client
            .post(format!("{base}/api/ha/announce"))
            .bearer_auth("bridge-secret-token-1234")
            .json(&json!({"text": "Проверка ночи", "respect_night": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(skip_res.status(), reqwest::StatusCode::OK);
        let skip_json: Value = skip_res.json().await.unwrap();
        assert_eq!(skip_json["skipped"], "night_mode");

        // Non-LAN IP is rejected by local_ip()
        assert!(!super::super::local_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(super::super::local_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 2, 80))));

        server_task.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn bridge_mute_works_without_alice_and_announce_limits_queue() {
        let (app, dir) = test_app();
        let router = super::super::router(app.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server_task = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let mute_on = client
            .post(format!("{base}/api/ha/action"))
            .bearer_auth("bridge-secret-token-1234")
            .json(&json!({"action": "mute", "muted": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(mute_on.status(), reqwest::StatusCode::OK);
        let mute_json: Value = mute_on.json().await.unwrap();
        assert_eq!(mute_json["ok"], true);
        assert_eq!(mute_json["muted"], true);
        assert!(app.engine.mic.is_muted());

        let mute_off = client
            .post(format!("{base}/api/ha/action"))
            .bearer_auth("bridge-secret-token-1234")
            .json(&json!({"action": "mute", "muted": false}))
            .send()
            .await
            .unwrap();
        assert_eq!(mute_off.status(), reqwest::StatusCode::OK);
        assert!(!app.engine.mic.is_muted());

        // Громкость голоса: абсолютное значение, шаг и границы панели (10–100)
        let set_voice = |body: Value| {
            let client = client.clone();
            let base = base.clone();
            async move {
                let r = client
                    .post(format!("{base}/api/ha/action"))
                    .bearer_auth("bridge-secret-token-1234")
                    .json(&body)
                    .send()
                    .await
                    .unwrap();
                (r.status(), r.json::<Value>().await.unwrap())
            }
        };
        let (code, body) = set_voice(json!({"action": "voice_volume", "level": 70})).await;
        assert_eq!(code, reqwest::StatusCode::OK);
        assert_eq!(body["voice_volume_set"], 70);
        let (_, body) = set_voice(json!({"action": "voice_volume", "delta": -20})).await;
        assert_eq!(body["voice_volume_set"], 50);
        let (_, body) = set_voice(json!({"action": "voice_volume", "level": 500})).await;
        assert_eq!(body["voice_volume_set"], 100);
        let (_, body) = set_voice(json!({"action": "voice_volume", "delta": -1000})).await;
        assert_eq!(body["voice_volume_set"], 10);
        let (code, _) = set_voice(json!({"action": "voice_volume"})).await;
        assert_eq!(code, reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(app.store.with(|s| voice_volume_target(s).1), 10);
        let st: Value = client
            .get(format!("{base}/api/ha/status"))
            .bearer_auth("bridge-secret-token-1234")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st["voice_volume_set"], 10);
        let (code, _) = set_voice(json!({"action": "volume"})).await;
        assert_eq!(code, reqwest::StatusCode::BAD_REQUEST);

        let _permits = app.ha_announce_slots.clone().try_acquire_many_owned(4).unwrap();
        let full = client
            .post(format!("{base}/api/ha/announce"))
            .bearer_auth("bridge-secret-token-1234")
            .json(&json!({"text": "Очередь переполнена", "respect_night": false}))
            .send()
            .await
            .unwrap();
        assert_eq!(full.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
        let full_json: Value = full.json().await.unwrap();
        assert_eq!(full_json["ok"], false);
        assert_eq!(full_json["busy"], true);
        drop(_permits);

        server_task.abort();
        let _ = std::fs::remove_dir_all(dir);
    }
}
