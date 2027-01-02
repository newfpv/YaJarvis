//! Общие настройки панели. Учётные записи и протоколы подключений остаются у модулей.
use super::{App, bad, ok, reply};
use crate::settings::{ALICE_DUCK_DB, MAX_TRAIN_LIMIT_MB, MIC_BOOST_DB, MIC_GAIN_DB, Profile, Prompt, Settings};
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::Response,
};
use serde_json::{Value, json};
use std::collections::HashMap;

fn invalid(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::other(msg.into())
}
fn timezone(s: &str) -> Result<(), std::io::Error> {
    jiff::tz::TimeZone::get(s)
        .map(|_| ())
        .map_err(|_| invalid("Неизвестный часовой пояс"))
}
fn color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}
fn led(l: &mut crate::settings::LedSettings) -> Result<(), std::io::Error> {
    l.brightness = l.brightness.clamp(5, 100);
    l.music_brightness = l.music_brightness.clamp(5, 100);
    l.music_sensitivity = l.music_sensitivity.clamp(10, 100);
    l.music_smoothness = l.music_smoothness.clamp(0, 100);
    if [&l.listening, &l.thinking, &l.speaking]
        .iter()
        .any(|c| !color(c))
    {
        return Err(invalid("Цвет подсветки — #rrggbb"));
    }
    if !l.style.is_empty() && !crate::settings::LED_STYLES.contains(&l.style.as_str()) {
        return Err(invalid("Неизвестный стиль подсветки"));
    }
    Ok(())
}

fn patch_settings(s: &mut Settings, v: &Value) -> Result<(), std::io::Error> {
    patch_settings_for(s, v, crate::hardware::station_model().id)
}

