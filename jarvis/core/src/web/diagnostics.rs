use super::{App, reply};
use axum::{
    body::Body,
    extract::{Query, State},
    http::{StatusCode, header},
    response::Response,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub async fn stats(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let seconds = query.get("range").and_then(|n| n.parse::<i64>().ok()).unwrap_or(900);
    reply(
        StatusCode::OK,
        json!({"points": app.telemetry.since(seconds), "every": crate::telemetry::EVERY}),
    )
}

/// «Как дела у колонки за сутки»: счётчики и советы. `uptime_s` — для честной подписи после перезапуска.
pub async fn health(State(app): State<App>) -> Response {
    let summary = crate::health::summary();
    let tips = crate::health::advice(&summary);
    reply(StatusCode::OK, json!({"summary": summary, "tips": tips, "uptime_s": app.started.elapsed().as_secs()}))
}

pub(crate) fn log_path(data_dir: &Path, source: &str) -> PathBuf {
    match source {
        "alice" => Path::new("/data/quasar/daemons_logs/maind.log").to_path_buf(),
        "media" => Path::new("/data/quasar/daemons_logs/mediad.log").to_path_buf(),
        _ => {
            let standard = Path::new("/tmp/jarvisd/jarvisd.log");
            if standard.exists() {
                standard.to_path_buf()
            } else {
                data_dir.join("jarvisd.log")
            }
        }
    }
}

fn sysfs_led_names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/leds")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names.truncate(120);
    names
}

fn sysfs_framebuffers() -> Vec<Value> {
    let read = |p: PathBuf| std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default();
    let mut entries: Vec<(String, PathBuf)> = std::fs::read_dir("/sys/class/graphics")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.starts_with("fb").then(|| (name, e.path()))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
        .into_iter()
        .map(|(dev, path)| {
            json!({
                "dev": dev,
                "name": read(path.join("name")),
                "virtual_size": read(path.join("virtual_size")),
                "stride": read(path.join("stride")),
            })
        })
        .collect()
}

/// Deliberately separate from the log tail and crash report. The panel samples
/// this only on request. No transcript, audio, device address or account data.
pub async fn hardware(State(app): State<App>) -> Response {
    use std::sync::atomic::Ordering;
    let result = tokio::task::spawn_blocking(move || {
        let s = app.store.get();
        let eng = &app.engine;
        let muted = eng.mic.is_muted();
        let bt = crate::bluetooth::status();
        let vqe = crate::vqe_ctl::status();
        let levels = if muted || vqe.as_ref().is_some_and(|v| v.muted) {
            Vec::new()
        } else {
            crate::mic_stats::read_blocks().into_iter().rev().take(2)
                .map(|b| json!({"mic":b.mics,"speaker":b.spk})).collect()
        };
        let model = crate::hardware::station_model();
        json!({
            "version":crate::version(), "model":model.id, "arch":jarvis_station::arch(),
            "uptime_s":app.started.elapsed().as_secs(), "no_alice":s.standalone_no_alice,
            "no_alice_marker":app.data_dir.join("no-alice").exists(),
            "alice_running":crate::alice::voice_daemon_running(),
            "bluetooth":{"mode":s.bt_mode, "powered":bt.supported.then_some(bt.powered),
                         "discoverable":bt.supported.then_some(bt.discoverable),
                         "pairable":bt.supported.then_some(bt.pairable),
                         "connected_count":bt.connections_known.then_some(bt.connected.len()),
                         "phone_playing":eng.music.phone.playing(),
                         "phone_volume_pct":eng.music.phone.volume_percent()},
            "mic":{"online":eng.mic.online(), "delivery":eng.mic.delivery(), "muted":muted, "external":eng.mic.is_external_override(),
                   "gain_db":s.mic_gain_db, "boost_db":s.mic_boost_db, "levels_dbfs":levels},
            "vqe":vqe,
            "wake":{"enabled":s.wake_enabled, "sensitivity":s.wake_sensitivity,
                    "ready":eng.listener.ready.load(Ordering::Relaxed),
                    "probability":f32::from_bits(eng.listener.last_prob.load(Ordering::Relaxed)),
                    "secondary_probability":f32::from_bits(eng.listener.secondary_prob.load(Ordering::Relaxed)),
                    "secondary_online":!muted && !eng.mic.is_external_override() && crate::audio::multi().online(),
                    "last_peak":eng.listener.peaks().into_iter().max_by_key(|peak| peak.at_ms)},
            "talking":eng.talking(), "playing":eng.music.playing(), "paused":eng.music.paused_recently(),
            "lights":{"brightness":s.led.brightness, "auto":s.led.auto_brightness,
                      "clock":s.modes.clock, "clock_brightness":s.modes.brightness,
                      "music_mode":s.led.music_mode, "music_display":s.led.music_display, "music_brightness":s.led.music_brightness,
                      "music_sensitivity":s.led.music_sensitivity, "music_smoothness":s.led.music_smoothness,
                      "night":s.is_night(),"quiet":s.dnd(), "hardware":eng.leds.hardware_status(),
                      "sysfs_leds":sysfs_led_names(), "framebuffers":sysfs_framebuffers()},
            "volume":crate::speakervol::hardware_status()
        })
    }).await;
    match result {
        Ok(value) => reply(StatusCode::OK, value),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, json!({"error":"Не удалось опросить оборудование"})),
    }
}

pub async fn logs(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let source = match query.get("src").map(String::as_str) {
        Some("alice") => "alice",
        Some("media") => "media",
        _ => "jarvis",
    };
    let path = log_path(&app.data_dir, source);
    let n = query
        .get("n")
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| (1..=2000).contains(n))
        .unwrap_or(400);
    let filter = query.get("q").map(|q| q.trim().to_lowercase()).unwrap_or_default();
    if filter.len() > 4096 {
        return super::bad("Слишком длинный фильтр");
    }
    match tokio::task::spawn_blocking(move || tail(&path, n, &filter)).await {
        Ok(Ok(lines)) => reply(StatusCode::OK, json!({"src": source, "lines": lines})),
        _ => reply(StatusCode::OK, json!({"src": source, "lines": [], "error": "журнала пока нет"})),
    }
}

pub(crate) fn tail(path: &Path, n: usize, filter: &str) -> std::io::Result<Vec<String>> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let window = if filter.is_empty() {
        (n as u64 * 300).clamp(64 << 10, 1 << 20)
    } else {
        1 << 20
    };
    let offset = size.saturating_sub(window);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(window).read_to_end(&mut bytes)?;
    if offset > 0 {
        if let Some(end) = bytes.iter().position(|b| *b == b'\n') {
            bytes.drain(..=end);
        } else {
            bytes.clear();
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .filter(|line| filter.is_empty() || line.to_lowercase().contains(filter))
        .take(n)
        .map(|line| {
            if line.len() <= 1200 {
                line.to_string()
            } else {
                let mut end = 1200;
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
                format!("{}…", &line[..end])
            }
        })
        .collect();
    lines.reverse();
    Ok(lines)
}

fn push_secret(out: &mut BTreeSet<String>, value: &str) {
    let trimmed = value.trim();
    if trimmed.len() >= 6 {
        out.insert(trimmed.to_string());
    }
}

pub(crate) fn collect_secrets(s: &crate::settings::Settings) -> Vec<String> {
    let mut set = BTreeSet::new();
    push_secret(&mut set, &s.openai_key);
    push_secret(&mut set, &s.gemini_key);
    for key in &s.gemini_keys {
        push_secret(&mut set, key);
    }
    push_secret(&mut set, &s.grok_key);
    push_secret(&mut set, &s.elevenlabs_key);
    for entry in &s.eleven_keys {
        push_secret(&mut set, &entry.key);
    }
    push_secret(&mut set, &s.yandex_token);
    push_secret(&mut set, &s.vless);
    for line in s.vless.lines() {
        if let Some((key,value)) = line.split_once('=')
            && matches!(key.trim().to_ascii_lowercase().as_str(), "privatekey" | "presharedkey" | "publickey" | "endpoint") {
            push_secret(&mut set, value.split(['#', ';']).next().unwrap_or("").trim());
        }
    }
    if let Some((_, rest)) = s.vless.trim().split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if let Some((userinfo, _)) = authority.rsplit_once('@')
            && let Some((_, pass)) = userinfo.split_once(':')
        {
            push_secret(&mut set, pass);
            let decoded = super::state::pct(pass);
            push_secret(&mut set, &decoded);
        }
    }
    for sub in &s.vpn_subscriptions {
        push_secret(&mut set, &sub.url);
        for node in &sub.nodes {
            push_secret(&mut set, &node.link);
        }
    }
    for server in &s.mcp_servers {
        push_secret(&mut set, &server.token);
        push_secret(&mut set, &server.url);
        // Ключ бывает и частью адреса: сервер может вернуть его в тексте ошибки.
        for part in server.url.split(['/', '?', '&', '=']).filter(|part| part.len() >= 12 && part.bytes().any(|b| b.is_ascii_digit()) && !part.contains('.')) {
            push_secret(&mut set, part);
        }
    }
    push_secret(&mut set, &s.password_hash);
    push_secret(&mut set, &s.session_key);
    push_secret(&mut set, &s.ha_bridge_token);

    if let Some(token) = s.home_assistant.get("token").and_then(Value::as_str) {
        push_secret(&mut set, token);
    }
    for field in ["refresh", "access", "id_token", "email"] {
        if let Some(val) = s.chatgpt.get(field).and_then(Value::as_str) {
            push_secret(&mut set, val);
        }
        for account in &s.chatgpt_accounts {
            if let Some(val) = account.auth.get(field).and_then(Value::as_str) {
                push_secret(&mut set, val);
            }
        }
    }
    for field in ["ssecurity", "service_token", "passToken"] {
        if let Some(val) = s.xiaomi.get(field).and_then(Value::as_str) {
            push_secret(&mut set, val);
        }
    }
    for field in ["refresh_token", "access_token", "secret"] {
        if let Some(val) = s.tuya.get(field).and_then(Value::as_str) {
            push_secret(&mut set, val);
        }
    }

    let mut list: Vec<String> = set.into_iter().collect();
    list.sort_by(|a, b| b.len().cmp(&a.len()));
    list
}

