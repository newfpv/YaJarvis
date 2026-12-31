//! Локальный пересыльщик DNS-over-HTTPS. Штатный Unbound не умеет DoH, поэтому в режиме DoH
//! он шлёт запросы сюда (127.0.0.1:5053, UDP и TCP), а ядро отправляет их на сервер по HTTPS.
//! Если DoH-сервер не ответил, тот же запрос уходит к DNS из DHCP; если не ответил никто —
//! SERVFAIL, и Unbound по `forward-first: yes` ищет адрес сам. Колонка не остаётся без DNS.

use crate::dns::{self, Entry};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// 5353 занят mDNS (mdns.rs).
pub const PORT: u16 = 5053;
const DOH_TIMEOUT: Duration = Duration::from_millis(2500);
/// Через сколько после начала DoH-запроса параллельно спрашиваем DNS из DHCP.
const SPARE_DELAY: Duration = Duration::from_millis(1800);
const SPARE_TIMEOUT: Duration = Duration::from_secs(1);
/// Сколько секунд не трогать DoH-сервер после ошибки: запросы сразу идут запасным путём.
const DOWN_SECS: u64 = 30;
const MAX_INFLIGHT: usize = 32;
const MAX_TCP: usize = 16;
const TCP_IDLE: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_UDP: usize = 4096;
const MAX_REPLY: usize = 65535;

/// DoH-сервер из записи настроек. domain — имя из URL, которое клиент сопоставит с ip сам,
/// без системного DNS: иначе запрос адреса DoH-сервера пошёл бы через Unbound в этот же пересыльщик.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Spec {
    url: String,
    ip: IpAddr,
    domain: Option<String>,
}

fn spec(e: &Entry) -> Option<Spec> {
    let url = e.doh.clone()?;
    let host = dns::doh_host(&url);
    let domain = dns::host_ip(host).is_none().then(|| host.to_string());
    Some(Spec { url, ip: e.ip, domain })
}

struct Up {
    url: String,
    client: reqwest::Client,
    /// Монотонные секунды (now_secs), до которых сервер считается недоступным.
    down_until: AtomicU64,
}

/// Откуда брать DNS для запасного пути.
enum Spare {
    /// DNS из DHCP, читается при каждом запасном запросе: после смены Wi-Fi он другой.
    Dhcp(PathBuf),
    #[cfg(test)]
    Fixed(Vec<SocketAddr>),
}

impl Spare {
    fn servers(&self) -> Vec<SocketAddr> {
        match self {
            Spare::Dhcp(dir) => dns::dhcp_servers(dir).into_iter().map(|ip| SocketAddr::new(ip, 53)).collect(),
            #[cfg(test)]
            Spare::Fixed(list) => list.clone(),
        }
    }
}

pub struct Cfg {
    specs: Vec<Spec>,
    ups: Vec<Up>,
    spare: Spare,
}

impl Cfg {
    fn new(specs: Vec<Spec>, spare: Spare) -> Result<Cfg, String> {
        let mut ups = Vec::with_capacity(specs.len());
        for s in &specs {
            ups.push(Up {
                url: s.url.clone(),
                client: build_client(s)?,
                down_until: AtomicU64::new(0),
            });
        }
        Ok(Cfg { specs, ups, spare })
    }
}

struct Forwarder {
    cfg: RwLock<Option<Arc<Cfg>>>,
    inflight: Arc<Semaphore>,
}

impl Forwarder {
    fn new() -> Forwarder {
        Forwarder { cfg: RwLock::new(None), inflight: Arc::new(Semaphore::new(MAX_INFLIGHT)) }
    }

    fn current(&self) -> Option<Arc<Cfg>> {
        self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, cfg: Option<Arc<Cfg>>) {
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = cfg;
    }
}

fn forwarder() -> &'static Arc<Forwarder> {
    static FWD: OnceLock<Arc<Forwarder>> = OnceLock::new();
    FWD.get_or_init(|| Arc::new(Forwarder::new()))
}

