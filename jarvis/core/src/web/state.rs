//! GET /api/state — всё, что панели нужно при открытии. Форма ответа та же, что у Go-версии.
//! То, что ещё не перенесено (плагины, музыка, ChatGPT), отдаётся пустым, но в той же форме.

use super::App;
use crate::{hardware, settings::Settings, version};
use axum::{Json, extract::State};
use serde_json::{Map, Value, json};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static VQE_STATUS_CACHE: OnceLock<Mutex<Option<(Instant, Option<crate::vqe_ctl::VqeStatus>)>>> = OnceLock::new();

async fn cached_vqe_status() -> Option<crate::vqe_ctl::VqeStatus> {
    let cache = VQE_STATUS_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((ts, ref st)) = *guard
        && ts.elapsed() < Duration::from_secs(3)
    {
        return st.clone();
    }
    let st = tokio::task::spawn_blocking(crate::vqe_ctl::status).await.ok().flatten();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), st.clone()));
    }
    st
}

pub(super) fn catalog() -> &'static Map<String, Value> {
    static C: OnceLock<Map<String, Value>> = OnceLock::new();
    C.get_or_init(|| serde_json::from_str(include_str!("../catalog.json")).expect("catalog.json"))
}

pub fn mask(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    if s.len() <= 8 {
        return "задан".into();
    }
    format!("задан, …{}", s.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<String>())
}

fn key_tail(k: &str) -> String {
    if k.len() <= 8 { "…".into() } else { format!("…{}", k.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<String>()) }
}

/// Сетевые подключения и «через VPN» по умолчанию (как netServices в Go).
pub const NET_SERVICES: &[(&str, &str, bool)] = &[
    ("chatgpt", "Подписка ChatGPT", true),
    ("openai", "OpenAI", true),
    ("gemini", "Google Gemini", true),
    ("grok", "xAI Grok", true),
    ("elevenlabs", "ElevenLabs", true),
    ("youtube", "YouTube", false),
    ("xiaomi", "Xiaomi Home", false),
    ("smartlife", "Smart Life", false),
    ("gdrive", "Google Диск", false),
    ("yandex", "Яндекс", false),
    ("plugins", "Плагины", false),
];

pub fn use_vpn(s: &Settings, svc: &str) -> bool {
    if let Some(v) = s.vpn.get(svc) {
        return *v;
    }
    if svc == "yandex" {
        return s.proxy_yandex;
    }
    if svc.starts_with("plugin:") {
        return use_vpn(s, "plugins");
    }
    NET_SERVICES.iter().find(|n| n.0 == svc).is_none_or(|n| n.2)
}

