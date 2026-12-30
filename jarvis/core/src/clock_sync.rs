//! Время без Алисы (#207). Обычно часы ведёт chronyd или maind. На Мини 3 после выключения Алисы не остаётся
//! ни того, ни другого, и после перезагрузки колонка живёт во вчерашнем дне. Тогда время берём сами по NTP.
//! Бывает и так, что chronyd работает, но его серверы молчат: провайдер режет UDP 123. Тогда спрашиваем
//! ещё и роутер, а если молчит и он, берём дату из ответа обычного сайта.
use std::{io::{Read, Write}, net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket}, time::{Duration, SystemTime, UNIX_EPOCH}};

const SERVERS: [&str; 2] = ["ntp.yantp.net:123", "pool.ntp.org:123"];
const SITES: [&str; 3] = ["yandex.ru", "mail.ru", "www.gstatic.com"];
/// Дата сайта точна до секунды, а чужой службе времени из-за мелочей не мешаем.
const ROUGH: f64 = 2.0;
/// Секунд между 1900 (NTP) и 1970 (Unix).
const NTP_EPOCH: f64 = 2_208_988_800.0;
const ERA: f64 = 4_294_967_296.0;
/// 1 января 2026: раньше этой версии на колонке быть не могло.
const EARLIEST_SEC: i64 = 1_767_225_600;
const EARLIEST: f64 = EARLIEST_SEC as f64;

fn stamp(bytes: &[u8]) -> f64 {
    let part = |at: usize| f64::from(u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]));
    let unix = part(0) - NTP_EPOCH + part(4) / ERA;
    // счётчик секунд NTP обнуляется в 2036 году
    if unix < 0.0 { unix + ERA } else { unix }
}

/// На сколько секунд отстают наши часы. `None` — ответ чужой, пустой или сервер сам не знает времени.
fn offset(reply: &[u8], cookie: &[u8; 8], sent: f64, received: f64) -> Option<f64> {
    if reply.len() < 48 || reply[0] & 7 != 4 || reply[0] >> 6 == 3 || !(1..=15).contains(&reply[1]) || reply[24..32] != cookie[..] {
        return None;
    }
    let (arrived, left) = (stamp(&reply[32..40]), stamp(&reply[40..48]));
    (left >= EARLIEST && arrived >= EARLIEST).then_some(((arrived - sent) + (left - received)) / 2.0)
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

/// Похоже ли время на настоящее: без сети колонка включается в 1970 году.
pub fn is_set() -> bool {
    now() >= EARLIEST
}

/// Похоже ли переданное время на настоящее: без сети колонка включается в 1970 году.
pub fn is_timestamp_set(ts: jiff::Timestamp) -> bool {
    ts.as_second() >= EARLIEST_SEC
}

fn ask(server: SocketAddr) -> Option<f64> {
    let socket = UdpSocket::bind(if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).ok()?;
    socket.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    socket.connect(server).ok()?;
    let cookie: [u8; 8] = crate::settings::rand_hex(4).as_bytes().try_into().ok()?;
    let mut request = [0u8; 48];
    request[0] = 0x23; // версия 4, клиент
    request[40..48].copy_from_slice(&cookie);
    let sent = now();
    socket.send(&request).ok()?;
    let mut reply = [0u8; 128];
    let len = socket.recv(&mut reply).ok()?;
    offset(&reply[..len], &cookie, sent, now())
}

/// Адрес роутера из /proc/net/route.
fn gateway(table: &str) -> Option<Ipv4Addr> {
    table.lines().skip(1).find_map(|line| {
        let mut fields = line.split_whitespace().skip(1);
        let (to, via) = (fields.next()?, fields.next()?);
        let via = u32::from_str_radix(via, 16).ok()?;
        (to == "00000000" && via != 0).then(|| Ipv4Addr::from(via.to_le_bytes()))
    })
}

/// Время из заголовка `Date` ответа сайта.
fn site_date(reply: &str) -> Option<f64> {
    let head = reply.split("\r\n\r\n").next()?;
    let date = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("date").then(|| value.trim())
    })?;
    let at = jiff::fmt::rfc2822::parse(date).ok()?.timestamp().as_second() as f64;
    (at >= EARLIEST).then_some(at)
}

