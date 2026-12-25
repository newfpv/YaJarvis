//! Адаптер ASH/EZSP для встроенного координатора Станции 2.
use super::{Coordinator, Endpoint, Event, Incoming, NetInfo, PollKind, Sink, zcl};
use jarvis_station2_ezsp::session::{Session, Update};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak, atomic::Ordering, mpsc};
use std::time::{Duration, Instant};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};

pub(super) const TTY: &str = "/dev/ttyS3";
const MARKER: &str = "/data/opt/jarvisd/no-alice";

pub(super) struct Port {
    file: fs::File,
    saved: libc::termios,
}

#[cfg(target_os = "linux")]
impl Port {
    fn open() -> Result<Self, String> {
        use std::os::{
            fd::AsRawFd,
            unix::fs::{FileTypeExt, OpenOptionsExt},
        };
        if !Path::new(MARKER).is_file()
            || !fs::symlink_metadata(TTY).is_ok_and(|m| m.file_type().is_char_device())
        {
            return Err("Для Zigbee нужен режим без Алисы и свободный ttyS3".into());
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
            .open(TTY)
            .map_err(|e| format!("ttyS3: {e}"))?;
        let fd = file.as_raw_fd();
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("ttyS3 занят".into());
        }
        // Quasar не использует нашу блокировку. Проверяем владельцев до изменения termios.
        for entry in fs::read_dir("/proc").map_err(|_| "Недоступен список процессов")?
        {
            let process = entry.map_err(|_| "Ошибка чтения /proc")?;
            let Ok(pid) = process.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if fs::read_to_string(process.path().join("comm")).is_ok_and(|s| s.trim() == "maind") {
                return Err("Модулем Zigbee пользуется Алиса".into());
            }
            let handles = match fs::read_dir(process.path().join("fd")) {
                Ok(dir) => dir,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err("Не удалось проверить владельцев ttyS3".into()),
            };
            for handle in handles.flatten() {
                if pid == std::process::id()
                    && handle.file_name().to_string_lossy() == fd.to_string()
                {
                    continue;
                }
                if fs::read_link(handle.path()).is_ok_and(|p| p == Path::new(TTY)) {
                    return Err("ttyS3 занят другим процессом".into());
                }
            }
        }
        let mut saved = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
            return Err("Не удалось прочитать параметры ttyS3".into());
        }
        let mut t = saved;
        unsafe { libc::cfmakeraw(&mut t) };
        t.c_cflag &= !(libc::CSIZE | libc::PARENB | libc::CSTOPB | libc::HUPCL);
        t.c_cflag |= libc::CS8 | libc::CLOCAL | libc::CREAD | libc::CRTSCTS;
        t.c_iflag &= !(libc::IXON | libc::IXOFF | libc::IXANY);
        t.c_cc[libc::VMIN] = 0;
        t.c_cc[libc::VTIME] = 0;
        if unsafe { libc::cfsetspeed(&mut t, libc::B115200) } != 0
            || unsafe { libc::tcsetattr(fd, libc::TCSANOW, &t) } != 0
        {
            return Err("Не удалось настроить ttyS3".into());
        }
        Ok(Self { file, saved })
    }
}
#[cfg(not(target_os = "linux"))]
impl Port {
    fn open() -> Result<Self, String> {
        Err("Нужна Станция 2 с Linux".into())
    }
}
impl Drop for Port {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        unsafe {
            libc::tcsetattr(self.file.as_raw_fd(), libc::TCSANOW, &self.saved);
        }
    }
}
impl Port {
    fn wait(&self, events: i16, ms: i32) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        let mut fd = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events,
            revents: 0,
        };
        match unsafe { libc::poll(&mut fd, 1, ms) } {
            -1 => Err(io::Error::last_os_error()),
            0 => Ok(false),
            _ if fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 => {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            _ => Ok(true),
        }
    }
}
impl Read for Port {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.wait(libc::POLLIN, 30)? {
            self.file.read(b)
        } else {
            Ok(0)
        }
    }
}
impl Write for Port {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if !Path::new(MARKER).is_file() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if self.wait(libc::POLLOUT, 250)? {
            self.file.write(b)
        } else {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Job = Box<dyn FnOnce(&mut Session<Port>) + Send>;
const RETRY_SECONDS: [u64; 4] = [8, 25, 60, 120];

struct Poll {
    nwk: u16,
    retries: usize,
    due: Option<Instant>,
    wake_after: Instant,
}

#[derive(Default)]
struct PollQueue {
    devices: HashMap<String, Poll>,
    running: bool,
}

impl PollQueue {
    fn wake(&mut self, ieee: String, nwk: u16, now: Instant) {
        let poll = self.devices.entry(ieee).or_insert(Poll {
            nwk,
            retries: 0,
            due: Some(now),
            wake_after: now,
        });
        if now >= poll.wake_after {
            poll.due = Some(now);
        }
    }

    fn next(&mut self, now: Instant) -> Option<(String, u16, usize)> {
        if self.running {
            return None;
        }
        let (id, poll) = self
            .devices
            .iter()
            .filter(|(_, p)| p.due.is_some_and(|t| t <= now))
            .min_by_key(|(_, p)| p.due)?;
        self.running = true;
        Some((id.clone(), poll.nwk, poll.retries))
    }

    fn finish(&mut self, id: &str, nwk: u16, now: Instant, pending: bool) {
        self.running = false;
        let Some(poll) = self.devices.get_mut(id).filter(|p| p.nwk == nwk) else {
            return;
        };
        if !pending {
            self.devices.remove(id);
            return;
        }
        poll.due = RETRY_SECONDS
            .get(poll.retries)
            .map(|&s| now + Duration::from_secs(s));
        poll.retries += 1;
        // После серии тайм-аутов опрос возобновляет только сообщение устройства.
        poll.wake_after = now + Duration::from_secs(if poll.due.is_some() { 2 } else { 120 });
    }
}

pub(super) struct Radio {
    jobs: mpsc::SyncSender<Job>,
    released: tokio::sync::watch::Receiver<bool>,
    polls: Mutex<PollQueue>,
    // Короткий адрес действителен только в текущем сеансе.
    addresses: Mutex<HashMap<u16, u64>>,
}

impl Radio {
    pub(super) fn schedule(&self, ieee: String, nwk: u16) {
        self.polls.lock().unwrap().wake(ieee, nwk, Instant::now());
    }

    pub(super) fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Session<Port>) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.dispatch(Duration::from_secs(3), f)
    }