/// Монотонные секунды с первого вызова, начиная с 1: перевод часов при синхронизации не мешает.
fn now_secs() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs() + 1
}

/// Клиент без прокси и VPN, без редиректов, имя DoH-сервера сопоставлено с IP этой записи.
fn build_client(spec: &Spec) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .user_agent(crate::net::user_agent())
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .pool_max_idle_per_host(1)
        .pool_idle_timeout(Duration::from_secs(90));
    if let Some(domain) = &spec.domain {
        // Порт берётся из URL, здесь он не важен.
        builder = builder.resolve_to_addrs(domain, &[SocketAddr::new(spec.ip, 443)]);
    }
    builder.build().map_err(|e| format!("не удалось создать HTTPS-клиент: {e}"))
}

/// Свой поток с однопоточным рантаймом: основной рантайм (2 потока) занят звуком и LLM,
/// а соединения пула reqwest должны жить на одном рантайме.
fn runtime() -> Option<&'static tokio::runtime::Handle> {
    static RT: OnceLock<tokio::runtime::Handle> = OnceLock::new();
    static START: Mutex<()> = Mutex::new(());
    if let Some(h) = RT.get() {
        return Some(h);
    }
    let _guard = START.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = RT.get() {
        return Some(h);
    }
    let (tx, rx) = mpsc::channel();
    let stack = if cfg!(debug_assertions) { 2 * 1024 * 1024 } else { 1024 * 1024 };
    let spawned = std::thread::Builder::new().name("doh".into()).stack_size(stack).spawn(move || {
        match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => {
                let _ = tx.send(Some(rt.handle().clone()));
                rt.block_on(std::future::pending::<()>());
            }
            Err(e) => {
                log::warn!("DoH: не удалось запустить рантайм: {e}");
                let _ = tx.send(None);
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("DoH: не удалось запустить поток: {e}");
        return None;
    }
    let handle = rx.recv().ok().flatten()?;
    let _ = RT.set(handle);
    RT.get()
}

/// Выполнить задачу на потоке doh и дождаться результата не дольше wait.
fn run_blocking<T, F>(fut: F, wait: Duration) -> Option<T>
where
    T: Send + 'static,
    F: std::future::Future<Output = T> + Send + 'static,
{
    let rt = runtime()?;
    let (tx, rx) = mpsc::channel();
    rt.spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.recv_timeout(wait).ok()
}

/// Только 127.0.0.1: пересыльщик не должен быть доступен из локальной сети.
fn bind_local(port: u16) -> std::io::Result<(std::net::UdpSocket, std::net::TcpListener)> {
    let udp = std::net::UdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?;
    let tcp = std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?;
    udp.set_nonblocking(true)?;
    tcp.set_nonblocking(true)?;
    Ok((udp, tcp))
}

/// Пересыльщик занял порт и принимает запросы.
static SERVING: AtomicBool = AtomicBool::new(false);

/// Работает ли пересыльщик: порт занят и серверы заданы. Нет — Unbound ищет адреса сам, без шифрования.
pub fn ready() -> bool {
    SERVING.load(Ordering::Acquire) && forwarder().current().is_some()
}

fn start_serving() -> Result<(), String> {
    static START: Mutex<()> = Mutex::new(());
    let _guard = START.lock().unwrap_or_else(|e| e.into_inner());
    if SERVING.load(Ordering::Acquire) {
        return Ok(());
    }
    let (udp, tcp) = bind_local(PORT).map_err(|e| format!("не удалось занять 127.0.0.1:{PORT}: {e}"))?;
    // Сокеты отдаём рантайму на его же потоке. Флаг ставит сама задача: если ответ опоздал,
    // следующая настройка не станет занимать порт второй раз.
    run_blocking(
        async move {
            let udp = tokio::net::UdpSocket::from_std(udp).map_err(|e| format!("UDP: {e}"))?;
            let tcp = tokio::net::TcpListener::from_std(tcp).map_err(|e| format!("TCP: {e}"))?;
            tokio::spawn(serve(forwarder().clone(), Arc::new(udp), tcp));
            SERVING.store(true, Ordering::Release);
            Ok::<(), String>(())
        },
        Duration::from_secs(2),
    )
    .ok_or("поток пересыльщика не ответил")??;
    log::info!("DoH: пересыльщик слушает 127.0.0.1:{PORT}");
    Ok(())
}

/// Включает пересыльщик на серверы DoH из записей. Клиент пересобирается, только если список изменился.
/// Ошибка значит, что DoH не заработает: Unbound на пересыльщик переводить нельзя.
pub fn configure(entries: &[Entry], data_dir: &Path) -> Result<(), String> {
    let specs: Vec<Spec> = entries.iter().filter_map(spec).collect();
    if specs.is_empty() {
        return Ok(());
    }
    let fwd = forwarder();
    if !fwd.current().is_some_and(|c| c.specs == specs) {
        let spare = Spare::Dhcp(data_dir.to_path_buf());
        // Клиент собираем на потоке doh: у потока «dns» маленький стек.
        let cfg = run_blocking(async move { Cfg::new(specs, spare) }, Duration::from_secs(5))
            .ok_or("поток пересыльщика не ответил")??;
        fwd.set(Some(Arc::new(cfg)));
    }
    start_serving()
}

/// Текущая настройка пересыльщика, чтобы вернуть её, если новый DNS не применился.
pub fn snapshot() -> Option<Arc<Cfg>> {
    forwarder().current()
}

pub fn restore(prev: Option<Arc<Cfg>>) {
    forwarder().set(prev);
}

/// Один настоящий DoH-запрос перед сохранением настройки. Отдельный клиент: пробный сервер
/// не должен попасть в пул работающего пересыльщика.
pub fn probe_blocking(entry: &Entry) -> Result<(), String> {
    let spec = spec(entry).ok_or("это не запись DoH")?;
    run_blocking(probe(spec), PROBE_TIMEOUT + Duration::from_secs(1))
        .unwrap_or_else(|| Err("нет ответа".into()))
}

async fn probe(spec: Spec) -> Result<(), String> {
    let client = build_client(&spec)?;
    let id = dns::random_id();
    let query = dns::dns_query(id, "ya.ru");
    let reply = tokio::time::timeout(PROBE_TIMEOUT, post(&client, &spec.url, &query))
        .await
        .map_err(|_| "нет ответа за 4 с".to_string())??;
    if dns::reply_resolved(id, &reply) { Ok(()) } else { Err("сервер вернул ошибку DNS".into()) }
}

fn short_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "нет ответа".into();
    }
    // Самая глубокая причина понятнее всего: отказ в соединении, ошибка сертификата.
    let mut text = String::new();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        text = s.to_string();
        source = std::error::Error::source(s);
    }
    if text.is_empty() { e.to_string() } else { text }
}

