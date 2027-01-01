//! Встроенный mDNS-ответчик (RFC 6762 / DNS-SD) для локального домена `<имя>.local`
//! (по умолчанию `yajarvis.local`) и опционального HTTP-редиректа с порта 80 на порт панели.
//! Не требует внешних демонов вроде avahi-daemon и дополнительных зависимостей Cargo.

use crate::settings::Store;
use serde_json::{Value, json};
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    collections::BTreeMap,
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

/// Заявка плагина на публикацию DNS-SD сервиса в общем responder'е ядра.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvertiseRequest {
    pub service: String,
    pub instance: String,
    pub port: u16,
    pub txt: BTreeMap<String, String>,
    pub host: Option<String>,
}

#[derive(Clone, Debug)]
pub struct AdvertisedService {
    pub owner: String,
    pub req: AdvertiseRequest,
}

pub fn validate_service(service: &str) -> Result<(), String> {
    let rest = service.strip_prefix('_').ok_or("service: ожидается _имя._tcp или _имя._udp")?;
    let (label, proto) = rest.rsplit_once("._").ok_or("service: ожидается _имя._tcp или _имя._udp")?;
    if !matches!(proto, "tcp" | "udp") {
        return Err("service: протокол должен быть ._tcp или ._udp".into());
    }
    if !(1..=32).contains(&label.len())
        || !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || label.starts_with('-')
        || label.ends_with('-')
    {
        return Err("service: имя сервиса — латиница в нижнем регистре, цифры и дефис (1–32)".into());
    }
    Ok(())
}

pub fn validate_instance(instance: &str) -> Result<(), String> {
    let s = instance.trim();
    if s.is_empty() || s.len() > 63 || s.contains('.') || !s.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err("instance: 1–63 печатных ASCII-символа без точки".into());
    }
    Ok(())
}

pub fn validate_host_label(host: &str) -> Result<String, String> {
    let mut s = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Some(base) = s.strip_suffix(".local") {
        s = base.to_string();
    }
    if !(1..=32).contains(&s.len())
        || !s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || s.starts_with('-')
        || s.ends_with('-')
    {
        return Err("host: одна метка DNS (латиница, цифры, дефис, 1–32), например yajarvis".into());
    }
    Ok(s)
}

impl AdvertiseRequest {
    pub fn parse(params: &Value) -> Result<Self, String> {
        if !params.is_object() {
            return Err("Нужны параметры mdns.advertise".into());
        }
        let service = params
            .get("service")
            .and_then(Value::as_str)
            .ok_or("Нужно поле service")?
            .trim()
            .to_string();
        validate_service(&service)?;
        let instance = params
            .get("instance")
            .and_then(Value::as_str)
            .ok_or("Нужно поле instance")?
            .trim()
            .to_string();
        validate_instance(&instance)?;
        let port_u64 = params
            .get("port")
            .and_then(Value::as_u64)
            .ok_or("port: число 1..65535")?;
        let port = u16::try_from(port_u64).ok().filter(|p| *p != 0).ok_or("port: число 1..65535")?;
        let host = match params.get("host") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(validate_host_label(s)?),
            Some(_) => return Err("host: ожидается строка".into()),
        };
        let mut txt = BTreeMap::new();
        let mut total = 0usize;
        if let Some(v) = params.get("txt") {
            if !v.is_null() {
                let obj = v.as_object().ok_or("txt: ожидается объект ключ-значение")?;
                if obj.len() > 32 {
                    return Err("txt: не больше 32 ключей".into());
                }
                for (key, value) in obj {
                    if key.is_empty() || key.len() > 64 || key.bytes().any(|b| b == b'=' || b < 0x20 || b == 0x7f) {
                        return Err("txt: ключ 1–64 символа без '=' и управляющих символов".into());
                    }
                    let text = match value {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => if *b { "1".into() } else { "0".into() },
                        _ => return Err("txt: значения — строка, число или bool".into()),
                    };
                    if text.len() > 255 || text.bytes().any(|b| b == 0) {
                        return Err("txt: значение до 255 байт без NUL".into());
                    }
                    if key.len() + 1 + text.len() > 255 {
                        return Err("txt: строка key=value до 255 байт".into());
                    }
                    total += key.len() + text.len() + 2;
                    txt.insert(key.clone(), text);
                }
            }
        }
        if total > 1200 {
            return Err("txt: слишком большой (максимум 1200 байт)".into());
        }
        Ok(Self { service, instance, port, txt, host })
    }
}

fn push_rr_txt_entries(buf: &mut Vec<u8>, owner: &str, rclass: u16, ttl: u32, entries: &[String]) {
    encode_name(buf, owner);
    buf.extend_from_slice(&TYPE_TXT.to_be_bytes());
    buf.extend_from_slice(&rclass.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    let rdlen_pos = buf.len();
    buf.extend_from_slice(&0u16.to_be_bytes());
    let start = buf.len();
    for entry in entries {
        let b = entry.as_bytes();
        debug_assert!(b.len() <= 255, "TXT character-string exceeds 255 bytes");
        let len = b.len().min(255);
        buf.push(len as u8);
        buf.extend_from_slice(&b[..len]);
    }
    if entries.is_empty() {
        buf.push(0);
    }
    let rdlen = (buf.len() - start) as u16;
    buf[rdlen_pos..rdlen_pos + 2].copy_from_slice(&rdlen.to_be_bytes());
}

/// Максимальный UDP-payload без фрагментации для Ethernet MTU 1500 (20 IP + 8 UDP).
const MAX_MDNS_PACKET: usize = 1472;

/// Добавить RR, только если DNS-пакет остаётся в пределах `limit`; иначе откатить
/// байты, выставить `truncated` (в заголовок попадёт TC) и не увеличивать счётчик.
fn write_rr_limited(
    buf: &mut Vec<u8>,
    limit: usize,
    count: &mut u16,
    truncated: &mut bool,
    write: impl FnOnce(&mut Vec<u8>),
) {
    let start = buf.len();
    write(buf);
    if buf.len() > limit {
        buf.truncate(start);
        *truncated = true;
    } else {
        *count = count.saturating_add(1);
    }
}

pub fn build_service_announcement(
    service: &AdvertiseRequest,
    host_fqdn: &str,
    ip: Ipv4Addr,
    ttl: u32,
) -> Vec<u8> {
    let svc_fqdn = format!("{}.local", service.service);
    let inst_fqdn = format!("{}.{svc_fqdn}", service.instance);
    let mut buf = Vec::with_capacity(256);
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&0x8400u16.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes()); // QDCOUNT
    buf.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT (patch after build)
    buf.extend_from_slice(&[0; 4]);
    let mut ancount = 0u16;
    let mut truncated = false;
    write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
        push_rr_a(b, host_fqdn, CLASS_CACHE_FLUSH, ttl, ip);
    });
    write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
        push_rr_ptr(b, &svc_fqdn, CLASS_IN, ttl, &inst_fqdn);
    });
    write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
        push_rr_srv(b, &inst_fqdn, CLASS_CACHE_FLUSH, ttl, service.port, host_fqdn);
    });
    let mut entries: Vec<String> = service.txt.iter().map(|(k, v)| format!("{k}={v}")).collect();
    if entries.is_empty() {
        entries.push(String::new());
    }
    write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
        push_rr_txt_entries(b, &inst_fqdn, CLASS_CACHE_FLUSH, ttl, &entries);
    });
    let flags = 0x8400u16 | if truncated { 0x0200 } else { 0 };
    buf[2..4].copy_from_slice(&flags.to_be_bytes());
    buf[6..8].copy_from_slice(&ancount.to_be_bytes());
    buf
}

