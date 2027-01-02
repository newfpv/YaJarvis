//! Встроенный mDNS-ответчик (RFC 6762 / DNS-SD) для локального домена `<имя>.local`
//! (по умолчанию `yajarvis.local`) и опционального HTTP-редиректа с порта 80 на порт панели.
//! Не требует внешних демонов вроде avahi-daemon и дополнительных зависимостей Cargo.

mod network;
mod services;

use crate::settings::Store;
use network::{Network, current_network};
use services::{Services, announce_changes};
pub(crate) use services::Registration;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU16, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::Notify,
    task::JoinHandle,
};

pub const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
pub const DEFAULT_LABEL: &str = "yajarvis";

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const TYPE_ANY: u16 = 255;

const CLASS_IN: u16 = 1;
const CLASS_ANY: u16 = 255;
const CLASS_CACHE_FLUSH: u16 = 0x8001;

const TTL_DEFAULT: u32 = 120;
const TTL_LEGACY: u32 = 10;

const INSTANCE_NAME: &str = "YaJarvis";
const SERVICE_HTTP: &str = "_http._tcp.local";
const SERVICE_ENUM: &str = "_services._dns-sd._udp.local";

/// Проверяет и нормализует пользовательскую метку локального домена (до `.local`).
/// Пустое значение допустимо и означает имя по умолчанию (`yajarvis`).
pub fn sanitize_label(raw: &str) -> Result<String, String> {
    let mut s = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Some(base) = s.strip_suffix(".local") {
        s = base.trim_end_matches('.').to_string();
    }
    if s.is_empty() {
        return Ok(String::new());
    }
    let valid_chars = s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !(1..=32).contains(&s.len()) || !valid_chars || s.starts_with('-') || s.ends_with('-') {
        return Err(
            "Локальный домен: латинские буквы, цифры и дефис (1–32 символа), например yajarvis или kitchen"
                .into(),
        );
    }
    Ok(s)
}

pub struct MdnsResponder {
    store: Store,
    active_label: RwLock<String>,
    panel_port: AtomicU16,
    ap_active: AtomicBool,
    started: AtomicBool,
    notify: Notify,
    services: RwLock<Services>,
    services_changed: Notify,
    network: RwLock<Network>,
}

impl MdnsResponder {
    pub fn new(store: Store) -> Arc<Self> {
        let initial = configured_base_label(&store);
        Arc::new(Self {
            store,
            active_label: RwLock::new(initial),
            panel_port: AtomicU16::new(8080),
            ap_active: AtomicBool::new(false),
            started: AtomicBool::new(false),
            notify: Notify::new(),
            services: Default::default(),
            services_changed: Notify::new(),
            network: Default::default(),
        })
    }

    pub fn configured_base(&self) -> String {
        configured_base_label(&self.store)
    }

    pub fn active_domain(&self) -> String {
        let label = self.active_label.read().unwrap().clone();
        format!("{label}.local")
    }

    pub fn panel_port(&self) -> u16 {
        self.panel_port.load(Ordering::Relaxed)
    }

    pub fn set_ap_active(&self, active: bool) {
        self.ap_active.store(active, Ordering::Release);
        self.notify.notify_one();
    }

    pub fn notify_network_change(&self) {
        self.notify.notify_one();
    }

    pub fn notify_config_change(&self) {
        self.notify.notify_one();
    }

    pub fn start(self: &Arc<Self>, panel_port: u16, plugins: std::sync::Weak<crate::plugins::Host>) {
        self.panel_port.store(panel_port, Ordering::Release);
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = Arc::clone(self);
        tokio::spawn(async move {
            me.run_loop(plugins).await;
        });
    }