fn patch_settings_for(s: &mut Settings, v: &Value, model: &str) -> Result<(), std::io::Error> {
    let input = v
        .as_object()
        .ok_or_else(|| invalid("Нужен объект настроек"))?;
    const ALLOWED: &[&str] = &[
        "wake_enabled",
        "wake_interrupt",
        "voice_barge_in",
        "log_stt_text",
        "classic_native_vad",
        "ignore_mentions",
        "keep_assistant",
        "whisper_reply",
        "character_rotation",
        "character_rotation_time",
        "end_chime",
        "wake_reply_enabled",
        "wake_reply_instant",
        "wake_reply_sound",
        "voice_error_alice",
        "wake_check",
        "wake_cloud_check",
        "vpn",
        "vpn_auto_switch",
        "chatgpt_voice_transport",
        "wake_sensitivity",
        "mic_boost_db",
        "mic_gain_db",
        "echo_raw_mic",
        "alice_wake_channels",
        "alice_deaf",
        "names",
        "smart_volume",
        "smart_speaker_volume",
        "music_eq",
        "room_eq",
        "sound",
        "memory",
        "context",
        "follow_up_s",
        "chat_quiet_min",
        "city",
        "timezone",
        "volume",
        "music_volume",
        "alice_duck",
        "alice_duck_db",
        "stop_pauses_music",
        "lan_only",
        "home_via",
        "home_use",
        "speaker_room",
        "double_tap_scene",
        "alarm_prep",
        "local_domain",
        "dns_servers",
        "dns_mode",
        "dev_mode",
        "language",
        "led",
        "train_mode",
        "train_voice_review",
        "train_limit_mb",
        "night",
        "lamp_schedule",
        "modes",
        "radio",
        "standalone_no_alice",
        "zigbee_enabled",
        "native_timers",
        "alarm_button_only",
        "alarm_repeat",
        "reminder_repeat",
        "maintenance",
        "watchdog",
        "backup_include_sensitive",
        "music_source",
        "offline_home_commands",
        "standalone_idle_save",
        "bio_thresholds",
        "counteractivation_enabled",
        "gemini_voice_likes",
        "gemini_tts_stream_allowed",
        "bt_name",
        "bt_mode",
        "bt_codec_quality",
        "bt_auto_connect",
        "bt_active_mac",
        "bt_route_mic",
        "bt_route_voice",
        "bt_route_music",
        "bt_route_sounds",
    ];
    let mut out = serde_json::to_value(&*s)?;
    let mut names = None;
    for (k, v) in input {
        if !ALLOWED.contains(&k.as_str()) {
            return Err(invalid(format!("Неизвестная общая настройка: {k}")));
        }
        if v.is_null() {
            return Err(invalid(format!("Пустое значение: {k}")));
        }
        if k == "names" {
            names = Some(v.as_str().ok_or_else(|| invalid("Выберите, кто на что отзывается"))?);
        } else if k == "dns_servers" {
            let text = v
                .as_str()
                .ok_or_else(|| invalid("DNS-серверы должны быть строкой"))?;
            out[k] = json!(crate::dns::normalize_text(text).map_err(invalid)?);
        } else if k == "dns_mode" {
            let mode = v.as_str().ok_or_else(|| invalid("Режим DNS должен быть строкой"))?.trim().to_ascii_lowercase();
            if !["", "auto", "dhcp", "custom"].contains(&mode.as_str()) {
                return Err(invalid("Неизвестный режим DNS"));
            }
            out[k] = json!(mode);
        } else if k == "zigbee_enabled" {
            let on = v
                .as_bool()
                .ok_or_else(|| invalid("zigbee_enabled должен быть true/false"))?;
            out[k] = on.into();
        } else if k == "radio" {
            out["radio_off"] = (!v
                .as_bool()
                .ok_or_else(|| invalid("radio должен быть true/false"))?)
            .into();
        } else if k == "bio_thresholds" {
            let map = v.as_object().ok_or_else(|| invalid("Ожидались пороги голоса по ассистентам"))?;
            for (id, value) in map {
                if !s.profiles.iter().any(|p| &p.id == id) {
                    return Err(invalid("Ассистент не найден"));
                }
                let min = crate::bio::threshold_min();
                if !value.as_f64().is_some_and(|x| (min..=100.0).contains(&x)) {
                    return Err(invalid(format!("Порог голоса — от {} до 100", min as i64)));
                }
                out[k][id] = value.clone();
            }
        } else if ["vpn", "home_use"].contains(&k.as_str()) {
            let map = v
                .as_object()
                .ok_or_else(|| invalid("Ожидался объект переключателей"))?;
            if !out[k].is_object() {
                out[k] = json!({});
            }
            for (name, on) in map {
                if !on.is_boolean() {
                    return Err(invalid("Переключатель должен быть true/false"));
                }
                if k == "home_use"
                    && ![
                        "yandex",
                        "alice",
                        "yandexmusic",
                        "homeassistant",
                        "xiaomi",
                        "smartlife",
                    ]
                    .contains(&name.as_str())
                {
                    return Err(invalid("Неизвестный способ управления домом"));
                }
                if k == "vpn"
                    && !super::state::NET_SERVICES.iter().any(|n| n.0 == name)
                    && !name.strip_prefix("plugin:").is_some_and(crate::plugins::valid_id)
                {
                    return Err(invalid("Неизвестное сетевое подключение"));
                }
                out[k][name] = on.clone();
            }
        } else if ["modes", "night", "memory", "alarm_prep", "sound"].contains(&k.as_str()) && v.is_object() && out[k].is_object() {
            // Меняем только присланное. Вкладка, открытая с утра, иначе вернула бы всё, что с тех пор
            // поменяли голосом: «не беспокоить», ночной режим, яркость часов.
            for (name, value) in v.as_object().into_iter().flatten() {
                out[k][name] = value.clone();
            }
        } else if k == "lamp_schedule" {
            // Меняем только присланное, как у ночного режима.
            let obj = v.as_object().ok_or_else(|| invalid("Ожидался объект расписания ночника"))?;
            for (name, value) in obj {
                let value = match name.as_str() {
                    "enabled" => value.as_bool().map(Value::from),
                    "lamp" => value.as_str().and_then(crate::led_scene::Lamp::parse).map(|l| l.id().into()),
                    "from" | "to" => value.as_str().filter(|t| crate::settings::hhmm(t).is_some()).map(|t| t.trim().into()),
                    _ => return Err(invalid(format!("Неизвестное поле расписания ночника: {name}"))),
                };
                out[k][name] = value.ok_or_else(|| invalid(format!("lamp_schedule.{name}: enabled — true/false, lamp — night, lava или candle, время — ЧЧ:ММ")))?;
            }
        } else if k == "led" {
            let obj = v.as_object().ok_or_else(|| invalid("Ожидался объект led"))?;
            let mut updated = false;
            for key in ["enabled", "music", "eyes", "mini2_eyes", "moods", "auto_brightness", "alice_animations"] {
                if let Some(value) = obj.get(key) {
                    let enabled = value.as_bool().ok_or_else(|| invalid(format!("led.{key} должен быть true/false")))?;
                    out[k][key] = enabled.into();
                    updated = true;
                }
            }
            if let Some(value) = obj.get("eye_style") {
                let value = value.as_str().filter(|v| crate::settings::EYE_STYLES.contains(v))
                    .ok_or_else(|| invalid("Глаза — small, big или wave"))?;
                out[k]["eye_style"] = value.into();
                updated = true;
            }
            if let Some(st) = obj.get("style") {
                let style = st.as_str().ok_or_else(|| invalid("led.style должен быть строкой"))?.trim();
                if !style.is_empty() && !crate::settings::LED_STYLES.contains(&style) {
                    return Err(invalid("Неизвестный стиль подсветки"));
                }
                out[k]["style"] = style.into();
                updated = true;
            }
            if let Some(mode) = obj.get("music_mode") {
                let mode: crate::settings::MusicLedMode = serde_json::from_value(mode.clone())
                    .map_err(|_| invalid("Неизвестный режим подсветки музыки"))?;
                out[k]["music_mode"] = json!(mode);
                updated = true;
            }
            if let Some(value) = obj.get("music_color") {
                let value = value.as_str().filter(|v| color(v))
                    .ok_or_else(|| invalid("Цвет подсветки музыки — #rrggbb"))?;
                out[k]["music_color"] = value.into();
                updated = true;
            }
            if let Some(value) = obj.get("brightness") {
                let value = value.as_i64().filter(|v| (5..=100).contains(v))
                    .ok_or_else(|| invalid("Яркость кольца — от 5 до 100"))?;
                out[k]["brightness"] = value.into();
                updated = true;
            }
            if let Some(value) = obj.get("music_brightness") {
                let value = value.as_i64().filter(|v| (5..=100).contains(v))
                    .ok_or_else(|| invalid("Яркость подсветки музыки — от 5 до 100"))?;
                out[k]["music_brightness"] = value.into();
                updated = true;
            }
            if let Some(value) = obj.get("music_sensitivity") {
                let value = value.as_i64().filter(|v| (10..=100).contains(v))
                    .ok_or_else(|| invalid("Чувствительность подсветки музыки — от 10 до 100"))?;
                out[k]["music_sensitivity"] = value.into();
                updated = true;
            }
            if let Some(value) = obj.get("music_smoothness") {
                let value = value.as_i64().filter(|v| (0..=100).contains(v))
                    .ok_or_else(|| invalid("Плавность подсветки музыки — от 0 до 100"))?;
                out[k]["music_smoothness"] = value.into();
                updated = true;
            }
            if let Some(value) = obj.get("alice_preset") {
                let preset: crate::settings::AliceSpectrum = serde_json::from_value(value.clone())
                    .map_err(|_| invalid("Неизвестный эффект подсветки Алисы"))?;
                out[k]["alice_preset"] = json!(preset);
                updated = true;
            }
            if let Some(value) = obj.get("brightness_calibration") {
                let calibration: crate::settings::BrightnessCalibration = if value.is_null() {
                    Default::default()
                } else {
                    serde_json::from_value(value.clone())
                        .map_err(|_| invalid("Калибровка яркости — объект {dark, bright} или null"))?
                };
                if !calibration.valid() {
                    return Err(invalid("Светлая точка калибровки должна быть заметно выше тёмной: включите самое яркое обычное освещение комнаты и повторите замер"));
                }
                out[k]["brightness_calibration"] = json!(calibration);
                updated = true;
            }
            if let Some(value) = obj.get("music_display") {
                let value: crate::settings::MusicDisplayStyle = serde_json::from_value(value.clone())
                    .map_err(|_| invalid("Неизвестный режим дисплея"))?;
                if !value.supported_on(model) {
                    return Err(invalid("Этот режим дисплея доступен только на Станции 3"));
                }
                out[k]["music_display"] = json!(value);
                updated = true;
            }
            if !updated {
                return Err(invalid("Нет настроек подсветки для изменения"));
            }
        } else {
            out[k] = v.clone();
        }
    }
    // Старый клиент шлёт только dns_servers: непустые серверы включают режим custom.
    if input.contains_key("dns_servers") && !input.contains_key("dns_mode") {
        let custom = out["dns_servers"].as_str().is_some_and(|s| !s.is_empty());
        out["dns_mode"] = json!(if custom { "custom" } else { "auto" });
    }
    if touches_dns(v) && out["dns_mode"] == "custom" && out["dns_servers"].as_str().unwrap_or_default().is_empty() {
        return Err(invalid("Укажите хотя бы один DNS-сервер"));
    }
    let mut next: Settings = serde_json::from_value(out)?;
    if let Some(mode) = names
        && !next.set_names_mode(mode)
    {
        return Err(invalid("Неизвестный выбор имён"));
    }
    timezone(&next.timezone)?;
    if !["", "ru", "en", "uk", "kk"].contains(&next.language.as_str()) {
        return Err(invalid("Неизвестный язык"));
    }
    if !["voice", "alice"].contains(&next.wake_reply_sound.as_str()) {
        return Err(invalid("Неизвестный звук отклика"));
    }
    if !["alice", "jarvis"].contains(&next.home_via.as_str()) {
        return Err(invalid("Неизвестный способ управления домом"));
    }
    if !["sink", "source"].contains(&next.bt_mode.as_str()) {
        return Err(invalid("Неизвестный режим Bluetooth"));
    }
    if !["auto", "xq+", "xq", "high", "medium"].contains(&next.bt_codec_quality.as_str()) {
        return Err(invalid("Неизвестное качество кодека Bluetooth"));
    }
    next.bt_name = next.bt_name.trim().into();
    if !next.bt_name.is_empty() && crate::bluetooth::clean_name(&next.bt_name).is_none() {
        return Err(invalid("Имя Bluetooth — 1–32 символа без спецсимволов"));
    }
    next.wake_sensitivity = next.wake_sensitivity.clamp(1, 10);
    next.mic_boost_db = next.mic_boost_db.clamp(MIC_BOOST_DB.0, MIC_BOOST_DB.1);
    next.mic_gain_db = next.mic_gain_db.clamp(MIC_GAIN_DB.0, MIC_GAIN_DB.1);
    next.follow_up_s = next.follow_up_s.clamp(0.0, 30.0);
    next.chat_quiet_min = next.chat_quiet_min.clamp(1, 30);
    next.volume = next.volume.clamp(0, 100);
    next.music_volume = next.music_volume.clamp(10, 100);
    next.alice_duck_db = next.alice_duck_db.clamp(ALICE_DUCK_DB.0, ALICE_DUCK_DB.1);
    next.room_eq = next.room_eq.map(|v|v.clamp(-6,0));
    next.music_eq = next.music_eq.map(|d| d.clamp(-12, 12));
    // Три ползунка присылает вкладка, открытая ещё до обновления: последнее слово за ней.
    if input.contains_key("music_eq") && input.get("sound").is_none() {
        next.sound.bands = None;
    }
    next.sound.check().map_err(invalid)?;
    next.train_limit_mb = next.train_limit_mb.clamp(1, MAX_TRAIN_LIMIT_MB);
    if next.memory.provider.starts_with("plugin:") &&
        (crate::llm::memory_plugin(&next.memory.provider).is_none()
        || next.memory.model.len() > 160 || next.memory.model.chars().any(char::is_control)) {
        return Err(invalid("Проверьте идентификатор плагина и модель для памяти"));
    }
    if next.context.memory_chars != 0 && !(500..=30_000).contains(&next.context.memory_chars) {
        return Err(invalid("Лимит памяти — 0 (стандарт) или от 500 до 30000 символов"));
    }
    if next.gemini_voice_likes.len() > 100 {
        return Err(invalid("Слишком много понравившихся голосов (больше 100)"));
    }
    let mut likes: Vec<crate::settings::LikedVoice> = Vec::new();
    for mut voice in std::mem::take(&mut next.gemini_voice_likes) {
        voice.id = voice.id.trim().into();
        if voice.id.is_empty()
            || voice.id.len() > 64
            || !voice.id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(invalid("Некорректный ID голоса"));
        }
        voice.name = voice.name.trim().chars().take(60).collect();
        voice.note = voice.note.trim().chars().take(120).collect();
        if !likes.iter().any(|v| v.id == voice.id) {
            likes.push(voice);
        }
    }
    next.gemini_voice_likes = likes;
    next.city = next.city.trim().into();
    next.speaker_room = next.speaker_room.trim().into();
    next.alarm_prep.minutes = next.alarm_prep.minutes.clamp(1, 60);
    if next.alarm_prep.devices.len() > 32 || !next.alarm_prep.devices.iter().all(|id| {
        id.len() <= 255 && matches!(id.split_once('.'), Some(("light" | "switch" | "input_boolean" | "cover", name))
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    }) {
        return Err(invalid("Перед будильником можно выбрать только свет и шторы"));
    }
    let scene = &next.double_tap_scene;
    if !scene.is_empty()
        && !(scene.len() <= 255 && scene.starts_with("scene.")
            && scene.bytes().all(|b| b.is_ascii_alphanumeric() || b"._".contains(&b)))
    {
        return Err(invalid("Выберите сцену"));
    }
    next.local_domain = crate::mdns::sanitize_label(&next.local_domain).map_err(invalid)?;
    for time in [&next.night.from, &next.night.to] {
        if !time.is_empty() && crate::settings::hhmm(time).is_none() {
            return Err(invalid("Время ночного режима — HH:MM"));
        }
    }
    if input.contains_key("character_rotation_time") {
        let Some(minutes) = crate::settings::hhmm(&next.character_rotation_time) else {
            return Err(invalid("Время смены характера должно быть в формате ЧЧ:ММ"));
        };
        next.character_rotation_time = format!("{:02}:{:02}", minutes / 60, minutes % 60);
    }
    if crate::settings::hhmm(&next.modes.from).is_none() || crate::settings::hhmm(&next.modes.to).is_none()
        || next.modes.brightness > 100
        {
        return Err(invalid("Проверьте время, яркость и точку будильника."));
    }
    next.night.fill();
    let lamp = &next.lamp_schedule;
    if lamp.enabled && crate::settings::hhmm(&lamp.from) == crate::settings::hhmm(&lamp.to) {
        return Err(invalid("Ночник: время включения и выключения совпадает"));
    }
    *s = next;
    Ok(())
}
fn touches_dns(v: &Value) -> bool {
    v.get("dns_servers").is_some() || v.get("dns_mode").is_some()
}

