//! Optional in-process VLESS client. No subprocesses, system proxy, TUN or changes to host routing.
//! TCP/WebSocket, TLS, and authenticated REALITY with optional XTLS Vision on TCP.
mod config;
mod chrome;
mod client_hello;
mod firefox;
mod protocol;
mod reality;
#[cfg(test)]
mod tests;
mod tls_io;
mod transport;
mod udp;
mod vision;
mod websocket;
mod xhttp;

use config::Config;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
};

pub struct Vpn {
    apply_lock: tokio::sync::Mutex<()>,
    active: Mutex<Option<Live>>,
    stopped: AtomicBool,
}
struct Live {
    raw: String,
    state: Value,
    task: JoinHandle<()>,
    cancel: tokio::sync::watch::Sender<bool>,
}
impl Drop for Live {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Live {
    async fn close(mut self) {
        self.cancel.send_replace(true);
        let _ = (&mut self.task).await;
    }
}
impl Default for Vpn {
    fn default() -> Self {
        Self::new()
    }
}
impl Vpn {
    pub fn new() -> Self {
        Self {
            apply_lock: tokio::sync::Mutex::new(()),
            active: Mutex::new(None),
            stopped: AtomicBool::new(false),
        }
    }

    /// Validate a replacement without changing the active tunnel or opening network sockets.
    pub fn validate(params: Value) -> Result<Value, String> {
        let raw = params
            .get("link")
            .and_then(Value::as_str)
            .ok_or("VPN: нужен параметр link")?
            .trim();
        if raw.is_empty() {
            return Ok(json!({}));
        }
        Ok(Config::parse(raw)?.info())
    }

    /// Measure latency and HTTP reachability through a VLESS node without altering the active tunnel.
    pub async fn probe(params: Value) -> Result<Value, String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let raw = params
            .get("link")
            .and_then(Value::as_str)
            .ok_or("VPN: нужен параметр link")?
            .trim();
        if raw.is_empty() {
            return Err("VPN: пустая ссылка".into());
        }
        let timeout_ms = params
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(5000)
            .clamp(1000, 15000);
        let config = Arc::new(Config::parse(raw)?);
        let tls = transport::tls_config(&config)?;
        let target = protocol::Target {
            address: protocol::Address::Domain(b"www.gstatic.com".to_vec()),
            port: 80,
        };
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(Duration::from_millis(timeout_ms), async move {
            let mut io = transport::dial(&config, tls, &target)
                .await
                .map_err(|e| e.to_string())?;
            io.write_all(
                b"GET /generate_204 HTTP/1.1\r\nHost: www.gstatic.com\r\nConnection: close\r\n\r\n",
            )
            .await
            .map_err(|e| format!("[probe] {e}"))?;
            io.flush().await.map_err(|e| format!("[probe] {e}"))?;
            let mut buf = [0u8; 64];
            let mut n = 0usize;
            while n < buf.len() {
                let k = io
                    .read(&mut buf[n..])
                    .await
                    .map_err(|e| format!("[probe] {e}"))?;
                if k == 0 {
                    break;
                }
                n += k;
                if buf[..n].windows(2).any(|w| w == b"\r\n") {
                    break;
                }
            }
            let line = std::str::from_utf8(&buf[..n])
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("");
            line.strip_prefix("HTTP/1.")
                .and_then(|s| s.split_whitespace().nth(1))
                .and_then(|s| s.parse::<u16>().ok())
                .ok_or_else(|| "неверный HTTP-ответ через VPN".to_string())
        })
        .await;
        let ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ok(Ok(code)) if (200..400).contains(&code) => {
                Ok(json!({"ok": true, "ms": ms, "code": code, "mode": "vless"}))
            }
            Ok(Ok(code)) => {
                Ok(json!({"ok": false, "ms": ms, "code": code, "mode": "vless", "error": format!("ответ HTTP {code}")}))
            }
            Ok(Err(error)) => Ok(json!({"ok": false, "ms": ms, "mode": "vless", "error": error})),
            Err(_) => Ok(json!({"ok": false, "ms": ms, "mode": "vless", "error": "таймаут проверки"})),
        }
    }

    pub async fn request(&self, params: Value) -> Result<Value, String> {
        let raw = params
            .get("link")
            .and_then(Value::as_str)
            .ok_or("VPN: нужен параметр link")?
            .trim();
        let _apply = self.apply_lock.lock().await;
        if self.stopped.load(Ordering::SeqCst) {
            return Err("модуль VPN остановлен".into());
        }
        let old = {
            let mut active = self.active.lock().unwrap();
            if let Some(live) = active.as_ref() {
                if live.raw == raw && !live.task.is_finished() {
                    return Ok(live.state.clone());
                }
            }
            // Even a rejected replacement must retire the old tunnel and all its existing streams.
            active.take()
        };
        if let Some(live) = old {
            live.close().await;
        }
        if raw.is_empty() {
            return Ok(json!({}));
        }
        let config = Arc::new(Config::parse(raw)?);
        let tls = transport::tls_config(&config)?;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "Не открыть локальный порт VPN")?;
        let addr = listener
            .local_addr()
            .map_err(|_| "Не получить локальный порт VPN")?;
        let secret = || -> Result<String, String> {
            let mut bytes = [0; 16];
            getrandom::fill(&mut bytes).map_err(|_| "Не получить случайный пароль VPN")?;
            Ok(hex::encode(bytes))
        };
        let user = secret()?;
        let pass = secret()?;
        let state = json!({"socks":addr.to_string(),"user":user,"pass":pass,"udp":config.xhttp.is_none(),"info":config.info()});
        let mut active = self.active.lock().unwrap();
        if self.stopped.load(Ordering::SeqCst) {
            return Err("модуль VPN остановлен".into());
        }
        let (cancel, receive) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(serve(
            listener,
            config,
            tls,
            user.into_bytes(),
            pass.into_bytes(),
            receive,
        ));
        *active = Some(Live {
            raw: raw.to_string(),
            state: state.clone(),
            task,
            cancel,
        });
        Ok(state)
    }

    pub async fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let live = self.active.lock().unwrap().take();
        if let Some(live) = live {
            live.close().await;
        }
    }
}