    async fn run_loop(self: Arc<Self>, plugins: std::sync::Weak<crate::plugins::Host>) {
        let mut active_ip: Option<Ipv4Addr> = None;
        let mut active_base = self.configured_base();
        let mut claimed_label = active_base.clone();
        let mut sock: Option<Arc<UdpSocket>> = None;
        let mut redirector: Option<JoinHandle<()>> = None;
        let mut redirect_ip: Option<Ipv4Addr> = None;
        let mut model_id = crate::hardware::station_model().id.to_string();
        let version = crate::version().to_string();
        let mut buf = [0u8; 1500];
        let mut last_host_mcast = Instant::now() - Duration::from_secs(10);
        let mut last_svc_mcast = Instant::now() - Duration::from_secs(10);
        let mut last_reannounce = Instant::now();
        // Адрес узнаём у программы `ip`. Пакетов mDNS в сети десятки в секунду, запускать её на каждый нельзя.
        let mut lan_ip: Option<Ipv4Addr> = None;
        let mut lan_checked: Option<Instant> = None;
        let mut bind_failed = false;
        let mut published = Services::default();
        let mut last_update = Instant::now() - Duration::from_secs(1);
        let mut service_update = false;

        loop {
            let ap = self.ap_active.load(Ordering::Acquire);
            let want_base = self.configured_base();
            let mut network_changed = false;
            if ap || lan_checked.is_none_or(|at| at.elapsed() >= if lan_ip.is_some() { Duration::from_secs(15) } else { Duration::from_secs(2) }) {
                let info = if ap {
                    Network::default()
                } else {
                    tokio::task::spawn_blocking(current_network).await.unwrap_or_default()
                };
                lan_checked = (!ap).then(Instant::now);
                lan_ip = info.ip;
                if let Some(status) = self.set_network(info) {
                    network_changed = true;
                    if let Some(host) = plugins.upgrade() {
                        host.publish_net_changed(status);
                    }
                }
            }
            let port = self.panel_port();

            // Управляем лёгким редиректом с <lan_ip>:80 на :<panel_port>.
            let want_redirect_ip = if port != 80 { lan_ip } else { None };
            if want_redirect_ip != redirect_ip {
                if let Some(h) = redirector.take() {
                    h.abort();
                }
                redirect_ip = want_redirect_ip;
                if let Some(ip) = redirect_ip {
                    let me = Arc::clone(&self);
                    redirector = Some(tokio::spawn(async move {
                        run_port80_redirector(ip, port, me).await;
                    }));
                }
            }

            // Пересоздаём mDNS-сокет и переанонсируемся при смене IP, базового имени или режима AP.
            if network_changed || lan_ip != active_ip || want_base != active_base {
                if let (Some(s), Some(old_ip)) = (sock.as_ref(), active_ip) {
                    let old_host = format!("{claimed_label}.local");
                    let goodbye = build_announcement(
                        &old_host,
                        &instance_fqdn(&claimed_label),
                        old_ip,
                        port,
                        0,
                        &model_id,
                        &version,
                    );
                    let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
                    let _ = s.send_to(&goodbye, mcast).await;
                    announce_changes(s, &old_host, old_ip, &published, &Services::default(), false).await;
                }
                published = Services::default();
                service_update = true;
                sock = None;
                active_ip = lan_ip;
                active_base = want_base;

                if let Some(ip) = active_ip {
                    match bind_mdns_socket(ip) {
                        Ok(s) => {
                            let s = Arc::new(s);
                            model_id = crate::hardware::station_model().id.to_string();
                            let picked = probe_and_claim(&s, &active_base, ip).await;
                            claimed_label = picked.clone();
                            *self.active_label.write().unwrap() = claimed_label.clone();
                            let host = format!("{claimed_label}.local");
                            let inst = instance_fqdn(&claimed_label);
                            announce_twice(&s, &host, &inst, ip, port, &model_id, &version).await;
                            last_reannounce = Instant::now();
                            log::info!(
                                "mdns: активен http://{host}:{port} (и http://{host} при свободном 80-м порте, IP {ip})"
                            );
                            sock = Some(s);
                            bind_failed = false;
                        }
                        Err(e) => {
                            if !std::mem::replace(&mut bind_failed, true) {
                                log::warn!("mdns: не удалось открыть сокет UDP 5353 для {ip}: {e}");
                            }
                            active_ip = None; // пробуем снова, а не ждём, пока у колонки сменится адрес
                        }
                    }
                } else {
                    *self.active_label.write().unwrap() = active_base.clone();
                }
            }

            let Some(ref active_sock) = sock else {
                tokio::select! {
                    _ = self.notify.notified() => lan_checked = None,
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                }
                continue;
            };

            let ip = active_ip.unwrap();
            let host_fqdn = format!("{claimed_label}.local");
            let inst_fqdn = instance_fqdn(&claimed_label);

            // Не запускаем ip на операции плагина. Объединяем частые обновления,
            // а периодический анонс не зависит от того, стих ли входящий трафик.
            let refresh = last_reannounce.elapsed() >= Duration::from_secs(60);
            if refresh {
                let pkt = build_announcement(&host_fqdn, &inst_fqdn, ip, port, TTL_DEFAULT, &model_id, &version);
                let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
                let _ = active_sock.send_to(&pkt, mcast).await;
                last_reannounce = Instant::now();
            }
            let delay = Duration::from_millis(250).saturating_sub(last_update.elapsed());
            if refresh || (service_update && delay.is_zero()) {
                let current = self.snapshot();
                announce_changes(active_sock, &host_fqdn, ip, &published, &current, refresh).await;
                published = current;
                service_update = false;
                last_update = Instant::now();
            }

            tokio::select! {
                _ = self.notify.notified() => lan_checked = None,
                _ = self.services_changed.notified(), if !service_update => service_update = true,
                _ = tokio::time::sleep(if service_update { delay } else { Duration::from_secs(4) }) => {}
                res = active_sock.recv_from(&mut buf) => {
                    let Ok((n, peer)) = res else {
                        sock = None;
                        active_ip = None;
                        continue;
                    };
                    let pkt = &buf[..n];
                    // Проверяем живой конфликт по A-ответам от других колонок.
                    if let Some(other_ip) = extract_conflict(pkt, &host_fqdn, ip) {
                        if ip.octets() > other_ip.octets() {
                            log::warn!("mdns: конфликт имени {host_fqdn} с {other_ip}, перехожу на запасное имя");
                            let goodbye = build_announcement(&host_fqdn, &inst_fqdn, ip, port, 0, &model_id, &version);
                            let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
                            let _ = active_sock.send_to(&goodbye, mcast).await;
                            announce_changes(active_sock, &host_fqdn, ip, &published, &Services::default(), false).await;
                            published = Services::default();
                            service_update = true;
                            let next = probe_and_claim_from(active_sock, &active_base, ip, &claimed_label).await;
                            claimed_label = next;
                            *self.active_label.write().unwrap() = claimed_label.clone();
                            let h = format!("{claimed_label}.local");
                            let inst = instance_fqdn(&claimed_label);
                            announce_twice(active_sock, &h, &inst, ip, port, &model_id, &version).await;
                            last_reannounce = Instant::now();
                            log::info!("mdns: новое имя колонки — http://{h}:{port}");
                        } else {
                            let pkt = build_announcement(&host_fqdn, &inst_fqdn, ip, port, TTL_DEFAULT, &model_id, &version);
                            let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
                            let _ = active_sock.send_to(&pkt, mcast).await;
                        }
                        continue;
                    }

                    let Some((query_id, flags, questions)) = parse_questions(pkt) else {
                        continue;
                    };
                    if (flags & 0x8000) != 0 || questions.is_empty() {
                        continue;
                    }
                    let legacy = peer.port() != MDNS_PORT;
                    let Some(reply) = build_response(
                        query_id,
                        legacy,
                        &questions,
                        &host_fqdn,
                        &inst_fqdn,
                        ip,
                        port,
                        &model_id,
                        &version,
                        &published,
                    ) else {
                        continue;
                    };

                    if legacy || reply.want_unicast {
                        let _ = active_sock.send_to(&reply.packet, peer).await;
                    } else {
                        let now = Instant::now();
                        let too_soon = (!reply.has_service && now.duration_since(last_host_mcast) < Duration::from_millis(150))
                            || (reply.has_service && !reply.has_host && now.duration_since(last_svc_mcast) < Duration::from_millis(150));
                        if too_soon {
                            continue;
                        }
                        if reply.has_host {
                            last_host_mcast = now;
                        }
                        if reply.has_service {
                            last_svc_mcast = now;
                        }
                        let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
                        let _ = active_sock.send_to(&reply.packet, mcast).await;
                    }
                }
            }
        }
    }
}

