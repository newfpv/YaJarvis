//! Telink zbhci поверх UART: так прошивка Яндекса говорит со своим Zigbee-модулем (Telink B91, /dev/ttyS2 на Миди, /dev/ttyS3 на Станции 2).
//! Кадр: 0x55 | тип BE16 | длина BE16 | crc8 (xor заголовка и данных) | данные | 0xAA.
//! На каждую команду модуль отвечает подтверждением 0x8000 [тип BE16][статус][0], потом — ответом и событиями.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub const ACK: u16 = 0x8000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: u16,
    pub data: Vec<u8>,
}

pub fn encode(kind: u16, data: &[u8]) -> Vec<u8> {
    let len = data.len() as u16;
    let head = [(kind >> 8) as u8, kind as u8, (len >> 8) as u8, len as u8];
    let crc = head.iter().chain(data).fold(0u8, |c, b| c ^ b);
    let mut out = Vec::with_capacity(data.len() + 7);
    out.push(0x55);
    out.extend_from_slice(&head);
    out.push(crc);
    out.extend_from_slice(data);
    out.push(0xAA);
    out
}

/// Собирает кадры из потока байт: мусор между кадрами и кадры с плохой суммой выбрасываются.
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Frame> {
        self.buf.extend_from_slice(bytes);
        let mut out = vec![];
        loop {
            let Some(start) = self.buf.iter().position(|&b| b == 0x55) else {
                self.buf.clear();
                break;
            };
            if start > 0 {
                self.buf.drain(..start);
            }
            if self.buf.len() < 6 {
                break;
            }
            let len = u16::from_be_bytes([self.buf[3], self.buf[4]]) as usize;
            if len > 512 {
                self.buf.drain(..1);
                continue;
            }
            if self.buf.len() < len + 7 {
                break;
            }
            let crc = self.buf[1..5].iter().chain(&self.buf[6..6 + len]).fold(0u8, |c, b| c ^ b);
            if self.buf[6 + len] != 0xAA || crc != self.buf[5] {
                self.buf.drain(..1);
                continue;
            }
            out.push(Frame { kind: u16::from_be_bytes([self.buf[1], self.buf[2]]), data: self.buf[6..6 + len].to_vec() });
            self.buf.drain(..len + 7);
        }
        out
    }
}

pub trait Port: Send + Sync {
    fn write_all(&self, bytes: &[u8]) -> std::io::Result<()>;
    /// Читает, сколько пришло; Ok(0) — тишина (тайм-аут чтения).
    fn read(&self, buf: &mut [u8]) -> std::io::Result<usize>;
}

type Waiter = (u64, Box<dyn Fn(&Frame) -> bool + Send>, mpsc::Sender<Frame>);

/// Двусторонний канал к модулю: одна команда за раз, ответы ждём по типу кадра, остальное — события.
pub struct Hci {
    port: Arc<dyn Port>,
    waiters: Mutex<Vec<Waiter>>,
    events: Mutex<VecDeque<Frame>>,
    event_cv: Condvar,
    send_lock: Mutex<()>,
    stop: AtomicBool,
    seq: std::sync::atomic::AtomicU64,
}

