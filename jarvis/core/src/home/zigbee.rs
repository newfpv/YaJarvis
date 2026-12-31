//! Свой координатор Zigbee на модуле Telink колонки Midi. Работает, только когда Алиса выключена:
//! тогда maind остановлен и порт модуля свободен. Сеть (ключ, PAN) живёт в самом модуле — не трогаем её,
//! если она уже собрана.
//! На Станции 2 для связи с модулем Zigbee используется ASH/EZSP.

mod station2;

use super::{
    hci::{self, Frame, Hci, Port},
    zcl::{self, Attr, cluster},
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub const TTY: &str = "/dev/ttyS2";
const GPIO_RESET: &str = "/sys/devices/platform/zigbee/zb-reset/value";

const TTY_STATION2: &str = "/dev/ttyS3";

/// Почему координатор не запустился и стоит ли пробовать ещё раз.
pub struct OpenError {
    pub text: String,
    pub again: bool,
}

impl From<String> for OpenError {
    fn from(text: String) -> Self {
        Self { text, again: true }
    }
}

pub fn is_station2() -> bool {
    crate::hardware::station_model().id == "station2"
}

/// Модуль Zigbee есть на этой колонке.
pub fn hardware_present() -> bool {
    if is_station2() {
        return cfg!(target_os = "linux") && std::path::Path::new(TTY_STATION2).exists();
    }
    std::path::Path::new(GPIO_RESET).exists() && std::path::Path::new(TTY).exists()
}

/// Прошивка Алисы (maind) держит модуль — тогда наш координатор не запускаем.
pub fn alice_owns_radio() -> bool {
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    dir.flatten().any(|e| {
        e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
            && std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "maind")
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetInfo {
    pub formed: bool,
    pub pan: u16,
    pub ext_pan: String,
    pub ieee: [u8; 8],
    pub channel: u8,
}

pub fn parse_nwk_info(d: &[u8]) -> Option<NetInfo> {
    if d.len() < 23 {
        return None;
    }
    let mut ieee = [0u8; 8];
    ieee.copy_from_slice(&d[15..23]);
    Some(NetInfo { formed: d[2] != 0, pan: u16::from_be_bytes([d[3], d[4]]), ext_pan: zcl::hex(&d[5..13]), ieee, channel: 0 })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    pub src: u16,
    pub src_ep: u8,
    pub dst_ep: u8,
    pub profile: u16,
    pub cluster: u16,
    pub data: Vec<u8>,
    pub lqi: Option<u8>,
}

fn known_profile(p: u16) -> bool {
    matches!(p, 0x0000 | 0x0104 | 0xC05E | 0xA1E0 | 0x0109 | 0xC0C9 | 0x0101)
}

/// Входящее сообщение от устройства. Раскладку Яндекс не документирует: ищем поле длины,
/// совпадающее с хвостом, а перед ним — профиль и кластер (в том же порядке, что и при отправке 0x0901).
pub fn parse_incoming(d: &[u8]) -> Option<Incoming> {
    parse_ncp_incoming(d).or_else(|| find_incoming(d))
}

/// Раскладка с живой Станции 3 (#198): [02][src][02][dst][эп 1→1][профиль][кластер][длина][zcl][до 4 байт хвоста].
/// Поиск ниже на ней ошибался: кластер 0006 он принимал за длину, а src брал из чужого поля.
fn parse_ncp_incoming(d: &[u8]) -> Option<Incoming> {
    let word = |i: usize| Some(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?]));
    let (profile, cluster, len) = (word(8)?, word(10)?, usize::from(word(12)?));
    let data = d.get(14..14 + len)?;
    let trail = &d[14 + len..];
    if d[0] != 2 || !(1..=3).contains(&d[3]) || !known_profile(profile) || data.is_empty() || trail.len() > 4 {
        return None;
    }
    Some(Incoming { src: word(1)?, src_ep: d[6], dst_ep: d[7], profile, cluster, data: data.to_vec(), lqi: trail.first().copied() })
}

fn find_incoming(d: &[u8]) -> Option<Incoming> {
    for k in 6..=14usize.min(d.len().saturating_sub(2)) {
        let len = u16::from_be_bytes([d[k], d[k + 1]]) as usize;
        let rest = d.len().checked_sub(k + 2)?;
        if len == 0 || len > rest || rest - len > 4 {
            continue;
        }
        let (a, b) = (u16::from_be_bytes([d[k - 4], d[k - 3]]), u16::from_be_bytes([d[k - 2], d[k - 1]]));
        let (profile, cluster) = if known_profile(a) {
            (a, b)
        } else if known_profile(b) {
            (b, a)
        } else {
            continue;
        };
        let (src_ep, dst_ep) = (d[k - 6], d[k - 5]);
        let src = if k >= 8 { u16::from_be_bytes([d[k - 8], d[k - 7]]) } else { continue };
        let trail = &d[k + 2 + len..];
        let lqi = trail.first().copied().or_else(|| (k >= 9).then(|| d[k - 9]).filter(|_| k > 9));
        return Some(Incoming { src, src_ep, dst_ep, profile, cluster, data: d[k + 2..k + 2 + len].to_vec(), lqi });
    }
    None
}

/// Хвостовой список «[n][n байт]» — так выглядят ответы ZDO со списком эндпоинтов.
pub fn tail_list(d: &[u8]) -> Option<Vec<u8>> {
    (3..d.len()).find(|&h| d[h - 1] as usize == d.len() - h && d.len() > h).map(|h| d[h..].to_vec())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Endpoint {
    pub id: u8,
    pub profile: u16,
    pub device: u16,
    #[serde(default)]
    pub inputs: Vec<u16>,
    #[serde(default)]
    pub outputs: Vec<u16>,
}

/// Простой дескриптор: ищем «эп, профиль, тип, версия, n входных, ..., n выходных, ...» в любом порядке байт.
pub fn parse_simple_desc(d: &[u8], ep: u8) -> Option<Endpoint> {
    for i in 0..d.len().saturating_sub(7) {
        if d[i] != ep {
            continue;
        }
        for be in [true, false] {
            let rd = |j: usize| -> Option<u16> {
                let (x, y) = (*d.get(j)?, *d.get(j + 1)?);
                Some(if be { u16::from_be_bytes([x, y]) } else { u16::from_le_bytes([x, y]) })
            };
            let Some(profile) = rd(i + 1).filter(|p| known_profile(*p) && *p != 0) else { continue };
            let Some(device) = rd(i + 3) else { continue };
            let mut j = i + 6;
            let mut lists = vec![];
            for _ in 0..2 {
                let Some(&n) = d.get(j) else { break };
                let mut v = vec![];
                for c in 0..n as usize {
                    match rd(j + 1 + 2 * c) {
                        Some(x) => v.push(x),
                        None => break,
                    }
                }
                if v.len() != n as usize {
                    break;
                }
                j += 1 + 2 * n as usize;
                lists.push(v);
            }
            // Telink на Миди: у GIRIER JR-ZPM03 длина включает два байта
            // после пустого списка выходных кластеров. Не добавляем их в список.
            let girier_tail = i == 7 && be && d[3] == 0 && d[..2] == d[4..6]
                && d[6] as usize == d.len() - i && profile == 0x0104 && device == 0x0051
                && j + 2 == d.len() && lists.get(1).is_some_and(Vec::is_empty);
            if lists.len() == 2 && (j == d.len() || girier_tail) {
                return Some(Endpoint { id: ep, profile, device, inputs: lists[0].clone(), outputs: lists[1].clone() });
            }
        }
    }
    None
}

/// Что координатор сообщает дому.
pub enum Event {
    Joined { ieee: String, nwk: u16 },
    Info { ieee: String, manufacturer: Option<String>, model: Option<String>, endpoints: Option<Vec<Endpoint>>, zone_type: Option<u16>, interviewed: bool },
    State { ieee: String, endpoint: u8, state: Map<String, Value>, lqi: Option<u8> },
    Action { ieee: String, action: String, endpoint: u8 },
    Left { ieee: String },
    Log(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum PollKind {
    Interview,
    Readings,
}

pub trait Sink: Send + Sync {
    fn poll_kind(&self, ieee: &str, nwk: u16) -> Option<PollKind>;
    fn zigbee(&self, ev: Event);
    /// ieee, эндпоинты, тип зоны, модель, производитель
    fn lookup_nwk(&self, nwk: u16) -> Option<(String, Vec<Endpoint>, Option<u16>, String, String)>;
    fn lookup_ieee(&self, ieee: &str) -> Option<(u16, Vec<Endpoint>, String)>;
    fn library(&self) -> Option<Arc<super::library::Library>> {
        None
    }
}

enum Radio {
    Telink(Arc<Hci>),
    Station2(Box<station2::Radio>),
}

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum ResponseKey {
    Telink(u16, u8),
    Station2 { nwk: u16, ep: u8, cluster: u16, seq: u8, command: u8 },
}

impl ResponseKey {
    fn new(station2: bool, nwk: u16, ep: u8, cluster: u16, seq: u8, command: u8) -> Self {
        if station2 {
            Self::Station2 { nwk, ep, cluster, seq, command }
        } else {
            Self::Telink(nwk, seq)
        }
    }
}

pub fn permit_seconds(input: &Value, station2: bool) -> Result<u16, &'static str> {
    if !station2 {
        return Ok(input["seconds"].as_u64().unwrap_or(180).min(254) as u16);
    }
    if input.get("retry_device").is_some() {
        return Err("Адресный поиск не поддерживается");
    }
    match input["seconds"].as_u64() {
        Some(seconds @ 0..=90) => Ok(seconds as u16),
        _ => Err("Укажите длительность поиска от 0 до 90 секунд"),
    }
}

pub struct Coordinator {
    radio: Radio,
    sink: Weak<dyn Sink>,
    pub info: Mutex<NetInfo>,
    seq: AtomicU8,
    pending: Mutex<HashMap<ResponseKey, mpsc::Sender<Vec<u8>>>>,
    permit_until: Mutex<Option<Instant>>,
    interviewing: Mutex<HashSet<u16>>,
    /// Устройства, у которых дочитываем тип зоны IAS (сонные датчики отвечают не сразу).
    learning: Mutex<HashSet<String>>,
    paired: Mutex<HashSet<String>>,
    pub unknown: Mutex<VecDeque<String>>,
    stop: AtomicBool,
}

fn ieee_hex(b: &[u8]) -> String {
    zcl::hex(b)
}

fn ieee_le(hex: &str) -> Vec<u8> {
    let mut v: Vec<u8> = (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()).collect();
    v.reverse();
    v
}

/// Отвечает ли модуль по протоколу Telink. Спрашиваем только состояние сети; чужой модуль примет вопрос за мусор.
#[cfg_attr(not(unix), allow(dead_code))]
fn speaks_telink(port: &dyn Port) -> bool {
    let mut decoder = hci::Decoder::default();
    let mut buf = [0; 256];
    for _ in 0..3 {
        if port.write_all(&hci::encode(0x0045, &[])).is_err() {
            return false;
        }
        let (asked, mut answered) = (Instant::now(), false);
        while asked.elapsed() < Duration::from_millis(600) {
            match port.read(&mut buf) {
                Ok(0) if answered => return true, // ответ дочитан: драйвер начнёт с чистого потока
                Ok(n) => answered |= !decoder.push(&buf[..n]).is_empty(),
                Err(_) => return false,
            }
        }
        if answered {
            return true;
        }
    }
    false
}

impl Coordinator {
    fn new(radio: Radio, sink: Weak<dyn Sink>, info: NetInfo) -> Arc<Self> {
        Arc::new(Self {
            radio,
            sink,
            info: Mutex::new(info),
            seq: AtomicU8::new(1),
            pending: Mutex::new(HashMap::new()),
            permit_until: Mutex::new(None),
            interviewing: Mutex::new(HashSet::new()),
            learning: Mutex::new(HashSet::new()),
            paired: Mutex::new(HashSet::new()),
            unknown: Mutex::new(VecDeque::new()),
            stop: AtomicBool::new(false),
        })
    }

    pub fn is_ezsp(&self) -> bool {
        matches!(self.radio, Radio::Station2(_))
    }

    fn telink(&self) -> Result<&Hci, String> {
        match &self.radio {
            Radio::Telink(hci) => Ok(hci),
            _ => Err("Запрос предназначен для Миди".into()),
        }
    }

    pub fn verify(&self, nwk: u16, ieee: &str) -> Result<(), String> {
        if let Radio::Station2(radio) = &self.radio {
            radio.verify(nwk, ieee)?;
        }
        Ok(())
    }

    #[cfg(unix)]
    pub fn open(sink: Weak<dyn Sink>) -> Result<Arc<Self>, OpenError> {
        if is_station2() {
            // Станцию 2 выпускали с двумя разными модулями. Сбрасывает модуль сама колонка при загрузке,
            // отдельной линии сброса в /sys у него нет.
            let port = hci::serial::Serial::open(TTY_STATION2, true).map_err(|e| format!("{TTY_STATION2}: {e}"))?;
            if speaks_telink(&port) {
                return Ok(Self::start(Arc::new(port), sink, false)?);
            }
            drop(port);
            // Один сеанс ASH начинается со сброса NCP. Не повторяем его в цикле.
            return station2::open(sink).map_err(|text| OpenError { text, again: false });
        }
        let port = hci::serial::Serial::open(TTY, false).map_err(|e| format!("{TTY}: {e}"))?;
        Ok(Self::start(Arc::new(port), sink, true)?)
    }

    #[cfg(not(unix))]
    pub fn open(_sink: Weak<dyn Sink>) -> Result<Arc<Self>, OpenError> {
        Err(OpenError { text: "Zigbee есть только на колонке".into(), again: false })
    }

    pub fn start(port: Arc<dyn Port>, sink: Weak<dyn Sink>, reset: bool) -> Result<Arc<Self>, String> {
        let hci = Hci::start(port);
        if reset {
            let _ = std::fs::write(GPIO_RESET, "1");
            std::thread::sleep(Duration::from_millis(200));
            let _ = std::fs::write(GPIO_RESET, "0");
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(4) {
                if hci.next_event(Duration::from_millis(300)).is_some_and(|f| f.kind == 0x8907) {
                    break;
                }
            }
        }
        let c = Self::new(Radio::Telink(hci.clone()), sink, NetInfo::default());
        let mut info = c.nwk_info()?;
        if !info.formed {
            c.log("Zigbee: сети нет — создаю новую");
            hci.request(0x0001, &[], None, Duration::from_secs(5))?;
            std::thread::sleep(Duration::from_secs(6));
            info = c.nwk_info()?;
            if !info.formed {
                return Err("модуль Zigbee не смог создать сеть".into());
            }
        }
        if let Ok(Some(f)) = hci.request(0x0905, &[], Some((0x8905, Box::new(|_| true))), Duration::from_secs(3)) {
            info.channel = f.data.first().copied().unwrap_or(0);
        }
        log::info!("zigbee: сеть PAN {:04x}, канал {}", info.pan, info.channel);
        *c.info.lock().unwrap() = info;
        let w = Arc::downgrade(&c);
        std::thread::Builder::new()
            .name("zigbee".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                loop {
                    let Some(c) = w.upgrade() else { return };
                    if c.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    drop(c);
                    let Some(f) = hci.next_event(Duration::from_secs(1)) else { continue };
                    let Some(c) = w.upgrade() else { return };
                    c.on_frame(f);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(c)
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Radio::Telink(hci) = &self.radio {
            hci.shutdown();
        }
    }

    fn log(&self, s: &str) {
        log::info!("{s}");
        if let Some(sink) = self.sink.upgrade() {
            sink.zigbee(Event::Log(s.to_string()));
        }
    }

    fn emit(&self, ev: Event) {
        if let Some(sink) = self.sink.upgrade() {
            sink.zigbee(ev);
        }
    }

    fn nwk_info(&self) -> Result<NetInfo, String> {
        let f = self.telink()?.request(0x0045, &[], Some((0x8045, Box::new(|_| true))), Duration::from_secs(4))?.ok_or("нет ответа")?;
        parse_nwk_info(&f.data).ok_or_else(|| "непонятный ответ модуля о сети".into())
    }

    pub fn permit_join(&self, seconds: u16) -> Result<(), String> {
        match &self.radio {
            Radio::Station2(radio) => {
                let mut until = self.permit_until.lock().unwrap();
                let s = seconds.min(90) as u8;
                radio.permit(s)?;
                *until = (s > 0).then(|| Instant::now() + Duration::from_secs(s as u64));
            }
            Radio::Telink(hci) => {
                let s = seconds.min(254) as u8;
                hci.request(0x0034, &[0xFF, 0xFC, s, 0x00], None, Duration::from_secs(3))?;
                *self.permit_until.lock().unwrap() = (s > 0).then(|| Instant::now() + Duration::from_secs(s as u64));
            }
        }
        Ok(())
    }

    pub fn permit_left(&self) -> u64 {
        let remaining = self.permit_until.lock().unwrap().map_or(Duration::ZERO, |t| t.saturating_duration_since(Instant::now()));
        match self.radio {
            Radio::Station2(_) => station2::permit_seconds_left(remaining),
            Radio::Telink(_) => remaining.as_secs(),
        }
    }

    fn next_seq(&self) -> u8 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    /// Сырой AF-кадр через команду Яндекса 0x0901: [2][адрес][эп отпр.][эп получ.][профиль][кластер][длина][данные].
    pub fn send_af(&self, nwk: u16, dst_ep: u8, profile: u16, cluster: u16, data: &[u8]) -> Result<(), String> {
        if let Radio::Station2(radio) = &self.radio {
            let payload = data.to_vec();
            return radio.call(move |s| s.send(nwk, dst_ep, profile, cluster, &payload));
        }
        let src_ep = if profile == 0 { 0 } else { 1 };
        let mut p = vec![0x02];
        p.extend_from_slice(&nwk.to_be_bytes());
        p.push(src_ep);
        p.push(dst_ep);
        p.extend_from_slice(&profile.to_be_bytes());
        p.extend_from_slice(&cluster.to_be_bytes());
        p.extend_from_slice(&(data.len() as u16).to_be_bytes());
        p.extend_from_slice(data);
        let f = self.telink()?.request(0x0901, &p, Some((0x8901, Box::new(|_| true))), Duration::from_secs(4))?;
        match f.and_then(|f| f.data.first().copied()) {
            Some(0) | None => Ok(()),
            Some(s) => Err(format!("устройство недоступно (статус {s:#04x})")),
        }
    }

    /// ZCL-команда; с `wait` ждём ответ с тем же номером (до 4 с).
    #[allow(clippy::too_many_arguments)]
    pub fn zcl(&self, nwk: u16, ep: u8, cl: u16, specific: bool, manuf: Option<u16>, cmd: u8, payload: &[u8], wait: bool) -> Result<Option<Vec<u8>>, String> {
        let seq = self.next_seq();
        let response = if cmd == 0x02 { 0x04 } else { 0x01 };
        let station2 = self.is_ezsp();
        let key = ResponseKey::new(station2, nwk, ep, cl, seq, response);
        let rx = wait.then(|| {
            let (tx, rx) = mpsc::channel();
            self.pending.lock().unwrap().insert(key, tx);
            rx
        });
        let res = self.send_af(nwk, ep, zcl::HA_PROFILE, cl, &zcl::frame(specific, manuf, seq, cmd, payload));
        let out = match (res, rx) {
            (Err(e), _) => Err(e),
            (Ok(()), None) => Ok(None),
            (Ok(()), Some(rx)) => rx.recv_timeout(Duration::from_secs(4)).map(Some).map_err(|_| "устройство не ответило".to_string()),
        };
        if wait || !station2 {
            self.pending.lock().unwrap().remove(&key);
        }
        out
    }

    fn zdo(&self, nwk: u16, cl: u16, payload: &[u8]) -> Result<(), String> {
        let mut p = vec![self.next_seq()];
        p.extend_from_slice(payload);
        self.send_af(nwk, 0, 0, cl, &p)
    }

    fn on_frame(self: &Arc<Self>, f: Frame) {
        match f.kind {
            0x8043 if f.data.len() >= 10 => {
                let nwk = u16::from_be_bytes([f.data[0], f.data[1]]);
                let ieee = ieee_hex(&f.data[2..10]);
                self.joined(ieee, nwk);
            }
            0x8907 => self.log("Zigbee: модуль перезагрузился"),
            0x8200 | 0x8901 | 0x8034 => {}
            0x8202 if f.data.len() >= 8 => {
                let ieee = ieee_hex(&f.data[..8]);
                self.emit(Event::Left { ieee });
            }
            _ => match parse_incoming(&f.data) {
                Some(m) => self.on_message(m),
                None => {
                    let line = format!("{:04x}: {}", f.kind, zcl::hex(&f.data));
                    log::info!("zigbee: неизвестный кадр {line}");
                    let mut u = self.unknown.lock().unwrap();
                    if u.len() >= 40 {
                        u.pop_front();
                    }
                    u.push_back(line);
                }
            },
        }
    }

    fn joined(self: &Arc<Self>, ieee: String, nwk: u16) {
        self.register(ieee, nwk, true);
    }

    fn register(self: &Arc<Self>, ieee: String, nwk: u16, configure: bool) {
        self.emit(Event::Joined { ieee: ieee.clone(), nwk });
        if matches!(self.radio, Radio::Telink(_))
            && self.sink.upgrade().and_then(|s| s.lookup_ieee(&ieee)).is_some_and(|(_, eps, _)| !eps.is_empty())
        {
            return;
        }
        self.interview_async(ieee, nwk, configure);
    }

    pub fn spawn_interview(self: &Arc<Self>, ieee: String, nwk: u16) {
        self.interview_async(ieee, nwk, matches!(self.radio, Radio::Telink(_)));
    }

    fn interview_async(self: &Arc<Self>, ieee: String, nwk: u16, configure: bool) {
        if let Radio::Station2(radio) = &self.radio {
            // Подтверждение TrustCenterJoin может прийти во время опроса.
            if configure {
                self.paired.lock().unwrap().insert(ieee.clone());
            }
            if configure || self.sink.upgrade().is_some_and(|s| s.poll_kind(&ieee, nwk).is_some()) {
                radio.schedule(ieee, nwk, configure);
            }
            return;
        }
        if !self.interviewing.lock().unwrap().insert(nwk) {
            return;
        }
        let c = self.clone();
        let _ = std::thread::Builder::new().name("zigbee-interview".into()).stack_size(256 * 1024).spawn(move || {
            if let Err(e) = c.interview(&ieee, nwk) {
                c.log(&format!("Zigbee: не удалось опросить устройство {ieee}: {e}"));
            }
            c.interviewing.lock().unwrap().remove(&nwk);
        });
    }

    fn read_zone_attributes(&self, ieee: &str, nwk: u16, ep: u8, cluster: u16, attrs: &[u16]) -> Result<Option<Vec<u8>>, String> {
        self.verify(nwk, ieee)?;
        let response = self.zcl(nwk, ep, cluster, false, None, 0x00, &zcl::read_attrs(attrs), true)?;
        // Пока ждали ответ, короткий адрес мог перейти другому устройству.
        self.verify(nwk, ieee)?;
        Ok(response)
    }

    /// Дочитать тип зоны IAS (0x0001) и имя/модель у сонного датчика, когда он проснулся.
    /// Сопряжение такие устройства часто проходят молча, поэтому тип зоны остаётся неизвестным,
    /// и состояние приходит как `alarm` вместо `contact_open`/`motion`/`leak`.
    pub fn spawn_zone_learn(self: &Arc<Self>, ieee: String, nwk: u16, endpoints: Vec<Endpoint>) {
        if !self.learning.lock().unwrap().insert(ieee.clone()) {
            return;
        }
        let c = self.clone();
        let _ = std::thread::Builder::new().name("zigbee-zone".into()).stack_size(256 * 1024).spawn(move || {
            let mut learned = false;
            for attempt in 0..4 {
                if attempt > 0 {
                    std::thread::sleep(Duration::from_millis(700 * attempt as u64));
                }
                for e in endpoints.iter().filter(|e| e.inputs.contains(&cluster::IAS_ZONE)) {
                    if let Ok(Some(r)) = c.read_zone_attributes(&ieee, nwk, e.id, cluster::IAS_ZONE, &[0x0001]) {
                        let p = zcl::parse(&r).map(|x| x.1).unwrap_or(&[]);
                        for (a, _, v) in zcl::parse_read_rsp(p) {
                            if a == 0x0001
                                && let Some(z) = v.num()
                            {
                                log::info!("Zigbee: {ieee} тип зоны {:#06x}", z as u16);
                                c.emit(Event::Info {
                                    ieee: ieee.clone(),
                                    manufacturer: None,
                                    model: None,
                                    endpoints: None,
                                    zone_type: Some(z as u16),
                                    interviewed: false,
                                });
                                learned = true;
                            }
                        }
                    }
                    if let Ok(Some(r)) = c.read_zone_attributes(&ieee, nwk, e.id, cluster::BASIC, &[0x0004, 0x0005]) {
                        let p = zcl::parse(&r).map(|x| x.1).unwrap_or(&[]);
                        let (mut mf, mut md) = (None, None);
                        for (a, _, v) in zcl::parse_read_rsp(p) {
                            if let Attr::Text(t) = v {
                                if a == 0x0004 {
                                    mf = Some(t);
                                } else if a == 0x0005 {
                                    md = Some(t);
                                }
                            }
                        }
                        if mf.is_some() || md.is_some() {
                            c.emit(Event::Info { ieee: ieee.clone(), manufacturer: mf, model: md, endpoints: None, zone_type: None, interviewed: false });
                        }
                    }
                }
                if learned {
                    break;
                }
            }
            c.learning.lock().unwrap().remove(&ieee);
        });
    }

    fn retry<T>(&self, n: usize, mut f: impl FnMut() -> Result<T, String>) -> Result<T, String> {
        let mut last = String::new();
        for i in 0..n {
            match f() {
                Ok(v) => return Ok(v),
                Err(e) => last = e,
            }
            if i + 1 < n || matches!(self.radio, Radio::Telink(_)) {
                std::thread::sleep(Duration::from_millis(400 * (i as u64 + 1)));
            }
        }
        Err(last)
    }

    fn active_eps(&self, nwk: u16) -> Result<Vec<u8>, String> {
        if let Radio::Station2(radio) = &self.radio {
            return station2::active(&radio.call(move |s| s.describe(nwk, None))?);
        }
        let b = nwk.to_be_bytes();
        let f = self.telink()?.request(
            0x0015,
            &[b[0], b[1], b[0], b[1]],
            Some((0x8015, Box::new(move |d| d.windows(2).any(|w| w == b) || d.windows(2).any(|w| w == [b[1], b[0]])))),
            Duration::from_secs(6),
        )?;
        let d = f.ok_or("нет ответа")?.data;
        tail_list(&d).filter(|v| !v.is_empty()).ok_or_else(|| format!("непонятный список эндпоинтов {}", zcl::hex(&d)))
    }

    fn simple_desc(&self, nwk: u16, ep: u8) -> Result<Endpoint, String> {
        if let Radio::Station2(radio) = &self.radio {
            return station2::descriptor(&radio.call(move |s| s.describe(nwk, Some(ep)))?, ep);
        }
        let b = nwk.to_be_bytes();
        let f = self.telink()?.request(0x0013, &[b[0], b[1], b[0], b[1], ep], Some((0x8013, Box::new(move |d| d.contains(&ep)))), Duration::from_secs(6))?;
        let d = f.ok_or("нет ответа")?.data;
        parse_simple_desc(&d, ep).ok_or_else(|| format!("непонятное описание эндпоинта {}", zcl::hex(&d)))
    }

    fn interview(self: &Arc<Self>, ieee: &str, nwk: u16) -> Result<(), String> {
        self.verify(nwk, ieee)?;
        let attempts = match self.radio {
            Radio::Telink(_) => {
                self.log(&format!("Zigbee: новое устройство {ieee}, опрашиваю"));
                3
            }
            Radio::Station2(_) => {
                self.log("Zigbee: опрашиваю устройство");
                1
            }
        };
        let eps = self.retry(attempts, || self.active_eps(nwk))?;
        let mut endpoints = vec![];
        for ep in eps {
            match self.retry(attempts, || self.simple_desc(nwk, ep)) {
                Ok(e) => endpoints.push(e),
                Err(e) if matches!(self.radio, Radio::Telink(_)) => log::warn!("zigbee: {ieee} эп {ep}: {e}"),
                Err(e) => log::warn!("zigbee: конечная точка {ep}: {e}"),
            }
        }
        if endpoints.is_empty() {
            return Err("не удалось прочитать эндпоинты".into());
        }
        let first = endpoints.iter().find(|e| e.inputs.contains(&cluster::BASIC)).map_or(endpoints[0].id, |e| e.id);
        let (mut manufacturer, mut model) = (None, None);
        if let Ok(Some(r)) = self.retry(2, || self.zcl(nwk, first, cluster::BASIC, false, None, 0x00, &zcl::read_attrs(&[0x0004, 0x0005]), true)) {
            for (a, _, v) in zcl::parse_read_rsp(zcl::parse(&r).map(|x| x.1).unwrap_or(&[])) {
                if let Attr::Text(t) = v {
                    if a == 0x0004 {
                        manufacturer = Some(t);
                    } else if a == 0x0005 {
                        model = Some(t);
                    }
                }
            }
        }
        let interviewed = matches!(self.radio, Radio::Telink(_)) || model.as_ref().is_some_and(|m| !m.is_empty());
        let configure = match self.radio {
            Radio::Telink(_) => true,
            Radio::Station2(_) => {
                self.verify(nwk, ieee)?;
                self.paired.lock().unwrap().remove(ieee)
            }
        };
        if !configure {
            // Восстановленные устройства сохраняют привязки и настройки отчётов Алисы.
            self.emit(Event::Info { ieee: ieee.into(), manufacturer, model, endpoints: Some(endpoints.clone()), zone_type: None, interviewed });
            self.refresh(nwk, &endpoints);
            return Ok(());
        }
        let mut zone_type = None;
        self.emit(Event::Info { ieee: ieee.into(), manufacturer: manufacturer.clone(), model: model.clone(), endpoints: Some(endpoints.clone()), zone_type: None, interviewed: false });
        let coord = self.info.lock().unwrap().ieee;
        let mut coord_le = coord.to_vec();
        coord_le.reverse();
        let dev_le = ieee_le(ieee);
        for e in &endpoints {
            let bindable = |c: &u16| {
                matches!(
                    *c,
                    cluster::ON_OFF
                        | cluster::LEVEL
                        | cluster::COLOR
                        | cluster::TEMPERATURE
                        | cluster::HUMIDITY
                        | cluster::PRESSURE
                        | cluster::ILLUMINANCE
                        | cluster::OCCUPANCY
                        | cluster::POWER
                        | cluster::ELECTRICAL
                        | cluster::METERING
                        | cluster::IAS_ZONE
                        | cluster::MULTISTATE_INPUT
                )
            };
            let buttons = e.outputs.iter().filter(|c| matches!(**c, cluster::ON_OFF | cluster::LEVEL | cluster::SCENES | cluster::COLOR));
            for c in e.inputs.iter().filter(|c| bindable(c)).chain(buttons) {
                let mut p = dev_le.clone();
                p.push(e.id);
                p.extend_from_slice(&c.to_le_bytes());
                p.push(0x03);
                p.extend_from_slice(&coord_le);
                p.push(0x01);
                if let Err(err) = self.zdo(nwk, 0x0021, &p) {
                    log::debug!("zigbee: bind {c:#06x}: {err}");
                }
            }
            for c in &e.inputs {
                let cfg: Option<(u16, u8, u16, u16, Option<u32>)> = match *c {
                    cluster::ON_OFF => Some((0x0000, 0x10, 0, 600, None)),
                    cluster::LEVEL => Some((0x0000, 0x20, 1, 600, Some(1))),
                    cluster::COLOR if e.inputs.contains(&cluster::COLOR) => Some((0x0007, 0x21, 1, 600, Some(1))),
                    cluster::TEMPERATURE => Some((0x0000, 0x29, 10, 600, Some(20))),
                    cluster::HUMIDITY => Some((0x0000, 0x21, 10, 600, Some(100))),
                    cluster::PRESSURE => Some((0x0000, 0x29, 10, 600, Some(1))),
                    cluster::ILLUMINANCE => Some((0x0000, 0x21, 10, 600, Some(1000))),
                    cluster::OCCUPANCY => Some((0x0000, 0x18, 0, 600, None)),
                    cluster::POWER => Some((0x0021, 0x20, 3600, 43200, Some(2))),
                    cluster::ELECTRICAL => Some((0x050B, 0x29, 5, 600, Some(5))),
                    cluster::METERING => Some((0x0000, 0x25, 30, 1800, Some(10))),
                    _ => None,
                };
                if let Some((attr, t, min, max, change)) = cfg {
                    let _ = self.zcl(nwk, e.id, *c, false, None, 0x06, &zcl::configure_report(attr, t, min, max, change), false);
                }
                if *c == cluster::IAS_ZONE {
                    let mut w = vec![0x10, 0x00, 0xF0];
                    w.extend_from_slice(&coord_le);
                    let _ = self.zcl(nwk, e.id, cluster::IAS_ZONE, false, None, 0x02, &w, true);
                    for attempt in 0..3 {
                        if attempt > 0 {
                            std::thread::sleep(Duration::from_millis(500 * attempt as u64));
                        }
                        let Ok(Some(r)) = self.zcl(nwk, e.id, cluster::IAS_ZONE, false, None, 0x00, &zcl::read_attrs(&[0x0001]), true) else { continue };
                        for (a, _, v) in zcl::parse_read_rsp(zcl::parse(&r).map(|x| x.1).unwrap_or(&[])) {
                            if a == 0x0001 {
                                zone_type = v.num().map(|z| z as u16);
                            }
                        }
                        if zone_type.is_some() {
                            break;
                        }
                    }
                    let _ = self.zcl(nwk, e.id, cluster::IAS_ZONE, true, None, 0x00, &[0x00, 0x01], false);
                }
            }
        }
        self.emit(Event::Info { ieee: ieee.into(), manufacturer, model, endpoints: Some(endpoints.clone()), zone_type, interviewed });
        self.refresh(nwk, &endpoints);
        if matches!(self.radio, Radio::Telink(_)) {
            self.log(&format!("Zigbee: устройство {ieee} подключено"));
        } else if interviewed {
            self.log("Zigbee: устройство подключено");
        }
        Ok(())
    }

    /// Прочитать текущее состояние: вкл/выкл, яркость, цвет, показания.
    pub fn refresh(&self, nwk: u16, endpoints: &[Endpoint]) {
        for e in endpoints {
            for c in &e.inputs {
                let attrs: &[u16] = match *c {
                    cluster::ON_OFF => &[0x0000],
                    cluster::LEVEL => &[0x0000],
                    cluster::COLOR => &[0x0007, 0x0008],
                    cluster::TEMPERATURE | cluster::HUMIDITY | cluster::PRESSURE | cluster::ILLUMINANCE | cluster::OCCUPANCY => &[0x0000],
                    cluster::ELECTRICAL => &[0x050B],
                    cluster::POWER => &[0x0021, 0x0020],
                    _ => continue,
                };
                // ответ придёт обычным сообщением и обновит состояние
                let _ = self.zcl(nwk, e.id, *c, false, None, 0x00, &zcl::read_attrs(attrs), false);
            }
        }
    }

    fn on_message(self: &Arc<Self>, m: Incoming) {
        let sink = self.sink.upgrade();
        let known = sink.as_ref().and_then(|s| s.lookup_nwk(m.src));
        if m.profile == 0 {
            if m.cluster == 0x0013 && m.data.len() >= 12 {
                let nwk = u16::from_le_bytes([m.data[1], m.data[2]]);
                let mut ieee = m.data[3..11].to_vec();
                ieee.reverse();
                self.joined(ieee_hex(&ieee), nwk);
            }
            return;
        }
        let Some((ieee, eps, zone_type, model, manufacturer)) = known else {
            log::info!("zigbee: сообщение от незнакомого {:04x}", m.src);
            return;
        };
        if zone_type.is_none() && eps.iter().any(|e| e.inputs.contains(&cluster::IAS_ZONE)) {
            // Датчик проснулся и сам вышел на связь: самое время дочитать тип зоны IAS.
            self.spawn_zone_learn(ieee.clone(), m.src, eps);
        }
        let Some((h, p)) = zcl::parse(&m.data) else { return };
        let station2 = self.is_ezsp();
        let key = ResponseKey::new(station2, m.src, m.src_ep, m.cluster, h.seq, h.cmd);
        if (!station2 || (h.from_server && !h.specific)) && let Some(tx) = self.pending.lock().unwrap().remove(&key) {
            let _ = tx.send(m.data.clone());
        }
        let mut state = Map::new();
        if !h.specific {
            let attrs = match h.cmd {
                0x0A => zcl::parse_report(p),
                0x01 => zcl::parse_read_rsp(p),
                _ => vec![],
            };
            for (a, _, v) in &attrs {
                zcl::attr_state(m.cluster, *a, v, zone_type, &mut state);
                if m.cluster == cluster::BASIC
                    && let Attr::Text(t) = v
                    && (*a == 0x0005 || *a == 0x0004)
                {
                    let (mf, md) = if *a == 0x0004 { (Some(t.clone()), None) } else { (None, Some(t.clone())) };
                    self.emit(Event::Info { ieee: ieee.clone(), manufacturer: mf, model: md, endpoints: None, zone_type: None, interviewed: false });
                }
            }
            if m.cluster == cluster::MULTISTATE_INPUT
                && let Some(action) = state.remove("action").and_then(|v| v.as_str().map(String::from))
            {
                self.emit(Event::Action { ieee: ieee.clone(), action, endpoint: m.src_ep });
            }
            if m.cluster == cluster::ON_OFF && model.starts_with("lumi.") && model.contains("sensor_switch") {
                // старые кнопки Aqara шлют «нажата/отпущена» атрибутом on/off
                if state.get("on") == Some(&json!(false)) {
                    self.emit(Event::Action { ieee: ieee.clone(), action: "single".into(), endpoint: m.src_ep });
                }
                state.remove("on");
            }
        } else if m.cluster == cluster::IAS_ZONE && h.from_server {
            match h.cmd {
                0x00 if p.len() >= 2 => zcl::zone_state(u16::from_le_bytes([p[0], p[1]]), zone_type, &mut state),
                0x01 if matches!(self.radio, Radio::Telink(_)) || self.permit_left() > 0 => {
                    let _ = self.zcl(m.src, m.src_ep, cluster::IAS_ZONE, true, None, 0x00, &[0x00, 0x01], false);
                }
                _ => {}
            }
        } else if m.cluster == cluster::TUYA && h.from_server {
            match h.cmd {
                0x01 | 0x02 | 0x06 => {
                    let lib = sink.as_ref().and_then(|s| s.library());
                    for (dp, v) in zcl::tuya_dps(p) {
                        if let Some((prop, mapped)) = lib.as_ref().and_then(|l| l.decode_tuya_dp(&model, &manufacturer, dp, &v)) {
                            state.insert(prop, mapped);
                        }
                        state.insert(format!("dp{dp}"), v);
                    }
                }
                0x24 => {
                    let now = jiff::Timestamp::now().as_second() as u32;
                    let local = now.wrapping_add(jiff::Zoned::now().offset().seconds() as u32);
                    let mut pl = p.get(..2).unwrap_or(&[0, 0]).to_vec();
                    pl.extend_from_slice(&now.to_be_bytes());
                    pl.extend_from_slice(&local.to_be_bytes());
                    let _ = self.send_af(m.src, m.src_ep, zcl::HA_PROFILE, cluster::TUYA, &zcl::reply_frame(true, h.seq, 0x24, &pl));
                }
                _ => {}
            }
        } else if !h.from_server
            && let Some(action) = zcl::command_action(m.cluster, h.cmd, p)
        {
            self.emit(Event::Action { ieee: ieee.clone(), action, endpoint: m.src_ep });
        }
        self.emit(Event::State { ieee, endpoint: m.src_ep, state, lqi: m.lqi });
    }

    pub(super) fn forget_local(&self, ieee: &str) {
        if let Radio::Station2(radio) = &self.radio
            && let Ok(id) = u64::from_str_radix(ieee, 16)
        {
            radio.forget(id);
            self.paired.lock().unwrap().remove(ieee);
        }
    }

    pub fn leave(&self, ieee: &str, nwk: u16) -> Result<(), String> {
        self.verify(nwk, ieee)?;
        if let Radio::Station2(radio) = &self.radio {
            let id = u64::from_str_radix(ieee, 16).map_err(|_| "Неверный адрес Zigbee")?;
            radio.call(move |s| s.leave(nwk, id))?;
            self.forget_local(ieee);
            return Ok(());
        }
        let mut p = ieee_le(ieee);
        p.push(0x00);
        self.zdo(nwk, 0x0034, &p)
    }
}

/// Команда Identify кластера 0x0003: «мигай столько-то секунд».
const IDENTIFY_CMD: u8 = 0x00;

/// Сколько секунд мигать по кнопке «Найти»: `true` — 5 секунд, число — от 1 до 30.
fn identify_seconds(v: &Value) -> Option<u16> {
    if v.as_bool() == Some(true) {
        return Some(5);
    }
    let s = v.as_f64().filter(|s| s.is_finite())?;
    Some(s.clamp(1.0, 30.0).round() as u16)
}

/// Полезная нагрузка Identify: время в секундах, два байта, младший первым.
fn identify_payload(secs: u16) -> [u8; 2] {
    secs.to_le_bytes()
}

/// Точка устройства, которая умеет Identify. Без кластера 0x0003 мигать нечем: ON_OFF его не заменит.
fn identify_ep(eps: &[Endpoint]) -> Option<u8> {
    eps.iter().find(|e| e.inputs.contains(&cluster::IDENTIFY)).map(|e| e.id)
}

/// Найти устройство и сделать с ним одно действие.
pub fn control(
    c: &Coordinator,
    nwk: u16,
    eps: &[Endpoint],
    model: &str,
    manufacturer: &str,
    library: Option<&super::library::Library>,
    cmd: &Value,
) -> Result<(), String> {
    let ep_with = |cl: u16| eps.iter().find(|e| e.inputs.contains(&cl)).map(|e| e.id);
    let tuya = eps.iter().any(|e| e.inputs.contains(&cluster::TUYA)) && ep_with(cluster::ON_OFF).is_none();
    let mut did = false;
    let mut handled_by_tuya = false;
    if let Some((ep, lib)) = ep_with(cluster::TUYA).zip(library) {
        let dps = lib.encode_tuya_cmd(model, manufacturer, cmd);
        if !dps.is_empty() {
            for (dp, v) in dps {
                let seq = c.next_seq() as u16;
                c.send_af(nwk, ep, zcl::HA_PROFILE, cluster::TUYA, &zcl::frame(true, None, seq as u8, 0x00, &zcl::tuya_set(seq, dp, &v)))?;
                did = true;
            }
            handled_by_tuya = true;
        }
    }
    if !handled_by_tuya {
        if let Some(on) = cmd.get("on").and_then(Value::as_bool) {
            if tuya {
                let ep = ep_with(cluster::TUYA).unwrap_or(1);
                let seq = c.next_seq() as u16;
                c.send_af(nwk, ep, zcl::HA_PROFILE, cluster::TUYA, &zcl::frame(true, None, seq as u8, 0x00, &zcl::tuya_set(seq, 1, &json!(on))))?;
            } else {
                let ep = ep_with(cluster::ON_OFF).ok_or("устройство нельзя включить")?;
                c.zcl(nwk, ep, cluster::ON_OFF, true, None, if on { 0x01 } else { 0x00 }, &[], false)?;
            }
            did = true;
        }
        if cmd.get("toggle").and_then(Value::as_bool) == Some(true) {
            let ep = ep_with(cluster::ON_OFF).ok_or("устройство нельзя переключить")?;
            c.zcl(nwk, ep, cluster::ON_OFF, true, None, 0x02, &[], false)?;
            did = true;
        }
        if let Some(b) = cmd.get("brightness").and_then(Value::as_f64) {
            let ep = ep_with(cluster::LEVEL).ok_or("у устройства нет яркости")?;
            let level = ((b.clamp(1.0, 100.0) / 100.0) * 254.0).round() as u8;
            c.zcl(nwk, ep, cluster::LEVEL, true, None, 0x04, &[level, 5, 0], false)?;
            did = true;
        }
        if let Some(k) = cmd.get("temperature_k").and_then(Value::as_f64) {
            let ep = ep_with(cluster::COLOR).ok_or("у устройства нет температуры света")?;
            let mired = (1_000_000.0 / k.clamp(1500.0, 7000.0)).round() as u16;
            let mut p = mired.to_le_bytes().to_vec();
            p.extend_from_slice(&[5, 0]);
            c.zcl(nwk, ep, cluster::COLOR, true, None, 0x0A, &p, false)?;
            did = true;
        }
        if let Some(hex) = cmd.get("color").and_then(Value::as_str) {
            let ep = ep_with(cluster::COLOR).ok_or("устройство не умеет менять цвет")?;
            let h = hex.trim_start_matches('#');
            let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2).unwrap_or("ff"), 16).unwrap_or(255);
            let (x, y) = zcl::rgb_to_xy(byte(0), byte(2), byte(4));
            let mut p = (((x * 65535.0).round()) as u16).to_le_bytes().to_vec();
            p.extend_from_slice(&(((y * 65535.0).round()) as u16).to_le_bytes());
            p.extend_from_slice(&[5, 0]);
            c.zcl(nwk, ep, cluster::COLOR, true, None, 0x07, &p, false)?;
            did = true;
        }
    }
    if let Some(secs) = cmd.get("identify").and_then(identify_seconds) {
        let ep = identify_ep(eps).ok_or("устройство не умеет мигать")?;
        c.zcl(nwk, ep, cluster::IDENTIFY, true, None, IDENTIFY_CMD, &identify_payload(secs), false)?;
        did = true;
    }
    if let Some(obj) = cmd.get("dp").and_then(Value::as_object) {
        let ep = ep_with(cluster::TUYA).ok_or("это не устройство Tuya")?;
        for (k, v) in obj {
            let Ok(dp) = k.trim_start_matches("dp").parse::<u8>() else { continue };
            let seq = c.next_seq() as u16;
            c.send_af(nwk, ep, zcl::HA_PROFILE, cluster::TUYA, &zcl::frame(true, None, seq as u8, 0x00, &zcl::tuya_set(seq, dp, v)))?;
            did = true;
        }
    }
    if did { Ok(()) } else { Err("нечего делать".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// Модуль Telink отвечает на любую команду кадром, другой на чужой протокол молчит.
    struct Chip {
        telink: bool,
        /// Столько первых команд остаются без ответа.
        deaf: usize,
        asked: Mutex<Vec<Vec<u8>>>,
        reply: Mutex<Vec<u8>>,
    }
    impl Port for Chip {
        fn write_all(&self, bytes: &[u8]) -> std::io::Result<()> {
            let mut asked = self.asked.lock().unwrap();
            asked.push(bytes.to_vec());
            if self.telink && asked.len() > self.deaf {
                let mut reply = vec![0x04, 0xaa]; // хвост старого кадра
                reply.extend(hci::encode(hci::ACK, &[0, 0x45, 0, 0]));
                reply.extend(hci::encode(0x8045, &[0; 23]));
                *self.reply.lock().unwrap() = reply;
            }
            Ok(())
        }
        fn read(&self, buf: &mut [u8]) -> std::io::Result<usize> {
            let mut reply = self.reply.lock().unwrap();
            let n = reply.len().min(4);
            buf[..n].copy_from_slice(&reply[..n]);
            reply.drain(..n);
            if n == 0 {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(n)
        }
    }

    #[test]
    fn the_chip_of_station_2_is_told_by_its_answer() {
        for (telink, deaf, questions) in [(true, 0, 1), (true, 2, 3), (false, 0, 3)] {
            let chip = Chip { telink, deaf, asked: Mutex::default(), reply: Mutex::default() };
            assert_eq!(speaks_telink(&chip), telink, "{deaf}");
            assert_eq!(chip.asked.lock().unwrap().len(), questions);
            assert!(chip.reply.lock().unwrap().is_empty(), "ответ дочитан");
        }
    }

    #[test]
    fn telink_matches_only_address_and_sequence() {
        let key = |nwk, seq, ep, cluster, cmd| ResponseKey::new(false, nwk, ep, cluster, seq, cmd);
        let sent = key(1, 7, 1, 6, 1);
        assert!(sent == key(1, 7, 2, 0, 0x0b));
        assert!(sent != key(2, 7, 1, 6, 1));
        assert!(sent != key(1, 8, 1, 6, 1));
        assert!(sent != ResponseKey::new(true, 1, 1, 6, 7, 1));
    }

    #[test]
    fn permit_duration_depends_on_driver() {
        assert_eq!(permit_seconds(&json!({}), false), Ok(180));
        assert_eq!(permit_seconds(&json!({"seconds": 300}), false), Ok(254));
        assert_eq!(permit_seconds(&json!({"seconds": 90}), true), Ok(90));
        assert_eq!(permit_seconds(&json!({"seconds": 0}), true), Ok(0));
        assert!(permit_seconds(&json!({}), true).is_err());
        assert!(permit_seconds(&json!({"seconds": 91}), true).is_err());
        assert!(permit_seconds(&json!({"seconds": 90, "retry_device": "zb:01"}), true).is_err());
    }

    #[test]
    fn local_network_info_from_live_reply() {
        let i = parse_nwk_info(&hex("008f018fffec34e2fffe0f63640000ec34e2fffe0f6364")).unwrap();
        assert!(i.formed);
        assert_eq!(i.pan, 0x8fff);
        assert_eq!(i.ieee, [0xec, 0x34, 0xe2, 0xff, 0xfe, 0x0f, 0x63, 0x64]);
    }

    #[test]
    fn incoming_mirrors_send_layout() {
        // [2][src 1234][ep 1→1][профиль 0104][кластер 0402][len 0008][zcl][lqi]
        let d = hex("02123401010104040200081805 0a000029660 8".replace(' ', "").as_str());
        let m = parse_incoming(&d).unwrap();
        assert_eq!((m.src, m.src_ep, m.profile, m.cluster), (0x1234, 1, 0x0104, 0x0402));
        assert_eq!(m.data.len(), 8);
    }

    #[test]
    fn incoming_frames_from_station_3() {
        // Кадры 0x8902 из #198: датчики двери, движения и освещённости.
        for (frame, src, cluster, data) in [
            ("024edb020000010101040500000909d3000100000100006ac0", 0x4edb, 0x0500, "09d300010000010000"),
            ("024edb020000010101040006000301d4016dc1", 0x4edb, 0x0006, "01d401"),
            ("024f69020000010101040406000718940a0000180173c3", 0x4f69, 0x0406, "18940a00001801"),
            ("024f69020000010101040400000818950a000021513b7fc7", 0x4f69, 0x0400, "18950a000021513b"),
            ("024f6902000001010104000600030196016ac0", 0x4f69, 0x0006, "019601"),
        ] {
            let m = parse_incoming(&hex(frame)).unwrap();
            assert_eq!((m.src, m.src_ep, m.dst_ep, m.profile, m.cluster), (src, 1, 1, 0x0104, cluster), "{frame}");
            assert_eq!(m.data, hex(data), "{frame}");
        }
    }

    #[test]
    fn incoming_with_lqi_and_rssi_tail() {
        let d = hex("1234020101040006000518010a0000ff10c8b0".replace(' ', "").as_str());
        // без режима адреса: src, эпы, профиль, кластер, длина 5, данные «1801 0a00 00» не тот случай — проверяем, что не паникует
        let _ = parse_incoming(&d);
        let d2 = hex("0256780b010104000600071802 0a0000 1001 c4".replace(' ', "").as_str());
        let m = parse_incoming(&d2).unwrap();
        assert_eq!((m.src, m.src_ep, m.cluster), (0x5678, 0x0b, 0x0006));
        assert_eq!(m.lqi, Some(0xc4));
    }

    #[test]
    fn identify_asks_to_blink_for_a_few_seconds() {
        assert_eq!(identify_seconds(&json!(true)), Some(5));
        assert_eq!(identify_seconds(&json!(10)), Some(10));
        assert_eq!(identify_seconds(&json!(500)), Some(30));
        assert_eq!(identify_seconds(&json!(0)), Some(1));
        assert_eq!(identify_seconds(&json!(false)), None);
        assert_eq!(identify_seconds(&json!("5")), None);
        // кадр: команда кластера, без ответа по умолчанию, номер, команда 0x00, 5 секунд
        let f = zcl::frame(true, None, 7, IDENTIFY_CMD, &identify_payload(5));
        assert_eq!(f, vec![0x11, 7, 0x00, 5, 0]);
        let ep = |id, inputs: Vec<u16>| Endpoint { id, profile: 0x0104, device: 0x0100, inputs, outputs: vec![] };
        let lamp = [ep(1, vec![0x0000, 0x0006]), ep(2, vec![0x0000, 0x0003, 0x0006])];
        assert_eq!(identify_ep(&lamp), Some(2));
        assert_eq!(identify_ep(&[ep(1, vec![0x0000, 0x0006, 0xEF00])]), None);
    }

    #[test]
    fn girier_midi_descriptors() {
        for raw in [
            "1234090012341a0101040051010800000006000300040005e0010b0407020051ff",
            "23450a0023451a0101040051010800000006000300040005e0010b04070200794f",
            "34560b0034561a0101040051010800000006000300040005e0010b04070200dfa0",
        ] {
            let mut d = hex(raw);
            let e = parse_simple_desc(&d, 1).unwrap();
            assert_eq!((e.id, e.profile, e.device), (1, 0x0104, 0x0051));
            assert_eq!(e.inputs, vec![0, 6, 3, 4, 5, 0xe001, 0x0b04, 0x0702]);
            assert!(e.outputs.is_empty());
            assert!(parse_simple_desc(&d, 2).is_none());
            assert!(parse_simple_desc(&d[..d.len() - 1], 1).is_none());
            d[6] -= 1;
            assert!(parse_simple_desc(&d, 1).is_none());
        }
    }

    #[test]
    fn endpoint_lists() {
        assert_eq!(tail_list(&hex("0100123402010b")), Some(vec![0x01, 0x0b]));
        // BE: эп 1, профиль 0104, тип 0100, версия 1, 2 входных (0000, 0006), 1 выходной (0019)
        let d = hex("0000123412010104010001020000000601 0019".replace(' ', "").as_str());
        let e = parse_simple_desc(&d, 1).unwrap();
        assert_eq!(e.inputs, vec![0x0000, 0x0006]);
        assert_eq!(e.outputs, vec![0x0019]);
        // LE-вариант
        let d = hex("01040100010102000006000119 00".replace(' ', "").as_str());
        let e = parse_simple_desc(&d, 1).unwrap();
        assert_eq!(e.profile, 0x0104);
        assert_eq!(e.inputs, vec![0x0000, 0x0006]);
    }
}