fn configured_base_label(store: &Store) -> String {
    let raw = store.with(|s| s.local_domain.clone());
    match sanitize_label(&raw) {
        Ok(v) if !v.is_empty() => v,
        _ => DEFAULT_LABEL.to_string(),
    }
}

fn instance_fqdn(host_label: &str) -> String {
    if host_label == DEFAULT_LABEL {
        format!("{INSTANCE_NAME}.{SERVICE_HTTP}")
    } else {
        format!("{INSTANCE_NAME}-{host_label}.{SERVICE_HTTP}")
    }
}

fn candidate_labels(base: &str, ip: Ipv4Addr) -> Vec<String> {
    let mut out = Vec::with_capacity(10);
    out.push(base.to_string());
    for n in 2..=9u8 {
        out.push(format!("{base}-{n}"));
    }
    out.push(format!("{base}-{}", ip.octets()[3]));
    out
}

async fn probe_and_claim(sock: &UdpSocket, base: &str, ip: Ipv4Addr) -> String {
    for cand in candidate_labels(base, ip) {
        if probe_candidate(sock, &cand, ip).await {
            return cand;
        }
    }
    format!("{base}-{}", ip.octets()[3])
}

async fn probe_and_claim_from(sock: &UdpSocket, base: &str, ip: Ipv4Addr, skip: &str) -> String {
    let mut found_skip = false;
    for cand in candidate_labels(base, ip) {
        if cand == skip {
            found_skip = true;
            continue;
        }
        if !found_skip {
            continue;
        }
        if probe_candidate(sock, &cand, ip).await {
            return cand;
        }
    }
    format!("{base}-{}", ip.octets()[3])
}

async fn probe_candidate(sock: &UdpSocket, label: &str, our_ip: Ipv4Addr) -> bool {
    let fqdn = format!("{label}.local");
    let probe = build_probe_packet(&fqdn, our_ip);
    let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
    let mut buf = [0u8; 1500];

    for _ in 0..3 {
        let _ = sock.send_to(&probe, mcast).await;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(200);
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, sock.recv_from(&mut buf)).await {
                Ok(Ok((n, _))) => {
                    if let Some(other_ip) = extract_conflict(&buf[..n], &fqdn, our_ip) {
                        let _ = other_ip;
                        return false;
                    }
                }
                _ => break,
            }
        }
    }
    true
}

async fn announce_twice(
    sock: &UdpSocket,
    host_fqdn: &str,
    inst_fqdn: &str,
    ip: Ipv4Addr,
    port: u16,
    model_id: &str,
    version: &str,
) {
    let pkt = build_announcement(host_fqdn, inst_fqdn, ip, port, TTL_DEFAULT, model_id, version);
    let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
    let _ = sock.send_to(&pkt, mcast).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let _ = sock.send_to(&pkt, mcast).await;
}

pub(crate) fn current_lan_ipv4() -> Option<Ipv4Addr> {
    #[cfg(target_os = "linux")]
    {
        current_network().ip
    }
    #[cfg(not(target_os = "linux"))]
    {
        let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        probe.connect("192.0.2.1:80").ok()?;
        match probe.local_addr().ok()?.ip() {
            std::net::IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() => Some(ip),
            _ => None,
        }
    }
}