async fn post(client: &reqwest::Client, url: &str, query: &[u8]) -> Result<Vec<u8>, String> {
    // http:// только для локального сервера в тестах.
    if !url.starts_with("https://") && !cfg!(test) {
        return Err("DoH работает только по https://".into());
    }
    let mut resp = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/dns-message")
        .header(reqwest::header::ACCEPT, "application/dns-message")
        .body(query.to_vec())
        .send()
        .await
        .map_err(|e| short_error(&e))?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err(format!("ответ HTTP {}", resp.status().as_u16()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| short_error(&e))? {
        if body.len() + chunk.len() > MAX_REPLY {
            return Err("слишком большой ответ".into());
        }
        body.extend_from_slice(&chunk);
    }
    if body.len() < 12 {
        return Err("некорректный ответ DNS".into());
    }
    Ok(body)
}

// ---------- Разбор DNS-сообщений ----------

fn is_query(m: &[u8]) -> bool {
    m.len() >= 12 && m[2] & 0x80 == 0
}

/// Ответ на этот запрос: тот же ID и флаг QR.
fn is_reply_to(q: &[u8], r: &[u8]) -> bool {
    r.len() >= 12 && r[..2] == q[..2] && r[2] & 0x80 != 0
}

fn skip_name(m: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let len = *m.get(i)? as usize;
        if len == 0 {
            return Some(i + 1);
        }
        if len & 0xC0 == 0xC0 {
            return Some(i + 2);
        }
        if len & 0xC0 != 0 {
            return None;
        }
        i += 1 + len;
    }
}