fn token_end(s: &str, start: usize) -> usize {
    for (idx, ch) in s[start..].char_indices() {
        if ch.is_whitespace() || matches!(ch, '&' | '"' | '\'' | ',' | ')' | ']' | '}' | '<' | '>') {
            return start + idx;
        }
    }
    s.len()
}

fn header_line_end(s: &str, start: usize) -> usize {
    for (idx, ch) in s[start..].char_indices() {
        if matches!(ch, '\r' | '\n' | '"' | '\'' | ',' | ')' | ']' | '}') {
            return start + idx;
        }
    }
    s.len()
}

/// Вырезает явные секреты и типовые шаблоны ключей/ссылок VPN/токенов из диагностического текста.
pub(crate) fn redact_secrets(text: &str, extra_secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in extra_secrets {
        if secret.len() >= 6 && out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), "[REDACTED]");
        }
    }

    #[derive(Clone, Copy)]
    enum Kind {
        WholeToken,
        GoogleAuthKey,
        UrlWithAuth,
        KeepPrefix,
        Jwt,
        AuthHeader,
        CookieHeader,
    }

    const PATTERNS: &[(&str, Kind)] = &[
        ("vless://", Kind::WholeToken),
        ("socks5://", Kind::WholeToken),
        ("socks5h://", Kind::WholeToken),
        ("http://", Kind::UrlWithAuth),
        ("https://", Kind::UrlWithAuth),
        ("vmess://", Kind::WholeToken),
        ("trojan://", Kind::WholeToken),
        ("ss://", Kind::WholeToken),
        ("aiza", Kind::WholeToken),
        ("aq.", Kind::GoogleAuthKey),
        ("sk-", Kind::WholeToken),
        ("xai-", Kind::WholeToken),
        ("eyj", Kind::Jwt),
        ("bearer ", Kind::KeepPrefix),
        ("authorization:", Kind::AuthHeader),
        ("cookie:", Kind::CookieHeader),
        ("refresh_token=", Kind::KeepPrefix),
        ("access_token=", Kind::KeepPrefix),
        ("password=", Kind::KeepPrefix),
        ("secret=", Kind::KeepPrefix),
        ("token=", Kind::KeepPrefix),
        ("key=", Kind::KeepPrefix),
    ];

    let mut cursor = 0;
    while cursor < out.len() {
        let slice = &out[cursor..];
        let lower = slice.to_ascii_lowercase();
        let mut best: Option<(usize, usize, Kind)> = None;
        for &(pat, kind) in PATTERNS {
            if let Some(rel) = lower.find(pat) {
                let start = cursor + rel;
                if !out.is_char_boundary(start) || !out.is_char_boundary(start + pat.len()) {
                    continue;
                }
                if best.is_none_or(|(b_start, _, _)| start < b_start) {
                    best = Some((start, pat.len(), kind));
                }
            }
        }
        let Some((start, plen, kind)) = best else {
            break;
        };

        let after_pat = start + plen;
        let (repl_start, repl_end) = match kind {
            Kind::WholeToken => (start, token_end(&out, after_pat)),
            Kind::GoogleAuthKey => {
                let end = token_end(&out, start);
                let tok = &out[start..end];
                let prev_ok = start == 0 || !out.as_bytes()[start - 1].is_ascii_alphanumeric();
                if prev_ok && tok.starts_with("AQ.") && tok.len() >= 20 {
                    (start, end)
                } else {
                    cursor = after_pat;
                    continue;
                }
            }
            Kind::UrlWithAuth => {
                let end = token_end(&out, after_pat);
                let authority = out[after_pat..end]
                    .split(['/', '?', '#'])
                    .next()
                    .unwrap_or("");
                if authority.contains('@') {
                    (start, end)
                } else {
                    cursor = after_pat;
                    continue;
                }
            }
            Kind::KeepPrefix => {
                let end = token_end(&out, after_pat);
                if end == after_pat {
                    cursor = after_pat;
                    continue;
                }
                (after_pat, end)
            }
            Kind::Jwt => {
                let end = token_end(&out, start);
                let tok = &out[start..end];
                if tok.len() >= 24 && tok.contains('.') {
                    (start, end)
                } else {
                    cursor = after_pat;
                    continue;
                }
            }
            Kind::AuthHeader => {
                let mut val_start = after_pat;
                while val_start < out.len() && matches!(out.as_bytes()[val_start], b' ' | b'\t') {
                    val_start += 1;
                }
                let end = {
                    let tail_lower = out[val_start..].to_ascii_lowercase();
                    if let Some(scheme_len) = ["bearer ", "basic ", "token "]
                        .iter()
                        .find(|p| tail_lower.starts_with(**p))
                        .map(|p| p.len())
                    {
                        token_end(&out, val_start + scheme_len)
                    } else {
                        token_end(&out, val_start)
                    }
                };
                if end <= val_start {
                    cursor = after_pat;
                    continue;
                }
                (val_start, end)
            }
            Kind::CookieHeader => {
                let mut val_start = after_pat;
                while val_start < out.len() && matches!(out.as_bytes()[val_start], b' ' | b'\t') {
                    val_start += 1;
                }
                let end = header_line_end(&out, val_start);
                if end <= val_start {
                    cursor = after_pat;
                    continue;
                }
                (val_start, end)
            }
        };

        out.replace_range(repl_start..repl_end, "[REDACTED]");
        cursor = repl_start + "[REDACTED]".len();
    }

    out
}

/// Слова ключей настроек, значения которых могут быть личными или секретными:
/// такие поля в отчёт не попадают совсем (для списков пишется только количество).
const PRIVATE_KEY_WORDS: &[&str] = &[
    "key", "keys", "token", "tokens", "secret", "password", "hash", "session", "vless", "url", "urls", "link", "links",
    "email", "city", "room", "name", "names", "prompt", "lat", "lon", "latitude", "longitude", "coord", "coords",
    "address", "host", "ip", "mac", "phone", "uid", "puid", "device", "serial", "account", "auth", "cookie", "cookies",
    "note", "text", "title", "label", "timezone", "tz", "ssid", "wifi", "id", "ids", "owner", "user", "login",
];

fn private_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| PRIVATE_KEY_WORDS.contains(&w))
}

/// Разделы настроек, которые разбираются отдельно (ключи, аккаунты, профили) или целиком личные.
const SKIP_SETTINGS: &[&str] = &[
    "profiles", "chatgpt", "chatgpt_accounts", "xiaomi", "tuya", "home_assistant", "vpn_subscriptions", "eleven_keys",
    "gemini_voice_likes", "bio", "plugins",
];

fn enum_like(s: &str) -> bool {
    s.len() <= 48 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '+' | '#'))
}

/// Все настройки-флаги и числа (до двух уровней вложенности) без строк с личными данными.
fn flat_settings(value: &Value, prefix: &str, depth: usize, out: &mut Vec<String>) {
    let Some(map) = value.as_object() else { return };
    for (key, val) in map {
        if depth == 0 && SKIP_SETTINGS.contains(&key.as_str()) {
            continue;
        }
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        match val {
            Value::Array(items) => out.push(format!("{path}: [{} шт.]", items.len())),
            _ if private_key(key) => {}
            Value::Bool(_) | Value::Number(_) | Value::Null => out.push(format!("{path}: {val}")),
            Value::String(s) if s.is_empty() => out.push(format!("{path}: \"\"")),
            Value::String(s) if enum_like(s) => out.push(format!("{path}: {s}")),
            Value::String(s) => out.push(format!("{path}: (текст, {} симв.)", s.chars().count())),
            Value::Object(_) if depth < 2 => flat_settings(val, &path, depth + 1, out),
            Value::Object(o) => out.push(format!("{path}: {{{} полей}}", o.len())),
        }
    }
}

fn settings_section(s: &crate::settings::Settings) -> String {
    let mut lines = vec![];
    flat_settings(&serde_json::to_value(s).unwrap_or(Value::Null), "", 0, &mut lines);
    lines.join("\n")
}