fn bind_mdns_socket(iface_ip: Ipv4Addr) -> io::Result<UdpSocket> {
    #[cfg(unix)]
    {
        use std::os::unix::io::FromRawFd;
        #[cfg(not(target_vendor = "apple"))]
        let socket_type = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
        #[cfg(target_vendor = "apple")]
        let socket_type = libc::SOCK_DGRAM;
        let fd = unsafe { libc::socket(libc::AF_INET, socket_type, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let std_sock = unsafe { std::net::UdpSocket::from_raw_fd(fd) };
        #[cfg(target_vendor = "apple")]
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let yes: libc::c_int = 1;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_REUSEADDR,
                (&yes as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_REUSEPORT,
                (&yes as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            let mcast_if = libc::in_addr {
                s_addr: u32::from_ne_bytes(iface_ip.octets()),
            };
            let _ = libc::setsockopt(
                fd,
                libc::IPPROTO_IP,
                libc::IP_MULTICAST_IF,
                (&mcast_if as *const libc::in_addr).cast(),
                std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
            );
        }
        let addr = libc::sockaddr_in {
            #[cfg(target_vendor = "apple")]
            sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
            sin_family: libc::AF_INET as _,
            sin_port: MDNS_PORT.to_be(),
            sin_addr: libc::in_addr { s_addr: 0 },
            sin_zero: [0; 8],
        };
        let rc = unsafe {
            libc::bind(
                fd,
                (&addr as *const libc::sockaddr_in).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        std_sock.set_multicast_ttl_v4(255)?;
        std_sock.set_multicast_loop_v4(false)?;
        std_sock.join_multicast_v4(&MDNS_ADDR, &iface_ip)?;
        std_sock.set_nonblocking(true)?;
        UdpSocket::from_std(std_sock)
    }
    #[cfg(not(unix))]
    {
        let std_sock = std::net::UdpSocket::bind(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MDNS_PORT)))?;
        std_sock.set_multicast_ttl_v4(255)?;
        std_sock.set_multicast_loop_v4(false)?;
        std_sock.join_multicast_v4(&MDNS_ADDR, &iface_ip)?;
        std_sock.set_nonblocking(true)?;
        UdpSocket::from_std(std_sock)
    }
}

async fn run_port80_redirector(ip: Ipv4Addr, panel_port: u16, mdns: Arc<MdnsResponder>) {
    let addr = SocketAddr::V4(SocketAddrV4::new(ip, 80));
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            log::debug!("mdns: порт 80 на {ip} недоступен для короткого URL ({e}); используйте :{panel_port}");
            return;
        }
    };
    log::info!("mdns: HTTP-редирект {ip}:80 -> :{panel_port} активен");
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            break;
        };
        let mdns = Arc::clone(&mdns);
        tokio::spawn(async move {
            handle_port80_conn(stream, peer, panel_port, &mdns).await;
        });
    }
}

async fn handle_port80_conn(mut stream: TcpStream, peer: SocketAddr, panel_port: u16, mdns: &MdnsResponder) {
    if mdns.store.with(|s| s.lan_only) && !crate::web::local_ip(peer.ip()) {
        let _ = stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            .await;
        return;
    }
    let mut buf = [0u8; 4096];
    let n = match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await {
        Ok(Ok(n)) if n > 0 => n,
        _ => return,
    };
    let domain = mdns.active_domain();
    let scheme = if mdns.store.with(|s| s.https_only) { "https" } else { "http" };
    let resp = build_redirect_response_with_scheme(&buf[..n], &domain, panel_port, scheme);
    let _ = stream.write_all(resp.as_bytes()).await;
}

pub fn build_redirect_response(req_bytes: &[u8], fallback_host: &str, panel_port: u16) -> String {
    build_redirect_response_with_scheme(req_bytes, fallback_host, panel_port, "http")
}

pub fn build_redirect_response_with_scheme(
    req_bytes: &[u8],
    fallback_host: &str,
    panel_port: u16,
    scheme: &str,
) -> String {
    let text = String::from_utf8_lossy(req_bytes);
    let mut lines = text.lines();
    let req_line = lines.next().unwrap_or("");
    let raw_target = req_line.split_whitespace().nth(1).unwrap_or("/");
    let path = if raw_target.starts_with('/')
        && !raw_target.starts_with("//")
        && raw_target.len() <= 2048
        && !raw_target.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        raw_target
    } else {
        "/"
    };

    let mut host = fallback_host;
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("host")
        {
            let h_raw = v.trim();
            let h_no_port = h_raw.split(':').next().unwrap_or("").trim();
            if !h_no_port.is_empty()
                && h_no_port.len() <= 253
                && !h_no_port.starts_with(['.', '-'])
                && h_no_port
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            {
                host = h_no_port;
            }
            break;
        }
    }

    format!(
        "HTTP/1.1 302 Found\r\nLocation: {scheme}://{host}:{panel_port}{path}\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    )
}

