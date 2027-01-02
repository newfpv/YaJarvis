use super::*;
#[path = "lua_ws.rs"]
pub(super) mod ws;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use std::{collections::BTreeMap, io::Read};
pub struct Timer {
    at: Instant,
    period: Option<Duration>,
    function: Function,
}
pub type Timers = Arc<Mutex<BTreeMap<u64, Timer>>>;
/// Колбэки `jarvis.plugins.call_async`, ждущие ответа.
pub type Callbacks = Arc<Mutex<BTreeMap<u64, Function>>>;
/// Сколько асинхронных вызовов плагин может ждать одновременно.
const MAX_PENDING_CALLBACKS: usize = 16;
pub fn next_at(timers: &Timers) -> Option<Instant> {
    timers.lock().unwrap().values().map(|t| t.at).min()
}
pub fn due(timers: &Timers) -> Vec<(u64, Function)> {
    let mut timers = timers.lock().unwrap();
    let now = Instant::now();
    let keys: Vec<_> = timers
        .iter()
        .filter(|(_, t)| t.at <= now)
        .map(|(id, _)| *id)
        .collect();
    keys.into_iter()
        .filter_map(|id| {
            let t = timers.get_mut(&id)?;
            let f = t.function.clone();
            if let Some(period) = t.period {
                t.at = now + period;
            } else {
                timers.remove(&id);
            }
            Some((id, f))
        })
        .collect()
}
fn fail(error: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::external(error.to_string())
}
fn bad_header_val(s: &str) -> bool {
    s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}
fn encode_multipart(boundary: &str, parts: &[Value]) -> mlua::Result<Vec<u8>> {
    const MAX_MULTIPART: usize = 4 * 1024 * 1024;
    let mut out = Vec::new();
    for part in parts {
        let obj = part
            .as_object()
            .ok_or_else(|| fail("элемент multipart должен быть объектом"))?;
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !bad_header_val(s) && !s.contains('"'))
            .ok_or_else(|| fail("неверное имя поля multipart"))?;
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        out.extend_from_slice(name.as_bytes());
        out.push(b'"');
        if let Some(filename) = obj.get("filename").and_then(Value::as_str) {
            if bad_header_val(filename) || filename.contains('"') {
                return Err(fail("неверное filename в multipart"));
            }
            out.extend_from_slice(b"; filename=\"");
            out.extend_from_slice(filename.as_bytes());
            out.push(b'"');
        }
        out.extend_from_slice(b"\r\n");
        if let Some(val) = obj.get("value").filter(|v| !v.is_null()) {
            let text = val
                .as_str()
                .ok_or_else(|| fail("значение поля multipart должно быть строкой"))?;
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(text.as_bytes());
        } else if let Some(b64) = obj.get("data_base64").filter(|v| !v.is_null()) {
            let b64 = b64
                .as_str()
                .ok_or_else(|| fail("data_base64 в multipart должен быть строкой"))?;
            let ct = obj
                .get("content_type")
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream");
            if ct.is_empty() || bad_header_val(ct) {
                return Err(fail("неверный content_type в multipart"));
            }
            let bytes = B64
                .decode(b64)
                .map_err(|_| fail("неверный data_base64 в multipart"))?;
            out.extend_from_slice(b"Content-Type: ");
            out.extend_from_slice(ct.as_bytes());
            out.extend_from_slice(b"\r\n\r\n");
            out.extend_from_slice(&bytes);
        } else {
            return Err(fail("в части multipart нужен value или data_base64"));
        }
        out.extend_from_slice(b"\r\n");
        if out.len() > MAX_MULTIPART {
            return Err(fail("multipart тело больше 4 МБ"));
        }
    }
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    if out.len() > MAX_MULTIPART {
        return Err(fail("multipart тело больше 4 МБ"));
    }
    Ok(out)
}
fn permitted(url: &reqwest::Url, allowed: &[String]) -> bool {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    crate::plugins::permitted_host(host, &url.origin().ascii_serialization(), allowed)
}
/// Корневой сертификат Минцифры (Russian Trusted Root CA, SHA-256 D2:6D:2D:02…:8E:CF:31).
/// Его нет в списке Mozilla, поэтому без него не открываются GigaChat и другие сервисы Сбера.
const RUSSIAN_TRUSTED_ROOT: &[u8] = include_bytes!("../../certs/russian_trusted_root_ca.pem");

fn extra_roots(names: &[String]) -> mlua::Result<Vec<reqwest::Certificate>> {
    names
        .iter()
        .map(|name| match name.as_str() {
            "russian_trusted" => reqwest::Certificate::from_pem(RUSSIAN_TRUSTED_ROOT).map_err(fail),
            other => Err(fail(format!("неизвестный корень сертификатов «{other}»"))),
        })
        .collect()
}

fn resolve_http_client(
    host: &Weak<Host>,
    runtime: &tokio::runtime::Handle,
    plugin_id: &str,
    is_service: bool,
    tls_roots: &[String],
    cached_client: &Mutex<Option<(Value, reqwest::Client)>>,
    http1_only: bool,
) -> mlua::Result<reqwest::Client> {
    let host_arc = host.upgrade().ok_or_else(|| fail("хост завершился"))?;
    let route = if is_service {
        runtime
            .block_on((host_arc.hooks.request)(plugin_id.to_owned(), "network".into(), Value::Null))
            .map_err(fail)?
    } else {
        (host_arc.hooks.network)(plugin_id)
    };
    if is_service && !route.is_object() {
        return Err(fail("Хост не предоставил сетевой маршрут"));
    }
    if let Some(error) = route["error"].as_str().filter(|s| !s.is_empty()) {
        return Err(fail(error));
    }
    let mut g = cached_client.lock().unwrap();
    if let Some((prev, client)) = &*g && *prev == route {
        return Ok(client.clone());
    }
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(if is_service { 5 } else { 8 }))
        .timeout(Duration::from_secs(if is_service { 10 } else { 25 }))
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(2)
        .tcp_keepalive(Duration::from_secs(20))
        .http2_keep_alive_interval(Some(Duration::from_secs(15)))
        .http2_keep_alive_timeout(Duration::from_secs(8));
    for root in extra_roots(tls_roots)? {
        builder = builder.add_root_certificate(root);
    }
    if let Some(socks) = route["socks"].as_str() {
        let address: std::net::SocketAddr = socks.parse().map_err(|_| fail("неверный SOCKS VPN"))?;
        let user = route["user"].as_str().unwrap_or("");
        let pass = route["pass"].as_str().unwrap_or("");
        if !address.ip().is_loopback()
            || address.port() == 0
            || (is_service && (user.is_empty() || user.len() > 255 || pass.is_empty() || pass.len() > 255))
        {
            return Err(fail("неверный SOCKS VPN"));
        }
        builder = builder.proxy(
            reqwest::Proxy::all(format!("socks5h://{socks}"))
                .map_err(fail)?
                .basic_auth(user, pass),
        );
    } else if is_service && (route.get("socks").is_some() || route.get("user").is_some() || route.get("pass").is_some()) {
        return Err(fail("неверный SOCKS VPN"));
    }
    if http1_only {
        builder = builder.http1_only();
    }
    let client = builder.build().map_err(fail)?;
    *g = Some((route, client.clone()));
    Ok(client)
}
// Do not accept sparse arrays, extra keys, strings or floating-point values.
fn parse_rgb_table(zones: Table) -> mlua::Result<[[u8; 3]; 3]> {
    fn index(key: mlua::Value) -> mlua::Result<usize> {
        match key {
            mlua::Value::Integer(i @ 1..=3) => Ok(i as usize - 1),
            _ => Err(fail("invalid_rgb_frame")),
        }
    }
    let mut result = [[0; 3]; 3];
    let mut seen = [false; 3];
    for pair in zones.pairs::<mlua::Value, mlua::Value>() {
        let (key, value) = pair?;
        let i = index(key)?;
        let mlua::Value::Table(rgb) = value else { return Err(fail("invalid_rgb_frame")); };
        let mut channels = [false; 3];
        for pair in rgb.pairs::<mlua::Value, mlua::Value>() {
            let (key, value) = pair?;
            let j = index(key)?;
            let mlua::Value::Integer(v) = value else { return Err(fail("invalid_rgb_frame")); };
            result[i][j] = u8::try_from(v).map_err(|_| fail("invalid_rgb_frame"))?;
            channels[j] = true;
        }
        if !channels.into_iter().all(|v| v) { return Err(fail("invalid_rgb_frame")); }
        seen[i] = true;
    }
    if !seen.into_iter().all(|v| v) { return Err(fail("invalid_rgb_frame")); }
    Ok(result)
}