fn short(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn profiles_section(s: &crate::settings::Settings) -> String {
    let active = s.active_profile();
    let mut out = String::new();
    for (i, p) in s.profiles.iter().enumerate() {
        let _ = writeln!(
            out,
            "profile #{i}{}: engine={} mode={} classic={} live_model={} gemini_models=[{}] voice={} voice_fallback={} backend_model={} effort={} web_search={} priority={} idle_s={} stt_silence_s={}",
            if p.id == active.id { " (активный)" } else { "" },
            p.engine,
            p.mode,
            p.is_classic(),
            p.live_model,
            p.gemini_models.join(","),
            p.voice,
            p.voice_fallback,
            p.backend_model,
            p.effort,
            p.web_search,
            p.priority,
            p.idle_s,
            p.effective_stt_silence_s(),
        );
        let _ = writeln!(
            out,
            "  stt={}/{} llm={}/{} plugin={} tts={}/{} tts_voice={} volume={} eleven_boost={:?} prompt_len={} own_city={} own_timezone={} own_led={} extra_keys={}",
            p.effective_stt_engine(),
            p.stt_model,
            p.effective_llm_engine(),
            p.llm_model,
            p.llm_plugin,
            p.effective_tts_engine(),
            p.tts_model,
            p.tts_voice,
            p.volume,
            p.eleven_volume_boost,
            p.prompt.chars().count(),
            !p.city.is_empty(),
            !p.timezone.is_empty(),
            p.led.is_some(),
            p.extra.len(),
        );
    }
    if out.is_empty() {
        out.push_str("(профилей нет)");
    }
    out
}

fn tail_of(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() {
        "нет".into()
    } else {
        format!("есть ({})", crate::gemini_pool::key_tail(key))
    }
}

fn keys_section(app: &App, s: &crate::settings::Settings) -> String {
    let mut out = String::new();
    let tz = app.store.timezone();
    let active = s.active_profile();
    let gemini_profile = if active.engine == "gemini" {
        active.clone()
    } else {
        s.profiles.iter().find(|p| p.engine == "gemini").cloned().unwrap_or_else(|| active.clone())
    };
    let checked = crate::gemini_pool::selected_live_models(&gemini_profile);
    let catalog_models: Vec<(String, String)> = super::state::catalog()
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
    let keys = crate::gemini_pool::effective_keys(&s.gemini_keys, &s.gemini_key);
    let _ = writeln!(out, "gemini: ключей {}, модели профиля: [{}]", keys.len(), checked.join(", "));
    if !keys.is_empty() {
        let summary = app.engine.gemini_pool.pool_summary(&keys, &s.gemini_key, &checked, &catalog_models, &tz);
        for m in summary["models"].as_array().into_iter().flatten() {
            let _ = writeln!(
                out,
                "  модель {}{}: {} ({}), свободно {}/{}{}",
                short(&m["id"]),
                if m["checked"] == true { " [в профиле]" } else { "" },
                short(&m["status"]),
                short(&m["label"]),
                short(&m["free_keys"]),
                short(&m["total_keys"]),
                match m["next_until"].as_i64() {
                    Some(t) if t > 0 => format!(", до {t}"),
                    _ => String::new(),
                }
            );
        }
        let snapshot = app.engine.gemini_pool.snapshot(&keys, &s.gemini_key, &checked, &catalog_models, &tz);
        for (i, k) in snapshot.iter().enumerate() {
            let _ = writeln!(
                out,
                "  ключ #{i} {}{}: {} {} (потрачено моделей {}/{}){}",
                short(&k["tail"]),
                if k["active"] == true { " [активный]" } else { "" },
                short(&k["status"]),
                short(&k["label"]),
                short(&k["spent"]),
                short(&k["models"]),
                match k["until"].as_i64() {
                    Some(t) if t > 0 => format!(", до {t}"),
                    _ => String::new(),
                }
            );
            for st in k["model_states"].as_array().into_iter().flatten() {
                let _ = writeln!(out, "    {}", serde_json::to_string(st).unwrap_or_default());
            }
        }
    }
    let _ = writeln!(out, "openai: {}", tail_of(&s.openai_key));
    let _ = writeln!(out, "grok: {}", tail_of(&s.grok_key));
    let now = crate::gemini_pool::now_unix();
    let _ = writeln!(out, "elevenlabs: ключей {}", s.eleven_keys.len());
    for (i, k) in s.eleven_keys.iter().enumerate() {
        let _ = writeln!(
            out,
            "  ключ #{i} {}{}{}",
            crate::gemini_pool::key_tail(&k.key),
            if k.key == s.elevenlabs_key { " [активный]" } else { "" },
            if k.until != 0 && now < k.until { format!(": пауза до {} ({})", k.until, k.why) } else { ": готов".into() }
        );
    }
    let chatgpt = crate::chatgpt_accounts::summary(s);
    let accounts = chatgpt["accounts"].as_array().cloned().unwrap_or_default();
    let _ = writeln!(
        out,
        "chatgpt: аккаунтов {}, автопереключение {}, вход в активный: {}",
        accounts.len(),
        short(&chatgpt["auto_switch"]),
        crate::settings::has_all(&s.chatgpt, &["refresh", "account"])
    );
    for (i, a) in accounts.iter().enumerate() {
        let _ = writeln!(
            out,
            "  аккаунт #{i}{}: план {}, статус {}, retry_after {}, сервисы {}, live {}",
            if a["active"] == true { " [активный]" } else { "" },
            short(&a["plan"]),
            short(&a["status"]),
            short(&a["retry_after"]),
            short(&a["services"]),
            short(&a["live_stats"]),
        );
    }
    let ha = &s.home_assistant;
    let _ = writeln!(
        out,
        "yandex_token: {}, home_assistant: адрес {}, токен {}, xiaomi: {}, tuya: {}",
        if s.yandex_token.trim().is_empty() { "нет" } else { "есть" },
        if ha.get("url").and_then(Value::as_str).is_some_and(|u| !u.trim().is_empty()) { "задан" } else { "нет" },
        if ha.get("token").and_then(Value::as_str).is_some_and(|u| !u.trim().is_empty()) { "есть" } else { "нет" },
        if s.xiaomi.as_object().is_some_and(|o| !o.is_empty()) { "настроен" } else { "нет" },
        if s.tuya.as_object().is_some_and(|o| !o.is_empty()) { "настроен" } else { "нет" },
    );
    out
}

fn network_section(app: &App, s: &crate::settings::Settings) -> String {
    let mut out = String::new();
    let (_, vless_error) = app.proxy.status();
    let _ = writeln!(
        out,
        "vless: {}, подписок VPN {}, узлов в подписках {}{}",
        if s.vless.trim().is_empty() { "нет" } else { "задан" },
        s.vpn_subscriptions.len(),
        s.vpn_subscriptions.iter().map(|x| x.nodes.len()).sum::<usize>(),
        if vless_error.is_empty() { String::new() } else { format!(", ошибка: {vless_error}") }
    );
    for sub in &s.vpn_subscriptions {
        if !sub.error.is_empty() {
            let _ = writeln!(out, "  подписка: ошибка {}", sub.error);
        }
    }
    for (id, title, _) in super::state::NET_SERVICES {
        let route = match app.proxy.route(id) {
            crate::vpn::Route::Direct => "напрямую".to_string(),
            crate::vpn::Route::Tunnel(_) => "через VPN".to_string(),
            crate::vpn::Route::Blocked(why) => format!("заблокировано: {why}"),
        };
        let _ = writeln!(out, "{id} ({title}): vpn={} → {route}", super::state::use_vpn(s, id));
    }
    out
}

/// Статус плагина без личного: там бывают имя, логин или название аккаунта (#396). Сбой и просьбу
/// что-то настроить оставляем целиком.
fn plugin_status(text: &str) -> String {
    const TROUBLE: [&str; 13] = ["нужен", "нужна", "нужно", "нет ", "не ", "неверн", "укажи", "введи", "конфликт", "ошибка", "сбой", "error", "http"];
    const STATE: [&str; 10] = ["на связи", "подключ", "отключ", "включ", "выключ", "готов", "работа", "запуск", "загру", "ожида"];
    let (text, low) = (text.trim(), text.trim().to_lowercase());
    if text.is_empty() || TROUBLE.iter().any(|w| low.starts_with(w)) || low.contains("ограничил") {
        return text.into();
    }
    if !STATE.iter().any(|w| low.starts_with(w)) {
        return format!("[скрыт, символов: {}]", text.chars().count());
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let plain = words.windows(2).take_while(|w| !w[0].ends_with(':') && w[1].chars().all(|c| matches!(c, 'а'..='я' | 'ё' | '0'..='9' | '.' | ',' | '%' | '/'))).count() + 1;
    let kept = words[..plain].join(" ");
    if plain == words.len() { kept } else { format!("{kept} […]") }
}

/// Идентификатор колонки в журналах Алисы: в хвосте, который попадёт в отчёт, подписи рядом может и не быть.
fn alice_device_ids(log: &str) -> Vec<String> {
    let re = regex_lite::Regex::new(r"(?:deviceId=|Receiver-|endpointId=|endpoint id=|for endpoint |Stop discoveryItem |Queue connecting to |discoveryItem )([A-Za-z0-9_-]{8,})").expect("device id regex");
    let mut ids: Vec<String> = re.captures_iter(log).map(|c| c[1].to_string())
        .filter(|id| id.bytes().any(|b| b.is_ascii_digit()) && id.bytes().any(|b| b.is_ascii_alphabetic())).collect();
    ids.sort_by_key(|id| std::cmp::Reverse(id.len()));
    ids.dedup();
    ids
}

fn plugins_section(app: &App) -> String {
    let mut out = String::new();
    for p in app.plugins.list() {
        let _ = writeln!(
            out,
            "{} {} kind={} enabled={} running={} official={} source={} size_kb={}{}{}",
            short(&p["id"]),
            short(&p["version"]),
            short(&p["kind"]),
            short(&p["enabled"]),
            short(&p["running"]),
            short(&p["official"]),
            short(&p["source"]),
            p["size"].as_u64().unwrap_or(0) / 1024,
            p.get("status").map(|v| format!(" status={}", plugin_status(&short(v)))).unwrap_or_default(),
            p.get("error").map(|v| format!(" error={}", short(v))).unwrap_or_default(),
        );
    }
    if out.is_empty() {
        out.push_str("(плагинов нет)");
    }
    out
}

fn runtime_section(app: &App, s: &crate::settings::Settings) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "разговор_идёт: {}", app.engine.talking());
    let _ = writeln!(out, "музыка_играет: {}", app.engine.music_playing());
    let _ = writeln!(out, "перебивание_голосом: {}", s.voice_barge_in);
    let _ = writeln!(out, "эхо_по_сырому_микрофону: {}, три_канала_рядом_с_алисой: {}, алиса_не_слышит: {}", s.echo_raw_mic, s.alice_wake_channels, s.alice_deaf);
    let _ = writeln!(out, "молчать_когда_говорят_о_нём: {}, не_отвлекаться_на_чужие_имена: {}, шёпот_на_шёпот: {}", s.ignore_mentions, s.keep_assistant, s.whisper_reply);
    let _ = writeln!(out, "быстрый_отклик: {}", serde_json::to_string(&app.engine.wake_reply_status()).unwrap_or_default());
    let _ = writeln!(out, "таймеров: {}", app.timers.list().len());
    if app.engine.music.phone.playing() {
        let level = app.engine.music.phone.volume_percent()
            .map(|v| format!("{v}%")).unwrap_or_else(|| "не передаётся".into());
        let _ = writeln!(out, "Bluetooth: громкость телефона {level}, приглушение колонки {}", crate::speakervol::is_ducked());
    }
    let _ = writeln!(
        out,
        "штатные_слова_работают: алиса={} яндекс={}, «Алиса» отдана Джарвису: {}",
        app.engine.alice_wake_available(),
        app.engine.yandex_wake_available(),
        crate::engine::Engine::alice_word_free()
    );
    let (load, off) = crate::wake::backup_load();
    let load = load.map_or_else(|| "не измерена".into(), |p| format!("{p}% ядра"));
    let _ = writeln!(out, "вторая_модель_Джарвис: нагрузка {load}, выключена из-за нагрузки: {off}");
    out
}

fn journal_section(app: &App, tz: &jiff::tz::TimeZone) -> String {
    let mut out = String::new();
    let mut turns = app.engine.journal.items(40);
    turns.reverse();
    for t in turns {
        let time = jiff::Timestamp::from_millisecond((t.ts * 1000.0) as i64)
            .map(|ts| ts.to_zoned(tz.clone()).strftime("%m-%d %H:%M:%S").to_string())
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{time} route={} model={} live={} audio_s={:.1} вопрос={} симв. ответ={} симв.{}",
            t.route,
            t.model,
            t.live,
            t.audio_s,
            t.text.chars().count(),
            t.answer.chars().count(),
            if t.error.is_empty() { String::new() } else { format!(" ошибка={}", t.error.chars().take(300).collect::<String>()) }
        );
    }
    if out.is_empty() {
        out.push_str("(журнал пуст)");
    }
    out
}

