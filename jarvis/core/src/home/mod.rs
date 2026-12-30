//! Свой умный дом Джарвиса без Home Assistant: Zigbee-устройства на модуле колонки, сценарии и голос.
//! Другие источники (HA, Яндекс, Xiaomi, Smart Life) остаются плагинами; сценарии могут звать и их
//! через действие «команда».

pub mod hci;
pub mod library;
pub mod manage;
pub mod scenarios;
pub mod voice;
pub mod zcl;
pub mod zigbee;

use crate::settings::write_atomic;
use scenarios::{Scenario, Trigger};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, Weak, atomic::{AtomicBool, Ordering}, mpsc},
    time::{Duration, Instant},
};
use zigbee::{Coordinator, Endpoint, Event};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Device {
    pub id: String,
    pub ieee: String,
    #[serde(default)]
    pub nwk: u16,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub room: String,
    #[serde(default)]
    pub manufacturer: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exposes: Vec<String>,
    #[serde(default)]
    pub endpoints: Vec<Endpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_type: Option<u16>,
    #[serde(default)]
    pub interviewed: bool,
    #[serde(default)]
    pub state: Map<String, Value>,
    #[serde(default)]
    pub last_seen: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lqi: Option<u8>,
    /// Имя придумали мы, а не хозяин — его можно уточнять после опроса.
    #[serde(default)]
    pub auto_name: bool,
    /// Это вторая (третья…) клавиша выключателя: номер её канала Zigbee.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<u8>,
    // Разрешение забыть устройство действует только до следующего сообщения или перезапуска.
    #[serde(skip)]
    pub(crate) leave_failed: bool,
}

impl Device {
    fn has_in(&self, c: u16) -> bool {
        self.endpoints.iter().any(|e| e.inputs.contains(&c))
    }
    fn has_out(&self, c: u16) -> bool {
        self.endpoints.iter().any(|e| e.outputs.contains(&c))
    }
}

pub fn infer_kind(d: &Device) -> &'static str {
    use zcl::cluster::*;
    let model = d.model.to_lowercase();
    let light_type = d.endpoints.iter().any(|e| (0x0100..=0x010D).contains(&e.device) || (0x0200..=0x0210).contains(&e.device));
    if d.has_in(ON_OFF) && (d.has_in(COLOR) || light_type || (d.has_in(LEVEL) && !model.contains("dimmer") && !model.contains("switch"))) {
        return "light";
    }
    if d.has_in(ON_OFF) {
        let plug = d.has_in(ELECTRICAL) || d.has_in(METERING) || model.contains("plug") || d.endpoints.iter().any(|e| matches!(e.device, 0x0009 | 0x0051));
        return if plug { "socket" } else { "switch" };
    }
    if d.has_in(MULTISTATE_INPUT)
        || d.has_out(ON_OFF)
        || d.has_out(SCENES)
        || ["remote", "button", "sensor_switch", "switch"].iter().any(|k| model.contains(k))
    {
        return "button";
    }
    if [TEMPERATURE, HUMIDITY, PRESSURE, ILLUMINANCE, OCCUPANCY, IAS_ZONE].iter().any(|c| d.has_in(*c)) || model.contains("sensor") || model.contains("weather") {
        return "sensor";
    }
    if d.endpoints.is_empty() { "" } else { "other" }
}

/// Клавиши выключателя: каждая сидит на своём канале с командой «включить». Первая — само устройство `id`,
/// остальные — отдельные устройства `id:канал` со своим именем, комнатой и состоянием (#320).
fn split_keys(ds: &mut BTreeMap<String, Device>, id: &str) {
    let Some(main) = ds.get(id).filter(|d| d.key.is_none()).cloned() else { return };
    // Старые кнопки Aqara тоже показывают ON_OFF, но включать в них нечего. Канал 242 — служебный.
    if !matches!(main.kind.as_str(), "light" | "socket" | "switch") || main.model.contains("sensor_") {
        return;
    }
    let keys = main.endpoints.iter().filter(|e| e.id < 242 && e.inputs.contains(&zcl::cluster::ON_OFF)).skip(1);
    for e in keys {
        let id = format!("{id}:{}", e.id);
        if !ds.contains_key(&id) {
            let base = main.name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end();
            let name = (2..).map(|n| format!("{base} {n}")).find(|n| ds.values().all(|d| d.name != *n)).unwrap();
            ds.insert(id.clone(), Device {
                id: id.clone(),
                ieee: main.ieee.clone(),
                key: Some(e.id),
                name,
                auto_name: true,
                room: main.room.clone(),
                kind: main.kind.clone(),
                last_seen: main.last_seen,
                ..Default::default()
            });
        }
        let d = ds.get_mut(&id).unwrap();
        d.nwk = main.nwk;
        d.manufacturer = main.manufacturer.clone();
        d.model = main.model.clone();
        d.interviewed = main.interviewed;
        d.endpoints = vec![e.clone()];
        d.exposes = library::derive_exposes(d, None);
    }
}

