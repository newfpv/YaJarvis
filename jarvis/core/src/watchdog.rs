//! Сторож: перезапускает только сам jarvisd, если пропал микрофон или зависла панель.
//! Работает под jarvis-supervisor (он и поднимает ядро заново). Алису, platformd и launcher не трогает:
//! их перезапуск — отдельное правило (alice::watch_mic, не больше раза за загрузку).
//! Без циклов: микрофон должен был раньше работать в этом запуске, между перезапусками не меньше
//! получаса и не больше трёх за загрузку. По умолчанию выключен: включается в панели (настройка `watchdog`).

use crate::web::App;
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_secs(20);
/// Подряд неотвеченных проверок панели (около двух минут).
const PANEL_FAILS: u32 = 5;
const MIC_LOST: u64 = 180;
const MIN_GAP: u64 = 30 * 60;
const MAX_PER_BOOT: usize = 3;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mic {
    Online,
    Offline,
    /// Выключен человеком или звук идёт из другого источника. Режим «Без Алисы» сюда не входит: в нём звук слушает
    /// только Джарвис, и пропавший микрофон там такая же поломка.
    Excused,
}

#[derive(Default)]
struct Watch {
    panel_fails: u32,
    mic_seen: bool,
    mic_lost_at: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
    Panel,
    Mic,
}

impl Watch {
    /// `panel` — ответила ли панель (None: ещё не открыта), `now` — секунды от загрузки колонки.
    fn step(&mut self, now: u64, panel: Option<bool>, mic: Mic) -> Option<Fault> {
        match panel {
            Some(false) => self.panel_fails += 1,
            _ => self.panel_fails = 0,
        }
        match mic {
            Mic::Online => (self.mic_seen, self.mic_lost_at) = (true, None),
            Mic::Excused => self.mic_lost_at = None,
            Mic::Offline if self.mic_seen => {
                self.mic_lost_at.get_or_insert(now);
            }
            Mic::Offline => {}
        }
        if self.panel_fails >= PANEL_FAILS {
            return Some(Fault::Panel);
        }
        self.mic_lost_at.filter(|at| now.saturating_sub(*at) >= MIC_LOST).map(|_| Fault::Mic)
    }
}

/// Можно ли перезапускаться: `history` — когда (в секундах от загрузки) это уже делали.
fn allowed(history: &[u64], now: u64) -> bool {
    history.len() < MAX_PER_BOOT && history.iter().all(|at| now.saturating_sub(*at) >= MIN_GAP)
}

fn history(path: &Path) -> Vec<u64> {
    std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| l.trim().parse().ok()).collect()
}

/// Отвечает ли панель хоть чем-нибудь по HTTP.
fn answers(addr: SocketAddr, limit: Duration) -> bool {
    let attempt = || -> std::io::Result<bool> {
        let mut s = TcpStream::connect_timeout(&addr, limit)?;
        s.set_read_timeout(Some(limit))?;
        s.set_write_timeout(Some(limit))?;
        s.write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")?;
        let mut head = [0u8; 5];
        s.read_exact(&mut head)?;
        Ok(&head == b"HTTP/")
    };
    attempt().unwrap_or(false)
}

/// Секунды от загрузки колонки; не зависят от перевода часов.
fn uptime(fallback: Instant) -> u64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split('.').next()?.parse().ok())
        .unwrap_or_else(|| fallback.elapsed().as_secs())
}

/// Занята ли колонка. Отдельный поток и предел ожидания: при зависании ядра сторож не должен встать вместе с ним.
fn busy(app: &App, alarm_only: bool) -> bool {
    let (tx, rx) = mpsc::channel();
    let app = app.clone();
    std::thread::spawn(move || {
        let _ = tx.send(
            app.timers.is_ringing() || (!alarm_only && (app.engine.talking() || app.engine.music.playing())),
        );
    });
    rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false)
}

fn mic_state(app: &App) -> Mic {
    let mic = &app.engine.mic;
    if mic.online() {
        Mic::Online
    } else if mic.is_muted()
        || mic.is_external_override()
        || app.data_dir.join("no-mic").exists()
    {
        Mic::Excused
    } else {
        Mic::Offline
    }
}

/// Есть ли кому поднять ядро обратно.
pub(crate) fn supervised() -> bool {
    std::env::var_os("JARVIS_READY_PATH").is_some()
}