/// Окружение колонки: файлы, процессы, память, нагрузка. Только факты о системе.
fn environment_section(data_dir: &Path) -> String {
    let mut out = String::new();
    let read = |p: &str| std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default();
    let _ = writeln!(out, "kernel: {}", read("/proc/sys/kernel/osrelease"));
    let _ = writeln!(out, "loadavg: {}", read("/proc/loadavg"));
    let _ = writeln!(out, "proc_uptime: {}", read("/proc/uptime"));
    let mem = read("/proc/meminfo");
    for line in mem.lines().filter(|l| ["MemTotal:", "MemAvailable:", "SwapTotal:", "SwapFree:"].iter().any(|p| l.starts_with(p))) {
        let _ = writeln!(out, "{}", line.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    let files: Vec<(String, PathBuf)> = vec![
        ("/usr/bin/aplay".into(), PathBuf::from("/usr/bin/aplay")),
        ("/system/bin/tinyplay".into(), PathBuf::from("/system/bin/tinyplay")),
        ("mini1-pcm".into(), data_dir.join("mini1-pcm")),
        ("spotcmd".into(), data_dir.join("spotcmd")),
        ("jarvis-vqe".into(), data_dir.join("jarvis-vqe")),
        ("jarvis-bio".into(), data_dir.join("jarvis-bio")),
        ("vqe_tap.so".into(), data_dir.join("vqe_tap.so")),
        ("no-alice".into(), data_dir.join("no-alice")),
        ("/tmp/jarvisd/mic.sock".into(), PathBuf::from("/tmp/jarvisd/mic.sock")),
    ];
    for (name, path) in files {
        let _ = writeln!(out, "file {name}: {}", if path.exists() { "есть" } else { "нет" });
    }
    let count = |dir: PathBuf| std::fs::read_dir(dir).map(|d| d.flatten().count()).ok();
    for dir in ["wake-replies", "voice-samples", "wake", "models", "plugins"] {
        match count(data_dir.join(dir)) {
            Some(n) => {
                let _ = writeln!(out, "dir {dir}: {n} файлов");
            }
            None => {
                let _ = writeln!(out, "dir {dir}: нет");
            }
        }
    }
    let wanted = ["jarvisd", "maind", "mediad", "jarvis-vqe", "spotcmd", "aplay", "mini1-pcm", "quasar", "youtube", "plugin"];
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    if let Ok(dir) = std::fs::read_dir("/proc") {
        for entry in dir.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let comm = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default().trim().to_string();
            if wanted.iter().any(|w| comm.contains(w)) {
                *seen.entry(comm).or_default() += 1;
            }
        }
    }
    let procs: Vec<String> = seen.iter().map(|(k, v)| format!("{k}×{v}")).collect();
    let _ = writeln!(out, "processes: {}", if procs.is_empty() { "(не найдены)".into() } else { procs.join(", ") });
    for card in [
        "card0/pcm0p/sub0/status",
        "card0/pcm0c/sub0/status",
        "card0/pcm1c/sub0/status",
        "card0/pcm2c/sub0/status",
    ] {
        let state = read(&format!("/proc/asound/{card}"));
        let first = state.lines().next().unwrap_or("нет").to_string();
        let _ = writeln!(out, "asound {card}: {first}");
    }
    let qver = [
        "/system/vendor/quasar/version_full",
        "/system/vendor/quasar/VERSION",
        "/system/vendor/quasar/version",
        "/system/vendor/quasar/BUILD",
        "/etc/yandex-release",
        "/etc/version",
    ]
        .into_iter()
        .find_map(|p| {
            let v = read(p);
            if v.is_empty() { None } else { Some(format!("{p}={}", v.lines().next().unwrap_or(""))) }
        })
        .unwrap_or_else(|| "(нет)".into());
    let _ = writeln!(out, "quasar_version: {qver}");
    let _ = writeln!(
        out,
        "quasar_run_sh: {}",
        if Path::new("/system/vendor/quasar/run.sh").exists() { "есть" } else { "нет" }
    );
    let jsh_features = match std::fs::read_to_string(data_dir.join("jarvisd.sh")) {
        Ok(text) => format!(
            "apply_mode={} reboot={} qlib_path={}",
            text.contains("apply_mode"),
            text.contains("reboot)"),
            text.contains("/system/vendor/quasar/lib:")
        ),
        Err(_) => "(нет)".into(),
    };
    let _ = writeln!(out, "jarvisd.sh_features: {jsh_features}");
    let mut qlibs = Vec::new();
    for dir in ["/system/vendor/quasar/libs", "/system/vendor/quasar/lib", "/system/vendor/lib"] {
        if let Ok(rd) = std::fs::read_dir(dir) {
            let mut so: Vec<String> = rd
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.contains(".so"))
                .collect();
            so.sort();
            let interesting: Vec<String> = so
                .iter()
                .filter(|n| {
                    ["evil", "vqe", "asound", "tflite", "speechkit", "bio", "onnx"]
                        .iter()
                        .any(|k| n.to_ascii_lowercase().contains(k))
                })
                .take(12)
                .cloned()
                .collect();
            qlibs.push(format!("{dir}(total={}, matched=[{}])", so.len(), interesting.join(",")));
        }
    }
    let _ = writeln!(out, "quasar_libs: {}", if qlibs.is_empty() { "(нет)".into() } else { qlibs.join("; ") });
    let models = |kind: &str| {
        let all = crate::cmdspot::activation_model_dirs_for(kind);
        if all.is_empty() {
            "(нет)".to_string()
        } else {
            all.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(",")
        }
    };
    let _ = writeln!(out, "spotter_models: alisa=[{}] yandex=[{}]", models("alisa"), models("yandex"));
    // только имена файлов: какое устройство моделей у этой прошивки (flags/multiflags, части 0/1)
    for kind in ["alisa", "yandex"] {
        let dir = Path::new("/system/vendor/quasar/spotter_models/activation").join(kind);
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut names: Vec<String> = Vec::new();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir() {
                let mut sub: Vec<String> = std::fs::read_dir(e.path())
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|s| s.file_name().to_string_lossy().into_owned())
                    .collect();
                sub.sort();
                sub.truncate(10);
                names.push(format!("{name}/{{{}}}", sub.join(",")));
            } else {
                names.push(name);
            }
        }
        names.sort();
        names.truncate(16);
        let _ = writeln!(out, "spotter_layout {kind}: {}", names.join(" "));
    }
    let vqe_pid = read("/tmp/jarvisd/vqe.pid");
    let vqe_alive = !vqe_pid.is_empty() && Path::new("/proc").join(&vqe_pid).exists();
    let _ = writeln!(out, "jarvis_vqe_pid: {} alive={}", if vqe_pid.is_empty() { "(нет)" } else { &vqe_pid }, vqe_alive);
    // Без vqe.ctl ядро не видит jarvis-vqe: выключены «Алиса»/«Яндекс» и проверка микрофонов (#308).
    let _ = writeln!(out, "vqe_ctl: {}", if crate::vqe_ctl::ctl_path().exists() { "есть" } else { "нет" });
    let leds = sysfs_led_names();
    let _ = writeln!(out, "leds_sysfs: {}", if leds.is_empty() { "(нет)".into() } else { leds.join(", ") });
    let fbs: Vec<String> = sysfs_framebuffers()
        .into_iter()
        .map(|fb| {
            format!(
                "{}(name={},size={},stride={})",
                fb["dev"].as_str().unwrap_or(""),
                fb["name"].as_str().unwrap_or(""),
                fb["virtual_size"].as_str().unwrap_or(""),
                fb["stride"].as_str().unwrap_or("")
            )
        })
        .collect();
    let _ = writeln!(out, "framebuffers: {}", if fbs.is_empty() { "(нет)".into() } else { fbs.join(", ") });
    if crate::vqe_ctl::is_standalone_vqe() {
        let vs = match crate::vqe_ctl::status() {
            Some(st) => format!(
                "preset={} fallback_raw={} degraded={} frames={} xruns={} muted={}",
                st.preset, st.fallback_raw, st.degraded, st.frames, st.xruns, st.muted
            ),
            None => "(нет ответа)".into(),
        };
        let _ = writeln!(out, "vqe_status: {vs}");
    }
    let mics_raw = read("/tmp/jarvisd/mics.txt");
    let mut mics_tail: Vec<&str> = mics_raw.lines().map(str::trim).filter(|l| !l.is_empty()).rev().take(5).collect();
    mics_tail.reverse();
    let _ = writeln!(out, "mics_txt: {}", if mics_tail.is_empty() { "(нет)".into() } else { mics_tail.join(" | ") });
    out
}