async fn serve(
    listener: TcpListener,
    config: Arc<Config>,
    tls: Arc<reality_tls::ClientConfig>,
    user: Vec<u8>,
    pass: Vec<u8>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) {
    let credentials = Arc::new((user, pass));
    let udp_limit = Arc::new(tokio::sync::Semaphore::new(32));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = cancel.changed() => break,
            _ = connections.join_next(), if !connections.is_empty() => {},
            accepted = listener.accept() => {
                let Ok((socket, _)) = accepted else { break };
                if connections.len() >= 64 { drop(socket); continue; }
                connections.spawn(connection(socket, config.clone(), tls.clone(), credentials.clone(), udp_limit.clone()));
            }
        }
    }
    drop(listener);
    connections.shutdown().await;
}

fn log_dial_error(msg: &str) {
    static LAST_DIAL_ERR: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let now = std::time::Instant::now();
    let mut guard = LAST_DIAL_ERR.lock().unwrap();
    if guard.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(5)) {
        return;
    }
    *guard = Some(now);
    drop(guard);
    eprintln!("VPN: {msg}");
}

async fn connection(
    mut socket: TcpStream,
    config: Arc<Config>,
    tls: Arc<reality_tls::ClientConfig>,
    credentials: Arc<(Vec<u8>, Vec<u8>)>,
    udp_limit: Arc<tokio::sync::Semaphore>,
) {
    let Ok(Ok(request)) = tokio::time::timeout(Duration::from_secs(15),
        protocol::socks_handshake(&mut socket, &credentials.0, &credentials.1)).await else { return; };
    let target = match request {
        protocol::Request::Associate(target) => {
            if config.xhttp.is_some() {
                let _ = protocol::socks_reply(&mut socket, 7).await;
                return;
            }
            let _ = udp::associate(socket, target, config, tls, udp_limit).await;
            return;
        }
        protocol::Request::Connect(target) => target,
    };
    let setup = async {
        let upstream = match transport::dial(&config, tls, &target).await {
            Ok(io) => io,
            Err(e) => {
                log_dial_error(&format!("сбой подключения: {e}"));
                let _ = protocol::socks_reply(&mut socket, 5).await;
                return Err(e);
            }
        };
        protocol::socks_reply(&mut socket, 0).await?;
        Ok::<_, std::io::Error>(upstream)
    };
    let mut upstream = match tokio::time::timeout(Duration::from_secs(15), setup).await {
        Ok(Ok(io)) => io,
        Ok(Err(_)) => return,
        Err(_) => {
            log_dial_error("таймаут подключения (15 с, setup)");
            return;
        }
    };
    let _ = copy_bidirectional(&mut socket, &mut upstream).await;
}
