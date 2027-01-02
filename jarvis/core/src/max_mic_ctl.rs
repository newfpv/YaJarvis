//! Управление арендой `QUIET` на прослойке микрофона Станции Макс (`@jarvis-mic-tee`).
//!
//! Во время активного разговора Джарвис периодически продлевает тишину для Алисы
//! (`QUIET 2500` примерно раз в 0,9 с), а по окончании сразу возвращает звук (`QUIET 0`).
//! Если `jarvisd` аварийно завершится, прослойка сама вернёт микрофон Алисе не позже чем через 3 с.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

/// Сюда прослойка шлёт три дорожки одной пачкой: очищенную, сырую и свой звук колонки.
pub const NEAR_SOCKET: &str = "/tmp/jarvisd/near_mic.sock";

const QUIET_MS: u32 = 2500;
const REFRESH_EVERY: Duration = Duration::from_millis(900);
#[cfg(any(target_os = "linux", target_os = "android"))]
const CTL_NAME: &[u8] = b"jarvis-mic-tee";

#[derive(Default)]
struct Lease {
    active: bool,
    last_sent: Option<Instant>,
}

impl Lease {
    fn decide(&mut self, want: bool, now: Instant) -> Option<&'static str> {
        if want {
            let due = !self.active
                || self
                    .last_sent
                    .is_none_or(|t| now.saturating_duration_since(t) >= REFRESH_EVERY);
            if due {
                self.active = true;
                self.last_sent = Some(now);
                return Some("QUIET 2500");
            }
            None
        } else if self.active {
            self.active = false;
            self.last_sent = Some(now);
            Some("QUIET 0")
        } else {
            None
        }
    }
}

static LEASE: Mutex<Lease> = Mutex::new(Lease {
    active: false,
    last_sent: None,
});

#[cfg(any(target_os = "linux", target_os = "android"))]
fn send_ctl(cmd: &str) {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixDatagram;
    use std::sync::OnceLock;

    static SOCK: OnceLock<Option<UnixDatagram>> = OnceLock::new();
    let Some(sock) = SOCK
        .get_or_init(|| {
            let s = UnixDatagram::unbound().ok()?;
            let _ = s.set_nonblocking(true);
            Some(s)
        })
        .as_ref()
    else {
        return;
    };

    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    addr.sun_path[0] = 0;
    for (dst, &b) in addr.sun_path[1..].iter_mut().zip(CTL_NAME) {
        *dst = b as libc::c_char;
    }
    let addr_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + 1 + CTL_NAME.len())
        as libc::socklen_t;
    let bytes = cmd.as_bytes();
    unsafe {
        let _ = libc::sendto(
            sock.as_raw_fd(),
            bytes.as_ptr().cast(),
            bytes.len(),
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            (&addr as *const libc::sockaddr_un).cast(),
            addr_len,
        );
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn send_ctl(_cmd: &str) {}

/// Обновляет аренду тишины для Алисы. На не-Макс колонках ничего не делает.
pub fn sync_quiet(active: bool) {
    if crate::hardware::station_model().id != "max" {
        return;
    }
    let cmd = LEASE.lock().unwrap().decide(active, Instant::now());
    if let Some(cmd) = cmd {
        send_ctl(cmd);
    }
}

/// Немедленно снимает аренду тишины (при выходе из `jarvisd`).
pub fn release() {
    if crate::hardware::station_model().id != "max" {
        return;
    }
    let _ = QUIET_MS;
    let mut lease = LEASE.lock().unwrap();
    if lease.active {
        lease.active = false;
        lease.last_sent = Some(Instant::now());
        send_ctl("QUIET 0");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_sends_quiet_refreshes_and_releases_immediately() {
        let mut lease = Lease::default();
        let t0 = Instant::now();
        assert_eq!(lease.decide(false, t0), None);
        assert_eq!(lease.decide(true, t0), Some("QUIET 2500"));
        assert_eq!(lease.decide(true, t0 + Duration::from_millis(200)), None);
        assert_eq!(lease.decide(true, t0 + Duration::from_millis(899)), None);
        assert_eq!(lease.decide(true, t0 + Duration::from_millis(900)), Some("QUIET 2500"));
        assert_eq!(lease.decide(false, t0 + Duration::from_millis(950)), Some("QUIET 0"));
        assert_eq!(lease.decide(false, t0 + Duration::from_millis(1200)), None);
        assert_eq!(lease.decide(true, t0 + Duration::from_millis(1300)), Some("QUIET 2500"));
    }
}