fn ask_site(host: &str) -> Option<f64> {
    let wait = Duration::from_secs(4);
    let mut link = (host, 80).to_socket_addrs().ok()?.take(3).find_map(|addr| TcpStream::connect_timeout(&addr, wait).ok())?;
    link.set_read_timeout(Some(wait)).ok()?;
    link.set_write_timeout(Some(wait)).ok()?;
    let sent = now();
    link.write_all(format!("HEAD / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).ok()?;
    let mut reply = [0u8; 2048];
    let mut len = 0;
    while len < reply.len() && !reply[..len].windows(4).any(|w| w == b"\r\n\r\n") {
        match link.read(&mut reply[len..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => len += n,
        }
    }
    // секунды в заголовке отброшены, поэтому в среднем там на полсекунды меньше
    let by = site_date(&String::from_utf8_lossy(&reply[..len]))? + 0.5 - (sent + now()) / 2.0;
    Some(if by.abs() < ROUGH { 0.0 } else { by })
}

fn measure() -> Option<f64> {
    let router = || {
        let table = std::fs::read_to_string("/proc/net/route").ok()?;
        ask(SocketAddr::from((gateway(&table)?, 123)))
    };
    SERVERS.iter().find_map(|name| name.to_socket_addrs().ok()?.take(3).find_map(ask))
        .or_else(router)
        .or_else(|| SITES.iter().find_map(|site| ask_site(site)))
}

/// Подвёл ли кто-нибудь часы: chronyd с `rtcsync` снимает эту отметку ядра, когда получил время.
#[cfg(target_os = "linux")]
fn synced() -> bool {
    let mut state: libc::timex = unsafe { std::mem::zeroed() };
    unsafe { libc::adjtimex(&mut state) >= 0 && state.status & libc::STA_UNSYNC == 0 }
}

#[cfg(target_os = "linux")]
fn shift(by: f64) -> std::io::Result<()> {
    let target = now() + by;
    let time = libc::timespec { tv_sec: target as _, tv_nsec: (target.fract() * 1e9) as _ };
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &time) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(target_os = "linux")]
pub fn start() {
    let _ = std::thread::Builder::new().name("clock-sync".into()).stack_size(256 * 1024).spawn(|| {
        let mut unanswered = 0;
        loop {
            let daemon = crate::bluetooth::has_running_comm(&["chronyd", "ntpd", "maind"]);
            // Штатной службе даём время: три минуты, а если часы стоят на 1970 годе, то полминуты.
            let (patience, pause) = if is_set() { (3, 60) } else { (2, 15) };
            if daemon && synced() {
                unanswered = 0;
            }
            let wait = if daemon && unanswered < patience {
                unanswered += i32::from(!synced());
                pause
            } else if let Some(by) = measure() {
                if by.abs() > if daemon { ROUGH } else { 0.5 } {
                    match shift(by) {
                        Ok(()) => log::info!("время: часы поправлены на {by:.1} с"),
                        Err(e) => log::warn!("время: часы отличаются на {by:.1} с, поправить не вышло: {e}"),
                    }
                }
                1800
            } else {
                10 // сеть ещё не поднялась
            };
            std::thread::sleep(Duration::from_secs(wait));
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub fn start() { let _ = measure; }

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(cookie: &[u8; 8], at: f64) -> [u8; 48] {
        let mut packet = [0u8; 48];
        packet[0] = 0x24;
        packet[1] = 2;
        packet[24..32].copy_from_slice(cookie);
        for from in [32, 40] {
            packet[from..from + 4].copy_from_slice(&(((at + NTP_EPOCH) % ERA) as u32).to_be_bytes());
        }
        packet
    }

    #[test]
    fn silent_ntp_falls_back_to_the_router_and_a_site_date() {
        let table = "Iface\tDestination\tGateway\tFlags\nwlan0\t0002A8C0\t00000000\t0001\nwlan0\t00000000\t0102A8C0\t0003\n";
        assert_eq!(gateway(table), Some(Ipv4Addr::new(192, 168, 2, 1)));
        assert_eq!(gateway("Iface\tDestination\tGateway\nwlan0\t0002A8C0\t00000000\n"), None);
        let reply = "HTTP/1.1 301 Moved\r\nserver: x\r\ndate: Thu, 24 Dec 2026 23:43:58 GMT\r\n\r\nDate: Mon, 05 Jan 2026 00:00:00 GMT";
        assert_eq!(site_date(reply), Some(1_798_155_838.0));
        assert_eq!(site_date("HTTP/1.1 200 OK\r\nDate: Thu, 01 Jan 1970 00:00:00 GMT\r\n\r\n"), None);
        assert_eq!(site_date("HTTP/1.1 200 OK\r\n\r\nDate: Thu, 24 Dec 2026 23:43:58 GMT"), None);
    }

    #[test]
    fn every_fallback_site_really_sends_its_date() {
        if std::env::var_os("JARVIS_NET").is_none() { return; }
        for site in SITES {
            let by = ask_site(site).unwrap_or_else(|| panic!("{site}: нет даты"));
            assert!(by.abs() < 60.0, "{site}: {by}");
        }
    }

    #[test]
    fn clock_offset_comes_only_from_a_valid_ntp_reply() {
        let cookie = *b"a1b2c3d4";
        let real = 1_798_100_000.0;
        // после перезагрузки часы стоят на 1970 году, ответ шёл 0,2 с
        let by = offset(&reply(&cookie, real), &cookie, 10.0, 10.2).unwrap();
        assert!((by - (real - 10.1)).abs() < 1e-3, "{by}");
        assert_eq!(offset(&reply(&cookie, real), b"00000000", 10.0, 10.2), None);
        assert_eq!(offset(&reply(&cookie, 0.0), &cookie, 10.0, 10.2), None);
        assert_eq!(offset(&reply(&cookie, real)[..40], &cookie, 10.0, 10.2), None);
        let mut unsynchronised = reply(&cookie, real);
        unsynchronised[0] |= 0xC0;
        assert_eq!(offset(&unsynchronised, &cookie, 10.0, 10.2), None);
        let mut refused = reply(&cookie, real);
        refused[1] = 0;
        assert_eq!(offset(&refused, &cookie, 10.0, 10.2), None);
        // после 2036 года счётчик NTP начинается заново
        let later = 2_100_000_000.0;
        assert!((offset(&reply(&cookie, later), &cookie, later, later).unwrap()).abs() < 1e-3);
    }

    #[test]
    fn timestamp_plausibility_rejects_pre_2026_clock() {
        let parse = |s: &str| s.parse::<jiff::Timestamp>().unwrap();
        assert!(!is_timestamp_set(parse("1970-01-01T00:00:11Z")));
        assert!(!is_timestamp_set(parse("2025-12-31T23:59:59Z")));
        assert!(is_timestamp_set(parse("2026-01-01T00:00:00Z")));
        assert!(is_timestamp_set(parse("2026-12-29T19:09:07Z")));
    }
}