pub(crate) fn restart() -> ! {
    // Сначала по-хорошему: обработчик SIGTERM остановит плагины. Если ядро зависло — выходим сами.
    #[cfg(unix)]
    unsafe {
        libc::raise(libc::SIGTERM);
    }
    std::thread::sleep(Duration::from_secs(10));
    std::process::exit(1);
}

pub fn spawn(app: &App) {
    // Без супервизора некому поднять ядро обратно.
    let Some(ready) = std::env::var_os("JARVIS_READY_PATH") else { return };
    let Some(runtime) = PathBuf::from(ready).parent().map(Path::to_path_buf) else { return };
    let app = app.clone();
    let _ = std::thread::Builder::new().name("watchdog".into()).spawn(move || {
        let mut watch = Watch::default();
        let started = Instant::now();
        let marks = runtime.join("watchdog");
        let mut refused = false;
        loop {
            std::thread::sleep(PERIOD);
            if !app.store.with(|s| s.watchdog) {
                watch = Watch::default();
                continue;
            }
            let panel = std::fs::read_to_string(runtime.join("port"))
                .ok()
                .and_then(|s| s.trim().parse::<u16>().ok())
                .map(|port| answers(SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_secs(8)));
            let now = uptime(started);
            let Some(fault) = watch.step(now, panel, mic_state(&app)) else {
                refused = false;
                continue;
            };
            let what = match fault {
                Fault::Panel => "панель не отвечает",
                Fault::Mic => "пропал микрофон",
            };
            // Перезапуск не должен обрывать будильник, а из-за микрофона — и разговор с музыкой.
            if busy(&app, fault == Fault::Panel) {
                continue;
            }
            let mut done = history(&marks);
            if !allowed(&done, now) {
                if !std::mem::replace(&mut refused, true) {
                    log::warn!("сторож: {what}, но недавно уже перезапускал — не повторяю");
                }
                continue;
            }
            done.push(now);
            let text: String = done.iter().map(|at| format!("{at}\n")).collect();
            // Не записалась отметка — не перезапускаемся: без неё возможен цикл.
            if std::fs::write(&marks, text).is_err() {
                continue;
            }
            log::warn!("сторож: {what} — перезапускаю jarvisd");
            restart();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hung_panel_is_reported_only_after_several_misses() {
        let mut w = Watch::default();
        assert_eq!(w.step(0, None, Mic::Online), None);
        for i in 1..PANEL_FAILS as u64 {
            assert_eq!(w.step(i * 20, Some(false), Mic::Online), None);
        }
        assert_eq!(w.step(200, Some(true), Mic::Online), None);
        for i in 1..PANEL_FAILS as u64 {
            assert_eq!(w.step(200 + i * 20, Some(false), Mic::Online), None);
        }
        assert_eq!(w.step(320, Some(false), Mic::Online), Some(Fault::Panel));
    }

    #[test]
    fn mic_must_have_worked_and_stay_lost() {
        let mut w = Watch::default();
        for t in 0..20 {
            assert_eq!(w.step(t * 60, Some(true), Mic::Offline), None, "не работал с запуска — это не наша поломка");
        }
        w.step(2000, Some(true), Mic::Online);
        assert_eq!(w.step(2020, Some(true), Mic::Offline), None);
        assert_eq!(w.step(2100, Some(true), Mic::Excused), None);
        assert_eq!(w.step(2300, Some(true), Mic::Offline), None, "после выключения отсчёт заново");
        assert_eq!(w.step(2300 + MIC_LOST, Some(true), Mic::Offline), Some(Fault::Mic));
    }

    #[test]
    fn restarts_are_spaced_and_limited() {
        assert!(allowed(&[], 100));
        assert!(!allowed(&[100], 100 + MIN_GAP - 1));
        assert!(allowed(&[100], 100 + MIN_GAP));
        assert!(!allowed(&[100, 5000, 9000], 90_000));
    }

    #[test]
    fn silent_server_counts_as_hung() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // соединение принимает ядро системы, но ответа нет
        assert!(!answers(addr, Duration::from_millis(200)));
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut buf = [0u8; 256];
                if stream.read(&mut buf).is_ok_and(|n| n > 0) {
                    let _ = stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\n\r\n");
                }
            }
        });
        assert!(answers(addr, Duration::from_secs(2)));
        drop(server);
    }
}