    pub(super) fn permit(
        &self,
        seconds: u8,
        target: Option<super::RetryTarget>,
    ) -> Result<(), String> {
        let queue_limit = if seconds == 0 { 14 } else { 3 };
        self.dispatch(Duration::from_secs(queue_limit), move |s| match target {
            None => s.permit(seconds),
            Some(super::RetryTarget::Device(id)) => s.permit_for(seconds, Some(id)),
            Some(super::RetryTarget::Fingerprint(expected)) => {
                s.retry_matching(seconds, move |id| {
                    use sha2::{Digest, Sha256};
                    format!("{:x}", Sha256::digest(format!("zb:{id:016x}").as_bytes())) == expected
                })
            }
        })
    }

    fn dispatch<T: Send + 'static>(
        &self,
        limit: Duration,
        f: impl FnOnce(&mut Session<Port>) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let (tx, rx) = mpsc::channel();
        let start = Instant::now();
        self.jobs
            .try_send(Box::new(move |s| {
                if start.elapsed() < limit {
                    let _ = tx.send(f(s));
                }
            }))
            .map_err(|_| "Координатор Zigbee недоступен или занят")?;
        rx.recv_timeout(Duration::from_secs(20))
            .map_err(|_| "Координатор не ответил")?
    }

    pub(super) fn verify(&self, nwk: u16, ieee: &str) -> Result<(), String> {
        if self.resolve(nwk)? != ieee {
            return Err("Изменился адрес устройства Zigbee".into());
        }
        Ok(())
    }

    pub(super) fn forget(&self, ieee: u64) {
        self.addresses.lock().unwrap().retain(|_, v| *v != ieee);
        self.polls
            .lock()
            .unwrap()
            .devices
            .remove(&format!("{ieee:016x}"));
    }

    fn resolve(&self, nwk: u16) -> Result<String, String> {
        let known = self.addresses.lock().unwrap().get(&nwk).copied();
        let ieee = match known {
            Some(ieee) => ieee,
            None => self.call(move |s| s.identify(nwk))?,
        };
        self.remember(nwk, ieee)
    }

    fn remember(&self, nwk: u16, ieee: u64) -> Result<String, String> {
        if !(1..0xfff8).contains(&nwk) || matches!(ieee, 0 | u64::MAX) {
            return Err("Некорректный адрес Zigbee".into());
        }
        let mut addresses = self.addresses.lock().unwrap();
        if addresses.get(&nwk) != Some(&ieee) {
            let id = format!("{ieee:016x}");
            // Сохраняем задания для текущей пары IEEE/NWK и для остальных устройств.
            self.polls.lock().unwrap().devices.retain(|key, p| {
                if key == &id {
                    p.nwk == nwk
                } else {
                    p.nwk != nwk
                }
            });
            addresses.retain(|_, old| *old != ieee);
            addresses.insert(nwk, ieee);
        }
        Ok(format!("{ieee:016x}"))
    }
}