/// Разбор ссылки vless:// / socks5:// / http:// / https:// — только для показа, без учётных данных.
pub(crate) fn vless_view(link: &str) -> Value {
    let trimmed = link.trim();
    let mut v = json!({"set": !trimmed.is_empty(), "error": Value::Null});
    if trimmed.lines().any(|s| s.trim().trim_start_matches('\u{feff}').eq_ignore_ascii_case("[Interface]")) {
        return json!({"set":true,"name":"WireGuard","network":"udp","security":"WireGuard"});
    }
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && val.get("type").and_then(Value::as_str) == Some("balancer")
    {
        let name = val
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Автовыбор");
        let count = val.get("primary").and_then(Value::as_array).map_or(0, Vec::len)
            + val.get("fallback").and_then(Value::as_array).map_or(0, Vec::len);
        return json!({
            "set": true,
            "name": name,
            "host": format!("{count} серв."),
            "port": 0,
            "network": "balancer",
            "security": "auto",
            "sni": "",
            "candidates": count,
            "error": Value::Null,
        });
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else { return v };
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "vless" | "hysteria2" | "hy2" | "socks5" | "socks5h" | "http" | "https") {
        return v;
    }
    let (rest, name) = rest.split_once('#').unwrap_or((rest, ""));
    let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
    let authority = addr.split('/').next().unwrap_or(addr);
    let (userinfo, hostport) = authority.rsplit_once('@').map_or(("", authority), |x| x);
    let has_userinfo = !userinfo.is_empty();
    let (host, port_str) = if let Some(after_open) = hostport.strip_prefix('[') {
        if let Some((ip, rest_port)) = after_open.split_once(']') {
            (ip, rest_port.strip_prefix(':').unwrap_or(""))
        } else {
            (hostport, "")
        }
    } else if let Some((h, p)) = hostport.rsplit_once(':') {
        (h, p)
    } else {
        (hostport, "")
    };
    let q = |k: &str| {
        query.split('&').filter_map(|kv| kv.split_once('=')).find(|(a, _)| *a == k).map(|(_, b)| pct(b)).unwrap_or_default()
    };
    let parse_port = |default_port: Option<u16>| {
        if port_str.is_empty() && let Some(p) = default_port {
            return Value::from(p);
        }
        port_str.parse::<u16>().map(Value::from).unwrap_or_else(|_| Value::from(port_str))
    };
    let (port_val, network, security, sni) = match scheme.as_str() {
        "vless" => (parse_port(None), q("type"), q("security"), q("sni")),
        "hysteria2" | "hy2" => (
            parse_port(Some(443)),
            "hysteria2".into(),
            "tls".into(),
            {
                let s = q("sni");
                if s.is_empty() { q("peer") } else { s }
            },
        ),
        "socks5" | "socks5h" => (
            parse_port(None),
            "socks5".into(),
            if has_userinfo { "auth" } else { "none" }.into(),
            String::new(),
        ),
        "http" => (
            parse_port(Some(80)),
            "http".into(),
            if has_userinfo { "auth" } else { "none" }.into(),
            String::new(),
        ),
        "https" => (
            parse_port(Some(443)),
            "https".into(),
            "tls".into(),
            {
                let s = q("sni");
                if s.is_empty() { q("peer") } else { s }
            },
        ),
        _ => unreachable!(),
    };
    let o = v.as_object_mut().unwrap();
    o.insert("name".into(), pct(name).into());
    o.insert("host".into(), host.trim_matches(['[', ']']).into());
    o.insert("port".into(), port_val);
    o.insert("network".into(), network.into());
    o.insert("security".into(), security.into());
    o.insert("sni".into(), sni.into());
    v
}

pub(crate) fn pct(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Ok(x) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    out.push(x);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into()
}

pub fn memory_state(s: &Settings, host: &crate::plugins::Host) -> Value {
    let has = |p: &str| crate::llm::memory_available(host, s, p);
    let candidates = crate::llm::memory_candidates(host, s);
    let active = candidates.first().copied();
    let backend = catalog().get("backend_models").cloned().unwrap_or(json!([]));
    let mut available = json!({"chatgpt": has("chatgpt"), "gemini": has("gemini"), "openai": has("openai")});
    let mut models = json!({"chatgpt": backend, "gemini": [crate::llm::GEMINI_TEXT_MODEL], "openai": backend});
    let plugins = host.text_plugins();
    for plugin in &plugins {
        if let Some(id) = plugin["id"].as_str() {
            let key = format!("plugin:{id}");
            available[&key] = json!(true);
            if plugin["models"].is_array() {
                models[&key] = plugin["models"].clone();
            }
        }
    }
    json!({
        "separate": s.memory.separate, "people": s.memory.people, "off": s.memory.off, "provider": s.memory.provider, "model": s.memory.model,
        "has": available, "models": models, "plugins": plugins,
        "candidates": candidates,
        "active": active, "active_model": active.map(|provider| crate::llm::memory_model(s, provider)),
    })
}

