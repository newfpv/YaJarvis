//! Optional in-process VPN/proxy client. No subprocesses, system proxy, TUN or changes to host routing.
//! VLESS (TCP/WebSocket/XHTTP, TLS, REALITY with optional XTLS Vision), Hysteria2, Balancers, and SOCKS5/HTTP/HTTPS CONNECT proxies.
mod balancer;
mod config;
mod chrome;
mod client_hello;
mod firefox;
mod hysteria2;
mod protocol;
mod proxy;
mod reality;
#[cfg(test)]
mod tests;
mod tls_io;
mod transport;
mod udp;
mod vision;
mod websocket;
mod xhttp;

use balancer::BalancerRuntime;
use config::{Config, Upstream};
use hysteria2::Hy2Session;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf, copy_bidirectional},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
};

const NAME_MISMATCH_HINT: &str = "Сертификат сервера выписан на другое имя, чем SNI. Если провайдер обновил ссылки под новый Xray (параметры vcn или pcs), обновите подписку.";

pub struct Vpn {
    apply_lock: tokio::sync::Mutex<()>,
    active: Mutex<Option<Live>>,
    stopped: AtomicBool,
}
enum UpstreamRuntime {
    Single {
        config: Arc<Config>,
        tls: Arc<reality_tls::ClientConfig>,
        hy2: Option<Arc<Hy2Session>>,
    },
    Balancer(Arc<BalancerRuntime>),
}

impl UpstreamRuntime {
    fn from_config(config: Arc<Config>) -> Result<Self, String> {
        match &config.upstream {
            Upstream::Balancer(_) => Ok(Self::Balancer(BalancerRuntime::new(&config)?)),
            Upstream::Hysteria2(_) => Ok(Self::Single {
                tls: transport::tls_config(&config)?,
                hy2: Some(Hy2Session::new(config.clone())?),
                config,
            }),
            _ => Ok(Self::Single {
                tls: transport::tls_config(&config)?,
                hy2: None,
                config,
            }),
        }
    }

    fn supports_udp(&self) -> bool {
        match self {
            Self::Single { config, .. } => config.supports_udp(),
            Self::Balancer(b) => b.supports_udp(),
        }
    }

    async fn dial_tcp(&self, target: &protocol::Target) -> std::io::Result<protocol::BoxIo> {
        match self {
            Self::Single { hy2: Some(hy2), .. } => hy2.connect_tcp(target).await,
            Self::Single { config, tls, hy2: None } => {
                transport::dial(config, tls.clone(), target).await
            }
            Self::Balancer(b) => b.dial_tcp(target).await,
        }
    }

    async fn associate_udp(
        &self,
        mut socket: TcpStream,
        target: protocol::Target,
        limit: Arc<tokio::sync::Semaphore>,
    ) {
        match self {
            Self::Single { hy2: Some(hy2), .. } => {
                let _ = hy2.associate_udp(socket, target, limit).await;
            }
            Self::Single { config, tls, hy2: None } => {
                let _ = udp::associate(socket, target, config.clone(), tls.clone(), limit).await;
            }
            Self::Balancer(b) => {
                if let Some(candidate) = b.best_udp_candidate() {
                    let _ = candidate.associate_udp(socket, target, limit).await;
                } else {
                    let _ = protocol::socks_reply(&mut socket, 7).await;
                }
            }
        }
    }

    fn hint_for_error(&self, err: &str) -> String {
        match self {
            Self::Single { config, .. }
                if err.contains("certificate_name_mismatch")
                    && config.verify_names.is_empty()
                    && config.pinned_sha256.is_empty() =>
            {
                format!(". {NAME_MISMATCH_HINT}")
            }
            _ => String::new(),
        }
    }

    fn decorate_info(&self, info: &mut Value) {
        if let Self::Balancer(b) = self {
            b.decorate_info(info);
        }
    }

    fn close(&self) {
        match self {
            Self::Single { hy2: Some(hy2), .. } => hy2.close(),
            Self::Single { hy2: None, .. } => {}
            Self::Balancer(b) => b.close(),
        }
    }
}