/// Конец секции вопроса (ровно один вопрос, без сжатия имени).
fn question_end(m: &[u8]) -> Option<usize> {
    if m.len() < 12 || u16::from_be_bytes([m[4], m[5]]) != 1 {
        return None;
    }
    let mut i = 12;
    loop {
        let len = *m.get(i)? as usize;
        if len == 0 {
            i += 1;
            break;
        }
        if len & 0xC0 != 0 {
            return None;
        }
        i += 1 + len;
    }
    let end = i + 4;
    (end <= m.len()).then_some(end)
}

fn same_question(q: &[u8], r: &[u8]) -> bool {
    match (question_end(q), question_end(r)) {
        (Some(a), Some(b)) => a == b && q[12..a].eq_ignore_ascii_case(&r[12..b]),
        _ => false,
    }
}

/// Заголовок ответа без записей, с вопросом из запроса.
fn bare_reply(q: &[u8], flags: [u8; 2]) -> Vec<u8> {
    let mut out = vec![q[0], q[1], flags[0], flags[1]];
    match question_end(q) {
        Some(end) => {
            out.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&q[12..end]);
        }
        None => out.extend_from_slice(&[0; 8]),
    }
    out
}

/// SERVFAIL вместо молчания: Unbound сразу переходит к своему поиску, а не ждёт таймаута.
fn servfail(q: &[u8]) -> Vec<u8> {
    // QR, тот же opcode и RD; RA; rcode 2.
    bare_reply(q, [0x80 | (q[2] & 0x79), 0x80 | 2])
}

/// Сколько байт клиент примет по UDP: размер из EDNS (запись OPT), иначе 512.
fn udp_limit(q: &[u8]) -> usize {
    if q.len() < 12 {
        return 512;
    }
    let count = |at: usize| u16::from_be_bytes([q[at], q[at + 1]]) as usize;
    let (qd, an, ns, ar) = (count(4), count(6), count(8), count(10));
    let mut i = 12;
    for _ in 0..qd {
        let Some(n) = skip_name(q, i) else { return 512 };
        i = n + 4;
    }
    for k in 0..an + ns + ar {
        let Some(n) = skip_name(q, i) else { return 512 };
        if n + 10 > q.len() {
            return 512;
        }
        let rtype = u16::from_be_bytes([q[n], q[n + 1]]);
        let class = u16::from_be_bytes([q[n + 2], q[n + 3]]) as usize;
        let rdlen = u16::from_be_bytes([q[n + 8], q[n + 9]]) as usize;
        if k >= an + ns && rtype == 41 {
            return class.clamp(512, MAX_UDP);
        }
        i = n + 10 + rdlen;
    }
    512
}

/// Ответ под UDP: если не влезает — только заголовок и вопрос с битом TC, Unbound повторит по TCP.
fn fit_udp(q: &[u8], r: Vec<u8>) -> Vec<u8> {
    if r.len() <= udp_limit(q) {
        return r;
    }
    bare_reply(q, [r[2] | 0x02, r[3]])
}

// ---------- Пересылка ----------

fn answer(q: &[u8], res: Result<Result<Vec<u8>, String>, tokio::time::error::Elapsed>) -> Option<Vec<u8>> {
    match res {
        Ok(Ok(r)) if is_reply_to(q, &r) => Some(r),
        _ => None,
    }
}

