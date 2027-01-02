use super::App;
use crate::timers::Kind;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// Only the app can reach the filesystem socket. Give its WebView a
// process-scoped cookie, never a reusable network password.
pub(super) static WEBVIEW: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| crate::settings::rand_hex(32));
pub(super) async fn control(app: App) {
    let path = app.data_dir.join("control.sock");
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(path).expect("Android control socket");
    while let Ok((mut client, _)) = listener.accept().await {
        let app = app.clone();
        tokio::spawn(async move {
            match client.read_u8().await {
                Ok(2) => {
                    let cookie = json!({"webview": WEBVIEW.as_str()});
                    let _ = client.write_all(cookie.to_string().as_bytes()).await;
                    return;
                }
                Ok(op @ (3 | 5)) => {
                    let Ok(len @ 1..=192) = client.read_u16().await else {
                        return;
                    };
                    let mut buf = vec![0; len as usize];
                    if client.read_exact(&mut buf).await.is_err() {
                        return;
                    }
                    let Ok(text) = std::str::from_utf8(&buf) else {
                        return;
                    };
                    if op == 3 {
                        offline(&app, text);
                    } else {
                        button(&app, text);
                    }
                }
                Ok(1) => app.engine.trigger("Android", 1.0),
                Ok(0) => (),
                _ => return,
            }
            let _ = client.write_all(phase(&app).to_string().as_bytes()).await;
        });
    }
}

fn button(app: &App, action: &str) {
    let e = app.engine.clone();
    if let Some(id) = action.strip_prefix("timerStop:") {
        if app.timers.ringing_item().is_some_and(|item| item.id == id) {
            e.dismiss_timer_button("Android");
        } else if app
            .timers
            .get(id)
            .is_some_and(|item| item.kind == Kind::Timer)
        {
            if app.timers.remove(id).is_err() {
                e.leds.flash_error();
            }
        }
        return;
    }
    match action {
        "voiceStop" if !app.timers.is_ringing() => {
            tokio::task::spawn_blocking(move || e.end_chat("Android"));
        }
        "prev" | "pause" | "resume" | "next" | "stop" => {
            let action = action.to_owned();
            tokio::spawn(async move {
                if action == "stop" {
                    e.music.stop_all(&e.host).await;
                } else if e
                    .music
                    .transport(&e.host, &action, Value::Null)
                    .await
                    .is_err()
                {
                    e.leds.flash_error();
                }
            });
        }
        _ => {}
    }
}

fn phase(app: &App) -> Value {
    let engine = &app.engine;
    let muted = engine.mic.is_muted();
    // android_preview (превью-индикатор) в android-test нет: leds.phase() и есть текущая
    // фаза, она же идёт и в «led» (в ветке Android-сборки здесь был кортеж phase+indicator).
    let phase = engine.leds.phase();
    let phase_name = phase.name();
    let now = jiff::Timestamp::now().as_second();
    let (items, timer_elapsed) = app.timers.display_items();
    let ringing = app.timers.ringing_item();
    let timer = if timer_elapsed.is_some() {
        Some(json!({"seconds": 0, "paused": false, "ringing": true}))
    } else {
        items
            .iter()
            .filter(|item| item.kind == Kind::Timer && (item.active() || item.paused_s.is_some()))
            .min_by_key(|item| (item.paused_s.is_some(), item.remaining(now)))
            .map(|item| {
                json!({
                    "id": item.id, "seconds": item.remaining(now),
                    "paused": item.paused_s.is_some(),
                    "ringing": false,
                })
            })
    };

    let music = &engine.music;
    let playing = music.playing();
    let remote = music.state();
    let paused = !playing && (remote.paused || music.paused_recently());
    let playing_title = music.playing_title();
    let title = if playing {
        Some(playing_title.as_str()).filter(|title| !title.is_empty())
    } else if paused && remote.paused {
        ["Title", "title"].into_iter().find_map(|key| {
            remote
                .cur
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
        })
    } else {
        None
    };

    json!({
        "commands": app.store.with(|s| s.android_commands),
        "needsLogin": app.store.with(|s| s.active_profile().engine == "chatgpt"
            && !crate::settings::has_all(&s.chatgpt, &["refresh", "account"])),
        "panel": PANEL.lock().unwrap().map(|addr| format!("http://{addr}")),
        "talking": engine.talking(),
        "phase": phase_name,
        "led": phase_name,
        "mic": engine.mic.online(),
        "muted": muted,
        "wake": app.store.wake_enabled() && !muted,
        "local": app.store.with(|s| s.active_profile().is_classic() && s.active_profile().effective_llm_engine() == "local"),
        "timer": timer,
        "ringing_id": ringing.as_ref().map(|item| &item.id),
        "ringing": ringing.as_ref().map(|item| item.kind),
        "music": {"playing": playing, "paused": paused, "title": title},
    })
}