impl Hci {
    pub fn start(port: Arc<dyn Port>) -> Arc<Self> {
        let hci = Arc::new(Self {
            port,
            waiters: Mutex::new(vec![]),
            events: Mutex::new(VecDeque::new()),
            event_cv: Condvar::new(),
            send_lock: Mutex::new(()),
            stop: AtomicBool::new(false),
            seq: Default::default(),
        });
        let w = Arc::downgrade(&hci);
        std::thread::Builder::new()
            .name("zigbee-rx".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut dec = Decoder::default();
                let mut buf = [0u8; 256];
                loop {
                    let Some(h) = w.upgrade() else { return };
                    if h.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    match h.port.read(&mut buf) {
                        Ok(0) => {}
                        Ok(n) => {
                            for f in dec.push(&buf[..n]) {
                                h.deliver(f);
                            }
                        }
                        Err(e) => {
                            log::warn!("zigbee: чтение порта: {e}");
                            drop(h);
                            std::thread::sleep(Duration::from_millis(500));
                        }
                    }
                }
            })
            .ok();
        hci
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.event_cv.notify_all();
    }

    fn deliver(&self, f: Frame) {
        if f.kind == 0x9008 {
            return; // обёртка Thread RCP — нам не нужна
        }
        {
            let mut ws = self.waiters.lock().unwrap();
            if let Some(i) = ws.iter().position(|(_, m, _)| m(&f)) {
                let (_, _, tx) = ws.remove(i);
                let _ = tx.send(f);
                return;
            }
        }
        if f.kind == ACK {
            return;
        }
        let mut q = self.events.lock().unwrap();
        if q.len() > 256 {
            q.pop_front();
        }
        q.push_back(f);
        self.event_cv.notify_one();
    }

    /// Следующее событие модуля (не ответ на нашу команду).
    pub fn next_event(&self, timeout: Duration) -> Option<Frame> {
        let q = self.events.lock().unwrap();
        let (mut q, _) = self.event_cv.wait_timeout_while(q, timeout, |q| q.is_empty() && !self.stop.load(Ordering::Relaxed)).unwrap();
        q.pop_front()
    }

    fn expect(&self, ids: &mut Vec<u64>, m: impl Fn(&Frame) -> bool + Send + 'static) -> mpsc::Receiver<Frame> {
        let (tx, rx) = mpsc::channel();
        let id = self.seq.fetch_add(1, Ordering::Relaxed);
        ids.push(id);
        self.waiters.lock().unwrap().push((id, Box::new(m), tx));
        rx
    }

    /// Команда с подтверждением. Если задан `reply`, ждём ещё и ответ этого типа (с фильтром).
    pub fn request(
        &self,
        kind: u16,
        data: &[u8],
        reply: Option<(u16, Box<dyn Fn(&[u8]) -> bool + Send>)>,
        timeout: Duration,
    ) -> Result<Option<Frame>, String> {
        let _g = self.send_lock.lock().unwrap();
        let mut ids = vec![];
        let ack = self.expect(&mut ids, move |f| f.kind == ACK && f.data.len() >= 3 && u16::from_be_bytes([f.data[0], f.data[1]]) == kind);
        let rsp = reply.map(|(k, filt)| self.expect(&mut ids, move |f| f.kind == k && filt(&f.data)));
        if let Err(e) = self.port.write_all(&encode(kind, data)) {
            self.waiters.lock().unwrap().retain(|(id, _, _)| !ids.contains(id));
            return Err(format!("порт Zigbee: {e}"));
        }
        let deadline = Instant::now() + timeout;
        let a = ack.recv_timeout(Duration::from_secs(3).min(timeout));
        let out = match a {
            Err(_) => Err(format!("модуль Zigbee не ответил на команду {kind:#06x}")),
            Ok(a) if a.data[2] != 0 => Err(format!("модуль Zigbee отклонил команду {kind:#06x} (статус {:#04x})", a.data[2])),
            Ok(_) => match rsp {
                None => Ok(None),
                Some(rx) => rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map(Some)
                    .map_err(|_| format!("нет ответа на команду {kind:#06x}")),
            },
        };
        self.waiters.lock().unwrap().retain(|(id, _, _)| !ids.contains(id));
        out
    }
}

#[cfg(unix)]
pub mod serial {
    use super::Port;
    use std::{
        fs::{File, OpenOptions},
        io::{Read, Write},
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    };

    pub struct Serial {
        rd: File,
        wr: std::sync::Mutex<File>,
    }

    impl Serial {
        /// `flow` — модуль подключён с линиями RTS/CTS.
        pub fn open(path: &str, flow: bool) -> std::io::Result<Self> {
            let f = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(path)?;
            unsafe {
                let fd = f.as_raw_fd();
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(fd, &mut t) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::cfmakeraw(&mut t);
                libc::cfsetispeed(&mut t, libc::B115200);
                libc::cfsetospeed(&mut t, libc::B115200);
                t.c_cflag |= libc::CLOCAL | libc::CREAD;
                t.c_cflag &= !(libc::CRTSCTS | libc::CSTOPB | libc::PARENB);
                if flow {
                    t.c_cflag |= libc::CRTSCTS;
                }
                t.c_cc[libc::VMIN] = 0;
                t.c_cc[libc::VTIME] = 2;
                if libc::tcsetattr(fd, libc::TCSANOW, &t) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::tcflush(fd, libc::TCIOFLUSH);
            }
            let wr = f.try_clone()?;
            Ok(Self { rd: f, wr: std::sync::Mutex::new(wr) })
        }
    }

    impl Port for Serial {
        fn write_all(&self, bytes: &[u8]) -> std::io::Result<()> {
            let mut w = self.wr.lock().unwrap();
            w.write_all(bytes)?;
            w.flush()
        }
        fn read(&self, buf: &mut [u8]) -> std::io::Result<usize> {
            (&self.rd).read(buf)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn encodes_like_the_firmware() {
        assert_eq!(encode(0x0045, &[]), hex("550045000045aa"));
        assert_eq!(encode(0x0034, &hex("fffc0a00")), hex("550034000439fffc0a00aa"));
    }

    #[test]
    fn decodes_live_capture_with_noise() {
        let mut d = Decoder::default();
        let mut s = hex("0012");
        s.extend(hex("55890700048a00000000aa"));
        s.extend(hex("5580000004c100450000aa"));
        s.extend(hex("55804500172c008f018fffec34e2fffe0f63640000ec34e2"));
        let first = d.push(&s);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].kind, 0x8907);
        assert_eq!(first[1], Frame { kind: ACK, data: hex("00450000") });
        let rest = d.push(&hex("fffe0f6364aa"));
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].kind, 0x8045);
        assert_eq!(rest[0].data.len(), 23);
    }

    #[test]
    fn drops_bad_crc() {
        let mut d = Decoder::default();
        assert!(d.push(&hex("5589070004ff00000000aa")).is_empty());
        assert_eq!(d.push(&hex("55890700048a00000000aa")).len(), 1);
    }
}
