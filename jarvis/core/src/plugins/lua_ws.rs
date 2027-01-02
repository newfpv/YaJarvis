//! Исходящие WebSocket для Lua. Сеть работает в Tokio, Lua вызывается только из VM.
use super::super::{Function, Lua, Request, Table};
use super::{Fetcher, fail, permitted, resolve_http_client};
use futures_util::{SinkExt, StreamExt};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, WebSocketConfig},
    },
};

const MAX_SOCKETS: usize = 4;
const MAX_MESSAGE: usize = 256 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
type Mailbox = mpsc::WeakSender<Request>;
pub(in super::super) type Sockets = Arc<Mutex<BTreeMap<u64, Socket>>>;
pub(in super::super) struct Socket {
    callback: Function,
    writer: Option<mpsc::Sender<Message>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Socket {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(in super::super) enum Event {
    Open(Option<String>),
    Data(Message),
    Close(Option<u16>),
    Error(&'static str, Option<u16>),
}

pub(in super::super) fn deliver(
    lua: &Lua,
    sockets: &Sockets,
    id: u64,
    event: Event,
) -> mlua::Result<()> {
    // Освободить слот до вызова обработчика: он может тут же открыть новое соединение.
    let callback = {
        let mut map = sockets.lock().unwrap();
        let Some(socket) = map.get(&id) else {
            return Ok(());
        };
        let f = socket.callback.clone();
        if matches!(event, Event::Close(_) | Event::Error(..)) {
            map.remove(&id);
        } else if socket.writer.is_none() {
            return Ok(());
        }
        f
    };
    let result = (|| {
        let ev = lua.create_table()?;
        ev.set("id", id)?;
        let kind = match event {
            Event::Open(protocol) => {
                ev.set("protocol", protocol)?;
                "open"
            }
            Event::Data(msg) => {
                let kind = if msg.is_text() {
                    "text"
                } else if msg.is_binary() {
                    "binary"
                } else {
                    "pong"
                };
                ev.set("data", lua.create_string(msg.into_data())?)?;
                kind
            }
            Event::Close(code) => {
                ev.set("code", code)?;
                "close"
            }
            Event::Error(error, status) => {
                ev.set("error", error)?;
                ev.set("status", status)?;
                "error"
            }
        };
        ev.set("type", kind)?;
        callback.call::<()>(ev)
    })();
    if result.is_err() {
        sockets.lock().unwrap().remove(&id);
    }
    result
}

fn target(raw: &str, allowed: &[String]) -> mlua::Result<reqwest::Url> {
    if raw.len() > 8192 {
        return Err(fail("WebSocket: слишком длинный адрес"));
    }
    let mut url = reqwest::Url::parse(raw).map_err(|_| fail("WebSocket: неверный адрес"))?;
    let scheme = match url.scheme() {
        "ws" => "http",
        "wss" => "https",
        _ => return Err(fail("WebSocket: нужен ws:// или wss://")),
    };
    url.set_scheme(scheme)
        .map_err(|_| fail("WebSocket: неверный адрес"))?;
    if url.fragment().is_some() || !permitted(&url, allowed) {
        return Err(fail("WebSocket: адрес не разрешён в network_allow"));
    }
    Ok(url)
}

fn headers(opts: Option<Table>) -> mlua::Result<HeaderMap> {
    let mut out = HeaderMap::new();
    let mut size = 0;
    if let Some(opts) = opts
        && let Some(h) = opts.raw_get::<Option<Table>>("headers")?
    {
        for pair in h.pairs::<String, String>() {
            let (key, value) = pair?;
            size += key.len() + value.len();
            if size > 16384 || out.len() >= 32 {
                return Err(fail("WebSocket: слишком много заголовков"));
            }
            let name = HeaderName::from_bytes(key.as_bytes())
                .map_err(|_| fail("WebSocket: неверное имя заголовка"))?;
            let k = name.as_str();
            if matches!(
                k,
                "host"
                    | "connection"
                    | "upgrade"
                    | "content-length"
                    | "transfer-encoding"
                    | "te"
                    | "trailer"
                    | "expect"
                    | "keep-alive"
            ) || k.starts_with("proxy-")
                || (k.starts_with("sec-websocket-") && k != "sec-websocket-protocol")
                || out.contains_key(&name)
            {
                return Err(fail("WebSocket: запрещённый или повторный заголовок"));
            }
            let mut v =
                HeaderValue::from_str(&value).map_err(|_| fail("WebSocket: неверный заголовок"))?;
            v.set_sensitive(true);
            out.insert(name, v);
        }
    }
    Ok(out)
}

pub(super) fn install(
    lua: &Lua,
    api: &Table,
    f: &Arc<Fetcher>,
    sockets: &Sockets,
    mail: Mailbox,
) -> mlua::Result<()> {
    let ws = lua.create_table()?;
    let f = f.clone();
    let map = Arc::downgrade(sockets);
    // Отдельный кеш: для Upgrade по TLS нужен HTTP/1.1 без согласования HTTP/2.
    let cache = Mutex::new(None);
    ws.set(
        "open",
        lua.create_function(
            move |_, (raw, opts, callback): (String, Option<Table>, Function)| {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let sockets = map.upgrade().ok_or_else(|| fail("плагин остановлен"))?;
                if f.stop.load(Ordering::Relaxed) || sockets.lock().unwrap().len() >= MAX_SOCKETS {
                    return Err(fail(
                        "WebSocket: плагин остановлен или достигнут лимит соединений",
                    ));
                }
                let settings = f.host.upgrade().map(|h| h.settings(&f.plugin_id)).unwrap_or_default();
                let allowed = crate::plugins::effective_network_allow(&f.allowed_static, &f.allowed_from_settings, &settings);
                let url = target(&raw, &allowed)?;
                let h = headers(opts)?;
                let client = resolve_http_client(
                    &f.host,
                    &f.runtime,
                    &f.plugin_id,
                    f.is_service,
                    &f.tls_roots,
                    &cache,
                    true,
                )?;
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let (writer, rx) = mpsc::channel(4);
                let mailbox = mail.clone();
                let task = f.runtime.spawn(async move {
                    let end = run(client, url, h, rx, &mailbox, id).await;
                    let _ = emit(&mailbox, id, end).await;
                });
                sockets.lock().unwrap().insert(
                    id,
                    Socket {
                        callback,
                        writer: Some(writer),
                        task,
                    },
                );
                Ok(id)
            },
        )?,
    )?;
    let map = Arc::downgrade(sockets);
    ws.set(
        "send",
        lua.create_function(
            move |_, (id, data, kind): (u64, mlua::String, Option<String>)| {
                let sockets = map.upgrade().ok_or_else(|| fail("плагин остановлен"))?;
                let kind = kind.as_deref().unwrap_or("text");
                if data.as_bytes().len() > if kind == "ping" { 125 } else { MAX_MESSAGE } {
                    return Err(fail("WebSocket: слишком большое сообщение"));
                }
                let msg = match kind {
                    "text" => Message::text(data.to_str()?.to_string()),
                    "binary" => Message::binary(data.as_bytes().to_vec()),
                    "ping" => Message::Ping(data.as_bytes().to_vec().into()),
                    _ => return Err(fail("WebSocket: нужен text, binary или ping")),
                };
                let sockets = sockets.lock().unwrap();
                let Some(tx) = sockets.get(&id).and_then(|s| s.writer.as_ref()) else {
                    return Ok(false);
                };
                Ok(tx.try_send(msg).is_ok())
            },
        )?,
    )?;
    let map = Arc::downgrade(sockets);
    ws.set(
        "close",
        lua.create_function(move |_, id: u64| {
            let Some(sockets) = map.upgrade() else {
                return Ok(false);
            };
            Ok(sockets
                .lock()
                .unwrap()
                .get_mut(&id)
                .and_then(|s| s.writer.take())
                .is_some())
        })?,
    )?;
    api.set("ws", ws)
}

// Не держать сильную ссылку на очередь VM. До следующего чтения ждём
// обработки кадра, чтобы медленный Lua не заполнил память колонки.
async fn emit(mail: &Mailbox, id: u64, event: Event) -> bool {
    let (done, wait) = oneshot::channel();
    let Some(tx) = mail.upgrade() else {
        return false;
    };
    if tx.send(Request::Socket(id, event, done)).await.is_err() {
        return false;
    }
    drop(tx);
    wait.await.is_ok()
}

fn contains_token(h: &HeaderMap, key: &str, token: &str) -> bool {
    h.get_all(key)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.trim().eq_ignore_ascii_case(token))
}

async fn connect(
    client: reqwest::Client,
    url: reqwest::Url,
    h: HeaderMap,
) -> Result<(WebSocketStream<reqwest::Upgraded>, Option<String>), Event> {
    let key = generate_key();
    let expected = derive_accept_key(key.as_bytes());
    let protocol = h.get("sec-websocket-protocol").cloned();
    let r = client
        .get(url)
        .headers(h)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", key)
        .send()
        .await
        .map_err(|_| Event::Error("connect", None))?;
    if r.status() != 101 {
        return Err(Event::Error("http", Some(r.status().as_u16())));
    }
    let h = r.headers();
    let invalid = || Event::Error("handshake", None);
    if !contains_token(h, "connection", "upgrade")
        || !contains_token(h, "upgrade", "websocket")
        || h.get_all("sec-websocket-accept").iter().count() != 1
        || h.get("sec-websocket-accept").and_then(|v| v.to_str().ok()) != Some(expected.as_str())
        || h.contains_key("sec-websocket-extensions")
        || h.get_all("sec-websocket-protocol").iter().count() > 1
    {
        return Err(invalid());
    }
    let selected = if let Some(v) = h.get("sec-websocket-protocol") {
        let name = v.to_str().map_err(|_| invalid())?;
        if name.is_empty()
            || !protocol
                .as_ref()
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.split(',').any(|p| p.trim() == name))
        {
            return Err(invalid());
        }
        Some(name.to_string())
    } else {
        None
    };
    let io = r.upgrade().await.map_err(|_| invalid())?;
    let cfg = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
        .read_buffer_size(8192)
        .write_buffer_size(8192)
        .max_write_buffer_size(MAX_MESSAGE + 16384);
    Ok((
        WebSocketStream::from_raw_socket(io, Role::Client, Some(cfg)).await,
        selected,
    ))
}

async fn run(
    client: reqwest::Client,
    url: reqwest::Url,
    h: HeaderMap,
    mut rx: mpsc::Receiver<Message>,
    mail: &Mailbox,
    id: u64,
) -> Event {
    let (mut socket, protocol) = match timeout(IO_TIMEOUT, connect(client, url, h)).await {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => return err,
        Err(_) => return Event::Error("timeout", None),
    };
    if !emit(mail, id, Event::Open(protocol)).await {
        return Event::Close(None);
    }
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                None => {
                    let _ = timeout(IO_TIMEOUT, socket.close(None)).await;
                    return Event::Close(None);
                }
                Some(m) => {
                    if !matches!(timeout(IO_TIMEOUT, socket.send(m)).await, Ok(Ok(()))) {
                        return Event::Error("write", None);
                    }
                }
            },
            frame = socket.next() => match frame {
                Some(Ok(Message::Close(frame))) => {
                    let _ = timeout(IO_TIMEOUT, socket.flush()).await;
                    return Event::Close(frame.map(|f| u16::from(f.code)));
                }
                Some(Ok(Message::Ping(_))) => {
                    if !matches!(timeout(IO_TIMEOUT, socket.flush()).await, Ok(Ok(()))) {
                        return Event::Error("write", None);
                    }
                }
                Some(Ok(msg)) => {
                    if !emit(mail, id, Event::Data(msg)).await {
                        return Event::Close(None);
                    }
                }
                _ => return Event::Error("read", None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_respects_origin_scheme_and_port() {
        let rules = ["https://events.example.org:8443".into()];
        let url = target("wss://events.example.org:8443/feed?q=1", &rules).unwrap();
        assert_eq!(url.as_str(), "https://events.example.org:8443/feed?q=1");
        for raw in [
            "ws://events.example.org:8443/",
            "wss://events.example.org/",
            "https://events.example.org:8443/",
            "wss://events.example.org.evil.invalid:8443/",
            "wss://user:pass@events.example.org:8443/",
            "wss://events.example.org:8443/#fragment",
        ] {
            assert!(target(raw, &rules).is_err());
        }
    }
}
