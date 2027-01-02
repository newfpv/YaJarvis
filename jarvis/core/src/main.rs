//! jarvis — голосовой ассистент «Джарвис» целиком на Яндекс Станции: без своего сервера.
//! Голосовые движки, YouTube и подключения устанавливаются отдельными пакетами.
#![recursion_limit = "512"]

mod alice;
mod flow;
mod alice_music;
mod phrasespot;
mod launchpatch;
mod audio;
mod bio;
mod bluetooth;
mod chat_mode;
mod chatgpt;
mod clock_sync;
mod chatgpt_accounts;
mod live_stats;
mod buttons;
mod sounds;
mod speech_parts;
mod speakervol;
mod character_rotation;
mod cmdspot;
mod counter;
mod deferred;
mod delayed;
mod dmix;
mod mcp;
mod memory;
mod mp3_stream;
mod music;
mod multiroom;
mod acoustics;
mod addressed;
mod whisper;
mod faint;
mod hushed;
mod engine;
mod fallback;
mod fastcmd;
mod hardware;
#[cfg(target_os = "linux")]
mod cradle;
mod dns;
mod doh;
mod mini1;
mod home;
mod jlog;
mod lat;
mod journal;
mod rnnt;
mod offline_voice;
mod own_voice;
mod ambilight;
mod led;
mod led_face;
mod led_midi;
mod led_mini2;
mod led_pattern;
mod led_scene;
mod led_spectrum;
mod music_art;
mod music_meter;
mod plugin_feed;
mod plugin_voice;
mod llm;
mod logkeep;
mod maintenance;
mod mdns;
mod mic_stats;
mod gemini;
mod gemini_agent;
mod heard;
mod health;
mod gemini_pool;
mod ha_scene;
mod voice_error;
#[cfg(feature = "lua")]
mod station_diagnostics;
mod cloud_voice;
mod classic_voice;
mod tts_stream;
mod net;
mod plugins;
mod quasar_state;
mod rules;
mod audio_tap;
mod secrets;
mod session;
mod settings;
mod stopwatch;
mod timers;
mod tone;
mod tools;
mod updates;
mod telemetry;
mod vpn;
mod wake_prep;
mod vpn_sub;
mod vqe_ctl;
mod wake;
mod wake_profiles;
mod watchdog;
mod training_io;
mod web;
mod wifi;
mod wifi_manager;
mod wifi_psk;
mod wifi_ap;

use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

pub const DEFAULT_REPO: &str = match option_env!("JARVIS_REPO") {
    Some(r) => r,
    None => "newfpv/YaJarvis",
};

/// Откуда официальные плагины: список в этом репозитории, сами плагины — в соседних у того же владельца.
/// Не `DEFAULT_REPO`: у сборки из форка он свой, а репозитории плагинов есть только у автора.
pub const PLUGINS_REPO: &str = match option_env!("JARVIS_PLUGINS_REPO") {
    Some(r) => r,
    None => "newfpv/YaJarvis",
};

/// Организация автора с теми же именами репозиториев. Туда идём, только если основной адрес пропал.
pub const SPARE_OWNER: &str = "YaJarvis";

pub fn version() -> &'static str {
    option_env!("JARVIS_VERSION").unwrap_or("dev")
}

/// Флаги как у Go-версии: -data, -mic, -listen (jarvisd.sh запускает с ними).
struct Flags {
    data: PathBuf,
    mic: PathBuf,
    listen: String,
    listen_explicit: bool,
}

