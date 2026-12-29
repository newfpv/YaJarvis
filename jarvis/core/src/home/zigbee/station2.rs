//! Адаптер ASH/EZSP для встроенного координатора Станции 2.
mod port;

#[cfg(target_os = "linux")]
use super::TTY_STATION2 as TTY;
use super::{Coordinator, Endpoint, Event, Incoming, NetInfo, PollKind, Sink, zcl};
use jarvis_station2_ezsp::session::{Session, Update};
use port::Port;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak, atomic::Ordering, mpsc};
use std::time::{Duration, Instant};

const MARKER: &str = "/data/opt/jarvisd/no-alice";

// Нулевое значение закрывает опрос новых узлов даже при активном окне NCP.
pub(super) fn permit_seconds_left(remaining: Duration) -> u64 {
    remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
}

type Job = Box<dyn FnOnce(&mut Session<Port>) + Send>;
// Device_annce может опережать подтверждение ключа на несколько секунд.
// Старые устройства завершают вход без события проверки ключа.
const VERIFY_GRACE: Duration = Duration::from_secs(12);
const RETRY_SECONDS: [u64; 4] = [8, 25, 60, 120];

struct Poll {
    nwk: u16,
    retries: usize,
    due: Option<Instant>,
    wake_after: Instant,
    priority: bool,
}

#[derive(Default)]
struct PollQueue {
    devices: HashMap<String, Poll>,
    running: Option<String>,
}

impl PollQueue {
    fn wake(&mut self, ieee: String, nwk: u16, now: Instant, priority: bool) {
        let poll = self.devices.entry(ieee).or_insert(Poll {
            nwk,
            retries: 0,
            due: Some(now),
            wake_after: now,
            priority,
        });
        if priority {
            poll.wake_after = now;
            poll.retries = 0;
            poll.priority = true;
        }
        if priority || now >= poll.wake_after {
            poll.due = Some(now);
        }
    }

    fn next(&mut self, now: Instant) -> Option<(String, u16, usize)> {
        if self.running.is_some() {
            return None;
        }
        let (id, poll) = self
            .devices
            .iter_mut()
            .filter(|(_, p)| p.due.is_some_and(|t| t <= now))
            .min_by_key(|(_, p)| (!p.priority, p.due))?;
        // Если во время запроса придёт новый отчёт, wake снова выставит due.
        poll.due = None;
        poll.priority = false;
        self.running = Some(id.clone());
        Some((id.clone(), poll.nwk, poll.retries))
    }

    fn finish(&mut self, id: &str, nwk: u16, now: Instant, pending: bool) {
        self.running = None;
        let Some(poll) = self.devices.get_mut(id).filter(|p| p.nwk == nwk) else {
            return;
        };
        if poll.priority {
            return;
        }
        if !pending {
            self.devices.remove(id);
            return;
        }
        // Сообщение, пришедшее во время последней попытки, важнее таймера.
        let retry = RETRY_SECONDS.get(poll.retries);
        poll.due = poll
            .due
            .or_else(|| retry.map(|&s| now + Duration::from_secs(s)));
        // После серии тайм-аутов принимаем первое пробуждение сразу.
        // Повторные сообщения ограничиваем, чтобы не опрашивать узел на каждый отчёт.
        let cooldown = if poll.retries > RETRY_SECONDS.len() {
            120
        } else {
            2
        };
        poll.wake_after = now + Duration::from_secs(cooldown);
        poll.retries += 1;
    }

    fn statuses(&self) -> HashMap<String, &'static str> {
        self.devices
            .iter()
            .map(|(ieee, poll)| {
                let state = if self.running.as_ref() == Some(ieee) {
                    "active"
                } else if poll.due.is_some() {
                    "queued"
                } else {
                    "waiting"
                };
                (format!("zb:{ieee}"), state)
            })
            .collect()
    }
}

#[derive(Default)]
struct AddressBook {
    nodes: HashMap<u16, u64>,
    revision: u64,
}

pub(super) struct Radio {
    jobs: mpsc::SyncSender<Job>,
    released: tokio::sync::watch::Receiver<bool>,
    polls: Mutex<PollQueue>,
    // Разрешение входа ещё не подтверждает, что устройство получило ключ.
    joining: Mutex<HashSet<String>>,
    // Короткий адрес действителен только в текущем сеансе.
    addresses: Mutex<AddressBook>,
}