pub async fn state(
    State(app): State<App>,
    https_ext: Option<axum::Extension<super::tls::IsHttps>>,
) -> Json<Value> {
    let active_https = https_ext.is_some_and(|e| e.0.0);
    let (xiaomi,smartlife)=tokio::join!(
        super::home_vendor::state(&app,"xiaomi"),
        super::home_vendor::state(&app,"smartlife")
    );
    let chatgpt_login=match app.plugins.provider("chatgpt"){
        Ok(provider)=>provider.request("login.status",Value::Null,std::time::Duration::from_secs(1)).await.unwrap_or(Value::Null),
        Err(_)=>Value::Null,
    };
    let s = app.store.get();
    let model = hardware::station_model();
    let vol_pair = tokio::task::spawn_blocking(super::vol_pair).await.unwrap_or((-1, -1));
    let now = jiff::Timestamp::now().as_second();
    let eleven: Vec<Value> = s
        .eleven_keys
        .iter()
        .map(|k| {
            let mut m = json!({"tail": key_tail(&k.key), "active": k.key == s.elevenlabs_key});
            if k.until != 0 && now < k.until {
                m["until"] = k.until.into();
                m["why"] = k.why.clone().into();
            }
            m
        })
        .collect();
    let tz = app.store.timezone();
    let active_profile = s.active_profile();
    let gemini_profile = if active_profile.engine == "gemini" {
        active_profile.clone()
    } else {
        s.profiles
            .iter()
            .find(|p| p.engine == "gemini")
            .cloned()
            .unwrap_or_else(|| active_profile.clone())
    };
    let checked_gemini_models = crate::gemini_pool::selected_live_models(&gemini_profile);
    let catalog_gemini_models: Vec<(String, String)> = catalog()
        .get("gemini_model_info")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("id")?.as_str()?.to_string();
                    let name = item.get("name").and_then(Value::as_str).unwrap_or(&id).to_string();
                    Some((id, name))
                })
                .collect()
        })
        .unwrap_or_default();
    let gemini_list = crate::gemini_pool::effective_keys(&s.gemini_keys, &s.gemini_key);
    let gemini: Value = if gemini_list.is_empty() {
        Value::Null
    } else {
        Value::Array(app.engine.gemini_pool.snapshot(
            &gemini_list,
            &s.gemini_key,
            &checked_gemini_models,
            &catalog_gemini_models,
            &tz,
        ))
    };
    let gemini_pool_summary = app.engine.gemini_pool.pool_summary(
        &gemini_list,
        &s.gemini_key,
        &checked_gemini_models,
        &catalog_gemini_models,
        &tz,
    );
    let mut vpn: Map<String, Value> = NET_SERVICES.iter().map(|n| (n.0.to_string(), use_vpn(&s, n.0).into())).collect();
    let net_plugins = app.plugins.network_plugins();
    for (pid, _) in &net_plugins {
        let key = format!("plugin:{pid}");
        vpn.insert(key.clone(), use_vpn(&s, &key).into());
    }
    for (k, &v) in &s.vpn {
        if k.starts_with("plugin:") && !vpn.contains_key(k) {
            vpn.insert(k.clone(), v.into());
        }
    }
    let mut night = s.night.clone();
    night.fill();
    let ha = &s.home_assistant;
    let mut vless = vless_view(&s.vless);
    let (info, verr) = app.proxy.status();
    if app.proxy.removed() {
        vless["plugin_removed"] = true.into();
    }
    if !verr.is_empty() {
        vless["error"] = verr.into();
    }
    if let Some(Value::Object(i)) = info {
        for k in ["name", "host", "port", "network", "security", "sni", "tcp_tunnel_health", "handshake"] {
            if let Some(v) = i.get(k) {
                vless[k] = v.clone();
            }
        }
    }
    let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let wake_training = app.plugins.wake_training();
    let training_records = wake_training;
    let wake_word = if wake_training { app.engine.listener.phrase() } else { crate::wake_profiles::DEFAULT_PHRASE.into() };
    let vqe_st = if crate::vqe_ctl::is_standalone_vqe() { cached_vqe_status().await } else { None };
    let vqe_active = vqe_st.is_some();
    // После сбоя VQE могут отсутствовать оба процесса. Перезагрузка нужна лишь при конфликте режимов.
    let alice_running = !vqe_active && crate::alice::voice_daemon_running();
    let mut yandex_music = super::music::yandex_music_state(&app).await;
    yandex_music["login"] = super::yandex_login::status();
    let active_link = s.vless.trim();
    let vpn_subscriptions: Vec<Value> = s
        .vpn_subscriptions
        .iter()
        .map(|sub| crate::vpn_sub::subscription_view(sub, active_link))
        .collect();
    let (voice_profile, voice_level) = s.voice_volume_target(app.store.dialog_profile_id().as_deref());
    let mut out = json!({
        "version": version(),
        "home_plugin": match app.plugins.provider("homeassistant") {
            Ok(_) => json!({"available": true}),
            Err(e) => json!({"available": false, "error": e}),
        },
        "voice_volume_set": voice_level, "voice_volume_profile": voice_profile,
        "profiles": s.profiles, "active": s.active, "last_profile": app.engine.last_profile(), "prompts": s.prompts, "live_voices": s.live_voices,
        "character_rotation": s.character_rotation, "character_rotation_time": s.character_rotation_time,
        "keys": {"openai": mask(&s.openai_key), "gemini": mask(&s.gemini_key), "grok": mask(&s.grok_key),
                 "elevenlabs": mask(&s.elevenlabs_key), "yandex": mask(&s.yandex_token)},
        "eleven_keys": eleven, "gemini_keys": gemini, "gemini_pool": gemini_pool_summary, "vpn": vpn,
        "chatgpt": {"accounts": crate::chatgpt_accounts::summary(&s)["accounts"], "active_id": s.chatgpt_active, "auto_switch":s.chatgpt_auto_switch, "signed_in": crate::settings::has_all(&s.chatgpt, &["refresh", "account"]),
                    "plan": str_of(&s.chatgpt, "plan"), "email": str_of(&s.chatgpt, "email"),
                    "login": chatgpt_login, "chat": super::memory::chat_state(&app), "memory": memory_state(&s,&app.plugins), "limited_until": crate::chatgpt::LIMITED_UNTIL.load(std::sync::atomic::Ordering::Relaxed)},
        "vless": vless,
        "vpn_subscriptions": vpn_subscriptions,
        "vpn_auto_switch": s.vpn_auto_switch,
        "chatgpt_voice_transport": s.chatgpt_voice_transport,
        "youtube": super::music::youtube_state(&app).await,
        "yandex_music": yandex_music,
        "bio": app.bio.list_view(),
        "home_assistant": {
            "url": str_of(ha, "url"),
            "configured": crate::settings::has_all(ha, &["url", "token"]),
            "insecure_tls": ha.get("insecure_tls").and_then(Value::as_bool).unwrap_or(false),
            "rooms": ha.get("rooms").cloned().unwrap_or(Value::Null),
            "default_vacuum": str_of(ha, "default_vacuum"),
            "exclude_entities": ha.get("exclude_entities").cloned().unwrap_or(Value::Null),
            "aliases": ha.get("aliases").cloned().unwrap_or(Value::Null),
            "bridge_token_set": !s.ha_bridge_token.is_empty(),
            "bridge_token_tail": mask(&s.ha_bridge_token),
        },
        "xiaomi": xiaomi,
        "smartlife": smartlife,
        "rooms": Value::Null,
        "update_available": app.updater.available(),
        "speaker": {"model": model.name, "model_id": model.id, "battery_percent": hardware::battery_percent(model.id), "charger_connected": hardware::charger_connected(), "mic": app.engine.mic.online(), "mic_why": app.engine.mic.why(), "leds": app.engine.leds.available(),
                    "music_lighting": app.engine.leds.music_available(), "display_animation": app.engine.leds.display_available(),
                    "clock_display": app.engine.leds.clock_display_available(),
                    "lamps": !app.engine.leds.lamps().is_empty(),
                    "led_patterns": app.engine.leds.system_patterns(),
                    "muted": app.engine.mic.is_muted(),
                    "barge_in_paused_until": app.engine.own_voice.paused(crate::own_voice::unix_now()),
                    "mics": crate::mic_stats::health(),
                    "local_domain": app.mdns.active_domain(),
                    "panel_port": app.mdns.panel_port(),
                    "wake_model": app.engine.listener.ready.load(std::sync::atomic::Ordering::Relaxed), "talking": app.engine.talking(), "uptime_s": app.started.elapsed().as_secs(), "volume": vol_pair.0, "volume_pct": vol_pair.1},
        "settings": {"classic_native_vad":s.classic_native_vad, "log_stt_text":s.log_stt_text, "wake_enabled": s.wake_enabled, "wake_interrupt": s.wake_interrupt, "voice_barge_in": s.voice_barge_in, "ignore_mentions": s.ignore_mentions, "keep_assistant": s.keep_assistant, "whisper_reply": s.whisper_reply, "chat_quiet_min": s.chat_quiet_min, "end_chime": s.end_chime, "wake_reply_enabled": s.wake_reply_enabled, "wake_reply_instant": s.wake_reply_instant, "wake_reply_sound": &s.wake_reply_sound, "voice_error_alice": s.voice_error_alice, "wake_word": wake_word, "wake_training": wake_training, "training_records": training_records, "wake_profile": if wake_training { &s.wake_profile } else { "" }, "wake_sensitivity": s.wake_sensitivity, "mic_boost_db": s.mic_boost_db,
                     "mic_gain_db": s.mic_gain_db, "echo_raw_mic": s.echo_raw_mic, "alice_wake_channels": s.alice_wake_channels, "alice_deaf": s.alice_deaf, "smart_volume": s.smart_volume, "smart_speaker_volume": s.smart_speaker_volume, "music_eq": s.music_eq, "room_eq":s.room_eq, "sound": crate::settings::SoundSettings { bands: Some(s.eq_bands()), ..s.sound.clone() }, "eq_presets": crate::tone::READY.map(|(name, bands, _)| json!([name, bands])), "wake_check": s.wake_check, "wake_cloud_check": s.wake_cloud_check, "follow_up_s": s.follow_up_s, "city": s.city,
                     "context": &s.context,
                     "timezone": s.timezone, "volume": s.volume, "music_volume": s.music_volume, "alice_duck": s.alice_duck, "alice_duck_db": s.alice_duck_db, "stop_pauses_music": s.stop_pauses_music, "lan_only": s.lan_only, "backup_include_sensitive": s.backup_include_sensitive, "home_via": s.home_via,
                     "home_use": s.home_use_state(), "speaker_room": s.speaker_room, "double_tap_scene": &s.double_tap_scene, "alarm_prep": &s.alarm_prep, "local_domain": &s.local_domain, "dns_servers": &s.dns_servers, "dns_mode": crate::dns::Mode::effective(&s.dns_mode, &s.dns_servers).as_str(), "led": s.led, "train_mode": s.train_mode,
                     "language": s.language, "night": night, "lamp_schedule": &s.lamp_schedule, "modes": s.modes, "dnd_now": s.dnd(), "night_now": s.is_night(), "radio": !s.radio_off,
                     "standalone_no_alice": s.standalone_no_alice, "zigbee_enabled": s.zigbee_enabled, "native_timers": s.native_timers,
                     "alarm_button_only": s.alarm_button_only, "alarm_repeat": s.alarm_repeat, "reminder_repeat": s.reminder_repeat, "maintenance": s.maintenance, "watchdog": s.watchdog, "music_source": s.music_source,
                     "offline_home_commands": s.offline_home_commands,
                     "standalone_idle_save": s.standalone_idle_save,
                     "bio_thresholds": &s.bio_thresholds, "gemini_voice_likes": &s.gemini_voice_likes, "gemini_tts_stream_allowed": s.gemini_tts_stream_allowed, "counteractivation_enabled": s.counteractivation_enabled,
                     "onboarded": s.onboarded},
        "panel": &s.panel,
        "standalone": {"alice_deaf": crate::alice::deaf_support(std::path::Path::new("/tmp/jarvisd/mic.sock")), "vqe_socket": vqe_active, "alice_running": alice_running,
                       "vqe_fallback_raw": vqe_st.as_ref().is_some_and(|st| st.fallback_raw),
                       "vqe_preset": vqe_st.as_ref().map(|st| st.preset.as_str()).filter(|p| !p.is_empty()),
                       "reboot_required": if s.standalone_no_alice { alice_running } else { vqe_active },
                       "bio_available": app.bio.available(), "timers_ringing": app.timers.is_ringing(),
                       "alarm_sound": super::standalone::default_alarm_sound_json(&app),
                       "offline_commands_available": app.engine.offline_commands_available(),
                       "rnnt_available": crate::rnnt::available(),
                       "alice_confirmations_available": crate::sounds::has_alice_confirmation(),
                       "names": s.names_mode(),
                       "alice_word_free": crate::engine::Engine::alice_word_free(),
                       "alice_wake_available": app.engine.alice_wake_available(),
                       "yandex_wake_available": app.engine.yandex_wake_available()},
        "wake_profiles": crate::wake_profiles::list(&app.data_dir),
        "wake_replies": app.engine.wake_reply_status(),
        "initial_audio": app.engine.initial_audio_diag(),
        "plugin_wakes": app.plugins.wake_choices(|phrase| app.engine.plugin_word_available(phrase)),
        "spotcmd_available": app.data_dir.join("spotcmd").is_file(),
        "plugins": app.plugins.summary(),
        "vpn_plugins": net_plugins.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "providers": app.plugins.service_providers(),
        "music_providers": app.plugins.music_providers().iter().map(|p| json!({"id": p.id, "name": p.name, "ready": p.ready})).collect::<Vec<_>>(),
        "text_plugins": app.plugins.text_plugins(),
        "stt_plugins": app.plugins.stt_plugins(),
        "tts_plugins": app.plugins.tts_plugins(),
        "realtime_plugins": app.plugins.realtime_plugins(),
        "repo": crate::PLUGINS_REPO,
        "https": app.tls.info(&s, active_https),
        "security": super::remote_access::checks(&app.data_dir).await,
    });
    out["dns"] = crate::dns::info(&app.data_dir);
    let o = out.as_object_mut().unwrap();
    for (k, v) in catalog() {
        o.insert(k.clone(), v.clone());
    }
    Json(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_like_go() {
        assert_eq!(mask(""), "");
        assert_eq!(mask("short"), "задан");
        assert_eq!(mask("key-1234567890abcd"), "задан, …abcd");
    }

    #[test]
    fn wireguard_snapshot_does_not_expose_config() {
        let v = vless_view("# client\n[Interface]\nPrivateKey = private-value\n[Peer]\nEndpoint = hidden.example:555");
        assert_eq!(v["security"], "WireGuard");
        let text = v.to_string();
        assert!(!text.contains("private-value") && !text.contains("hidden.example"));
    }

    #[test]
    fn parses_vless_for_display() {
        let v = vless_view("vless://id@example.org:443?type=tcp&security=reality&sni=a.b#%D0%94%D0%BE%D0%BC");
        assert_eq!(v["host"], "example.org");
        assert_eq!(v["port"], 443);
        assert_eq!(v["security"], "reality");
        assert_eq!(v["name"], "Дом");

        let s = vless_view("socks5h://user:secret@[::1]:1080#LAN");
        assert_eq!(s["host"], "::1");
        assert_eq!(s["port"], 1080);
        assert_eq!(s["network"], "socks5");
        assert_eq!(s["security"], "auth");
        assert_eq!(s["name"], "LAN");
        assert!(!s.to_string().contains("secret"));

        let h = vless_view("http://proxy.local");
        assert_eq!(h["host"], "proxy.local");
        assert_eq!(h["port"], 80);
        assert_eq!(h["network"], "http");
        assert_eq!(h["security"], "none");

        let hs = vless_view("https://u:p@tls-proxy.example?sni=edge.example");
        assert_eq!(hs["host"], "tls-proxy.example");
        assert_eq!(hs["port"], 443);
        assert_eq!(hs["network"], "https");
        assert_eq!(hs["security"], "tls");
        assert_eq!(hs["sni"], "edge.example");
        assert!(!hs.to_string().contains(":p@"));
    }
}