// ============================================================================
// Pure-Rust DNS / mDNS / DNS-SD пакетный кодек (RFC 1035, 6762, 6763)
// ============================================================================

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DnsQuestion {
    pub qname: String,
    pub qtype: u16,
    pub qclass: u16,
    pub unicast_requested: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BuiltResponse {
    pub packet: Vec<u8>,
    pub want_unicast: bool,
    pub has_host: bool,
    pub has_service: bool,
}

pub fn encode_name(buf: &mut Vec<u8>, fqdn: &str) {
    for label in fqdn.trim_end_matches('.').split('.') {
        if label.is_empty() {
            continue;
        }
        let b = label.as_bytes();
        let len = b.len().min(63);
        buf.push(len as u8);
        buf.extend_from_slice(&b[..len]);
    }
    buf.push(0);
}

pub fn decode_name(pkt: &[u8], start: usize) -> Option<(String, usize)> {
    let mut pos = start;
    let mut jumped = false;
    let mut next_off = start;
    let mut hops = 0u8;
    let mut out = String::new();

    loop {
        let len = *pkt.get(pos)?;
        if len == 0 {
            if !jumped {
                next_off = pos + 1;
            }
            break;
        }
        if (len & 0xC0) == 0xC0 {
            let b2 = *pkt.get(pos + 1)?;
            let ptr = (usize::from(len & 0x3F) << 8) | usize::from(b2);
            if ptr >= pkt.len() || hops >= 16 {
                return None;
            }
            if !jumped {
                next_off = pos + 2;
                jumped = true;
            }
            pos = ptr;
            hops += 1;
            continue;
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        pos += 1;
        let end = pos.checked_add(usize::from(len))?;
        let slice = pkt.get(pos..end)?;
        if out.len() + slice.len() + 1 > 255 {
            return None;
        }
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&String::from_utf8_lossy(slice));
        pos = end;
        if !jumped {
            next_off = pos;
        }
    }
    Some((out.to_ascii_lowercase(), next_off))
}

pub fn parse_questions(pkt: &[u8]) -> Option<(u16, u16, Vec<DnsQuestion>)> {
    if pkt.len() < 12 {
        return None;
    }
    let id = u16::from_be_bytes([pkt[0], pkt[1]]);
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    if qdcount > 64 {
        return None;
    }
    let mut off = 12usize;
    let mut questions = Vec::with_capacity(qdcount);
    for _ in 0..qdcount {
        let (qname, after) = decode_name(pkt, off)?;
        let qtype = u16::from_be_bytes([*pkt.get(after)?, *pkt.get(after + 1)?]);
        let raw_qclass = u16::from_be_bytes([*pkt.get(after + 2)?, *pkt.get(after + 3)?]);
        off = after + 4;
        questions.push(DnsQuestion {
            qname,
            qtype,
            qclass: raw_qclass & 0x7FFF,
            unicast_requested: (raw_qclass & 0x8000) != 0,
        });
    }
    Some((id, flags, questions))
}

pub fn parse_a_answers(pkt: &[u8]) -> Vec<(String, Ipv4Addr)> {
    if pkt.len() < 12 || (pkt[2] & 0x80) == 0 {
        return Vec::new();
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let nscount = u16::from_be_bytes([pkt[8], pkt[9]]) as usize;
    let arcount = u16::from_be_bytes([pkt[10], pkt[11]]) as usize;
    if qdcount > 64 || ancount.saturating_add(nscount).saturating_add(arcount) > 64 {
        return Vec::new();
    }
    let mut off = 12usize;
    for _ in 0..qdcount {
        let Some((_, next)) = decode_name(pkt, off) else {
            return Vec::new();
        };
        if next + 4 > pkt.len() {
            return Vec::new();
        }
        off = next + 4;
    }
    let mut out = Vec::new();
    for _ in 0..(ancount + nscount + arcount) {
        let Some((name, next)) = decode_name(pkt, off) else {
            break;
        };
        if next + 10 > pkt.len() {
            break;
        }
        let rtype = u16::from_be_bytes([pkt[next], pkt[next + 1]]);
        let rclass = u16::from_be_bytes([pkt[next + 2], pkt[next + 3]]) & 0x7FFF;
        let rdlen = u16::from_be_bytes([pkt[next + 8], pkt[next + 9]]) as usize;
        let rdata_start = next + 10;
        let Some(rdata) = pkt.get(rdata_start..rdata_start + rdlen) else {
            break;
        };
        if rtype == TYPE_A && rclass == CLASS_IN && rdlen == 4 {
            out.push((name, Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3])));
        }
        off = rdata_start + rdlen;
    }
    out
}

pub fn extract_conflict(pkt: &[u8], host_fqdn: &str, our_ip: Ipv4Addr) -> Option<Ipv4Addr> {
    parse_a_answers(pkt)
        .into_iter()
        .find_map(|(name, ip)| (name == host_fqdn && ip != our_ip).then_some(ip))
}