impl Radio {
    pub(super) fn schedule(&self, ieee: String, nwk: u16, priority: bool) {
        self.polls
            .lock()
            .unwrap()
            .wake(ieee, nwk, Instant::now(), priority);
    }

    pub(super) fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Session<Port>) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.dispatch(Duration::from_secs(3), f)
    }

    pub(super) fn permit(&self, seconds: u8) -> Result<(), String> {
        // Во время удаления предыдущий запрос ZDO может ещё ждать ответа.
        self.dispatch(Duration::from_secs(14), move |s| s.permit(seconds))?;
        self.joining.lock().unwrap().clear();
        Ok(())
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
                let result = if start.elapsed() < limit {
                    f(s)
                } else {
                    Err("Координатор Zigbee занят. Повторите запрос".into())
                };
                let _ = tx.send(result);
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
        {
            let mut book = self.addresses.lock().unwrap();
            book.nodes.retain(|_, v| *v != ieee);
            book.revision = book.revision.wrapping_add(1);
        }
        self.joining.lock().unwrap().remove(&format!("{ieee:016x}"));
        self.polls
            .lock()
            .unwrap()
            .devices
            .remove(&format!("{ieee:016x}"));
    }

    fn resolve(&self, nwk: u16) -> Result<String, String> {
        let revision = {
            let book = self.addresses.lock().unwrap();
            if let Some(ieee) = book.nodes.get(&nwk) {
                return Ok(format!("{ieee:016x}"));
            }
            book.revision
        };
        let ieee = self.call(move |s| s.identify(nwk))?;
        self.store_address(nwk, ieee, Some(revision))
    }

    fn remember(&self, nwk: u16, ieee: u64) -> Result<String, String> {
        self.store_address(nwk, ieee, None)
    }

    fn store_address(&self, nwk: u16, ieee: u64, revision: Option<u64>) -> Result<String, String> {
        if !(1..0xfff8).contains(&nwk) || matches!(ieee, 0 | u64::MAX) {
            return Err("Некорректный адрес Zigbee".into());
        }
        let mut book = self.addresses.lock().unwrap();
        if book.nodes.get(&nwk) != Some(&ieee) {
            // Пока шёл запрос к NCP, узел мог выйти или сменить короткий адрес.
            if revision.is_some_and(|r| r != book.revision) {
                return Err("Во время опроса изменилась таблица адресов Zigbee".into());
            }
            let id = format!("{ieee:016x}");
            // Сохраняем задания для текущей пары IEEE/NWK и для остальных устройств.
            self.polls.lock().unwrap().devices.retain(|key, p| {
                if key == &id {
                    p.nwk == nwk
                } else {
                    p.nwk != nwk
                }
            });
            book.nodes.retain(|_, old| *old != ieee);
            book.nodes.insert(nwk, ieee);
            book.revision = book.revision.wrapping_add(1);
        }
        Ok(format!("{ieee:016x}"))
    }
}