// Keep the private WebView listener independent of Wi-Fi changes.
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Mutex;
static PANEL: Mutex<Option<SocketAddr>> = Mutex::new(None);

fn lan_ip() -> Option<Ipv4Addr> {
    let mut list = std::ptr::null_mut();
    // Android API 24+. Read only IPv4 addresses of Wi-Fi/Ethernet interfaces.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return None;
        }
        let mut current = list;
        let mut found = None;
        while let Some(entry) = current.as_ref() {
            current = entry.ifa_next;
            if entry.ifa_name.is_null()
                || entry.ifa_addr.is_null()
                || (*entry.ifa_addr).sa_family as i32 != libc::AF_INET
            {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(entry.ifa_name).to_bytes();
            if !name.starts_with(b"wlan") && !name.starts_with(b"eth") {
                continue;
            }
            let addr = &*entry.ifa_addr.cast::<libc::sockaddr_in>();
            let ip = Ipv4Addr::from(addr.sin_addr.s_addr.to_ne_bytes());
            if ip.is_private() {
                found = Some(ip);
                if name.starts_with(b"wlan") {
                    break;
                }
            }
        }
        libc::freeifaddrs(list);
        found
    }
}

pub(super) async fn serve_lan(routes: axum::Router) {
    use tokio::{
        net::TcpListener,
        time::{Duration, sleep},
    };
    loop {
        if let Some(ip) = lan_ip() {
            let listener = match TcpListener::bind((ip, 8080)).await {
                Ok(listener) => Ok(listener),
                Err(_) => TcpListener::bind((ip, 0)).await,
            };
            if let Ok(listener) = listener {
                *PANEL.lock().unwrap() = listener.local_addr().ok();
                let service = routes
                    .clone()
                    .into_make_service_with_connect_info::<SocketAddr>();
                let _ = axum::serve(listener, service)
                    .with_graceful_shutdown(async move {
                        while lan_ip() == Some(ip) {
                            sleep(Duration::from_secs(3)).await;
                        }
                        *PANEL.lock().unwrap() = None;
                    })
                    .await;
                *PANEL.lock().unwrap() = None;
            }
        }
        sleep(Duration::from_secs(2)).await;
    }
}

// Only standalone, final Vosk commands reach this path. No assistant session,
// cloud transcription or text-to-speech is started for these commands.
fn offline(app: &App, text: &str) {
    use crate::timers::{TimerCmd, parse_voice_command};
    let e = &app.engine;
    if e.mic.is_muted() || !app.store.wake_enabled() || e.talking() {
        return;
    }
    let commands = app.store.with(|s| s.android_commands);
    if app.timers.is_ringing() {
        if commands
            && matches!(
                text,
                "стоп"
                    | "хватит"
                    | "выключи таймер"
                    | "отмени таймер"
                    | "останови таймер"
                    | "выключи будильник"
            )
        {
            e.dismiss_timer(text);
        }
        return;
    }
    if !commands {
        return;
    }
    if let Some(
        crate::speakervol::VolumeAction::Step(d) | crate::speakervol::VolumeAction::StationStep(d),
    ) = crate::speakervol::parse_volume_command(text)
    {
        tokio::task::spawn_blocking(move || crate::speakervol::step_volume(d));
        return;
    }
    let now = app.store.now();
    if text.contains("таймер") {
        match parse_voice_command(text, &now) {
            Some(TimerCmd::SetTimer { ref label, .. }) if label.is_empty() => {
                if app
                    .timers
                    .create_voice(text, &now, crate::timers::DismissMode::Both)
                    .is_err()
                {
                    e.leds.flash_error();
                }
            }
            Some(TimerCmd::Control("pause" | "resume", _))
            | Some(TimerCmd::Cancel {
                kind: Some(Kind::Timer),
                all: false,
            }) => {
                app.timers.handle_voice(text, &now);
            }
            _ => {}
        }
        return;
    }
    let op = match text {
        "продолжи" | "продолжай" | "продолжи музыку"
            if e.music.paused_recently() || e.music.state().paused =>
        {
            "resume"
        }
        "пауза" | "стоп" | "останови музыку" if e.music.playing() => "pause",
        "следующий трек" if e.music.playing() => "next",
        "предыдущий трек" if e.music.playing() => "prev",
        _ => return,
    };
    let engine = e.clone();
    tokio::spawn(async move {
        if engine
            .music
            .transport(&engine.host, op, Value::Null)
            .await
            .is_err()
        {
            engine.leds.flash_error();
        }
    });
}