/// DNS применяется до записи настроек: если сеть его не приняла, настройка остаётся прежней.
/// Unbound при этом перезапускается, поэтому работаем в отдельном потоке и без замка настроек.
async fn apply_dns(app: &App, v: &Value) -> Result<(), String> {
    let mut next = app.store.get();
    patch_settings(&mut next, v).map_err(|e| e.to_string())?;
    let data_dir = app.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        // Режим и серверы панель сохраняет разными запросами: применяем их строго по очереди,
        // иначе откат одного вернул бы пересыльщику DoH серверы другого.
        static DNS_APPLY: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = DNS_APPLY.lock().unwrap_or_else(|e| e.into_inner());
        let mode = crate::dns::Mode::effective(&next.dns_mode, &next.dns_servers);
        let entries = crate::dns::servers(&next.dns_servers);
        crate::dns::check_supported(mode, &entries)?;
        if mode == crate::dns::Mode::Custom {
            crate::dns::answers(&entries)?;
        }
        // Пересыльщик DoH настраивается до Unbound: проверка после применения идёт уже через него.
        let doh = crate::dns::wants_doh(mode, &entries);
        let prev = crate::doh::snapshot();
        let res = (|| {
            if doh {
                crate::doh::configure(&entries, &data_dir)
                    .map_err(|e| format!("DoH не включился: {e}. Настройка не изменилась."))?;
            }
            crate::dns::apply_verified(&data_dir, mode, &entries)
        })();
        if res.is_err() && doh {
            crate::doh::restore(prev);
        } else if res.is_ok() && !doh {
            crate::doh::restore(None);
        }
        res
    })
    .await
    .map_err(|_| "внутренняя ошибка".to_string())?
}