/// Поставить колбэк в очередь ожидания ответа. Номера общие для всех видов асинхронных вызовов.
fn wait_for(callbacks: &Callbacks, callback: Function) -> mlua::Result<u64> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mut waiting = callbacks.lock().unwrap();
    if waiting.len() >= MAX_PENDING_CALLBACKS {
        return Err(fail(format!("лимит: {MAX_PENDING_CALLBACKS} асинхронных вызовов")));
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    waiting.insert(id, callback);
    Ok(id)
}

struct Fetcher {
    host: Weak<Host>,
    runtime: tokio::runtime::Handle,
    allowed_static: Vec<String>,
    allowed_from_settings: Vec<String>,
    stop: Arc<AtomicBool>,
    plugin_id: String,
    is_service: bool,
    tls_roots: Vec<String>,
    client: Arc<Mutex<Option<(Value, reqwest::Client)>>>,
}

struct FetchRequest {
    client: reqwest::Client,
    url: reqwest::Url,
    allowed: Vec<String>,
    method: reqwest::Method,
    timeout: Option<Duration>,
    headers: BTreeMap<String, String>,
    content_type: Option<String>,
    body: Vec<u8>,
    base64: bool,
}

/// Заголовки ответа: имена строчные, повторы через запятую, у `set-cookie` — с новой строки.
fn response_headers(headers: &reqwest::header::HeaderMap) -> Map<String, Value> {
    let (mut out, mut left) = (Map::new(), 16 * 1024usize);
    for (name, value) in headers {
        let Ok(value) = value.to_str() else { continue };
        let Some(rest) = left.checked_sub(name.as_str().len() + value.len()) else { break };
        left = rest;
        let glue = if name == reqwest::header::SET_COOKIE { "\n" } else { ", " };
        match out.get_mut(name.as_str()) {
            Some(Value::String(before)) => *before += &format!("{glue}{value}"),
            _ => { out.insert(name.as_str().into(), value.into()); }
        }
    }
    out
}

impl Fetcher {
    /// Проверить запрос и собрать его. Работает в потоке Lua: ошибки видны плагину сразу.
    fn prepare(&self, lua: &Lua, url: &str, options: Option<Table>) -> mlua::Result<FetchRequest> {
        let url = reqwest::Url::parse(url).map_err(|_| fail("неверный URL"))?;
        let settings = self.host.upgrade().map(|h| h.settings(&self.plugin_id)).unwrap_or_default();
        let allowed = crate::plugins::effective_network_allow(&self.allowed_static, &self.allowed_from_settings, &settings);
        if !permitted(&url, &allowed) {
            return Err(fail("домен не разрешён в network_allow"));
        }
        let options = options.map(|t| lua.from_value::<Value>(mlua::Value::Table(t))).transpose()?.unwrap_or(json!({}));
        let given = |key: &str| options.get(key).filter(|v| !v.is_null());
        let method = reqwest::Method::from_bytes(options["method"].as_str().unwrap_or("GET").as_bytes())
            .map_err(|_| fail("неверный HTTP метод"))?;
        let timeout = options["timeout_ms"].as_u64().map(|ms| Duration::from_millis(ms.clamp(1000, 25_000)));
        if ["body", "body_base64", "multipart"].into_iter().filter(|key| given(key).is_some()).count() > 1 {
            return Err(fail("укажите только один тип тела запроса"));
        }
        let mut content_type = None;
        let body = if let Some(b) = given("body") {
            let s = b.as_str().ok_or_else(|| fail("HTTP body должен быть строкой"))?;
            // Как у body_base64: плагин распознавания кладёт фразу в JSON, а 45 с речи — это 1,9 МБ.
            if s.len() > 3 * 1024 * 1024 {
                return Err(fail("HTTP body больше 3 МБ"));
            }
            s.as_bytes().to_vec()
        } else if let Some(b) = given("body_base64") {
            let s = b.as_str().ok_or_else(|| fail("body_base64 должен быть строкой"))?;
            let bytes = B64.decode(s).map_err(|_| fail("неверный body_base64"))?;
            if bytes.len() > 3 * 1024 * 1024 {
                return Err(fail("body_base64 больше 3 МБ"));
            }
            bytes
        } else if let Some(parts) = given("multipart") {
            let parts = parts.as_array().ok_or_else(|| fail("multipart должен быть массивом"))?;
            let boundary = format!("jarvis-{}", crate::settings::rand_hex(12));
            content_type = Some(format!("multipart/form-data; boundary={boundary}"));
            encode_multipart(&boundary, parts)?
        } else {
            Vec::new()
        };
        let base64 = match given("response_encoding").and_then(Value::as_str).unwrap_or("utf8") {
            "utf8" => false,
            "base64" => true,
            _ => return Err(fail("неверный response_encoding")),
        };
        let headers: BTreeMap<String, String> = given("headers")
            .map(|v| serde_json::from_value(v.clone())).transpose().map_err(fail)?.unwrap_or_default();
        if headers.keys().any(|k| k.eq_ignore_ascii_case("content-type")) {
            content_type = None;
        }
        let client = resolve_http_client(&self.host, &self.runtime, &self.plugin_id, self.is_service, &self.tls_roots, &self.client, false)?;
        Ok(FetchRequest { client, url, allowed, method, timeout, headers, content_type, body, base64 })
    }