pub(super) fn open(sink: Weak<dyn Sink>) -> Result<Arc<Coordinator>, String> {
    let mut session = Session::resume_or_form(Port::open()?)?;
    let (jobs, rx) = mpsc::sync_channel::<Job>(16);
    let (events, updates) = mpsc::sync_channel(128);
    let (release, released) = tokio::sync::watch::channel(false);
    let info = NetInfo {
        formed: true,
        channel: session.channel,
        ieee: session.ieee.to_be_bytes(),
        ..Default::default()
    };
    let c = Coordinator::new(
        super::Radio::Station2(Radio {
            jobs,
            released,
            addresses: Mutex::default(),
            polls: Mutex::default(),
        }),
        sink,
        info,
    );
    // Обработчик ZCL может сам отправить запрос. Он не должен блокировать ASH.
    let weak = Arc::downgrade(&c);
    std::thread::Builder::new()
        .name("zigbee-events".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            loop {
                let update = updates.recv_timeout(Duration::from_millis(500));
                let Some(c) = weak.upgrade() else { break };
                if c.stop.load(Ordering::Acquire) {
                    break;
                }
                match update {
                    Ok(update) => c.on_ezsp(update),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                c.poll_due();
            }
        })
        .map_err(|e| e.to_string())?;
    let weak = Arc::downgrade(&c);
    std::thread::Builder::new()
        .name("zigbee-ezsp".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut checked = Instant::now();
            let reason = loop {
                if weak
                    .upgrade()
                    .is_none_or(|c| c.stop.load(Ordering::Acquire))
                {
                    break "Завершение работы".to_string();
                }
                if checked.elapsed() >= Duration::from_secs(1) {
                    if !Path::new(MARKER).is_file() || super::alice_owns_radio() {
                        break "Порт возвращён Алисе".to_string();
                    }
                    checked = Instant::now();
                }
                if let Ok(job) = rx.try_recv() {
                    job(&mut session)
                }
                if session.failed() {
                    break "Сеанс EZSP завершён".to_string();
                }
                if let Err(e) = session.poll() {
                    break e;
                }
                while let Some(ev) = session.next_update() {
                    let _ = events.try_send(ev);
                }
            };
            // Не отправляем команды, если порт уже перешёл к другому процессу.
            if !super::alice_owns_radio()
                && let Err(e) = session.close_joining()
            {
                log::warn!("zigbee: не удалось завершить сопряжение: {e}");
            }
            drop(session);
            drop(rx);
            let _ = release.send(true);
            if let Some(c) = weak.upgrade() {
                c.stop.store(true, Ordering::Release);
                c.info.lock().unwrap().formed = false;
                *c.permit_until.lock().unwrap() = None;
                c.log(&format!("Zigbee остановлен. {reason}"));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(c)
}

impl Coordinator {
    pub(in crate::home) async fn stop_station2(&self) {
        let super::Radio::Station2(radio) = &self.radio else {
            return;
        };
        let mut released = radio.released.clone();
        self.shutdown();
        // Служба даёт процессу пять секунд на обработку SIGTERM.
        let wait = released.wait_for(|done| *done);
        if !matches!(
            tokio::time::timeout(Duration::from_secs(4), wait).await,
            Ok(Ok(_))
        ) {
            log::warn!("zigbee: освобождение порта не подтверждено");
        }
    }

    // Запросы ZCL ожидают ответа в отдельном потоке, чтобы не блокировать обработку событий.
    fn poll_due(self: &Arc<Self>) {
        let super::Radio::Station2(radio) = &self.radio else {
            return;
        };
        let next = radio.polls.lock().unwrap().next(Instant::now());
        let Some((id, nwk, attempts)) = next else {
            return;
        };
        let c = self.clone();
        let ieee = id.clone();
        let started = std::thread::Builder::new()
            .name("zigbee-interview".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let super::Radio::Station2(radio) = &c.radio else {
                    return;
                };
                let pending = c.poll_device(&ieee, nwk, attempts);
                radio
                    .polls
                    .lock()
                    .unwrap()
                    .finish(&ieee, nwk, Instant::now(), pending);
            });
        if let Err(e) = started {
            radio
                .polls
                .lock()
                .unwrap()
                .finish(&id, nwk, Instant::now(), true);
            log::warn!("zigbee: не удалось запустить опрос: {e}");
        }
    }

    fn poll_device(self: &Arc<Self>, ieee: &str, nwk: u16, attempts: usize) -> bool {
        let Some(sink) = self.sink.upgrade() else {
            return false;
        };
        let Some((addr, endpoints, _)) = sink.lookup_ieee(ieee) else {
            return false;
        };
        if addr != nwk || self.stop.load(Ordering::Acquire) {
            return false;
        }
        let paired = self.paired.lock().unwrap().contains(ieee);
        let kind = if paired {
            Some(PollKind::Interview)
        } else {
            sink.poll_kind(ieee, nwk)
        };
        match kind {
            Some(PollKind::Interview) => {
                if let Err(e) = self.interview(ieee, nwk) {
                    log::debug!("zigbee: опрос {nwk:04x}: {e}");
                    if attempts > 0 && self.verify(nwk, ieee).is_ok() {
                        let _ = self.read_device(nwk, &endpoints);
                    }
                }
            }
            Some(PollKind::Readings) => {
                if self.verify(nwk, ieee).is_ok() {
                    self.refresh(nwk, &endpoints);
                }
            }
            None => return false,
        }
        sink.poll_kind(ieee, nwk).is_some() || self.paired.lock().unwrap().contains(ieee)
    }

    /// Чтение состояния. Если ZDO не ответил, сначала запрашиваем
    /// модель на стандартной конечной точке, не меняя привязок.
    pub(in crate::home) fn read_device(
        &self,
        nwk: u16,
        endpoints: &[Endpoint],
    ) -> Result<(), String> {
        use super::{Attr, cluster};
        let ep = endpoints
            .iter()
            .find(|e| e.inputs.contains(&cluster::BASIC))
            .map_or(1, |e| e.id);
        let basic = self
            .zcl(
                nwk,
                ep,
                cluster::BASIC,
                false,
                None,
                0,
                &zcl::read_attrs(&[4, 5]),
                true,
            )?
            .ok_or("Нет ответа Basic")?;
        let (header, bytes) = zcl::parse(&basic).ok_or("Неверный ответ Basic")?;
        if header.cmd != 1 || !header.from_server || header.specific {
            return Err("Неожиданный ответ Basic".into());
        }
        let climate = zcl::parse_read_rsp(bytes)
            .iter()
            .any(|(id, _, val)| *id == 5 && matches!(val, Attr::Text(model) if model == "TS0201"));
        if climate {
            for cl in [cluster::TEMPERATURE, cluster::HUMIDITY] {
                self.zcl(nwk, ep, cl, false, None, 0, &zcl::read_attrs(&[0]), false)?;
            }
        } else {
            self.refresh(nwk, endpoints);
        }
        Ok(())
    }

    fn on_ezsp(self: &Arc<Self>, ev: Update) {
        let super::Radio::Station2(radio) = &self.radio else {
            return;
        };
        match ev {
            Update::JoinStatus(status) => log::debug!("zigbee: EZSP {status}"),
            Update::Verified(ieee) => {
                let id = format!("{ieee:016x}");
                let nwk = radio
                    .addresses
                    .lock()
                    .unwrap()
                    .iter()
                    .find_map(|(&nwk, &addr)| (addr == ieee).then_some(nwk));
                if let Some(nwk) = nwk
                    && self.paired.lock().unwrap().contains(&id)
                {
                    self.log("Zigbee: ключ устройства подтверждён");
                    self.register(id, nwk, true);
                }
            }
            Update::Closed => *self.permit_until.lock().unwrap() = None,
            Update::Left(ieee) => {
                radio.forget(ieee);
                self.paired.lock().unwrap().remove(&format!("{ieee:016x}"));
                self.emit(Event::Left {
                    ieee: format!("{ieee:016x}"),
                })
            }
            Update::Announce { nwk, ieee, paired } => {
                if let Ok(id) = radio.remember(nwk, ieee) {
                    if paired && self.permit_left() > 0 {
                        self.log("Zigbee: центр доверия разрешил подключение");
                        self.paired.lock().unwrap().insert(id);
                    } else {
                        self.register(id, nwk, false);
                    }
                }
            }
            Update::Message(m) if m.profile == 0 => {
                if m.cluster == 0x13 && m.data.len() == 12 {
                    let nwk = u16::from_le_bytes([m.data[1], m.data[2]]);
                    let ieee = u64::from_le_bytes(m.data[3..11].try_into().unwrap());
                    if nwk == m.src
                        && let Ok(id) = radio.remember(nwk, ieee)
                    {
                        log::debug!("zigbee: Device_annce {nwk:04x}");
                        let configure = self.paired.lock().unwrap().contains(&id);
                        self.register(id, nwk, configure);
                    }
                }
            }
            Update::Message(m)
                if matches!(m.profile, 0x0104 | 0xc05e) && (1..0xfff8).contains(&m.src) =>
            {
                let Ok(ieee) = radio.resolve(m.src) else {
                    self.log("Zigbee не получил адрес устройства. Активируйте его ещё раз.");
                    return;
                };
                if self
                    .sink
                    .upgrade()
                    .and_then(|s| s.lookup_ieee(&ieee))
                    .is_none_or(|(addr, _, _)| addr != m.src)
                {
                    self.emit(Event::Joined {
                        ieee: ieee.clone(),
                        nwk: m.src,
                    });
                }
                let known = self.sink.upgrade().and_then(|s| s.lookup_nwk(m.src));
                if known
                    .as_ref()
                    .is_some_and(|(id, eps, _, _, _)| id == &ieee && eps.is_empty())
                    && let Some(ep) = observed_endpoint(m.src_ep, m.profile, m.cluster, &m.data)
                {
                    self.emit(Event::Info {
                        ieee: ieee.clone(),
                        manufacturer: None,
                        model: None,
                        endpoints: Some(vec![ep]),
                        zone_type: None,
                        interviewed: false,
                    });
                }
                self.on_message(Incoming {
                    src: m.src,
                    src_ep: m.src_ep,
                    dst_ep: m.dst_ep,
                    profile: m.profile,
                    cluster: m.cluster,
                    data: m.data,
                    lqi: Some(m.lqi),
                });
                self.interview_async(ieee, m.src, false);
            }
            _ => {}
        }
    }
}

// Для спящих устройств описание может не прийти. Первый отчёт уже
// подтверждает наличие входного кластера, команда клиента — выходного.
fn observed_endpoint(id: u8, profile: u16, cluster: u16, data: &[u8]) -> Option<Endpoint> {
    let (h, _) = zcl::parse(data)?;
    let mut ep = Endpoint {
        id,
        profile,
        ..Default::default()
    };
    if h.from_server {
        ep.inputs.push(cluster)
    } else if h.specific {
        ep.outputs.push(cluster)
    } else {
        return None;
    }
    Some(ep)
}

pub(super) fn active(data: &[u8]) -> Result<Vec<u8>, String> {
    let Some([count, eps @ ..]) = data.get(4..) else {
        return Err("Нет списка конечных точек".into());
    };
    if *count as usize != eps.len()
        || eps.is_empty()
        || !eps.iter().all(|ep| (1..=240).contains(ep))
    {
        return Err("Неверный список конечных точек".into());
    }
    Ok(eps.to_vec())
}

pub(super) fn descriptor(data: &[u8], ep: u8) -> Result<Endpoint, String> {
    let Some([len, desc @ ..]) = data.get(4..) else {
        return Err("Нет описания конечной точки".into());
    };
    if *len as usize != desc.len() || desc.len() < 8 || desc[0] != ep {
        return Err("Неверная длина описания".into());
    }
    let profile = u16::from_le_bytes([desc[1], desc[2]]);
    if profile == 0 || !super::known_profile(profile) {
        return Err("Неизвестный профиль Zigbee".into());
    }
    let mut list = &desc[6..];
    let mut clusters = || {
        let (&count, rest) = list.split_first()?;
        let (bytes, next) = rest.split_at_checked(usize::from(count) * 2)?;
        list = next;
        Some(
            bytes
                .chunks_exact(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect(),
        )
    };
    let inputs = clusters().ok_or("Неполный список входных кластеров")?;
    let outputs = clusters().ok_or("Неполный список выходных кластеров")?;
    if !list.is_empty() {
        return Err("Лишние данные в описании конечной точки".into());
    }
    Ok(Endpoint {
        id: ep,
        profile,
        device: u16::from_le_bytes([desc[3], desc[4]]),
        inputs,
        outputs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::{Home, Signal};
    use jarvis_station2_ezsp::session::Message;

    #[test]
    fn sleepy_device_retries_are_bounded_and_resume_on_activity() {
        let mut q = PollQueue::default();
        let mut now = Instant::now();
        q.wake("a".into(), 1, now);
        for (retry, delay) in RETRY_SECONDS.into_iter().enumerate() {
            assert_eq!(q.next(now), Some(("a".into(), 1, retry)));
            assert!(q.next(now).is_none());
            q.finish("a", 1, now, true);
            now += Duration::from_secs(delay);
            assert!(q.next(now - Duration::from_millis(1)).is_none());
        }
        assert!(q.next(now).is_some());
        q.finish("a", 1, now, true);
        now += Duration::from_secs(3600);
        assert!(q.next(now).is_none());
        q.wake("a".into(), 1, now);
        assert!(q.next(now).is_some());
        q.finish("a", 1, now, false);
        assert!(q.devices.is_empty());
    }

    #[test]
    fn wake_skips_backoff_without_duplicate_requests() {
        let mut q = PollQueue::default();
        let now = Instant::now();
        q.wake("a".into(), 1, now);
        assert!(q.next(now).is_some());
        q.finish("a", 1, now, true);
        q.wake("a".into(), 1, now);
        assert!(q.next(now).is_none());
        let awake = now + Duration::from_secs(3);
        q.wake("a".into(), 1, awake);
        assert_eq!(q.next(awake), Some(("a".into(), 1, 1)));
        assert!(q.next(awake).is_none());
    }

    #[test]
    fn climate_sensor_needs_both_readings() {
        let mut d = crate::home::Device {
            interviewed: true,
            ..Default::default()
        };
        assert_eq!(d.poll_kind(true), Some(PollKind::Interview));
        d.model = "TS0201".into();
        d.state.insert("temperature".into(), 22.into());
        assert_eq!(d.poll_kind(true), Some(PollKind::Readings));
        assert_eq!(d.poll_kind(false), None);
        d.state.insert("humidity".into(), 0.into());
        assert_eq!(d.poll_kind(true), None);
    }

    #[test]
    fn report_reaches_device_and_scenario_without_repairing() {
        let dir =
            std::env::temp_dir().join(format!("station2-home-{}", crate::settings::rand_hex(5)));
        fs::create_dir_all(&dir).unwrap();
        let home = Home::open(dir.clone());
        let (signals, rx) = mpsc::channel();
        *home.signals.lock().unwrap() = Some(signals);
        let sink: Arc<dyn Sink> = home.clone();
        let (jobs, pending) = mpsc::sync_channel(2);
        let radio = Radio {
            jobs,
            released: tokio::sync::watch::channel(false).1,
            addresses: Mutex::default(),
            polls: Mutex::default(),
        };
        radio.remember(0x1234, 1).unwrap();
        let c = Coordinator::new(
            super::super::Radio::Station2(radio),
            Arc::downgrade(&sink),
            NetInfo::default(),
        );
        let (reply, responses) = mpsc::channel();
        c.pending.lock().unwrap().insert(
            super::super::ResponseKey::Station2 {
                nwk: 0x1234,
                ep: 1,
                cluster: 6,
                seq: 2,
                command: 1,
            },
            reply,
        );
        for value in [1, 1, 0] {
            c.on_ezsp(Update::Message(Message {
                src: 0x1234,
                src_ep: 1,
                dst_ep: 1,
                profile: 0x104,
                cluster: 6,
                data: vec![0x18, 2, 10, 0, 0, 16, value],
                lqi: 171,
            }));
        }
        let devices = home.devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].state["on"], false);
        assert_eq!(devices[0].lqi, Some(171));
        assert!(!devices[0].interviewed);
        assert!(matches!(
            responses.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        let super::super::Radio::Station2(radio) = &c.radio else {
            unreachable!()
        };
        assert_eq!(radio.polls.lock().unwrap().devices.len(), 1);
        let response = vec![0x18, 2, 1, 0, 0, 0, 16, 0];
        for (ep, cluster) in [(2, 6), (1, 7), (1, 6)] {
            c.on_ezsp(Update::Message(Message {
                src: 0x1234,
                src_ep: ep,
                dst_ep: 1,
                profile: 0x104,
                cluster,
                data: response.clone(),
                lqi: 171,
            }));
            if (ep, cluster) != (1, 6) {
                assert!(matches!(
                    responses.try_recv(),
                    Err(mpsc::TryRecvError::Empty)
                ));
            }
        }
        assert_eq!(responses.try_recv().unwrap(), response);
        assert_eq!(devices[0].endpoints[0].inputs, [6]);
        for expected in [true, false] {
            let Signal::Changed {
                device,
                property,
                value,
            } = rx.try_recv().unwrap()
            else {
                panic!()
            };
            assert_eq!(device, devices[0].id);
            assert_eq!(property, "on");
            assert_eq!(value, expected);
        }
        assert!(rx.try_recv().is_err());
        assert!(pending.try_recv().is_err());
        assert_eq!(c.permit_left(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn address_reassignment_does_not_target_the_old_device() {
        let (jobs, _rx) = mpsc::sync_channel(1);
        let radio = Radio {
            jobs,
            released: tokio::sync::watch::channel(false).1,
            addresses: Mutex::default(),
            polls: Mutex::default(),
        };
        let first = radio.remember(1, 2).unwrap();
        radio.schedule(first.clone(), 1);
        let second = radio.remember(1, 3).unwrap();
        assert!(radio.polls.lock().unwrap().devices.is_empty());
        radio.schedule(second, 1);
        assert!(radio.verify(1, &first).is_err());
        let moved = radio.remember(7, 3).unwrap();
        assert!(radio.polls.lock().unwrap().devices.is_empty());
        radio.schedule(moved, 7);
        radio.forget(3);
        assert!(radio.polls.lock().unwrap().devices.is_empty());
        assert!(!radio.addresses.lock().unwrap().contains_key(&1));
        assert!(radio.remember(0xffff, 1).is_err());
        assert!(radio.remember(1, 0).is_err());
    }

    #[test]
    fn zdo_descriptors_are_length_checked() {
        let eps = [1, 0, 0x34, 0x12, 2, 1, 3];
        assert_eq!(active(&eps).unwrap(), [1, 3]);
        assert!(active(&eps[..6]).is_err());
        let desc = [1, 0, 0x34, 0x12, 10, 1, 4, 1, 0, 1, 1, 1, 6, 0, 0];
        let ep = descriptor(&desc, 1).unwrap();
        assert_eq!((ep.profile, ep.device), (0x104, 0x100));
        assert_eq!(ep.inputs, [6]);
        assert!(descriptor(&desc, 3).is_err());
        assert!(descriptor(&desc[..14], 1).is_err());
        let mut malformed = desc;
        malformed[11] = 4;
        assert!(descriptor(&malformed, 1).is_err());
        malformed = desc;
        malformed.swap(6, 7);
        assert!(descriptor(&malformed, 1).is_err());
    }
}