struct Live {
    raw: String,
    state: Value,
    health: Arc<Mutex<DialHealth>>,
    runtime: Arc<UpstreamRuntime>,
    task: JoinHandle<()>,
    cancel: tokio::sync::watch::Sender<bool>,
}
// The listener can be ready before any remote connection succeeds. Track the
// last real TCP tunnel setup without probing unrelated services or exposing
// destination addresses, credentials or subscription links.
#[derive(Default)]
struct DialHealth {
    last: Option<(Instant, &'static str)>,
}
impl DialHealth {
    fn record(&mut self, outcome: &'static str) {
        self.last = Some((Instant::now(), outcome));
    }
    fn view(&self) -> Value {
        match self.last {
            Some((at, outcome)) => json!({"status": outcome, "age_ms": at.elapsed().as_millis() as u64}),
            None => json!({"status": "untested"}),
        }
    }
}
// Record the first returned byte only as a boolean health event. Never store
// or inspect traffic contents, and never equate a listener with a verified tunnel.
struct ObservedTunnel {
    inner: protocol::BoxIo,
    health: Arc<Mutex<DialHealth>>,
    received: bool,
    /// Сколько раз по туннелю что-то прошло.
    moved: Arc<std::sync::atomic::AtomicU64>,
}

/// Столько туннель молчит, прежде чем мы считаем его мёртвым. После обрыва Wi-Fi его никто не закроет,
/// а мест всего 64: заняв их, такие соединения остановили бы весь VPN.
const IDLE_CHECK: Duration = Duration::from_secs(5 * 60);

#[cfg(test)]
#[tokio::test]
async fn silent_tunnel_gives_its_slot_back() {
    let moved = Arc::<std::sync::atomic::AtomicU64>::default();
    let idle = tokio::spawn(until_idle(moved.clone(), Duration::from_millis(100)));
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        moved.fetch_add(1, Ordering::Relaxed);
    }
    assert!(!idle.is_finished(), "данные идут");
    tokio::time::timeout(Duration::from_secs(5), idle).await.expect("молчит").unwrap();
}