fn flags() -> Flags {
    let mut f = Flags {
        data: "/data/opt/jarvisd".into(),
        mic: "/tmp/jarvisd/mic.sock".into(),
        listen: ":8080".into(),
        listen_explicit: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let a = a.trim_start_matches('-');
        let (k, v) = match a.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (a.to_string(), None),
        };
        let mut val = || v.clone().or_else(|| args.next()).unwrap_or_default();
        match k.as_str() {
            "data" => f.data = val().into(),
            "mic" => f.mic = val().into(),
            "listen" => {
                f.listen = val();
                f.listen_explicit = true;
            }
            _ => {}
        }
    }
    if !f.listen_explicit
        && let Ok(custom) = std::fs::read_to_string(f.data.join("listen"))
        && !custom.trim().is_empty()
    {
        f.listen = custom.trim().to_string();
        f.listen_explicit = true;
    }
    f
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("module-manifest") {
        let id = std::env::args().nth(2).unwrap_or_default();
        if let Some(m) = plugins::modules::manifests().into_iter().find(|m| m.id == id) {
            println!("{}", serde_json::to_string(&m).expect("манифест модуля"));
            return;
        }
        eprintln!("Модуля нет в сборке");
        std::process::exit(1);
    }
    if std::env::args().nth(1).as_deref() == Some("core-info") {
        let image = jarvis_station::Image { format: jarvis_station::IDENTITY.into(), version: version().into(),
            arch: jarvis_station::arch().into(), modules: plugins::compiled_modules() };
        let mut info = serde_json::to_value(&image).unwrap();
        info["dns_filter"] = true.into();
        info["secrets_open"] = true.into();
        println!("{}", serde_json::to_string(&info).unwrap());
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("patch-launch") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        let result = if args.len() == 4 {
            launchpatch::patch(&args[0], &args[1], &args[2], &args[3])
        } else {
            Err("usage: jarvis patch-launch <launch.json> <out.json> <vqe_tap.so> <mic.sock>".into())
        };
        if let Err(error) = result { eprintln!("{error}"); std::process::exit(1); }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("modules") {
        println!("{}", serde_json::to_string(&plugins::compiled_modules()).expect("список модулей"));
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("dns-sync") {
        // старый хук 20-jarvis-dns мог вызвать dns-sync до обновления; не поднимаем демон из dhcpcd
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("dns-filter") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        if let Some(dir) = args.first() {
            let data_dir = std::path::Path::new(dir);
            jlog::init();
            if let Ok(data) = std::fs::read(data_dir.join("settings.json"))
                && let Ok(settings) = serde_json::from_slice::<serde_json::Value>(&data)
                && let Some(tz) = settings.get("timezone").and_then(|v| v.as_str())
            {
                jlog::set_timezone(tz);
            }
            logkeep::start(data_dir);
        }
        let result = match (args.first(), args.get(1), args.get(2)) {
            (Some(dir), Some(conf), Some(uservers)) => dns::cli_filter(
                std::path::Path::new(dir),
                std::path::Path::new(conf),
                uservers,
            ),
            _ => Err("usage: jarvis dns-filter <data_dir> <conf> <uservers>".into()),
        };
        match result {
            Ok(Some(warning)) => {
                log::warn!("DNS: {warning}");
                logkeep::flush();
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!("DNS: {e}");
                logkeep::flush();
                eprintln!("DNS: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("secrets-open") {
        // Установщик ставит другую версию: ядра до 0.11.9 зашифрованных ключей не поймут.
        let result = match std::env::args().nth(2) {
            Some(dir) => secrets::open_files(std::path::Path::new(&dir)),
            None => Err(std::io::Error::other("usage: jarvis secrets-open <data_dir>")),
        };
        if let Err(e) = result {
            eprintln!("секреты: {e}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("dns-restore-hook") {
        let dir = std::env::args().nth(2);
        let result = match dir.as_deref() {
            Some(dir) => dns::restore_hook(std::path::Path::new(dir)),
            None => Err("usage: jarvis dns-restore-hook <data_dir>".into()),
        };
        if let Err(e) = result {
            eprintln!("DNS: {e}");
            std::process::exit(1);
        }
        return;
    }
    if matches!(std::env::args().nth(1).as_deref(), Some("version" | "--version" | "-v" | "-V")) {
        println!("{}", version());
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("play-sound") {
        let name = std::env::args().nth(2).unwrap_or_else(|| "turn-on".into());
        let kind = match name.as_str() {
            "turn-on" | "on" => sounds::Sound::TurnOn,
            "turn-off" | "off" => sounds::Sound::TurnOff,
            "volume" | "vol" => sounds::Sound::Volume,
            "timer" => sounds::Sound::Timer,
            "bt-on" => sounds::Sound::BtOn,
            "bt-off" => sounds::Sound::BtOff,
            "error" | "err" => sounds::Sound::Error,
            _ => sounds::Sound::TurnOn,
        };
        let s = sounds::load(kind, sounds::NATIVE_RATE);
        println!(
            "sound={name} native={} rate={} samples={} dur={:.3}s",
            s.native,
            s.rate,
            s.pcm.len(),
            s.pcm.len() as f64 / s.rate.max(1) as f64
        );
        let p = audio::Player::new(std::path::Path::new("/data/opt/jarvisd"), Box::new(|| 50), Box::new(|| 1.0));
        if let Err(e) = p.start(s.rate) {
            eprintln!("player start failed: {e}");
            std::process::exit(1);
        }
        p.set_direct(s.native);
        for chunk in s.pcm.chunks((s.rate / 5).max(1)) {
            if let Err(e) = p.write(chunk) {
                eprintln!("player write failed: {e}");
                p.stop(true);
                std::process::exit(1);
            }
        }
        let wait = std::time::Duration::from_secs(((s.pcm.len() / s.rate.max(1)) as u64).saturating_add(2));
        p.finish(wait);
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("play-wifi-prompt") {
        let name = std::env::args().nth(2).unwrap_or_else(|| "ok".into());
        let kind = match name.as_str() {
            "no-conn" | "no_conn" => sounds::WifiPrompt::NoConn,
            "ap-ready" | "ap_ready" => sounds::WifiPrompt::ApReady,
            "connecting" => sounds::WifiPrompt::Connecting,
            "fail" => sounds::WifiPrompt::Fail,
            _ => sounds::WifiPrompt::Ok,
        };
        let s = sounds::load_wifi_prompt(kind, sounds::NATIVE_RATE).unwrap_or_else(|e| {
            eprintln!("decode failed: {e}");
            std::process::exit(1);
        });
        println!(
            "wifi-prompt={name} rate={} samples={} dur={:.3}s",
            s.rate,
            s.pcm.len(),
            s.pcm.len() as f64 / s.rate.max(1) as f64
        );
        let p = audio::Player::new(std::path::Path::new("/data/opt/jarvisd"), Box::new(|| 50), Box::new(|| 1.0));
        if let Err(e) = p.start(s.rate) {
            eprintln!("player start failed: {e}");
            std::process::exit(1);
        }
        p.set_direct(true);
        for chunk in s.pcm.chunks((s.rate / 5).max(1)) {
            if let Err(e) = p.write(chunk) {
                eprintln!("player write failed: {e}");
                p.stop(true);
                std::process::exit(1);
            }
        }
        let wait = std::time::Duration::from_secs(((s.pcm.len() / s.rate.max(1)) as u64).saturating_add(3));
        p.finish(wait);
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("play-wifi-ip") {
        let raw_ip = std::env::args().nth(2).unwrap_or_else(|| "192.168.1.100".into());
        let ip: std::net::Ipv4Addr = raw_ip.parse().unwrap_or_else(|e| {
            eprintln!("bad ipv4 '{raw_ip}': {e}");
            std::process::exit(1);
        });
        let port: u16 = std::env::args()
            .nth(3)
            .map(|p| {
                p.parse().unwrap_or_else(|e| {
                    eprintln!("bad port '{p}': {e}");
                    std::process::exit(1);
                })
            })
            .unwrap_or(8080);
        let s = sounds::compose_wifi_connected_ip(ip, port, sounds::NATIVE_RATE).unwrap_or_else(|e| {
            eprintln!("compose failed: {e}");
            std::process::exit(1);
        });
        println!(
            "wifi-ip={ip}:{port} rate={} samples={} dur={:.3}s",
            s.rate,
            s.pcm.len(),
            s.pcm.len() as f64 / s.rate.max(1) as f64
        );
        let p = audio::Player::new(std::path::Path::new("/data/opt/jarvisd"), Box::new(|| 50), Box::new(|| 1.0));
        if let Err(e) = p.start(s.rate) {
            eprintln!("player start failed: {e}");
            std::process::exit(1);
        }
        p.set_direct(s.native);
        for chunk in s.pcm.chunks((s.rate / 5).max(1)) {
            if let Err(e) = p.write(chunk) {
                eprintln!("player write failed: {e}");
                p.stop(true);
                std::process::exit(1);
            }
        }
        let wait = std::time::Duration::from_secs(((s.pcm.len() / s.rate.max(1)) as u64).saturating_add(4));
        p.finish(wait);
        return;
    }
    jlog::init();
    let f = flags();
    // сохранённый и текущий журнал одним текстом без секретов; ничего не меняет
    if std::env::args().nth(1).as_deref() == Some("logs-export") {
        print!("{}", logkeep::export(&f.data, &web::diagnostics::log_path(&f.data, "")));
        return;
    }
    sounds::system::init(&f.data);
    // проверка слова на колонке без микрофона: jarvis wake-check -data /data/opt/jarvisd файл.wav…
    if std::env::args().nth(1).as_deref() == Some("wake-check") {
        let store = settings::Store::open(f.data.join("settings.json")).expect("настройки");
        for a in std::env::args().skip(2).filter(|a| a.ends_with(".wav") || a.ends_with(".raw")) {
            print!("{a}: ");
            if let Err(e) = wake::check_file(&f.data, std::path::Path::new(&a), &store) {
                println!("{e}");
            }
        }
        return;
    }
    // проверка разговора без живого микрофона: jarvis mic-send сокет файл.wav — звук в сокет в реальном времени
    #[cfg(unix)]
    if std::env::args().nth(1).as_deref() == Some("mic-send") {
        let a: Vec<String> = std::env::args().skip(2).collect();
        if let Err(e) = audio::send_wav(std::path::Path::new(&a[0]), std::path::Path::new(&a[1])) {
            println!("{e}");
        }
        return;
    }
    log::info!("jarvis {} (ядро на Rust)", version());
    if let Err(e) = web::backup::recover(&f.data) {
        log::error!("Ошибка восстановления резервной копии: {e}");
        std::process::exit(1);
    }
    let store = match settings::Store::open(f.data.join("settings.json")) {
        Ok(s) => s,
        Err(e) => {
            log::info!("настройки: {e}");
            std::process::exit(1);
        }
    };
    jlog::set_timezone(&store.with(|s| s.timezone.clone()));
    logkeep::start(&f.data);
    log::info!("--- запуск {} ---", version());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(8)
        .thread_stack_size(if cfg!(debug_assertions) { 2 * 1024 * 1024 } else { 1024 * 1024 })
        .enable_all()
        .build()
        .expect("tokio");
    rt.block_on(run(f, store));
}

/// Что делает двойное касание, по порядку: звонящий будильник, таймер, сценарий,
/// сцена из настройки, иначе — слушать без слова активации.
#[derive(Debug, PartialEq)]
enum DoubleTap {
    Snooze,
    StopTimer,
    Scenario,
    Scene,
    Listen,
}

fn double_tap_choice(alarm: bool, ringing: bool, scenario: bool, scene: bool) -> DoubleTap {
    if alarm {
        DoubleTap::Snooze
    } else if ringing {
        DoubleTap::StopTimer
    } else if scenario {
        DoubleTap::Scenario
    } else if scene {
        DoubleTap::Scene
    } else {
        DoubleTap::Listen
    }
}

#[cfg(test)]
mod double_tap_tests {
    use super::{DoubleTap, double_tap_choice};

    #[test]
    fn signal_comes_first_then_scenario_then_old_scene() {
        assert_eq!(double_tap_choice(true, true, true, true), DoubleTap::Snooze);
        assert_eq!(double_tap_choice(false, true, true, true), DoubleTap::StopTimer);
        assert_eq!(double_tap_choice(false, false, true, true), DoubleTap::Scenario);
        assert_eq!(double_tap_choice(false, false, false, true), DoubleTap::Scene);
        assert_eq!(double_tap_choice(false, false, false, false), DoubleTap::Listen);
    }
}

/// Остаток таймера цифрами дисплея: до часа — минуты и секунды, дальше — часы и минуты.
/// Округляем вверх, как на кухонном таймере: «00:01» горит до самого сигнала.
fn timer_digits(left_s: f64) -> (u8, u8) {
    let s = left_s.max(0.0).ceil() as u64;
    if s >= 3600 {
        ((s / 3600).min(99) as u8, ((s % 3600) / 60) as u8)
    } else {
        ((s / 60) as u8, (s % 60) as u8)
    }
}

#[cfg(test)]
mod timer_display_tests {
    #[test]
    fn timer_counts_down_as_minutes_and_seconds_then_hours() {
        assert_eq!(super::timer_digits(0.2), (0, 1));
        assert_eq!(super::timer_digits(65.0), (1, 5));
        assert_eq!(super::timer_digits(599.4), (10, 0));
        assert_eq!(super::timer_digits(3599.0), (59, 59));
        assert_eq!(super::timer_digits(3600.0 + 125.0), (1, 2));
    }
}

/// Город, комната, язык, модель колонки — плагинам при запуске.
fn info(store: &settings::Store) -> Value {
    store.with(|s| {
        let p = s.active_profile();
        json!({"city": s.city, "timezone": s.timezone, "room": s.speaker_room, "language": s.language,
               "model": hardware::station_model().id, "assistant": p.name, "voice_command_profile": true,
               "dialog_prompt": true, "dialog_prompt_options": true, "dialog_listen_profile": true,
               "dialog_rephrase": true, "dialog_rephrase_profile": true,
               "dialog_cancel_announcement": true, "dialog_capture": true,
               "profiles_list": true, "journal_append": true, "notify": true})
    })
}

async fn run(f: Flags, store: settings::Store) {
    let proxy = vpn::Proxy::new(store.clone());
    let music = Arc::new(music::Music::default());
    {
        let st = store.clone();
        music.set_preferred_source(Box::new(move || {
            st.with(|s| {
                if s.music_source == "alice" && s.standalone_no_alice {
                    String::new()
                } else {
                    s.music_source.clone()
                }
            })
        }));
    }
    {
        let (music, st) = (music.clone(), store.clone());
        speakervol::set_duck_wanted(move || {
            st.with(|s| s.alice_duck) && music.alice_playing() && !music.plugin_playing()
        });
        let st = store.clone();
        speakervol::set_duck_depth(move || st.with(|s| s.alice_duck_db) as f64);
        speakervol::recover_stale_duck();
        speakervol::recover_stale_announce();
    }
    // Раньше плагинов: они могут оставить уведомление сразу при запуске.
    let timers = timers::Timers::open(f.data.join("timers.json"));
    let host_cell: Arc<std::sync::OnceLock<std::sync::Weak<plugins::Host>>> = Arc::default();
    let engine_cell: Arc<std::sync::OnceLock<std::sync::Weak<engine::Engine>>> = Arc::default();
    let svc = {
        let (store, proxy, data, cell) = (store.clone(), proxy.clone(), f.data.clone(), host_cell.clone());
        let st2 = store.clone();
        Arc::new(plugins::coresvc::CoreServices {
            store,
            proxy,
            data_dir: data,
            info: Box::new(move || info(&st2)),
            official: Box::new(move |id| cell.get().and_then(|w| w.upgrade()).is_some_and(|h| h.official(id))),
        })
    };
    let hooks = {
        let st = store.clone();
        let svc = svc.clone();
        plugins::Hooks {
            network: {
                let proxy = proxy.clone();
                Box::new(move |id| {
                    if id.is_empty() {
                        proxy.network_reply("plugins")
                    } else {
                        proxy.network_reply(&format!("plugin:{id}"))
                    }
                })
            },
            request: Box::new(move |id, method, params| {
                let svc = svc.clone();
                Box::pin(async move {
                    if id == "chatgpt" && method == "voice.brain" {
                        if !(svc.official)(&id) {
                            return Err("official plugin required".into());
                        }
                        return chatgpt::brain_request(params).await;
                    }
                    tokio::task::spawn_blocking(move || svc.call(&id, &method, &params)).await.unwrap_or_else(|e| Err(e.to_string()))
                })
            }),
            alice: Box::new(|text, silent| Box::pin(async move { tokio::task::spawn_blocking(move || alice::text(&text, silent).is_ok()).await.unwrap_or(false) })),
            say: {
                let cell = engine_cell.clone();
                Box::new(move |text| {
                    // плагин просит сказать вслух (напоминание, ответ на событие): голосом ассистента
                    if let Some(e) = cell.get().and_then(std::sync::Weak::upgrade) {
                        let _ = std::thread::Builder::new().name("say".into()).stack_size(512 * 1024).spawn(move || e.say_text(&text));
                    }
                })
            },
            notify: {
                let (timers, st) = (timers.clone(), store.clone());
                Box::new(move |plugin, name, note| match note {
                    plugins::Note::Add { text, key, ttl_s } => {
                        let fresh = timers.add_note(plugin, name, text, key, ttl_s, st.now().timestamp().as_second())?;
                        // Тихий знак, что есть новое: только на новую запись, не ночью и не в «Не беспокоить».
                        if fresh && !st.with(|s| s.dnd()) && !st.is_night() {
                            led::station_event("notification_passive");
                        }
                        log::info!("плагин {plugin}: оставил уведомление");
                        Ok(fresh)
                    }
                    plugins::Note::Cancel(key) => Ok(timers.cancel_note(plugin, key)),
                    plugins::Note::Forget => Ok(timers.drop_source(plugin)),
                })
            },
            rephrase: {
                let cell = engine_cell.clone();
                Box::new(move |req| {
                    let engine = cell.get().and_then(std::sync::Weak::upgrade);
                    Box::pin(async move {
                        let e = engine.ok_or("Движок ещё запускается")?;
                        llm::rephrase(&e, req).await
                    })
                })
            },
            announce: {
                let cell = engine_cell.clone();
                Box::new(move |params| {
                    let engine = cell.get().and_then(std::sync::Weak::upgrade);
                    Box::pin(async move {
                        let e = engine.ok_or("Движок ещё запускается")?;
                        tokio::task::spawn_blocking(move || {
                            if params["cancel"] == true {
                                let (owner, id) = (params["owner"].as_str().unwrap_or_default(), params["id"].as_str().unwrap_or_default());
                                return Ok(json!(e.cancel_announcement(owner, id)));
                            }
                            e.announce_by_plugin(&params).map(Value::Bool)
                        }).await.map_err(|e| e.to_string())?
                    })
                })
            },
            voice_profile: {
                let cell = engine_cell.clone();
                Box::new(move |id| cell.get()?.upgrade()?.voice_input_profile(id))
            },
            voice_submit: {
                let cell = engine_cell.clone();
                Box::new(move |id, profile, text| {
                    cell.get().and_then(std::sync::Weak::upgrade).ok_or("Движок ещё запускается")?
                        .submit_voice_input(id, profile, text)
                })
            },
            listen: {
                let cell = engine_cell.clone();
                Box::new(move |id, profile| {
                    cell.get().and_then(std::sync::Weak::upgrade).ok_or("Движок ещё запускается")?.listen_by_plugin(id, profile)
                })
            },
            dialog_close: {
                let cell = engine_cell.clone();
                Box::new(move |plugin, now| {
                    cell.get().and_then(std::sync::Weak::upgrade).is_some_and(|e| e.close_dialog_by_plugin(plugin, now))
                })
            },
            sound: {
                let cell = engine_cell.clone();
                Box::new(move |plugin, bytes| {
                    cell.get().and_then(std::sync::Weak::upgrade).ok_or("busy")?.sound_by_plugin(plugin, bytes)
                })
            },
            dialog_active: {
                let cell = engine_cell.clone();
                Box::new(move || cell.get().and_then(std::sync::Weak::upgrade).is_some_and(|e| e.dialog_active()))
            },
            dialog_start: {
                let cell = engine_cell.clone();
                Box::new(move |plugin, text, prompt, options, quiet| {
                    let e = cell.get().and_then(std::sync::Weak::upgrade).ok_or("unavailable")?;
                    e.start_dialog_by_plugin(plugin, text, prompt, options, quiet)
                })
            },
            journal_append: {
                let cell = engine_cell.clone();
                Box::new(move |plugin_id, plugin_name, label, text| {
                    let e = cell.get().and_then(std::sync::Weak::upgrade).ok_or("Движок ещё запускается")?;
                    e.journal.append_plugin(plugin_id, plugin_name, label, text)
                })
            },
            info: {
                let st = st.clone();
                Box::new(move || info(&st))
            },
            profiles: Box::new(move || {
                st.with(|s| {
                    s.profiles
                        .iter()
                        .map(|p| json!({"id": p.id, "name": p.name, "active": p.id == s.active}))
                        .collect()
                })
            }),
            ask: {
                let cell = engine_cell.clone();
                Box::new(move |plugin_id, text, speak| {
                    let cell = cell.clone();
                    Box::pin(async move {
                        let e = cell.get().and_then(std::sync::Weak::upgrade).ok_or("Движок ещё запускается")?;
                        e.text_turn_reply(text, speak, Some(plugin_id)).await
                    })
                })
            },
            #[cfg(feature = "lua")]
            station_diagnostics: {
                let cell = engine_cell.clone();
                Box::new(move |section, source, limit| {
                    let engine = cell.get().and_then(std::sync::Weak::upgrade)
                        .ok_or("Движок ещё запускается")?;
                    station_diagnostics::inspect(&engine, section, source, limit)
                })
            },
            source_status: {
                let cell = engine_cell.clone();
                let music = music.clone();
                Box::new(move || {
                    let engine = cell.get().and_then(std::sync::Weak::upgrade);
                    let call = multiroom::house::in_call();
                    serde_json::json!({
                        "in_call": call,
                        "house_call": call,
                        "multiroom_active": multiroom::group_output_active(),
                        "dialog": engine.as_ref().is_some_and(|e| e.dialog_active()),
                        "timers_ringing": engine.as_ref().is_some_and(|e| e.timers.is_ringing()),
                        "alarm": engine.as_ref().is_some_and(|e| e.is_alarm_streaming()),
                        "local_music": music.state().playing,
                    })
                })
            },
            mdns: Some(mdns::MdnsResponder::for_plugins(store.clone()).await),
            system_volume: Box::new(speakervol::plugin::apply),
            share_volume: Box::new(speakervol::share_volume),
            feed_mic: {
                let cell = engine_cell.clone();
                Box::new(move |pcm| {
                    if let Some(e) = cell.get().and_then(std::sync::Weak::upgrade) {
                        e.mic.feed_external(pcm);
                    }
                })
            },
            tap_media: {
                let cell = engine_cell.clone();
                let hcell = host_cell.clone();
                Box::new(move |op| {
                    let Some(e) = cell.get().and_then(std::sync::Weak::upgrade) else { return; };
                    let Some(host) = hcell.get().and_then(std::sync::Weak::upgrade) else { return; };
                    let op = op.to_owned();
                    let rt = e.rt.clone();
                    rt.spawn(async move {
                        let cmd = if op == "play_pause" {
                            if e.music.phone_command("toggle").await.is_some() {
                                host.emit_event(json!({"type": "music.state", "playing": e.music.playing()}));
                                return;
                            }
                            if e.music.local_playing() { "pause" } else { "resume" }
                        } else { &op };
                        if e.music.transport(&host, cmd, Value::Null).await.is_err() {
                            log::info!("audio.tap: команда {cmd} не выполнена");
                        }
                        host.emit_event(json!({"type": "music.state", "playing": e.music.playing()}));
                    });
                })
            },
            transcribe: {
                let cell = engine_cell.clone();
                Box::new(move |audio_b64, format, language| {
                    let cell = cell.clone();
                    Box::pin(async move {
                        let e = cell.get().and_then(std::sync::Weak::upgrade).ok_or("Движок ещё запускается")?;
                        e.transcribe_audio(&audio_b64, &format, language.as_deref()).await
                    })
                })
            },
            event: {
                let music = music.clone();
                let engine = engine_cell.clone();
                Box::new(move |manifest, name, data| {
                    if manifest.id=="chatgpt" && name=="voice.event"{chatgpt::module_voice_event(data.clone());}
                    if manifest.provides("youtube") || manifest.provides("music") {
                        music.remember_provider(&manifest.id, &manifest.name);
                        let was_playing = music.plugin_playing();
                        let next = (name == "music.related_end").then(|| data.as_str().map(str::to_owned)).flatten();
                        let displaced = music.event_from(&manifest.id, name, data);
                        if let Some(e) = engine.get().and_then(std::sync::Weak::upgrade) {
                            if let Some(old) = displaced {
                                log::info!("музыка: заиграл «{}», останавливаю «{old}»", manifest.id);
                                let host = e.host.clone();
                                tokio::spawn(async move {
                                    let Some(old) = host.music_provider(&old) else { return };
                                    let _ = old.runtime.request("music", json!({"op": "stop", "args": Value::Null}),
                                        std::time::Duration::from_secs(3)).await;
                                });
                            }
                            if let Some(id) = next {
                                tokio::spawn(e.offer_next(id));
                            } else if !was_playing && music.plugin_playing() && music.alice_playing() {
                                let music = music.clone();
                                tokio::spawn(async move { let _ = music.alice_control("pause", &Value::Null).await; });
                            }
                        }
                    }
                })
            },
            ..Default::default()
        }
    };
    #[cfg(target_os = "linux")]
    if hardware::station_model().id == "station3" {
        ambilight::init(&f.data);
    }
    let host = plugins::Host::new(f.data.clone(), hooks);
    let _ = host_cell.set(Arc::downgrade(&host));
    host.start_volume_events();
    {
        // Громкость меняют и из потоков без tokio: рассылаем через рантайм.
        let (host, rt) = (Arc::downgrade(&host), tokio::runtime::Handle::current());
        speakervol::set_volume_event(move |percent| {
            let Some(host) = host.upgrade() else { return };
            let ts = jiff::Timestamp::now().as_millisecond();
            rt.spawn(async move {
                host.emit_event(json!({"type": "speaker.volume", "ts": ts, "percent": percent, "max": percent >= 100}));
            });
        });
    }
    {
        let (host, proxy, store) = (host.clone(), proxy.clone(), store.clone());
        let installing = std::env::var_os("JARVIS_INSTALL_MODULE").is_some();
        if installing {
            host.load().await;
        }
        tokio::spawn(async move {
            if !installing {
                host.load_at_boot().await;
            }
            tokio::spawn(proxy.run(host.clone()));
            host.clone().restore_pending_plugins().await;
            vpn_sub::revalidate_cached_tcp_tls(&host, &store).await;
        });
    }
    {
        let host = host.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            home::save_now();
            tokio::join!(home::stop_station2(), host.stop_all());
            led::release_for_exit();
            std::process::exit(0);
        });
    }
    #[cfg(unix)]
    {
        let host = host.clone();
        tokio::spawn(async move {
            if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                s.recv().await;
                log::info!("завершаюсь: останавливаю плагины");
                home::save_now();
                tokio::join!(home::stop_station2(), host.stop_all());
                led::release_for_exit();
                std::process::exit(0);
            }
        });
    }
    // микрофон и слово «Джарвис»
    let mic = {
        let st = store.clone();
        audio::Mic::new(f.mic.clone(), Box::new(move || st.mic_gain_db()))
    };
    if cfg!(unix) {
        // Check the physical latch before the first frame can reach wake recognition.
        let hardware = buttons::mic_switch();
        let saved = buttons::saved_mute(&f.data, hardware);
        let muted = buttons::boot_muted(hardware::station_model().id, hardware, saved);
        if muted && !saved { buttons::persist_mic_muted(&f.data, hardware, true); }
        mic.set_muted(muted);
        mic.clone().run();
        let st = store.clone();
        // Без Алисы три канала нужны всегда, рядом с ней — по желанию: это лишняя работа процессору.
        audio::MultiMic::run(f.mic.with_file_name("multi.sock"),
            move || vqe_ctl::is_standalone_vqe() || st.alice_wake_channels()
                || st.with(|s| s.has_profile_wake("yandex") || (alice::is_deaf() && s.has_profile_wake("alice"))));
        let st = store.clone();
        alice::watch_deaf(f.mic.clone(), move || st.alice_deaf());
    }
    #[cfg(unix)]
    alice::watch_mic(mic.clone());
    if let Err(e) = wake_profiles::bind_selected(&f.data, &store) {
        log::warn!("Не удалось назначить слово активации ассистенту: {e}");
    }
    let (listener, det) = wake::Listener::new(&f.data, &store, host.wake_training());
    mini1::setup(&f.data);
    let player = {
        let st = store.clone();
        let sg = engine_cell.clone();
        audio::Player::new(
            &f.data,
            Box::new(move || st.voice_volume()),
            Box::new(move || {
                let smart = sg.get().and_then(std::sync::Weak::upgrade).map_or(1.0, |e| e.smart_gain());
                speakervol::voice_trim(speakervol::speaker_level()) * smart
            }),
        )
    };
    log::info!("запуск: проверяю подсветку и дисплей");
    let leds = {
        let st = store.clone();
        let l = led::Leds::new(Box::new(move || st.led_for()));

        l
    };
    if leds.music_available() || leds.clock_display_available() {
        tokio::spawn(music_art::follow(music.clone(), store.clone(), host.clone(), proxy.clone(), leds.clone()));
    }
    if leds.music_available() {
        // анимации погоды для кольца — заранее, как у штатной прошивки
        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(40)).await;
            led_scene::prefetch_weather().await;
        });
    }
    {
        // Вызовы могут приходить с потока подсветки вне Tokio.
        let sink = Arc::downgrade(&host);
        let listener = sink.clone();
        let rt = tokio::runtime::Handle::current();
        leds.set_event_sink(
            move |payload| {
                let Some(host) = sink.upgrade() else { return };
                let _guard = rt.enter();
                host.emit_event(payload);
            },
            move || listener.upgrade().is_some_and(|host| host.has_mood_listener()),
        );
    }
    leds.make_global();
    #[cfg(target_os = "linux")]
    cradle::start(&f.data, &leds);
    leds.set_muted(mic.is_muted());
    if leds.display_available() {
        leds.set_display_events(led_midi::load_events(&led_midi::events_dir(&f.data)));
        leds.fire("boot");
    }
    log::info!("запуск: подсветка готова");
    {
        // Пока идёт таймер, дисплей вместо часов показывает отсчёт: ММ:СС, от часа — Ч:ММ.
        let (t, st_clock) = (timers.clone(), store.clone());
        let own_display = leds.display_available() && hardware::station_model().id == "midi";
        let st_wall = store.clone();
        leds.set_wall_clock(Box::new(move || {
            let now = st_wall.now();
            (now.hour() as u8, now.minute() as u8)
        }));
        leds.set_clock_source(Box::new(move || {
            let (items, timer_elapsed) = t.display_items();
            let stopwatch = t.stopwatch.digits();
            if stopwatch.is_none() && timer_elapsed.is_none() && alice::clock_belongs_to_alice(own_display) {
                return None;
            }
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
            let preview = t.preview();
            let clock_requested = preview.is_none() && t.clock_requested();
            let left = items
                .iter()
                .filter(|i| i.kind == timers::Kind::Timer && i.enabled)
                // Между дедлайном и ближайшим опросом планировщика удерживаем 00:00.
                .map(|i| (i.fire_at as f64 - unix).max(0.0))
                .reduce(f64::min);
            st_clock.with(|s| {
                let now = s.now();
                let m = &s.modes;
                let visible = stopwatch.is_some() || timer_elapsed.is_some() || clock_requested || preview.is_some() || left.is_some() || (m.clock && (m.clock_in_dnd || !m.quiet(&now)));
                let auto_ceiling = if !visible { 0 } else if s.is_night() {
                    s.night.bright.clamp(1, 100) as u8
                } else { 100 };
                let brightness = m.brightness.min(auto_ceiling);
                if timer_elapsed.is_some() {
                    return Some(led::ClockReading {
                        hh: 0, mm: 0, brightness, auto_ceiling, dot: None, timer: true, preview: false, timer_elapsed,
                    });
                }
                let dot = items.iter().any(|i| i.kind == timers::Kind::Alarm && i.active())
                    .then_some(led_midi::SEGMENTS.len()-1); // deg, справа вверху
                let digits = preview.as_ref().and_then(|i| match i.kind {
                    timers::Kind::Timer => Some(timer_digits(i.remaining(unix as i64) as f64)),
                    _ => timers::item_clock_hm(i.deadline(), now.time_zone()),
                });
                let digits = digits.or_else(||clock_requested.then_some((now.hour() as u8,now.minute() as u8)));
                let (hh,mm) = digits.or(stopwatch).or_else(|| left.map(timer_digits)).unwrap_or((now.hour() as u8,now.minute() as u8));
                Some(led::ClockReading {hh,mm,brightness,auto_ceiling,dot,timer:(stopwatch.is_some() || left.is_some()) && digits.is_none(),preview:digits.is_some(),timer_elapsed})
            })
        }));
    }
    {
        // последние 10 секунд ближайшего таймера — отсчёт на кольце
        let t = timers.clone();
        leds.set_countdown_source(Box::new(move || {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
            t.list()
                .iter()
                .filter(|i| i.kind == timers::Kind::Timer && i.enabled)
                .map(|i| i.fire_at as f64 - now)
                .filter(|left| *left > 0.0 && *left <= 10.0)
                .reduce(f64::min)
                .map(std::time::Duration::from_secs_f64)
        }));
    }
    if leds.available() {
        // Кто рисует кольцо, громкость и музыку: сама Алиса или Джарвис.
        let (l, st, m, t) = (leds.clone(), store.clone(), music.clone(), timers.clone());
        tokio::spawn(async move {
            let mut draws = false;
            for tick in 0u64.. {
                if tick % 6 == 0 {
                    let wanted = st.with(settings::Settings::alice_draws);
                    draws = tokio::task::spawn_blocking(move || alice::ring_owner(wanted)).await.unwrap_or(false);
                }
                l.set_firmware(draws, m.alice_playing());
                l.set_stopwatch(t.stopwatch.light());
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        });
    }
    if let Err(e) = wake_profiles::sync_builtin(&f.data) {
        log::warn!("Не удалось обновить копию модели для экспорта: {e}");
    }
    vqe_ctl::ensure_station_helpers(&f.data);
    vqe_ctl::spawn_watchdog(store.clone(), f.data.clone(), mic.clone());
    let bio = Arc::new(bio::BioStore::open(&f.data));
    {
        let s = store.get();
        if !s.people_migrated {
            let changed = bio.migrate_legacy(s.bio_enabled || s.memory.people, s.bio_auto_profile, &s.memory.people_off, &s.people_auto_assistant);
            let res = store.update(|st| -> Result<(), std::io::Error> {
                st.people_migrated = true;
                st.bio_enabled = false;
                st.bio_auto_profile = false;
                st.people_auto_assistant.clear();
                st.memory.people_off.clear();
                Ok(())
            });
            if changed {
                log::info!("люди: старые настройки узнавания перенесены в профили людей");
            }
            if let Err(e) = res {
                log::warn!("люди: не удалось сохранить миграцию настроек: {e}");
            }
        }
    }
    let raw_mic = audio::spawn_raw_mic(f.mic.with_file_name("raw_mic.sock"));
    tokio::spawn(chatgpt::warm_loop(host.clone(), store.clone()));
    let journal = Arc::new(journal::Journal::default());
    let memory = {
        let (a, b) = (store.clone(), store.clone());
        memory::Memory::load(f.data.join("chatgpt-chat.json"), Box::new(move || !a.with(|s| s.memory.off)), Box::new(move || b.now()))
    };
    {
        let m = memory.clone();
        let scope_store = store.clone();
        *journal.scope.lock().unwrap() = Some(Box::new(move || {
            let dialog = scope_store.dialog_profile_id();
            scope_store.with(|s| {
                let pid = dialog.clone().unwrap_or_else(|| s.active_profile().id);
                memory::memory_scope(&scope_store, s, &pid)
            })
        }));
        let who_store = store.clone();
        *journal.speaker.lock().unwrap() = Some(Box::new(move || {
            who_store.dialog_profile_id().unwrap_or_else(|| who_store.with(|s| s.active_profile().id))
        }));
        *journal.on_remember.lock().unwrap() = Some(Box::new(move |t: journal::Turn| {
            let m = m.scoped(t.memory_scope.as_deref());
            if !t.model.is_empty() {
                m.add(&t.text, &t.answer);
            } else if !t.answer.is_empty() && memory::worthy(&t.answer) {
                m.add(&t.text, &format!("[{}]", t.answer)); // выполнено без модели — модель тоже должна знать
            }
        }));
    }
    let mut tools = tools::Tools::new(host.clone(), store.clone());
    tools.on_profile_switch = {
        let (st, l) = (store.clone(), leds.clone());
        Some(Arc::new(move || l.configure(&st.with(|s| s.led_for()))))
    };
    tools.memory = Some(memory.clone());
    tools.timers = Some(timers.clone());
    let mcp = mcp::Mcp::new(store.clone(), proxy.clone(), &f.data);
    mcp.spawn();
    tools.mcp = Some(mcp.clone());
    for (target, queue) in [(&mut tools.music, false), (&mut tools.music_queue, true)] {
        let (music, host, player_music) = (music.clone(), host.clone(), player.clone());
        *target = Some(Arc::new(move |req: tools::MusicPlayRequest| {
            let (music, host, player_music) = (music.clone(), host.clone(), player_music.clone());
            Box::pin(async move {
                if !queue {
                    let _ = tokio::task::spawn_blocking(move || player_music.make_way_for_music()).await;
                }
                if req.shorts {
                    return music.play_youtube_shorts(&host, &req.query, queue).await;
                }
                music
                    .play_with_options(
                        &host,
                        &req.query,
                        music::MusicPlayOpts {
                            source: req.source.as_deref(),
                            account: req.account.as_deref(),
                            speaker: req.speaker.as_ref(),
                        },
                        queue,
                    )
                    .await
            })
        }));
    }
    tools.music_ctl = Some({
        let (music, host) = (music.clone(), host.clone());
        Arc::new(move |text| {
            let (music, host) = (music.clone(), host.clone());
            Box::pin(async move { music.control(&host, &text).await.unwrap_or_else(|| "Команда НЕ выполнена: музыка не играет или команда не распознана. Не говори, что выключил. Для паузы передай «пауза», для возобновления «продолжи», для следующего трека «дальше».".into()) })
        })
    });
    tools.music_fast = Some({
        let (music, host, store) = (music.clone(), host.clone(), store.clone());
        Arc::new(move |text| {
            let (music, host, store) = (music.clone(), host.clone(), store.clone());
            Box::pin(async move {
                match music.volume_action(&text) {
                    Some(speakervol::VolumeAction::Channel(change)) => {
                        return Some(change.reply(change.spoken(&store)));
                    }
                    Some(speakervol::VolumeAction::Step(d)) if music.phone.playing() => {
                        if !speakervol::claim_step(d) { return Some(String::new()); }
                        if let Some(step) = music.phone.volume_step(d).await {
                            return Some(step.reply());
                        }
                    }
                    _ => {}
                }
                music.control(&host, &text).await
            })
        })
    });
    tools.set_default_alarm_music = Some({
        let (music, host, store, data) = (music.clone(), host.clone(), store.clone(), f.data.clone());
        Arc::new(move || {
            let (music, host, store, data) = (music.clone(), host.clone(), store.clone(), data.clone());
            Box::pin(async move {
                music::set_current_track_as_default_alarm(&music, &host, &store, &data).await
            })
        })
    });
    tools.music_cancel = Some({
        let (music, host) = (music.clone(), host.clone());
        Arc::new(move || {
            let (music, host) = (music.clone(), host.clone());
            Box::pin(async move { music.cancel_loading(&host).await })
        })
    });
    let tools = Arc::new(tools);
    let home_tools = tools.clone();
    bluetooth::sync_settings(&store.get());
    #[cfg(unix)]
    {
        let mic_bt = mic.clone();
        bluetooth::spawn_supervisor(store.clone(), mic_bt);
        clock_sync::start();
    }
    let engine = engine::Engine::new(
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
        f.data.clone(),
        music.clone(),
        timers.clone(),
        bio.clone(),
        raw_mic,
    );
    #[cfg(unix)]
    speakervol::restore_saved_volume(&f.data, !store.with(|s| s.standalone_no_alice));
    tokio::spawn(speakervol::watch_panel_volume());
    #[cfg(unix)]
    if store.with(|s| s.standalone_no_alice) {
        led::clear_boot_ring();
        led::station_event("boot");
    }
    #[cfg(unix)]
    bluetooth::keep_name(store.clone());
    #[cfg(unix)]
    tokio::spawn(bluetooth::media::watch(Arc::downgrade(&engine)));
    #[cfg(unix)]
    speakervol::watch_night(store.clone(), engine.leds.clone());
    quasar_state::spawn(music.clone());
    let _ = engine_cell.set(Arc::downgrade(&engine));
    {
        let home = home::Home::open(f.data.clone());
        let (st_now, st_room) = (store.clone(), store.clone());
        let e_say = Arc::downgrade(&engine);
        let (m1, h1, m2, h2) = (music.clone(), host.clone(), music.clone(), host.clone());
        let cmd_tools = home_tools.clone();
        let (plugin_host, plugin_music) = (host.clone(), music.clone());
        let (ha_host, ha_store) = (host.clone(), store.clone());
        home.start(
            home::Hooks {
                rt: tokio::runtime::Handle::current(),
                now: Arc::new(move || st_now.with(|s| s.now())),
                say: Arc::new(move |text| {
                    if let Some(e) = e_say.upgrade() {
                        e.say_text(&text);
                    }
                }),
                music: Arc::new(move |q| {
                    let (m, h) = (m1.clone(), h1.clone());
                    Box::pin(async move { m.play_with_source(&h, &q, None, false).await })
                }),
                music_ctl: Arc::new(move |c| {
                    let (m, h) = (m2.clone(), h2.clone());
                    Box::pin(async move { m.control(&h, &c).await.unwrap_or_default() })
                }),
                command: Arc::new(move |text| {
                    let t = cmd_tools.clone();
                    Box::pin(async move { t.fast_smart_home(&text).await.map(|r| r.answer).unwrap_or_else(|| "команда не распознана".into()) })
                }),
                plugin: Arc::new(move |id, text| {
                    let (h, m) = (plugin_host.clone(), plugin_music.clone());
                    Box::pin(async move {
                        let state = h.scenario_command(&id, &text).await?;
                        if h.music_provider(&id).is_some() {
                            m.adopt_from_command(&h, &id, state).await;
                        }
                        Ok(())
                    })
                }),
                ha: Arc::new(move |args| {
                    let (h, config) = (ha_host.clone(), ha_store.with(|s| s.home_assistant.clone()));
                    Box::pin(async move {
                        let params = serde_json::json!({"op": "panel_control", "config": config, "args": args});
                        h.provider("homeassistant")?
                            .request("homeassistant", params, std::time::Duration::from_secs(20))
                            .await
                            .map(|_| ())
                    })
                }),
                volume: Arc::new(|level| {
                    if let Err(e) = crate::speakervol::set_alice_volume(level) {
                        log::warn!("сценарий: громкость {level}: {e}");
                    }
                }),
                room: Arc::new(move || st_room.with(|s| s.speaker_room.trim().to_string())),
            },
            store.with(|s| s.standalone_no_alice),
            store.with(|s| s.zigbee_enabled),
        );
    }
    {
        let st = store.clone();
        let e_weak = Arc::downgrade(&engine);
        let tm_ring = timers.clone();
        let e_prep = Arc::downgrade(&engine);
        timers.set_on_reminder(Box::new(move |item| {
            let e_prep = e_prep.clone();
            std::thread::Builder::new()
                .name("reminder-tts".into())
                .stack_size(512 * 1024)
                .spawn(move || {
                    if let Some(e) = e_prep.upgrade() {
                        e.prepare_reminder(&item);
                    }
                })
                .ok();
        }));
        let repeat_store = store.clone();
        timers.set_repeat_alarms(move || repeat_store.with(|s| s.alarm_repeat));
        timers.start(
            move || st.with(|s| s.now()),
            move |item| {
                log::info!("таймер/будильник сработал: {:?} «{}»", item.kind, item.label);
                let Some(e) = e_weak.upgrade() else { return };
                if item.kind == timers::Kind::Reminder {
                    e.remind(&item);
                    return;
                }
                while tm_ring.is_ringing() && e.talking() {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                if !tm_ring.is_ringing() {
                    return;
                }
                e.leds.set(led::Mode::Alarm);
                e.listen_during_ring(&item);
                let alarm_ramp = (item.kind == timers::Kind::Alarm).then(|| {
                    engine::AlarmRamp::start(
                        tm_ring.clone(),
                        item.effective_volume(),
                        item.fade_in_s,
                    )
                });
                let ramp_handle = alarm_ramp.as_ref().map(|r| r.handle());
                if item.kind == timers::Kind::Alarm {
                    let stream_url = if !item.stream_url.trim().is_empty() {
                        item.stream_url.clone()
                    } else if !crate::sounds::has_custom_alarm_sound_for(&e.data, Some(&item.id)) {
                        e.store.with(|s| s.alarm_stream_url.clone())
                    } else {
                        String::new()
                    };
                    if !stream_url.trim().is_empty()
                        && let Some(ramp) = ramp_handle.as_ref()
                        && e.play_alarm_stream(&stream_url, ramp)
                    {
                        if !e.talking() {
                            e.leds.set(led::Mode::Off);
                        }
                        return;
                    }
                }
                while tm_ring.is_ringing() {
                    if item.kind == timers::Kind::Alarm
                        && e.play_custom_alarm_for(Some(&item.id), ramp_handle.as_ref())
                    {
                        for _ in 0..5 {
                            if !tm_ring.is_ringing() {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(120));
                        }
                        continue;
                    }
                    e.play_timer_chime(ramp_handle.as_ref());
                    for _ in 0..8 {
                        if !tm_ring.is_ringing() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(120));
                    }
                }
                drop(alarm_ramp);
                if !e.talking() {
                    e.leds.set(led::Mode::Off);
                }
            },
        );
    }
    {
        // Отложенные действия выполняются молча, тем же путём, что и текстовая команда.
        let store_delayed = delayed::Delayed::open(f.data.join("delayed.json"));
        delayed::install(store_delayed.clone());
        let (st, tm, e) = (store.clone(), timers.clone(), Arc::downgrade(&engine));
        let rt = tokio::runtime::Handle::current();
        let report = move |label: String| {
            let at = st.with(|s| s.now()).timestamp().as_second() + 60;
            if let Err(e) = tm.try_add(timers::Kind::Reminder, at, 0, label, vec![]) {
                log::warn!("Отложенные действия: не удалось сообщить о пропуске: {e}");
            }
        };
        let st = store.clone();
        let failed = report.clone();
        delayed::start(
            store_delayed,
            move || st.with(|s| s.now()),
            move |action| {
                let Some(e) = e.upgrade() else { return };
                let failed = failed.clone();
                rt.spawn(async move {
                    log::info!("Отложенные действия: выполняю «{}»", action.command);
                    let error = match e.text_turn_reply(action.command.clone(), false, None).await {
                        Ok(answer) if delayed::looks_failed(&answer) => answer,
                        Ok(_) => return,
                        Err(error) => error,
                    };
                    log::warn!("Отложенные действия: «{}»: {error}", action.command);
                    failed(format!("не получилось {}", action.label()));
                });
            },
            report,
        );
    }
    {
        let e = Arc::downgrade(&engine);
        let e_mvol = Arc::downgrade(&engine);
        let e_scale = Arc::downgrade(&engine);
        let vol_store = store.clone();
        music::volume_loop(
            music.clone(),
            host.clone(),
            move || e.upgrade().is_some_and(|e| e.duck_plugin_music()),
            move || {
                let base = vol_store.with(|s| s.music_volume);
                e_mvol.upgrade().map_or(base, |e| e.alarm_music_volume(base))
            },
            move || e_scale.upgrade().map_or(1.0, |e| e.alarm_music_gain_scale()),
        );
        #[cfg(unix)]
        {
            let mut music_rx = music.playback_changes();
            let host_ev = engine.host.clone();
            tokio::spawn(async move {
                while music_rx.changed().await.is_ok() {
                    let playing = *music_rx.borrow_and_update();
                    host_ev.emit_event(json!({"type": "music.state", "playing": playing}));
                }
            });
        }
        let e = Arc::downgrade(&engine);
        let duck_store = store.clone();
        music::alice_duck_loop(
            music,
            move || e.upgrade().is_some_and(|e| e.ducks_music()),
            move || duck_store.with(|s| s.alice_duck),
        );
    }
    memory.set_summarizer(Some(engine.summarizer()));
    log::info!("запуск: включаю распознавание");
    engine.run(det);
    mic_stats::spawn_watch(store.clone());
    dns::init(store.clone(), f.data.clone());
    mp3_stream::set_room(store.with(|s|s.room_eq));
    tone::apply(&store);
    tone::watch(store.clone());
    log::info!("запуск: готовлю веб-панель");
    wake_prep::start(timers.clone(), store.clone(), host.clone(), engine.clone());
    let app = web::Web::new(store.clone(), host.clone(), proxy, f.data.clone(), engine, timers, bio);
    app.wifi_setup.spawn_boot_watchdog();
    maintenance::spawn(&app);
    watchdog::spawn(&app);
    #[cfg(target_os = "linux")]
    if matches!(hardware::station_model().id, "mini1" | "mini2") && buttons::mic_switch().is_none() {
        let device = app.clone();
        let _ = std::thread::Builder::new().name("mic-switch".into()).spawn(move || {
            let mut latch = buttons::CaptureLatch::default();
            let cut = device.data_dir.join("mic-adc-cut");
            let mut prev = 0;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(120));
                if !vqe_ctl::is_standalone_vqe() || device.engine.mic.is_external_override() { continue; }
                let Some(status) = vqe_ctl::status() else { continue };
                if status.frames == prev { continue; }
                if status.frames < prev { latch = buttons::CaptureLatch::default(); }
                prev = status.frames;
                let mic = &device.engine.mic;
                let muted = mic.is_muted();
                if muted && status.silent_ms >= 250 && cut.is_file() { latch.restore_cut(); }
                if let Some(next) = latch.observe(status.silent_ms, muted) {
                    if !next && (!cut.is_file() || buttons::mic_switch() == Some(true) || !status.muted) { continue; }
                    device.engine.set_mic_muted(next);
                    buttons::persist_mic_muted(&device.data_dir, None, next);
                    if next { let _ = crate::settings::write_atomic(&cut, b"1", 0o600); }
                    log::info!("Микрофон: аппаратное отключение входа {next}");
                }
            }
        });
    }
    #[cfg(unix)]
    {
        let app = app.clone();
        // Звонит будильник: касание «Алисы» ждёт, одно оно или двойное (выключить или отложить).
        let ringing = app.engine.clone();
        buttons::set_defer_action_tap(move || ringing.timers.is_ringing() || multiroom::follower_active());
        buttons::watch_actions(move |act| match act {
            // Mute and stopping a signal must remain available with the child lock.
            _ if app.store.with(|s| s.modes.lock_buttons)
                && !matches!(act, buttons::ButtonAction::MuteToggle | buttons::ButtonAction::MicSwitch(_))
                && !(app.engine.timers.is_ringing() && act == buttons::ButtonAction::PlayPause) => {},
            buttons::ButtonAction::PasswordReset => web::buttons_reset(&app),
            buttons::ButtonAction::WifiSetup => {
                let mgr = app.wifi_setup.clone();
                app.engine.rt.spawn(async move {
                    mgr.toggle_from_button().await;
                });
            }
            buttons::ButtonAction::MuteToggle | buttons::ButtonAction::MicSwitch(_) => {
                let current = app.engine.mic.is_muted();
                let hardware = if let buttons::ButtonAction::MicSwitch(value) = act {
                    Some(value)
                } else {
                    if app.engine.timers.is_ringing() {
                        app.engine.dismiss_timer_button("кнопка");
                    }
                    buttons::mic_switch()
                };
                let muted = buttons::mute_after_press(hardware, current);
                if current != muted {
                    app.engine.set_mic_muted(muted);
                    buttons::persist_mic_muted(&app.data_dir, hardware, muted);
                    log::info!("Микрофон {}", if muted { "выключен" } else { "включён" });
                }
            }
            buttons::ButtonAction::PlayPause => {
                if app.engine.timers.is_ringing() {
                    app.engine.dismiss_timer_button("кнопка");
                    return;
                }
                if multiroom::house::call_button(){return;}
                let rt = app.engine.rt.clone();
                let app = app.clone();
                rt.spawn(async move {
                    // Телефон по Bluetooth — как на наушниках; иначе музыка Джарвиса.
                    if multiroom::house::in_call(){return;}
                    if let Some(result) = app.engine.music.phone_command("toggle").await {
                        log::info!("кнопка: Bluetooth — {}", result.unwrap_or_else(|_| "команда не принята"));
                        return;
                    }
                    if multiroom::follower_active() {
                        app.engine.music.suppress_alice_button();
                        if multiroom::house::detach_follower_to_local().await {
                            log::info!("кнопка: ведомая колонка переведена в локальный режим");
                            return;
                        }
                    }
                    if !multiroom::house::in_call(){app.engine.music.pause_button(&app.plugins).await;}
                });
            }
            buttons::ButtonAction::VolumeUp | buttons::ButtonAction::VolumeDown => {
                if app.store.with(|s| s.standalone_no_alice)
                    || !speakervol::is_alice_available()
                    || buttons::media_grabbed()
                {
                    let delta = if act == buttons::ButtonAction::VolumeUp { 1 } else { -1 };
                    if app.engine.music.phone.playing() {
                        let e = app.engine.clone();
                        app.engine.rt.spawn(async move {
                            if let Some(step) = e.music.phone.volume_step(delta).await {
                                step.flash(&e.leds);
                            } else {
                                e.volume_step_feedback(speakervol::step_volume_fine(delta), delta);
                            }
                        });
                        return;
                    }
                    let next = speakervol::step_volume_fine(delta);
                    app.engine.volume_step_feedback(next, delta);
                } else {
                    speakervol::request_panel_volume();
                }
            }
            buttons::ButtonAction::RingScrub { offset, fresh, apply } => {
                static SCRUB_BASE: std::sync::Mutex<Option<f64>> = std::sync::Mutex::new(None);
                let mut base = SCRUB_BASE.lock().unwrap();
                if fresh || base.is_none() {
                    *base = Some(speakervol::current_fine_level());
                }
                let level = (base.unwrap() + offset).clamp(0.0, 10.0);
                drop(base);
                // Квантуем в целые проценты: дрожание сенсора кольца не качает шкалу.
                let level = ((level * 10.0).round() / 10.0).clamp(0.0, 10.0);
                if apply {
                    // Палец ведёт громкость: уровень следует за пальцем без задержки.
                    if let Err(e) = speakervol::set_volume_level_fine(level) {
                        log::info!("громкость: {e}");
                    }
                }
                app.engine.leds.volume_scrub(level);
            }
            buttons::ButtonAction::RingScrubEnd => {
                app.engine.leds.volume_scrub_end();
            }
            buttons::ButtonAction::NextTrack | buttons::ButtonAction::PrevTrack => {
                let forward = act == buttons::ButtonAction::NextTrack;
                let app = app.clone();
                let rt = app.engine.rt.clone();
                rt.spawn(async move {
                    let (op, args) = if forward { ("next", serde_json::Value::Null) } else { ("prev", serde_json::Value::Null) };
                    if multiroom::follower_active() && multiroom::house::forward_media(op).await {
                        return;
                    }
                    match app.engine.music.transport(&app.plugins, op, args).await {
                        Ok(()) => {
                            log::info!("кнопки: смах — {} трек", if forward { "следующий" } else { "предыдущий" })
                        }
                        Err(e) => log::info!("кнопки: смах {} — не переключилось: {e}", if forward { "вперёд" } else { "назад" }),
                    }
                });
            }
            buttons::ButtonAction::Listen => {
                let (scene, config) = app.store.with(|s| (s.double_tap_scene.clone(), s.home_assistant.clone()));
                let house = home::get().filter(|h| home::scenarios::has_double_tap(&h.scenarios()));
                let tap = double_tap_choice(app.engine.timers.ringing_is_alarm() && !app.engine.alarm_blocks_button(),
                    app.engine.timers.is_ringing(), house.is_some(), !scene.is_empty());
                if tap == DoubleTap::Snooze {
                    let _ = app.engine.snooze_alarm();
                    return;
                }
                if tap == DoubleTap::StopTimer {
                    app.engine.dismiss_timer_button("кнопка");
                    return;
                }
                if let (DoubleTap::Scenario, Some(h)) = (&tap, house) {
                    log::info!("кнопка: двойное касание — сценарий");
                    let ok = h.fire_event(home::scenarios::DOUBLE_TAP, 0);
                    if !ok {
                        app.engine.journal.note("кнопка", "двойное касание", "условия сценария сейчас не выполнены");
                    }
                    let engine = app.engine.clone();
                    app.engine.rt.spawn_blocking(move || {
                        engine.play_sound(if ok { sounds::Sound::TurnOn } else { sounds::Sound::Error });
                    });
                    return;
                }
                if tap == DoubleTap::Scene {
                    log::info!("кнопка: двойное касание — сцена {scene}");
                    let (engine, plugins) = (app.engine.clone(), app.plugins.clone());
                    app.engine.rt.spawn(async move {
                        let result = ha_scene::run(&plugins, &config, &scene).await;
                        if let Err(e) = &result {
                            log::info!("кнопка: сцена {scene}: {e}");
                            engine.journal.note("кнопка", "двойное касание", e);
                        }
                        let ok = result.is_ok();
                        let _ = tokio::task::spawn_blocking(move || {
                            engine.play_sound(if ok { sounds::Sound::TurnOn } else { sounds::Sound::Error });
                        }).await;
                    });
                    return;
                }
                log::info!("кнопка: двойное касание — слушаю без слова активации");
                let engine = app.engine.clone();
                let rt = engine.rt.clone();
                rt.spawn(async move { engine.trigger("двойное касание", 1.0) });
            }
            buttons::ButtonAction::Backlight => {
                let on = app.engine.leds.toggle_backlight();
                log::info!("кнопка: задняя подсветка {}", if on { "включена" } else { "выключена" });
            }
            buttons::ButtonAction::BluetoothPair => {
                let app = app.clone();
                std::thread::spawn(move || match bluetooth::enable_pairing(None) {
                    Ok(msg) => {
                        app.engine.leds.flash_bluetooth();
                        log::info!("bluetooth: {msg}");
                    }
                    Err(e) => log::info!("bluetooth: {e}"),
                });
            }
        });
    }
    tokio::spawn(counter::run(store.clone(), f.data.clone()));
    tokio::spawn(character_rotation::run(store.clone()));
    if let Err(e) = web::serve(app, &f.listen, f.listen_explicit).await {
        log::info!("веб-настройки: {e}");
        host.stop_all().await;
        std::process::exit(1);
    }
}