pub fn default_name(d: &Device) -> String {
    use zcl::cluster::*;
    match d.kind.as_str() {
        "light" => if d.has_in(COLOR) { "Цветная лампа" } else { "Лампа" }.into(),
        "socket" => "Розетка".into(),
        "switch" => "Реле".into(),
        "button" => "Кнопка".into(),
        "sensor" => match d.zone_type {
            Some(0x0015) => "Датчик открытия".into(),
            Some(0x000D) => "Датчик движения".into(),
            Some(0x002A) => "Датчик протечки".into(),
            Some(0x0028) => "Датчик дыма".into(),
            Some(0x002B) => "Датчик газа".into(),
            _ if d.has_in(OCCUPANCY) || d.model.contains("motion") => "Датчик движения".into(),
            _ if d.has_in(TEMPERATURE) || d.model.contains("weather") || d.model.contains("sensor_ht") => "Датчик климата".into(),
            _ if d.has_in(ILLUMINANCE) => "Датчик освещённости".into(),
            _ => "Датчик".into(),
        },
        _ => "Новое устройство".into(),
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    devices: BTreeMap<String, Device>,
}

pub struct Hooks {
    pub rt: tokio::runtime::Handle,
    pub now: Arc<dyn Fn() -> jiff::Zoned + Send + Sync>,
    pub say: Arc<dyn Fn(String) + Send + Sync>,
    pub music: Arc<dyn Fn(String) -> crate::plugins::BoxFut<String> + Send + Sync>,
    pub music_ctl: Arc<dyn Fn(String) -> crate::plugins::BoxFut<String> + Send + Sync>,
    /// Любая команда умного дома голосом через другие источники (HA, Яндекс, Xiaomi…).
    pub command: Arc<dyn Fn(String) -> crate::plugins::BoxFut<String> + Send + Sync>,
    pub plugin: Arc<dyn Fn(String, String) -> crate::plugins::BoxFut<Result<(), String>> + Send + Sync>,
    /// Действие над устройством Home Assistant: {entity_id, action, brightness_pct, …}.
    pub ha: Arc<dyn Fn(Value) -> crate::plugins::BoxFut<Result<(), String>> + Send + Sync>,
    pub volume: Arc<dyn Fn(i64) + Send + Sync>,
    pub room: Arc<dyn Fn() -> String + Send + Sync>,
}

pub(crate) enum Signal {
    Changed { device: String, property: String, value: Value },
    Button { device: String, action: String },
    Run { id: String, reason: String },
    /// Событие колонки: будильник, двойное касание.
    Event { kind: &'static str, minutes: u16 },
}

pub struct Home {
    /// Модуль Zigbee говорит по EZSP (часть Станций 2). Точно известно после запуска координатора.
    ezsp: AtomicBool,
    dir: PathBuf,
    library: Arc<library::Library>,
    devices: Mutex<BTreeMap<String, Device>>,
    scenarios: Mutex<Vec<Scenario>>,
    zigbee: Mutex<Option<Arc<Coordinator>>>,
    zigbee_note: Mutex<String>,
    zigbee_start_enabled: AtomicBool,
    log: Mutex<VecDeque<(i64, String)>>,
    pub(crate) hooks: OnceLock<Hooks>,
    signals: Mutex<Option<mpsc::Sender<Signal>>>,
    /// Когда записать накопленные показания.
    dirty: Mutex<Option<Instant>>,
    frozen: AtomicBool,
    /// Пишем по одному: временный файл у всех общий, и две записи сразу испортили бы список устройств.
    saving: Mutex<()>,
    me: OnceLock<Weak<Home>>,
}

static HOME: OnceLock<Arc<Home>> = OnceLock::new();

pub fn get() -> Option<Arc<Home>> {
    HOME.get().cloned()
}

/// Ядро останавливается: дописать последние показания.
pub fn save_now() {
    if let Some(h) = HOME.get().filter(|h| h.dirty.lock().unwrap().is_some()) {
        h.save_devices();
    }
}

/// Колонку готовят к продаже: стёртые устройства не должны записаться снова.
pub fn stop_saving() {
    if let Some(h) = HOME.get() {
        let _one = h.saving.lock().unwrap(); // начатая запись пусть закончится до стирания
        h.frozen.store(true, Ordering::SeqCst);
    }
}

/// Ядро останавливается: модуль EZSP Станции 2 должен закрыть сопряжение и отпустить порт.
pub(crate) async fn stop_station2() {
    let coordinator = get().and_then(|h| h.zigbee.lock().unwrap().clone());
    if let Some(c) = coordinator {
        c.stop_station2().await;
    }
}

fn now_s() -> i64 {
    jiff::Timestamp::now().as_second()
}

const ZIGBEE_DISABLED_NOTE: &str = "Встроенный Zigbee выключен в настройках.";

/// Почему встроенный Zigbee не запускается на этой загрузке. `None` — можно запускать.
fn zigbee_start_block_note(hardware: bool, no_alice: bool, enabled: bool) -> Option<&'static str> {
    if !hardware {
        return Some("На этой колонке нет модуля Zigbee.");
    }
    if !enabled {
        return Some(ZIGBEE_DISABLED_NOTE);
    }
    if !no_alice {
        return Some("Zigbee работает в режиме без Алисы: сейчас модулем пользуется Алиса.");
    }
    None
}

impl Home {
    pub fn open(dir: PathBuf) -> Arc<Self> {
        Self::open_for_model(dir, zigbee::is_station2())
    }

    fn open_for_model(dir: PathBuf, ezsp: bool) -> Arc<Self> {
        let library = Arc::new(library::Library::load(&dir));
        let mut store: Store = std::fs::read(dir.join("home-devices.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        for d in store.devices.values_mut() {
            if d.exposes.is_empty() {
                let prof = library.match_device(&d.model, &d.manufacturer);
                d.exposes = library::derive_exposes(d, prof);
            }
        }
        for id in store.devices.keys().cloned().collect::<Vec<_>>() {
            split_keys(&mut store.devices, &id);
        }
        let scenarios: Vec<Scenario> = std::fs::read(dir.join("home-scenarios.json")).map(|b| scenarios::from_file(&b)).unwrap_or_default();
        let h = Arc::new(Self {
            ezsp: AtomicBool::new(ezsp),
            dir,
            library,
            devices: Mutex::new(store.devices),
            scenarios: Mutex::new(scenarios),
            zigbee: Mutex::new(None),
            zigbee_note: Mutex::new(String::new()),
            zigbee_start_enabled: AtomicBool::new(true),
            log: Mutex::new(VecDeque::new()),
            hooks: OnceLock::new(),
            signals: Mutex::new(None),
            dirty: Mutex::new(None),
            frozen: AtomicBool::new(false),
            saving: Mutex::new(()),
            me: OnceLock::new(),
        });
        let _ = h.me.set(Arc::downgrade(&h));
        let _ = HOME.set(h.clone());
        h
    }

    /// Запустить сценарии и (если можно) Zigbee. `no_alice` — колонка работает без Алисы,
    /// `zigbee_enabled` — сохранённая настройка встроенного Zigbee на момент старта.
    pub fn start(self: &Arc<Self>, hooks: Hooks, no_alice: bool, zigbee_enabled: bool) {
        self.zigbee_start_enabled.store(zigbee_enabled, Ordering::Relaxed);
        let _ = self.hooks.set(hooks);
        let (tx, rx) = mpsc::channel();
        *self.signals.lock().unwrap() = Some(tx);
        scenarios::spawn_engine(Arc::downgrade(self), rx);
        let w = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("home-save".into()).stack_size(128 * 1024).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let Some(h) = w.upgrade() else { return };
                let due = h.dirty.lock().unwrap().is_some_and(|at| at <= Instant::now());
                if due {
                    h.save_devices();
                }
            }
        });
        if let Some(note) = zigbee_start_block_note(zigbee::hardware_present(), no_alice, zigbee_enabled) {
            *self.zigbee_note.lock().unwrap() = note.into();
            return;
        }
        let w = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("zigbee-start".into()).stack_size(256 * 1024).spawn(move || {
            for attempt in 0..30 {
                let Some(h) = w.upgrade() else { return };
                if zigbee::alice_owns_radio() {
                    *h.zigbee_note.lock().unwrap() = "Модулем Zigbee пользуется Алиса. Жду, пока она остановится.".into();
                    drop(h);
                    std::thread::sleep(Duration::from_secs(10));
                    continue;
                }
                let sink: Weak<dyn zigbee::Sink> = w.clone();
                match Coordinator::open(sink) {
                    Ok(c) => {
                        *h.zigbee_note.lock().unwrap() = String::new();
                        h.ezsp.store(c.is_ezsp(), Ordering::Relaxed);
                        *h.zigbee.lock().unwrap() = Some(c.clone());
                        // устройства, которые не успели опросить
                        let ezsp = h.ezsp();
                        let todo: Vec<_> = h.devices.lock().unwrap().values()
                            .filter(|d| d.nwk != 0 && d.key.is_none() && d.poll_kind(ezsp).is_some())
                            .map(|d| (d.ieee.clone(), d.nwk))
                            .collect();
                        for (ieee, nwk) in todo {
                            c.spawn_interview(ieee, nwk);
                        }
                        // Устройства IAS Zone без типа зоны (сонные датчики): дочитать, когда проснутся.
                        let zones: Vec<(String, u16, Vec<Endpoint>)> = h
                            .devices
                            .lock()
                            .unwrap()
                            .values()
                            .filter(|d| d.zone_type.is_none() && d.nwk != 0 && d.endpoints.iter().any(|e| e.inputs.contains(&zcl::cluster::IAS_ZONE)))
                            .map(|d| (d.ieee.clone(), d.nwk, d.endpoints.clone()))
                            .collect();
                        for (ieee, nwk, eps) in zones {
                            c.spawn_zone_learn(ieee, nwk, eps);
                        }
                        h.push_log("Zigbee запущен");
                        return;
                    }
                    Err(e) => {
                        log::warn!("zigbee: запуск не удался ({attempt}): {}", e.text);
                        *h.zigbee_note.lock().unwrap() = format!("Zigbee не запустился: {}", e.text);
                        if !e.again {
                            return;
                        }
                    }
                }
                drop(h);
                std::thread::sleep(Duration::from_secs(20));
            }
        });
    }

    /// Значение `zigbee_enabled`, с которым запущен текущий jarvisd.
    pub fn zigbee_enabled_at_start(&self) -> bool {
        self.zigbee_start_enabled.load(Ordering::Relaxed)
    }

    fn me(&self) -> Option<Arc<Home>> {
        self.me.get().and_then(Weak::upgrade)
    }

    pub fn push_log(&self, s: &str) {
        let mut l = self.log.lock().unwrap();
        if l.len() >= 60 {
            l.pop_front();
        }
        l.push_back((now_s(), s.to_string()));
    }

    fn save_devices(&self) {
        let _one = self.saving.lock().unwrap();
        *self.dirty.lock().unwrap() = None;
        if self.frozen.load(Ordering::SeqCst) { return; }
        let store = Store { devices: self.devices.lock().unwrap().clone() };
        if let Err(e) = self.write_devices(&store) {
            log::warn!("zigbee: {e}");
            self.mark_dirty(Duration::from_secs(20));
        }
    }

    fn ezsp(&self) -> bool {
        self.ezsp.load(Ordering::Relaxed)
    }

    fn write_devices(&self, store: &Store) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(store).map_err(|e| e.to_string())?;
        write_atomic(&self.dir.join("home-devices.json"), &data, 0o600)
            .map_err(|e| format!("Не удалось сохранить список устройств: {e}"))
    }

    fn mark_dirty(&self, wait: Duration) {
        let at = Instant::now() + wait;
        let mut d = self.dirty.lock().unwrap();
        if d.is_none_or(|earlier| at < earlier) {
            *d = Some(at);
        }
    }

    pub(crate) fn save_scenarios(&self) {
        let _one = self.saving.lock().unwrap();
        if self.frozen.load(Ordering::SeqCst) { return; }
        let list = self.scenarios.lock().unwrap().clone();
        if let Ok(b) = serde_json::to_vec_pretty(&scenarios::to_file(&list)) {
            let _ = write_atomic(&self.dir.join("home-scenarios.json"), &b, 0o600);
        }
    }

    pub(crate) fn signal(&self, s: Signal) {
        if let Some(tx) = self.signals.lock().unwrap().as_ref() {
            let _ = tx.send(s);
        }
    }

    pub fn devices(&self) -> Vec<Device> {
        self.devices.lock().unwrap().values().cloned().collect()
    }

    pub fn device(&self, id: &str) -> Option<Device> {
        self.devices.lock().unwrap().get(id).cloned()
    }

    pub fn scenarios(&self) -> Vec<Scenario> {
        self.scenarios.lock().unwrap().clone()
    }

    pub fn snapshot(&self) -> Value {
        let z = self.zigbee.lock().unwrap().clone();
        let mut zigbee = match &z {
            Some(c) if c.is_ezsp() => {
                let i = c.info.lock().unwrap().clone();
                json!({"available":true, "running":i.formed, "channel":i.channel, "permit_left":c.permit_left(),
                    "polls": c.poll_statuses(),
                    "note": if i.formed { "" } else { "Связь с Zigbee прервана. Проверьте журнал и перезапустите Джарвиса." }})
            }
            Some(c) => {
                let i = c.info.lock().unwrap().clone();
                json!({"available": true, "running": true, "channel": i.channel, "pan": format!("{:04X}", i.pan),
                    "permit_left": c.permit_left(), "note": ""})
            }
            None => json!({"available": zigbee::hardware_present(), "running": false, "permit_left": 0, "note": self.zigbee_note.lock().unwrap().clone()}),
        };
        if zigbee::is_station2() {
            zigbee["trial"] = json!(true);
        }
        let devices = self.devices();
        if self.ezsp() {
            zigbee["driver"] = json!("ezsp");
            zigbee["can_forget"] = json!(devices.iter().filter(|d| d.leave_failed).map(|d| &d.id).collect::<Vec<_>>());
        }
        let log: Vec<Value> = self.log.lock().unwrap().iter().rev().take(30).map(|(t, s)| json!({"at": t, "text": s})).collect();
        json!({"zigbee": zigbee, "devices": devices, "scenarios": self.scenarios(), "log": log})
    }

    /// Сколько секунд искать устройства: пределы у модулей разные.
    pub fn permit_seconds(&self, input: &Value) -> Result<u16, &'static str> {
        zigbee::permit_seconds(input, self.ezsp())
    }

    pub fn permit(&self, seconds: u16) -> Result<(), String> {
        if !self.zigbee_enabled_at_start() {
            return Err(ZIGBEE_DISABLED_NOTE.into());
        }
        let c = self.zigbee.lock().unwrap().clone().ok_or_else(|| self.not_running())?;
        c.permit_join(seconds)?;
        self.push_log(if seconds > 0 { "Поиск новых устройств Zigbee" } else { "Поиск устройств остановлен" });
        Ok(())
    }

    fn not_running(&self) -> String {
        let n = self.zigbee_note.lock().unwrap().clone();
        if n.is_empty() { "Zigbee ещё запускается.".into() } else { n }
    }

    pub fn update_device(&self, id: &str, patch: &Value) -> Result<Device, String> {
        let mut ds = self.devices.lock().unwrap();
        let d = ds.get_mut(id).ok_or("устройство не найдено")?;
        if let Some(n) = patch.get("name").and_then(Value::as_str) {
            let n = n.trim();
            if !n.is_empty() {
                d.name = n.chars().take(60).collect();
                d.auto_name = false;
            }
        }
        if let Some(r) = patch.get("room").and_then(Value::as_str) {
            d.room = r.trim().chars().take(40).collect();
        }
        if let Some(k) = patch.get("kind").and_then(Value::as_str).filter(|k| ["light", "socket", "switch", "sensor", "button", "other"].contains(k)) {
            d.kind = k.into();
        }
        let out = d.clone();
        drop(ds);
        self.save_devices();
        Ok(out)
    }

    pub fn remove_device(&self, id: &str) -> Result<(), String> {
        if self.device(id).is_none() {
            return Err("устройство не найдено".into());
        }
        if !self.zigbee_enabled_at_start() {
            return Err(ZIGBEE_DISABLED_NOTE.into());
        }
        let d = {
            let mut ds = self.devices.lock().unwrap();
            let d = ds.get(id).cloned().ok_or("устройство не найдено")?;
            if d.key.is_some() {
                let main = ds.get(&format!("zb:{}", d.ieee)).map_or("", |m| m.name.as_str());
                return Err(format!("Это клавиша выключателя «{main}». Удалите его, и она уйдёт вместе с ним."));
            }
            if !self.ezsp() {
                ds.retain(|_, x| x.id != d.id && (x.key.is_none() || x.ieee != d.ieee));
            }
            d
        };
        if self.ezsp() {
            let c = self.zigbee.lock().unwrap().clone().ok_or_else(|| self.not_running())?;
            if let Err(e) = c.leave(&d.ieee, d.nwk) {
                if let Some(current) = self.devices.lock().unwrap().get_mut(id)
                    && current.nwk == d.nwk && current.last_seen == d.last_seen
                {
                    current.leave_failed = true;
                }
                return Err(e);
            }
            self.devices.lock().unwrap().retain(|_, x| x.ieee != d.ieee);
        } else if let Some(c) = self.zigbee.lock().unwrap().clone() {
            let _ = c.leave(&d.ieee, d.nwk);
        }
        self.save_devices();
        self.push_log(&format!("Удалено: {}", d.name));
        Ok(())
    }

    /// Удаляет только локальные данные. Радиокоманд и изменений сценариев нет.
    pub fn forget_device(&self, id: &str, nwk: u16, last_seen: i64) -> Result<(), String> {
        if !self.ezsp() {
            return Err("Локальное удаление доступно только на Станции 2".into());
        }
        let d = {
            // Сериализуем запись с фоновым сохранением. При ошибке карточка остаётся в памяти.
            let _one = self.saving.lock().unwrap();
            if self.frozen.load(Ordering::SeqCst) {
                return Err("Список устройств уже стирается".into());
            }
            let mut devices = self.devices.lock().unwrap();
            let d = devices.get(id).ok_or("Устройство не найдено")?;
            if d.key.is_some() || !d.leave_failed || d.nwk != nwk || d.last_seen != last_seen {
                return Err("Состояние устройства изменилось. Повторите удаление.".into());
            }
            let d = d.clone();
            let mut store = Store { devices: devices.clone() };
            store.devices.retain(|_, other| other.ieee != d.ieee);
            self.write_devices(&store)?;
            *devices = store.devices;
            d
        };
        if let Some(c) = self.zigbee.lock().unwrap().clone() {
            c.forget_local(&d.ieee);
        }
        self.push_log(&format!("Удалено из YaJarvis: {}", d.name));
        Ok(())
    }

    /// Выполнить команду на устройстве (блокирующе — вызывать из потока или spawn_blocking).
    pub fn control(&self, id: &str, cmd: &Value) -> Result<(), String> {
        let d = self.device(id).ok_or("устройство не найдено")?;
        if !self.zigbee_enabled_at_start() {
            return Err(ZIGBEE_DISABLED_NOTE.into());
        }
        let c = self.zigbee.lock().unwrap().clone().ok_or_else(|| self.not_running())?;
        let mut cmd = cmd.clone();
        if cmd.get("brightness").is_some() || cmd.get("color").is_some() || cmd.get("temperature_k").is_some() {
            // яркость и цвет включают лампу сами (move to level with on/off), но не всякая лампа так умеет
            if d.state.get("on") == Some(&json!(false)) && cmd.get("on").is_none() {
                cmd["on"] = json!(true);
            }
        }
        if self.ezsp() {
            c.verify(d.nwk, &d.ieee)?;
            if cmd == json!({"refresh": true}) {
                return c.read_device(d.nwk, &d.endpoints);
            }
        }
        zigbee::control(&c, d.nwk, &d.endpoints, &d.model, &d.manufacturer, Some(&self.library), &cmd)?;
        let mut patch = Map::new();
        for k in ["on", "brightness", "temperature_k", "target_temperature", "system_mode", "child_lock"] {
            if let Some(v) = cmd.get(k) {
                patch.insert(k.into(), v.clone());
            }
        }
        if cmd.get("toggle") == Some(&json!(true)) {
            patch.insert("on".into(), json!(d.state.get("on") != Some(&json!(true))));
        }
        if let Some(c) = cmd.get("color") {
            patch.insert("color".into(), c.clone());
        }
        self.merge_state(id, patch, None, true);
        Ok(())
    }

    fn merge_state(&self, id: &str, patch: Map<String, Value>, lqi: Option<u8>, local: bool) {
        let mut changed = vec![];
        {
            let mut ds = self.devices.lock().unwrap();
            let Some(d) = ds.get_mut(id) else { return };
            if !local {
                d.leave_failed = false;
                d.last_seen = now_s();
                if lqi.is_some() {
                    d.lqi = lqi;
                }
            }
            for (k, v) in patch {
                if d.state.get(&k) != Some(&v) {
                    changed.push((k.clone(), v.clone()));
                    d.state.insert(k, v);
                }
            }
        }
        if !changed.is_empty() {
            // Розетка присылает мощность каждые несколько секунд, а запись изнашивает флеш-память. А вот
            // дверь о себе напомнит, только когда её снова откроют.
            let measured = !local && changed.iter().all(|(_, v)| v.is_number());
            self.mark_dirty(Duration::from_secs(if measured { 600 } else { 20 }));
        }
        for (property, value) in changed {
            self.signal(Signal::Changed { device: id.to_string(), property, value });
        }
    }

    pub fn find_by_ieee(&self, ieee: &str) -> Option<String> {
        let id = format!("zb:{ieee}");
        self.devices.lock().unwrap().contains_key(&id).then_some(id)
    }

    pub fn save_scenario(&self, mut s: Scenario) -> Result<Scenario, String> {
        s.normalize()?;
        if s.id.is_empty() {
            s.id = crate::settings::rand_hex(4);
        }
        {
            let mut l = self.scenarios.lock().unwrap();
            match l.iter_mut().find(|x| x.id == s.id) {
                Some(x) => {
                    let last = x.last_run;
                    *x = s.clone();
                    x.last_run = last;
                }
                None => l.push(s.clone()),
            }
        }
        self.save_scenarios();
        Ok(s)
    }

    pub fn delete_scenario(&self, id: &str) -> Result<(), String> {
        let mut l = self.scenarios.lock().unwrap();
        let n = l.len();
        l.retain(|s| s.id != id);
        if l.len() == n {
            return Err("сценарий не найден".into());
        }
        drop(l);
        self.save_scenarios();
        Ok(())
    }

    pub fn run_scenario(&self, id: &str, reason: &str) -> Result<String, String> {
        let s = self.scenarios.lock().unwrap().iter().find(|s| s.id == id).cloned().ok_or("сценарий не найден")?;
        self.signal(Signal::Run { id: id.into(), reason: reason.into() });
        Ok(s.name)
    }

    /// За сколько минут до будильника ждут сценарии. Спрашивают раз в секунду, поэтому без копии списка.
    pub fn alarm_leads(&self) -> Vec<u16> {
        scenarios::alarm_leads(&self.scenarios.lock().unwrap())
    }

    /// Событие колонки для сценариев. true — хотя бы один сценарий сейчас выполнит свои условия.
    pub fn fire_event(&self, kind: &'static str, minutes: u16) -> bool {
        let ready = self.hooks.get().is_some_and(|hooks| {
            let now = (hooks.now)();
            scenarios::event_targets(&self.scenarios(), kind, minutes).iter().any(|s| scenarios::conditions_hold(self, s, &now))
        });
        self.signal(Signal::Event { kind, minutes });
        ready
    }

    /// Фразы голосовых сценариев (для быстрого пути и подсказок распознаванию).
    pub fn phrases(&self) -> Vec<String> {
        self.scenarios
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.enabled)
            .flat_map(|s| s.triggers.iter())
            .filter_map(|t| match t {
                Trigger::Phrase { phrases } => Some(phrases.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// Строка для инструкций модели: что есть дома и в каком состоянии.
    pub fn context(&self) -> String {
        let ds = self.devices();
        let sc = self.scenarios();
        if ds.is_empty() && sc.is_empty() {
            return String::new();
        }
        let mut b = String::from("\nУстройства умного дома Джарвиса (управляй через home_control):");
        for d in ds.iter().filter(|d| !d.kind.is_empty()) {
            let st = voice::state_brief(d);
            let room = if d.room.is_empty() { String::new() } else { format!(", {}", d.room) };
            b += &format!("\n- {} (id={}, {}{room}){}", d.name, d.id, voice::kind_title(&d.kind), if st.is_empty() { String::new() } else { format!(": {st}") });
        }
        let named: Vec<String> = sc.iter().filter(|s| s.enabled).map(|s| format!("«{}» (id={})", s.name, s.id)).collect();
        if !named.is_empty() {
            b += &format!("\nСценарии Джарвиса (запуск через home_control scenario_id): {}.", named.join(", "));
        }
        b
    }

    pub fn has_anything(&self) -> bool {
        !self.devices.lock().unwrap().is_empty() || !self.scenarios.lock().unwrap().is_empty()
    }

    pub fn zigbee_unknown(&self) -> Vec<String> {
        self.zigbee.lock().unwrap().as_ref().map(|c| c.unknown.lock().unwrap().iter().cloned().collect()).unwrap_or_default()
    }
}

impl Device {
    fn climate_ready(&self) -> bool {
        self.model == "TS0201" && ["temperature", "humidity"].iter().all(|key| self.state.get(*key).is_some_and(Value::is_number))
    }

    fn poll_kind(&self, ezsp: bool) -> Option<zigbee::PollKind> {
        if !self.interviewed {
            return Some(zigbee::PollKind::Interview);
        }
        if ezsp && self.model == "TS0201" && !self.climate_ready() {
            return Some(zigbee::PollKind::Readings);
        }
        None
    }
}

impl zigbee::Sink for Home {
    fn poll_kind(&self, ieee: &str, nwk: u16) -> Option<zigbee::PollKind> {
        self.devices.lock().unwrap().get(&format!("zb:{ieee}")).filter(|d| d.nwk == nwk).and_then(|d| d.poll_kind(self.ezsp()))
    }

    fn zigbee(&self, ev: Event) {
        match ev {
            Event::Joined { ieee, nwk } => {
                let id = format!("zb:{ieee}");
                let fresh = {
                    let mut ds = self.devices.lock().unwrap();
                    if self.ezsp() {
                        for old in ds.values_mut().filter(|d| d.nwk == nwk && d.ieee != ieee) {
                            old.nwk = 0;
                            old.leave_failed = false;
                        }
                    }
                    let fresh = !ds.contains_key(&id);
                    let d = ds.entry(id.clone()).or_insert_with(|| Device {
                        id: id.clone(),
                        ieee: ieee.clone(),
                        name: "Новое устройство".into(),
                        auto_name: true,
                        ..Default::default()
                    });
                    d.nwk = nwk;
                    d.leave_failed = false;
                    d.last_seen = now_s();
                    for key in ds.values_mut().filter(|d| d.key.is_some() && d.ieee == ieee) {
                        key.nwk = nwk;
                    }
                    fresh
                };
                if fresh {
                    self.push_log("Найдено новое устройство Zigbee");
                }
                self.save_devices();
            }
            Event::Info { ieee, manufacturer, model, endpoints, zone_type, interviewed } => {
                let id = format!("zb:{ieee}");
                let mut done_name = None;
                let mut moved_state: Option<(String, Value)> = None;
                {
                    let mut ds = self.devices.lock().unwrap();
                    let Some(d) = ds.get_mut(&id) else { return };
                    if let Some(m) = manufacturer {
                        d.manufacturer = m;
                    }
                    if let Some(m) = model {
                        d.model = m;
                    }
                    if let Some(e) = endpoints {
                        d.endpoints = e;
                    }
                    if let Some(z) = zone_type {
                        d.zone_type = Some(z);
                        // Тип зоны узнали позже (сонный датчик): старое состояние `alarm`
                        // переносим в его свойство — `contact_open`, `motion`, `leak` …
                        let key = zcl::zone_key(Some(z));
                        if key != "alarm"
                            && let Some(v) = d.state.remove("alarm")
                        {
                            d.state.entry(key.to_string()).or_insert(v.clone());
                            moved_state = Some((key.to_string(), v));
                        }
                    }
                    let profile = self.library.match_device(&d.model, &d.manufacturer);
                    d.kind = profile
                        .map(|p| p.kind.as_str())
                        .filter(|k| !k.is_empty())
                        .unwrap_or_else(|| infer_kind(d))
                        .into();
                    d.exposes = library::derive_exposes(d, profile);
                    if d.auto_name {
                        let base = default_name(d);
                        if d.name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end() != base {
                            d.name = base;
                        }
                    }
                    if interviewed && (!self.ezsp() || !d.interviewed) {
                        d.interviewed = true;
                        done_name = Some(d.name.clone());
                    }
                }
                // Перенесённое из alarm состояние — тоже изменение для сценариев.
                if let Some((property, value)) = moved_state {
                    self.signal(Signal::Changed { device: id.clone(), property, value });
                }
                self.dedupe_name(&id);
                split_keys(&mut self.devices.lock().unwrap(), &id);
                if done_name.is_some() {
                    let n = self.device(&id).map(|d| d.name).unwrap_or_default();
                    self.push_log(&format!("Подключено: {n}"));
                }
                self.save_devices();
            }
            Event::State { ieee, endpoint, state, lqi } => {
                if let Some(id) = self.find_by_ieee(&ieee) {
                    let key = format!("{id}:{endpoint}");
                    if self.device(&key).is_some() {
                        self.merge_state(&key, state, lqi, false);
                        self.merge_state(&id, Map::new(), lqi, false); // выключатель на связи
                    } else {
                        self.merge_state(&id, state, lqi, false);
                    }
                    if self.ezsp() && self.devices.lock().unwrap().get(&id).is_some_and(|d| !d.interviewed && d.climate_ready()) {
                        self.zigbee(Event::Info { ieee, manufacturer: None, model: None, endpoints: None, zone_type: None, interviewed: true });
                    }
                }
            }
            Event::Action { ieee, action, endpoint } => {
                if let Some(id) = self.find_by_ieee(&ieee) {
                    let mut p = Map::new();
                    p.insert("action".into(), json!(action));
                    p.insert("action_at".into(), json!(now_s()));
                    if endpoint > 1 {
                        p.insert("action_button".into(), json!(endpoint));
                    }
                    self.merge_state(&id, p, None, false);
                    let action = if endpoint > 1 { format!("{action}_{endpoint}") } else { action };
                    self.signal(Signal::Button { device: id, action });
                }
            }
            Event::Left { ieee } => {
                if let Some(id) = self.find_by_ieee(&ieee) {
                    self.devices.lock().unwrap().retain(|_, d| d.id != id && (d.key.is_none() || d.ieee != ieee));
                    self.save_devices();
                    self.push_log("Устройство вышло из сети");
                }
            }
            Event::Log(s) => self.push_log(&s),
        }
    }

    fn lookup_nwk(&self, nwk: u16) -> Option<(String, Vec<Endpoint>, Option<u16>, String, String)> {
        self.devices
            .lock()
            .unwrap()
            .values()
            .find(|d| d.nwk == nwk && d.key.is_none())
            .map(|d| (d.ieee.clone(), d.endpoints.clone(), d.zone_type, d.model.clone(), d.manufacturer.clone()))
    }

    fn lookup_ieee(&self, ieee: &str) -> Option<(u16, Vec<Endpoint>, String)> {
        self.devices.lock().unwrap().get(&format!("zb:{ieee}")).map(|d| (d.nwk, d.endpoints.clone(), d.model.clone()))
    }

    fn library(&self) -> Option<Arc<library::Library>> {
        Some(self.library.clone())
    }
}

impl Home {
    /// «Лампа», «Лампа 2», «Лампа 3» — чтобы голосом можно было различить.
    fn dedupe_name(&self, id: &str) {
        let mut ds = self.devices.lock().unwrap();
        let Some(d) = ds.get(id) else { return };
        if !d.auto_name {
            return;
        }
        let base = d.name.clone();
        let taken: Vec<String> = ds.values().filter(|x| x.id != id).map(|x| x.name.clone()).collect();
        if !taken.contains(&base) {
            return;
        }
        let name = (2..).map(|n| format!("{base} {n}")).find(|n| !taken.contains(n)).unwrap();
        if let Some(d) = ds.get_mut(id) {
            d.name = name;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(inputs: &[u16], outputs: &[u16], device: u16) -> Endpoint {
        Endpoint { id: 1, profile: 0x0104, device, inputs: inputs.to_vec(), outputs: outputs.to_vec() }
    }

    #[test]
    fn kinds() {
        use zcl::cluster::*;
        let mut d = Device { endpoints: vec![ep(&[0, ON_OFF, LEVEL, COLOR], &[], 0x010D)], ..Default::default() };
        assert_eq!(infer_kind(&d), "light");
        d.endpoints = vec![ep(&[0, ON_OFF, ELECTRICAL, METERING], &[], 0x0051)];
        assert_eq!(infer_kind(&d), "socket");
        d.endpoints = vec![ep(&[0, ON_OFF], &[], 0x0100)];
        assert_eq!(infer_kind(&d), "light");
        d.endpoints = vec![ep(&[0, ON_OFF], &[], 0x0002)];
        assert_eq!(infer_kind(&d), "switch");
        d.endpoints = vec![ep(&[0, POWER], &[ON_OFF, LEVEL], 0x0820)];
        assert_eq!(infer_kind(&d), "button");
        d.endpoints = vec![ep(&[0, POWER, TEMPERATURE, HUMIDITY], &[], 0x0302)];
        assert_eq!(infer_kind(&d), "sensor");
        d.kind = "sensor".into();
        assert_eq!(default_name(&d), "Датчик климата");
    }

    /// Сохраняют сразу из нескольких потоков, а список устройств каждый раз разной длины.
    #[test]
    fn devices_file_survives_saves_from_many_threads() {
        let dir = std::env::temp_dir().join(format!("jarvis-home-save-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let h = Home::open(dir.clone());
        std::thread::scope(|s| {
            for t in 0..6 {
                let h = &h;
                s.spawn(move || for i in 0..20 {
                    let id = format!("zb:{t}");
                    let mut ds = h.devices.lock().unwrap();
                    if i % 2 == 0 { ds.insert(id.clone(), Device { id, name: "Лампа ".repeat(200), ..Default::default() }); } else { ds.remove(&id); }
                    drop(ds);
                    h.save_devices();
                    let _one = h.saving.lock().unwrap();
                    let text = std::fs::read(h.dir.join("home-devices.json")).unwrap();
                    assert!(serde_json::from_slice::<Store>(&text).is_ok(), "файл испорчен");
                });
            }
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Мощность розетки может подождать, а открытую дверь и выключенный свет записываем скоро.
    #[test]
    fn only_measurements_wait_to_be_saved() {
        let dir = std::env::temp_dir().join(format!("jarvis-home-dirty-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let h = Home::open(dir.clone());
        h.devices.lock().unwrap().insert("zb:1".into(), Device { id: "zb:1".into(), ieee: "1".into(), ..Default::default() });
        let wait = |patch: Value, local: bool| {
            h.merge_state("zb:1", patch.as_object().unwrap().clone(), None, local);
            h.dirty.lock().unwrap().map(|at| at.saturating_duration_since(Instant::now()).as_secs())
        };
        assert_eq!(wait(json!({}), false), None);
        assert!(wait(json!({"power": 12.5}), false).is_some_and(|s| s > 500));
        assert!(wait(json!({"contact": false}), false).is_some_and(|s| s <= 20));
        assert!(wait(json!({"power": 13.5}), false).is_some_and(|s| s <= 20), "скорую запись измерение не откладывает");
        h.save_devices();
        assert_eq!(wait(json!({"power": 13.5}), false), None);
        assert!(wait(json!({"brightness": 40}), true).is_some_and(|s| s <= 20));
        // Подготовка к продаже: файл стёрли, и он не появляется снова.
        h.frozen.store(true, Ordering::SeqCst);
        std::fs::remove_file(dir.join("home-devices.json")).unwrap();
        h.save_devices();
        assert!(!dir.join("home-devices.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn zigbee_start_gate_and_disabled_permit() {
        assert_eq!(zigbee_start_block_note(false, true, true), Some("На этой колонке нет модуля Zigbee."));
        assert_eq!(zigbee_start_block_note(false, false, false), Some("На этой колонке нет модуля Zigbee."));
        assert_eq!(zigbee_start_block_note(true, true, false), Some(ZIGBEE_DISABLED_NOTE));
        assert_eq!(zigbee_start_block_note(true, false, false), Some(ZIGBEE_DISABLED_NOTE));
        assert_eq!(
            zigbee_start_block_note(true, false, true),
            Some("Zigbee работает в режиме без Алисы: сейчас модулем пользуется Алиса.")
        );
        assert_eq!(zigbee_start_block_note(true, true, true), None);

        let dir = std::env::temp_dir().join(format!("jarvis-home-zb-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&dir).unwrap();
        let h = Home::open(dir.clone());
        assert!(h.zigbee_enabled_at_start());
        h.zigbee_start_enabled.store(false, Ordering::Relaxed);
        assert!(!h.zigbee_enabled_at_start());
        assert_eq!(h.permit(180).unwrap_err(), ZIGBEE_DISABLED_NOTE);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn zigbee_disabled_at_start_keeps_devices_and_blocks_control_and_remove() {
        use zigbee::Sink;
        let dir = std::env::temp_dir().join(format!("jarvis-home-zb-dev-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&dir).unwrap();
        let h = Home::open(dir.clone());
        h.zigbee(Event::Joined { ieee: "00000000000000aa".into(), nwk: 0x1100 });
        let id = "zb:00000000000000aa";
        assert!(h.device(id).is_some());
        h.zigbee_start_enabled.store(false, Ordering::Relaxed);

        assert_eq!(h.control(id, &json!({"on": true})).unwrap_err(), ZIGBEE_DISABLED_NOTE);
        assert!(h.device(id).unwrap().state.is_empty());
        assert_eq!(h.remove_device(id).unwrap_err(), ZIGBEE_DISABLED_NOTE);
        assert!(h.device(id).is_some(), "запись устройства должна остаться");

        let d = h.update_device(id, &json!({"name": "Лампа в зале", "room": "Зал", "kind": "socket"})).unwrap();
        assert_eq!((d.name.as_str(), d.room.as_str(), d.kind.as_str()), ("Лампа в зале", "Зал", "socket"));
        let saved: Store = serde_json::from_slice(&std::fs::read(dir.join("home-devices.json")).unwrap()).unwrap();
        assert!(saved.devices.contains_key(id), "device-запись должна остаться в home-devices.json");

        assert_eq!(h.control("zb:нет", &json!({"on": true})).unwrap_err(), "устройство не найдено");
        assert_eq!(h.remove_device("zb:нет").unwrap_err(), "устройство не найдено");
        assert_eq!(h.remove_device(id).unwrap_err(), ZIGBEE_DISABLED_NOTE);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn names_are_unique_and_state_signals() {
        let dir = std::env::temp_dir().join(format!("jarvis-home-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&dir).unwrap();
        let h = Home::open(dir.clone());
        let (tx, rx) = mpsc::channel();
        *h.signals.lock().unwrap() = Some(tx);
        use zigbee::Sink;
        for ieee in ["0000000000000001", "0000000000000002"] {
            h.zigbee(Event::Joined { ieee: ieee.into(), nwk: 0x1000 });
            h.zigbee(Event::Info {
                ieee: ieee.into(),
                manufacturer: Some("IKEA".into()),
                model: Some("TRADFRI bulb".into()),
                endpoints: Some(vec![ep(&[0, 6, 8], &[], 0x0100)]),
                zone_type: None,
                interviewed: true,
            });
        }
        let mut names: Vec<String> = h.devices().into_iter().map(|d| d.name).collect();
        names.sort();
        assert_eq!(names, vec!["Лампа", "Лампа 2"]);
        let mut st = Map::new();
        st.insert("on".into(), json!(true));
        h.zigbee(Event::State { ieee: "0000000000000001".into(), endpoint: 1, state: st, lqi: Some(200) });
        match rx.try_recv().unwrap() {
            Signal::Changed { property, value, .. } => assert_eq!((property.as_str(), value), ("on", json!(true))),
            _ => panic!(),
        }
        h.zigbee(Event::Joined { ieee: "0000000000000003".into(), nwk: 0x1002 });
        h.zigbee(Event::Info {
            ieee: "0000000000000003".into(),
            manufacturer: Some("_TZE204_ztc6ggyl".into()),
            model: Some("TS0601".into()),
            endpoints: Some(vec![ep(&[0, zcl::cluster::TUYA], &[], 0x0051)]),
            zone_type: None,
            interviewed: true,
        });
        let radar = h.device("zb:0000000000000003").unwrap();
        assert_eq!(radar.kind, "sensor");
        assert!(radar.exposes.contains(&"distance".to_string()));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Выключатель Яндекса на две клавиши (YNDX-00532): реле на каналах 1 и 2, кнопки на 3–6 (#320).
    fn two_keys() -> Vec<Endpoint> {
        let on_off = zcl::cluster::ON_OFF;
        let mut eps: Vec<Endpoint> = (1..=2).map(|id| Endpoint { id, ..ep(&[0, 3, 4, 5, on_off], &[], 0x0100) }).collect();
        eps.extend((3..=6).map(|id| Endpoint { id, ..ep(&[3], &[on_off], 0x0103) }));
        eps.push(Endpoint { id: 242, ..ep(&[], &[0x21], 0x0061) });
        eps
    }

    fn on(value: bool) -> Map<String, Value> {
        [("on".to_string(), json!(value))].into_iter().collect()
    }

    #[test]
    fn every_key_of_a_wall_switch_is_a_device() {
        check_wall_switch(false);
        check_wall_switch(true);
    }

    fn check_wall_switch(ezsp: bool) {
        let dir = std::env::temp_dir().join(format!("jarvis-home-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&dir).unwrap();
        let h = Home::open_for_model(dir.clone(), ezsp);
        use zigbee::Sink;
        let ieee = "00124b0000000532";
        let info = || Event::Info { ieee: ieee.into(), manufacturer: Some("Yandex".into()), model: Some("YNDX-00532".into()), endpoints: Some(two_keys()), zone_type: None, interviewed: true };
        h.zigbee(Event::Joined { ieee: ieee.into(), nwk: 0x3987 });
        h.zigbee(info());
        let ids: Vec<String> = h.devices().into_iter().map(|d| d.id).collect();
        let (first, second) = (format!("zb:{ieee}"), format!("zb:{ieee}:2"));
        assert_eq!(ids, [first.clone(), second.clone()], "две клавиши, кнопки и служебный канал отдельно не видны");
        let names = || h.devices().into_iter().map(|d| d.name).collect::<Vec<_>>();
        assert_eq!(names(), ["Лампа", "Лампа 2"]);
        let key = h.device(&second).unwrap();
        assert_eq!((key.nwk, key.kind.as_str(), key.interviewed), (0x3987, "light", true));
        assert_eq!(key.endpoints.iter().map(|e| e.id).collect::<Vec<_>>(), [2], "команда второй клавиши уходит на её канал");
        // Состояние каждой клавиши своё.
        h.zigbee(Event::State { ieee: ieee.into(), endpoint: 1, state: on(true), lqi: Some(90) });
        h.zigbee(Event::State { ieee: ieee.into(), endpoint: 2, state: on(false), lqi: Some(90) });
        assert_eq!(h.device(&first).unwrap().state["on"], json!(true));
        assert_eq!(h.device(&second).unwrap().state["on"], json!(false));
        // Повторный опрос не плодит клавиши и не трогает имя, данное хозяином; новый адрес получают обе.
        h.update_device(&second, &json!({"name": "Ночник", "room": "Спальня"})).unwrap();
        h.zigbee(Event::Joined { ieee: ieee.into(), nwk: 0x4444 });
        h.zigbee(info());
        assert_eq!(names(), ["Лампа", "Ночник"]);
        assert!(h.devices().iter().all(|d| d.nwk == 0x4444));
        assert_eq!(h.device(&second).unwrap().room, "Спальня");
        // По адресу находится сам выключатель со всеми каналами.
        assert_eq!(h.lookup_nwk(0x4444).unwrap().1.len(), 7);
        // Клавишу отдельно не удалить, выключатель уходит целиком.
        assert!(h.remove_device(&second).unwrap_err().contains("Лампа"));
        if ezsp {
            // До подтверждения выхода обе клавиши должны остаться в списке.
            assert!(h.remove_device(&first).is_err());
            assert_eq!(h.devices().len(), 2);
            h.zigbee(Event::Left { ieee: ieee.into() });
        } else {
            h.remove_device(&first).unwrap();
        }
        assert!(h.devices().is_empty());
        h.zigbee(Event::Joined { ieee: ieee.into(), nwk: 0x3987 });
        h.zigbee(info());
        h.zigbee(Event::Left { ieee: ieee.into() });
        assert!(h.devices().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn already_joined_switch_gets_its_second_key_on_start() {
        let dir = std::env::temp_dir().join(format!("jarvis-home-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&dir).unwrap();
        let device = |id: &str, name: &str, eps: Vec<Endpoint>, model: &str| Device {
            id: id.into(), ieee: id[3..].into(), nwk: 7, name: name.into(), room: "Зал".into(), model: model.into(), kind: "light".into(), endpoints: eps, interviewed: true, ..Default::default()
        };
        let lone = |id: u8| Endpoint { id, ..ep(&[0, zcl::cluster::ON_OFF], &[], 0x0100) };
        let saved = Store {
            devices: [
                device("zb:a", "Люстра", two_keys(), "YNDX-00532"),
                device("zb:b", "Бра", vec![lone(1), Endpoint { id: 242, ..ep(&[zcl::cluster::ON_OFF], &[], 0x0061) }], "TS0505B"),
                device("zb:c", "Кнопка", vec![lone(1), lone(2)], "lumi.sensor_86sw2"),
            ].into_iter().map(|d| (d.id.clone(), d)).collect(),
        };
        std::fs::write(dir.join("home-devices.json"), serde_json::to_vec(&saved).unwrap()).unwrap();
        for _ in 0..2 {
            let h = Home::open(dir.clone());
            let seen: Vec<(String, String, String)> = h.devices().into_iter().map(|d| (d.id, d.name, d.room)).collect();
            let want = [("zb:a", "Люстра"), ("zb:a:2", "Люстра 2"), ("zb:b", "Бра"), ("zb:c", "Кнопка")];
            assert_eq!(seen, want.map(|(id, name)| (id.to_string(), name.to_string(), "Зал".to_string())));
            h.save_devices();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn door_sensor_zone_type_learned_later_moves_alarm_to_contact_open() {
        let dir = std::env::temp_dir().join(format!("jarvis-home-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&dir).unwrap();
        let h = Home::open(dir.clone());
        use zigbee::Sink;
        let ieee = "2cafc40000109527";
        h.zigbee(Event::Joined { ieee: ieee.into(), nwk: 0x42BF });
        h.zigbee(Event::Info {
            ieee: ieee.into(),
            manufacturer: None,
            model: None,
            endpoints: Some(vec![ep(&[0, 1, 3, 0x0020, 0x0B05, zcl::cluster::IAS_ZONE], &[3, 6, 25], 0x0402)]),
            zone_type: None,
            interviewed: true,
        });
        // Пока тип зоны неизвестен, состояние приходит как alarm.
        let mut st = Map::new();
        st.insert("alarm".into(), json!(true));
        h.zigbee(Event::State { ieee: ieee.into(), endpoint: 1, state: st, lqi: Some(112) });
        let d = h.device(&format!("zb:{ieee}")).unwrap();
        assert_eq!(d.state.get("alarm"), Some(&json!(true)));
        assert!(d.exposes.contains(&"ias_zone".to_string()));
        // Дочитали тип зоны «дверь/окно» — состояние становится contact_open.
        h.zigbee(Event::Info {
            ieee: ieee.into(),
            manufacturer: None,
            model: None,
            endpoints: None,
            zone_type: Some(0x0015),
            interviewed: false,
        });
        let d = h.device(&format!("zb:{ieee}")).unwrap();
        assert_eq!(d.state.get("contact_open"), Some(&json!(true)));
        assert!(!d.state.contains_key("alarm"));
        assert!(d.exposes.contains(&"contact".to_string()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