async fn resolve(fwd: &Forwarder, q: &[u8]) -> Vec<u8> {
    let Some(cfg) = fwd.current() else { return servfail(q) };
    let now = now_secs();
    let healthy: Vec<&Up> = cfg.ups.iter().filter(|u| u.down_until.load(Ordering::Relaxed) <= now).collect();
    let reply = if healthy.is_empty() {
        // Все DoH-серверы недавно не ответили: сразу запасной путь, без ожидания.
        spare(&cfg, q).await
    } else {
        race_ups(&cfg, &healthy, q).await
    };
    reply.unwrap_or_else(|| servfail(q))
}

/// DoH с перебором рабочих серверов; через SPARE_DELAY параллельно запасной запрос. Берём первый годный ответ.
async fn race_ups(cfg: &Cfg, ups: &[&Up], q: &[u8]) -> Option<Vec<u8>> {
    let doh = async {
        for up in ups {
            let res = tokio::time::timeout(DOH_TIMEOUT, post(&up.client, &up.url, q)).await;
            if let Some(r) = answer(q, res) {
                return Some(r);
            }
            up.down_until.store(now_secs() + DOWN_SECS, Ordering::Relaxed);
        }
        None
    };
    tokio::pin!(doh);
    if let Ok(res) = tokio::time::timeout(SPARE_DELAY, &mut doh).await {
        return match res {
            Some(r) => Some(r),
            None => spare(cfg, q).await,
        };
    }
    let backup = spare(cfg, q);
    tokio::pin!(backup);
    tokio::select! {
        res = &mut doh => match res {
            Some(r) => Some(r),
            None => backup.await,
        },
        r = &mut backup => match r {
            Some(r) => Some(r),
            None => doh.await,
        },
    }
}

/// Запасной путь: DNS из DHCP по UDP.
async fn spare(cfg: &Cfg, q: &[u8]) -> Option<Vec<u8>> {
    for server in cfg.spare.servers().into_iter().take(2) {
        if let Ok(Some(r)) = tokio::time::timeout(SPARE_TIMEOUT, udp_ask(server, q)).await {
            return Some(r);
        }
    }
    None
}

async fn udp_ask(server: SocketAddr, q: &[u8]) -> Option<Vec<u8>> {
    let local: SocketAddr =
        if server.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
    let sock = tokio::net::UdpSocket::bind(local).await.ok()?;
    // connect: ответы с чужих адресов ядро отбросит само.
    sock.connect(server).await.ok()?;
    sock.send(q).await.ok()?;
    let mut buf = vec![0u8; MAX_UDP];
    loop {
        let n = sock.recv(&mut buf).await.ok()?;
        let r = &buf[..n];
        if is_reply_to(q, r) && same_question(q, r) {
            return Some(r.to_vec());
        }
    }
}

async fn serve(fwd: Arc<Forwarder>, udp: Arc<tokio::net::UdpSocket>, tcp: tokio::net::TcpListener) {
    tokio::join!(serve_udp(fwd.clone(), udp), serve_tcp(fwd, tcp));
}

async fn serve_udp(fwd: Arc<Forwarder>, sock: Arc<tokio::net::UdpSocket>) {
    let mut buf = vec![0u8; MAX_UDP];
    loop {
        let (n, from) = match sock.recv_from(&mut buf).await {
            Ok(x) => x,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
        };
        let q = buf[..n].to_vec();
        if !is_query(&q) {
            continue;
        }
        // Сверх лимита запросы отбрасываем: Unbound повторит, а память колонки не растёт.
        let Ok(permit) = fwd.inflight.clone().try_acquire_owned() else { continue };
        let (fwd, sock) = (fwd.clone(), sock.clone());
        tokio::spawn(async move {
            let reply = fit_udp(&q, resolve(&fwd, &q).await);
            drop(permit);
            let _ = sock.send_to(&reply, from).await;
        });
    }
}