    async fn send(&self, request: FetchRequest, until: Instant) -> Result<Value, String> {
        let stopped = async {
            while !self.stop.load(Ordering::Relaxed) && Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        };
        let (error, reset) = tokio::select! {
            result = self.exchange(request) => match result {
                Ok(value) => return Ok(value),
                Err(error) => error,
            },
            _ = stopped => ("HTTP прерван или превышено время".into(), !self.stop.load(Ordering::Relaxed)),
        };
        if reset {
            *self.client.lock().unwrap() = None;
        }
        Err(error)
    }

    /// Ошибка и признак, что соединение лучше открыть заново.
    async fn exchange(&self, r: FetchRequest) -> Result<Value, (String, bool)> {
        let mut url = r.url;
        let network = |e: reqwest::Error| (crate::net::short(&e), true);
        let refuse = |text: &str| (text.to_string(), false);
        for redirect in 0..=5 {
            if !permitted(&url, &r.allowed) {
                return Err(refuse("переход на запрещённый домен"));
            }
            let mut request = r.client.request(r.method.clone(), url.clone()).body(r.body.clone());
            if let Some(t) = r.timeout {
                request = request.timeout(t);
            }
            if let Some(ct) = &r.content_type {
                request = request.header("Content-Type", ct);
            }
            for (key, value) in &r.headers {
                request = request.header(key, value);
            }
            let mut response = request.send().await.map_err(network)?;
            if response.status().is_redirection() {
                if redirect == 5 || !matches!(r.method, reqwest::Method::GET | reqwest::Method::HEAD) {
                    return Err(refuse("HTTP redirect отклонён"));
                }
                let next = response.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
                    .ok_or_else(|| refuse("redirect без Location"))?;
                let next = url.join(next).map_err(|e| (e.to_string(), false))?;
                if url.scheme() == "https" && next.scheme() != "https" {
                    return Err(refuse("небезопасный HTTP redirect"));
                }
                // Credentials cannot cross origins, even if both hosts are allowed.
                if next.origin() != url.origin() && !r.headers.is_empty() {
                    return Err(refuse("redirect с заголовками на другой домен"));
                }
                url = next;
                continue;
            }
            let status = response.status().as_u16();
            let mut out = json!({"status": status, "ok": (200..300).contains(&status), "headers": response_headers(response.headers())});
            let limit = if r.base64 || self.is_service { 4 } else { 1 };
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(network)? {
                if bytes.len() + chunk.len() > limit * 1024 * 1024 {
                    return Err((format!("HTTP ответ больше {limit} МБ"), false));
                }
                bytes.extend_from_slice(&chunk);
            }
            if r.base64 {
                out["body_base64"] = B64.encode(&bytes).into();
            } else {
                out["body"] = String::from_utf8(bytes).map_err(|e| (e.to_string(), false))?.into();
            }
            return Ok(out);
        }
        Err(refuse("слишком много redirect"))
    }
}

// Только внутри jarvis.audio музыкального плагина. Право на события
// speaker.volume само по себе не даёт плагину доступа к микшеру.
fn install_volume_sync(lua: &Lua, audio: &Table, m: &Manifest, stopped: Arc<AtomicBool>) -> mlua::Result<()> {
    if !m.permissions.iter().any(|p| p == "speaker.volume.sync") {
        return Ok(());
    }
    let stop = stopped.clone();
    audio.set("speaker_volume", lua.create_function(move |_, ()| {
        let level = if stop.load(Ordering::Relaxed) { None } else { crate::speakervol::player_volume() };
        Ok(level.map_or((None, 0), |(pct, steps)| (Some(pct), steps)))
    })?)?;
    audio.set("sync_volume", lua.create_function(move |_, (pct, expected): (mlua::Value, mlua::Value)| {
        let (mlua::Value::Integer(pct), mlua::Value::Integer(expected)) = (pct, expected) else {
            return Ok(None);
        };
        if stopped.load(Ordering::Relaxed) || !(0..=100).contains(&pct) || !(0..=100).contains(&expected) {
            return Ok(None);
        }
        crate::speakervol::sync_player_volume(pct, expected).map_err(fail)
    })?)
}