pub(super) fn open(sink: Weak<dyn Sink>) -> Result<Arc<Coordinator>, String> {
    let mut session = Session::resume_or_form(Port::open()?)?;
    let action = if session.created_network {
        "создана"
    } else {
        "восстановлена"
    };
    log::info!("zigbee: EZSP сеть {action}, канал {}", session.channel);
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
        super::Radio::Station2(Box::new(Radio {
            jobs,
            released,
            addresses: Mutex::default(),
            polls: Mutex::default(),
            joining: Mutex::default(),
        })),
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
    pub(in crate::home) fn poll_statuses(&self) -> HashMap<String, &'static str> {
        match &self.radio {
            super::Radio::Station2(radio) => radio.polls.lock().unwrap().statuses(),
            super::Radio::Telink(_) => HashMap::new(),
        }
    }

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
        let Some((addr, endpoints, model)) = sink.lookup_ieee(ieee) else {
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
        let Some(kind) = kind else { return false };
        if self.verify(nwk, ieee).is_err() {
            return true;
        }
        match kind {
            PollKind::Interview => {
                // У спящих устройств время для чтения атрибутов сразу после
                // входа может быть короче одного тайм-аута Active_EP.
                let direct = if model == "TS0201" {
                    self.read_climate(nwk, basic_endpoint(&endpoints))
                } else if needs_basic(&model, &endpoints, paired, attempts) {
                    self.read_device(nwk, &endpoints)
                } else {
                    Ok(())
                };
                if let Err(e) = &direct {
                    log::debug!("zigbee: чтение атрибутов: {e}");
                }
                if let Err(e) = self.interview(ieee, nwk) {
                    log::debug!("zigbee: опрос {nwk:04x}: {e}");
                    if direct.is_ok()
                        && sink.poll_kind(ieee, nwk).is_none()
                        && sink
                            .lookup_ieee(ieee)
                            .is_some_and(|(addr, _, model)| addr == nwk && model == "TS0201")
                    {
                        self.paired.lock().unwrap().remove(ieee);
                    }
                }
            }
            PollKind::Readings => {
                let _ = self.read_climate(nwk, basic_endpoint(&endpoints));
            }
        }
        sink.poll_kind(ieee, nwk).is_some() || self.paired.lock().unwrap().contains(ieee)
    }

    fn read_climate(&self, nwk: u16, ep: u8) -> Result<(), String> {
        use super::cluster;
        let mut result = Ok(());
        for cl in [cluster::TEMPERATURE, cluster::HUMIDITY] {
            if let Err(e) = self.zcl(nwk, ep, cl, false, None, 0, &zcl::read_attrs(&[0]), false) {
                result = Err(e);
            }
        }
        result
    }

    /// Прямое чтение не требует дескрипторов ZDO и не меняет привязок.
    pub(in crate::home) fn read_device(
        &self,
        nwk: u16,
        endpoints: &[Endpoint],
    ) -> Result<(), String> {
        use super::{Attr, cluster};
        let ep = basic_endpoint(endpoints);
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
            return self.read_climate(nwk, ep);
        }
        self.refresh(nwk, endpoints);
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
                    .nodes
                    .iter()
                    .find_map(|(&nwk, &addr)| (addr == ieee).then_some(nwk));
                if let Some(nwk) = nwk
                    && radio.joining.lock().unwrap().remove(&id)
                {
                    self.log("Zigbee: ключ устройства подтверждён");
                    self.register(id, nwk, true);
                }
            }
            Update::Closed => {
                *self.permit_until.lock().unwrap() = None;
                radio.joining.lock().unwrap().clear();
            }
            Update::Left(ieee) => {
                radio.forget(ieee);
                self.paired.lock().unwrap().remove(&format!("{ieee:016x}"));
                self.emit(Event::Left {
                    ieee: format!("{ieee:016x}"),
                })
            }
            Update::Announce { nwk, ieee, paired } => {
                if let Ok(id) = radio.remember(nwk, ieee) {
                    if paired {
                        if self.permit_left() > 0 {
                            self.log("Zigbee: центр доверия разрешил подключение");
                            radio.joining.lock().unwrap().insert(id);
                        }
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
                        if radio.joining.lock().unwrap().contains(&id) {
                            // Не конкурируем с обменом ключа за короткое окно бодрствования.
                            // Verified снимет задержку и запустит опрос сразу.
                            self.emit(Event::Joined {
                                ieee: id.clone(),
                                nwk,
                            });
                            self.paired.lock().unwrap().insert(id.clone());
                            radio.polls.lock().unwrap().wake(
                                id,
                                nwk,
                                Instant::now() + VERIFY_GRACE,
                                true,
                            );
                        } else {
                            self.register(id, nwk, false);
                        }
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
                let reply = zcl::parse(&m.data)
                    .is_some_and(|(h, _)| !h.specific && h.from_server && h.cmd != 0x0a);
                if let Some((id, mut eps, _, _, _)) =
                    self.sink.upgrade().and_then(|s| s.lookup_nwk(m.src))
                    && id == ieee
                    && let Some(ep) = observed_endpoint(m.src_ep, m.profile, m.cluster, &m.data)
                    && merge_observed(&mut eps, ep)
                {
                    self.emit(Event::Info {
                        ieee: ieee.clone(),
                        manufacturer: None,
                        model: None,
                        endpoints: Some(eps),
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
                // Ответы на собственные запросы не должны запускать цикл опроса.
                if !reply || !radio.polls.lock().unwrap().devices.contains_key(&ieee) {
                    self.interview_async(ieee, m.src, false);
                }
            }
            _ => {}
        }
    }
}

fn needs_basic(model: &str, endpoints: &[Endpoint], paired: bool, attempts: usize) -> bool {
    model.is_empty() || endpoints.is_empty() || (paired && attempts == 0)
}

fn basic_endpoint(endpoints: &[Endpoint]) -> u8 {
    endpoints
        .iter()
        .find(|e| e.inputs.contains(&super::cluster::BASIC))
        .map_or(1, |e| e.id)
}

// Пока дескриптор недоступен, дополняем описание только наблюдаемыми кластерами.
fn merge_observed(endpoints: &mut Vec<Endpoint>, ep: Endpoint) -> bool {
    if endpoints.is_empty() {
        endpoints.push(ep);
        return true;
    }
    let Some(known) = endpoints
        .iter_mut()
        .find(|e| e.id == ep.id && e.profile == ep.profile && e.device == 0)
    else {
        return false;
    };
    let mut changed = false;
    for (list, incoming) in [
        (&mut known.inputs, ep.inputs),
        (&mut known.outputs, ep.outputs),
    ] {
        for cluster in incoming {
            if !list.contains(&cluster) {
                list.push(cluster);
                changed = true;
            }
        }
    }
    changed
}

// Для спящих устройств описание может не прийти. Первый отчёт уже
// подтверждает наличие входного кластера, команда клиента — выходного.
fn observed_endpoint(id: u8, profile: u16, cluster: u16, data: &[u8]) -> Option<Endpoint> {
    if !(1..=240).contains(&id) {
        return None;
    }
    let (h, body) = zcl::parse(data)?;
    if !h.specific {
        let attrs = match h.cmd {
            0x01 => zcl::parse_read_rsp(body),
            0x0a => zcl::parse_report(body),
            _ => return None,
        };
        if attrs.is_empty() {
            return None;
        }
    }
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
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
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
    use std::fs;

    #[test]
    fn sleepy_device_retries_are_bounded_and_resume_on_activity() {
        let mut q = PollQueue::default();
        let mut now = Instant::now();
        q.wake("a".into(), 1, now, false);
        for (retry, delay) in RETRY_SECONDS.into_iter().enumerate() {
            assert_eq!(q.next(now), Some(("a".into(), 1, retry)));
            assert!(q.next(now).is_none());
            q.finish("a", 1, now, true);
            now += Duration::from_secs(delay);
            assert!(q.next(now - Duration::from_millis(1)).is_none());
        }
        assert!(q.next(now).is_some());
        q.finish("a", 1, now, true);
        now += Duration::from_secs(3);
        assert_eq!(q.statuses()["zb:a"], "waiting");
        assert!(q.next(now).is_none());
        q.wake("a".into(), 1, now, false);
        assert!(q.next(now).is_some());
        q.finish("a", 1, now, false);
        assert!(q.devices.is_empty());
    }

    #[test]
    fn last_attempt_keeps_wake_and_exposes_actual_poll_state() {
        let mut q = PollQueue::default();
        let mut now = Instant::now();
        q.wake("a".into(), 1, now, false);
        for delay in RETRY_SECONDS {
            assert_eq!(q.statuses()["zb:a"], "queued");
            q.next(now).unwrap();
            assert_eq!(q.statuses()["zb:a"], "active");
            q.finish("a", 1, now, true);
            now += Duration::from_secs(delay);
        }
        q.next(now).unwrap();
        q.wake("a".into(), 1, now, false);
        q.finish("a", 1, now, true);
        assert_eq!(q.statuses()["zb:a"], "queued");
        q.next(now).unwrap();
        q.finish("a", 1, now, true);
        assert_eq!(q.statuses()["zb:a"], "waiting");
        assert!(q.next(now + Duration::from_secs(600)).is_none());
    }

    #[test]
    fn announcement_without_verification_still_gets_one_interview() {
        let now = Instant::now();
        let mut q = PollQueue::default();
        q.wake("a".into(), 1, now + VERIFY_GRACE, true);
        q.wake("a".into(), 1, now + Duration::from_secs(1), false);
        assert!(q.next(now + Duration::from_secs(2)).is_none());
        assert_eq!(q.next(now + VERIFY_GRACE), Some(("a".into(), 1, 0)));
        assert!(q.next(now + VERIFY_GRACE).is_none());
    }

    #[test]
    fn wake_skips_backoff_without_duplicate_requests() {
        let mut q = PollQueue::default();
        let now = Instant::now();
        q.wake("a".into(), 1, now, false);
        assert!(q.next(now).is_some());
        q.finish("a", 1, now, true);
        q.wake("a".into(), 1, now, false);
        assert!(q.next(now).is_none());
        let awake = now + Duration::from_secs(3);
        q.wake("a".into(), 1, awake, false);
        assert_eq!(q.next(awake), Some(("a".into(), 1, 1)));
        assert!(q.next(awake).is_none());
    }

    #[test]
    fn wake_during_interview_survives_timeout() {
        let mut q = PollQueue::default();
        let now = Instant::now();
        q.wake("old".into(), 1, now, false);
        q.wake("new".into(), 2, now, true);
        assert_eq!(q.next(now), Some(("new".into(), 2, 0)));
        q.wake("new".into(), 2, now + Duration::from_secs(3), false);
        let done = now + Duration::from_secs(5);
        q.finish("new", 2, done, true);
        assert_eq!(q.next(done), Some(("old".into(), 1, 0)));
        q.finish("old", 1, done, false);
        assert_eq!(q.next(done), Some(("new".into(), 2, 1)));
    }

    #[test]
    fn climate_sensor_needs_both_readings() {
        let mut d = crate::home::Device {
            interviewed: true,
            ..Default::default()
        };
        assert_eq!(d.poll_kind(true), None);
        d.model = "TS0201".into();
        d.state.insert("temperature".into(), 22.into());
        assert_eq!(d.poll_kind(true), Some(PollKind::Readings));
        assert_eq!(d.poll_kind(false), None);
        d.state.insert("humidity".into(), 0.into());
        assert_eq!(d.poll_kind(true), None);
    }

    #[test]
    fn partial_report_does_not_prevent_model_read_on_retry() {
        let report = [0x18, 3, 10, 0, 0, 0x21, 0x94, 0x11];
        let endpoints = [observed_endpoint(1, 0x0104, 0x0405, &report).unwrap()];
        assert!(needs_basic("", &endpoints, true, 1));
        assert!(needs_basic("", &endpoints, false, 2));
        assert!(!needs_basic("known", &endpoints, false, 2));
    }

    #[test]
    fn climate_sensor_can_complete_without_descriptors() {
        let dir =
            std::env::temp_dir().join(format!("station2-climate-{}", crate::settings::rand_hex(5)));
        fs::create_dir_all(&dir).unwrap();
        let home = Home::open_for_model(dir.clone(), true);
        let sink: Arc<dyn Sink> = home.clone();
        let (jobs, _rx) = mpsc::sync_channel(2);
        let radio = Radio {
            jobs,
            released: tokio::sync::watch::channel(false).1,
            addresses: Mutex::default(),
            polls: Mutex::default(),
            joining: Mutex::default(),
        };
        let c = Coordinator::new(
            super::super::Radio::Station2(Box::new(radio)),
            Arc::downgrade(&sink),
            NetInfo::default(),
        );
        let join = || Update::Announce {
            nwk: 0x1234,
            ieee: 1,
            paired: true,
        };
        *c.permit_until.lock().unwrap() = Some(Instant::now() + Duration::from_secs(90));
        c.on_ezsp(join());
        c.on_ezsp(Update::Closed);
        c.on_ezsp(Update::Verified(1));
        assert!(home.devices().is_empty());
        *c.permit_until.lock().unwrap() = Some(Instant::now() + Duration::from_secs(90));
        c.on_ezsp(join());
        c.on_ezsp(Update::Message(Message {
            src: 0x1234,
            src_ep: 0,
            dst_ep: 0,
            profile: 0,
            cluster: 0x13,
            data: vec![1, 0x34, 0x12, 1, 0, 0, 0, 0, 0, 0, 0, 0x80],
            lqi: 180,
        }));
        let super::super::Radio::Station2(radio) = &c.radio else {
            unreachable!()
        };
        assert!(radio.polls.lock().unwrap().next(Instant::now()).is_none());
        c.on_ezsp(Update::Verified(1));
        assert!(radio.polls.lock().unwrap().next(Instant::now()).is_some());
        assert_eq!(home.devices().len(), 1);
        let send = |cluster, data| {
            c.on_ezsp(Update::Message(Message {
                src: 0x1234,
                src_ep: 1,
                dst_ep: 1,
                profile: 0x0104,
                cluster,
                data,
                lqi: 180,
            }))
        };
        let mut basic = vec![0x18, 1, 1, 5, 0, 0, 0x42, 6];
        basic.extend_from_slice(b"TS0201");
        send(0, basic);
        send(0x0402, vec![0x18, 2, 1, 0, 0, 0, 0x29, 0x98, 8]);
        assert!(!home.devices()[0].interviewed);
        send(0x0405, vec![0x18, 3, 1, 0, 0, 0, 0x21, 0x94, 0x11]);
        let d = &home.devices()[0];
        assert_eq!(d.model, "TS0201");
        assert_eq!(d.state["temperature"], 22.0);
        assert_eq!(d.state["humidity"], 45.0);
        assert_eq!(d.endpoints[0].inputs, [0, 0x0402, 0x0405]);
        assert!(d.interviewed);
        assert_eq!(d.poll_kind(true), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn report_reaches_device_and_scenario_without_repairing() {
        let dir =
            std::env::temp_dir().join(format!("station2-home-{}", crate::settings::rand_hex(5)));
        fs::create_dir_all(&dir).unwrap();
        let home = Home::open_for_model(dir.clone(), true);
        let (signals, rx) = mpsc::channel();
        *home.signals.lock().unwrap() = Some(signals);
        let sink: Arc<dyn Sink> = home.clone();
        let (jobs, pending) = mpsc::sync_channel(2);
        let radio = Radio {
            jobs,
            released: tokio::sync::watch::channel(false).1,
            addresses: Mutex::default(),
            polls: Mutex::default(),
            joining: Mutex::default(),
        };
        radio.remember(0x1234, 1).unwrap();
        let c = Coordinator::new(
            super::super::Radio::Station2(Box::new(radio)),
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
        radio.remember(0x1234, 2).unwrap();
        assert!(
            c.read_zone_attributes(&devices[0].ieee, 0x1234, 1, 0x0500, &[1])
                .is_err()
        );
        assert!(pending.try_recv().is_err());
        assert_eq!(c.permit_left(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn forget_after_failed_leave_only_removes_local_switch_and_keys() {
        let dir =
            std::env::temp_dir().join(format!("station2-forget-{}", crate::settings::rand_hex(5)));
        fs::create_dir_all(&dir).unwrap();
        let home = Home::open_for_model(dir.clone(), true);
        let sink: Arc<dyn Sink> = home.clone();
        let (jobs, pending) = mpsc::sync_channel(2);
        let radio = Radio {
            jobs,
            released: tokio::sync::watch::channel(false).1,
            addresses: Mutex::default(),
            polls: Mutex::default(),
            joining: Mutex::default(),
        };
        // Короткий адрес уже занят другим устройством. Leave должен завершиться ошибкой.
        let other = radio.remember(7, 2).unwrap();
        let c = Coordinator::new(
            super::super::Radio::Station2(Box::new(radio)),
            Arc::downgrade(&sink),
            NetInfo::default(),
        );
        *home.zigbee.lock().unwrap() = Some(c.clone());
        let ieee = "0000000000000001";
        let id = format!("zb:{ieee}");
        let key = format!("{id}:2");
        home.zigbee(Event::Joined {
            ieee: ieee.into(),
            nwk: 7,
        });
        home.zigbee(Event::Joined {
            ieee: other.clone(),
            nwk: 8,
        });
        let mut second = home.device(&id).unwrap();
        second.id = key.clone();
        second.key = Some(2);
        home.devices.lock().unwrap().insert(key.clone(), second);
        let forget = || home.forget_device(&id, 7, home.device(&id).unwrap().last_seen);
        assert!(forget().is_err());
        assert!(home.remove_device(&id).is_err());
        assert_eq!(
            home.snapshot()["zigbee"]["can_forget"],
            serde_json::json!([id])
        );
        assert!(
            home.forget_device(&key, 7, home.device(&key).unwrap().last_seen)
                .is_err()
        );
        assert!(home.forget_device(&id, 7, -1).is_err());
        assert!(
            home.forget_device(&id, 8, home.device(&id).unwrap().last_seen)
                .is_err()
        );
        home.zigbee(Event::Joined {
            ieee: ieee.into(),
            nwk: 7,
        });
        assert!(forget().is_err());
        assert!(home.remove_device(&id).is_err());
        home.zigbee(Event::State {
            ieee: ieee.into(),
            endpoint: 2,
            state: Default::default(),
            lqi: Some(100),
        });
        assert!(forget().is_err());
        assert!(home.remove_device(&id).is_err());
        let super::super::Radio::Station2(radio) = &c.radio else {
            unreachable!()
        };
        radio.schedule(ieee.into(), 7, false);
        c.paired.lock().unwrap().insert(ieee.into());

        // Если список не удалось сохранить, можно повторить действие без нового Leave.
        let moved = dir.with_extension("moved");
        fs::rename(&dir, &moved).unwrap();
        assert!(forget().is_err());
        assert!(home.device(&id).is_some());
        assert!(home.device(&key).is_some());
        assert!(radio.polls.lock().unwrap().devices.contains_key(ieee));
        fs::rename(moved, &dir).unwrap();

        forget().unwrap();
        assert!(home.device(&id).is_none());
        assert!(home.device(&key).is_none());
        assert!(radio.polls.lock().unwrap().devices.is_empty());
        assert!(!c.paired.lock().unwrap().contains(ieee));
        assert_eq!(radio.resolve(7).unwrap(), other);
        assert!(matches!(pending.try_recv(), Err(mpsc::TryRecvError::Empty)));
        let reopened = Home::open_for_model(dir.clone(), true);
        assert_eq!(reopened.devices().len(), 1);
        assert!(reopened.device(&format!("zb:{other}")).is_some());
        reopened.zigbee(Event::Joined {
            ieee: ieee.into(),
            nwk: 9,
        });
        assert!(reopened.device(&id).is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn permit_stays_open_until_the_deadline() {
        assert_eq!(permit_seconds_left(Duration::from_secs(90)), 90);
        assert_eq!(permit_seconds_left(Duration::from_millis(1001)), 2);
        assert_eq!(permit_seconds_left(Duration::from_nanos(1)), 1);
        assert_eq!(permit_seconds_left(Duration::ZERO), 0);
    }

    #[test]
    fn address_reassignment_does_not_target_the_old_device() {
        let (jobs, _rx) = mpsc::sync_channel(1);
        let radio = Radio {
            jobs,
            released: tokio::sync::watch::channel(false).1,
            addresses: Mutex::default(),
            polls: Mutex::default(),
            joining: Mutex::default(),
        };
        let revision = radio.addresses.lock().unwrap().revision;
        let first = radio.remember(1, 2).unwrap();
        radio.schedule(first.clone(), 1, false);
        let second = radio.remember(1, 3).unwrap();
        assert!(radio.polls.lock().unwrap().devices.is_empty());
        radio.schedule(second.clone(), 1, false);
        assert!(radio.store_address(1, 2, Some(revision)).is_err());
        assert_eq!(radio.resolve(1).unwrap(), second);
        assert!(radio.polls.lock().unwrap().devices.contains_key(&second));
        assert!(radio.verify(1, &first).is_err());
        let moved = radio.remember(7, 3).unwrap();
        assert!(radio.polls.lock().unwrap().devices.is_empty());
        radio.schedule(moved, 7, false);
        let revision = radio.addresses.lock().unwrap().revision;
        radio.forget(3);
        assert!(radio.store_address(7, 3, Some(revision)).is_err());
        assert!(radio.polls.lock().unwrap().devices.is_empty());
        assert!(!radio.addresses.lock().unwrap().nodes.contains_key(&1));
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