fn push_rr_a(buf: &mut Vec<u8>, fqdn: &str, rclass: u16, ttl: u32, ip: Ipv4Addr) {
    encode_name(buf, fqdn);
    buf.extend_from_slice(&TYPE_A.to_be_bytes());
    buf.extend_from_slice(&rclass.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    buf.extend_from_slice(&4u16.to_be_bytes());
    buf.extend_from_slice(&ip.octets());
}

fn push_rr_ptr(buf: &mut Vec<u8>, owner: &str, rclass: u16, ttl: u32, target: &str) {
    encode_name(buf, owner);
    buf.extend_from_slice(&TYPE_PTR.to_be_bytes());
    buf.extend_from_slice(&rclass.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    let rdlen_pos = buf.len();
    buf.extend_from_slice(&0u16.to_be_bytes());
    let start = buf.len();
    encode_name(buf, target);
    let rdlen = (buf.len() - start) as u16;
    buf[rdlen_pos..rdlen_pos + 2].copy_from_slice(&rdlen.to_be_bytes());
}

fn push_rr_srv(buf: &mut Vec<u8>, owner: &str, rclass: u16, ttl: u32, port: u16, target: &str) {
    encode_name(buf, owner);
    buf.extend_from_slice(&TYPE_SRV.to_be_bytes());
    buf.extend_from_slice(&rclass.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    let rdlen_pos = buf.len();
    buf.extend_from_slice(&0u16.to_be_bytes());
    let start = buf.len();
    buf.extend_from_slice(&0u16.to_be_bytes()); // priority
    buf.extend_from_slice(&0u16.to_be_bytes()); // weight
    buf.extend_from_slice(&port.to_be_bytes());
    encode_name(buf, target);
    let rdlen = (buf.len() - start) as u16;
    buf[rdlen_pos..rdlen_pos + 2].copy_from_slice(&rdlen.to_be_bytes());
}

fn push_rr_txt(buf: &mut Vec<u8>, owner: &str, rclass: u16, ttl: u32, model_id: &str, version: &str) {
    encode_name(buf, owner);
    buf.extend_from_slice(&TYPE_TXT.to_be_bytes());
    buf.extend_from_slice(&rclass.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    let rdlen_pos = buf.len();
    buf.extend_from_slice(&0u16.to_be_bytes());
    let start = buf.len();
    for entry in [
        "path=/".to_string(),
        format!("model={model_id}"),
        format!("version={version}"),
    ] {
        let b = entry.as_bytes();
        let len = b.len().min(255);
        buf.push(len as u8);
        buf.extend_from_slice(&b[..len]);
    }
    let rdlen = (buf.len() - start) as u16;
    buf[rdlen_pos..rdlen_pos + 2].copy_from_slice(&rdlen.to_be_bytes());
}

pub fn build_probe_packet(candidate_fqdn: &str, our_ip: Ipv4Addr) -> Vec<u8> {
    let mut buf = Vec::with_capacity(96);
    buf.extend_from_slice(&[0; 12]);
    buf[4..6].copy_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    buf[8..10].copy_from_slice(&1u16.to_be_bytes()); // NSCOUNT = 1
    encode_name(&mut buf, candidate_fqdn);
    buf.extend_from_slice(&TYPE_ANY.to_be_bytes());
    buf.extend_from_slice(&(CLASS_IN | 0x8000).to_be_bytes()); // QU probe
    push_rr_a(&mut buf, candidate_fqdn, CLASS_IN, TTL_DEFAULT, our_ip);
    buf
}

pub fn build_announcement(
    host_fqdn: &str,
    inst_fqdn: &str,
    ip: Ipv4Addr,
    port: u16,
    ttl: u32,
    model_id: &str,
    version: &str,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(256);
    buf.extend_from_slice(&0u16.to_be_bytes()); // id = 0
    buf.extend_from_slice(&0x8400u16.to_be_bytes()); // QR=1, AA=1
    buf.extend_from_slice(&0u16.to_be_bytes()); // QDCOUNT
    buf.extend_from_slice(&5u16.to_be_bytes()); // ANCOUNT = 5
    buf.extend_from_slice(&[0; 4]); // NSCOUNT, ARCOUNT
    push_rr_a(&mut buf, host_fqdn, CLASS_CACHE_FLUSH, ttl, ip);
    push_rr_ptr(&mut buf, SERVICE_ENUM, CLASS_IN, ttl, SERVICE_HTTP);
    push_rr_ptr(&mut buf, SERVICE_HTTP, CLASS_IN, ttl, inst_fqdn);
    push_rr_srv(&mut buf, inst_fqdn, CLASS_CACHE_FLUSH, ttl, port, host_fqdn);
    push_rr_txt(&mut buf, inst_fqdn, CLASS_CACHE_FLUSH, ttl, model_id, version);
    buf
}

// UDP-пакет для MTU 1500 без заголовков IPv4 и UDP.
const MAX_MDNS_PACKET: usize = 1472;

struct Packet(Vec<u8>);

impl Packet {
    fn new(id: u16) -> Self {
        let mut buf = vec![0; 12];
        buf[..2].copy_from_slice(&id.to_be_bytes());
        buf[2] = 0x84;
        Self(buf)
    }

    // Считаем только целые записи, которые действительно попали в пакет.
    fn append(&mut self, offset: usize, write: impl FnOnce(&mut Vec<u8>)) {
        let start = self.0.len();
        write(&mut self.0);
        if self.0.len() > MAX_MDNS_PACKET {
            self.0.truncate(start);
            self.0[2] |= 0x02; // TC
        } else {
            let count = u16::from_be_bytes([self.0[offset], self.0[offset + 1]]);
            self.0[offset..offset + 2].copy_from_slice(&(count + 1).to_be_bytes());
        }
    }
    fn question(&mut self, q: &DnsQuestion) {
        self.append(4, |b| {
            encode_name(b, &q.qname);
            b.extend_from_slice(&q.qtype.to_be_bytes());
            b.extend_from_slice(&q.qclass.to_be_bytes());
        });
    }
    fn answer(&mut self, write: impl FnOnce(&mut Vec<u8>)) {
        self.append(6, write);
    }
    fn additional(&mut self, write: impl FnOnce(&mut Vec<u8>)) {
        self.append(10, write);
    }
    fn finish(self) -> Vec<u8> {
        self.0
    }
}

#[derive(Default, Clone, Copy)]
struct Requested {
    ptr: bool,
    srv: bool,
    txt: bool,
}

impl Requested {
    fn record(&mut self, q: &DnsQuestion, kind: &str, name: &str) -> bool {
        if q.qname == kind && matches!(q.qtype, TYPE_PTR | TYPE_ANY) {
            self.ptr = true;
            return true;
        }
        if !q.qname.eq_ignore_ascii_case(name) {
            return false;
        }
        let srv = matches!(q.qtype, TYPE_SRV | TYPE_ANY);
        let txt = matches!(q.qtype, TYPE_TXT | TYPE_ANY);
        self.srv |= srv;
        self.txt |= txt;
        srv || txt
    }
}

#[allow(clippy::too_many_arguments)]
fn build_response(
    query_id: u16,
    legacy_unicast: bool,
    questions: &[DnsQuestion],
    host_fqdn: &str,
    inst_fqdn: &str,
    ip: Ipv4Addr,
    port: u16,
    model_id: &str,
    version: &str,
    services: &[Arc<services::Service>],
) -> Option<BuiltResponse> {
    let host_l = host_fqdn.to_ascii_lowercase();
    let mut add_a = false;
    let mut enumerate = false;
    let mut http = Requested::default();
    let mut requested = vec![Requested::default(); services.len()];
    let mut want_unicast = legacy_unicast;
    let mut has_service = false;
    let mut packet = Packet::new(if legacy_unicast { query_id } else { 0 });
    for q in questions {
        if q.qclass != CLASS_IN && q.qclass != CLASS_ANY {
            continue;
        }
        let host = q.qname == host_l && matches!(q.qtype, TYPE_A | TYPE_ANY);
        add_a |= host;
        let list = q.qname == SERVICE_ENUM && matches!(q.qtype, TYPE_PTR | TYPE_ANY);
        enumerate |= list;
        let mut service = list || http.record(q, SERVICE_HTTP, inst_fqdn);
        for (r, svc) in requested.iter_mut().zip(services) {
            service |= r.record(q, &svc.kind, &svc.name);
        }
        has_service |= service;
        if host || service {
            want_unicast |= q.unicast_requested;
            if legacy_unicast {
                packet.question(q);
            }
        }
    }
    if !add_a && !has_service {
        return None;
    }
    let ttl = if legacy_unicast { TTL_LEGACY } else { TTL_DEFAULT };
    let class = if legacy_unicast {
        CLASS_IN
    } else {
        CLASS_CACHE_FLUSH
    };
    if add_a {
        packet.answer(|b| push_rr_a(b, &host_l, class, ttl, ip));
    }
    if enumerate {
        let mut kinds = std::collections::BTreeSet::new();
        for kind in std::iter::once(SERVICE_HTTP).chain(services.iter().map(|s| s.kind.as_str())) {
            if kinds.insert(kind) {
                packet.answer(|b| push_rr_ptr(b, SERVICE_ENUM, CLASS_IN, ttl, kind));
            }
        }
    }
    if http.ptr {
        packet.answer(|b| push_rr_ptr(b, SERVICE_HTTP, CLASS_IN, ttl, inst_fqdn));
    }
    if http.srv {
        packet.answer(|b| push_rr_srv(b, inst_fqdn, class, ttl, port, &host_l));
    }
    if http.txt {
        packet.answer(|b| push_rr_txt(b, inst_fqdn, class, ttl, model_id, version));
    }
    // Сначала отвечаем на все PTR. Большая TXT-запись первого сервиса
    // не должна вытеснять из ответа имена остальных.
    for (r, s) in requested.iter().zip(services) {
        if r.ptr {
            packet.answer(|b| push_rr_ptr(b, &s.kind, CLASS_IN, ttl, &s.name));
        }
    }
    for (r, s) in requested.iter().zip(services) {
        if r.srv {
            packet.answer(|b| push_rr_srv(b, &s.name, class, ttl, s.port, &host_l));
        }
        if r.txt {
            packet.answer(|b| s.write_txt(b, class, ttl));
        }
    }
    if http.ptr && !http.srv {
        packet.additional(|b| push_rr_srv(b, inst_fqdn, class, ttl, port, &host_l));
    }
    if http.ptr && !http.txt {
        packet.additional(|b| push_rr_txt(b, inst_fqdn, class, ttl, model_id, version));
    }
    if !add_a && (http.ptr || http.srv || requested.iter().any(|r| r.ptr || r.srv)) {
        packet.additional(|b| push_rr_a(b, &host_l, class, ttl, ip));
    }
    for (r, s) in requested.iter().zip(services) {
        if r.ptr && !r.srv {
            packet.additional(|b| push_rr_srv(b, &s.name, class, ttl, s.port, &host_l));
        }
    }
    for (r, s) in requested.iter().zip(services) {
        if r.ptr && !r.txt {
            packet.additional(|b| s.write_txt(b, class, ttl));
        }
    }
    Some(BuiltResponse {
        packet: packet.finish(),
        want_unicast,
        has_host: add_a,
        has_service,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_query(id: u16, items: &[(&str, u16, u16)]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&id.to_be_bytes());
        buf.extend_from_slice(&0x0000u16.to_be_bytes());
        buf.extend_from_slice(&(items.len() as u16).to_be_bytes());
        buf.extend_from_slice(&[0; 6]);
        for &(name, qtype, qclass) in items {
            encode_name(&mut buf, name);
            buf.extend_from_slice(&qtype.to_be_bytes());
            buf.extend_from_slice(&qclass.to_be_bytes());
        }
        buf
    }

    #[test]
    fn sanitize_label_normalizes_and_rejects_invalid() {
        assert_eq!(sanitize_label("").unwrap(), "");
        assert_eq!(sanitize_label("  Jarvis.Local. ").unwrap(), "jarvis");
        assert_eq!(sanitize_label("kitchen-2.local").unwrap(), "kitchen-2");
        assert_eq!(sanitize_label("Zal1").unwrap(), "zal1");

        assert!(sanitize_label("-bad").is_err());
        assert!(sanitize_label("bad-").is_err());
        assert!(sanitize_label("bad_name").is_err());
        assert!(sanitize_label("bad.sub").is_err());
        assert!(sanitize_label("колонка").is_err());
        assert!(sanitize_label(&"a".repeat(33)).is_err());
    }

    #[test]
    fn decode_name_handles_compression_and_guards_loops() {
        // 12-byte dummy header + "jarvis.local" at 12 + compressed "sub" -> ptr 12
        let mut pkt = vec![0u8; 12];
        encode_name(&mut pkt, "jarvis.local");
        let off_sub = pkt.len();
        pkt.push(3);
        pkt.extend_from_slice(b"sub");
        pkt.extend_from_slice(&[0xC0, 12]);
        let (n1, next1) = decode_name(&pkt, 12).unwrap();
        assert_eq!(n1, "jarvis.local");
        assert_eq!(next1, off_sub);
        let (n2, next2) = decode_name(&pkt, off_sub).unwrap();
        assert_eq!(n2, "sub.jarvis.local");
        assert_eq!(next2, pkt.len());

        // Self-referencing compression loop must fail cleanly without panicking.
        let mut loop_pkt = vec![0u8; 12];
        loop_pkt.extend_from_slice(&[0xC0, 12]);
        assert!(decode_name(&loop_pkt, 12).is_none());
    }

    #[test]
    fn responds_to_mdns_a_qu_legacy_and_dnssd_queries() {
        let ip = Ipv4Addr::new(192, 168, 2, 72);
        let q_pkt = build_query(0x1234, &[("JARVIS.LOCAL", TYPE_A, CLASS_IN | 0x8000)]);
        let (qid, flags, qs) = parse_questions(&q_pkt).unwrap();
        assert_eq!(qid, 0x1234);
        assert_eq!(flags, 0);
        assert!(qs[0].unicast_requested);

        let resp = build_response(
            qid,
            false,
            &qs,
            "jarvis.local",
            "yajarvis._http._tcp.local",
            ip,
            8080,
            "lite",
            "0.10.36",
            &[],
        )
        .unwrap();
        assert!(resp.want_unicast);
        assert!(resp.has_host);
        assert!(!resp.has_service);
        assert_eq!(parse_a_answers(&resp.packet), vec![("jarvis.local".into(), ip)]);
        // Standard mDNS reply sets id = 0 and ANCOUNT = 1.
        assert_eq!(&resp.packet[0..2], &[0, 0]);
        assert_eq!(u16::from_be_bytes([resp.packet[6], resp.packet[7]]), 1);

        // Legacy unicast preserves query_id and QDCOUNT=1, uses TTL=10 without cache-flush bit.
        let legacy = build_response(
            0xABCD,
            true,
            &qs,
            "jarvis.local",
            "yajarvis._http._tcp.local",
            ip,
            8080,
            "lite",
            "0.10.36",
            &[],
        )
        .unwrap();
        assert_eq!(&legacy.packet[0..2], &0xABCDu16.to_be_bytes());
        assert_eq!(u16::from_be_bytes([legacy.packet[4], legacy.packet[5]]), 1);
        assert_eq!(parse_a_answers(&legacy.packet), vec![("jarvis.local".into(), ip)]);

        // DNS-SD PTR query returns PTR + additional SRV/TXT/A including host A.
        let ptr_pkt = build_query(0, &[(SERVICE_HTTP, TYPE_PTR, CLASS_IN)]);
        let (_, _, ptr_qs) = parse_questions(&ptr_pkt).unwrap();
        let ptr_resp = build_response(
            0,
            false,
            &ptr_qs,
            "jarvis.local",
            "yajarvis._http._tcp.local",
            ip,
            8080,
            "midi",
            "0.10.36",
            &[],
        )
        .unwrap();
        assert!(ptr_resp.has_service);
        assert_eq!(parse_a_answers(&ptr_resp.packet), vec![("jarvis.local".into(), ip)]);
        assert!(ptr_resp.packet.windows(b"model=midi".len()).any(|w| w == b"model=midi"));

        // Foreign host query is ignored.
        let foreign_pkt = build_query(0, &[("other.local", TYPE_A, CLASS_IN)]);
        let (_, _, f_qs) = parse_questions(&foreign_pkt).unwrap();
        assert!(
            build_response(0, false, &f_qs, "jarvis.local", "yajarvis._http._tcp.local", ip, 8080, "lite", "0.10.36", &[])
                .is_none()
        );
    }

    #[test]
    fn detects_conflict_from_another_speaker() {
        let ann = build_announcement(
            "jarvis.local",
            "yajarvis._http._tcp.local",
            Ipv4Addr::new(192, 168, 2, 50),
            8080,
            TTL_DEFAULT,
            "mini2",
            "0.10.36",
        );
        assert_eq!(
            extract_conflict(&ann, "jarvis.local", Ipv4Addr::new(192, 168, 2, 72)),
            Some(Ipv4Addr::new(192, 168, 2, 50))
        );
        assert_eq!(
            extract_conflict(&ann, "jarvis.local", Ipv4Addr::new(192, 168, 2, 50)),
            None
        );
    }

    #[test]
    fn port80_redirect_sanitizes_host_and_path() {
        let ok = build_redirect_response(
            b"GET /speaker?tab=1 HTTP/1.1\r\nHost: jarvis.local\r\n\r\n",
            "jarvis.local",
            8080,
        );
        assert!(ok.starts_with("HTTP/1.1 302 Found\r\nLocation: http://jarvis.local:8080/speaker?tab=1\r\n"));

        let strip_port = build_redirect_response(
            b"GET / HTTP/1.1\r\nHost: kitchen.local:80\r\n\r\n",
            "jarvis.local",
            8088,
        );
        assert!(strip_port.contains("Location: http://kitchen.local:8088/\r\n"));

        // Open-redirect (`//evil`) and hostile `Host` fall back safely.
        let bad = build_redirect_response(
            b"GET //evil.example HTTP/1.1\r\nHost: evil@host\r\n\r\n",
            "jarvis.local",
            8080,
        );
        assert!(bad.contains("Location: http://jarvis.local:8080/\r\n"));
    }

    #[tokio::test]
    async fn port80_tcp_connection_redirects_to_panel_port() {
        let dir = std::env::temp_dir().join(format!("jarvis-mdns-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let mdns = MdnsResponder::new(store);
        assert_eq!(mdns.active_domain(), "yajarvis.local");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn({
            let mdns = Arc::clone(&mdns);
            async move {
                let (stream, peer) = listener.accept().await.unwrap();
                handle_port80_conn(stream, peer, 8080, &mdns).await;
            }
        });
        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"GET /speaker HTTP/1.1\r\nHost: yajarvis.local\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 302 Found\r\n"));
        assert!(reply.contains("Location: http://yajarvis.local:8080/speaker\r\n"));
        let _ = srv.await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