pub async fn settings(State(app): State<App>, Json(v): Json<Value>) -> Response {
    if touches_dns(&v)
        && let Err(e) = apply_dns(&app, &v).await
    {
        return bad(e);
    }
    if let Err(e) = app.store.update(|s| patch_settings(s, &v)) {
        return bad(e.to_string());
    }
    if v.get("wake_cloud_check") == Some(&Value::Bool(false)) || v.get("wake_enabled") == Some(&Value::Bool(false)) {
        app.engine.cancel_cloud_name_check();
    }
    if v.get("voice_barge_in").is_some() {
        app.engine.own_voice.reset();
    }
    let s = app.store.get();
    crate::jlog::set_timezone(&s.timezone);
    app.engine.leds.configure(&s.led_for());
    crate::mp3_stream::set_room(s.room_eq);
    crate::tone::set(&s.sound, s.eq_bands(), s.is_night());
    crate::bluetooth::sync_settings(&s);
    if v.get("standalone_no_alice").is_some() || v.get("names").is_some() {
        app.engine.listener.request_reload();
    }
    if v.get("local_domain").is_some() {
        app.mdns.notify_config_change();
    }
    if v.get("night").is_some() {
        let store = app.store.clone();
        tokio::task::spawn_blocking(move || crate::speakervol::night_cap(&store));
    }
    ok()
}
fn save_profile_in_store(
    s: &mut Settings,
    data_dir: &std::path::Path,
    p: &mut Profile,
) -> Result<(), std::io::Error> {
    p.dot_continuous_dialog = p.provider_managed();
    p.normalize_wake_words();
    p.wake_words = crate::wake_profiles::validate_wake_words(data_dir, &p.wake_words)
        .map_err(invalid)?;
    if s.profiles
        .iter()
        .any(|x| x.id != p.id && x.name.to_lowercase() == p.name.to_lowercase())
    {
        return Err(invalid("Ассистент с таким именем уже есть"));
    }
    for word in &p.wake_words {
        if let Some(other) = s
            .profiles
            .iter()
            .find(|x| x.id != p.id && x.wake_words.iter().any(|w| w == word))
        {
            let label = crate::wake_profiles::phrase_for_wake_word(data_dir, word)
                .unwrap_or_else(|| word.clone());
            return Err(invalid(format!(
                "Слово «{label}» уже назначено ассистенту «{}»",
                other.name
            )));
        }
    }
    if p.fallback == p.id || !s.profiles.iter().any(|x| x.id == p.fallback) {
        p.fallback.clear();
    }
    if let Some(old) = s
        .profiles
        .iter_mut()
        .find(|x| !p.id.is_empty() && x.id == p.id)
    {
        *old = p.clone();
    } else {
        p.id = format!("p{}", crate::settings::rand_hex(4));
        s.profiles.push(p.clone());
    }
    Ok(())
}

pub async fn bind_wake_word(State(app): State<App>, Json(input): Json<HashMap<String, String>>) -> Response {
    let (Some(profile), Some(word)) = (input.get("profile"), input.get("word")) else {
        return bad("Выберите ассистента и слово");
    };
    if !app.plugins.wake_training() {
        return bad("Включите плагин «Обучение слова»");
    }
    let result = app.store.update(|s| {
        let mut p = s.profiles.iter().find(|p| p.id == *profile)
            .ok_or_else(|| invalid("Ассистент не найден"))?.clone();
        p.wake_words.push(format!("profile:{word}"));
        save_profile_in_store(s, &app.data_dir, &mut p)
    });
    if let Err(e) = result {
        return bad(e.to_string());
    }
    app.engine.listener.request_reload();
    ok()
}