pub fn install(
    lua: &Lua,
    api: &Table,
    m: &Manifest,
    root: &std::path::Path,
    host: Weak<Host>,
    stopped: Arc<AtomicBool>,
    runtime: tokio::runtime::Handle,
    cpu: Arc<Mutex<Instant>>,
    wall: Arc<Mutex<Instant>>,
    mailbox: mpsc::WeakSender<super::Request>,
    callbacks: Callbacks,
    sockets: &ws::Sockets,
    ring: Arc<super::super::ring::Session>,
) -> mlua::Result<(Timers, Option<Arc<crate::mp3_stream::Mp3StreamPlayer>>)> {
    let runtime_id = ring.runtime_id();
    api.set(
        "now",
        lua.create_function(|_, ()| Ok(jiff::Timestamp::now().as_millisecond()))?,
    )?;
    api.set(
        "md5",
        lua.create_function(|_, s: String| Ok(crate::mp3_stream::md5_hex(s.as_bytes())))?,
    )?;
    api.set(
        "normalize",
        lua.create_function(|_, s: String| Ok(super::super::command_text(&s)))?,
    )?;
    api.set(
        "norm",
        lua.create_function(|_, s: String| Ok(crate::fastcmd::norm_text(&s)))?,
    )?;
    api.set(
        "random",
        lua.create_function(|_, (min, max): (i64, i64)| {
            let span = u64::try_from(max as i128 - min as i128 + 1)
                .map_err(|_| fail("неверный диапазон"))?;
            if span == 0 {
                return Err(fail("неверный диапазон"));
            }
            let limit = u64::MAX - u64::MAX % span;
            loop {
                let mut bytes = [0; 8];
                getrandom::fill(&mut bytes).map_err(fail)?;
                let n = u64::from_le_bytes(bytes);
                if n < limit {
                    return Ok((min as i128 + (n % span) as i128) as i64);
                }
            }
        })?,
    )?;
    api.set(
        "urlencode",
        lua.create_function(|_, text: String| {
            let mut out = String::new();
            for byte in text.bytes() {
                if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                    out.push(byte as char);
                } else {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
            Ok(out)
        })?,
    )?;
    if m.permissions.iter().any(|p| p == "storage") {
        let data_dir = host
            .upgrade()
            .ok_or_else(|| fail("хост завершился"))?
            .data_dir
            .clone();
        let dir = data_dir.join("plugins-data");
        std::fs::create_dir_all(&dir).map_err(fail)?;
        let path = dir.join(format!("{}.json", m.id));
        let store = lua.create_table()?;
        let p = path.clone();
        let get_dir = data_dir.clone();
        let stop = stopped.clone();
        store.set(
            "get",
            lua.create_function(move |lua, key: String| {
                let _lock = super::super::STORE_LOCK.lock().unwrap();
                if stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                let data = read_store(&p, &get_dir)?;
                match data.get(&key) {
                    Some(value) => lua.to_value(value),
                    None => Ok(mlua::Value::Nil),
                }
            })?,
        )?;
        let p = path.clone();
        let keys_dir = data_dir.clone();
        store.set("keys", lua.create_function(move |lua, ()| {
            let _lock = super::super::STORE_LOCK.lock().unwrap();
            lua.create_sequence_from(read_store(&p, &keys_dir)?.into_iter().map(|(key, _)| key))
        })?)?;
        let stop = stopped.clone();
        let set_dir = data_dir.clone();
        store.set(
            "set",
            lua.create_function(move |lua, (key, value): (String, mlua::Value)| {
                if stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                if key.is_empty() || key.len() > 256 {
                    return Err(fail("ключ хранилища: 1–256 байт"));
                }
                let value: Value = lua.from_value(value)?;
                let _lock = super::super::STORE_LOCK.lock().unwrap();
                if stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                let mut data = read_store(&path, &set_dir)?;
                if value.is_null() {
                    data.remove(&key);
                } else {
                    data.insert(key, value);
                }
                let bytes = serde_json::to_vec(&data).map_err(fail)?;
                if bytes.len() > 256 * 1024 {
                    return Err(fail("хранилище больше 256 КБ"));
                }
                crate::secrets::write_encrypted(&set_dir, &path, &serde_json::to_value(&data).map_err(fail)?, true).map_err(fail)
            })?,
        )?;
        api.set("store", store)?;
    }
    if m.permissions.iter().any(|p| p == "network") {
        api.set("online", lua.create_function(|_, ()| Ok(crate::net::ready()))?)?;
        let allowed_static = m.network_allow.clone();
        let allowed_from_settings = m.network_allow_from_settings.clone();
        let stop = stopped.clone();
        let plugin_id = m.id.clone();
        let tls_roots = m.tls_roots.clone();
        let is_service = super::super::modules::official_lua_service(&m.id)
            && host.upgrade().is_some_and(|h| h.official(&m.id));
        let cached_client: Arc<Mutex<Option<(Value, reqwest::Client)>>> = Arc::new(Mutex::new(None));
        if is_service {
            let host = host.clone();
            let runtime = runtime.clone();
            let plugin_id = plugin_id.clone();
            let cached_client = cached_client.clone();
            let tls_roots = tls_roots.clone();
            api.set(
                "network_check",
                lua.create_function(move |_, ()| {
                    resolve_http_client(&host, &runtime, &plugin_id, true, &tls_roots, &cached_client, false)?;
                    Ok(true)
                })?,
            )?;
        }
        let fetcher = Arc::new(Fetcher {
            host: host.clone(),
            runtime: runtime.clone(),
            allowed_static,
            allowed_from_settings,
            stop,
            plugin_id,
            is_service,
            tls_roots,
            client: cached_client,
        });
        ws::install(lua, api, &fetcher, sockets, mailbox.clone())?;
        let (f, fetch_cpu, fetch_wall) = (fetcher.clone(), cpu.clone(), wall.clone());
        api.set("fetch", lua.create_function(move |lua, (url, options): (String, Option<Table>)| {
            let started = Instant::now();
            let until = *fetch_wall.lock().unwrap();
            let request = f.prepare(lua, &url, options)?;
            let result = f.runtime.block_on(f.send(request, until));
            *fetch_cpu.lock().unwrap() += started.elapsed();
            lua.to_value(&result.map_err(fail)?)
        })?)?;
        let (mailbox, callbacks) = (mailbox.clone(), callbacks.clone());
        api.set("fetch_async", lua.create_function(move |lua, (url, options, callback): (String, Option<Table>, Function)| {
            let request = fetcher.prepare(lua, &url, options)?;
            let id = wait_for(&callbacks, callback)?;
            let (f, mailbox) = (fetcher.clone(), mailbox.clone());
            fetcher.runtime.spawn(async move {
                let value = f.send(request, Instant::now() + Duration::from_secs(60)).await
                    .unwrap_or_else(|error| json!({"ok": false, "status": 0, "error": error}));
                if let Some(tx) = mailbox.upgrade() {
                    let _ = tx.send(super::Request::Deliver(id, value)).await;
                }
            });
            Ok(())
        })?)?;
    }
    let timers: Timers = Arc::default();
    // Подсветке под музыку нужно ~30 кадров в секунду, остальным хватит 10.
    let min_period = if m.permissions.iter().any(|p| p == "spectrum") { 33 }
        else if m.permissions.iter().any(|p| p == super::super::ring::PERMISSION) { crate::led::MIN_TTL_MS }
        else { 100 };
    if m.permissions.iter().any(|p| p == "timers") {
        let table = lua.create_table()?;
        let next = Arc::new(std::sync::atomic::AtomicU64::new(1));
        for (name, repeating) in [("after", false), ("every", true)] {
            let timers = timers.clone();
            let next = next.clone();
            let stop = stopped.clone();
            table.set(
                name,
                lua.create_function(move |_, (ms, function): (u64, Function)| {
                    if stop.load(Ordering::Relaxed) {
                        return Err(fail("плагин остановлен"));
                    }
                    if ms > 7 * 24 * 3600 * 1000 || (repeating && ms < min_period) {
                        return Err(fail("неверный период таймера"));
                    }
                    let mut timers = timers.lock().unwrap();
                    if timers.len() >= 64 {
                        return Err(fail("лимит: 64 таймера"));
                    }
                    let id = next.fetch_add(1, Ordering::Relaxed);
                    let delay = Duration::from_millis(ms);
                    timers.insert(
                        id,
                        Timer {
                            at: Instant::now() + delay,
                            period: repeating.then_some(delay),
                            function,
                        },
                    );
                    Ok(id)
                })?,
            )?;
        }
        let timers = timers.clone();
        table.set(
            "cancel",
            lua.create_function(move |_, id: u64| {
                Ok(timers.lock().unwrap().remove(&id).is_some())
            })?,
        )?;
        api.set("timers", table)?;
    }
    if m.permissions.iter().any(|p| p == "ask") {
        let host = host.clone();
        let runtime = runtime.clone();
        let stop = stopped.clone();
        let plugin_id = m.id.clone();
        let cpu = cpu.clone();
        let wall = wall.clone();
        api.set(
            "ask",
            lua.create_function(move |lua, (text, options): (String, Option<Table>)| {
                let text = text.trim().to_string();
                if text.is_empty() || text.len() > 16_000 {
                    return lua.to_value(&json!({"ok": false, "error": "Текст: от 1 до 16000 байт"}));
                }
                let opts = options
                    .map(|t| lua.from_value::<Value>(mlua::Value::Table(t)))
                    .transpose()?
                    .unwrap_or(json!({}));
                let speak = opts["speak"].as_bool().unwrap_or(false);
                let host_arc = host.upgrade().ok_or_else(|| fail("хост завершился"))?;
                let pid = plugin_id.clone();
                let started = Instant::now();
                let res = runtime.block_on(async {
                    let op = tokio::time::timeout(
                        Duration::from_secs(95),
                        (host_arc.hooks.ask)(pid, text, speak),
                    );
                    let wait_stop = async {
                        while !stop.load(Ordering::Relaxed) {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    };
                    tokio::select! {
                        out = op => out.unwrap_or_else(|_| Err("Ассистент не ответил вовремя".into())),
                        _ = wait_stop => Err("плагин остановлен".into()),
                    }
                });
                let elapsed = started.elapsed();
                *cpu.lock().unwrap() += elapsed;
                *wall.lock().unwrap() += elapsed;
                match res {
                    Ok(answer) => lua.to_value(&json!({"ok": true, "answer": answer})),
                    Err(error) => lua.to_value(&json!({"ok": false, "error": error})),
                }
            })?,
        )?;
    }
    if m.permissions.iter().any(|p| p == "transcribe" || p == "ask") {
        let host = host.clone();
        let runtime = runtime.clone();
        let stop = stopped.clone();
        let cpu = cpu.clone();
        let wall = wall.clone();
        api.set(
            "transcribe",
            lua.create_function(move |lua, (audio_b64, options): (String, Option<Table>)| {
                if audio_b64.trim().is_empty() {
                    return lua.to_value(&json!({"ok": false, "error": "Пустые данные аудио"}));
                }
                let opts = options
                    .map(|t| lua.from_value::<Value>(mlua::Value::Table(t)))
                    .transpose()?
                    .unwrap_or(json!({}));
                let format = opts["format"].as_str().unwrap_or("ogg").to_string();
                let language = opts["language"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let host_arc = host.upgrade().ok_or_else(|| fail("хост завершился"))?;
                let started = Instant::now();
                let res = runtime.block_on(async {
                    let op = tokio::time::timeout(
                        Duration::from_secs(90),
                        (host_arc.hooks.transcribe)(audio_b64, format, language),
                    );
                    let wait_stop = async {
                        while !stop.load(Ordering::Relaxed) {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    };
                    tokio::select! {
                        out = op => out.unwrap_or_else(|_| Err("Распознавание речи не ответило вовремя".into())),
                        _ = wait_stop => Err("плагин остановлен".into()),
                    }
                });
                let elapsed = started.elapsed();
                *cpu.lock().unwrap() += elapsed;
                *wall.lock().unwrap() += elapsed;
                match res {
                    Ok(text) => lua.to_value(&json!({"ok": true, "text": text})),
                    Err(error) => lua.to_value(&json!({"ok": false, "error": error})),
                }
            })?,
        )?;
    }
    if m.permissions.iter().any(|p| p == "station_diagnostics") {
        let host = host.clone();
        api.set(
            "station_diagnostics",
            lua.create_function(move |lua, (section, source, limit): (String, Option<String>, Option<u32>)| {
                let host = host.upgrade().ok_or_else(|| fail("хост завершился"))?;
                match (host.hooks.station_diagnostics)(&section, source.as_deref(), limit) {
                    Ok(value) => lua.to_value(&value),
                    Err(error) => lua.to_value(&json!({"error": error})),
                }
            })?,
        )?;
    }
    if m.permissions.iter().any(|p| p == super::super::ring::PERMISSION) {
        let table = lua.create_table()?;
        let discover = ring.clone();
        table.set("capabilities", lua.create_function(move |lua, ()| {
            lua.to_value(&discover.call("led.rgb.capabilities", Value::Null).map_err(fail)?)
        })?)?;
        let set = ring.clone();
        table.set("set_rgb", lua.create_function(move |_, (zones, ttl_ms): (Table, mlua::Value)| {
            let frame = parse_rgb_table(zones)?;
            let mlua::Value::Integer(ttl_ms) = ttl_ms else { return Err(fail("invalid_rgb_ttl")); };
            set.call("led.rgb.set", json!({"zones":frame,"ttl_ms":ttl_ms})).map_err(fail)?;
            Ok(true)
        })?)?;
        table.set("release", lua.create_function(move |_, ()| {
            ring.call("led.rgb.release", Value::Null).map_err(fail)
                .map(|v| v.as_bool().unwrap_or(false))
        })?)?;
        api.set("led", table)?;
    }
    if m.permissions.iter().any(|p| p == "display") {
        let table = lua.create_table()?;
        table.set("capabilities", lua.create_function(|lua, ()| {
            let kind = crate::led::clock_kind();
            // Без часов поля `kind` нет вовсе: null в Lua — истина.
            lua.to_value(&match kind {
                Some(kind) => json!({"supported": true, "kind": kind, "digits": 4}),
                None => json!({"supported": false, "digits": 0}),
            })
        })?)?;
        // Не чаще двух раз в секунду и не дольше 15 с за раз: часы не должны стать экраном плагина.
        let last: Arc<Mutex<Option<Instant>>> = Arc::default();
        table.set("show", lua.create_function(move |_, (text, ms): (String, Option<f64>)| {
            let now = Instant::now();
            let mut last = last.lock().unwrap();
            if last.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(500)) {
                return Ok(false);
            }
            *last = Some(now);
            let ms = ms.filter(|ms| ms.is_finite()).unwrap_or(5000.0).clamp(1000.0, 15000.0);
            let text: String = text.chars().take(64).collect();
            Ok(crate::led::show_on_clock(&text, Duration::from_millis(ms as u64)))
        })?)?;
        api.set("display", table)?;
    }
    if m.permissions.iter().any(|p| p == "spectrum") {
        let table = lua.create_table()?;
        table.set(
            "spectrum",
            lua.create_function(|lua, ()| lua.to_value(&crate::plugin_feed::snapshot()))?,
        )?;
        api.set("music", table)?;
    }
    if m.permissions.iter().any(|p| p == "say") {
        let (h, id, stop, root) = (host.clone(), m.id.clone(), stopped.clone(), root.to_path_buf());
        api.set("sound", lua.create_function(move |_, name: String| {
            if stop.load(Ordering::Relaxed) {
                return Err(fail("плагин остановлен"));
            }
            let bytes = super::extra::read(&root, &name, super::extra::FILE_MAX)?.ok_or_else(|| fail(format!("в плагине нет файла {name}")))?;
            let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
            Ok(match (host.hooks.sound)(&id, bytes) {
                Ok(()) => (true, None),
                Err(reason) => (false, Some(reason)),
            })
        })?)?;
    }
    let dialog_control = m.permissions.iter().any(|p| p == "dialog");
    let dialog_start = m.permissions.iter().any(|p| p == "dialog.start");
    let dialog_capture = m.permissions.iter().any(|p| p == "dialog.capture")
        && m.permissions.iter().any(|p| p == "commands");
    if dialog_control || dialog_start || dialog_capture {
        let table = lua.create_table()?;
        if dialog_control {
            let (h, id) = (host.clone(), m.id.clone());
            table.set(
                "close",
                lua.create_function(move |_, options: Option<Table>| {
                    let now = options.map(|o| o.get::<Option<bool>>("now")).transpose()?.flatten().unwrap_or(false);
                    let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                    Ok((host.hooks.dialog_close)(&id, now))
                })?,
            )?;
            let h = host.clone();
            table.set(
                "active",
                lua.create_function(move |_, ()| {
                    let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                    Ok((host.hooks.dialog_active)())
                })?,
            )?;
        }
        if dialog_start {
            let (h, id) = (host.clone(), m.id.clone());
            table.set(
                "start",
                lua.create_function(move |lua, (text, prompt, options, quiet): (mlua::Value, mlua::Value, mlua::Value, mlua::Value)| {
                    let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                    let text = match &text {
                        mlua::Value::String(s) => s.to_str().ok(),
                        _ => None,
                    };
                    let prompt = match &prompt {
                        mlua::Value::Nil => None,
                        mlua::Value::String(s) => match s.to_str() {
                            Ok(s) => Some(s),
                            Err(_) => return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_prompt"})),
                        },
                        _ => return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_prompt"})),
                    };
                    let mut quiet_from_opts: Option<serde_json::Value> = None;
                    let options = match options {
                        mlua::Value::Nil => None,
                        mlua::Value::Table(table) => {
                            let mut fields = serde_json::Map::new();
                            let mut saw_quiet_key = false;
                            for pair in table.pairs::<mlua::Value, mlua::Value>() {
                                let (key, value) = pair?;
                                let mlua::Value::String(key) = key else {
                                    return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_options"}));
                                };
                                let Ok(key) = key.to_str() else {
                                    return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_options"}));
                                };
                                if &*key == "quiet_hours" {
                                    saw_quiet_key = true;
                                    match value {
                                        mlua::Value::Nil => {}
                                        mlua::Value::Table(qt) => {
                                            let Ok(v) = lua.from_value::<Value>(mlua::Value::Table(qt)) else {
                                                return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_quiet_hours"}));
                                            };
                                            if !v.is_object() {
                                                return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_quiet_hours"}));
                                            }
                                            quiet_from_opts = Some(v);
                                        }
                                        _ => return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_quiet_hours"})),
                                    }
                                    continue;
                                }
                                let mlua::Value::Boolean(value) = value else {
                                    return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_options"}));
                                };
                                fields.insert(key.to_string(), serde_json::Value::Bool(value));
                            }
                            if fields.is_empty() && saw_quiet_key {
                                None
                            } else {
                                Some(serde_json::Value::Object(fields))
                            }
                        }
                        _ => return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_options"})),
                    };
                    let quiet = match quiet {
                        mlua::Value::Nil => quiet_from_opts,
                        mlua::Value::Table(qt) => {
                            if quiet_from_opts.is_some() {
                                return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_quiet_hours"}));
                            }
                            let Ok(v) = lua.from_value::<Value>(mlua::Value::Table(qt)) else {
                                return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_quiet_hours"}));
                            };
                            if !v.is_object() {
                                return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_quiet_hours"}));
                            }
                            Some(v)
                        }
                        _ => return lua.to_value(&serde_json::json!({"ok":false,"reason":"invalid_quiet_hours"})),
                    };
                    lua.to_value(&host.dialog_start(&id, text.as_deref(), prompt.as_deref(), options.as_ref(), quiet.as_ref()))
                })?,
            )?;
        }
        if dialog_capture {
            let (h, plugin_id) = (host.clone(), m.id.clone());
            table.set(
                "capture",
                lua.create_function(move |_, (capture_id, timeout_s): (String, u64)| {
                    let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                    host.dialog_capture(&plugin_id, runtime_id, &capture_id, timeout_s).map_err(fail)
                })?,
            )?;
            let (h, plugin_id) = (host.clone(), m.id.clone());
            table.set(
                "release",
                lua.create_function(move |_, capture_id: Option<String>| {
                    let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                    Ok(host.dialog_release(&plugin_id, runtime_id, capture_id.as_deref()))
                })?,
            )?;
        }
        api.set("dialog", table)?;
    }
    if m.permissions.iter().any(|p| p == "udp") {
        let udp = Arc::new(Mutex::new(Udp::default()));
        let allowed_static = m.network_allow.clone();
        let allowed_from_settings = m.network_allow_from_settings.clone();
        let stop = stopped.clone();
        let plugin_id = m.id.clone();
        let host_for_udp = host.clone();
        let table = lua.create_table()?;
        table.set(
            "send",
            lua.create_function(move |_, (host_name, port, data): (String, u16, mlua::String)| {
                if stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                let settings = host_for_udp.upgrade().map(|h| h.settings(&plugin_id)).unwrap_or_default();
                let allowed = crate::plugins::effective_network_allow(&allowed_static, &allowed_from_settings, &settings);
                udp.lock().unwrap().send(&host_name, port, &data.as_bytes(), &allowed).map_err(fail)
            })?,
        )?;
        api.set("udp", table)?;
    }
    if m.permissions.iter().any(|p| p == "plugins") {
        install_plugins(lua, api, m, &host, &stopped, &runtime, &cpu, &wall, mailbox, callbacks)?;
    }
    if m.permissions.iter().any(|p| p == "profiles.read") {
        let table = lua.create_table()?;
        let h = host.clone();
        table.set(
            "list",
            lua.create_function(move |lua, ()| {
                let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                lua.to_value(&host.profile_directory())
            })?,
        )?;
        api.set("profiles", table)?;
    }
    if m.permissions.iter().any(|p| p == "journal.write") {
        let table = lua.create_table()?;
        let (h, stop, manifest) = (host.clone(), stopped.clone(), m.clone());
        table.set(
            "append",
            lua.create_function(move |lua, (text, label): (String, Option<String>)| {
                if stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                let id = host.append_journal(&manifest, &text, label.as_deref()).map_err(fail)?;
                let out = lua.create_table()?;
                out.set("ok", true)?;
                out.set("id", id)?;
                Ok(out)
            })?,
        )?;
        api.set("journal", table)?;
    }
    let audio = if m.provides("music") && m.permissions.iter().any(|p| p == "network") {
        let host_arc = host.upgrade().ok_or_else(|| fail("хост завершился"))?;
        let player = Arc::new(crate::mp3_stream::Mp3StreamPlayer::new(
            m.id.clone(),
            host_arc.data_dir.clone(),
            m.network_allow.clone(),
            m.network_allow_from_settings.clone(),
            host.clone(),
        ));
        let table = lua.create_table()?;
        let p_play = player.clone();
        let play_host = host.clone();
        let play_rt = runtime.clone();
        let play_stop = stopped.clone();
        let play_manifest = m.clone();
        table.set(
            "play",
            lua.create_function(move |lua, (url, options): (String, Option<Table>)| {
                if play_stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                let opts = options
                    .map(|t| lua.from_value::<Value>(mlua::Value::Table(t)))
                    .transpose()?
                    .unwrap_or(json!({}));
                let start_sec = opts["start_sec"].as_f64().unwrap_or(0.0);
                let duration = opts["duration"].as_f64().unwrap_or(0.0);
                let host_arc = play_host.upgrade().ok_or_else(|| fail("хост завершился"))?;
                let route = (host_arc.hooks.network)(&play_manifest.id);
                let _enter = play_rt.enter();
                let generation = p_play.play(&url, start_sec, duration, route).map_err(fail)?;
                // Сигнал без URL. Запрос state пойдёт через почтовый ящик после возврата из Lua.
                (host_arc.hooks.event)(&play_manifest, "music.play", Value::Null);
                lua.to_value(&json!({"ok": true, "generation": generation}))
            })?,
        )?;
        let p_stop = player.clone();
        let stop_host = host.clone();
        let stop_manifest = m.clone();
        table.set(
            "stop",
            lua.create_function(move |_, ()| {
                p_stop.stop();
                if let Some(host) = stop_host.upgrade() {
                    (host.hooks.event)(&stop_manifest, "music.stream_changed", Value::Null);
                }
                Ok(true)
            })?,
        )?;
        let p_gain = player.clone();
        table.set(
            "set_gain",
            lua.create_function(move |_, v: f64| {
                p_gain.set_gain(v as f32);
                Ok(true)
            })?,
        )?;
        let p_state = player.clone();
        table.set(
            "state",
            lua.create_function(move |lua, ()| lua.to_value(&p_state.state()))?,
        )?;
        install_volume_sync(lua, &table, m, stopped.clone())?;
        api.set("audio", table)?;
        Some(player)
    } else {
        None
    };
    Ok((timers, audio))
}
/// `jarvis.plugins`: список инструментов других плагинов и вызовы (#136).
#[allow(clippy::too_many_arguments)]
fn install_plugins(
    lua: &Lua,
    api: &Table,
    m: &Manifest,
    host: &Weak<Host>,
    stopped: &Arc<AtomicBool>,
    runtime: &tokio::runtime::Handle,
    cpu: &Arc<Mutex<Instant>>,
    wall: &Arc<Mutex<Instant>>,
    mailbox: mpsc::WeakSender<super::Request>,
    callbacks: Callbacks,
) -> mlua::Result<()> {
    use super::super::bridge;
    fn options(lua: &Lua, opts: Option<Table>) -> mlua::Result<Option<u64>> {
        let opts = opts
            .map(|t| lua.from_value::<Value>(mlua::Value::Table(t)))
            .transpose()?
            .unwrap_or(Value::Null);
        Ok(opts["timeout_ms"].as_u64())
    }
    fn arguments(lua: &Lua, args: Option<mlua::Value>) -> mlua::Result<Value> {
        match args {
            None | Some(mlua::Value::Nil) => Ok(json!({})),
            Some(v) => lua.from_value(v),
        }
    }
    let table = lua.create_table()?;
    let (h, caller) = (host.clone(), m.id.clone());
    table.set(
        "list",
        lua.create_function(move |lua, ()| {
            let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
            lua.to_value(&host.plugin_directory(&caller))
        })?,
    )?;
    let (h, caller, stop, rt, cpu, wall) =
        (host.clone(), m.id.clone(), stopped.clone(), runtime.clone(), cpu.clone(), wall.clone());
    table.set(
        "call",
        lua.create_function(
            move |lua, (target, tool, args, opts): (String, String, Option<mlua::Value>, Option<Table>)| {
                if stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                let args = arguments(lua, args)?;
                let timeout_ms = options(lua, opts)?;
                let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                let started = Instant::now();
                let out = rt.block_on(async {
                    let wait_stop = async {
                        while !stop.load(Ordering::Relaxed) {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    };
                    tokio::select! {
                        out = host.call_plugin_reply(&caller, &target, &tool, args, timeout_ms, true) => out,
                        _ = wait_stop => json!({"ok": false, "error": "плагин остановлен", "code": "error"}),
                    }
                });
                let elapsed = started.elapsed();
                *cpu.lock().unwrap() += elapsed;
                *wall.lock().unwrap() += elapsed;
                lua.to_value(&out)
            },
        )?,
    )?;
    let (h, caller, stop, rt) = (host.clone(), m.id.clone(), stopped.clone(), runtime.clone());
    table.set(
        "call_async",
        lua.create_function(
            move |lua,
                  (target, tool, args, opts, callback): (
                String,
                String,
                Option<mlua::Value>,
                Option<Table>,
                Function,
            )| {
                if stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                let args = arguments(lua, args)?;
                let timeout = bridge::clamp_timeout(options(lua, opts)?);
                let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                let id = wait_for(&callbacks, callback)?;
                let request_id = bridge::new_request_id(&caller);
                let (rid, caller, mailbox) = (request_id.clone(), caller.clone(), mailbox.clone());
                rt.spawn(async move {
                    let started = Instant::now();
                    let result = host.call_plugin(&caller, &target, &tool, args, timeout, &rid, false).await;
                    let value = bridge::reply(&rid, started, result);
                    if let Some(tx) = mailbox.upgrade() {
                        let _ = tx.send(super::Request::Deliver(id, value)).await;
                    }
                });
                Ok(request_id)
            },
        )?,
    )?;
    api.set("plugins", table)?;
    Ok(())
}

/// Самый большой UDP-пакет без фрагментации в обычной сети (1500 − заголовки).
pub const UDP_MAX: usize = 1472;
/// Пакетов в секунду на плагин и запас на всплеск.
const UDP_RATE: f64 = 400.0;
const UDP_BURST: f64 = 100.0;

/// `jarvis.udp`: отправка пакетов на разрешённые в network_allow адреса (#146).
#[derive(Default)]
pub struct Udp {
    v4: Option<std::net::UdpSocket>,
    v6: Option<std::net::UdpSocket>,
    tokens: f64,
    refill: Option<Instant>,
    resolved: BTreeMap<String, (std::net::IpAddr, Instant)>,
}

impl Udp {
    fn target(&mut self, host: &str, allowed: &[String]) -> Result<std::net::IpAddr, String> {
        use std::net::{IpAddr, ToSocketAddrs};
        let host = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
        if host.is_empty() || host.len() > 253 {
            return Err("неверный адрес UDP".into());
        }
        if !crate::plugins::permitted_host(&host, "", allowed) {
            return Err("адрес не разрешён в network_allow".into());
        }
        let ip = match host.parse::<IpAddr>() {
            Ok(ip) => ip,
            Err(_) => match self.resolved.get(&host).filter(|(_, at)| at.elapsed() < Duration::from_secs(60)) {
                Some((ip, _)) => *ip,
                None => {
                    let ip = (host.as_str(), 9)
                        .to_socket_addrs()
                        .map_err(|_| "не удалось найти адрес UDP".to_string())?
                        .map(|a| a.ip())
                        .find(|ip| ip.is_ipv4())
                        .ok_or("не удалось найти адрес UDP")?;
                    if self.resolved.len() > 32 {
                        self.resolved.clear();
                    }
                    self.resolved.insert(host.clone(), (ip, Instant::now()));
                    ip
                }
            },
        };
        if ip.is_loopback() || ip.is_unspecified() {
            return Err("UDP на саму колонку запрещён".into());
        }
        Ok(ip)
    }

    fn take_token(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = self.refill.replace(now).map_or(UDP_BURST / UDP_RATE, |at| now.duration_since(at).as_secs_f64());
        self.tokens = (self.tokens + elapsed * UDP_RATE).min(UDP_BURST);
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }

    pub fn send(&mut self, host: &str, port: u16, data: &[u8], allowed: &[String]) -> Result<usize, String> {
        if port == 0 {
            return Err("неверный порт UDP".into());
        }
        if data.is_empty() || data.len() > UDP_MAX {
            return Err(format!("UDP-пакет: от 1 до {UDP_MAX} байт"));
        }
        let ip = self.target(host, allowed)?;
        if !self.take_token() {
            return Err(format!("лимит: {} UDP-пакетов в секунду", UDP_RATE as u32));
        }
        let slot = if ip.is_ipv4() { &mut self.v4 } else { &mut self.v6 };
        if slot.is_none() {
            let bind = if ip.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
            let socket = std::net::UdpSocket::bind(bind).map_err(|e| e.to_string())?;
            socket.set_nonblocking(true).map_err(|e| e.to_string())?;
            let _ = socket.set_broadcast(true);
            *slot = Some(socket);
        }
        let socket = slot.as_ref().unwrap();
        match socket.send_to(data, (ip, port)) {
            Ok(n) => Ok(n),
            // Очередь сокета полна: пакет света проще потерять, чем ждать.
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(0),
            Err(e) => Err(e.to_string()),
        }
    }
}

fn read_store(path: &std::path::Path, data_dir: &std::path::Path) -> mlua::Result<Map<String, Value>> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(fail(e)),
    };
    let mut bytes = Vec::new();
    // На диске строки-секреты лежат в base64 с nonce и тегом, поэтому файл больше открытого JSON.
    file.take(512 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(fail)?;
    if bytes.len() > 512 * 1024 {
        return Err(fail("хранилище больше 256 КБ"));
    }
    let mut value: Value = serde_json::from_slice(&bytes).map_err(fail)?;
    let dirty = crate::secrets::to_seal(data_dir, &value);
    let secrets = crate::secrets::SecretBox::open(data_dir).map_err(fail)?;
    let failed = secrets.decrypt_json(&mut value);
    if failed > 0 {
        log::warn!("секреты: {} значений не расшифровано в {}", failed, path.display());
    }
    if dirty || failed > 0 {
        crate::secrets::write_encrypted(data_dir, path, &value, true).map_err(fail)?;
    }
    serde_json::from_value(value).map_err(fail)
}

#[cfg(test)]
mod volume_tests {
    use super::*;

    #[test]
    fn sync_volume_is_opt_in_and_stops_with_the_plugin() {
        let lua = Lua::new();
        let audio = lua.create_table().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let mut m = Manifest { permissions: vec!["events".into(), "speaker.volume".into()], ..Default::default() };
        install_volume_sync(&lua, &audio, &m, stopped.clone()).unwrap();
        assert!(!audio.contains_key("speaker_volume").unwrap());
        assert!(!audio.contains_key("sync_volume").unwrap());

        m.permissions.push("speaker.volume.sync".into());
        install_volume_sync(&lua, &audio, &m, stopped.clone()).unwrap();
        lua.globals().set("audio", audio).unwrap();
        lua.load(r#"
            assert(audio.sync_volume(40) == nil)
            assert(audio.sync_volume("40", 20) == nil)
            assert(audio.sync_volume(42.5, 20) == nil)
            assert(audio.sync_volume(200, 20) == nil)
        "#).exec().unwrap();
        stopped.store(true, Ordering::Relaxed);
        lua.load(r#"
            local pct, steps = audio.speaker_volume()
            assert(pct == nil and steps == 0)
            assert(audio.sync_volume(25, 30) == nil)
        "#).exec().unwrap();
    }
}

#[cfg(test)]
mod tls_tests {
    use super::*;

    #[test]
    fn udp_checks_allow_list_size_and_loopback() {
        let allowed = vec!["192.168.0.0/16".to_string(), "lamp.example".to_string()];
        let mut udp = Udp::default();
        assert!(udp.send("10.0.0.5", 7777, b"x", &allowed).unwrap_err().contains("network_allow"));
        assert!(udp.send("127.0.0.1", 7777, b"x", &["127.0.0.0/8".into()]).unwrap_err().contains("колонку"));
        assert!(udp.send("192.168.1.2", 7777, &[0; UDP_MAX + 1], &allowed).is_err());
        assert!(udp.send("192.168.1.2", 0, b"x", &allowed).is_err());
        assert!(udp.target("192.168.1.2", &allowed).is_ok());
        let burst = (0..1000).take_while(|_| udp.take_token()).count();
        assert!((50..=120).contains(&burst), "{burst}");
    }

    #[test]
    fn russian_root_is_embedded_and_parses() {
        assert_eq!(extra_roots(&["russian_trusted".into()]).unwrap().len(), 1);
        assert!(extra_roots(&[]).unwrap().is_empty());
        assert!(extra_roots(&["other".into()]).is_err());
    }
}