async fn until_idle(moved: Arc<std::sync::atomic::AtomicU64>, check: Duration) {
    let mut last = moved.load(Ordering::Relaxed);
    let mut quiet = 0;
    while quiet < 3 {
        tokio::time::sleep(check).await;
        let now = moved.load(Ordering::Relaxed);
        quiet = if now == last { quiet + 1 } else { 0 };
        last = now;
    }
}
impl AsyncRead for ObservedTunnel {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut *self.inner).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            self.moved.fetch_add(1, Ordering::Relaxed);
            if !self.received {
                self.health.lock().unwrap().record("traffic_ok");
                self.received = true;
            }
        }
        result
    }
}
impl AsyncWrite for ObservedTunnel {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        let result = Pin::new(&mut *self.inner).poll_write(cx, data);
        if matches!(result, Poll::Ready(Ok(n)) if n > 0) {
            self.moved.fetch_add(1, Ordering::Relaxed);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.inner).poll_shutdown(cx)
    }
}
impl Live {
    fn snapshot(&self) -> Value {
        let mut state = self.state.clone();
        self.runtime.decorate_info(&mut state["info"]);
        state["info"]["tcp_tunnel_health"] = self.health.lock().unwrap().view();
        state
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        self.runtime.close();
        self.task.abort();
    }
}
impl Live {
    async fn close(mut self) {
        self.cancel.send_replace(true);
        self.runtime.close();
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

    /// Measure latency and HTTP reachability through a VPN node without altering the active tunnel.
    pub async fn probe(params: Value) -> Result<Value, String> {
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
        let mode = config.probe_mode();
        if let Upstream::Balancer(_) = &config.upstream {
            let balancer = BalancerRuntime::new(&config)?;
            let res = balancer.probe(timeout_ms).await;
            balancer.close();
            return res;
        }
        // Новые подписки Xray вместо совпадения с SNI присылают pcs или vcn (#413).
        let name_hint = config.verify_names.is_empty() && config.pinned_sha256.is_empty();
        let runtime = UpstreamRuntime::from_config(config)?;
        let target = protocol::Target {
            address: protocol::Address::Domain(b"www.gstatic.com".to_vec()),
            port: 80,
        };
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut io = runtime.dial_tcp(&target).await.map_err(|e| e.to_string())?;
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
        runtime.close();
        let ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ok(Ok(code)) if (200..400).contains(&code) => {
                Ok(json!({"ok": true, "ms": ms, "code": code, "mode": mode}))
            }
            Ok(Ok(code)) => {
                Ok(json!({"ok": false, "ms": ms, "code": code, "mode": mode, "error": format!("ответ HTTP {code}")}))
            }
            Ok(Err(error)) if name_hint && error.contains("certificate_name_mismatch") => {
                Ok(json!({"ok": false, "ms": ms, "mode": mode, "error": format!("{error}. {NAME_MISMATCH_HINT}")}))
            }
            Ok(Err(error)) => Ok(json!({"ok": false, "ms": ms, "mode": mode, "error": error})),
            Err(_) => Ok(json!({"ok": false, "ms": ms, "mode": mode, "error": "таймаут проверки"})),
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
                    return Ok(live.snapshot());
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
        let runtime = Arc::new(UpstreamRuntime::from_config(config.clone())?);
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
        let state = json!({"socks":addr.to_string(),"user":user,"pass":pass,"udp":runtime.supports_udp(),"info":config.info()});
        let mut active = self.active.lock().unwrap();
        if self.stopped.load(Ordering::SeqCst) {
            runtime.close();
            return Err("модуль VPN остановлен".into());
        }
        let (cancel, receive) = tokio::sync::watch::channel(false);
        let health = Arc::new(Mutex::new(DialHealth::default()));
        let task = tokio::spawn(serve(
            listener,
            runtime.clone(),
            user.into_bytes(),
            pass.into_bytes(),
            receive,
            health.clone(),
        ));
        let live = Live { raw: raw.to_string(), state, health, runtime, task, cancel };
        let snapshot = live.snapshot();
        *active = Some(live);
        Ok(snapshot)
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
    runtime: Arc<UpstreamRuntime>,
    user: Vec<u8>,
    pass: Vec<u8>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
    health: Arc<Mutex<DialHealth>>,
) {
    let warmup = if let UpstreamRuntime::Balancer(b) = &*runtime {
        let b = b.clone();
        Some(tokio::spawn(async move { b.warmup().await }))
    } else {
        None
    };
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
                connections.spawn(connection(socket, runtime.clone(), credentials.clone(), udp_limit.clone(), health.clone()));
            }
        }
    }
    if let Some(w) = warmup {
        w.abort();
    }
    drop(listener);
    connections.shutdown().await;
    runtime.close();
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
    runtime: Arc<UpstreamRuntime>,
    credentials: Arc<(Vec<u8>, Vec<u8>)>,
    udp_limit: Arc<tokio::sync::Semaphore>,
    health: Arc<Mutex<DialHealth>>,
) {
    let Ok(Ok(request)) = tokio::time::timeout(Duration::from_secs(15),
        protocol::socks_handshake(&mut socket, &credentials.0, &credentials.1)).await else { return; };
    let target = match request {
        protocol::Request::Associate(target) => {
            if !runtime.supports_udp() {
                let _ = protocol::socks_reply(&mut socket, 7).await;
                return;
            }
            runtime.associate_udp(socket, target, udp_limit).await;
            return;
        }
        protocol::Request::Connect(target) => target,
    };
    let setup = async {
        let upstream = match runtime.dial_tcp(&target).await {
            Ok(io) => { health.lock().unwrap().record("setup_ok"); io }
            Err(e) => {
                health.lock().unwrap().record("setup_failed");
                // Та же подсказка, что при проверке узла: в журнале видят именно эту строку (#413).
                let hint = runtime.hint_for_error(&e.to_string());
                log_dial_error(&format!("сбой подключения: {e}{hint}"));
                let _ = protocol::socks_reply(&mut socket, 5).await;
                return Err(e);
            }
        };
        protocol::socks_reply(&mut socket, 0).await?;
        Ok::<_, std::io::Error>(upstream)
    };
    let upstream = match tokio::time::timeout(Duration::from_secs(15), setup).await {
        Ok(Ok(io)) => io,
        Ok(Err(_)) => return,
        Err(_) => {
            health.lock().unwrap().record("setup_timeout");
            log_dial_error("таймаут подключения (15 с, setup)");
            let _ = protocol::socks_reply(&mut socket, 1).await;
            return;
        }
    };
    let moved = Arc::<std::sync::atomic::AtomicU64>::default();
    let mut upstream = ObservedTunnel { inner: upstream, health, received: false, moved: moved.clone() };
    tokio::select! {
        _ = copy_bidirectional(&mut socket, &mut upstream) => {}
        () = until_idle(moved, IDLE_CHECK) => {}
    }
}