pub struct MdnsResponder {
    store: Store,
    active_label: RwLock<String>,
    panel_port: AtomicU16,
    ap_active: AtomicBool,
    started: AtomicBool,
    notify: Notify,
    services: RwLock<Vec<AdvertisedService>>,
    network_listener: RwLock<Option<Arc<dyn Fn(Value) + Send + Sync>>>,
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
            services: RwLock::new(Vec::new()),
            network_listener: RwLock::new(None),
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

    pub fn set_network_listener(&self, f: impl Fn(Value) + Send + Sync + 'static) {
        *self.network_listener.write().unwrap() = Some(Arc::new(f));
    }

    fn services_snapshot(&self) -> Vec<AdvertisedService> {
        self.services.read().unwrap().clone()
    }

    /// Опубликовать DNS-SD сервис в общем mDNS-ответчике (без второго сокета на 5353).
    pub fn advertise(&self, owner: &str, req: AdvertiseRequest) -> Result<Value, String> {
        // DNS-имена не различают регистр: коллизию и повторную публикацию сверяем без учёта регистра.
        let same = |s: &AdvertisedService, req: &AdvertiseRequest| {
            s.req.service.eq_ignore_ascii_case(&req.service) && s.req.instance.eq_ignore_ascii_case(&req.instance)
        };
        let mut services = self.services.write().unwrap();
        if let Some(existing) = services.iter().find(|s| same(s, &req)) {
            if existing.owner != owner {
                return Err("сервис с таким instance уже опубликован другим плагином".into());
            }
            let mine = services.iter().filter(|s| s.owner == owner).count();
            if mine > 16 {
                return Err("не больше 16 mDNS-сервисов на плагин".into());
            }
            services.retain(|s| !same(s, &req));
        } else {
            let mine = services.iter().filter(|s| s.owner == owner).count();
            if mine >= 16 {
                return Err("не больше 16 mDNS-сервисов на плагин".into());
            }
            if services.len() >= 32 {
                return Err("слишком много mDNS-сервисов".into());
            }
        }
        let service = req.service.clone();
        let instance = req.instance.clone();
        let port = req.port;
        services.push(AdvertisedService { owner: owner.to_owned(), req });
        drop(services);
        self.notify.notify_one();
        // TXT может содержать секреты (pk и т.п.) — в журнал попадают только имя сервиса и порт.
        log::info!("mdns: плагин {owner} опубликовал {service} «{instance}» на порту {port}");
        Ok(json!({"ok": true, "service": service, "instance": instance, "port": port}))
    }

    /// Снять сервис; повторов и чужих записей не трогаем.
    pub fn withdraw(&self, owner: &str, service: &str, instance: &str) -> Result<Value, String> {
        validate_service(service)?;
        validate_instance(instance)?;
        let same = |s: &AdvertisedService| {
            s.req.service.eq_ignore_ascii_case(service) && s.req.instance.eq_ignore_ascii_case(instance)
        };
        let mut services = self.services.write().unwrap();
        if let Some(existing) = services.iter().find(|s| same(s))
            && existing.owner != owner
        {
            return Err("сервис с таким instance опубликован другим плагином".into());
        }
        let before = services.len();
        services.retain(|s| !(s.owner == owner && same(s)));
        let withdrawn = services.len() != before;
        drop(services);
        if withdrawn {
            self.notify.notify_one();
            log::info!("mdns: плагин {owner} снял {service} «{instance}»");
        }
        Ok(json!({"ok": true, "withdrawn": withdrawn}))
    }

    /// Убрать все сервисы плагина (остановка/выгрузка/ошибка процесса).
    pub fn clear_owner(&self, owner: &str) -> usize {
        let mut services = self.services.write().unwrap();
        let before = services.len();
        services.retain(|s| s.owner != owner);
        let removed = before - services.len();
        drop(services);
        if removed > 0 {
            self.notify.notify_one();
        }
        removed
    }

    pub fn advertised(&self) -> Vec<Value> {
        self.services
            .read()
            .unwrap()
            .iter()
            .map(|s| {
                json!({
                    "service": s.req.service,
                    "instance": s.req.instance,
                    "port": s.req.port,
                    "host": s.req.host,
                    "txt_keys": s.req.txt.keys().collect::<Vec<_>>(),
                    "owner": s.owner,
                })
            })
            .collect()
    }

    pub fn start(self: &Arc<Self>, panel_port: u16) {
        self.panel_port.store(panel_port, Ordering::Release);
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = Arc::clone(self);
        tokio::spawn(async move {
            me.run_loop().await;
        });
    }