/// Убирает личные данные из готового текста отчёта: почты, IP и MAC, телефоны, длинные номера,
/// идентификаторы устройств и аккаунтов, координаты, адреса динамического DNS, длинные фразы
/// пользователя и заданные слова (город, комната, адрес Home Assistant).
pub(crate) fn scrub_personal(text: &str, private_words: &[String]) -> String {
    use regex_lite::{Captures, Regex};
    let mut out = text.to_string();
    for word in private_words {
        let word = word.trim();
        if word.chars().count() >= 4 {
            out = out.replace(word, "[PRIVATE]");
        }
    }
    let rules: &[(&str, &str)] = &[
        (r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}", "[EMAIL]"),
        (r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b", "[UUID]"),
        (r"(?i)\b[0-9a-f]{2}(?::[0-9a-f]{2}){5}\b", "[MAC]"),
        (r"(?i)\b[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){5,7}\b", "[IPV6]"),
        (r"(?i)\b(?:[0-9a-f]{1,4}:){1,6}:[0-9a-f]{1,4}(?::[0-9a-f]{1,4})*\b", "[IPV6]"),
        (r"(?i)\b[a-z]{0,4}[0-9a-f]{16,}\b", "[ID]"),
        (r#"(?i)\b(ssid|essid|network_name|wifi_name)(["']?\s*[:=]\s*["']?)[^\s,;"'\]}]+"#, "$1$2[SSID]"),
        (r#"(?i)("?(?:lat|lon|lng|latitude|longitude)"?\s*[:=]\s*)-?\d+\.\d+"#, "$1[GEO]"),
        (r"(?i)\b[a-z0-9-]+\.(?:duckdns\.org|ddns\.net|no-ip\.[a-z]+|dyndns\.[a-z]+|keenetic\.[a-z]+|freeddns\.org|synology\.me)\b", "[HOST]"),
        (r"-?\b\d{1,3}\.\d{4,}\s*,\s*-?\d{1,3}\.\d{4,}\b", "[GEO]"),
        (r"\+\d[\d\s()-]{8,}\d", "[PHONE]"),
        (r"\b\d{11,}\b", "[NUM]"),
    ];
    for (pattern, repl) in rules {
        let re = Regex::new(pattern).expect("scrub regex");
        out = re.replace_all(&out, *repl).into_owned();
    }
    let ip = Regex::new(r"\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\b").expect("ip regex");
    out = ip
        .replace_all(&out, |c: &Captures| {
            let whole = &c[0];
            // Версия из четырёх чисел (0.11.8.1) — не адрес.
            if c[1] == *"0" || c[1] == *"127" || whole == "0.0.0.0" || whole == crate::version().trim_start_matches('v') || c.iter().skip(1).flatten().any(|m| m.as_str().parse::<u16>().map_or(true, |n| n > 255)) {
                whole.to_string()
            } else {
                "[IP]".to_string()
            }
        })
        .into_owned();
    let ids = Regex::new(r#"(?i)\b(puid|uid|user_id|userid|device_id|deviceid|serial|serial_number|account_id|owner_id|quasar_id|chat_id)(["']?\s*[:=]\s*["']?)([A-Za-z0-9_-]{4,})"#).expect("id regex");
    out = ids.replace_all(&out, "$1$2[ID]").into_owned();
    let quotes = Regex::new(r"«([^»\n]*)»").expect("quote regex");
    out = quotes
        .replace_all(&out, |c: &Captures| {
            let words = c[1].split_whitespace().count();
            if words > 6 { format!("«[фраза: {words} слов]»") } else { c[0].to_string() }
        })
        .into_owned();
    out
}

pub(crate) fn private_words(s: &crate::settings::Settings) -> Vec<String> {
    let mut words = vec![s.city.clone(), s.speaker_room.clone()];
    for p in &s.profiles {
        words.push(p.city.clone());
    }
    if let Some(url) = s.home_assistant.get("url").and_then(Value::as_str) {
        let host = url.split("://").nth(1).unwrap_or(url).split(['/', ':', '?']).next().unwrap_or("");
        words.push(host.to_string());
    }
    words.retain(|w| w.trim().chars().count() >= 4);
    words.sort_by_key(|w| std::cmp::Reverse(w.len()));
    words.dedup();
    words
}

pub(crate) struct ReportData {
    pub timestamp: String,
    pub version: String,
    pub arch: String,
    pub model_name: String,
    pub model_id: String,
    pub uptime_s: u64,
    pub no_alice: bool,
    pub mic_online: bool,
    pub mic_delivery: String,
    pub mic_muted: bool,
    pub mic_why: String,
    pub mic_seen: String,
    pub mic_diag: String,
    /// Сколько секунд назад обновлялся mic.sock.diag: без Алисы он не обновляется (#308).
    pub mic_diag_age_s: Option<u64>,
    pub leds_available: bool,
    pub wake_model_ready: bool,
    pub speaker_volume: i64,
    pub free_data_mb: u64,
    pub firmware: String,
    pub firmware_variant: String,
    pub profiles_count: usize,
    pub active_engine: String,
    pub active_model: String,
    pub active_classic: bool,
    pub active_idle_s: f64,
    pub active_stt_silence_s: f64,
    pub active_stt_engine: String,
    pub active_llm_engine: String,
    pub active_tts_engine: String,
    pub wake_enabled: bool,
    pub wake_sensitivity: i64,
    pub wake_check: bool,
    pub wake_interrupt: bool,
    pub wake_reply_enabled: bool,
    pub voice_error_alice: bool,
    pub mic_boost_db: i64,
    pub mic_gain_db: i64,
    pub own_voice: String,
    pub follow_up_s: f64,
    pub train_mode: bool,
    pub train_voice_review: bool,
    pub lan_only: bool,
    pub home_via: String,
    pub radio_off: bool,
    pub gemini_keys_count: usize,
    pub eleven_keys_count: usize,
    pub has_openai: bool,
    pub has_grok: bool,
    pub has_chatgpt: bool,
    pub has_vless: bool,
    pub vless_error: String,
    pub vpn_subscriptions_count: usize,
    pub vpn_enabled_services: Vec<String>,
    pub initial_audio: Value,
    pub plugins: Value,
    pub telemetry: Option<crate::telemetry::Point>,
    pub jarvis_log: Result<Vec<String>, String>,
    pub alice_log: Result<Vec<String>, String>,
    pub media_log: Result<Vec<String>, String>,
    /// Подробные разделы (профили, ключи, сеть, плагины, окружение, журнал) — уже без личных полей.
    pub sections: Vec<(String, String)>,
    /// Слова, которые надо вырезать из всего отчёта (город, комната, адрес Home Assistant).
    pub private_words: Vec<String>,
}

/// Сборка прошивки из /etc/os-release: по ней видно, что у двух одинаковых колонок разные версии Алисы.
pub(crate) fn firmware_build(os_release: &str) -> String {
    let field = |name: &str| {
        os_release.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .map(|v| v.trim().trim_matches(['"', '\'']))
            .filter(|v| !v.is_empty())
    };
    let system = [field("PRETTY_NAME"), field("BUILD_TYPE")].into_iter().flatten().collect::<Vec<_>>().join(", ");
    match field("BUILD_ID") {
        Some(build) if system.is_empty() => build.into(),
        Some(build) => format!("{build} ({system})"),
        None => system,
    }
}

pub(crate) fn render_report(data: &ReportData, extra_secrets: &[String]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# YaJarvis diagnostic report");
    let _ = writeln!(out, "generated_at: {}", data.timestamp);
    let _ = writeln!(
        out,
        "note: секреты и личные данные не включены: от ключей только последние 4 символа, VLESS-ссылки и токены заменены на [REDACTED], почты, IP, MAC, телефоны, ID устройств, координаты, город и длинные фразы пользователя вырезаны. Тексты разговоров не попадают в отчёт, только их длина."
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "[system]");
    let _ = writeln!(out, "version: {}", data.version);
    let _ = writeln!(out, "arch: {}", data.arch);
    let _ = writeln!(out, "model: {} ({})", data.model_name, data.model_id);
    if !data.firmware.is_empty() {
        let _ = writeln!(out, "firmware: {}", redact_secrets(&data.firmware, extra_secrets));
    }
    if !data.firmware_variant.is_empty() {
        let _ = writeln!(out, "firmware_variant: {}", redact_secrets(&data.firmware_variant, extra_secrets));
    }
    let _ = writeln!(out, "uptime_s: {}", data.uptime_s);
    let _ = writeln!(out, "no_alice: {}", data.no_alice);
    let _ = writeln!(out, "mic_online: {}", data.mic_online);
    let _ = writeln!(out, "mic_delivery: {}", data.mic_delivery);
    let _ = writeln!(out, "mic_muted: {}", data.mic_muted);
    if !data.mic_why.is_empty() {
        let _ = writeln!(out, "mic_why: {}", redact_secrets(&data.mic_why, extra_secrets));
    }
    let _ = writeln!(out, "leds_available: {}", data.leds_available);
    let _ = writeln!(out, "wake_model_ready: {}", data.wake_model_ready);
    let _ = writeln!(out, "speaker_volume: {}", data.speaker_volume);
    let _ = writeln!(out, "free_data_mb: {}", data.free_data_mb);
    let _ = writeln!(out);

    let _ = writeln!(out, "[settings]");
    let _ = writeln!(out, "profiles_count: {}", data.profiles_count);
    let _ = writeln!(out, "active_profile_engine: {}", data.active_engine);
    let _ = writeln!(out, "active_profile_model: {}", data.active_model);
    let _ = writeln!(out, "active_profile_classic: {}", data.active_classic);
    let _ = writeln!(out, "active_profile_idle_s: {}", data.active_idle_s);
    if data.active_classic {
        let _ = writeln!(out, "active_profile_stt_engine: {}", data.active_stt_engine);
        let _ = writeln!(out, "active_profile_llm_engine: {}", data.active_llm_engine);
        let _ = writeln!(out, "active_profile_tts_engine: {}", data.active_tts_engine);
        let _ = writeln!(out, "active_profile_stt_silence_s: {}", data.active_stt_silence_s);
    }
    let _ = writeln!(out, "wake_enabled: {}", data.wake_enabled);
    let _ = writeln!(out, "wake_sensitivity: {}", data.wake_sensitivity);
    let _ = writeln!(out, "wake_check: {}", data.wake_check);
    let _ = writeln!(out, "wake_interrupt: {}", data.wake_interrupt);
    let _ = writeln!(out, "wake_reply_enabled: {}", data.wake_reply_enabled);
    let _ = writeln!(out, "voice_error_alice: {}", data.voice_error_alice);
    let _ = writeln!(out, "mic_boost_db: {}", data.mic_boost_db);
    let _ = writeln!(out, "mic_gain_db: {}", data.mic_gain_db);
    let _ = writeln!(out, "own_voice: {}", data.own_voice);
    let _ = writeln!(out, "follow_up_s: {}", data.follow_up_s);
    let _ = writeln!(out, "train_mode: {}", data.train_mode);
    let _ = writeln!(out, "train_voice_review: {}", data.train_voice_review);
    let _ = writeln!(out, "lan_only: {}", data.lan_only);
    let _ = writeln!(out, "home_via: {}", data.home_via);
    let _ = writeln!(out, "radio_off: {}", data.radio_off);
    let _ = writeln!(out, "gemini_keys_count: {}", data.gemini_keys_count);
    let _ = writeln!(out, "eleven_keys_count: {}", data.eleven_keys_count);
    let _ = writeln!(out, "has_openai: {}", data.has_openai);
    let _ = writeln!(out, "has_grok: {}", data.has_grok);
    let _ = writeln!(out, "has_chatgpt: {}", data.has_chatgpt);
    let _ = writeln!(out, "has_vless: {}", data.has_vless);
    let _ = writeln!(out, "vpn_subscriptions_count: {}", data.vpn_subscriptions_count);
    if !data.vless_error.is_empty() {
        let _ = writeln!(
            out,
            "vless_error: {}",
            redact_secrets(&data.vless_error, extra_secrets)
        );
    }
    let _ = writeln!(
        out,
        "vpn_enabled_services: {}",
        if data.vpn_enabled_services.is_empty() {
            "(none)".to_string()
        } else {
            data.vpn_enabled_services.join(", ")
        }
    );
    let _ = writeln!(out);

    for (title, body) in &data.sections {
        let _ = writeln!(out, "[{title}]");
        let _ = writeln!(out, "{}", redact_secrets(&crate::logkeep::without_transcripts(body.trim_end()), extra_secrets));
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "[initial_audio]");
    let _ = writeln!(
        out,
        "{}",
        redact_secrets(
            &serde_json::to_string(&data.initial_audio).unwrap_or_else(|_| "null".into()),
            extra_secrets
        )
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "[plugins]");
    let _ = writeln!(
        out,
        "{}",
        redact_secrets(
            &serde_json::to_string(&data.plugins).unwrap_or_else(|_| "null".into()),
            extra_secrets
        )
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "[telemetry]");
    match &data.telemetry {
        Some(point) => {
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string(point).unwrap_or_else(|_| "null".into())
            );
        }
        None => {
            let _ = writeln!(out, "(данных телеметрии пока нет)");
        }
    }
    let _ = writeln!(out);

    if !data.mic_seen.is_empty() || !data.mic_diag.is_empty() {
        let _ = writeln!(out, "[mic_tap]");
        if !data.mic_seen.is_empty() {
            let _ = writeln!(out, "seen:\n{}", redact_secrets(&data.mic_seen, extra_secrets));
        }
        if !data.mic_diag.is_empty() {
            let age = data.mic_diag_age_s.map(|s| format!(" (обновлён {s} с назад)")).unwrap_or_default();
            let _ = writeln!(out, "diag{age}:\n{}", redact_secrets(&data.mic_diag, extra_secrets));
            if data.no_alice {
                let _ = writeln!(out, "note: diag пишет хук внутри Алисы; в режиме без Алисы файл не обновляется");
            }
        }
        let _ = writeln!(out);
    }

    let alice_title = if data.no_alice { "[maind.log (архив — Алиса выключена)]" } else { "[maind.log]" };
    for (title, lines) in [
        ("[jarvisd.log]", &data.jarvis_log),
        (alice_title, &data.alice_log),
        ("[mediad.log]", &data.media_log),
    ] {
        let _ = writeln!(out, "{title}");
        match lines {
            Ok(items) if !items.is_empty() => {
                for line in items {
                    if !crate::logkeep::contains_transcript(line) {
                        let _ = writeln!(out, "{}", redact_secrets(line, extra_secrets));
                    }
                }
            }
            Ok(_) => {
                let _ = writeln!(out, "(журнал пуст)");
            }
            Err(note) => {
                let _ = writeln!(out, "{note}");
            }
        }
        let _ = writeln!(out);
    }

    scrub_personal(&out, &data.private_words)
}

fn read_tap_note(path: &Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let slice = &bytes[..bytes.len().min(4096)];
    String::from_utf8_lossy(slice).trim().to_string()
}

pub async fn report(State(app): State<App>) -> Response {
    let s = app.store.get();
    // И токены из настроек плагинов: плагин мог напечатать ссылку с ним в общий журнал.
    let data_dir = app.data_dir.clone();
    let extra_secrets = tokio::task::spawn_blocking(move || crate::logkeep::known_secrets(&data_dir).0).await
        .unwrap_or_else(|_| collect_secrets(&s));
    let model = crate::hardware::station_model();
    let active = s.active_profile();
    let active_model = if !active.live_model.is_empty() {
        active.live_model.clone()
    } else if !active.llm_model.is_empty() {
        active.llm_model.clone()
    } else {
        active.backend_model.clone()
    };
    let (_, vless_error) = app.proxy.status();
    let vpn_enabled_services = super::state::NET_SERVICES
        .iter()
        .filter(|(id, _, _)| super::state::use_vpn(&s, id))
        .map(|(id, _, _)| (*id).to_string())
        .collect();

    let tz = app.store.timezone();
    let mut sections = vec![
        ("profiles".to_string(), profiles_section(&s)),
        ("keys".to_string(), keys_section(&app, &s)),
        ("network".to_string(), network_section(&app, &s)),
        ("plugins_detail".to_string(), plugins_section(&app)),
        ("saved_journal (переживает перезагрузку)".to_string(), crate::logkeep::tail(&app.data_dir, 200)),
        ("boot_log (запуски колонки, переживает перезагрузку)".to_string(), crate::logkeep::boot_log(&app.data_dir)),
        ("maintenance".to_string(), crate::maintenance::report_section(&app.data_dir)),
        ("runtime".to_string(), runtime_section(&app, &s)),
        ("settings_all".to_string(), settings_section(&s)),
    ];
    let env_dir = app.data_dir.clone();
    sections.push((
        "environment".to_string(),
        tokio::task::spawn_blocking(move || environment_section(&env_dir)).await.unwrap_or_default(),
    ));
    let voices = if app.engine.talking() {
        "идёт разговор, проверка пропущена".to_string()
    } else {
        let bio = app.bio.clone();
        tokio::task::spawn_blocking(move || bio.report()).await.unwrap_or_default()
    };
    sections.push(("voice_id (узнавание по голосу)".to_string(), voices));
    sections.push(("journal (последние реплики, без текста)".to_string(), journal_section(&app, &tz)));
    sections.push(("health".to_string(), crate::health::report(&crate::health::summary(), app.started.elapsed().as_secs())));

    let data_dir = app.data_dir.clone();
    let (speaker_volume, free_data_mb, mic_seen, mic_diag, mic_diag_age_s, jarvis_log, alice_log, media_log, station_ids, fw) =
        tokio::task::spawn_blocking(move || {
            let vol = super::vol();
            let free = crate::plugins::install::free_mb(&data_dir);
            let tap_seen = read_tap_note(Path::new("/tmp/jarvisd/mic.sock.seen"));
            let tap_diag = read_tap_note(Path::new("/tmp/jarvisd/mic.sock.diag"));
            let tap_diag_age = std::fs::metadata("/tmp/jarvisd/mic.sock.diag")
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|d| d.as_secs());
            let read_tail = |src: &str, max: usize| {
                tail(&log_path(&data_dir, src), max, "").map_err(|_| "(журнала нет)".to_string())
            };
            (
                vol,
                free,
                tap_seen,
                tap_diag,
                tap_diag_age,
                read_tail("jarvis", 800),
                read_tail("alice", 100),
                read_tail("media", 100),
                ["maind.log", "maind.log.1", "mediad.log"].iter()
                    .filter_map(|name| std::fs::read(Path::new("/data/quasar/daemons_logs").join(name)).ok())
                    .flat_map(|log| alice_device_ids(&String::from_utf8_lossy(&log))).collect::<Vec<_>>(),
                super::firmware_info::collect(),
            )
        })
        .await
        .unwrap_or((-1, 0, String::new(), String::new(), None, Err("(ошибка чтения)".into()), Err("(ошибка чтения)".into()), Err("(ошибка чтения)".into()), vec![], super::firmware_info::FirmwareInfo::default()));

    if !fw.section.is_empty() {
        sections.insert(0, ("firmware".to_string(), fw.section));
    }

    let payload = ReportData {
        timestamp: jiff::Timestamp::now().to_string(),
        version: crate::version().to_string(),
        arch: jarvis_station::arch().to_string(),
        model_name: model.name.to_string(),
        model_id: model.id.to_string(),
        uptime_s: app.started.elapsed().as_secs(),
        no_alice: app.data_dir.join("no-alice").exists() || s.standalone_no_alice,
        mic_online: app.engine.mic.online(),
        mic_delivery: app.engine.mic.delivery().to_string(),
        mic_muted: app.engine.mic.is_muted(),
        mic_why: app.engine.mic.why(),
        mic_seen,
        mic_diag,
        mic_diag_age_s,
        leds_available: app.engine.leds.available(),
        wake_model_ready: app
            .engine
            .listener
            .ready
            .load(std::sync::atomic::Ordering::Relaxed),
        speaker_volume,
        free_data_mb,
        firmware: fw.summary,
        firmware_variant: fw.variant,
        profiles_count: s.profiles.len(),
        active_engine: active.engine.clone(),
        active_model,
        active_classic: active.is_classic(),
        active_idle_s: active.effective_idle_s(),
        active_stt_silence_s: active.effective_stt_silence_s(),
        active_stt_engine: active.effective_stt_engine().to_string(),
        active_llm_engine: active.effective_llm_engine().to_string(),
        active_tts_engine: active.effective_tts_engine().to_string(),
        wake_enabled: s.wake_enabled,
        wake_sensitivity: s.wake_sensitivity,
        wake_check: s.wake_check,
        wake_interrupt: s.wake_interrupt,
        wake_reply_enabled: s.wake_reply_enabled,
        voice_error_alice: s.voice_error_alice,
        mic_boost_db: s.mic_boost_db,
        mic_gain_db: s.mic_gain_db,
        own_voice: app.engine.own_voice.report(crate::own_voice::unix_now()),
        follow_up_s: s.follow_up_s,
        train_mode: s.train_mode,
        train_voice_review: s.train_voice_review,
        lan_only: s.lan_only,
        home_via: s.home_via.clone(),
        radio_off: s.radio_off,
        gemini_keys_count: crate::gemini_pool::effective_keys(&s.gemini_keys, &s.gemini_key).len(),
        eleven_keys_count: s.eleven_keys.len(),
        has_openai: !s.openai_key.trim().is_empty(),
        has_grok: !s.grok_key.trim().is_empty(),
        has_chatgpt: crate::settings::has_all(&s.chatgpt, &["refresh", "account"]),
        has_vless: !s.vless.trim().is_empty(),
        vless_error,
        vpn_subscriptions_count: s.vpn_subscriptions.len(),
        vpn_enabled_services,
        initial_audio: app.engine.initial_audio_diag(),
        plugins: app.plugins.summary(),
        telemetry: app.telemetry.since(300).into_iter().last(),
        jarvis_log,
        alice_log,
        media_log,
        sections,
        private_words: private_words(&s).into_iter().chain(station_ids).collect(),
    };

    let body = render_report(&payload, &extra_secrets).into_bytes();
    let safe_model: String = model
        .id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '-' })
        .collect();
    let date = s.now().strftime("%Y-%m-%d").to_string();
    let disp = format!("attachment; filename=\"yajarvis-diag-{safe_model}-{date}.txt\"");

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CONTENT_DISPOSITION, disp)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_LENGTH, body.len())
        .body(Body::from(body))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_names_the_firmware_build() {
        let midi = "NAME=Buildroot\nVERSION=-g32038a65\nID=buildroot\nVERSION_ID=2023.11.1\nPRETTY_NAME=\"Buildroot 2023.11.1\"\nBUILD_ID=4923786594\nBUILD_TYPE=user\n";
        assert_eq!(firmware_build(midi), "4923786594 (Buildroot 2023.11.1, user)");
        assert_eq!(firmware_build("PRETTY_NAME='Buildroot 2020'\n"), "Buildroot 2020");
        assert_eq!(firmware_build(""), "");
    }

    #[test]
    fn log_tail_filters_caps_bytes_and_preserves_utf8() {
        let path = std::env::temp_dir().join(format!("jarvis-logs-{}", crate::settings::rand_hex(8)));
        std::fs::write(&path, format!("old\nОшибка первая\nOK\nошибка {}\n", "я".repeat(900))).unwrap();
        let lines = tail(&path, 2, "ошибка").unwrap();
        assert_eq!(lines[0], "Ошибка первая");
        assert!(lines[1].ends_with('…'));
        assert!(lines[1].len() <= 1203);
        assert_eq!(tail(&path, 1, "").unwrap().len(), 1);
        std::fs::write(&path, format!("{}\nlast\n", "x".repeat(2 << 20))).unwrap();
        assert_eq!(tail(&path, 400, "").unwrap(), vec!["last"]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn wireguard_fields_are_redacted_outside_the_profile() {
        let mut s = crate::settings::Settings::default();
        s.vless = "[Interface]\nPrivateKey = private-example= # client\n[Peer]\nPresharedKey = shared-example=\nEndpoint = test.example:51820".into();
        let log = redact_secrets("private-example= shared-example= test.example:51820", &collect_secrets(&s));
        for secret in ["private-example", "shared-example", "test.example"] {
            assert!(!log.contains(secret));
        }
    }

    #[test]
    fn redact_secrets_strips_explicit_keys_urls_jwt_and_patterns() {
        let mut s = crate::settings::Settings::default();
        s.gemini_key = "AIzaSyExampleKey123456".into();
        s.vless = "vless://uuid-1111@vpn.example.com:443?type=tcp&security=reality#Home".into();
        s.vpn_subscriptions.push(crate::settings::VpnSubscription {
            id: "s1".into(),
            name: "Provider".into(),
            url: "https://sub.secret-vpn.example/token/abc123def".into(),
            updated_at: 1,
            error: String::new(),
            send_hwid: false,
            fingerprint: Default::default(),
            nodes: vec![crate::settings::VpnSubNode {
                id: "n1".into(),
                link: "vless://sub-node-uuid@subnode.example.org:443?type=tcp#SubNode".into(),
                ..Default::default()
            }],
        });
        s.password_hash = "$2b$12$verysecrethashvalue".into();
        s.ha_bridge_token = "hab-secret-token-654321".into();
        s.home_assistant = json!({"url": "http://192.168.1.10:8123", "token": "ha-long-token-987654"});
        s.chatgpt = json!({"email": "user@example.com", "refresh": "rt_secret_refresh_123"});
        s.chatgpt_accounts.push(crate::chatgpt_accounts::Account {
            id: "acc2".into(),
            auth: json!({
                "email": "backup@example.com",
                "refresh": "rt_inactive_secret_456",
                "access": "at_inactive_789",
                "id_token": "idt_inactive_000"
            }),
            live: Default::default(),
            status: String::new(),
            retry_after: 0,
            services: Default::default(),
        });
        let extras = collect_secrets(&s);

        let sample = concat!(
            "ошибка подключения https://x?key=AIzaSyAnother999&a=1 ",
            "link=vless://uuid-1111@vpn.example.com:443?type=tcp&security=reality#Home ",
            "sub=https://sub.secret-vpn.example/token/abc123def ",
            "node=vless://sub-node-uuid@subnode.example.org:443?type=tcp#SubNode ",
            "auth Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig ",
            "Cookie: sid=topsecret; theme=dark\n",
            "openai sk-proj-secret123 grok xai-secret999 ",
            "ha=ha-long-token-987654 hab=hab-secret-token-654321 email=user@example.com ",
            "inactive=backup@example.com tok=rt_inactive_secret_456 acc=at_inactive_789 idt=idt_inactive_000 ",
            "hash=$2b$12$verysecrethashvalue refresh_token=tok_xyz777"
        );
        let red = redact_secrets(sample, &extras);
        for forbidden in [
            "AIzaSyAnother999",
            "uuid-1111",
            "vpn.example.com",
            "sub.secret-vpn.example",
            "abc123def",
            "sub-node-uuid",
            "subnode.example.org",
            "eyJhbGciOiJIUzI1NiJ9",
            "topsecret",
            "sk-proj-secret123",
            "xai-secret999",
            "ha-long-token-987654",
            "hab-secret-token-654321",
            "user@example.com",
            "backup@example.com",
            "rt_inactive_secret_456",
            "at_inactive_789",
            "idt_inactive_000",
            "verysecrethashvalue",
            "tok_xyz777",
        ] {
            assert!(!red.contains(forbidden), "leaked secret `{forbidden}` in `{red}`");
        }
        assert!(red.contains("ошибка подключения"));
        assert!(red.contains("key=[REDACTED]"));
        assert!(red.contains("Authorization: [REDACTED]"));
        assert!(red.contains("Cookie: [REDACTED]"));
        assert!(red.contains("refresh_token=[REDACTED]"));

        let proxy_log = concat!(
            "a=socks5://u1:s1@192.168.1.2:1080 ",
            "b=socks5h://proxy.lan:1080 ",
            "c=http://u2:s2@proxy.lan:8080 ",
            "d=https://u3:s3@tls.proxy.lan:443 ",
            "ok_http=http://192.168.1.10:8080 ",
            "ok_https=https://api.openai.com/v1/models"
        );
        let proxy_red = redact_secrets(proxy_log, &[]);
        for forbidden in ["s1", "192.168.1.2", "s2", "s3", "tls.proxy.lan"] {
            assert!(!proxy_red.contains(forbidden), "leaked `{forbidden}` in `{proxy_red}`");
        }
        assert!(proxy_red.contains("ok_http=http://192.168.1.10:8080"));
        assert!(proxy_red.contains("ok_https=https://api.openai.com/v1/models"));

        let aq_log = "err FAQ. check faq.html key=AQ.Ab8RN6Ip6wBOyP0oGNwgsd0JXExample aq=AQ.Ab8RN6Ip6wBOyP0oGNwgsd0JXAnother end";
        let aq_red = redact_secrets(aq_log, &[]);
        assert!(aq_red.contains("FAQ."));
        assert!(aq_red.contains("faq.html"));
        assert!(!aq_red.contains("AQ.Ab8RN6Ip6wBOyP0oGNwgsd0JXExample"));
        assert!(!aq_red.contains("AQ.Ab8RN6Ip6wBOyP0oGNwgsd0JXAnother"));
    }

    #[test]
    fn scrub_personal_removes_contacts_ids_and_long_phrases() {
        let text = concat!(
            "почта user.name@gmail.com ip 192.168.1.50 и 10.0.0.1 local 127.0.0.1 версия 0.10.30 ",
            "mac aa:bb:cc:dd:ee:ff tel +7 (912) 345-67-89 num 79123456789 ",
            "uuid 123e4567-e89b-12d3-a456-426614174000 puid=987654321 \"device_id\": \"abcd1234\" ",
            "geo 55.75580, 37.61730 host my-home.duckdns.org город Тестоград ",
            "Джарвис: «выключи свет» и «расскажи мне пожалуйста про мою личную жизнь подробно» ts 1796375771 ",
            "id: 4, ssid: MyHomeNet_5G, bssid: aa:bb:cc:dd:ee:01 device LR00000000000099999900001abcdef0 ",
            "resolve fe80::1234:abcd:5678:9abc _tcp at 15:59:18.542 target 0123456789abcdef01234567 \"lat\": 55.12, path std::io"
        );
        let out = scrub_personal(text, &["Тестоград".into()]);
        for leaked in [
            "user.name@gmail.com", "192.168.1.50", "10.0.0.1", "aa:bb:cc:dd:ee:ff", "345-67-89", "79123456789",
            "123e4567", "987654321", "abcd1234", "55.75580", "my-home.duckdns.org", "Тестоград", "личную жизнь",
            "MyHomeNet", "LR0000000000", "fe80::1234", "0123456789ab", "55.12",
        ] {
            assert!(!out.contains(leaked), "leaked `{leaked}` in `{out}`");
        }
        for kept in ["127.0.0.1", "0.10.30", "«выключи свет»", "1796375771", "[фраза: 8 слов]", "15:59:18.542", "std::io"] {
            assert!(out.contains(kept), "lost `{kept}` in `{out}`");
        }
    }

    #[test]
    fn plugin_status_and_station_id_stay_private() {
        for (status, kept) in [
            ("Иван Петров · Плюс", "[скрыт, символов: 18]"), ("ivan.petrov · 2 акк.", "[скрыт, символов: 20]"),
            ("Подключено: ivan", "Подключено: […]"), ("Готов: вася", "Готов: […]"), ("Подключён как Иван Петров", "Подключён как […]"),
            ("Подключено 3 устройства", "Подключено 3 устройства"), ("Нужен OAuth-токен", "Нужен OAuth-токен"), ("", ""),
            ("Неверный Bot Token (401 Unauthorized)", "Неверный Bot Token (401 Unauthorized)"), ("На связи", "На связи"),
            ("Telegram ограничил частоту запросов (429)", "Telegram ограничил частоту запросов (429)"),
        ] {
            assert_eq!(plugin_status(status), kept, "{status}");
        }
        let log = "deviceId=XW0000000000A7 ok\nCommiting service YandexIOReceiver-XW0000000000A7\nid=PhoneCallsCapability to endpoint id=phonecalls\n[glagol] Stop discoveryItem R104WGC005FD4T\nQueue connecting to R104WGC005FD4T cucumber";
        let ids = alice_device_ids(log);
        assert_eq!(ids, ["XW0000000000A7", "R104WGC005FD4T"]);
        assert!(!scrub_personal("StereoPairCapability@XW0000000000A7 (local)", &ids).contains("XW0000000000A7"));
        assert!(!scrub_personal("Queue connecting to R104WGC005FD4T cucumber", &ids).contains("R104WGC005FD4T"));
    }

    #[test]
    fn settings_section_keeps_flags_and_drops_private_fields() {
        let mut s = crate::settings::Settings::default();
        s.city = "Тестоград".into();
        s.speaker_room = "Спальня".into();
        s.gemini_keys = vec!["AIzaSyExampleKey123456".into(), "AIzaSyExampleKey654321".into()];
        s.voice_barge_in = true;
        let text = settings_section(&s);
        assert!(text.contains("voice_barge_in: true"));
        assert!(text.contains("gemini_keys: [2 шт.]"));
        assert!(!text.contains("Тестоград"));
        assert!(!text.contains("Спальня"));
        assert!(!text.contains("AIza"));
        assert!(!text.contains("password_hash"));
        let profiles = profiles_section(&s);
        assert!(!profiles.contains("Тестоград"));
    }

    #[test]
    fn render_report_omits_secrets_and_includes_sections() {
        let mut s = crate::settings::Settings::default();
        s.openai_key = "sk-my-open-key-123456".into();
        let extras = collect_secrets(&s);

        let payload = ReportData {
            timestamp: "2026-11-26T09:50:00Z".into(),
            version: "0.10.23".into(),
            arch: "arm64".into(),
            model_name: "Станция Мини 2".into(),
            model_id: "yandexmini_2".into(),
            uptime_s: 42,
            no_alice: false,
            mic_online: true,
            mic_delivery: String::new(),
            mic_muted: false,
            mic_why: String::new(),
            mic_seen: "6 0 160".into(),
            mic_diag: "init vqe_sym=1 force_alsa=0 alsa=111".into(),
            mic_diag_age_s: None,
            leds_available: true,
            wake_model_ready: true,
            speaker_volume: 5,
            free_data_mb: 120,
            firmware: "4923786594 (Buildroot 2023.11.1, user)".into(),
            firmware_variant: "user".into(),
            profiles_count: 1,
            active_engine: "gemini".into(),
            active_model: "gemini-3.8-live".into(),
            active_classic: false,
            active_idle_s: 8.0,
            active_stt_silence_s: 0.7,
            active_stt_engine: String::new(),
            active_llm_engine: String::new(),
            active_tts_engine: String::new(),
            wake_enabled: true,
            wake_sensitivity: 5,
            wake_check: false,
            wake_interrupt: true,
            wake_reply_enabled: true,
            voice_error_alice: true,
            mic_boost_db: 0,
            mic_gain_db: 0,
            own_voice: String::new(),
            follow_up_s: 6.0,
            train_mode: false,
            train_voice_review: false,
            lan_only: true,
            home_via: "alice".into(),
            radio_off: false,
            gemini_keys_count: 1,
            eleven_keys_count: 0,
            has_openai: true,
            has_grok: false,
            has_chatgpt: false,
            has_vless: false,
            vless_error: String::new(),
            vpn_subscriptions_count: 1,
            vpn_enabled_services: vec!["gemini".into()],
            initial_audio: json!({"status": "ok"}),
            plugins: json!({"installed": ["vpn"], "enabled": ["vpn"]}),
            telemetry: None,
            jarvis_log: Ok(vec!["line1 bad key sk-my-open-key-123456".into()]),
            alice_log: Err("(журнала нет)".into()),
            media_log: Ok(vec![]),
            sections: vec![
                ("keys".into(), "openai: sk-my-open-key-123456".into()),
                ("health".into(), crate::health::report(&Default::default(), 42)),
            ],
            private_words: vec!["Тестоград".into()],
        };
        let report_text = render_report(&payload, &extras);
        assert!(report_text.contains("[system]"));
        assert!(report_text.contains("firmware: 4923786594 (Buildroot 2023.11.1, user)"));
        assert!(report_text.contains("firmware_variant: user"));
        assert!(report_text.contains("[settings]"));
        assert!(report_text.contains("vpn_subscriptions_count: 1"));
        assert!(report_text.contains("[initial_audio]"));
        assert!(report_text.contains("[plugins]"));
        assert!(report_text.contains("[telemetry]"));
        assert!(report_text.contains("[mic_tap]"));
        assert!(report_text.contains("[jarvisd.log]"));
        assert!(report_text.contains("[maind.log]"));
        assert!(report_text.contains("[mediad.log]"));
        assert!(!report_text.contains("sk-my-open-key-123456"));
        assert!(report_text.contains("line1 bad key [REDACTED]"));
        assert!(report_text.contains("[keys]
openai: [REDACTED]"));
        assert!(report_text.contains("[health]\nwindow: с момента запуска (0 мин)\nwakes: 0,"), "{report_text}");
    }

    #[test]
    fn render_report_marks_maind_log_as_archive_when_no_alice() {
        let payload = ReportData {
            timestamp: "2026-12-15T12:00:00Z".into(),
            version: "0.10.39-dev.47".into(),
            arch: "arm64".into(),
            model_name: "Station Midi".into(),
            model_id: "cucumber".into(),
            uptime_s: 42,
            no_alice: true,
            mic_online: true,
            mic_delivery: String::new(),
            mic_muted: false,
            mic_why: String::new(),
            mic_seen: String::new(),
            mic_diag: "init vqe_sym=1".into(),
            mic_diag_age_s: Some(90),
            leds_available: true,
            wake_model_ready: true,
            speaker_volume: 5,
            free_data_mb: 120,
            firmware: "4923786594 (Buildroot 2023.11.1, user)".into(),
            firmware_variant: "user".into(),
            profiles_count: 1,
            active_engine: "gemini".into(),
            active_model: "gemini-live".into(),
            active_classic: false,
            active_idle_s: 8.0,
            active_stt_silence_s: 0.7,
            active_stt_engine: String::new(),
            active_llm_engine: String::new(),
            active_tts_engine: String::new(),
            wake_enabled: true,
            wake_sensitivity: 5,
            wake_check: false,
            wake_interrupt: true,
            wake_reply_enabled: true,
            voice_error_alice: true,
            mic_boost_db: 0,
            mic_gain_db: 0,
            own_voice: String::new(),
            follow_up_s: 6.0,
            train_mode: false,
            train_voice_review: false,
            lan_only: true,
            home_via: "zigbee".into(),
            radio_off: false,
            gemini_keys_count: 1,
            eleven_keys_count: 0,
            has_openai: false,
            has_grok: false,
            has_chatgpt: false,
            has_vless: false,
            vless_error: String::new(),
            vpn_subscriptions_count: 0,
            vpn_enabled_services: vec![],
            initial_audio: json!({}),
            plugins: json!({}),
            telemetry: None,
            jarvis_log: Ok(vec![]),
            alice_log: Ok(vec!["NAlice.TNoSpeechDetectedError".into()]),
            media_log: Ok(vec![]),
            sections: vec![],
            private_words: vec![],
        };
        let report_text = render_report(&payload, &[]);
        assert!(report_text.contains("no_alice: true"));
        assert!(report_text.contains("[maind.log (архив — Алиса выключена)]"));
        assert!(!report_text.contains("\n[maind.log]\n"));
        // Старый diag из прошлого запуска Алисы не выглядит свежим.
        assert!(report_text.contains("diag (обновлён 90 с назад):\ninit vqe_sym=1"), "{report_text}");
        assert!(report_text.contains("в режиме без Алисы файл не обновляется"));
    }

    #[tokio::test]
    async fn http_report_handler_omits_synthetic_secrets_and_preserves_sections() {
        use std::sync::Arc;
        use axum::body::to_bytes;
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

        let dir = std::env::temp_dir().join(format!("jarvis-diag-http-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();

        let markers = [
            "sk-synth-openai-marker-9911",
            "AIzaSynthGeminiMarker8822",
            "xai-synth-grok-marker-7733",
            "el-synth-eleven-marker-6644",
            "ha-bridge-synth-marker-5555",
            "y0-synth-yandex-marker-4466",
            "ha-long-lived-marker-3377",
            "vless-uuid-synth-marker-2288",
            "СинтетическийГород99",
            "СинтетическаяКомната88",
        ];

        store
            .update(|s| -> std::io::Result<()> {
                s.openai_key = markers[0].into();
                s.gemini_key = markers[1].into();
                s.grok_key = markers[2].into();
                s.elevenlabs_key = markers[3].into();
                s.ha_bridge_token = markers[4].into();
                s.yandex_token = markers[5].into();
                s.home_assistant = json!({"url": "http://198.51.100.20:8123", "token": markers[6]});
                s.vless = format!("vless://{}@198.51.100.10:443?security=reality#TestNode", markers[7]);
                s.city = markers[8].into();
                s.speaker_room = markers[9].into();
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

        let transcript = "STT elapsed_ms=233\ninfo STT [transcript] turn=2 test-transcript-19\nДжарвис: «test-legacy-42» — голосовая команда плагина (перехват до модели)\n";
        std::fs::create_dir_all(dir.join("journal")).unwrap();
        std::fs::write(dir.join("journal/jarvis.log"), transcript).unwrap();
        std::fs::write(dir.join("jarvisd.log"), transcript).unwrap();
        let resp = report(State(app)).await;
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let body = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();

        assert!(text.contains("[profiles]"));
        assert!(text.contains("[keys]"));
        assert!(text.contains("[settings_all]"));
        assert!(!text.contains("test-transcript-19"));
        assert!(!text.contains("test-legacy-42"));
        assert!(text.contains("elapsed_ms=233"));
        for marker in markers {
            assert!(
                !text.contains(marker),
                "diagnostic HTTP report leaked sensitive marker: {marker}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
