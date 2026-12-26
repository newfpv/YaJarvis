use super::*;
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
) -> mlua::Result<reqwest::Client> {
    let host_arc = host.upgrade().ok_or_else(|| fail("хост завершился"))?;
    let route = if is_service {
        runtime
            .block_on((host_arc.hooks.request)(plugin_id.to_owned(), "network".into(), Value::Null))
            .map_err(fail)?
    } else {
        (host_arc.hooks.network)()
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
    let client = builder.build().map_err(fail)?;
    *g = Some((route, client.clone()));
    Ok(client)
}
pub fn install(
    lua: &Lua,
    api: &Table,
    m: &Manifest,
    host: Weak<Host>,
    stopped: Arc<AtomicBool>,
    runtime: tokio::runtime::Handle,
    cpu: Arc<Mutex<Instant>>,
    wall: Arc<Mutex<Instant>>,
    mailbox: mpsc::WeakSender<super::Request>,
    callbacks: Callbacks,
) -> mlua::Result<(Timers, Option<Arc<crate::mp3_stream::Mp3StreamPlayer>>)> {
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
        let dir = host
            .upgrade()
            .ok_or_else(|| fail("хост завершился"))?
            .data_dir
            .join("plugins-data");
        std::fs::create_dir_all(&dir).map_err(fail)?;
        let path = dir.join(format!("{}.json", m.id));
        let store = lua.create_table()?;
        let p = path.clone();
        let stop = stopped.clone();
        store.set(
            "get",
            lua.create_function(move |lua, key: String| {
                let _lock = super::super::STORE_LOCK.lock().unwrap();
                if stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                let data = read_store(&p)?;
                match data.get(&key) {
                    Some(value) => lua.to_value(value),
                    None => Ok(mlua::Value::Nil),
                }
            })?,
        )?;
        let stop = stopped.clone();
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
                let mut data = read_store(&path)?;
                if value.is_null() {
                    data.remove(&key);
                } else {
                    data.insert(key, value);
                }
                let bytes = serde_json::to_vec(&data).map_err(fail)?;
                if bytes.len() > 256 * 1024 {
                    return Err(fail("хранилище больше 256 КБ"));
                }
                crate::settings::write_atomic(&path, &bytes, 0o600).map_err(fail)
            })?,
        )?;
        api.set("store", store)?;
    }
    if m.permissions.iter().any(|p| p == "network") {
        api.set("online", lua.create_function(|_, ()| Ok(crate::net::ready()))?)?;
        let allowed = m.network_allow.clone();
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
                    resolve_http_client(&host, &runtime, &plugin_id, true, &tls_roots, &cached_client)?;
                    Ok(true)
                })?,
            )?;
        }
        let (fetch_host, fetch_runtime, fetch_cpu, fetch_wall) =
            (host.clone(), runtime.clone(), cpu.clone(), wall.clone());
        api.set("fetch",lua.create_function(move |lua,(url,options):(String,Option<Table>)|{
            let started=Instant::now();let until=*fetch_wall.lock().unwrap();
            let mut url=reqwest::Url::parse(&url).map_err(|_|fail("неверный URL"))?;
            if !permitted(&url,&allowed){return Err(fail("домен не разрешён в network_allow"));}
            let options=options.map(|t|lua.from_value::<Value>(mlua::Value::Table(t))).transpose()?.unwrap_or(json!({}));
            let method=options["method"].as_str().unwrap_or("GET");let method=reqwest::Method::from_bytes(method.as_bytes()).map_err(|_|fail("неверный HTTP метод"))?;
            let req_timeout = options
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .map(|ms| Duration::from_millis(ms.clamp(1000, 25_000)));
            let body_opt=options.get("body").filter(|v|!v.is_null());
            let body_b64_opt=options.get("body_base64").filter(|v|!v.is_null());
            let multipart_opt=options.get("multipart").filter(|v|!v.is_null());
            if [body_opt.is_some(),body_b64_opt.is_some(),multipart_opt.is_some()].into_iter().filter(|&x|x).count()>1{
                return Err(fail("укажите только один тип тела запроса"));
            }
            let mut auto_content_type: Option<String> = None;
            let raw_body: Vec<u8> = if let Some(b) = body_opt {
                let s=b.as_str().ok_or_else(||fail("HTTP body должен быть строкой"))?;
                if s.len()>1024*1024{return Err(fail("HTTP body больше 1 МБ"));}
                s.as_bytes().to_vec()
            } else if let Some(b) = body_b64_opt {
                let s=b.as_str().ok_or_else(||fail("body_base64 должен быть строкой"))?;
                let bytes=B64.decode(s).map_err(|_|fail("неверный body_base64"))?;
                if bytes.len()>3*1024*1024{return Err(fail("body_base64 больше 3 МБ"));}
                bytes
            } else if let Some(parts) = multipart_opt {
                let parts=parts.as_array().ok_or_else(||fail("multipart должен быть массивом"))?;
                let boundary=format!("jarvis-{}",crate::settings::rand_hex(12));
                auto_content_type=Some(format!("multipart/form-data; boundary={boundary}"));
                encode_multipart(&boundary,parts)?
            } else { Vec::new() };
            let resp_enc=options.get("response_encoding").and_then(Value::as_str).unwrap_or("utf8");
            if !matches!(resp_enc,"utf8"|"base64"){return Err(fail("неверный response_encoding"));}
            let headers: BTreeMap<String,String>=options.get("headers").filter(|v|!v.is_null()).map(|v|serde_json::from_value(v.clone())).transpose().map_err(fail)?.unwrap_or_default();
            let client = resolve_http_client(&fetch_host, &fetch_runtime, &plugin_id, is_service, &tls_roots, &cached_client)?;
            let result: Result<Value, (mlua::Error, bool)>=fetch_runtime.block_on(async {
                let operation=async {
                    for redirect in 0..=5 {
                        if !permitted(&url,&allowed){return Err((fail("переход на запрещённый домен"),false));}
                        let mut request=client.request(method.clone(),url.clone()).body(raw_body.clone());
                        if let Some(t) = req_timeout {
                            request = request.timeout(t);
                        }
                        if let Some(ct)=&auto_content_type && !headers.keys().any(|k|k.eq_ignore_ascii_case("content-type")){
                            request=request.header("Content-Type",ct);
                        }
                        for (key,value) in &headers {request=request.header(key,value);}
                        let mut response=request.send().await.map_err(|e|(fail(crate::net::short(&e)),true))?;
                        if response.status().is_redirection() {
                            if redirect==5 || !matches!(method,reqwest::Method::GET|reqwest::Method::HEAD){return Err((fail("HTTP redirect отклонён"),false));}
                            let next=response.headers().get(reqwest::header::LOCATION).and_then(|v|v.to_str().ok()).ok_or_else(||(fail("redirect без Location"),false))?;
                            let next=url.join(next).map_err(|e|(fail(e),false))?;
                            if url.scheme()=="https" && next.scheme()!="https" {return Err((fail("небезопасный HTTP redirect"),false));}
                            // Credentials cannot cross origins, even if both hosts are allowed.
                            if next.origin()!=url.origin() && !headers.is_empty(){return Err((fail("redirect с заголовками на другой домен"),false));}
                            url=next;continue;
                        }
                        let status=response.status().as_u16();let mut bytes=Vec::new();
                        let limit=if resp_enc=="base64" || is_service {4*1024*1024}else{1024*1024};
                        while let Some(chunk)=response.chunk().await.map_err(|e|(fail(crate::net::short(&e)),true))? {
                            if bytes.len()+chunk.len()>limit{return Err((fail(if limit>1024*1024{"HTTP ответ больше 4 МБ"}else{"HTTP ответ больше 1 МБ"}),false));}bytes.extend_from_slice(&chunk);
                        }
                        if resp_enc=="base64" {
                            return Ok(json!({"status":status,"ok":(200..300).contains(&status),"body_base64":B64.encode(&bytes)}));
                        }
                        return Ok(json!({"status":status,"ok":(200..300).contains(&status),"body":String::from_utf8(bytes).map_err(|e|(fail(e),false))?}));
                    }
                    Err((fail("слишком много redirect"),false))
                };
                tokio::select! {
                    value=operation=>value,
                    _=async {loop {if stop.load(Ordering::Relaxed) || Instant::now()>=until {break;}tokio::time::sleep(Duration::from_millis(25)).await;}}=>Err((fail("HTTP прерван или превышено время"),!stop.load(Ordering::Relaxed))),
                }
            });
            let result = match result {
                Ok(v) => Ok(v),
                Err((e, reset)) => {
                    if reset {
                        *cached_client.lock().unwrap() = None;
                    }
                    Err(e)
                }
            };
            *fetch_cpu.lock().unwrap()+=started.elapsed();
            lua.to_value(&result?)
        })?)?;
    }
    let timers: Timers = Arc::default();
    // Подсветке под музыку нужно ~30 кадров в секунду, остальным хватит 10.
    let min_period = if m.permissions.iter().any(|p| p == "spectrum") { 33 } else { 100 };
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
    let has_spectrum = m.permissions.iter().any(|p| p == "spectrum");
    let has_music = m.permissions.iter().any(|p| p == "music");
    if has_spectrum || has_music {
        let table = lua.create_table()?;
        if has_spectrum {
            table.set(
                "spectrum",
                lua.create_function(|lua, ()| lua.to_value(&crate::plugin_feed::snapshot()))?,
            )?;
        }
        if has_music {
            let h = host.clone();
            table.set(
                "providers",
                lua.create_function(move |lua, ()| {
                    let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                    lua.to_value(&host.music_provider_list())
                })?,
            )?;
            let (h, rt, cpu, wall, stop) = (
                host.clone(),
                runtime.clone(),
                cpu.clone(),
                wall.clone(),
                stopped.clone(),
            );
            table.set(
                "call",
                lua.create_function(
                    move |lua,
                          (source, op, args, opts): (
                        String,
                        String,
                        Option<mlua::Value>,
                        Option<Table>,
                    )| {
                        if stop.load(Ordering::Relaxed) {
                            return Err(fail("плагин остановлен"));
                        }
                        let source = source.trim().to_string();
                        let op = op.trim().to_string();
                        if source.is_empty() || op.is_empty() {
                            return lua.to_value(&json!({
                                "ok": false,
                                "error": "Нужны id музыкального плагина и операция"
                            }));
                        }
                        if !crate::music::Music::plugin_op_allowed(&op) {
                            return lua.to_value(&json!({
                                "ok": false,
                                "error": format!(
                                    "Операция «{}» недоступна плагинам",
                                    crate::plugins::clip(&op, 40)
                                )
                            }));
                        }
                        let args = match args {
                            None | Some(mlua::Value::Nil) => json!({}),
                            Some(v) => lua.from_value::<Value>(v)?,
                        };
                        if !args.is_object() && !args.is_null() {
                            return lua.to_value(&json!({
                                "ok": false,
                                "error": "Аргументы операции: объект"
                            }));
                        }
                        let opts = opts
                            .map(|t| lua.from_value::<Value>(mlua::Value::Table(t)))
                            .transpose()?
                            .unwrap_or(json!({}));
                        let timeout_ms = opts["timeout_ms"]
                            .as_u64()
                            .unwrap_or(30_000)
                            .clamp(1_000, 70_000);
                        let host = h.upgrade().ok_or_else(|| fail("хост завершился"))?;
                        let started = Instant::now();
                        let res = rt.block_on(async {
                            let wait_stop = async {
                                while !stop.load(Ordering::Relaxed) {
                                    tokio::time::sleep(Duration::from_millis(25)).await;
                                }
                            };
                            tokio::select! {
                                out = (host.hooks.music_call)(source, op, args, timeout_ms) => out,
                                _ = wait_stop => Err("плагин остановлен".to_string()),
                            }
                        });
                        let elapsed = started.elapsed();
                        *cpu.lock().unwrap() += elapsed;
                        *wall.lock().unwrap() += elapsed;
                        match res {
                            Ok(value) => lua.to_value(&json!({"ok": true, "value": value})),
                            Err(error) => lua.to_value(&json!({
                                "ok": false,
                                "error": crate::plugins::clip(&error, 300)
                            })),
                        }
                    },
                )?,
            )?;
        }
        api.set("music", table)?;
    }
    if m.permissions.iter().any(|p| p == "dialog") {
        let table = lua.create_table()?;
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
        api.set("dialog", table)?;
    }
    if m.permissions.iter().any(|p| p == "udp") {
        let udp = Arc::new(Mutex::new(Udp::default()));
        let (allowed, stop) = (m.network_allow.clone(), stopped.clone());
        let table = lua.create_table()?;
        table.set(
            "send",
            lua.create_function(move |_, (host, port, data): (String, u16, mlua::String)| {
                if stop.load(Ordering::Relaxed) {
                    return Err(fail("плагин остановлен"));
                }
                udp.lock().unwrap().send(&host, port, &data.as_bytes(), &allowed).map_err(fail)
            })?,
        )?;
        api.set("udp", table)?;
    }
    if m.permissions.iter().any(|p| p == "plugins") {
        install_plugins(lua, api, m, &host, &stopped, &runtime, &cpu, &wall, mailbox, callbacks)?;
    }
    let audio = if m.provides("music") && m.permissions.iter().any(|p| p == "network") {
        let host_arc = host.upgrade().ok_or_else(|| fail("хост завершился"))?;
        let player = Arc::new(crate::mp3_stream::Mp3StreamPlayer::new(
            m.id.clone(),
            host_arc.data_dir.clone(),
            m.network_allow.clone(),
        ));
        let table = lua.create_table()?;
        let p_play = player.clone();
        let play_host = host.clone();
        let play_rt = runtime.clone();
        let play_stop = stopped.clone();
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
                let route = (host_arc.hooks.network)();
                let _enter = play_rt.enter();
                let generation = p_play.play(&url, start_sec, duration, route).map_err(fail)?;
                lua.to_value(&json!({"ok": true, "generation": generation}))
            })?,
        )?;
        let p_stop = player.clone();
        table.set(
            "stop",
            lua.create_function(move |_, ()| {
                p_stop.stop();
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
    let next = Arc::new(std::sync::atomic::AtomicU64::new(1));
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
                let id = next.fetch_add(1, Ordering::Relaxed);
                {
                    let mut g = callbacks.lock().unwrap();
                    if g.len() >= MAX_PENDING_CALLBACKS {
                        return Err(fail(format!("лимит: {MAX_PENDING_CALLBACKS} асинхронных вызовов")));
                    }
                    g.insert(id, callback);
                }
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

fn read_store(path: &std::path::Path) -> mlua::Result<Map<String, Value>> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(fail(e)),
    };
    let mut bytes = Vec::new();
    file.take(256 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(fail)?;
    if bytes.len() > 256 * 1024 {
        return Err(fail("хранилище больше 256 КБ"));
    }
    serde_json::from_slice(&bytes).map_err(fail)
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