    async fn run_loop(self: Arc<Self>) {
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
        let mut last_services: Vec<AdvertisedService> = Vec::new();
        let mut last_net: Option<Value> = None;
        let mut net_info = null_net_info();

        loop {
            let ap = self.ap_active.load(Ordering::Acquire);
            let want_base = self.configured_base();
            if ap {
                (lan_ip, lan_checked, net_info) = (None, None, null_net_info());
            } else if lan_checked.is_none_or(|at| at.elapsed() >= if lan_ip.is_some() { Duration::from_secs(15) } else { Duration::from_secs(2) }) {
                (lan_ip, net_info) = tokio::task::spawn_blocking(current_lan_network)
                    .await
                    .unwrap_or_else(|_| (None, null_net_info()));
                lan_checked = Some(Instant::now());
            }
            let port = self.panel_port();
            if last_net.as_ref() != Some(&net_info) {
                last_net = Some(net_info.clone());
                let cb = self.network_listener.read().unwrap().clone();
                if let Some(cb) = cb {
                    cb(net_info.clone());
                }
            }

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
            if lan_ip != active_ip || want_base != active_base {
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
                    for old in &last_services {
                        let label = old.req.host.as_deref().unwrap_or(&claimed_label);
                        let host = format!("{label}.local");
                        let pkt = build_service_announcement(&old.req, &host, old_ip, 0);
                        let _ = s.send_to(&pkt, mcast).await;
                    }
                }
                last_services.clear();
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
            let services_now = self.services_snapshot();
            let changed = services_now.len() != last_services.len()
                || services_now.iter().zip(last_services.iter()).any(|(a, b)| {
                    a.owner != b.owner
                        || a.req.service != b.req.service
                        || a.req.instance != b.req.instance
                        || a.req.port != b.req.port
                        || a.req.host != b.req.host
                        || a.req.txt != b.req.txt
                });
            if changed {
                let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
                for old in &last_services {
                    if !services_now.iter().any(|s| {
                        s.owner == old.owner
                            && s.req.service == old.req.service
                            && s.req.instance == old.req.instance
                            && s.req.port == old.req.port
                            && s.req.host == old.req.host
                            && s.req.txt == old.req.txt
                    }) {
                        let label = old.req.host.as_deref().unwrap_or(&claimed_label);
                        let host = format!("{label}.local");
                        let pkt = build_service_announcement(&old.req, &host, ip, 0);
                        let _ = active_sock.send_to(&pkt, mcast).await;
                    }
                }
                for now in &services_now {
                    if !last_services.iter().any(|old| {
                        old.owner == now.owner
                            && old.req.service == now.req.service
                            && old.req.instance == now.req.instance
                            && old.req.port == now.req.port
                            && old.req.host == now.req.host
                            && old.req.txt == now.req.txt
                    }) {
                        let label = now.req.host.as_deref().unwrap_or(&claimed_label);
                        let host = format!("{label}.local");
                        let pkt = build_service_announcement(&now.req, &host, ip, TTL_DEFAULT);
                        let _ = active_sock.send_to(&pkt, mcast).await;
                    }
                }
                last_services = services_now.clone();
            }

            tokio::select! {
                _ = self.notify.notified() => lan_checked = None,
                _ = tokio::time::sleep(Duration::from_secs(4)) => {
                    if last_reannounce.elapsed() >= Duration::from_secs(60) {
                        let pkt = build_announcement(&host_fqdn, &inst_fqdn, ip, port, TTL_DEFAULT, &model_id, &version);
                        let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
                        let _ = active_sock.send_to(&pkt, mcast).await;
                        let services_now = self.services_snapshot();
                        for svc in &services_now {
                            let label = svc.req.host.as_deref().unwrap_or(&claimed_label);
                            let host = format!("{label}.local");
                            let pkt = build_service_announcement(&svc.req, &host, ip, TTL_DEFAULT);
                            let _ = active_sock.send_to(&pkt, mcast).await;
                        }
                        last_services = services_now;
                        last_reannounce = Instant::now();
                    }
                }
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
                    let services_now = self.services_snapshot();
                    let Some(reply) = build_response_with_services(
                        query_id,
                        legacy,
                        &questions,
                        &host_fqdn,
                        &inst_fqdn,
                        ip,
                        port,
                        &model_id,
                        &version,
                        &services_now,
                        &claimed_label,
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
        if let Some(s) = crate::wifi::has_ipv4_on_wlan0()
            && let Ok(ip) = s.parse::<Ipv4Addr>()
        {
            return Some(ip);
        }
        if let Ok(out) = std::process::Command::new("ip")
            .args(["-4", "-o", "addr", "show"])
            .output()
            && out.status.success()
            && let Some(s) = crate::wifi::parse_wlan0_ipv4(&String::from_utf8_lossy(&out.stdout))
            && let Ok(ip) = s.parse::<Ipv4Addr>()
        {
            return Some(ip);
        }
        None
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

/// Разобрать `ip -4 -o addr show dev wlan0`: IPv4 и подсеть в виде `a.b.c.d/prefix`.
pub fn parse_net_info(output: &str, iface: &str) -> Option<Value> {
    for line in output.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        for pair in tokens.windows(2) {
            if pair[0] != "inet" {
                continue;
            }
            let Some((ip_str, prefix_str)) = pair[1].split_once('/') else { continue };
            let Ok(ip) = ip_str.parse::<std::net::Ipv4Addr>() else { continue };
            if crate::wifi::parse_usable_sta_ipv4(ip_str).is_none() {
                continue;
            }
            let Ok(prefix) = prefix_str.parse::<u8>() else { continue };
            if prefix > 32 {
                continue;
            }
            let mask = if prefix == 0 { 0u32 } else { u32::MAX << (32 - prefix as u32) };
            let net = std::net::Ipv4Addr::from(u32::from(ip) & mask);
            return Some(json!({
                "iface": iface,
                "ipv4": ip.to_string(),
                "subnet": format!("{net}/{prefix}"),
            }));
        }
    }
    None
}

pub fn normalize_net_info(v: &Value) -> Value {
    let iface = v.get("iface").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("wlan0");
    let iface = if iface.len() <= 32 && iface.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
        iface
    } else {
        "wlan0"
    };
    let ipv4 = v.get("ipv4").and_then(Value::as_str).filter(|s| s.parse::<std::net::Ipv4Addr>().is_ok());
    let subnet = v.get("subnet").and_then(Value::as_str).filter(|s| {
        let Some((ip, prefix)) = s.split_once('/') else { return false };
        ip.parse::<std::net::Ipv4Addr>().is_ok() && prefix.parse::<u8>().is_ok_and(|p| p <= 32)
    });
    json!({
        "iface": iface,
        "ipv4": ipv4.map(Value::from).unwrap_or(Value::Null),
        "subnet": subnet.map(Value::from).unwrap_or(Value::Null),
    })
}

fn null_net_info() -> Value {
    json!({"iface": "wlan0", "ipv4": Value::Null, "subnet": Value::Null})
}

fn net_info_for_ip_from_output(output: &str, ip: Ipv4Addr) -> Option<Value> {
    parse_net_info(output, "wlan0").filter(|info| info["ipv4"].as_str() == Some(ip.to_string().as_str()))
}

fn network_info_for_ip(ip: Ipv4Addr) -> Value {
    #[cfg(target_os = "linux")]
    {
        let bin = if std::path::Path::new("/sbin/ip").exists() { "/sbin/ip" } else { "ip" };
        if let Ok(out) = std::process::Command::new(bin)
            .args(["-4", "-o", "addr", "show", "dev", "wlan0"])
            .output()
            && out.status.success()
            && let Some(info) = net_info_for_ip_from_output(&String::from_utf8_lossy(&out.stdout), ip)
        {
            return info;
        }
    }
    json!({"iface": "wlan0", "ipv4": ip.to_string(), "subnet": Value::Null})
}

/// Один blocking-проход (вызывать из `spawn_blocking`): IP и подсеть wlan0.
fn current_lan_network() -> (Option<Ipv4Addr>, Value) {
    #[cfg(target_os = "linux")]
    {
        let bin = if std::path::Path::new("/sbin/ip").exists() { "/sbin/ip" } else { "ip" };
        if let Ok(out) = std::process::Command::new(bin)
            .args(["-4", "-o", "addr", "show", "dev", "wlan0"])
            .output()
            && out.status.success()
            && let Some(info) = parse_net_info(&String::from_utf8_lossy(&out.stdout), "wlan0")
            && let Some(ip) = info["ipv4"].as_str().and_then(|s| s.parse::<Ipv4Addr>().ok())
        {
            return (Some(ip), info);
        }
    }
    match current_lan_ipv4() {
        Some(ip) => (Some(ip), network_info_for_ip(ip)),
        None => (None, null_net_info()),
    }
}

/// Текущее состояние сети для `net.status` (без секретов: SSID не возвращается).
pub fn current_network_status() -> Value {
    let (ip, info) = current_lan_network();
    if ip.is_some() { info } else { normalize_net_info(&json!({})) }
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

#[allow(clippy::too_many_arguments)]
pub fn build_response(
    query_id: u16,
    legacy_unicast: bool,
    questions: &[DnsQuestion],
    host_fqdn: &str,
    inst_fqdn: &str,
    ip: Ipv4Addr,
    port: u16,
    model_id: &str,
    version: &str,
) -> Option<BuiltResponse> {
    let host_l = host_fqdn.to_ascii_lowercase();
    let inst_l = inst_fqdn.to_ascii_lowercase();
    let mut add_a = false;
    let mut add_enum_ptr = false;
    let mut add_http_ptr = false;
    let mut add_srv = false;
    let mut add_txt = false;
    let mut want_unicast = legacy_unicast;
    let mut matched_questions: Vec<&DnsQuestion> = Vec::new();
    let mut has_host = false;
    let mut has_service = false;

    for q in questions {
        if q.qclass != CLASS_IN && q.qclass != CLASS_ANY {
            continue;
        }
        let mut matched = false;
        if q.qname == host_l && matches!(q.qtype, TYPE_A | TYPE_ANY) {
            add_a = true;
            has_host = true;
            matched = true;
        } else if q.qname == SERVICE_ENUM && matches!(q.qtype, TYPE_PTR | TYPE_ANY) {
            add_enum_ptr = true;
            has_service = true;
            matched = true;
        } else if q.qname == SERVICE_HTTP && matches!(q.qtype, TYPE_PTR | TYPE_ANY) {
            add_http_ptr = true;
            has_service = true;
            matched = true;
        } else if q.qname == inst_l {
            if matches!(q.qtype, TYPE_SRV | TYPE_ANY) {
                add_srv = true;
                has_service = true;
                matched = true;
            }
            if matches!(q.qtype, TYPE_TXT | TYPE_ANY) {
                add_txt = true;
                has_service = true;
                matched = true;
            }
        }
        if matched {
            want_unicast |= q.unicast_requested;
            if legacy_unicast {
                matched_questions.push(q);
            }
        }
    }

    if !(add_a || add_enum_ptr || add_http_ptr || add_srv || add_txt) {
        return None;
    }

    let ttl = if legacy_unicast { TTL_LEGACY } else { TTL_DEFAULT };
    let flush_class = if legacy_unicast { CLASS_IN } else { CLASS_CACHE_FLUSH };
    let extra_srv = add_http_ptr && !add_srv;
    let extra_txt = add_http_ptr && !add_txt;
    let extra_a = (add_http_ptr || add_srv || extra_srv) && !add_a;

    let ancount = u16::from(add_a)
        + u16::from(add_enum_ptr)
        + u16::from(add_http_ptr)
        + u16::from(add_srv)
        + u16::from(add_txt);
    let arcount = u16::from(extra_srv) + u16::from(extra_txt) + u16::from(extra_a);

    let mut buf = Vec::with_capacity(256);
    let hdr_id = if legacy_unicast { query_id } else { 0 };
    let qdcount = if legacy_unicast {
        matched_questions.len() as u16
    } else {
        0
    };
    buf.extend_from_slice(&hdr_id.to_be_bytes());
    buf.extend_from_slice(&0x8400u16.to_be_bytes()); // QR=1, AA=1
    buf.extend_from_slice(&qdcount.to_be_bytes());
    buf.extend_from_slice(&ancount.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&arcount.to_be_bytes());

    if legacy_unicast {
        for q in matched_questions {
            encode_name(&mut buf, &q.qname);
            buf.extend_from_slice(&q.qtype.to_be_bytes());
            buf.extend_from_slice(&q.qclass.to_be_bytes());
        }
    }

    if add_a {
        push_rr_a(&mut buf, &host_l, flush_class, ttl, ip);
    }
    if add_enum_ptr {
        push_rr_ptr(&mut buf, SERVICE_ENUM, CLASS_IN, ttl, SERVICE_HTTP);
    }
    if add_http_ptr {
        push_rr_ptr(&mut buf, SERVICE_HTTP, CLASS_IN, ttl, inst_fqdn);
    }
    if add_srv {
        push_rr_srv(&mut buf, inst_fqdn, flush_class, ttl, port, &host_l);
    }
    if add_txt {
        push_rr_txt(&mut buf, inst_fqdn, flush_class, ttl, model_id, version);
    }

    if extra_srv {
        push_rr_srv(&mut buf, inst_fqdn, flush_class, ttl, port, &host_l);
    }
    if extra_txt {
        push_rr_txt(&mut buf, inst_fqdn, flush_class, ttl, model_id, version);
    }
    if extra_a {
        push_rr_a(&mut buf, &host_l, flush_class, ttl, ip);
    }

    Some(BuiltResponse {
        packet: buf,
        want_unicast,
        has_host,
        has_service,
    })
}


/// Ответ на запрос с учётом сервисов, опубликованных плагинами. Без сервисов
/// поведение и байты совпадают с `build_response`.
#[allow(clippy::too_many_arguments)]
pub fn build_response_with_services(
    query_id: u16,
    legacy_unicast: bool,
    questions: &[DnsQuestion],
    host_fqdn: &str,
    inst_fqdn: &str,
    ip: Ipv4Addr,
    port: u16,
    model_id: &str,
    version: &str,
    services: &[AdvertisedService],
    default_host_label: &str,
) -> Option<BuiltResponse> {
    if services.is_empty() {
        return build_response(query_id, legacy_unicast, questions, host_fqdn, inst_fqdn, ip, port, model_id, version);
    }
    let host_l = host_fqdn.to_ascii_lowercase();
    let inst_l = inst_fqdn.to_ascii_lowercase();
    let mut add_a = false;
    let mut add_enum_ptr = false;
    let mut add_http_ptr = false;
    let mut add_srv = false;
    let mut add_txt = false;
    let mut want_unicast = legacy_unicast;
    let mut matched_questions: Vec<&DnsQuestion> = Vec::new();
    let mut has_host = false;
    let mut has_service = false;

    struct SvcMatch<'a> {
        svc: &'a AdvertisedService,
        svc_fqdn: String,
        inst_fqdn: String,
        host_fqdn: String,
        ptr: bool,
        srv: bool,
        txt: bool,
        a: bool,
    }
    let mut svc_matches: Vec<SvcMatch<'_>> = services
        .iter()
        .map(|svc| {
            let service_fqdn = format!("{}.local", svc.req.service.to_ascii_lowercase());
            let instance_fqdn = format!("{}.{service_fqdn}", svc.req.instance.to_ascii_lowercase());
            let label = svc.req.host.as_deref().unwrap_or(default_host_label).to_ascii_lowercase();
            let host = format!("{label}.local");
            SvcMatch { svc, svc_fqdn: service_fqdn, inst_fqdn: instance_fqdn, host_fqdn: host, ptr: false, srv: false, txt: false, a: false }
        })
        .collect();

    for q in questions {
        if q.qclass != CLASS_IN && q.qclass != CLASS_ANY {
            continue;
        }
        let mut matched = false;
        if q.qname == host_l && matches!(q.qtype, TYPE_A | TYPE_ANY) {
            add_a = true;
            has_host = true;
            matched = true;
        } else if q.qname == SERVICE_ENUM && matches!(q.qtype, TYPE_PTR | TYPE_ANY) {
            add_enum_ptr = true;
            has_service = true;
            matched = true;
        } else if q.qname == SERVICE_HTTP && matches!(q.qtype, TYPE_PTR | TYPE_ANY) {
            add_http_ptr = true;
            has_service = true;
            matched = true;
        } else if q.qname == inst_l {
            if matches!(q.qtype, TYPE_SRV | TYPE_ANY) {
                add_srv = true;
                has_service = true;
                matched = true;
            }
            if matches!(q.qtype, TYPE_TXT | TYPE_ANY) {
                add_txt = true;
                has_service = true;
                matched = true;
            }
        }
        for m in svc_matches.iter_mut() {
            let mut hit = false;
            if q.qname == m.svc_fqdn && matches!(q.qtype, TYPE_PTR | TYPE_ANY) {
                m.ptr = true;
                hit = true;
            } else if q.qname == m.inst_fqdn {
                if matches!(q.qtype, TYPE_SRV | TYPE_ANY) {
                    m.srv = true;
                    hit = true;
                }
                if matches!(q.qtype, TYPE_TXT | TYPE_ANY) {
                    m.txt = true;
                    hit = true;
                }
            } else if q.qname == m.host_fqdn && matches!(q.qtype, TYPE_A | TYPE_ANY) {
                m.a = true;
                hit = true;
            }
            if hit {
                matched = true;
                has_service = true;
                if q.qname == m.host_fqdn {
                    has_host = true;
                }
            }
        }
        if matched {
            want_unicast |= q.unicast_requested;
            if legacy_unicast {
                matched_questions.push(q);
            }
        }
    }
    for m in svc_matches.iter_mut() {
        if (m.ptr || m.srv || m.txt || m.a) && (m.ptr || m.srv || m.txt) {
            // Дополнительные записи для DNS-SD: SRV/TXT к PTR, A к SRV/TXT.
            m.srv = m.srv || m.ptr;
            m.txt = m.txt || m.ptr;
            m.a = true;
        }
    }
    let any_svc = svc_matches.iter().any(|m| m.ptr || m.srv || m.txt || m.a);
    if !(add_a || add_enum_ptr || add_http_ptr || add_srv || add_txt || any_svc) {
        return None;
    }
    let ttl = if legacy_unicast { TTL_LEGACY } else { TTL_DEFAULT };
    let flush_class = if legacy_unicast { CLASS_IN } else { CLASS_CACHE_FLUSH };
    let extra_srv = add_http_ptr && !add_srv;
    let extra_txt = add_http_ptr && !add_txt;
    let extra_a = (add_http_ptr || add_srv || extra_srv) && !add_a;
    let enum_extra: Vec<String> = {
        let mut out = Vec::new();
        for m in &svc_matches {
            if !out.contains(&m.svc_fqdn) {
                out.push(m.svc_fqdn.clone());
            }
        }
        out
    };
    let mut a_hosts: Vec<String> = Vec::new();
    if extra_a && !add_a {
        a_hosts.push(host_l.clone());
    }
    for m in &svc_matches {
        if m.a && !(add_a && m.host_fqdn == host_l) && !a_hosts.contains(&m.host_fqdn) {
            a_hosts.push(m.host_fqdn.clone());
        }
    }
    let hdr_id = if legacy_unicast { query_id } else { 0 };
    let mut buf = Vec::with_capacity(512);
    buf.extend_from_slice(&hdr_id.to_be_bytes());
    buf.extend_from_slice(&0x8400u16.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes()); // QDCOUNT
    buf.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    buf.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    buf.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    let mut qdcount = 0u16;
    let mut ancount = 0u16;
    let mut arcount = 0u16;
    let mut truncated = false;
    if legacy_unicast {
        for q in matched_questions {
            let mut question = Vec::with_capacity(66);
            encode_name(&mut question, &q.qname);
            question.extend_from_slice(&q.qtype.to_be_bytes());
            question.extend_from_slice(&q.qclass.to_be_bytes());
            if buf.len() + question.len() > MAX_MDNS_PACKET {
                truncated = true;
                break;
            }
            buf.extend_from_slice(&question);
            qdcount = qdcount.saturating_add(1);
        }
    }
    if add_a {
        write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
            push_rr_a(b, &host_l, flush_class, ttl, ip);
        });
    }
    if add_enum_ptr {
        write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
            push_rr_ptr(b, SERVICE_ENUM, CLASS_IN, ttl, SERVICE_HTTP);
        });
        for svc in &enum_extra {
            write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
                push_rr_ptr(b, SERVICE_ENUM, CLASS_IN, ttl, svc);
            });
        }
    }
    if add_http_ptr {
        write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
            push_rr_ptr(b, SERVICE_HTTP, CLASS_IN, ttl, inst_fqdn);
        });
    }
    if add_srv {
        write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
            push_rr_srv(b, inst_fqdn, flush_class, ttl, port, &host_l);
        });
    }
    if add_txt {
        write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
            push_rr_txt(b, inst_fqdn, flush_class, ttl, model_id, version);
        });
    }
    for m in &svc_matches {
        if m.ptr {
            write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
                push_rr_ptr(b, &m.svc_fqdn, CLASS_IN, ttl, &m.inst_fqdn);
            });
        }
        if m.srv {
            write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
                push_rr_srv(b, &m.inst_fqdn, flush_class, ttl, m.svc.req.port, &m.host_fqdn);
            });
        }
        if m.txt {
            let entries: Vec<String> = m.svc.req.txt.iter().map(|(k, v)| format!("{k}={v}")).collect();
            write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut ancount, &mut truncated, |b| {
                push_rr_txt_entries(b, &m.inst_fqdn, flush_class, ttl, &entries);
            });
        }
    }
    if extra_srv {
        write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut arcount, &mut truncated, |b| {
            push_rr_srv(b, inst_fqdn, flush_class, ttl, port, &host_l);
        });
    }
    if extra_txt {
        write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut arcount, &mut truncated, |b| {
            push_rr_txt(b, inst_fqdn, flush_class, ttl, model_id, version);
        });
    }
    for host in a_hosts {
        write_rr_limited(&mut buf, MAX_MDNS_PACKET, &mut arcount, &mut truncated, |b| {
            push_rr_a(b, &host, flush_class, ttl, ip);
        });
    }
    let flags = 0x8400u16 | if truncated { 0x0200 } else { 0 };
    buf[2..4].copy_from_slice(&flags.to_be_bytes());
    buf[4..6].copy_from_slice(&qdcount.to_be_bytes());
    buf[6..8].copy_from_slice(&ancount.to_be_bytes());
    buf[8..10].copy_from_slice(&0u16.to_be_bytes());
    buf[10..12].copy_from_slice(&arcount.to_be_bytes());
    Some(BuiltResponse { packet: buf, want_unicast, has_host, has_service })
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
        )
        .unwrap();
        assert!(ptr_resp.has_service);
        assert_eq!(parse_a_answers(&ptr_resp.packet), vec![("jarvis.local".into(), ip)]);
        assert!(ptr_resp.packet.windows(b"model=midi".len()).any(|w| w == b"model=midi"));

        // Foreign host query is ignored.
        let foreign_pkt = build_query(0, &[("other.local", TYPE_A, CLASS_IN)]);
        let (_, _, f_qs) = parse_questions(&foreign_pkt).unwrap();
        assert!(
            build_response(0, false, &f_qs, "jarvis.local", "yajarvis._http._tcp.local", ip, 8080, "lite", "0.10.36")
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

    #[test]
    fn advertise_request_validates_fields_and_keeps_txt_private() {
        let req = AdvertiseRequest::parse(&json!({
            "service": "_airplay._tcp",
            "instance": "Living Room",
            "port": 7000,
            "host": "kitchen.local",
            "txt": {"pk": "secret-key", "cn": 0, "sv": true, "model": "AirPlay"}
        }))
        .unwrap();
        assert_eq!(req.service, "_airplay._tcp");
        assert_eq!(req.instance, "Living Room");
        assert_eq!(req.port, 7000);
        assert_eq!(req.host.as_deref(), Some("kitchen"));
        assert_eq!(req.txt["cn"], "0");
        assert_eq!(req.txt["sv"], "1");
        assert_eq!(req.txt["pk"], "secret-key");

        for bad in [
            json!({"service": "_bad", "instance": "Y", "port": 7000}),
            json!({"service": "_airplay._sctp", "instance": "Y", "port": 7000}),
            json!({"service": "_AirPlay._tcp", "instance": "Y", "port": 7000}),
            json!({"service": "_airplay._tcp", "instance": "", "port": 7000}),
            json!({"service": "_airplay._tcp", "instance": "Y.room", "port": 7000}),
            json!({"service": "_airplay._tcp", "instance": "x".repeat(64), "port": 7000}),
            json!({"service": "_raop._tcp", "instance": "Y", "port": 0}),
            json!({"service": "_raop._tcp", "instance": "Y", "port": 70000}),
            json!({"service": "_raop._tcp", "instance": "Y", "port": 7000, "host": "-bad"}),
            json!({"service": "_raop._tcp", "instance": "Y", "port": 7000, "txt": []}),
            json!({"service": "_raop._tcp", "instance": "Y", "port": 7000, "txt": {"bad=key": "x"}}),
            json!({"service": "_raop._tcp", "instance": "Y", "port": 7000, "txt": {"pk": "x".repeat(256)}}),
            json!({"service": "_raop._tcp", "instance": "Y", "port": 7000, "txt": {"k": null}}),
        ] {
            assert!(AdvertiseRequest::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn responder_advertise_withdraw_ownership_and_packets() {
        let dir = std::env::temp_dir().join(format!("jarvis-mdns-svc-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let mdns = MdnsResponder::new(store);
        let req = AdvertiseRequest::parse(&json!({
            "service": "_airplay._tcp",
            "instance": "YaJarvis AirPlay",
            "port": 7000,
            "txt": {"pk": "secret-pk-value", "deviceid": "AA:BB"}
        }))
        .unwrap();
        assert_eq!(mdns.advertise("airplay", req.clone()).unwrap()["ok"], true);
        // Чужой плагин не может занять/снять тот же instance.
        assert!(mdns.advertise("other", req.clone()).is_err());
        assert!(mdns.withdraw("other", "_airplay._tcp", "YaJarvis AirPlay").is_err());
        // Тот же владелец может обновить запись.
        let updated = AdvertiseRequest::parse(&json!({
            "service": "_airplay._tcp", "instance": "YaJarvis AirPlay", "port": 7100, "txt": {"pk": "new-secret"}
        }))
        .unwrap();
        assert!(mdns.advertise("airplay", updated).is_ok());
        let list = mdns.advertised();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["port"], 7100);
        let listed = serde_json::to_string(&list).unwrap();
        assert!(!listed.contains("new-secret"), "TXT-значения не должны попадать в статус: {listed}");
        assert!(listed.contains("pk"));

        // Пакет анонса: A + PTR + SRV + TXT, значения TXT внутри пакета (нужны DNS-клиенту).
        let ip = Ipv4Addr::new(192, 168, 2, 72);
        let ann = build_service_announcement(&req, "yajarvis.local", ip, TTL_DEFAULT);
        assert_eq!(u16::from_be_bytes([ann[6], ann[7]]), 4);
        assert!(ann.windows(8).any(|w| w == b"_airplay"));
        assert!(ann.windows(8).any(|w| w == b"YaJarvis"));
        assert!(ann.windows(2).any(|w| w == b"\x1b\x58"));
        assert!(ann.windows(9).any(|w| w == b"pk=secret"));
        let goodbye = build_service_announcement(&req, "yajarvis.local", ip, 0);
        assert_eq!(u16::from_be_bytes([goodbye[6], goodbye[7]]), 4);
        assert_ne!(ann, goodbye);

        // PTR-запрос _airplay._tcp -> PTR + дополнительные SRV/TXT/A.
        let ptr_q = build_query(0, &[("_airplay._tcp.local", TYPE_PTR, CLASS_IN)]);
        let (qid, _, qs) = parse_questions(&ptr_q).unwrap();
        let services = vec![AdvertisedService { owner: "airplay".into(), req: req.clone() }];
        let resp = build_response_with_services(0, false, &qs, "yajarvis.local", "yajarvis._http._tcp.local", ip, 8080, "lite", "0.11.8", &services, "yajarvis").unwrap();
        assert_eq!(qid, 0);
        assert_eq!(u16::from_be_bytes([resp.packet[6], resp.packet[7]]), 3, "PTR+SRV+TXT");
        assert_eq!(u16::from_be_bytes([resp.packet[10], resp.packet[11]]), 1, "доп. A");
        assert_eq!(parse_a_answers(&resp.packet), vec![("yajarvis.local".into(), ip)]);
        assert!(resp.packet.windows(11).any(|w| w == b"pk=secret-p"));
        assert!(resp.has_service);

        // SRV-запрос instance -> SRV + A, без TXT.
        let inst = "YaJarvis AirPlay._airplay._tcp.local";
        let srv_q = build_query(0, &[(inst, TYPE_SRV, CLASS_IN)]);
        let (_, _, qs) = parse_questions(&srv_q).unwrap();
        let resp = build_response_with_services(0, false, &qs, "yajarvis.local", "yajarvis._http._tcp.local", ip, 8080, "lite", "0.11.8", &services, "yajarvis").unwrap();
        assert_eq!(u16::from_be_bytes([resp.packet[6], resp.packet[7]]), 1);
        assert_eq!(u16::from_be_bytes([resp.packet[10], resp.packet[11]]), 1);
        assert!(!resp.packet.windows(9).any(|w| w == b"pk=secret"));
        assert_eq!(parse_a_answers(&resp.packet), vec![("yajarvis.local".into(), ip)]);

        // Перечисление сервисов включает и встроенный _http._tcp, и сервис плагина.
        let enum_q = build_query(0, &[(SERVICE_ENUM, TYPE_PTR, CLASS_IN)]);
        let (_, _, qs) = parse_questions(&enum_q).unwrap();
        let resp = build_response_with_services(0, false, &qs, "yajarvis.local", "yajarvis._http._tcp.local", ip, 8080, "lite", "0.11.8", &services, "yajarvis").unwrap();
        assert!(resp.packet.windows(8).any(|w| w == b"_airplay"));
        assert!(resp.packet.windows(5).any(|w| w == b"_http"));

        assert_eq!(mdns.withdraw("airplay", "_airplay._tcp", "YaJarvis AirPlay").unwrap()["withdrawn"], true);
        assert!(mdns.advertised().is_empty());
        assert_eq!(mdns.withdraw("airplay", "_airplay._tcp", "YaJarvis AirPlay").unwrap()["withdrawn"], false);
        let raop = AdvertiseRequest::parse(&json!({"service": "_raop._tcp", "instance": "AABB@YaJarvis", "port": 7000, "host": "yajarvis"})).unwrap();
        assert!(mdns.advertise("airplay", raop).is_ok());
        assert_eq!(mdns.clear_owner("airplay"), 1);
        assert!(mdns.advertised().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn net_info_parses_iface_and_normalizes_without_secrets() {
        let out = "3: wlan0    inet 192.168.2.72/24 brd 192.168.2.255 scope global wlan0\n";
        let info = parse_net_info(out, "wlan0").unwrap();
        assert_eq!(info["iface"], "wlan0");
        assert_eq!(info["ipv4"], "192.168.2.72");
        assert_eq!(info["subnet"], "192.168.2.0/24");
        assert!(parse_net_info("3: wlan0    inet 169.254.1.2/16 scope global wlan0\n", "wlan0").is_none());
        assert!(parse_net_info("3: wlan0    inet 192.168.4.1/24 scope global wlan0\n", "wlan0").is_none());
        assert!(parse_net_info("1: lo inet 127.0.0.1/8 scope host lo\n", "wlan0").is_none());
        let norm = normalize_net_info(&json!({"iface": "wlan0", "ipv4": "not-ip", "subnet": "bad", "ssid": "secret-wifi"}));
        assert_eq!(norm, json!({"iface": "wlan0", "ipv4": null, "subnet": null}));
        let norm = normalize_net_info(&json!({"iface": "wlan0", "ipv4": "10.0.0.5", "subnet": "10.0.0.0/24"}));
        assert_eq!(norm["ipv4"], "10.0.0.5");
        assert_eq!(norm["subnet"], "10.0.0.0/24");
    }

    #[test]
    fn net_info_for_ip_from_output_requires_matching_ipv4() {
        let out = "3: wlan0    inet 192.168.2.72/24 brd 192.168.2.255 scope global wlan0\n";
        let ip = Ipv4Addr::new(192, 168, 2, 72);
        let info = net_info_for_ip_from_output(out, ip).unwrap();
        assert_eq!(info["subnet"], "192.168.2.0/24");
        assert!(net_info_for_ip_from_output(out, Ipv4Addr::new(192, 168, 2, 73)).is_none());
    }

    #[test]
    fn advertise_request_rejects_txt_entry_over_255_bytes() {
        let max_key = "k".repeat(64);
        let mut txt = serde_json::Map::new();
        txt.insert(max_key.clone(), Value::String("v".repeat(190))); // 64 + 1 + 190 = 255
        let req = AdvertiseRequest::parse(&json!({
            "service": "_airplay._tcp", "instance": "Y", "port": 7000, "txt": Value::Object(txt)
        }))
        .unwrap();
        assert_eq!(req.txt[&max_key].len(), 190);

        let mut too_long = serde_json::Map::new();
        too_long.insert(max_key, Value::String("v".repeat(191))); // 256
        assert!(AdvertiseRequest::parse(&json!({
            "service": "_airplay._tcp", "instance": "Y", "port": 7000, "txt": Value::Object(too_long)
        }))
        .is_err());

        let mut exact = serde_json::Map::new();
        exact.insert("k".into(), Value::String("x".repeat(253))); // 1 + 1 + 253 = 255
        assert!(AdvertiseRequest::parse(&json!({
            "service": "_airplay._tcp", "instance": "Y", "port": 7000, "txt": Value::Object(exact)
        }))
        .is_ok());
        let mut over = serde_json::Map::new();
        over.insert("k".into(), Value::String("x".repeat(254))); // 256
        assert!(AdvertiseRequest::parse(&json!({
            "service": "_airplay._tcp", "instance": "Y", "port": 7000, "txt": Value::Object(over)
        }))
        .is_err());
    }

    fn big_service(i: usize) -> AdvertisedService {
        let mut txt = serde_json::Map::new();
        for k in 0..5 {
            txt.insert(format!("k{k}"), Value::String("v".repeat(200)));
        }
        let req = AdvertiseRequest::parse(&json!({
            "service": format!("_svc{i}._tcp"),
            "instance": format!("Inst {i}"),
            "port": 7000 + i as u16,
            "txt": Value::Object(txt),
        }))
        .unwrap();
        AdvertisedService { owner: "cast".into(), req }
    }

    #[test]
    fn response_size_capped_with_tc_for_many_services() {
        let ip = Ipv4Addr::new(192, 168, 2, 72);
        let services: Vec<AdvertisedService> = (0..16).map(big_service).collect();
        let names: Vec<String> = (0..16).map(|i| format!("_svc{i}._tcp.local")).collect();
        let items: Vec<(&str, u16, u16)> = names.iter().map(|n| (n.as_str(), TYPE_PTR, CLASS_IN)).collect();
        let q = build_query(0, &items);
        let (_, _, qs) = parse_questions(&q).unwrap();
        let resp = build_response_with_services(
            0,
            false,
            &qs,
            "yajarvis.local",
            "yajarvis._http._tcp.local",
            ip,
            8080,
            "lite",
            "0.11.8",
            &services,
            "yajarvis",
        )
        .unwrap();
        assert!(resp.packet.len() <= MAX_MDNS_PACKET, "packet {}", resp.packet.len());
        let flags = u16::from_be_bytes([resp.packet[2], resp.packet[3]]);
        assert_ne!(flags & 0x0200, 0, "TC bit must be set for a partial response");
        assert!(u16::from_be_bytes([resp.packet[6], resp.packet[7]]) > 0);
        assert!(resp.packet.windows(4).any(|w| w == b"_svc"));
        assert!(resp.packet.windows(9).any(|w| w == b"k0=vvvvvv"));

        // Маленький ответ не получает TC и укладывается в лимит как раньше.
        let one = vec![AdvertiseRequest::parse(&json!({
            "service": "_airplay._tcp", "instance": "YaJarvis", "port": 7000, "txt": {"pk": "secret"}
        }))
        .map(|req| AdvertisedService { owner: "airplay".into(), req })
        .unwrap()];
        let q = build_query(0, &[("_airplay._tcp.local", TYPE_PTR, CLASS_IN)]);
        let (_, _, qs) = parse_questions(&q).unwrap();
        let resp = build_response_with_services(
            0, false, &qs, "yajarvis.local", "yajarvis._http._tcp.local", ip, 8080, "lite", "0.11.8", &one, "yajarvis",
        )
        .unwrap();
        assert!(resp.packet.len() <= MAX_MDNS_PACKET);
        let flags = u16::from_be_bytes([resp.packet[2], resp.packet[3]]);
        assert_eq!(flags & 0x0200, 0);
    }

    #[test]
    fn service_announcement_caps_packet_and_sets_tc() {
        let mut txt = serde_json::Map::new();
        for k in 0..32 {
            txt.insert(format!("k{k:02}"), Value::String("v".repeat(28)));
        }
        let service_name = format!("_{}._tcp", "s".repeat(32));
        let req = AdvertiseRequest::parse(&json!({
            "service": service_name,
            "instance": "I".repeat(63),
            "port": 7000,
            "txt": Value::Object(txt),
        }))
        .unwrap();
        let host = format!("{}.local", "h".repeat(32));
        let ann = build_service_announcement(&req, &host, Ipv4Addr::new(192, 168, 2, 72), TTL_DEFAULT);
        assert!(ann.len() <= MAX_MDNS_PACKET, "announcement {}", ann.len());
        let flags = u16::from_be_bytes([ann[2], ann[3]]);
        assert_ne!(flags & 0x0200, 0, "TC bit must be set when TXT/other RR omitted");
        let ancount = u16::from_be_bytes([ann[6], ann[7]]);
        assert!(ancount < 4 && ancount > 0, "ancount {ancount}");
    }

    #[test]
    fn service_collision_and_withdraw_ignore_instance_case() {
        let dir = std::env::temp_dir().join(format!("jarvis-mdns-case-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let mdns = MdnsResponder::new(store);
        let req = AdvertiseRequest::parse(&json!({"service": "_airplay._tcp", "instance": "Living Room", "port": 7000})).unwrap();
        assert!(mdns.advertise("a", req).is_ok());
        let same = AdvertiseRequest::parse(&json!({"service": "_airplay._tcp", "instance": "living room", "port": 7001})).unwrap();
        assert!(mdns.advertise("b", same.clone()).is_err());
        assert!(mdns.withdraw("b", "_airplay._tcp", "LIVING ROOM").is_err());
        // Тот же владелец обновляет запись без учёта регистра instance.
        assert!(mdns.advertise("a", same).is_ok());
        assert_eq!(mdns.advertised().len(), 1);
        assert_eq!(mdns.withdraw("a", "_airplay._tcp", "LIVING ROOM").unwrap()["withdrawn"], true);
        assert!(mdns.advertised().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