async fn serve_tcp(fwd: Arc<Forwarder>, listener: tokio::net::TcpListener) {
    let conns = Arc::new(Semaphore::new(MAX_TCP));
    loop {
        let stream = match listener.accept().await {
            Ok((s, _)) => s,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
        };
        let Ok(permit) = conns.clone().try_acquire_owned() else { continue };
        let fwd = fwd.clone();
        tokio::spawn(async move {
            tcp_conn(&fwd, stream).await;
            drop(permit);
        });
    }
}

/// DNS по TCP: каждое сообщение с префиксом длины в 2 байта.
async fn tcp_conn(fwd: &Forwarder, mut stream: tokio::net::TcpStream) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    loop {
        let mut len = [0u8; 2];
        if !matches!(tokio::time::timeout(TCP_IDLE, stream.read_exact(&mut len)).await, Ok(Ok(_))) {
            return;
        }
        let mut q = vec![0u8; u16::from_be_bytes(len) as usize];
        if !matches!(tokio::time::timeout(TCP_IDLE, stream.read_exact(&mut q)).await, Ok(Ok(_))) || !is_query(&q) {
            return;
        }
        let reply = {
            let Ok(_permit) = fwd.inflight.acquire().await else { return };
            resolve(fwd, &q).await
        };
        let mut out = (reply.len() as u16).to_be_bytes().to_vec();
        out.extend_from_slice(&reply);
        if !matches!(tokio::time::timeout(TCP_IDLE, stream.write_all(&out)).await, Ok(Ok(()))) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn query(id: u16) -> Vec<u8> {
        dns::dns_query(id, "ya.ru")
    }

    fn with_opt(mut q: Vec<u8>, size: u16) -> Vec<u8> {
        q[11] = 1;
        q.extend_from_slice(&[0, 0, 41]);
        q.extend_from_slice(&size.to_be_bytes());
        q.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        q
    }

    /// Ответ-заглушка: в ANCOUNT метка, по которой видно, кто ответил.
    fn reply_of(q: &[u8], marker: u8, extra: usize) -> Vec<u8> {
        let mut r = q.to_vec();
        r[2] |= 0x80;
        r[3] = 0x80;
        r[7] = marker;
        r.extend(std::iter::repeat_n(0u8, extra));
        r
    }

    fn test_forwarder(url: &str, spare: Vec<SocketAddr>) -> Arc<Forwarder> {
        let fwd = Arc::new(Forwarder::new());
        let spec = Spec { url: url.into(), ip: Ipv4Addr::LOCALHOST.into(), domain: None };
        fwd.set(Some(Arc::new(Cfg::new(vec![spec], Spare::Fixed(spare)).unwrap())));
        fwd
    }

    fn start(fwd: Arc<Forwarder>) -> (SocketAddr, SocketAddr) {
        let (udp, tcp) = bind_local(0).unwrap();
        let addrs = (udp.local_addr().unwrap(), tcp.local_addr().unwrap());
        let udp = Arc::new(tokio::net::UdpSocket::from_std(udp).unwrap());
        tokio::spawn(serve(fwd, udp, tokio::net::TcpListener::from_std(tcp).unwrap()));
        addrs
    }

    /// Простейший HTTP/1.1-сервер DoH: отвечает на POST тем же сообщением с меткой.
    async fn fake_doh(
        marker: u8,
        delay: Duration,
        peak: Arc<AtomicUsize>,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let live = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { return };
                let (live, peak) = (live.clone(), peak.clone());
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buf = [0u8; 2048];
                    let body = loop {
                        let Ok(n) = s.read(&mut buf).await else { return };
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&buf[..n]);
                        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&data[..pos]).to_ascii_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            if data.len() >= pos + 4 + len {
                                break data[pos + 4..pos + 4 + len].to_vec();
                            }
                        }
                    };
                    let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(delay).await;
                    live.fetch_sub(1, Ordering::SeqCst);
                    let reply = reply_of(&body, marker, 0);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/dns-message\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        reply.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&reply).await;
                    let _ = s.shutdown().await;
                });
            }
        });
        (addr, task)
    }

    async fn fake_spare(marker: u8) -> SocketAddr {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf).await else { continue };
                let _ = sock.send_to(&reply_of(&buf[..n], marker, 0), from).await;
            }
        });
        addr
    }

    async fn ask_udp(addr: SocketAddr, id: u16) -> Vec<u8> {
        let s = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        s.connect(addr).await.unwrap();
        s.send(&query(id)).await.unwrap();
        let mut buf = vec![0u8; MAX_UDP];
        let n = tokio::time::timeout(Duration::from_secs(5), s.recv(&mut buf)).await.expect("ответ по UDP").unwrap();
        buf.truncate(n);
        buf
    }

    async fn ask_tcp(addr: SocketAddr, id: u16) -> Vec<u8> {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let q = query(id);
        let mut out = (q.len() as u16).to_be_bytes().to_vec();
        out.extend_from_slice(&q);
        s.write_all(&out).await.unwrap();
        let mut len = [0u8; 2];
        tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut len)).await.expect("ответ по TCP").unwrap();
        let mut r = vec![0u8; u16::from_be_bytes(len) as usize];
        s.read_exact(&mut r).await.unwrap();
        r
    }

    fn closed_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    #[test]
    fn binds_only_loopback() {
        let (udp, tcp) = bind_local(0).unwrap();
        assert!(udp.local_addr().unwrap().ip().is_loopback());
        assert!(tcp.local_addr().unwrap().ip().is_loopback());
    }

    #[test]
    fn truncates_for_udp() {
        let q = query(7);
        assert_eq!(udp_limit(&q), 512);
        let t = fit_udp(&q, reply_of(&q, 1, 600));
        assert!(t.len() <= 512);
        assert_eq!(t[..2], q[..2]);
        assert_eq!(t[2] & 0x82, 0x82, "QR и TC");
        assert_eq!(t[7], 0, "без записей");
        assert_eq!(t[12..], q[12..], "вопрос сохранён");
        let small = reply_of(&q, 1, 100);
        assert_eq!(fit_udp(&q, small.clone()), small);
        let q = with_opt(query(8), 1232);
        assert_eq!(udp_limit(&q), 1232);
        let big = reply_of(&q, 1, 600);
        assert_eq!(fit_udp(&q, big.clone()), big);
        assert_eq!(udp_limit(&with_opt(query(9), 100)), 512);
    }

    #[test]
    fn servfail_keeps_id_and_question() {
        let q = query(0x1234);
        let r = servfail(&q);
        assert!(is_reply_to(&q, &r));
        assert_eq!(r[3] & 0x0f, 2);
        assert_eq!(r[2] & 0x01, 0x01, "RD из запроса");
        assert!(same_question(&q, &r));
        assert!(!dns::reply_resolved(0x1234, &r));
    }

    #[test]
    fn checks_reply_question() {
        let q = query(5);
        assert!(same_question(&q, &reply_of(&q, 1, 0)));
        let other = dns::dns_query(5, "example.com");
        assert!(!same_question(&q, &reply_of(&other, 1, 0)));
        assert!(!is_query(&reply_of(&q, 1, 0)));
        assert!(!is_query(&q[..11]));
    }

    #[tokio::test]
    async fn forwards_and_falls_back() {
        let (doh, doh_task) = fake_doh(1, Duration::ZERO, Arc::new(AtomicUsize::new(0))).await;
        let spare = fake_spare(2).await;
        let fwd = test_forwarder(&format!("http://{doh}/dns-query"), vec![spare]);
        let (udp, tcp) = start(fwd);
        let r = ask_udp(udp, 11).await;
        assert_eq!(r[..2], 11u16.to_be_bytes());
        assert_eq!(r[7], 1, "ответил DoH");
        let r = ask_tcp(tcp, 12).await;
        assert_eq!(r[..2], 12u16.to_be_bytes());
        assert_eq!(r[7], 1, "ответил DoH по TCP");
        doh_task.abort();
        let _ = doh_task.await;
        let r = ask_udp(udp, 13).await;
        assert_eq!(r[..2], 13u16.to_be_bytes());
        assert_eq!(r[7], 2, "ответил DNS из DHCP");
        let r = ask_udp(udp, 14).await;
        assert_eq!(r[7], 2);
    }

    #[tokio::test]
    async fn answers_servfail_when_nobody_answers() {
        let fwd = test_forwarder(&format!("http://127.0.0.1:{}/dns-query", closed_port()), vec![]);
        let (udp, _) = start(fwd);
        let started = Instant::now();
        let r = ask_udp(udp, 21).await;
        assert_eq!(r[..2], 21u16.to_be_bytes());
        assert_eq!(r[3] & 0x0f, 2, "SERVFAIL");
        assert!(started.elapsed() < Duration::from_secs(4));
        // Сервер помечен недоступным: следующий SERVFAIL приходит сразу.
        let started = Instant::now();
        let r = ask_udp(udp, 22).await;
        assert_eq!(r[3] & 0x0f, 2);
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn without_config_answers_servfail() {
        let (udp, _) = start(Arc::new(Forwarder::new()));
        let r = ask_udp(udp, 31).await;
        assert_eq!(r[3] & 0x0f, 2);
    }

    #[tokio::test]
    async fn limits_inflight() {
        let peak = Arc::new(AtomicUsize::new(0));
        let (doh, _task) = fake_doh(1, Duration::from_millis(300), peak.clone()).await;
        let fwd = test_forwarder(&format!("http://{doh}/dns-query"), vec![]);
        let (udp, _) = start(fwd);
        let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for id in 0..100u16 {
            client.send_to(&query(id), udp).await.unwrap();
        }
        let mut buf = [0u8; 512];
        let mut got = 0;
        while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_secs(3), client.recv_from(&mut buf)).await {
            got += 1;
        }
        assert!(got > 0);
        assert!(got <= MAX_INFLIGHT, "{got}");
        assert!(peak.load(Ordering::SeqCst) <= MAX_INFLIGHT);
    }

    #[tokio::test]
    async fn fails_over_to_second_doh_before_spare() {
        // На Windows отказ соединения на закрытый loopback-порт занимает ~2 с (позже SPARE_DELAY),
        // поэтому первый сервер сразу отвечает HTTP 503, проверяя именно быстрый перебор DoH.
        let bad_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad_addr = bad_listener.local_addr().unwrap();
        let _bad_task = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = bad_listener.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let _ = s
                        .write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .await;
                    let _ = s.shutdown().await;
                });
            }
        });
        let (doh2, _task) = fake_doh(3, Duration::ZERO, Arc::new(AtomicUsize::new(0))).await;
        let spare = fake_spare(2).await;
        let fwd = Arc::new(Forwarder::new());
        let specs = vec![
            Spec {
                url: format!("http://{bad_addr}/dns-query"),
                ip: Ipv4Addr::LOCALHOST.into(),
                domain: None,
            },
            Spec {
                url: format!("http://{doh2}/dns-query"),
                ip: Ipv4Addr::LOCALHOST.into(),
                domain: None,
            },
        ];
        fwd.set(Some(Arc::new(Cfg::new(specs, Spare::Fixed(vec![spare])).unwrap())));
        let (udp, _) = start(fwd);
        let r = ask_udp(udp, 41).await;
        assert_eq!(r[..2], 41u16.to_be_bytes());
        assert_eq!(r[7], 3, "ответил второй DoH, а не запасной DNS");
        let r = ask_udp(udp, 42).await;
        assert_eq!(r[7], 3);
    }
}