pub async fn profile(State(app): State<App>, Json(mut p): Json<Profile>) -> Response {
    p.name = p.name.trim().into();
    if p.name.is_empty() || p.name.chars().count() > 40 {
        return bad("Имя — от 1 до 40 символов");
    }
    if !p.timezone.is_empty() && timezone(&p.timezone).is_err() {
        return bad("Неизвестный часовой пояс");
    }
    p.idle_s = if p.idle_s <= 0.0 {
        8.0
    } else {
        p.idle_s.clamp(2.0, 60.0)
    };
    if !matches!(p.classic_history_messages, 0 | 6 | 12 | 24 | 48) {
        return bad("История диалога — 6, 12, 24 или 48 реплик");
    }
    p.stt_silence_s = if p.stt_silence_s <= 0.0 {
        0.7
    } else {
        p.stt_silence_s.clamp(0.4, 5.0)
    };
    if p.volume != 0 {
        p.volume = p.volume.clamp(10, 100);
    }
    if let Some(l) = &mut p.led {
        if let Err(e) = led(l) {
            return bad(e.to_string());
        }
    }
    p.engine = p.engine.trim().into();
    if !crate::plugin_voice::RESERVED.contains(&p.engine.as_str()) && !crate::plugins::valid_id(&p.engine) {
        return bad("Неверный голосовой движок");
    }
    p.stt_engine = p.stt_engine.trim().into();
    p.llm_engine = p.llm_engine.trim().into();
    p.tts_engine = p.tts_engine.trim().into();
    p.llm_plugin = p.llm_plugin.trim().into();
    p.live_delegate_plugin = p.live_delegate_plugin.trim().into();
    p.stt_model = p.stt_model.trim().into();
    p.stt_vocabulary = p.stt_vocabulary.replace('\r', "").trim().into();
    if p.stt_vocabulary.len() > 8192
        || p.stt_vocabulary
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return bad("Словарь STT — до 8192 байт без управляющих символов");
    }
    p.llm_model = p.llm_model.trim().into();
    p.gemini_thinking_level = p.gemini_thinking_level.trim().to_ascii_lowercase();
    if !matches!(
        p.gemini_thinking_level.as_str(),
        "" | "auto" | "minimal" | "low" | "medium" | "high" | "xhigh"
    ) {
        return bad("Неверный уровень размышлений Gemini");
    }
    p.tts_model = p.tts_model.trim().into();
    p.drop_foreign_text_model();
    for (id, msg) in [
        (&p.stt_engine, "Неверный идентификатор плагина распознавания"),
        (&p.llm_engine, "Неверный идентификатор текстового провайдера"),
        (&p.tts_engine, "Неверный идентификатор плагина озвучки"),
        (&p.llm_plugin, "Неверный идентификатор текстового плагина"),
        (&p.live_delegate_plugin, "Неверный идентификатор обработчика GPT-Live"),
    ] {
        if !id.is_empty() && !crate::plugins::valid_id(id) {
            return bad(msg);
        }
    }
    for m in [&p.stt_model, &p.llm_model, &p.tts_model] {
        if m.len() > 160 || m.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return bad("Некорректное имя модели");
        }
    }
    let mut clean_gemini_models = Vec::new();
    for m in &p.gemini_models {
        let m = m.trim();
        if m.is_empty() {
            continue;
        }
        if m.len() > 160 || m.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return bad("Некорректное имя модели Gemini");
        }
        if !clean_gemini_models.iter().any(|x| x == m) {
            clean_gemini_models.push(m.to_string());
        }
    }
    p.gemini_models = clean_gemini_models;
    p.voice_fallback = p.voice_fallback.trim().into();
    if p.voice_fallback.len() > 64 || !p.voice_fallback.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) {
        return bad("Некорректный запасной голос");
    }
    if p.mode != "classic" && p.engine == "gemini" {
        if !p.gemini_models.is_empty() {
            p.live_model = p.gemini_models[0].clone();
        } else if !p.live_model.trim().is_empty() {
            p.live_model = p.live_model.trim().to_string();
        }
    }
    if p.mode != "classic" {
        p.mode = "live".into();
    } else {
        if p.llm_engine.is_empty() && !p.llm_plugin.is_empty() {
            p.llm_engine = p.llm_plugin.clone();
        }
        if matches!(p.llm_engine.as_str(), "" | "openai" | "chatgpt" | "gemini" | "grok" | "local") {
            p.llm_plugin.clear();
        } else {
            p.llm_plugin = p.llm_engine.clone();
        }
        if p.engine.is_empty() || p.engine == "live" {
            p.engine = "classic".into();
        }
    }
    if !p.is_classic() && p.engine == "chatgpt" {
        p.chatgpt_dot_id = p.chatgpt_dot_id.trim().to_owned();
        if !p.chatgpt_dot_id.is_empty() && !crate::chatgpt::valid_dot_id(&p.chatgpt_dot_id) {
            return bad("Укажите ID Dot без ссылки и пробелов.");
        }
        let Some(voice) = crate::chatgpt::voice(&p.voice) else { return bad("Этот голос недоступен для подписки ChatGPT") };
        p.voice = voice;
    }
    if p.engine == "gemini" || (p.is_classic() && p.llm_engine == "gemini") {
        p.gemini_agent_id = p.gemini_agent_id.trim().to_owned();
        if !p.gemini_agent_id.is_empty() && !crate::gemini_agent::valid_agent_id(&p.gemini_agent_id) {
            return bad("Укажите ID агента Gemini без пробелов и ссылок.");
        }
    } else {
        p.gemini_agent_id.clear();
    }
    if let Err(e) = app.plugins.profile_options(&p) {
        // Allow unrelated edits to an existing profile while its provider is unavailable.
        let unchanged = app.store.with(|s| s.profiles.iter().any(|old| !p.id.is_empty()
            && old.id == p.id && old.engine == p.engine && old.mode == p.mode
            && old.live_model == p.live_model && old.voice == p.voice
            && old.realtime_options == p.realtime_options && old.web_search == p.web_search));
        if !unchanged { return bad(e); }
    }
    let result = app.store.update(|s| save_profile_in_store(s, &app.data_dir, &mut p));
    match result {
        Ok(()) => {
            crate::gemini_agent::reset_session(&p.id);
            app.engine.listener.request_reload();
            reply(StatusCode::OK, json!({"ok":true,"id":p.id}))
        }
        Err(e) => bad(e.to_string()),
    }
}
pub async fn delete_profile(
    State(app): State<App>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(id) = q.get("id") else {
        return bad("Нужен id");
    };
    match app.store.update(|s| -> Result<(), std::io::Error> {
        if &s.active == id {
            return Err(invalid("Сначала включите другого ассистента"));
        }
        s.profiles.retain(|p| &p.id != id);
        crate::fallback::forget(s, id);
        Ok(())
    }) {
        Ok(()) => {
            crate::gemini_agent::reset_session(id);
            app.engine.listener.request_reload();
            ok()
        }
        Err(e) => bad(e.to_string()),
    }
}
pub async fn active(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let id = v
        .get("id")
        .or_else(|| v.get("ID"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match app.store.update(|s| -> Result<(), std::io::Error> {
        if !s.profiles.iter().any(|p| p.id == id) {
            return Err(invalid("Нет такого ассистента"));
        }
        s.active = id.into();
        Ok(())
    }) {
        Ok(()) => {
            app.engine.reset_last_profile();
            app.engine.leds.configure(&app.store.with(|s| s.led_for()));
            ok()
        }
        Err(e) => bad(e.to_string()),
    }
}
pub async fn order(State(app): State<App>, Json(v): Json<Value>) -> Response {
    let Some(ids) = v
        .get("ids")
        .or_else(|| v.get("IDs"))
        .and_then(Value::as_array)
    else {
        return bad("Нужен список ids");
    };
    match app.store.update(|s| -> Result<(), std::io::Error> {
        s.profiles.sort_by_key(|p| {
            ids.iter()
                .position(|id| id.as_str() == Some(&p.id))
                .unwrap_or(usize::MAX)
        });
        Ok(())
    }) {
        Ok(()) => ok(),
        Err(e) => bad(e.to_string()),
    }
}
pub async fn prompt(State(app): State<App>, Json(mut p): Json<Prompt>) -> Response {
    p.name = p.name.trim().into();
    if p.name.is_empty() || p.text.trim().is_empty() || p.text.len() > 20000 {
        return bad("Нужны название и текст до 20000 байт");
    }
    match app.store.update(|s| -> Result<(), std::io::Error> {
        if let Some(old) = s
            .prompts
            .iter_mut()
            .find(|x| !p.id.is_empty() && x.id == p.id)
        {
            *old = p.clone();
        } else {
            p.id = format!("c{}", crate::settings::rand_hex(4));
            s.prompts.push(p.clone());
        }
        Ok(())
    }) {
        Ok(()) => reply(StatusCode::OK, json!({"ok":true,"id":p.id})),
        Err(e) => bad(e.to_string()),
    }
}
pub async fn delete_prompt(
    State(app): State<App>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(id) = q.get("id") else {
        return bad("Нужен id");
    };
    if app.bio.uses_character(id) {
        return bad("Этот характер выбран у человека в разделе «Люди». Сначала уберите его там");
    }
    match app.store.update(|s| -> Result<(), std::io::Error> {
        if s.profiles.iter().any(|p| &p.prompt == id) {
            return Err(invalid("Этот характер использует ассистент"));
        }
        s.prompts.retain(|p| &p.id != id);
        Ok(())
    }) {
        Ok(()) => ok(),
        Err(e) => bad(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Панель после сохранения перечитывает /api/state: настройка, которой там нет, «не жмакается».
    #[test]
    fn panel_state_returns_every_patchable_setting() {
        let src = include_str!("config.rs");
        let block = &src[src.find("const ALLOWED: &[&str] = &[").unwrap()..];
        let block = &block[..block.find("];").unwrap()];
        let state = include_str!("state.rs");
        // эти панель читает из других ответов (/api/bluetooth и др.)
        let elsewhere = [
            "dev_mode",
            "train_voice_review",
            "train_limit_mb",
            "bt_name",
            "bt_mode",
            "bt_codec_quality",
            "bt_auto_connect",
            "bt_active_mac",
            "bt_route_mic",
            "bt_route_voice",
            "bt_route_music",
            "bt_route_sounds",
        ];
        let keys: Vec<&str> = block.split('"').skip(1).step_by(2).collect();
        assert!(keys.contains(&"wake_reply_instant"));
        for key in keys {
            assert!(
                elsewhere.contains(&key) || state.contains(&format!("\"{key}\"")),
                "/api/state не отдаёт настройку {key}"
            );
        }
    }

    #[test]
    fn chatgpt_voice_transport_defaults_to_auto_and_can_be_changed() {
        use crate::settings::ChatGptVoiceTransport::{Auto, Tcp, Udp};

        let mut settings: Settings = serde_json::from_value(json!({})).unwrap();
        assert_eq!(settings.chatgpt_voice_transport, Auto);
        for (mode, expected) in [("tcp", Tcp), ("udp", Udp), ("auto", Auto)] {
            patch_settings(&mut settings, &json!({"chatgpt_voice_transport": mode})).unwrap();
            assert_eq!(settings.chatgpt_voice_transport, expected);
        }
        assert!(patch_settings(&mut settings, &json!({"chatgpt_voice_transport": "quic"})).is_err());
        assert_eq!(settings.chatgpt_voice_transport, Auto);
    }

    #[test]
    fn fallback_points_only_to_another_existing_assistant() {
        let dir = std::env::temp_dir();
        let mut s = Settings::default();
        s.profiles = ["one", "two"].map(|id| Profile { id: id.into(), name: id.into(), ..Default::default() }).into();
        for (target, saved) in [("two", "two"), ("one", ""), ("gone", ""), ("", "")] {
            let mut p = Profile { id: "one".into(), name: "one".into(), fallback: target.into(), ..Default::default() };
            save_profile_in_store(&mut s, &dir, &mut p).unwrap();
            assert_eq!(s.profiles[0].fallback, saved, "{target}");
        }
        s.profiles[0].fallback = "two".into();
        s.profiles.retain(|p| p.id != "two");
        crate::fallback::forget(&mut s, "two");
        assert_eq!(s.profiles[0].fallback, "");
        assert!(!serde_json::to_string(&s.profiles[0]).unwrap().contains("\"fallback\""), "старые настройки не меняются");
    }

    #[test]
    fn double_tap_takes_only_a_scene() {
        let mut s = Settings::default();
        assert!(s.double_tap_scene.is_empty(), "по умолчанию выключено");
        patch_settings(&mut s, &json!({"double_tap_scene": "scene.evening"})).unwrap();
        for bad in ["script.open_gate", "lock.front", "scene.a b"] {
            assert!(patch_settings(&mut s, &json!({"double_tap_scene": bad})).is_err(), "{bad}");
        }
        assert_eq!(s.double_tap_scene, "scene.evening");
    }

    /// Вкладка открыта с утра, а «не беспокоить» включили голосом: смена яркости часов его не выключает.
    #[test]
    fn one_mode_does_not_roll_back_the_others() {
        let mut s = Settings::default();
        s.modes.dnd = true;
        s.night.enabled = true;
        patch_settings(&mut s, &json!({"modes": {"brightness": 40}, "night": {"bright": 20}, "memory": {"separate": true}})).unwrap();
        assert!(s.modes.dnd && s.night.enabled && s.memory.separate);
        assert_eq!((s.modes.brightness, s.night.bright), (40, 20));
        assert!(patch_settings(&mut s, &json!({"modes": 5})).is_err());
    }

    #[test]
    fn character_rotation_rejects_bad_time_and_protects_the_day() {
        let mut s = Settings::default();
        assert!(!s.character_rotation);
        assert_eq!(s.character_rotation_time, "04:00");
        assert!(patch_settings(&mut s, &json!({"character_rotation":true,"character_rotation_time":"25:99"})).is_err());
        assert!(!s.character_rotation);
        patch_settings(&mut s, &json!({"character_rotation":true,"character_rotation_time":"2:30"})).unwrap();
        assert!(s.character_rotation);
        assert_eq!(s.character_rotation_time, "02:30");
        assert!(patch_settings(&mut s, &json!({"character_rotation":"да"})).is_err());
        assert!(patch_settings(&mut s, &json!({"character_rotation_day":"2030-01-01"})).is_err());
        assert!(s.character_rotation_day.is_empty());
    }

    #[test]
    fn alarm_prep_takes_only_lights_and_covers() {
        let mut s = Settings::default();
        assert!(s.alarm_prep.devices.is_empty() && !s.alarm_prep.summary, "по умолчанию выключено");
        patch_settings(&mut s, &json!({"alarm_prep": {"minutes": 200, "devices": ["light.bed", "cover.blind"], "summary": true}})).unwrap();
        assert_eq!(s.alarm_prep.minutes, 60);
        for bad in ["lock.front", "scene.evening", "light."] {
            assert!(patch_settings(&mut s, &json!({"alarm_prep": {"devices": [bad]}})).is_err(), "{bad}");
        }
        assert_eq!(s.alarm_prep.devices, ["light.bed", "cover.blind"]);
    }

    #[test]
    fn cloud_name_consent_is_separate_and_strictly_boolean() {
        let mut s: Settings = serde_json::from_str("{}").unwrap();
        patch_settings(&mut s, &json!({"wake_check":true,"whisper_reply":true})).unwrap();
        assert!(!s.wake_cloud_check);
        for bad in [json!("on"), json!(1), json!(null)] {
            assert!(patch_settings(&mut s, &json!({"wake_cloud_check":bad})).is_err());
            assert!(!s.wake_cloud_check);
        }
        patch_settings(&mut s, &json!({"wake_cloud_check":true})).unwrap();
        assert!(s.wake_cloud_check);
        patch_settings(&mut s, &json!({"wake_cloud_check":false})).unwrap();
        assert!(!s.wake_cloud_check && s.whisper_reply && s.wake_check);
    }

    #[test]
    fn patch_zigbee_enabled_accepts_only_bool() {
        let mut s = Settings::default();
        assert!(s.zigbee_enabled);
        s.volume = 42;
        patch_settings(&mut s, &json!({"zigbee_enabled": false})).unwrap();
        assert!(!s.zigbee_enabled);
        assert_eq!(s.volume, 42);
        for bad in [json!("false"), json!(0), json!(null)] {
            assert!(patch_settings(&mut s, &json!({"zigbee_enabled": bad.clone()})).is_err(), "{bad}");
        }
        assert!(!s.zigbee_enabled);
        assert_eq!(s.volume, 42);
        patch_settings(&mut s, &json!({"zigbee_enabled": true, "volume": 55})).unwrap();
        assert!(s.zigbee_enabled);
        assert_eq!(s.volume, 55);
    }

    #[test]
    fn sound_settings_keep_what_was_not_sent() {
        let mut s = Settings::default();
        assert!(s.sound.bluetooth && s.eq_bands() == [0; 9]);
        patch_settings(&mut s, &json!({"sound": {"bands": [40, 0, 0, 0, 0, 0, 0, 0, -40]}})).unwrap();
        patch_settings(&mut s, &json!({"sound": {"level": "tracks", "presets": [{"name": " Кухня ", "bands": [1, 2, 3, 0, 0, 0, 0, 0, 0]}]}})).unwrap();
        assert_eq!((s.eq_bands()[0], s.eq_bands()[8]), (12, -12));
        assert_eq!((s.sound.level.as_str(), s.sound.presets[0].name.as_str()), ("tracks", "Кухня"));
        for bad in [
            json!({"level": "loud"}),
            json!({"presets": [{"name": " РОК "}]}),
            json!({"bands": [1, 2]}),
            json!({"presets": [{"name": " "}]}),
            json!({"presets": [{"name": "Дом"}, {"name": "дом"}]}),
        ] {
            assert!(patch_settings(&mut s, &json!({"sound": bad.clone()})).is_err(), "{bad}");
        }
        assert_eq!(s.sound.presets.len(), 1);
        // Старые настройки читаются, обработка для Bluetooth остаётся включённой.
        let old: Settings = serde_json::from_value(json!({"music_eq": [3, 0, 0]})).unwrap();
        assert!(old.sound == Default::default() && old.sound.bluetooth);
        // Три прежних ползунка продолжают звучать, пока не тронули полосы, и старая вкладка их ещё меняет.
        assert_eq!(old.eq_bands(), [3, 1, 0, 0, 0, 0, 0, 0, 0]);
        patch_settings(&mut s, &json!({"music_eq": [0, 2, 0]})).unwrap();
        assert_eq!(s.eq_bands(), [0, 0, 0, 1, 2, 1, 0, 0, 0]);
    }

    #[test]
    fn lamp_schedule_patches_only_sent_fields() {
        let mut s = Settings::default();
        assert!(!s.lamp_schedule.enabled);
        patch_settings(&mut s, &json!({"lamp_schedule": {"enabled": true, "lamp": "Лава-лампа", "from": "21:30"}})).unwrap();
        assert_eq!((s.lamp_schedule.enabled, s.lamp_schedule.lamp.as_str(), s.lamp_schedule.from.as_str(), s.lamp_schedule.to.as_str()),
            (true, "lava", "21:30", "07:00"));
        for bad in [json!({"lamp": "torch"}), json!({"to": "25:00"}), json!({"enabled": "да"}), json!({"color": "red"}), json!({"to": "21:30"})] {
            assert!(patch_settings(&mut s, &json!({"lamp_schedule": bad.clone()})).is_err(), "{bad}");
        }
        assert_eq!(s.lamp_schedule.to, "07:00");
    }

    #[test]
    fn orion_tuning_rejects_foreign_style() {
        let mut s = Settings::default();
        for model in ["midi", "mini3pro", "station2", "unknown"] {
            let patch = json!({"led":{"music_display":"orion_wave"}});
            assert!(patch_settings_for(&mut s, &patch, model).is_err());
            assert_eq!(json!(s.led.music_display), "bars");
        }
    }

    #[test]
    fn orion_eq_settings_round_trip_without_changing_ring() {
        let mut s = Settings::default();
        let ring = s.led.music;
        for style in ["orion_spectrum", "orion_columns", "orion_mirror", "orion_pulse", "orion_wave", "elapsed", "off"] {
            patch_settings_for(&mut s, &json!({"led":{"music_display": style}}), "station3").unwrap();
            assert_eq!(json!(s.led.music_display), style);
            assert_eq!(s.led.music, ring);
        }
        assert!(patch_settings(&mut s, &json!({"led":{"music_display":"orion_unknown"}})).is_err());
        assert_eq!(json!(s.led.music_display), "off");
    }

    #[test]
    fn music_sensitivity_and_smoothness_are_validated_and_saved() {
        let mut s = Settings::default();
        assert_eq!((s.led.music_sensitivity, s.led.music_smoothness), (100, 0));
        patch_settings(&mut s, &json!({"led":{"music_sensitivity":45,"music_smoothness":70}})).unwrap();
        assert_eq!((s.led.music_sensitivity, s.led.music_smoothness), (45, 70));
        let saved = serde_json::to_value(&s).unwrap();
        let back: Settings = serde_json::from_value(saved).unwrap();
        assert_eq!((back.led.music_sensitivity, back.led.music_smoothness), (45, 70));
        for bad in [json!(5), json!(101), json!("50"), json!(null)] {
            assert!(patch_settings(&mut s, &json!({"led":{"music_sensitivity":bad}})).is_err(), "{bad}");
        }
        for bad in [json!(-1), json!(101), json!("50"), json!(null)] {
            assert!(patch_settings(&mut s, &json!({"led":{"music_smoothness":bad}})).is_err(), "{bad}");
        }
        assert_eq!((s.led.music_sensitivity, s.led.music_smoothness), (45, 70));
        // Старые настройки без новых полей получают прежнее поведение.
        let old: Settings = serde_json::from_value(json!({"led":{"music":true,"music_mode":"cover_two","music_color":"#8d5cff","music_brightness":100,"music_display":"bars"}})).unwrap();
        assert_eq!((old.led.music_sensitivity, old.led.music_smoothness), (100, 0));
    }

    #[test]
    fn wake_switches_are_on_until_switched_off() {
        let on = |s: &Settings| [s.ignore_mentions, s.whisper_reply, s.keep_assistant];
        for old in ["{}", r#"{"wake_enabled":true}"#] {
            let s: Settings = serde_json::from_str(old).unwrap();
            assert_eq!(on(&s), [true; 3], "{old}");
        }
        let mut s = Settings::default();
        assert_eq!(on(&s), [true; 3]);
        patch_settings(&mut s, &json!({"ignore_mentions": false, "whisper_reply": false, "keep_assistant": false})).unwrap();
        let s: Settings = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(on(&s), [false; 3], "выбор переживает перезапуск");
    }

    #[test]
    fn microphone_experiments_are_off_until_switched_on() {
        let on = |s: &Settings| [s.echo_raw_mic, s.alice_wake_channels, s.alice_deaf];
        let mut s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(on(&s), [false; 3]);
        assert_eq!(on(&Settings::default()), [false; 3]);
        patch_settings(&mut s, &json!({"echo_raw_mic": true, "alice_wake_channels": true, "alice_deaf": true})).unwrap();
        let s: Settings = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(on(&s), [true; 3]);
    }

    #[test]
    fn transcript_logging_is_opt_in_and_reversible() {
        let mut s = Settings::default();
        assert!(!s.log_stt_text);
        for enabled in [true, false] {
            patch_settings(&mut s, &json!({"log_stt_text": enabled})).unwrap();
            s = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
            assert_eq!(s.log_stt_text, enabled);
        }
        let mut old = serde_json::to_value(s).unwrap();
        old.as_object_mut().unwrap().remove("log_stt_text");
        assert!(!serde_json::from_value::<Settings>(old).unwrap().log_stt_text);
    }

    #[test]
    fn calibration_can_be_saved_and_reset_but_invalid_pairs_are_rejected() {
        let mut s = Settings::default();
        for bad in [json!({"dark":-1}), json!({"dark":20,"bright":10}), json!("bad")] {
            assert!(patch_settings(&mut s, &json!({"led":{"brightness_calibration":bad}})).is_err());
        }
        patch_settings(&mut s, &json!({"led":{"brightness_calibration":{"dark":1,"bright":100}}})).unwrap();
        assert_eq!(s.led.brightness_calibration.complete(), Some((1.0, 100.0)));
        patch_settings(&mut s, &json!({"led":{"brightness_calibration":null}})).unwrap();
        assert!(s.led.brightness_calibration.is_empty());
    }

    #[test]
    fn classic_vad_is_opt_in_for_new_and_existing_profiles() {
        let mut s = Settings::default();
        assert!(!s.classic_native_vad);
        patch_settings(&mut s, &json!({"classic_native_vad":true})).unwrap();
        assert!(s.classic_native_vad);
        let mut old = serde_json::to_value(&s).unwrap();
        old.as_object_mut().unwrap().remove("classic_native_vad");
        assert!(!serde_json::from_value::<Settings>(old).unwrap().classic_native_vad);
    }

    #[test]
    fn patch_accepts_wake_reply_sound_and_instant_switch() {
        let mut s = Settings::default();
        assert_eq!(s.wake_reply_sound, "voice");
        patch_settings(&mut s, &json!({"wake_reply_sound": "alice", "wake_reply_instant": true})).unwrap();
        assert_eq!(s.wake_reply_sound, "alice");
        assert!(s.wake_reply_instant);
        assert!(patch_settings(&mut s, &json!({"wake_reply_sound": "beep"})).is_err());
        assert_eq!(s.wake_reply_sound, "alice");
    }

    #[test]
    fn music_mode_is_shared_across_profiles_without_alice() {
        let mut s = Settings::default();
        s.standalone_no_alice = true;
        for (mode, count) in [("cover_three", 3), ("gradient", 1), ("cover_one", 1), ("cover_two", 2)] {
            patch_settings(&mut s, &json!({"led":{"music_mode":mode}})).unwrap();
            assert_eq!(s.led_for().music_mode.cover_count(), Some(count));
            let saved = serde_json::to_value(&s).unwrap();
            assert_eq!(saved["led"]["music_mode"], mode);
            s = serde_json::from_value(saved).unwrap();
            assert_eq!(json!(s.led_for().music_mode), mode);
        }
    }

    #[test]
    fn patch_preserves_secrets_and_other_switches() {
        let mut s = Settings::default();
        s.timezone = "Europe/Minsk".into();
        s.home_via = "alice".into();
        s.password_hash = "secret".into();
        s.train_limit_mb = 100;
        s.vpn.insert("chatgpt".into(), true);
        patch_settings(
            &mut s,
            &json!({"vpn":{"youtube":true},"volume":300,"music_volume":5,"alice_duck":false,"alice_duck_db":99,"radio":false,"wake_reply_enabled":false,"train_voice_review":true}),
        )
        .unwrap();
        assert_eq!(s.password_hash, "secret");
        assert_eq!(s.volume, 100);
        assert_eq!(s.music_volume, 10);
        assert!(!s.alice_duck);
        assert_eq!(s.alice_duck_db, 30);
        assert_eq!(s.train_limit_mb, 100);
        assert!(s.radio_off);
        assert!(!s.wake_reply_enabled);
        assert!(s.train_voice_review);
        assert!(s.wake_enabled);
        assert!(s.vpn["chatgpt"] && s.vpn["youtube"]);
        assert!(patch_settings(&mut s, &json!({"password_hash":"replace"})).is_err());
        patch_settings(&mut s, &json!({"gemini_voice_likes":[{"id":"en-us-advisor-1","name":" Advisor ","note":"x"},{"id":"en-us-advisor-1"}]})).unwrap();
        assert_eq!(s.gemini_voice_likes.len(), 1);
        assert_eq!(s.gemini_voice_likes[0].name, "Advisor");
        assert!(patch_settings(&mut s, &json!({"gemini_voice_likes":[{"id":"bad id"}]})).is_err());
        assert!(patch_settings(&mut s, &json!({"timezone":"not-a-timezone"})).is_err());
        assert_eq!(s.timezone, "Europe/Minsk");

        patch_settings(&mut s, &json!({"led":{"style":"system"}})).unwrap();
        assert_eq!(s.led.style, "system");
        assert!(patch_settings(&mut s, &json!({"led":{"style":"unknown"}})).is_err());
        assert_eq!(s.led.style, "system");
    }

    #[test]
    fn names_choice_sets_words_and_alice_hearing_together() {
        let words = |s: &Settings| s.profiles.iter().map(|p| p.wake_words.join(" ")).collect::<Vec<_>>();
        let set = |s: &mut Settings, mode: &str| patch_settings(s, &json!({"names": mode}));
        let mut s = Settings::default();
        assert_eq!(s.names_mode(), "separate");
        set(&mut s, "together").unwrap();
        assert_eq!((s.names_mode(), s.alice_deaf, words(&s)), ("together", false, vec!["jarvis yandex".into()]));
        set(&mut s, "jarvis").unwrap();
        assert_eq!((s.names_mode(), s.alice_deaf, words(&s)), ("jarvis", true, vec!["jarvis".into()]));
        // «Яндекс» у другого ассистента остаётся у него, а «Алиса» всегда возвращается Алисе.
        s.profiles.push(Profile { id: "p2".into(), name: "Второй".into(), ..Default::default() });
        s.profiles[0].wake_words = vec!["jarvis".into()];
        s.profiles[1].wake_words = vec!["alice".into(), "yandex".into()];
        set(&mut s, "together").unwrap();
        assert_eq!((s.names_mode(), words(&s)), ("together", vec!["jarvis".to_string(), "yandex".into()]));
        set(&mut s, "separate").unwrap();
        assert_eq!((s.names_mode(), s.alice_deaf, words(&s)), ("separate", false, vec!["jarvis".into(), String::new()]));
        // Алиса не слышит, а её имя вручную отдали ассистенту: это уже своя настройка.
        s.profiles[1].wake_words = vec!["alice".into()];
        s.alice_deaf = true;
        assert_eq!(s.names_mode(), "custom");
        // Без единого имени Джарвиса было бы не позвать, а своё обученное слово «Джарвиса» не требует.
        s.profiles[0].wake_words.clear();
        assert_eq!(s.names_mode(), "custom");
        set(&mut s, "separate").unwrap();
        assert!(s.has_profile_wake("jarvis"));
        s.profiles[0].wake_words = vec!["profile:abc".into()];
        set(&mut s, "together").unwrap();
        assert!(!s.has_profile_wake("jarvis") && s.has_profile_wake("yandex"));
        let before = words(&s);
        assert!(set(&mut s, "x").is_err() && patch_settings(&mut s, &json!({"names": 1})).is_err());
        assert_eq!(words(&s), before);
    }

    #[test]
    fn save_profile_validates_and_rejects_duplicate_wake_word() {
        let dir = std::env::temp_dir().join(format!("jarvis-web-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut s = Settings::default();
        s.profiles = vec![
            Profile {
                id: "p1".into(),
                name: "Джарвис".into(),
                wake_words: vec!["jarvis".into()],
                ..Profile::default()
            },
            Profile {
                id: "p2".into(),
                name: "Алиса GPT".into(),
                wake_words: Vec::new(),
                ..Profile::default()
            },
        ];

        // Дубликат занятого слова другим профилем отклоняется
        let mut dup = s.profiles[1].clone();
        dup.wake_words = vec![" alice ".into(), " jarvis ".into()];
        let err = save_profile_in_store(&mut s, &dir, &mut dup).unwrap_err();
        assert!(err.to_string().contains("Джарвис"));

        // Неизвестное или несуществующее custom слово отклоняется
        let mut bad_word = s.profiles[1].clone();
        bad_word.wake_words = vec!["custom".into()];
        assert!(save_profile_in_store(&mut s, &dir, &mut bad_word).is_err());

        // Несколько валидных слов нормализуются, дедуплицируются и сохраняются
        let mut valid = s.profiles[1].clone();
        valid.wake_words = vec![" alice ".into(), " yandex ".into(), "alice".into()];
        save_profile_in_store(&mut s, &dir, &mut valid).unwrap();
        assert_eq!(s.profiles[1].wake_words, vec!["alice", "yandex"]);

        // Устаревшее поле wake_word также подхватывается при сохранении
        let mut legacy = s.profiles[1].clone();
        legacy.wake_words.clear();
        legacy.wake_word = " alice ".into();
        save_profile_in_store(&mut s, &dir, &mut legacy).unwrap();
        assert_eq!(s.profiles[1].wake_words, vec!["alice"]);
        assert!(s.profiles[1].wake_word.is_empty());

        // Снятие всех слов тоже работает
        valid.wake_words.clear();
        save_profile_in_store(&mut s, &dir, &mut valid).unwrap();
        assert!(s.profiles[1].wake_words.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
