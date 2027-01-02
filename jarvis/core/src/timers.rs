//! Нативные таймеры, будильники и напоминания на колонке (полностью без Алисы и облака).

use crate::settings::{rand_hex, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Timer,
    Alarm,
    Reminder,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DismissMode {
    #[default]
    Both,
    Button,
    Voice,
}

impl DismissMode {
    pub fn allows_voice(self) -> bool {
        matches!(self, Self::Both | Self::Voice)
    }

    pub fn allows_button(self) -> bool {
        matches!(self, Self::Both | Self::Button)
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "both" => Some(Self::Both),
            "button" => Some(Self::Button),
            "voice" => Some(Self::Voice),
            _ => None,
        }
    }
}

// Keep the stored preset id distinct from a manual 60-second fade from silence.
pub const GENTLE_RAMP_S: u16 = 61;
pub const DEFAULT_ALARM_FADE_IN_S: u16 = GENTLE_RAMP_S;
pub const MAX_ALARM_FADE_IN_S: u16 = 300;
pub const MIN_ALARM_VOLUME: u8 = 1;
pub const MAX_ALARM_VOLUME: u8 = 10;
pub const DEFAULT_ALARM_VOLUME: u8 = 7;
/// Сколько звучит сигнал, если его никто не выключил.
pub const RING_FOR: Duration = Duration::from_secs(180);
/// Невыключенный будильник повторяется: столько раз и с такой паузой.
const ALARM_RETRIES: u8 = 3;
const ALARM_RETRY_AFTER_S: i64 = 300;
/// Будильник, опоздавший сильнее (колонка была выключена), не звонит — о нём сообщаем.
const ALARM_MISSED_AFTER_S: i64 = 1800;
pub const ALARM_VOICE_ONLY_REPLY: &str = "Этот будильник выключается только голосом.";

fn default_alarm_volume() -> u8 {
    DEFAULT_ALARM_VOLUME
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub fire_at: i64,
    pub duration_s: i64,
    pub label: String,
    /// Дни недели 0=Пн..6=Вс (пусто = одноразовый).
    pub repeat_days: Vec<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reminder_interval: Option<ReminderInterval>,
    pub enabled: bool,
    pub dismiss_mode: DismissMode,
    pub fade_in_s: u16,
    pub stream_url: String,
    #[serde(default = "default_alarm_volume")]
    pub volume: u8,
    #[serde(default)]
    pub paused_s: Option<i64>,
    #[serde(default)]
    pub snooze_at: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReminderInterval {
    pub seconds: i64,
    pub until_at: Option<i64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReminderSchedule {
    pub fire_at: i64,
    pub repeat_days: Vec<u8>,
    pub interval: Option<ReminderInterval>,
}

impl ReminderSchedule {
    fn once(fire_at: i64) -> Self {
        Self { fire_at, ..Self::default() }
    }

    pub(crate) fn apply(self, item: &mut Item) {
        item.fire_at = self.fire_at;
        item.repeat_days = self.repeat_days;
        item.reminder_interval = self.interval;
    }
}

impl Item {
    pub fn deadline(&self) -> i64 {
        self.snooze_at.filter(|&t| !self.enabled || t < self.fire_at).unwrap_or(self.fire_at)
    }

    pub fn active(&self) -> bool { self.enabled || self.snooze_at.is_some() }

    pub fn remaining(&self, now: i64) -> i64 {
        self.paused_s.unwrap_or_else(|| (self.deadline() - now).max(0))
    }

    /// Целевая громкость будильника (1..=10).
    pub fn effective_volume(&self) -> u8 {
        self.volume.clamp(MIN_ALARM_VOLUME, MAX_ALARM_VOLUME)
    }
}

impl Default for Item {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: Kind::Timer,
            fire_at: 0,
            duration_s: 0,
            label: String::new(),
            repeat_days: vec![],
            reminder_interval: None,
            enabled: true,
            dismiss_mode: DismissMode::Both,
            fade_in_s: 0,
            stream_url: String::new(),
            volume: DEFAULT_ALARM_VOLUME,
            paused_s: None, snooze_at: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TimerCmd {
    Clarify(&'static str),
    SetTimer { secs: i64, label: String },
    SetAlarm { hour: u8, minute: u8, relative_s: Option<i64>, repeat_days: Vec<u8>, label: String },
    SetReminder { schedule: ReminderSchedule, label: String },
    List { kind: Option<Kind> },
    Cancel { kind: Option<Kind>, all: bool },
    Dismiss,
    Control(&'static str, String),
    ShiftTimer { seconds: i64, label: String },
    UntilAlarm,
    Snooze(i64),
    AlarmVolume(u8),
}

impl TimerCmd {
    pub(crate) fn needs_details(&self) -> bool {
        matches!(self, Self::Clarify(_)) || matches!(self, Self::SetReminder { label, .. } if label.is_empty())
    }
}

struct State {
    items: Vec<Item>,
    ringing: Option<(Item, Instant)>,
    preview: Option<(String, Instant)>,
    clock_requested: Option<Instant>,
    /// Сколько раз уже повторяли невыключенный будильник.
    retries: std::collections::HashMap<String, u8>,
}

/// Напоминание или объявление, которое колонка промолчала («не беспокоить», ночь),
/// или уведомление плагина (`jarvis.notify`), которое ждёт вопроса «что нового».
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Missed {
    pub at: i64,
    pub reminder: bool,
    pub text: String,
    /// id плагина; у записей самого ядра пусто.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_name: Option<String>,
    /// Ключ плагина: запись с тем же ключом заменяет старую.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Хранить до этого времени; без срока — двое суток.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
}

/// Сколько пропущенного хранить и как долго.
const MISSED_LIMIT: usize = 20;
const MISSED_FOR_S: i64 = 48 * 3600;
const MISSED_TEXT_CHARS: usize = 300;
/// Уведомления плагинов: по умолчанию неделя, от часа до 30 дней; у плагина до пяти записей, всего до сорока.
const NOTE_TTL_S: i64 = 7 * 86400;
const NOTE_TTL_RANGE: (i64, i64) = (3600, 30 * 86400);
const NOTES_PER_PLUGIN: usize = 5;
const NOTES_LIMIT: usize = 40;
const NOTE_CALLS_PER_HOUR: usize = 20;
const NOTE_KEY_BYTES: usize = 160;
/// Сколько записей плагинов рассказать за один вопрос: около минуты речи, остальные ждут следующего.
/// Свои напоминания колонка рассказывает все.
const READ_AT_ONCE: usize = 5;
const READ_CHARS: usize = 700;

fn expires(m: &Missed) -> i64 {
    m.until.unwrap_or(m.at + MISSED_FOR_S)
}

/// Своих записей ядра не больше MISSED_LIMIT, всего не больше NOTES_LIMIT.
/// Лишнее уходит с самых старых, записи ядра — последними.
fn trim_missed(list: &mut Vec<Missed>) {
    while list.iter().filter(|m| m.source.is_none()).count() > MISSED_LIMIT {
        let at = list.iter().position(|m| m.source.is_none()).unwrap_or(0);
        list.remove(at);
    }
    while list.len() > NOTES_LIMIT {
        let at = list.iter().position(|m| m.source.is_some()).unwrap_or(0);
        list.remove(at);
    }
}

pub type OnReminder = Box<dyn Fn(Item) + Send + Sync>;

pub struct Timers {
    pub stopwatch: crate::stopwatch::Stopwatch,
    path: PathBuf,
    st: Mutex<State>,
    missed: Mutex<Vec<Missed>>,
    /// Когда плагины оставляли уведомления за последний час: не дать завалить список.
    note_calls: Mutex<std::collections::HashMap<String, Vec<i64>>>,
    on_reminder: OnceLock<OnReminder>,
    /// Включены ли повторы невыключенного будильника (настройка `alarm_repeat`).
    repeat_alarms: OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
}

/// Что Джарвис скажет, когда придёт время напоминания, на языке общения (`Settings::language`).
/// Язык не выбран — говорим на том, на котором записано само напоминание.
pub fn reminder_speech(label: &str, language: &str) -> String {
    let label = label.trim().trim_end_matches(['.', '!']);
    let has = |letters: std::ops::RangeInclusive<char>| label.chars().any(|c| letters.contains(&c));
    let language = match language {
        "ru" | "en" | "uk" | "kk" => language,
        // Раньше украинского: буква «і» есть и в казахском.
        _ if label.to_lowercase().contains(['ә', 'ғ', 'қ', 'ң', 'ө', 'ұ', 'ү', 'һ']) => "kk",
        _ if label.contains(['і', 'ї', 'є', 'ґ', 'І', 'Ї', 'Є', 'Ґ']) => "uk",
        _ if has('a'..='z') && !has('а'..='я') => "en",
        _ => "ru",
    };
    let (start, empty) = match language {
        "en" => ("Reminder", "it's time, you asked me to remind you"),
        "uk" => ("Нагадую", "час настав, ви просили нагадати"),
        "kk" => ("Еске саламын", "уақыты болды, еске салуды сұраған едіңіз"),
        _ => ("Напоминаю", "пора, вы просили напомнить"),
    };
    if label.is_empty() {
        return format!("{start}: {empty}.");
    }
    let mut chars = label.chars();
    let first = chars.next().map(|c| c.to_lowercase().collect::<String>()).unwrap_or_default();
    // «TV» и английское «I» с маленькой буквы читаются неверно.
    if chars.clone().next().is_some_and(char::is_uppercase) || label.starts_with("I ") || label.starts_with("I'") {
        return format!("{start}: {label}.");
    }
    format!("{start}: {first}{}.", chars.as_str())
}

pub const ALARM_BUTTON_ONLY_REPLY: &str = "Будильник выключается только кнопкой паузы на колонке.";

impl Timers {
    pub fn open(path: impl AsRef<Path>) -> Arc<Self> {
        let path = path.as_ref().to_path_buf();
        let mut items: Vec<Item> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        for item in &mut items {
            item.volume = item.effective_volume();
        }
        let read = |name: String| -> Vec<Missed> {
            std::fs::read(path.with_file_name(name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
        };
        let mut missed = read(missed_file(&path));
        missed.extend(read(notes_file(&path)));
        missed.sort_by_key(|m| m.at);
        Arc::new(Self {
            stopwatch: Default::default(),
            missed: Mutex::new(missed),
            note_calls: Default::default(),
            path,
            st: Mutex::new(State { items, ringing: None, preview: None, clock_requested: None, retries: Default::default() }),
            on_reminder: OnceLock::new(),
            repeat_alarms: OnceLock::new(),
        })
    }

    /// Запомнить то, что колонка промолчала. Без звука и без света.
    pub fn add_missed(&self, reminder: bool, text: &str, now: i64) {
        let text: String = text.trim().chars().take(MISSED_TEXT_CHARS).collect();
        if text.is_empty() {
            return;
        }
        let mut list = self.missed.lock().unwrap();
        list.retain(|m| now < expires(m) && !(m.source.is_none() && m.reminder == reminder && m.text == text));
        list.push(Missed { at: now, reminder, text, ..Default::default() });
        trim_missed(&mut list);
        self.save_missed(&list);
    }

    /// Уведомление плагина: колонка молчит и ждёт вопроса «что нового» до срока.
    /// `Ok(true)` — запись новая, `Ok(false)` — такая уже была. Ошибка — короткая причина для плагина.
    pub fn add_note(&self, plugin: &str, name: &str, text: &str, key: Option<&str>, ttl_s: Option<i64>, now: i64)
        -> Result<bool, &'static str> {
        let text = text.trim();
        if text.is_empty() {
            return Err("empty");
        }
        if text.chars().count() > MISSED_TEXT_CHARS {
            return Err("too_long");
        }
        if key.is_some_and(|k| k.trim().is_empty() || k.len() > NOTE_KEY_BYTES) {
            return Err("invalid_id");
        }
        {
            let mut calls = self.note_calls.lock().unwrap();
            let calls = calls.entry(plugin.to_string()).or_default();
            calls.retain(|t| now - t < 3600);
            if calls.len() >= NOTE_CALLS_PER_HOUR {
                return Err("rate_limited");
            }
            calls.push(now);
        }
        let ttl = ttl_s.unwrap_or(NOTE_TTL_S).clamp(NOTE_TTL_RANGE.0, NOTE_TTL_RANGE.1);
        let name: String = name.trim().chars().take(60).collect();
        let mine = |m: &Missed| m.source.as_deref() == Some(plugin);
        let mut list = self.missed.lock().unwrap();
        let fresh = !list.iter().any(|m| mine(m) && m.text == text && now < expires(m));
        list.retain(|m| now < expires(m) && !(mine(m) && (m.text == text || (key.is_some() && m.key.as_deref() == key))));
        if list.iter().filter(|&m| mine(m)).count() >= NOTES_PER_PLUGIN
            && let Some(at) = list.iter().position(|m| mine(m))
        {
            list.remove(at);
        }
        list.push(Missed {
            at: now,
            reminder: false,
            text: text.to_string(),
            source: Some(plugin.to_string()),
            source_name: Some(if name.is_empty() { plugin.to_string() } else { name }),
            key: key.map(str::to_string),
            until: Some(now + ttl),
        });
        trim_missed(&mut list);
        self.save_missed(&list);
        Ok(fresh)
    }

    /// Убрать уведомление плагина по ключу. `false` — такого нет.
    pub fn cancel_note(&self, plugin: &str, key: &str) -> bool {
        self.drop_notes(|m| m.source.as_deref() == Some(plugin) && m.key.as_deref() == Some(key))
    }

    /// Плагин удалён: его уведомления больше не нужны.
    pub fn drop_source(&self, plugin: &str) -> bool {
        self.drop_notes(|m| m.source.as_deref() == Some(plugin))
    }

    fn drop_notes(&self, gone: impl Fn(&Missed) -> bool) -> bool {
        let mut list = self.missed.lock().unwrap();
        let before = list.len();
        list.retain(|m| !gone(m));
        let found = list.len() != before;
        if found {
            self.save_missed(&list);
        }
        found
    }

    /// Ответит ли `missed_reply` на эту фразу: «что нового» — только когда есть что сказать.
    pub fn answers(&self, text: &str, now: i64) -> bool {
        asks_missed(text) || (asks_news(text) && self.missed.lock().unwrap().iter().any(|m| now < expires(m)))
    }

    /// Уведомления плагинов лежат отдельно: прежняя версия после отката прочитала бы их
    /// как объявления самой колонки.
    fn save_missed(&self, list: &[Missed]) {
        let (notes, own): (Vec<&Missed>, Vec<&Missed>) = list.iter().partition(|m| m.source.is_some());
        for (name, part) in [(missed_file(&self.path), own), (notes_file(&self.path), notes)] {
            let path = self.path.with_file_name(name);
            if part.is_empty() && !path.exists() {
                continue;
            }
            let result = serde_json::to_vec(&part).map_err(std::io::Error::other)
                .and_then(|bytes| crate::settings::write_atomic(&path, &bytes, 0o600));
            if let Err(e) = result {
                log::warn!("пропущенное: не сохранил: {e}");
            }
        }
    }

    /// Ответ на «что я пропустил» и «что нового»; отданное забывается. `None` — спрашивают не об этом.
    /// «Что нового» без записей — обычный вопрос ассистенту.
    pub fn missed_reply(&self, text: &str, now: &jiff::Zoned) -> Option<String> {
        let news = !asks_missed(text) && asks_news(text);
        if !news && !asks_missed(text) {
            return None;
        }
        let now_s = now.timestamp().as_second();
        let (list, left) = {
            let mut list = self.missed.lock().unwrap();
            if news && !list.iter().any(|m| now_s < expires(m)) {
                return None;
            }
            let before = list.len();
            list.retain(|m| now_s < expires(m));
            let (mut notes, mut chars) = (0, 0);
            let (taken, rest): (Vec<_>, Vec<_>) = list.drain(..).partition(|m| {
                if m.source.is_none() {
                    return true;
                }
                notes += 1;
                chars += m.text.chars().count();
                notes == 1 || (notes <= READ_AT_ONCE && chars <= READ_CHARS)
            });
            *list = rest;
            if before != list.len() {
                self.save_missed(&list);
            }
            (taken, list.len())
        };
        let lines = list.iter().map(|m| {
            let when = jiff::Timestamp::from_second(m.at).ok().map(|t| t.to_zoned(now.time_zone().clone()));
            let when = when.map_or_else(String::new, |t| {
                let day = match (now.date() - t.date()).get_days() {
                    0 => String::new(),
                    1 => "вчера ".into(),
                    2 => "позавчера ".into(),
                    _ => format!("{} {} ", t.day(), MONTHS_OF[(t.month() as usize).clamp(1, 12) - 1]),
                };
                format!("{day}в {:02}:{:02} ", t.hour(), t.minute())
            });
            // Слово «плагин» добавляет ядро: плагин с именем «Напоминание» не выдаст себя за своё напоминание колонки.
            let kind = match (&m.source, &m.source_name) {
                (Some(id), name) => format!("плагин «{}»", name.as_deref().unwrap_or(id.as_str())),
                (None, _) if m.reminder => "напоминание".into(),
                (None, _) => "объявление".into(),
            };
            format!("{when}{kind}: {}.", m.text.trim_end_matches(['.', '!', ' ']))
        }).collect::<Vec<_>>();
        if lines.is_empty() {
            return Some("Вы ничего не пропустили.".into());
        }
        let start = if news { "Вот что нового." } else { "Вот что вы пропустили." };
        let more = if left > 0 { format!(" Осталось ещё {left}: спросите ещё раз.") } else { String::new() };
        Some(format!("{start} {}{more}", lines.join(" ")))
    }

    /// Откуда узнавать, включены ли повторы. Не задано — выключены.
    pub fn set_repeat_alarms(&self, f: impl Fn() -> bool + Send + Sync + 'static) {
        let _ = self.repeat_alarms.set(Box::new(f));
    }

    fn repeats_alarms(&self) -> bool {
        self.repeat_alarms.get().is_some_and(|f| f())
    }

    /// Новое напоминание: ядро заранее озвучивает его текст, чтобы в срок сказать сразу.
    pub fn set_on_reminder(&self, f: OnReminder) {
        let _ = self.on_reminder.set(f);
    }

    /// Напоминание ещё ждёт своего времени (не удалено и не сработало).
    pub fn is_pending(&self, id: &str) -> bool {
        self.st.lock().unwrap().items.iter().any(|i| i.id == id && i.active())
    }

    fn save_items(&self, items: &[Item]) -> Result<(), String> {
        let write = || -> std::io::Result<()> {
            let bytes = serde_json::to_vec_pretty(items)?;
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            write_atomic(&self.path, &bytes, 0o600)
        };
        write().map_err(|error| {
            log::warn!("Ошибка записи расписания: {error}");
            "Не удалось сохранить расписание на колонке. Проверьте свободное место.".to_string()
        })
    }

    /// Подтверждаем изменения только после атомарной записи. Пока держим
    /// блокировку, ни дисплей, ни обработчик сигнала не видят черновик.
    fn commit(&self, st: &mut State, mut items: Vec<Item>) -> Result<(), String> {
        items.sort_by_key(Item::deadline);
        self.save_items(&items)?;
        st.items = items;
        Ok(())
    }

    pub fn list(&self) -> Vec<Item> {
        self.st.lock().unwrap().items.clone()
    }

    /// Список и начало сигнала берём под одной блокировкой. При срабатывании
    /// таймер уже удалён из списка, но дисплей ещё должен показывать нули.
    pub fn display_items(&self) -> (Vec<Item>, Option<Duration>) {
        let st = self.st.lock().unwrap();
        let elapsed = st.ringing.as_ref()
            .filter(|(item, _)| item.kind == Kind::Timer)
            .map(|(_, since)| since.elapsed());
        (st.items.clone(), elapsed)
    }

    pub fn is_ringing(&self) -> bool {
        self.st.lock().unwrap().ringing.is_some()
    }

    pub fn ringing_is_alarm(&self) -> bool {
        self.st
            .lock()
            .unwrap()
            .ringing
            .as_ref()
            .is_some_and(|(i, _)| i.kind == Kind::Alarm)
    }

    pub fn ringing_dismiss_mode(&self) -> Option<DismissMode> {
        self.st.lock().unwrap().ringing.as_ref().map(|(i, _)| match i.kind {
            Kind::Alarm => i.dismiss_mode,
            Kind::Timer | Kind::Reminder => DismissMode::Both,
        })
    }

    pub fn ringing_item(&self) -> Option<Item> {
        self.st.lock().unwrap().ringing.as_ref().map(|(i, _)| i.clone())
    }

    pub fn get(&self, id: &str) -> Option<Item> {
        self.st.lock().unwrap().items.iter().find(|i| i.id == id).cloned()
    }

    pub fn dismiss(&self) -> bool {
        let mut st = self.st.lock().unwrap();
        st.ringing.take().is_some()
    }

    #[cfg(test)]
    pub fn add(&self, kind: Kind, fire_at: i64, duration_s: i64, label: String, repeat_days: Vec<u8>) -> Item {
        self.try_add(kind, fire_at, duration_s, label, repeat_days).unwrap()
    }

    pub fn try_add(&self, kind: Kind, fire_at: i64, duration_s: i64, label: String, repeat_days: Vec<u8>) -> Result<Item, String> {
        let fade_in_s = if kind == Kind::Alarm { DEFAULT_ALARM_FADE_IN_S } else { 0 };
        self.insert_item(Item {
            id: rand_hex(4),
            kind,
            fire_at,
            duration_s,
            label,
            repeat_days,
            reminder_interval: None,
            enabled: true,
            dismiss_mode: DismissMode::Both,
            fade_in_s,
            stream_url: String::new(),
            volume: DEFAULT_ALARM_VOLUME,
            paused_s: None, snooze_at: None,
        })
    }

    #[cfg(test)]
    pub fn add_alarm(
        &self,
        fire_at: i64,
        label: String,
        repeat_days: Vec<u8>,
        dismiss_mode: DismissMode,
        fade_in_s: u16,
        enabled: bool,
    ) -> Item {
        self.add_alarm_with_stream(
            fire_at,
            label,
            repeat_days,
            dismiss_mode,
            fade_in_s,
            enabled,
            String::new(),
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn add_alarm_with_stream(
        &self,
        fire_at: i64,
        label: String,
        repeat_days: Vec<u8>,
        dismiss_mode: DismissMode,
        fade_in_s: u16,
        enabled: bool,
        stream_url: String,
    ) -> Item {
        self.try_add_alarm_with_options(
            fire_at,
            label,
            repeat_days,
            dismiss_mode,
            fade_in_s,
            enabled,
            stream_url,
            DEFAULT_ALARM_VOLUME,
        ).unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn try_add_alarm_with_options(
        &self,
        fire_at: i64,
        label: String,
        repeat_days: Vec<u8>,
        dismiss_mode: DismissMode,
        fade_in_s: u16,
        enabled: bool,
        stream_url: String,
        volume: u8,
    ) -> Result<Item, String> {
        self.insert_item(Item {
            id: rand_hex(4),
            kind: Kind::Alarm,
            fire_at,
            duration_s: 0,
            label,
            repeat_days,
            reminder_interval: None,
            enabled,
            dismiss_mode,
            fade_in_s: fade_in_s.min(MAX_ALARM_FADE_IN_S),
            stream_url,
            volume: volume.clamp(MIN_ALARM_VOLUME, MAX_ALARM_VOLUME),
            paused_s: None, snooze_at: None,
        })
    }

    pub(crate) fn try_add_reminder(&self, schedule: ReminderSchedule, label: String) -> Result<Item, String> {
        let mut item = Item { id: rand_hex(4), kind: Kind::Reminder, label, ..Item::default() };
        schedule.apply(&mut item);
        self.insert_item(item)
    }

    fn insert_item(&self, item: Item) -> Result<Item, String> {
        {
            let mut st = self.st.lock().unwrap();
            let mut items = st.items.clone();
            items.push(item.clone());
            self.commit(&mut st, items)?;
            if item.enabled {
                st.preview = Some((item.id.clone(), Instant::now()));
            }
        }
        log::info!("Расписание: сохранено {:?}, id={}, срок={}", item.kind, item.id, item.fire_at);
        if item.kind == Kind::Reminder && item.enabled
            && let Some(f) = self.on_reminder.get()
        {
            f(item.clone());
        }
        Ok(item)
    }

    pub fn update(&self, id: &str, f: impl FnOnce(&mut Item) -> Result<(), String>) -> Result<Item, String> {
        let mut st = self.st.lock().unwrap();
        let Some(idx) = st.items.iter().position(|i| i.id == id) else {
            return Err("Элемент не найден.".into());
        };
        let mut draft = st.items[idx].clone();
        f(&mut draft)?;
        let retell = draft.kind == Kind::Reminder && draft.active()
            && (draft.label != st.items[idx].label || !st.items[idx].active());
        let mut items = st.items.clone();
        items[idx] = draft.clone();
        self.commit(&mut st, items)?;
        drop(st);
        if retell && let Some(f) = self.on_reminder.get() { f(draft.clone()); }
        Ok(draft)
    }

    pub fn remove(&self, id: &str) -> Result<bool, String> {
        let mut st = self.st.lock().unwrap();
        let mut items = st.items.clone();
        items.retain(|i| i.id != id);
        let changed = items.len() != st.items.len();
        if changed {
            self.commit(&mut st, items)?;
        }
        Ok(changed)
    }

    /// Проверяет сработавшие элементы на момент `now_unix`. Возвращает сработавший элемент.
    pub fn check_due(&self, now_unix: i64, now_zoned: &jiff::Zoned) -> Option<Item> {
        let mut missed = Vec::new();
        let fired = self.take_due(now_unix, now_zoned, &mut missed);
        for at in missed {
            let Some((hour, minute)) = item_clock_hm(at, now_zoned.time_zone()) else { continue };
            log::warn!("Расписание: пропущен будильник на {hour:02}:{minute:02}");
            // Через минуту после запуска: голосу нужно время подняться.
            let label = format!("пропущен будильник на {hour:02}:{minute:02}");
            if let Err(e) = self.try_add(Kind::Reminder, now_unix + 60, 0, label, vec![]) {
                log::warn!("Расписание: не удалось сообщить о пропуске: {e}");
            }
        }
        fired
    }

    fn take_due(&self, now_unix: i64, now_zoned: &jiff::Zoned, missed: &mut Vec<i64>) -> Option<Item> {
        let repeats = self.repeats_alarms();
        let mut st = self.st.lock().unwrap();
        self.expire_ringing(&mut st, now_unix, RING_FOR);
        // A single player owns the signal. Leave simultaneous deadlines pending.
        if st.ringing.is_some() { return None; }
        loop {
            let idx = st.items.iter().enumerate()
                .filter(|(_, i)| i.active() && i.deadline() <= now_unix)
                .min_by_key(|(_, i)| i.deadline())?.0;
            let item = &mut st.items[idx];
            let fired = item.clone();
            let late = repeats && item.kind == Kind::Alarm && now_unix - item.deadline() > ALARM_MISSED_AFTER_S;
            let expired_interval = item.reminder_interval.as_ref().and_then(|r| r.until_at)
                .is_some_and(|end| now_unix / 60 > end / 60);
            // Очередной срок, а не повтор и не «отложить»: счётчик повторов начинается заново.
            let fresh = item.snooze_at.is_none();
            item.snooze_at = None;
            if item.kind == Kind::Timer {
                st.items.remove(idx);
            } else if item.enabled && item.fire_at <= now_unix {
                let next = if item.kind == Kind::Reminder {
                    next_reminder_repeat(item, now_zoned)
                } else if !item.repeat_days.is_empty() {
                    next_repeat_fire(now_zoned, item.fire_at, &item.repeat_days)
                } else {
                    None
                };
                if let Some(next) = next {
                    item.fire_at = next;
                } else {
                    item.enabled = false;
                }
            }
            st.items.sort_by_key(Item::deadline);
            // Уже сохранённый сигнал должен прозвучать даже при отказе диска.
            let _ = self.save_items(&st.items);
            if fresh || late { st.retries.remove(&fired.id); }
            if late {
                missed.push(fired.deadline());
                continue;
            }
            if expired_interval { continue; }
            st.ringing = Some((fired.clone(), Instant::now()));
            return Some(fired);
        }
    }

    /// Отзвонивший своё сигнал умолкает; будильник, если повторы включены, откладывается и звонит снова.
    fn expire_ringing(&self, st: &mut State, now_unix: i64, after: Duration) {
        if !st.ringing.as_ref().is_some_and(|(_, since)| since.elapsed() >= after) { return; }
        let Some((item, _)) = st.ringing.take() else { return };
        if item.kind != Kind::Alarm || !self.repeats_alarms() { return; }
        let done = st.retries.get(&item.id).copied().unwrap_or(0);
        if done >= ALARM_RETRIES {
            st.retries.remove(&item.id);
            return;
        }
        let Some(alarm) = st.items.iter_mut().find(|i| i.id == item.id) else { return };
        alarm.snooze_at = Some(now_unix + ALARM_RETRY_AFTER_S);
        st.retries.insert(item.id, done + 1);
        let _ = self.save_items(&st.items);
    }

    /// Голосовое «выключи будильник» в паузе между повторами отменяет повтор, а не сам будильник.
    fn cancel_retry(&self, st: &mut State) -> Option<String> {
        let idx = st.items.iter().position(|i| i.snooze_at.is_some() && st.retries.contains_key(&i.id))?;
        if !st.items[idx].dismiss_mode.allows_voice() {
            return Some(ALARM_BUTTON_ONLY_REPLY.into());
        }
        st.items[idx].snooze_at = None;
        let id = st.items[idx].id.clone();
        st.retries.remove(&id);
        let _ = self.save_items(&st.items);
        Some("Повтор будильника отменён.".into())
    }

    pub fn snooze(&self, now: i64, seconds: i64) -> Result<(), String> {
        if !(1..=86400).contains(&seconds) { return Err("Укажите задержку до 24 часов.".into()); }
        let mut st = self.st.lock().unwrap();
        let id = st.ringing.as_ref().filter(|(i,_)| i.kind == Kind::Alarm)
            .map(|(i,_)| i.id.clone()).ok_or("Сейчас будильник не звонит.")?;
        let mut items = st.items.clone();
        let alarm = items.iter_mut().find(|i| i.id == id).ok_or("Будильник удалён.")?;
        alarm.snooze_at = Some(now + seconds);
        self.commit(&mut st, items)?;
        st.preview = Some((id, Instant::now()));
        st.ringing = None;
        Ok(())
    }

    pub fn show_clock(&self) {
        let mut st = self.st.lock().unwrap();
        st.preview = None;
        st.clock_requested = Some(Instant::now());
    }

    pub fn clock_requested(&self) -> bool {
        self.st.lock().unwrap().clock_requested.is_some_and(|t| t.elapsed() < Duration::from_secs(5))
    }

    /// Временное подтверждение, без записи в файл. Отмена сразу убирает его с дисплея.
    pub fn preview(&self) -> Option<Item> {
        let st = self.st.lock().unwrap();
        let (id, since) = st.preview.as_ref()?;
        if since.elapsed() >= Duration::from_secs(5) { return None; }
        st.items.iter().find(|i| i.id == *id && (i.active() || i.paused_s.is_some())).cloned()
    }

    fn show_item(&self, item: &Item) {
        self.st.lock().unwrap().preview = Some((item.id.clone(), Instant::now()));
    }

    fn shift_timer(&self, id: Option<&str>, label: &str, seconds: i64, now: i64) -> String {
        if !(1..=86400).contains(&seconds) {
            return "Укажите сдвиг от секунды до суток.".into();
        }
        let mut st = self.st.lock().unwrap();
        let label = norm(label);
        let matches = |i: &Item| i.kind == Kind::Timer && id.map_or_else(
            || label.is_empty() || norm(&i.label) == label, |id| id == i.id);
        // Сработавший таймер уже вынут из списка. Продлеваем именно его.
        let mut items = st.items.clone();
        let ringing = st.ringing.as_ref().filter(|(i, _)| matches(i));
        let was_ringing = ringing.is_some();
        let item = if let Some((i, _)) = ringing {
            let mut i = i.clone();
            i.fire_at = now + seconds;
            i.duration_s = seconds;
            items.push(i);
            items.last_mut().unwrap()
        } else {
            let mut candidates = items.iter_mut().filter(|i| matches(i) && (i.enabled || i.paused_s.is_some()));
            let Some(i) = candidates.next() else { return "Такого таймера нет.".into() };
            if candidates.next().is_some() { return "Какой таймер продлить? Назовите его.".into(); }
            let left = i.remaining(now) + seconds;
            if left > 86400 { return "Таймер можно продлить максимум до суток.".into(); }
            if i.paused_s.is_some() { i.paused_s = Some(left); } else { i.fire_at = now + left; }
            i
        };
        let left = item.remaining(now);
        let paused = item.paused_s.is_some();
        let target = item.id.clone();
        if let Err(e) = self.commit(&mut st, items) { return e; }
        if was_ringing { st.ringing = None; }
        st.preview = Some((target, Instant::now()));
        format!("Продлил таймер на {}. Осталось {}.{}", format_duration_spoken_ru(seconds),
            format_duration_spoken_ru(left), if paused { " Таймер на паузе." } else { "" })
    }

    pub fn timer_action(&self, id: &str, action: &str, now: i64) -> Result<Item,String> {
        self.update(id, |i| {
            if i.kind != Kind::Timer { return Err("Выберите таймер.".into()); }
            match action {
                "pause" if i.enabled && i.fire_at > now => {
                    i.paused_s = Some(i.fire_at - now);
                    i.enabled = false;
                }
                "resume" if i.paused_s.is_some() => {
                    i.fire_at = now + i.paused_s.take().unwrap();
                    i.enabled = true;
                }
                "restart" => {
                    i.fire_at = now + i.duration_s;
                    i.paused_s = None;
                    i.enabled = true;
                }
                _ => return Err("Действие недоступно для этого таймера.".into()),
            }
            Ok(())
        })
    }

    /// Ответ о заданной длительности, а не о текущем остатке. Не изменяет таймеры.
    fn configured_duration(&self, id: Option<&str>, query: &str) -> String {
        let mut items: Vec<_> = self.list().into_iter()
            .filter(|i| i.kind == Kind::Timer && (i.active() || i.paused_s.is_some()))
            .filter(|i| id.is_none_or(|id| i.id == id)).collect();
        if id.is_none() {
            let q = format!(" {} ", norm(query));
            let named: Vec<_> = items.iter().filter(|i| !i.label.is_empty()
                && q.contains(&format!(" {} ", norm(&i.label)))).cloned().collect();
            if !named.is_empty() { items = named; }
        }
        if items.is_empty() { return "Подходящих таймеров нет.".into(); }
        items.iter().enumerate().map(|(pos, i)| {
            let name = if i.label.is_empty() && items.len() > 1 {
                format!("Таймер {}", pos + 1)
            } else if i.label.is_empty() { "Таймер".into() }
            else { format!("Таймер «{}»", i.label) };
            format!("{name} поставлен на {}.{}", format_duration_spoken_ru(i.duration_s),
                if i.paused_s.is_some() { " На паузе." } else { "" })
        }).collect::<Vec<_>>().join(" ")
    }

    fn control(&self, action: &str, query: &str, now: i64) -> String {
        if action == "duration" { return self.configured_duration(None, query); }
        let items = self.list();
        // «Сбрось таймер» относится к секундомеру только при отсутствии обычных таймеров.
        if action == "cancel" && !items.iter().any(|i| i.kind == Kind::Timer) && !self.is_ringing() {
            let cmd = norm(query);
            let cmd = cmd.trim_start_matches("джарвис ").trim_end_matches(" пожалуйста");
            if matches!(cmd, "сбрось таймер" | "останови таймер")
                && let Some(reply) = self.stopwatch.reset_active()
            {
                return reply;
            }
        }
        let mut items: Vec<_> = items.into_iter()
            .filter(|i| i.kind == Kind::Timer && match action {
                "pause" => i.enabled, "resume" => i.paused_s.is_some(), _ => true,
            }).collect();
        let q = format!(" {} ", norm(query));
        let named: Vec<_> = items.iter().filter(|i| !i.label.is_empty()
            && q.contains(&format!(" {} ", norm(&i.label)))).cloned().collect();
        if !named.is_empty() { items = named; }
        else if let Some((_,tail)) = q.trim().split_once("таймер ")
            && !tail.is_empty() && !matches!(tail, "на паузу"|"заново"|"с паузы"|"снова"|"осталось"|"остался")
            && action != "remaining" {
            return "Таймер с таким названием не найден.".into();
        }
        if items.is_empty() { return "Подходящих таймеров нет.".into(); }
        if action == "remaining" {
            self.show_item(&items[0]);
            return items.iter().map(|i| format!("Таймер{}{}{} — осталось {}.",
                if i.label.is_empty() { "" } else { " " }, i.label,
                if i.paused_s.is_some() { " на паузе" } else { "" },
                format_duration_spoken_ru(i.remaining(now)))).collect::<Vec<_>>().join(" ");
        }
        if items.len() != 1 { return "Уточните название таймера.".into(); }
        let id = &items[0].id;
        if action == "cancel" {
            return match self.remove(id) {
                Ok(true) => "Отменил таймер.".into(),
                Ok(false) => "Таймер уже сработал.".into(),
                Err(e) => e,
            };
        }
        match self.timer_action(id, action, now) {
            Ok(i) => format!("{}. Осталось {}.", match action {
                "pause" => "Таймер на паузе", "resume" => "Продолжаю отсчёт", _ => "Запустил заново",
            }, format_duration_spoken_ru(i.remaining(now))),
            Err(e) => e,
        }
    }

    fn until_alarm(&self, now: i64) -> String {
        self.list().into_iter().filter(|i| i.kind == Kind::Alarm && i.active())
            .min_by_key(Item::deadline)
            .map(|i| {
                self.show_item(&i);
                format!("До будильника осталось {}.", format_duration_spoken_ru(i.remaining(now)))
            })
            .unwrap_or_else(|| "Активных будильников нет.".into())
    }

    /// «Сколько до напоминания»: ближайшее из активных, а при id или названии — подходящее.
    fn until_reminder(&self, id: Option<&str>, label: &str, now: i64) -> String {
        let items: Vec<Item> = self.list().into_iter()
            .filter(|i| i.kind == Kind::Reminder && i.active()).collect();
        let wanted = format!(" {} ", norm(label));
        let found = items.iter()
            .filter(|i| id.is_none_or(|v| v == i.id)
                && (label.is_empty() || format!(" {} ", norm(&i.label)).contains(&wanted)))
            .min_by_key(|i| i.deadline());
        let Some(item) = found.or_else(|| items.iter().min_by_key(|i| i.deadline())) else {
            return "Напоминаний нет.".into();
        };
        self.show_item(item);
        let reply = format!("До напоминания «{}» осталось {}.",
            item.label, format_duration_spoken_ru(item.remaining(now)));
        if found.is_some() { reply } else { format!("Такого напоминания нет. Ближайшее: {reply}") }
    }

    pub fn start<F>(self: &Arc<Self>, tz_fn: impl Fn() -> jiff::Zoned + Send + 'static, on_fire: F)
    where
        F: Fn(Item) + Send + Sync + 'static,
    {
        let this = self.clone();
        let on_fire = Arc::new(on_fire);
        std::thread::Builder::new()
            .name("timers".into())
            .spawn(move || {
                let mut worker: Option<std::thread::JoinHandle<()>> = None;
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    // Don't let an old loop inherit the next ringing item after dismiss.
                    if worker.as_ref().is_some_and(|h| !h.is_finished()) {
                        let now_u = tz_fn().timestamp().as_second();
                        let mut st = this.st.lock().unwrap();
                        this.expire_ringing(&mut st, now_u, RING_FOR);
                        continue;
                    }
                    let now_z = tz_fn();
                    let now_u = now_z.timestamp().as_second();
                    if let Some(item) = this.check_due(now_u, &now_z) {
                        let cb = on_fire.clone();
                        worker = Some(std::thread::spawn(move || cb(item)));
                    }
                }
            })
            .ok();
    }

    fn parse_command(&self, text: &str, now: &jiff::Zoned) -> Option<TimerCmd> {
        if self.ringing_is_alarm() && crate::bluetooth::parse_bt_command(text) == Some(false) {
            return Some(TimerCmd::Dismiss);
        }
        parse_voice_command(text, now)
    }

    pub fn matches_voice(&self, text: &str, now: &jiff::Zoned) -> bool {
        match self.parse_command(text, now) {
            Some(TimerCmd::Snooze(_)) => self.ringing_is_alarm(),
            Some(TimerCmd::Dismiss) => self.is_ringing(),
            other => other.is_some(),
        }
    }

    pub fn handle_voice(&self, text: &str, now: &jiff::Zoned) -> Option<String> {
        self.handle_voice_with(text, now, DismissMode::Both)
    }

    /// Другой колонке разрешено только создать запись. Не выдаём уточнение
    /// или ошибку записи за успешное выполнение удалённой команды.
    pub fn create_voice(&self, text: &str, now: &jiff::Zoned, default_dismiss: DismissMode) -> Result<String, String> {
        let cmd = parse_voice_command(text, now).ok_or("Уточните время и текст команды.")?;
        self.create_command(cmd, now, default_dismiss)
    }

    fn create_command(&self, cmd: TimerCmd, now: &jiff::Zoned, default_dismiss: DismissMode) -> Result<String, String> {
        let now_u = now.timestamp().as_second();
        match cmd {
            TimerCmd::Clarify(message) => Err(message.into()),
            TimerCmd::SetTimer { secs, label } => {
                if !(1..=86400).contains(&secs) {
                    return Err("Могу поставить таймер от 1 секунды до 24 часов.".into());
                }
                let item = self.try_add(Kind::Timer, now_u + secs, secs, label, vec![])?;
                Ok(timer_set_reply(secs, &item.label))
            }
            TimerCmd::SetAlarm { hour, minute, relative_s, repeat_days, label } => {
                let fire_at = match relative_s {
                    Some(delay) => now_u.checked_add(delay),
                    None => next_clock_fire(now, hour, minute, &repeat_days),
                }.ok_or("Не удалось вычислить время будильника.")?;
                let rep = match repeat_days.as_slice() {
                    [] => "",
                    [0, 1, 2, 3, 4] => " по будням",
                    [5, 6] => " по выходным",
                    [0, 1, 2, 3, 4, 5, 6] => " каждый день",
                    _ => " с повтором",
                };
                self.try_add_alarm_with_options(fire_at, label, repeat_days, default_dismiss,
                    DEFAULT_ALARM_FADE_IN_S, true, String::new(), DEFAULT_ALARM_VOLUME)?;
                Ok(format!("Поставил будильник на {hour:02}:{minute:02}{rep}."))
            }
            TimerCmd::SetReminder { schedule, label } => {
                if label.trim().is_empty() {
                    return Err("О чём напомнить?".into());
                }
                let item = self.try_add_reminder(schedule, label)?;
                Ok(format!("Напомню {}.", reminder_summary(&item, now)))
            }
            _ => Err("Можно только поставить таймер, будильник или напоминание.".into()),
        }
    }

    pub fn handle_voice_with(&self, text: &str, now: &jiff::Zoned, default_alarm_dismiss: DismissMode) -> Option<String> {
        let cmd = self.parse_command(text, now)?;
        let now_u = now.timestamp().as_second();
        match cmd {
            TimerCmd::Control(action,q) => Some(self.control(action,&q,now_u)),
            TimerCmd::ShiftTimer { seconds, label } => Some(self.shift_timer(None, &label, seconds, now_u)),
            TimerCmd::UntilAlarm => Some(self.until_alarm(now_u)),
            TimerCmd::AlarmVolume(volume) => {
                let mut st = self.st.lock().unwrap();
                let mut items = st.items.clone();
                let a = items.iter_mut().filter(|i| i.kind == Kind::Alarm && i.active()).min_by_key(|i| i.deadline());
                let Some(a) = a else { return Some("Активных будильников нет.".into()); };
                a.volume = volume;
                if let Err(e) = self.commit(&mut st, items) { return Some(e); }
                Some(format!("Громкость ближайшего будильника — {volume} из десяти."))
            }
            TimerCmd::Snooze(secs) => {
                if !self.ringing_is_alarm() { return None; }
                if self.ringing_dismiss_mode().is_some_and(|m| !m.allows_voice()) {
                    return Some(ALARM_BUTTON_ONLY_REPLY.into());
                }
                Some(self.snooze(now_u, secs).map(|_| format!("Отложил на {}.",format_duration_spoken_ru(secs))).unwrap_or_else(|e| e))
            }
            TimerCmd::Dismiss => {
                if self.ringing_dismiss_mode().is_some_and(|m| !m.allows_voice()) {
                    return Some(ALARM_BUTTON_ONLY_REPLY.into());
                }
                if self.dismiss() {
                    Some("Выключил сигнал.".into())
                } else {
                    None
                }
            }
            TimerCmd::SetTimer { .. } | TimerCmd::SetAlarm { .. } | TimerCmd::SetReminder { .. }
            | TimerCmd::Clarify(_) => Some(self.create_command(cmd, now, default_alarm_dismiss).unwrap_or_else(|e| e)),
            TimerCmd::List { kind } => {
                let items: Vec<Item> = self
                    .list()
                    .into_iter()
                    .filter(|i| (i.active() || i.paused_s.is_some()) && kind.is_none_or(|k| i.kind == k))
                    .collect();
                if items.is_empty() {
                    return Some(match kind {
                        Some(Kind::Timer) => "Активных таймеров нет.".into(),
                        Some(Kind::Alarm) => "Активных будильников нет.".into(),
                        Some(Kind::Reminder) => "Напоминаний нет.".into(),
                        None => "Таймеров, будильников и напоминаний нет.".into(),
                    });
                }
                self.show_item(&items[0]);
                let parts: Vec<String> = items
                    .into_iter()
                    .take(4)
                    .map(|i| match i.kind {
                        Kind::Timer => format!("таймер ({})", format_duration_spoken_ru(i.remaining(now_u))),
                        Kind::Alarm | Kind::Reminder => {
                            let z = jiff::Timestamp::from_second(i.deadline())
                                .map(|t| t.to_zoned(now.time_zone().clone()))
                                .unwrap_or_else(|_| now.clone());
                            if i.kind == Kind::Reminder {
                                return reminder_summary(&i, now);
                            }
                            let prefix = "будильник";
                            if i.label.is_empty() {
                                format!("{prefix} на {:02}:{:02}", z.hour(), z.minute())
                            } else {
                                format!("{prefix} «{}» на {:02}:{:02}", i.label, z.hour(), z.minute())
                            }
                        }
                    })
                    .collect();
                Some(format!("Сейчас стоят: {}.", parts.join(", ")))
            }
            TimerCmd::Cancel { kind, all } => {
                let mut st = self.st.lock().unwrap();
                if let Some((ref item, _)) = st.ringing
                    && kind.is_none_or(|k| item.kind == k)
                {
                    if item.kind == Kind::Alarm && !item.dismiss_mode.allows_voice() {
                        return Some(ALARM_BUTTON_ONLY_REPLY.into());
                    }
                    st.ringing = None;
                    return Some("Сигнал выключен.".into());
                }
                if !all && kind != Some(Kind::Timer) && kind != Some(Kind::Reminder)
                    && let Some(answer) = self.cancel_retry(&mut st)
                {
                    return Some(answer);
                }
                if kind == Some(Kind::Timer) && !all {
                    drop(st);
                    return Some(self.control("cancel", text, now_u));
                }
                let mut items = st.items.clone();
                if all {
                    items.retain(|i| kind.is_some_and(|k| i.kind != k));
                } else {
                    let query = norm(text);
                    let words: Vec<_> = query.split_whitespace().collect();
                    let at = words.iter().enumerate()
                        .find(|(_, w)| matches!(**w, "на" | "в"))
                        .and_then(|(i, _)| parse_clock_slice(&words[i+1..]))
                        .map(|(h, m, _)| (h, m));
                    let mut matches = items.iter().enumerate().filter(|(_, i)|
                        i.active() && kind.is_none_or(|k| i.kind == k)
                        && at.is_none_or(|hm| item_clock_hm(i.deadline(), now.time_zone()) == Some(hm)));
                    if let Some((pos, _)) = matches.next() {
                        if matches.next().is_some() {
                            return Some(if kind == Some(Kind::Alarm) {
                                "Уточните время будильника."
                            } else { "Уточните напоминание." }.into());
                        }
                        items.remove(pos);
                    }
                }
                let removed = st.items.len() - items.len();
                if removed == 0 {
                    Some("Отменять нечего — активных нет.".into())
                } else {
                    if let Err(e) = self.commit(&mut st, items) { return Some(e); }
                    Some(match kind {
                        Some(Kind::Alarm) => "Отменил будильник.".into(),
                        Some(Kind::Reminder) => "Удалил напоминание.".into(),
                        _ => "Отменил таймер.".into(),
                    })
                }
            }
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn handle_tool(&self, args: &Value, now: &jiff::Zoned) -> String {
        self.handle_tool_with(args, now, DismissMode::Both)
    }

    pub fn handle_tool_with(&self, args: &Value, now: &jiff::Zoned, default_alarm_dismiss: DismissMode) -> String {
        let mut act = args["action"].as_str().unwrap_or("");
        let kind = match args["kind"].as_str() {
            Some("timer") => Some(Kind::Timer),
            Some("alarm") => Some(Kind::Alarm),
            Some("reminder") => Some(Kind::Reminder),
            Some(_) if matches!(act, "cancel" | "dismiss") => return "Уточните тип записи.".into(),
            _ => None,
        };
        // Модель иногда присылает dismiss вместо cancel. Сигнал другого
        // типа и запись с чужим id должны оставаться нетронутыми.
        if act == "dismiss" && kind.is_some() && self.ringing_item().is_none_or(|i| kind != Some(i.kind)) {
            act = "cancel";
        }
        let label = args["label"].as_str().unwrap_or("").trim().to_string();
        let now_u = now.timestamp().as_second();
        match act {
            "resume" if args["kind"] == "timer" && duration_arg(args) > 0
                && !self.list().iter().any(|i| i.kind == Kind::Timer && i.paused_s.is_some()) =>
                self.shift_timer(args["id"].as_str(), &label, duration_arg(args), now_u),
            "extend" => self.shift_timer(args["id"].as_str(), &label, duration_arg(args), now_u),
            "pause" | "resume" | "restart" => {
                if let Some(id) = args["id"].as_str() {
                    return self.timer_action(id,act,now_u).map(|_| "Готово.".into()).unwrap_or_else(|e|e);
                }
                self.control(act,&label,now_u)
            }
            "remaining" if args["kind"] == "alarm" => self.until_alarm(now_u),
            "remaining" if args["kind"] == "reminder" =>
                self.until_reminder(args["id"].as_str().filter(|v| !v.is_empty()), &label, now_u),
            "remaining" => self.control(act,&label,now_u),
            "duration" => self.configured_duration(args["id"].as_str().filter(|id| !id.is_empty()), &label),
            "snooze" => {
                if self.ringing_dismiss_mode().is_some_and(|m| !m.allows_voice()) { return ALARM_BUTTON_ONLY_REPLY.into(); }
                self.snooze(now_u, args["minutes"].as_i64().unwrap_or(10).saturating_mul(60))
                    .map(|_| "Отложил будильник.".into()).unwrap_or_else(|e|e)
            }
            "dismiss" => {
                let mut st = self.st.lock().unwrap();
                let Some((item, _)) = &st.ringing else { return "Сейчас ничего не звенит.".into(); };
                if kind.is_some_and(|k| k != item.kind) || args["id"].as_str().is_some_and(|id| id != item.id) {
                    return "Такой сигнал сейчас не звучит.".into();
                }
                if item.kind == Kind::Alarm && !item.dismiss_mode.allows_voice() {
                    return ALARM_BUTTON_ONLY_REPLY.into();
                }
                st.ringing = None;
                "Сигнал выключен.".into()
            }
            "list" => {
                let list = self.list();
                let wanted = kind;
                if let Some(item) = list.iter().find(|i| wanted == Some(i.kind) && (i.active() || i.paused_s.is_some())) {
                    self.show_item(item);
                }
                let active: Vec<Value> = list.into_iter()
                    .filter(|i| wanted.is_none_or(|k| k == i.kind))
                    .filter(|i| i.active() || i.paused_s.is_some())
                    .map(|i| {
                        let z = jiff::Timestamp::from_second(i.deadline())
                            .map(|t| t.to_zoned(now.time_zone().clone()))
                            .ok();
                        json!({
                            "id": i.id, "kind": i.kind, "label": i.label,
                            "duration_s": (i.kind == Kind::Timer).then_some(i.duration_s),
                            "remaining_s": i.remaining(now_u), "paused": i.paused_s.is_some(),
                            "at": z.map(|z| format!("{:02}:{:02}", z.hour(), z.minute()))
                        })
                    })
                    .collect();
                json!(active).to_string()
            }
            "cancel" => {
                let id = args["id"].as_str().filter(|v| !v.is_empty());
                if id.is_none() && kind.is_none() && label.is_empty() {
                    return "Уточните, что отменить: таймер, будильник или напоминание.".into();
                }
                let mut st = self.st.lock().unwrap();
                if let Some((item, _)) = &st.ringing
                    && kind.is_none_or(|k| k == item.kind)
                    && id.is_none_or(|v| v == item.id)
                    && (label.is_empty() || norm(&item.label) == norm(&label))
                {
                    if item.kind == Kind::Alarm && !item.dismiss_mode.allows_voice() {
                        return ALARM_BUTTON_ONLY_REPLY.into();
                    }
                    st.ringing = None;
                    return "Сигнал выключен.".into();
                }
                let mut candidates = st.items.iter().filter(|i| id.map_or_else(
                    || i.active() || i.paused_s.is_some(), |v| v == i.id)
                    && kind.is_none_or(|k| i.kind == k) && (label.is_empty() || norm(&i.label) == norm(&label)));
                let Some(first) = candidates.next() else { return "Ничего не найдено.".into() };
                if candidates.next().is_some() { return "Уточните, что отменить. Используйте list и id.".into(); }
                let id = first.id.clone();
                let mut items = st.items.clone();
                items.retain(|i| i.id != id);
                if let Err(e) = self.commit(&mut st, items) { return e; }
                "Отменено.".into()
            }
            "set_timer" => {
                let secs = if let Some(time) = args["time"].as_str().filter(|s| !s.trim().is_empty()) {
                    let Some((h, m)) = parse_hhmm(time) else { return "Уточните время окончания таймера.".into() };
                    let Some(secs) = timer_until(now, h, m) else { return "Не удалось вычислить время таймера.".into() };
                    secs
                } else { duration_arg(args) };
                self.create_command(TimerCmd::SetTimer { secs, label }, now, default_alarm_dismiss)
                    .unwrap_or_else(|e| e)
            }
            "set_alarm" => {
                let days: Vec<u8> = args["repeat_days"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_u64().and_then(|d| u8::try_from(d).ok()).filter(|d| *d < 7))
                    .collect();
                let rel_secs = duration_arg(args);
                let (fire_at, hour, minute) = if let Some(t) = args["time"].as_str().and_then(parse_hhmm) {
                    let Some(ts) = next_clock_fire(now, t.0, t.1, &days) else {
                        return "Не удалось вычислить время будильника.".into();
                    };
                    (ts, t.0, t.1)
                } else if (1..=86400).contains(&rel_secs) {
                    let target = (now.timestamp() + jiff::Span::new().seconds(rel_secs))
                        .to_zoned(now.time_zone().clone());
                    let (h, m) = (target.hour() as u8, target.minute() as u8);
                    let fire = if days.is_empty() {
                        now_u + rel_secs
                    } else {
                        let Some(ts) = next_clock_fire(now, h, m, &days) else {
                            return "Не удалось вычислить время будильника.".into();
                        };
                        ts
                    };
                    (fire, h, m)
                } else {
                    return "Укажи время будильника ЧЧ:ММ или через сколько разбудить (hours/minutes).".into();
                };
                let volume = args["volume"]
                    .as_i64()
                    .map(|v| v.clamp(i64::from(MIN_ALARM_VOLUME), i64::from(MAX_ALARM_VOLUME)) as u8)
                    .unwrap_or(DEFAULT_ALARM_VOLUME);
                if let Err(e) = self.try_add_alarm_with_options(
                    fire_at,
                    label,
                    days,
                    default_alarm_dismiss,
                    DEFAULT_ALARM_FADE_IN_S,
                    true,
                    String::new(),
                    volume,
                ) { return e; }
                format!("Будильник поставлен на {hour:02}:{minute:02}.")
            }
            "set_reminder" => {
                if label.is_empty() { return "О чём напомнить?".into(); }
                let mut args = args.clone();
                if let Some(fields) = args.as_object_mut() {
                    for key in ["time", "date", "repeat_until"] {
                        if fields.get(key).and_then(Value::as_str).is_some_and(|s| s.trim().is_empty()) {
                            fields.remove(key);
                        }
                    }
                    for key in ["seconds", "minutes", "in_minutes", "hours", "repeat_seconds"] {
                        if fields.get(key).and_then(Value::as_i64) == Some(0) {
                            fields.remove(key);
                        }
                    }
                }
                match reminder_schedule(now, &args) {
                    Ok(schedule) => self.create_command(TimerCmd::SetReminder { schedule, label }, now, default_alarm_dismiss)
                        .unwrap_or_else(|e| e),
                    Err(message) => message.into(),
                }
            }
            _ => "Неизвестное действие schedule.".into(),
        }
    }
}

pub(crate) fn duration_arg(args: &Value) -> i64 {
    let seconds = args["seconds"].as_i64().unwrap_or(0);
    let minutes = args["minutes"].as_i64().filter(|v| *v != 0)
        .or_else(|| args["in_minutes"].as_i64()).unwrap_or(0);
    let hours = args["hours"].as_i64().unwrap_or(0);
    if seconds < 0 || minutes < 0 || hours < 0 { return 0; }
    seconds.saturating_add(minutes.saturating_mul(60)).saturating_add(hours.saturating_mul(3600))
}

/// Готовый синтезированный сигнал таймера/будильника (16 кГц моно).
pub fn chime() -> Vec<i16> {
    let rate = 16000.0;
    let mut out = vec![];
    for _ in 0..3 {
        for f in [880.0, 1174.66, 1567.98] {
            let n = (0.12 * rate) as usize;
            for i in 0..n {
                let env = (i.min(n - i) as f64 / (0.01 * rate)).min(1.0);
                out.push((10000.0 * env * (2.0 * std::f64::consts::PI * f * i as f64 / rate).sin()) as i16);
            }
            out.extend(std::iter::repeat_n(0, 16000 / 30));
        }
        out.extend(std::iter::repeat_n(0, 16000 / 4));
    }
    out
}

pub(crate) fn parse_hhmm(s: &str) -> Option<(u8, u8)> {
    let (a, b) = s.trim().split_once(':')?;
    let h = a.trim().parse::<u8>().ok()?;
    let m = b.trim().parse::<u8>().ok()?;
    (h < 24 && m < 60).then_some((h, m))
}

pub(crate) fn item_clock_hm(fire_at: i64, tz: &jiff::tz::TimeZone) -> Option<(u8, u8)> {
    let z = jiff::Timestamp::from_second(fire_at)
        .ok()?
        .to_zoned(tz.clone());
    Some((z.hour() as u8, z.minute() as u8))
}

fn reminder_day(now: &jiff::Zoned, target: &jiff::Zoned) -> String {
    if target.date() == now.date() { "сегодня".into() }
    else if now.date().tomorrow().ok() == Some(target.date()) { "завтра".into() }
    else { target.strftime("%d.%m.%Y").to_string() }
}

fn reminder_summary(item: &Item, now: &jiff::Zoned) -> String {
    let target = jiff::Timestamp::from_second(item.fire_at)
        .map(|t| t.to_zoned(now.time_zone().clone())).unwrap_or_else(|_| now.clone());
    let repeat = if let Some(interval) = &item.reminder_interval {
        let until = interval.until_at.and_then(|at| item_clock_hm(at, now.time_zone()))
            .map(|(h, m)| format!(" до {h:02}:{m:02}")).unwrap_or_default();
        format!(", раз в {}{until}", format_duration_spoken_ru(interval.seconds))
    } else {
        match item.repeat_days.as_slice() {
            [] => String::new(),
            [0, 1, 2, 3, 4, 5, 6] => ", каждый день".into(),
            [0, 1, 2, 3, 4] => ", по будням".into(),
            [5, 6] => ", по выходным".into(),
            days => format!(", повтор: {}", days.iter()
                .filter_map(|&day| WEEKDAYS.get(day as usize).map(|p| p.0))
                .collect::<Vec<_>>().join(", ")),
        }
    };
    format!("{} в {:02}:{:02}{repeat} — {}", reminder_day(now, &target), target.hour(), target.minute(), item.label)
}

pub(crate) fn parse_repeat_days(v: &Value) -> Result<Vec<u8>, &'static str> {
    if v.is_null() {
        return Ok(vec![]);
    }
    let arr = v.as_array().ok_or("Дни повтора должны быть массивом чисел 0..6")?;
    let mut days = Vec::new();
    for entry in arr {
        let day = entry.as_u64().filter(|&day| day < 7)
            .ok_or("Некорректный день недели (ожидается 0..6)")? as u8;
        days.push(day);
    }
    days.sort_unstable();
    days.dedup();
    Ok(days)
}

pub(crate) fn reminder_schedule(now: &jiff::Zoned, args: &Value) -> Result<ReminderSchedule, &'static str> {
    let repeat_days = parse_repeat_days(&args["repeat_days"])?;
    if !args["repeat_seconds"].is_null() {
        let seconds = args["repeat_seconds"].as_i64().filter(|s| (60..=31_536_000).contains(s))
            .ok_or("Укажите интервал повтора от минуты до года")?;
        if !repeat_days.is_empty() {
            return Err("Выберите либо дни недели, либо интервал повтора");
        }
        let current = now.timestamp().as_second();
        let fire_at = if ["time", "date", "hours", "minutes", "in_minutes", "seconds"]
            .iter().all(|key| args[*key].is_null()) {
            current + seconds
        } else {
            reminder_fire(now, args)?
        };
        jiff::Timestamp::from_second(fire_at).map_err(|_| "Проверьте время напоминания")?;
        let until_at = if args["repeat_until"].is_null() {
            None
        } else {
            let time = args["repeat_until"].as_str().and_then(parse_hhmm)
                .ok_or("Укажите время окончания повтора в формате ЧЧ:ММ")?;
            let end = reminder_fire(now, &json!({
                "date": now.date().to_string(), "time": format!("{:02}:{:02}", time.0, time.1),
            }))?;
            if fire_at > end {
                return Err("До указанного окончания не успеет прозвучать ни одно напоминание");
            }
            Some(end)
        };
        return Ok(ReminderSchedule { fire_at, repeat_days, interval: Some(ReminderInterval { seconds, until_at }) });
    }
    if !args["repeat_until"].is_null() {
        return Err("Укажите интервал повтора");
    }
    if repeat_days.is_empty() {
        return reminder_fire(now, args).map(ReminderSchedule::once);
    }
    if ["date", "hours", "minutes", "in_minutes", "seconds"].iter().any(|key| !args[*key].is_null()) {
        return Err("Для повтора по дням укажите время ЧЧ:ММ");
    }
    let (h, m) = args["time"].as_str().and_then(parse_hhmm).ok_or("Укажите время напоминания")?;
    let fire_at = clock_fire(now, h, m, &repeat_days, true)
        .ok_or("Не удалось вычислить время напоминания")?;
    Ok(ReminderSchedule { fire_at, repeat_days, interval: None })
}

pub(crate) fn next_reminder_repeat(item: &Item, now: &jiff::Zoned) -> Option<i64> {
    if let Some(interval) = &item.reminder_interval {
        if interval.seconds < 60 { return None; }
        let elapsed = (now.timestamp().as_second() - item.fire_at).max(0);
        let next = item.fire_at.checked_add((elapsed / interval.seconds + 1).checked_mul(interval.seconds)?)?;
        jiff::Timestamp::from_second(next).ok()?;
        return interval.until_at.is_none_or(|end| next <= end).then_some(next);
    }
    if item.repeat_days.is_empty() { return None; }
    let (h, m) = item_clock_hm(item.fire_at, now.time_zone())?;
    clock_fire(now, h, m, &item.repeat_days, true)
}

/// Поле от модели: пустая строка — то же, что его нет.
pub(crate) fn given<'a>(args: &'a Value, key: &str) -> Option<&'a Value> {
    args.get(key).filter(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
}

pub(crate) fn reminder_fire(now: &jiff::Zoned, args: &Value) -> Result<i64, &'static str> {
    let current = now.timestamp().as_second();
    if given(args, "time").is_none() && ["in_minutes", "minutes", "seconds", "hours"].iter().any(|key| !args[*key].is_null()) {
        let secs = duration_arg(args);
        if !(1..=31_536_000).contains(&secs) { return Err("Укажите задержку от секунды до года"); }
        return Ok(current + secs);
    }
    let (h,m) = args["time"].as_str().and_then(parse_hhmm).ok_or("Укажите время напоминания")?;
    let Some(date) = given(args, "date") else {
        return next_clock_fire(now, h, m, &[]).ok_or("Не удалось вычислить время напоминания");
    };
    let date = date.as_str().and_then(|d| d.parse::<jiff::civil::Date>().ok())
        .ok_or("Укажите дату в формате ГГГГ-ММ-ДД")?;
    let when = date.at(h as i8, m as i8, 0, 0).to_zoned(now.time_zone().clone())
        .map_err(|_| "Проверьте время напоминания")?;
    if when.date() != date || when.hour() != h as i8 || when.minute() != m as i8 {
        return Err("Этого времени нет из-за перевода часов");
    }
    let ts = when.timestamp().as_second();
    (ts > current).then_some(ts).ok_or("Это время уже прошло")
}

pub(crate) fn next_clock_fire(now: &jiff::Zoned, hour: u8, minute: u8, repeat_days: &[u8]) -> Option<i64> {
    clock_fire(now, hour, minute, repeat_days, false)
}

fn clock_fire(now: &jiff::Zoned, hour: u8, minute: u8, repeat_days: &[u8], exact: bool) -> Option<i64> {
    let base_date = now.date();
    for day_off in 0..=if exact { 14 } else { 7 } {
        let d = base_date.checked_add(jiff::Span::new().days(day_off)).ok()?;
        let wd = (d.weekday().to_monday_zero_offset()) as u8;
        if !repeat_days.is_empty() && !repeat_days.contains(&wd) {
            continue;
        }
        let dt = d.at(hour as i8, minute as i8, 0, 0);
        let z = dt.to_zoned(now.time_zone().clone()).ok()?;
        let ts = z.timestamp().as_second();
        if ts > now.timestamp().as_second()
            && (!exact || (z.date() == d && z.hour() == hour as i8 && z.minute() == minute as i8)) {
            return Some(ts);
        }
    }
    None
}

pub(crate) fn next_repeat_fire(now: &jiff::Zoned, prev_fire: i64, repeat_days: &[u8]) -> Option<i64> {
    let (h, m) = item_clock_hm(prev_fire, now.time_zone())?;
    next_clock_fire(now, h, m, repeat_days)
}

pub fn format_duration_ru(secs: i64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let mut parts = vec![];
    if h > 0 {
        parts.push(format!("{h} ч"));
    }
    if m > 0 {
        parts.push(format!("{m} мин"));
    }
    if s > 0 || parts.is_empty() {
        parts.push(format!("{s} сек"));
    }
    parts.join(" ")
}

fn ru_plural(n: i64, one: &'static str, few: &'static str, many: &'static str) -> &'static str {
    let m100 = n.abs() % 100;
    let m10 = n.abs() % 10;
    if (11..=14).contains(&m100) {
        many
    } else if m10 == 1 {
        one
    } else if (2..=4).contains(&m10) {
        few
    } else {
        many
    }
}

pub fn format_duration_spoken_ru(secs: i64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let mut parts = vec![];
    if h > 0 {
        parts.push(format!("{h} {}", ru_plural(h, "час", "часа", "часов")));
    }
    if m > 0 {
        parts.push(format!("{m} {}", ru_plural(m, "минута", "минуты", "минут")));
    }
    if s > 0 || parts.is_empty() {
        parts.push(format!("{s} {}", ru_plural(s, "секунда", "секунды", "секунд")));
    }
    parts.join(" ")
}

fn timer_set_reply(secs: i64, label: &str) -> String {
    let span = format_duration_spoken_ru(secs);
    if label.is_empty() {
        format!("Хорошо, {span}, отсчёт пошёл.")
    } else {
        format!("Хорошо, {span} на «{label}», отсчёт пошёл.")
    }
}

fn norm(s: &str) -> String {
    s.to_lowercase()
        .replace('ё', "е")
        .chars()
        .map(|c| if c.is_alphanumeric() || c.is_whitespace() || c == ':' { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn ru_num(w: &str) -> Option<i64> {
    if let Ok(n) = w.parse::<i64>() {
        return Some(n);
    }
    match w {
        "ноль" => Some(0),
        "один" | "одна" | "одну" => Some(1),
        "два" | "две" => Some(2),
        "три" => Some(3),
        "четыре" => Some(4),
        "пять" => Some(5),
        "шесть" => Some(6),
        "семь" => Some(7),
        "восемь" => Some(8),
        "девять" => Some(9),
        "десять" => Some(10),
        "одиннадцать" => Some(11),
        "двенадцать" => Some(12),
        "тринадцать" => Some(13),
        "четырнадцать" => Some(14),
        "пятнадцать" => Some(15),
        "шестнадцать" => Some(16),
        "семнадцать" => Some(17),
        "восемнадцать" => Some(18),
        "девятнадцать" => Some(19),
        "двадцать" => Some(20),
        "тридцать" => Some(30),
        "сорок" => Some(40),
        "пятьдесят" => Some(50),
        "шестьдесят" => Some(60),
        "семьдесят" => Some(70),
        "восемьдесят" => Some(80),
        "девяносто" => Some(90),
        _ => None,
    }
}

pub(crate) fn consume_ru_num(words: &[&str]) -> Option<(i64, usize)> {
    let a = ru_num(words.first()?)?;
    if (20..=90).contains(&a) && a % 10 == 0
        && let Some(b) = words.get(1).and_then(|w| ru_num(w)).filter(|b| (1..=9).contains(b))
    {
        return Some((a + b, 2));
    }
    Some((a, 1))
}

fn missed_file(schedule: &Path) -> String {
    let stem = schedule.file_stem().and_then(|s| s.to_str()).unwrap_or("timers");
    format!("{stem}-missed.json")
}

fn notes_file(schedule: &Path) -> String {
    let stem = schedule.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    format!("{stem}-notes.json")
}

const MONTHS_OF: [&str; 12] = ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа",
    "сентября", "октября", "ноября", "декабря"];

/// Фраза без обращения, «пожалуйста» и обычных концовок.
fn bare_question(text: &str) -> String {
    let n = norm(text);
    let mut n = n.as_str();
    for prefix in ["джарвис ", "алиса ", "яндекс ", "а ", "ну ", "скажи ", "расскажи "] {
        n = n.strip_prefix(prefix).unwrap_or(n);
    }
    for suffix in [" пожалуйста", " пока спал", " пока спала", " пока меня не было", " за ночь"] {
        n = n.strip_suffix(suffix).unwrap_or(n);
    }
    n.to_string()
}

/// «Что нового?» — только целая фраза. Без «какие новости»: это вопрос о новостях в мире.
pub fn asks_news(text: &str) -> bool {
    matches!(bare_question(text).as_str(), "что нового" | "что новенького" | "есть что нибудь новое")
}

/// «Что я пропустил?» — только целая фраза, с обычными концовками.
pub fn asks_missed(text: &str) -> bool {
    let n = bare_question(text);
    matches!(n.as_str(), "что я пропустил" | "что я пропустила" | "что мы пропустили" | "что пропущено" | "что я тут пропустил"
        | "пропущенные напоминания" | "пропущенные объявления" | "пропущенные сообщения" | "есть пропущенные" | "есть ли пропущенные")
}

/// Restricted grammar for an active signal. Never dispatch home or media commands.
pub fn ringing_delay(text: &str) -> Option<i64> {
    let n=norm(text);
    let mut words=n.split_whitespace().collect::<Vec<_>>();
    if words.last()==Some(&"пожалуйста") { words.pop(); }
    let (verb,mut rest)=words.split_first()?;
    match *verb {
        "дай" if rest.starts_with(&["поспать"])=>rest=&rest[1..],
        "отложи"|"перенеси"|"продли"|"еще"=>{},
        _=>return None,
    }
    if matches!(rest.first().copied(),Some("таймер"|"будильник"|"сигнал")) {rest=&rest[1..];}
    if rest.is_empty() && matches!(*verb,"отложи"|"дай") {return Some(600)}
    if rest.first()==Some(&"на") {rest=&rest[1..];}
    let (secs,n)=parse_duration_slice(rest)?;
    (n==rest.len() && (1..=86400).contains(&secs)).then_some(secs)
}

fn duration_unit(word: &str) -> Option<i64> {
    match word {
        "ч" | "час" | "часа" | "часов" => Some(3600),
        "мин" | "минута" | "минуту" | "минуты" | "минут" => Some(60),
        "сек" | "секунда" | "секунду" | "секунды" | "секунд" => Some(1),
        "день" | "дня" | "дней" | "сутки" | "суток" => Some(86400),
        "неделя" | "неделю" | "недели" | "недель" => Some(604800),
        _ => None,
    }
}

fn duration_part(words: &[&str]) -> Option<(i64, usize)> {
    let w = *words.first()?;
    if w == "полчаса" { return Some((1800, 1)); }
    if w == "полминуты" { return Some((30, 1)); }
    if matches!(w, "пол" | "полтора" | "полторы") {
        let unit = duration_unit(words.get(1)?)?;
        return Some((if w == "пол" { unit / 2 } else { unit + unit / 2 }, 2));
    }
    if let Some((n, used)) = consume_ru_num(words) {
        return Some((n.checked_mul(duration_unit(words.get(used)?)?)?, used + 1));
    }
    if let Some(i) = w.find(|c: char| !c.is_ascii_digit()).filter(|&i| i > 0) {
        let n = w[..i].parse::<i64>().ok()?;
        return Some((n.checked_mul(duration_unit(&w[i..])?)?, 1));
    }
    if matches!(w, "минут" | "секунд" | "часов") {
        let start = 1 + usize::from(words.get(1) == Some(&"на"));
        let (n, used) = consume_ru_num(&words[start..])?;
        return Some((n.checked_mul(duration_unit(w)?)?, start + used));
    }
    matches!(w, "час" | "минуту" | "минута" | "секунду" | "секунда" | "день" | "сутки" | "неделю")
        .then(|| (duration_unit(w).unwrap(), 1))
}

/// Просьба поставить таймер, после которой идёт ещё один вопрос или команда.
fn sets_timer_and_asks(words: &[&str]) -> bool {
    let Some(timer) = words.iter().position(|w| matches!(*w, "таймер" | "засеки")) else { return false };
    let sets = words[timer] == "засеки" || words[..timer].iter().any(|w| matches!(*w,
        "поставь" | "поставить" | "заведи" | "запусти" | "включи" | "установи" | "сделай" | "создай"));
    let Some((at, used)) = (timer + 1..words.len())
        .find_map(|i| parse_duration_slice(&words[i..]).map(|(_, used)| (i, used))) else { return false };
    let tail = &words[at + used..];
    let tail = tail.strip_prefix(&["и"]).or_else(|| tail.strip_prefix(&["а"])).unwrap_or(tail);
    sets && matches!(tail, ["скажи" | "расскажи" | "ответь" | "подскажи" | "посчитай" | "сколько" | "какая" | "какой" | "какое" | "когда", ..]
        | ["еще" | "заодно" | "потом", "скажи" | "расскажи" | "ответь" | "подскажи" | "посчитай" | "сколько", ..])
}

pub(crate) fn parse_duration_slice(words: &[&str]) -> Option<(i64, usize)> {
    let mut i = 0;
    let mut total = 0i64;
    while i < words.len() {
        let start = i + usize::from(i != 0 && words[i] == "и");
        let Some((seconds, used)) = duration_part(&words[start..]) else { break };
        total = total.checked_add(seconds)?;
        i = start + used;
    }
    (i > 0).then_some((total, i))
}

fn timer_until(now: &jiff::Zoned, hour: u8, minute: u8) -> Option<i64> {
    let fire = next_clock_fire(now, hour, minute, &[])?;
    // В день перевода часов указанная минута может не существовать.
    (item_clock_hm(fire, now.time_zone()) == Some((hour, minute)))
        .then(|| fire - now.timestamp().as_second())
}

pub(crate) fn timer_clock(words: &[&str]) -> Option<(u8, u8, usize)> {
    // «До восьми тридцати вечера», в том числе после удаления двоеточия
    // распознавателем. Не меняем падежи в названии таймера.
    let clock: Vec<_> = words.iter().map(|&w| match w {
        "нуля" | "ноля" => "ноль", "одного" | "часу" => "один", "двух" => "два",
        "трех" => "три", "четырех" => "четыре", "пяти" => "пять", "шести" => "шесть",
        "семи" => "семь", "восьми" => "восемь", "девяти" => "девять", "десяти" => "десять",
        "одиннадцати" => "одиннадцать", "двенадцати" => "двенадцать", "тринадцати" => "тринадцать",
        "четырнадцати" => "четырнадцать", "пятнадцати" => "пятнадцать", "шестнадцати" => "шестнадцать",
        "семнадцати" => "семнадцать", "восемнадцати" => "восемнадцать", "девятнадцати" => "девятнадцать",
        "двадцати" => "двадцать", "тридцати" => "тридцать", "сорока" => "сорок", "пятидесяти" => "пятьдесят",
        _ => w,
    }).collect();
    if let [h, m, ..] = clock.as_slice()
        && h.bytes().all(|c| c.is_ascii_digit()) && m.len() == 2 && m.bytes().all(|c| c.is_ascii_digit()) {
        let hhmm = format!("{h}:{m}");
        let mut parts = vec![hhmm.as_str()];
        parts.extend_from_slice(&clock[2..]);
        return parse_clock_slice(&parts).map(|(h, m, n)| (h, m, n + 1));
    }
    parse_clock_slice(&clock)
}

fn parse_clock_slice(words: &[&str]) -> Option<(u8, u8, usize)> {
    if words.is_empty() {
        return None;
    }
    if let Some((h, m)) = parse_hhmm(words[0]) {
        let mut used = 1;
        let mut hour = h;
        if let Some(daypart) = words.get(1).copied() {
            if matches!(daypart, "вечера" | "дня") && (1..=11).contains(&hour) {
                hour += 12;
                used = 2;
            } else if daypart == "ночи" && hour == 12 {
                hour = 0;
                used = 2;
            } else if daypart == "утра" {
                used = 2;
            }
        }
        return Some((hour, m, used));
    }
    let (mut h, mut used) = consume_ru_num(words)?;
    let mut m = 0i64;
    if words.get(used).is_some_and(|w| w.starts_with("час")) {
        used += 1;
    }
    if let Some((m_val, m_used)) = consume_ru_num(&words[used..]) {
        if !words.get(used).is_some_and(|w| matches!(*w, "утра" | "дня" | "вечера" | "ночи")) {
            m = m_val;
            used += m_used;
            if words.get(used).is_some_and(|w| w.starts_with("минут")) {
                used += 1;
            }
        }
    }
    if let Some(daypart) = words.get(used).copied() {
        if matches!(daypart, "вечера" | "дня") && (1..=11).contains(&h) {
            h += 12;
            used += 1;
        } else if daypart == "ночи" && h == 12 {
            h = 0;
            used += 1;
        } else if daypart == "утра" {
            used += 1;
        }
    }
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h as u8, m as u8, used))
}

/// Просят разбудить: «разбуди», «можешь разбудить», но не «чтобы никого не разбудить» (#598).
fn asks_to_wake(words: &[&str]) -> bool {
    words.iter().enumerate().any(|(i, w)| w.starts_with("разбуд") && !i.checked_sub(1).is_some_and(|i| words[i] == "не"))
}

/// Возвращает `true`, если во фразе просят именно разбудить / поставить будильник, а не таймер.
pub fn wants_alarm_not_timer(text: &str) -> bool {
    let n = norm(text);
    let words: Vec<&str> = n.split_whitespace().collect();
    // «Не надо будильник», «без будильника».
    let alarm = words.iter().enumerate().any(|(i, w)| w.contains("будильник")
        && !words[i.saturating_sub(2)..i].iter().any(|w| matches!(*w, "не" | "без")));
    let asks_wake = asks_to_wake(&words) || alarm;
    let asks_timer = n.contains("таймер") || n.contains("засек");
    asks_wake && !asks_timer
}

const WEEKDAYS: [(&str, &str, &str); 7] = [
    ("понедельник", "понедельник", "понедельникам"),
    ("вторник", "вторник", "вторникам"),
    ("среда", "среду", "средам"),
    ("четверг", "четверг", "четвергам"),
    ("пятница", "пятницу", "пятницам"),
    ("суббота", "субботу", "субботам"),
    ("воскресенье", "воскресенье", "воскресеньям"),
];

fn voice_reminder_label(words: &[&str]) -> String {
    let subject = match words {
        ["чтобы", "ты", "напомнил" | "напомнила", rest @ ..]
        | ["чтобы", "напомнил" | "напомнила", rest @ ..] => rest.strip_prefix(&["мне"]).unwrap_or(rest),
        ["чтобы", "ты", "мне", "напомнил" | "напомнила", rest @ ..] => rest,
        _ => words,
    };
    subject.join(" ")
}

fn voice_reminder_repeat(words: &[&str], now: &jiff::Zoned) -> Option<TimerCmd> {
    let weekday = |w: &str| WEEKDAYS.iter().position(|&(name, acc, plural)| [name, acc, plural].contains(&w));
    for (i, _) in words.iter().enumerate() {
        let mut args = json!({});
        let used = match &words[i..] {
            ["каждый", "день", ..] => { args["repeat_days"] = json!([0, 1, 2, 3, 4, 5, 6]); 2 }
            ["раз", "в", "день", ..] => { args["repeat_days"] = json!([0, 1, 2, 3, 4, 5, 6]); 3 }
            ["ежедневно", ..] => { args["repeat_days"] = json!([0, 1, 2, 3, 4, 5, 6]); 1 }
            ["по", "будням", ..] | ["в", "будни", ..] => { args["repeat_days"] = json!([0, 1, 2, 3, 4]); 2 }
            ["по", "выходным", ..] | ["в", "выходные", ..] => { args["repeat_days"] = json!([5, 6]); 2 }
            ["каждую", "неделю", "в" | "по", day, ..] | ["раз", "в", "неделю", "в" | "по", day, ..]
                if weekday(day).is_some() => {
                args["repeat_days"] = json!([weekday(day).unwrap()]);
                if words[i] == "раз" { 5 } else { 4 }
            }
            ["еженедельно", "в" | "по", day, ..] if weekday(day).is_some() => {
                args["repeat_days"] = json!([weekday(day).unwrap()]); 3
            }
            ["по" | "каждый" | "каждую" | "каждое", day, ..] if weekday(day).is_some() => {
                args["repeat_days"] = json!([weekday(day).unwrap()]); 2
            }
            ["каждую", "неделю", ..] | ["еженедельно", ..] => {
                return Some(TimerCmd::Clarify("В какой день недели напоминать?"));
            }
            ["каждый", "час", ..] => { args["repeat_seconds"] = json!(3600); 2 }
            ["ежечасно", ..] => { args["repeat_seconds"] = json!(3600); 1 }
            ["раз", "в", duration @ ..] | ["каждые", duration @ ..] | ["каждую", duration @ ..] => {
                let Some((secs, n)) = parse_duration_slice(duration) else { continue; };
                args["repeat_seconds"] = json!(secs);
                words[i..].len() - duration.len() + n
            }
            _ => continue,
        };
        let mut label = [&words[..i], &words[i+used..]].concat();
        if args["repeat_seconds"].is_null() {
            let time = label.iter().enumerate().find_map(|(pos, &word)| {
                if !matches!(word, "в" | "на" | "к") { return None; }
                timer_clock(&label[pos+1..]).map(|(h, m, n)| (pos, h, m, n))
            });
            let Some((pos, h, m, n)) = time else {
                return Some(TimerCmd::Clarify("Во сколько напоминать?"));
            };
            args["time"] = json!(format!("{h:02}:{m:02}"));
            label.drain(pos..=pos+n);
        } else {
            let limit = label.windows(3).position(|words| {
                matches!(words, ["сделай" | "поставь" | "установи", "ограничение", "до"])
            });
            let cutoff = if let Some(start) = limit {
                timer_clock(&label[start+3..]).map(|(h, m, n)| (start, start+3+n, h, m))
            } else {
                (i..label.len()).chain(0..i).find_map(|pos| {
                    if label[pos] != "до" { return None; }
                    timer_clock(&label[pos+1..]).map(|(h, m, n)| (pos, pos+1+n, h, m))
                })
            };
            if let Some((start, end, h, m)) = cutoff {
                args["repeat_until"] = json!(format!("{h:02}:{m:02}"));
                label.drain(start..end);
            } else if limit.is_some() || label.get(i) == Some(&"до") {
                return Some(TimerCmd::Clarify("До какого времени напоминать?"));
            }
        }
        let label = voice_reminder_label(&label);
        return Some(match reminder_schedule(now, &args) {
            Ok(schedule) => TimerCmd::SetReminder { schedule, label },
            Err(msg) => TimerCmd::Clarify(msg),
        });
    }
    None
}

/// Только вопросы о заданной длительности, без запросов на изменение таймера.
/// «Сколько осталось» имеет прежний смысл, даже если во фразе есть «на сколько».
pub(crate) fn asks_timer_duration(text: &str) -> bool {
    let clean = norm(text);
    let words: Vec<_> = clean.split_whitespace().collect();
    if !words.iter().any(|w| w.starts_with("таймер"))
        || words.iter().any(|w| w.starts_with("остал") || w.starts_with("остат"))
        || words.iter().any(|w| matches!(*w, "не" | "поставь" | "поставить" | "создай" | "добавь"
            | "установи" | "заведи" | "запусти" | "включи" | "сделай" | "отмени" | "удали"
            | "убери" | "останови" | "выключи" | "отключи" | "продли" | "перенеси"
            | "возобнови" | "перезапусти" | "ставить" | "ставь" | "ставят" | "продлить" | "перенести")) {
        return false;
    }
    words.windows(2).any(|w| w == ["на", "сколько"])
        || (words.iter().any(|w| w.starts_with("длительност") || w.starts_with("продолжительност"))
            && !words.iter().any(|w| matches!(*w, "измени" | "увеличь" | "уменьши")))
        || (words.iter().any(|w| *w == "сколько")
            && words.iter().any(|w| w.starts_with("поставлен") || w.starts_with("установлен")
                || matches!(*w, "поставил" | "поставила" | "поставили")))
}

pub fn parse_voice_command(text: &str, now: &jiff::Zoned) -> Option<TimerCmd> {
    let raw = norm(text);
    let mut words: Vec<&str> = raw.split_whitespace().collect();
    while words
        .first()
        .is_some_and(|w| matches!(*w, "эй" | "слушай" | "так" | "ну" | "джарвис" | "jarvis" | "алиса" | "яндекс" | "пожалуйста"))
    {
        words.remove(0);
    }
    while words.last().is_some_and(|w| *w == "пожалуйста") {
        words.pop();
    }
    if words.is_empty() {
        return None;
    }
    if words.len() > 1 && matches!(words[0], "можешь" | "можно" | "давай") { words.remove(0); }
    if let Some(rest) = words.strip_prefix(&["я", "говорю"]).or_else(|| words.strip_prefix(&["я", "же", "говорю"]))
        && matches!(rest, ["напомни" | "напоминание", ..] | [_, "напоминание", ..] | [_, "мне", "напоминание", ..]) {
        words.drain(..words.len() - rest.len());
    }
    if words.first() == Some(&"не") { return None; }
    if matches!(words.as_slice(), ["засеки"] | ["засеки", "время"]) { return None; }
    // Без длительности «начни отсчёт» запускает секундомер.
    if let ["начни" | "запусти" | "включи", "отсчет", rest @ ..] = words.as_slice() {
        if rest.is_empty() { return None; }
        words[0] = "поставь";
        words[1] = "таймер";
    }
    let clean = words.join(" ");
    let create = matches!(words[0], "поставь" | "создай" | "добавь" | "установи" | "заведи" | "запусти" | "включи" | "сделай" | "поставить" | "создать");
    let object = if create {
        let start = 1 + words[1..].iter().take_while(|w| matches!(**w, "мне" | "пожалуйста")).count();
        &words[start..]
    } else {
        words.as_slice()
    };

    if let ["напомни" | "напоминание", rest @ ..] = object {
        let rest = rest.strip_prefix(&["мне"]).unwrap_or(rest);
        if let Some(cmd) = voice_reminder_repeat(rest, now) {
            return Some(cmd);
        }
        let day = rest.iter().position(|w| matches!(*w, "сегодня" | "завтра" | "послезавтра"));
        for (i, &prep) in rest.iter().enumerate() {
            let tail = &rest[i+1..];
            let (fire_at, consumed) = match prep {
                "через" | "спустя" | "на" if day.is_none() && (prep != "на" || parse_duration_slice(tail).is_some()) => {
                    let Some((secs,n)) = parse_duration_slice(tail) else { continue };
                    if !(1..=31_536_000).contains(&secs) {
                        return Some(TimerCmd::Clarify("Укажите задержку от секунды до года."));
                    }
                    (now.timestamp().as_second() + secs, n)
                }
                "в" | "на" | "к" => {
                    let Some((h,m,n)) = parse_clock_slice(tail) else { continue };
                    let mut args = json!({"time": format!("{h:02}:{m:02}")});
                    if let Some(pos) = day {
                        let days = match rest[pos] { "сегодня" => 0, "завтра" => 1, _ => 2 };
                        args["date"] = json!(now.date().checked_add(jiff::Span::new().days(days)).ok()?.to_string());
                    }
                    match reminder_fire(now, &args) {
                        Ok(ts) => (ts, n),
                        Err(msg) => return Some(TimerCmd::Clarify(msg)),
                    }
                }
                _ => continue,
            };
            let subject = rest.iter().enumerate().filter_map(|(idx,w)| {
                (!(i..=i+consumed).contains(&idx) && Some(idx) != day &&
                    !(*w == "на" && day == Some(idx+1))).then_some(*w)
            }).collect::<Vec<_>>();
            let label = voice_reminder_label(&subject);
            return Some(TimerCmd::SetReminder { schedule: ReminderSchedule::once(fire_at), label });
        }
        // «Напомни, как работает…» остаётся обычным вопросом.
        if object.first() == Some(&"напоминание") || rest.is_empty() || day.is_some() ||
            rest.iter().any(|w| matches!(*w, "через" | "спустя")) {
            return Some(TimerCmd::Clarify("Когда и о чём напомнить?"));
        }
        return None;
    }

    if ["хватит звенеть", "отключи сигнал", "выключи сигнал"]
        .iter()
        .any(|p| clean == *p)
    {
        return Some(TimerCmd::Dismiss);
    }

    if clean.contains("сколько") && (clean.contains("спать") || clean.contains("до подъема")
        || clean.contains("будильник") && (clean.contains("остал") || clean.contains("до будильника"))) {
        return Some(TimerCmd::UntilAlarm);
    }
    if clean.contains("громкость будильника") {
        let n = ru_num(words.last()?).or_else(|| words.last()?.parse().ok())?;
        return (1..=10).contains(&n).then_some(TimerCmd::AlarmVolume(n as u8));
    }
    if clean.starts_with("отложи будильник") || clean.starts_with("еще ") || clean.starts_with("дай поспать") {
        let delay = (0..words.len()).find_map(|i| parse_duration_slice(&words[i..]).map(|v|v.0));
        if delay.is_some() || !clean.starts_with("еще ") { return Some(TimerCmd::Snooze(delay.unwrap_or(600))); }
    }
    if clean.contains("таймер") && !(words[0] == "добавь" && object.first() == Some(&"таймер"))
        && words.iter().any(|w| matches!(*w,
        "перенеси" | "перенести" | "отложи" | "продли" | "продлить" | "добавь" | "сдвинь" | "увеличь"))
    {
        let pos = words.iter().position(|w| w.starts_with("таймер"))?;
        let (at, (seconds, used)) = (0..words.len()).find_map(|i| parse_duration_slice(&words[i..]).map(|v| (i, v)))?;
        let label = words.iter().enumerate().skip(pos+1)
            .filter(|(i,w)| !(at..at+used).contains(i) && !matches!(**w, "на"|"к"|"еще"|"позже"))
            .map(|(_,w)| *w).collect::<Vec<_>>().join(" ");
        return Some(TimerCmd::ShiftTimer { seconds, label });
    }
    // «Поставь таймер на 9 минут и скажи, сколько будет 12 на 12»: здесь две просьбы, и «сколько»
    // не про остаток. Такую фразу целиком разбирает модель, она умеет и поставить таймер, и ответить.
    if sets_timer_and_asks(&words) { return None; }
    if asks_timer_duration(&clean) { return Some(TimerCmd::Control("duration",clean)); }
    if clean.contains("таймер") || clean == "сколько осталось" || clean == "сколько времени осталось" {
        let action = if clean.contains("сколько") || clean.contains("остаток") { Some("remaining") }
            else if clean.contains("на пауз") || clean.starts_with("пауза таймер") || clean.contains("приостанови") { Some("pause") }
            else if clean.contains("продолж") || clean.contains("возобнов") || clean.contains("сними с паузы") { Some("resume") }
            else if clean.contains("заново") || clean.contains("перезапусти") { Some("restart") }
            else { None };
        if let Some(a) = action { return Some(TimerCmd::Control(a,clean)); }
    }

    // Отмена / удаление
    if ["отмени", "удали", "убери", "сбрось", "останови", "выключи", "отключи", "выруби", "отключить", "выключить"]
        .iter()
        .any(|v| words[0] == *v || (words[0] == "будильник" && words.get(1) == Some(v)))
        && ["таймер", "будильник", "напомин"].iter().any(|k| clean.contains(k))
    {
        let kind = if clean.contains("будильник") {
            Some(Kind::Alarm)
        } else if clean.contains("напомин") {
            Some(Kind::Reminder)
        } else {
            Some(Kind::Timer)
        };
        let all = clean.contains("все ") || clean.contains("всех");
        return Some(TimerCmd::Cancel { kind, all });
    }

    // Статус / список
    if ["проверь", "покажи", "на сколько", "во сколько", "сколько осталось", "какие", "когда будильник", "список таймер", "список будильник", "есть ли таймер"]
        .iter()
        .any(|p| clean.starts_with(p))
        && ["таймер", "будильник", "напомин"].iter().any(|k| clean.contains(k))
    {
        let kind = if clean.contains("будильник") {
            Some(Kind::Alarm)
        } else if clean.contains("напомин") {
            Some(Kind::Reminder)
        } else if clean.contains("таймер") {
            Some(Kind::Timer)
        } else {
            None
        };
        return Some(TimerCmd::List { kind });
    }

    // Таймер: "поставь таймер на ...", "засеки ...", "таймер на ..."
    if let ["таймер" | "засеки", rest @ ..] = object {
        let rest = rest.strip_prefix(&["мне"]).unwrap_or(rest);
        if let Some(pos) = rest.iter().position(|&w| w == "до")
            && !(0..pos).any(|i| parse_duration_slice(&rest[i..pos]).is_some()) {
            let tail = &rest[pos + 1..];
            let Some((h, m, used)) = timer_clock(tail) else {
                return Some(TimerCmd::Clarify("До какого времени поставить таймер?"));
            };
            let Some(secs) = timer_until(now, h, m) else {
                return Some(TimerCmd::Clarify("Уточните время окончания таймера."));
            };
            let label = rest[..pos].iter().chain(&tail[used..]).copied().collect::<Vec<_>>().join(" ");
            return Some(TimerCmd::SetTimer { secs, label });
        }
        let Some((start, (secs, used))) = (0..rest.len()).find_map(|i| {
            parse_duration_slice(&rest[i..]).map(|span| (i, span))
        }) else { return Some(TimerCmd::Clarify("На сколько поставить таймер?")); };
        let mut label = rest[start + used..].join(" ");
        if label.is_empty() {
            let prefix = &rest[..start];
            label = match prefix {
                [name @ .., "на" | "через"] => name.join(" "),
                _ => prefix.join(" "),
            };
        }
        return Some(TimerCmd::SetTimer { secs, label });
    }

    // Будильник: "разбуди ...", "поставь будильник на ..."
    if object.first() == Some(&"будильник") || words.iter().any(|w| matches!(*w, "разбуди" | "разбудить")) && asks_to_wake(&words) {
        let repeat_days = if clean.contains("по будням") || clean.contains("в будни") {
            vec![0, 1, 2, 3, 4]
        } else if clean.contains("по выходным") || clean.contains("в выходные") {
            vec![5, 6]
        } else if clean.contains("каждый день") || clean.contains("ежедневно") {
            vec![0, 1, 2, 3, 4, 5, 6]
        } else {
            vec![]
        };
        if let Some(pos) = words.iter().position(|w| matches!(*w, "через" | "спустя")) {
            let Some((secs, used)) = parse_duration_slice(&words[pos + 1..]) else {
                return Some(TimerCmd::Clarify("Через сколько разбудить?"));
            };
            if !(1..=86400).contains(&secs) { return Some(TimerCmd::Clarify("Укажите интервал от секунды до суток.")); }
            let target = now.timestamp().checked_add(jiff::Span::new().seconds(secs)).ok()?.to_zoned(now.time_zone().clone());
            let label = words[pos + 1 + used..].join(" ");
            return Some(TimerCmd::SetAlarm {
                hour: target.hour() as u8,
                minute: target.minute() as u8,
                relative_s: Some(secs),
                repeat_days,
                label,
            });
        }
        let Some((hour, minute, _)) = words.iter().enumerate()
            .filter(|(_, w)| matches!(**w, "на" | "в" | "к" | "будильник" | "завтра" | "сегодня" | "послезавтра"))
            .find_map(|(i, _)| parse_clock_slice(&words[i+1..])) else {
                return Some(TimerCmd::Clarify("На какое время поставить будильник?"));
            };
        let mut relative_s = None;
        if repeat_days.is_empty()
            && let Some(day) = words.iter().find(|w| matches!(**w, "сегодня" | "завтра" | "послезавтра"))
        {
            let days = match *day { "сегодня" => 0, "завтра" => 1, _ => 2 };
            let date = now.date().checked_add(jiff::Span::new().days(days)).ok()?;
            let when = json!({"time": format!("{hour:02}:{minute:02}"), "date": date.to_string()});
            match reminder_fire(now, &when) {
                Ok(ts) => relative_s = Some(ts - now.timestamp().as_second()),
                Err(msg) => return Some(TimerCmd::Clarify(msg)),
            }
        }
        return Some(TimerCmd::SetAlarm { hour, minute, relative_s, repeat_days, label: String::new() });
    }


    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_now() -> jiff::Zoned {
        "2026-11-28T10:00:00+03:00[Europe/Moscow]".parse().unwrap()
    }

    #[test]
    fn timer_until_clock_counts_down_on_display_and_survives_restart() {
        let now: jiff::Zoned = "2026-12-18T19:20:17+03:00[Europe/Minsk]".parse().unwrap();
        let t0 = now.timestamp().as_second();
        let path = std::env::temp_dir().join(format!("timer-until-{}.json", rand_hex(6)));
        let cmd = crate::fastcmd::command_for_phrase("Джарвис, таймер до 20:30.", "Джарвис");
        assert!(crate::fastcmd::clarification(&cmd).is_none());
        let t = Timers::open(&path);
        assert!(t.handle_voice(&cmd, &now).unwrap().contains("отсчёт пошёл"));
        let preview = t.preview().unwrap();
        assert_eq!(preview.kind, Kind::Timer);
        assert_eq!(preview.duration_s, 4183);
        assert_eq!(preview.fire_at, t0 + 4183);
        assert_eq!(item_clock_hm(preview.fire_at, now.time_zone()), Some((20, 30)));
        let t = Timers::open(&path);
        let (items, _) = t.display_items();
        assert_eq!(items.len(), 1);
        assert!(items[0].enabled);
        for (elapsed, digits) in [(0, (1, 9)), (583, (1, 0)), (584, (59, 59)),
            (585, (59, 58)), (4182, (0, 1)), (4183, (0, 0))] {
            assert_eq!(crate::timer_digits(items[0].remaining(t0 + elapsed) as f64), digits);
        }
        assert!(t.check_due(t0 + 4182, &now).is_none());
        assert_eq!(t.check_due(t0 + 4183, &now).unwrap().kind, Kind::Timer);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn timer_until_clock_understands_spoken_time_midnight_and_bad_values() {
        let now: jiff::Zoned = "2026-12-18T20:29:50+03:00[Europe/Minsk]".parse().unwrap();
        for command in ["таймер до 20:30", "засеки до 20 30", "поставь таймер до восьми тридцати вечера",
            "таймер до двадцати часов тридцати минут", "таймер до двадцать тридцать"] {
            assert_eq!(parse_voice_command(command, &now), Some(TimerCmd::SetTimer { secs: 10, label: String::new() }), "{command}");
        }
        for (cmd, secs, name) in [("таймер чай до 00:05", 12910, "чай"), ("таймер до 20:15 суп", 85510, "суп"),
            ("таймер до 20 03", 84790, ""), ("таймер на 20 минут", 1200, "")] {
            assert_eq!(parse_voice_command(cmd, &now), Some(TimerCmd::SetTimer { secs, label: name.into() }));
        }
        for cmd in ["таймер до", "таймер до 25:00", "таймер до 23:61", "таймер до 24 10"] {
            assert!(matches!(parse_voice_command(cmd, &now), Some(TimerCmd::Clarify(_))));
        }
        assert!(matches!(parse_voice_command("будильник на 20:30", &now), Some(TimerCmd::SetAlarm { .. })));
        assert!(matches!(parse_voice_command("отмени таймер до 20:30", &now), Some(TimerCmd::Cancel { .. })));
        let path = std::env::temp_dir().join(format!("timer-tool-{}.json", rand_hex(6)));
        let t = Timers::open(&path);
        let reply = t.handle_tool(&json!({"action":"set_timer", "time":"20:30"}), &now);
        assert!(reply.contains("10 секунд"), "{reply}");
        assert_eq!(t.list()[0].duration_s, 10);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn unanswered_alarm_rings_again_and_can_be_stopped_between_rings() {
        let p = std::env::temp_dir().join(format!("retry-{}.json", rand_hex(6)));
        let z = test_now();
        let mut now = z.timestamp().as_second();
        let t = Timers::open(&p);
        t.set_repeat_alarms(|| true);
        let alarm = t.add_alarm(now, String::new(), vec![], DismissMode::Both, 0, true);
        for _ in 0..ALARM_RETRIES {
            assert_eq!(t.check_due(now, &z).unwrap().id, alarm.id);
            t.expire_ringing(&mut t.st.lock().unwrap(), now, Duration::ZERO);
            assert_eq!(t.get(&alarm.id).unwrap().deadline(), now + ALARM_RETRY_AFTER_S);
            now += ALARM_RETRY_AFTER_S;
        }
        assert!(t.check_due(now, &z).is_some());
        t.expire_ringing(&mut t.st.lock().unwrap(), now, Duration::ZERO);
        assert!(!t.get(&alarm.id).unwrap().active(), "после трёх повторов сигнал кончается");

        let daily = t.add_alarm(now, String::new(), vec![0, 1, 2, 3, 4, 5, 6], DismissMode::Both, 0, true);
        assert!(t.check_due(now, &z).is_some());
        t.expire_ringing(&mut t.st.lock().unwrap(), now, Duration::ZERO);
        assert_eq!(t.handle_voice("выключи будильник", &z).unwrap(), "Повтор будильника отменён.");
        let left = t.get(&daily.id).unwrap();
        assert!(left.enabled && left.snooze_at.is_none(), "сам будильник остаётся");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn without_the_setting_alarm_rings_once_even_when_late() {
        let p = std::env::temp_dir().join(format!("once-{}.json", rand_hex(6)));
        let z = test_now();
        let now = z.timestamp().as_second();
        let t = Timers::open(&p);
        let alarm = t.add_alarm(now - 3 * 3600, String::new(), vec![], DismissMode::Both, 0, true);
        assert_eq!(t.check_due(now, &z).unwrap().id, alarm.id);
        t.expire_ringing(&mut t.st.lock().unwrap(), now, Duration::ZERO);
        assert!(!t.is_ringing() && !t.get(&alarm.id).unwrap().active());
        assert!(t.check_due(now + ALARM_RETRY_AFTER_S, &z).is_none());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn long_overdue_alarm_reports_instead_of_ringing() {
        let p = std::env::temp_dir().join(format!("missed-{}.json", rand_hex(6)));
        let z = test_now();
        let now = z.timestamp().as_second();
        let t = Timers::open(&p);
        t.set_repeat_alarms(|| true);
        let alarm = t.add_alarm(now - 3 * 3600, String::new(), vec![], DismissMode::Both, 0, true);
        assert!(t.check_due(now, &z).is_none());
        assert!(!t.get(&alarm.id).unwrap().active());
        let note = t.check_due(now + 60, &z).unwrap();
        assert_eq!((note.kind, note.label.as_str()), (Kind::Reminder, "пропущен будильник на 07:00"));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn spoken_timer_and_reminder_survive_restart_and_both_fire() {
        let p = std::env::temp_dir().join(format!("voice-{}.json", rand_hex(6)));
        let z = test_now();
        let now = z.timestamp().as_second();
        let t = Timers::open(&p);
        let text = crate::fastcmd::command_for_phrase("Jarvis, поставь таймер на 5 минут.", "Джарвис");
        assert!(t.matches_voice(&text, &z));
        assert_eq!(t.handle_voice(&text, &z).unwrap(), "Хорошо, 5 минут, отсчёт пошёл.");
        assert_eq!(t.preview().unwrap().remaining(now), 300);
        let reply = t.create_voice("заведи напоминание через пять минут выключить плиту", &z, DismissMode::Both);
        assert!(reply.unwrap().contains("выключить плиту"));
        let t = Timers::open(&p);
        assert_eq!(t.list().len(), 2);
        assert!(t.check_due(now + 299, &z).is_none());
        let timer = t.check_due(now + 300, &z).unwrap();
        assert_eq!(timer.kind, Kind::Timer);
        assert_eq!(timer.duration_s, 300);
        assert!(timer.label.is_empty());
        assert!(t.check_due(now + 300, &z).is_none());
        t.dismiss();
        let reminder = t.check_due(now + 301, &z).unwrap();
        assert_eq!(reminder.kind, Kind::Reminder);
        assert_eq!(reminder.label, "выключить плиту");
        assert!(!t.is_pending(&reminder.id));
        assert!(Timers::open(&p).check_due(now + 302, &z).is_none());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn recurring_reminder_accepts_subscription_defaults_and_spoken_request() {
        let now = test_now();
        let p = std::env::temp_dir().join(format!("repeat-defaults-{}.json", rand_hex(6)));
        let timers = Timers::open(&p);
        let args = json!({
            "action": "set_reminder", "label": "пора проверить звук",
            "repeat_seconds": 300, "repeat_until": "", "repeat_days": [],
            "date": "", "time": "", "in_minutes": 0, "minutes": 0, "hours": 0, "seconds": 0,
        });
        let expected = timers.handle_tool(&args, &now);
        assert!(expected.starts_with("Напомню "), "{expected}");
        let mut with_start = args.clone();
        with_start["in_minutes"] = json!(2);
        assert!(timers.handle_tool(&with_start, &now).starts_with("Напомню "));
        for prefix in ["сделай напоминание мне", "я говорю сделай напоминание мне"] {
            let text = format!("Джарвис, {prefix} каждые пять минут, пора проверить звук");
            assert_eq!(timers.handle_voice(&text, &now).unwrap(), expected);
        }
        let items = timers.list();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].fire_at, now.timestamp().as_second() + 120);
        for item in &items[1..] {
            assert_eq!(item.fire_at, now.timestamp().as_second() + 300);
            assert_eq!(item.reminder_interval, Some(ReminderInterval { seconds: 300, until_at: None }));
        }
        assert!(parse_voice_command("сделай напоминание мне", &now).unwrap().needs_details());
        assert!(parse_voice_command("сделай напоминание мне каждые пять минут", &now).unwrap().needs_details());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn recurring_reminders_from_voice_keep_their_calendar_schedule() {
        let now: jiff::Zoned = "2026-12-26T17:00:00+03:00[Europe/Moscow]".parse().unwrap();
        for (phrase, days, first, next) in [
            ("напомни каждый день в 9 проверить почту", vec![0, 1, 2, 3, 4, 5, 6], "2026-12-27", "2026-12-28"),
            ("напомни проверить почту каждую неделю в понедельник в 9", vec![0], "2026-12-28", "2027-01-04"),
            ("напомни в 9 по будням проверить почту", vec![0, 1, 2, 3, 4], "2026-12-28", "2026-12-29"),
        ] {
            let Some(TimerCmd::SetReminder { schedule, label }) = parse_voice_command(phrase, &now) else {
                panic!("Не удалось распознать: {phrase}");
            };
            assert_eq!(label, "проверить почту");
            assert_eq!(schedule.repeat_days, days);
            let mut item = Item::default();
            schedule.apply(&mut item);
            let at = jiff::Timestamp::from_second(item.fire_at).unwrap().to_zoned(now.time_zone().clone());
            assert_eq!(at.strftime("%Y-%m-%d %H:%M").to_string(), format!("{first} 09:00"));
            let at = jiff::Timestamp::from_second(next_reminder_repeat(&item, &at).unwrap())
                .unwrap().to_zoned(now.time_zone().clone());
            assert_eq!(at.strftime("%Y-%m-%d %H:%M").to_string(), format!("{next} 09:00"));
        }
        assert_eq!(parse_voice_command("напомни каждый день проверить почту", &now),
            Some(TimerCmd::Clarify("Во сколько напоминать?")));
    }

    #[test]
    fn spoken_reminder_label_excludes_request_to_remind() {
        let now = test_now();
        for (phrase, expected, repeat) in [
            ("Поставь напоминание через минуту, чтобы ты напомнил мне проверить звук", "проверить звук", false),
            ("Поставь напоминание, чтобы ты мне напомнила проверить звук каждую минуту", "проверить звук", true),
            ("Напомни через минуту, чтобы я проверил звук", "чтобы я проверил звук", false),
        ] {
            let Some(TimerCmd::SetReminder { schedule, label }) = parse_voice_command(phrase, &now) else {
                panic!("Не удалось распознать: {phrase}");
            };
            assert_eq!(label, expected);
            assert_eq!(schedule.fire_at, now.timestamp().as_second() + 60);
            assert_eq!(schedule.interval.map(|i| i.seconds), repeat.then_some(60));
        }
    }

    #[test]
    fn spoken_cutoff_clause_stays_out_of_the_reminder_text() {
        let now: jiff::Zoned = "2026-12-26T21:23:12+03:00[Europe/Moscow]".parse().unwrap();
        let end: jiff::Zoned = "2026-12-26T22:00:00+03:00[Europe/Moscow]".parse().unwrap();
        for (phrase, expected) in [
            ("поставь напоминание, что мне каждую минуту нужно проверить звук. Сделай ограничение до 22:00",
                "что мне нужно проверить звук"),
            ("напомни проверить звук каждую минуту, поставь ограничение до десяти вечера",
                "проверить звук"),
            ("напомни проверить ограничение громкости каждую минуту до 22:00",
                "проверить ограничение громкости"),
        ] {
            let Some(TimerCmd::SetReminder { schedule, label }) = parse_voice_command(phrase, &now) else {
                panic!("Не удалось распознать: {phrase}");
            };
            assert_eq!(label, expected);
            assert_eq!(schedule.fire_at, now.timestamp().as_second() + 60);
            assert_eq!(schedule.interval, Some(ReminderInterval {
                seconds: 60, until_at: Some(end.timestamp().as_second()),
            }));
        }
        assert_eq!(
            parse_voice_command("напомни проверить звук каждую минуту, сделай ограничение до", &now),
            Some(TimerCmd::Clarify("До какого времени напоминать?")),
        );
    }

    #[test]
    fn recurring_reminder_interval_persists_and_stops_at_cutoff() {
        let now: jiff::Zoned = "2026-12-26T17:00:00+03:00[Europe/Moscow]".parse().unwrap();
        let p = std::env::temp_dir().join(format!("jarvis-repeat-{}.json", rand_hex(6)));
        let timers = Timers::open(&p);
        let reply = timers.create_voice("напомни проверить чай раз в час, до 20 часов", &now, DismissMode::Both).unwrap();
        assert!(reply.contains("18:00") && reply.contains("до 20:00"), "{reply}");
        let tool = json!({"repeat_seconds": 3600, "repeat_until": "20:00"});
        let schedule = reminder_schedule(&now, &tool).unwrap();
        let first = timers.list().pop().unwrap();
        assert_eq!(first.label, "проверить чай");
        assert_eq!(first.fire_at, schedule.fire_at);
        assert_eq!(first.reminder_interval, schedule.interval);
        drop(timers);

        let now_at = |hours| &now + jiff::Span::new().hours(hours);
        let timers = Timers::open(&p);
        // After downtime, deliver once and advance to the next future slot.
        let at = now_at(2);
        assert_eq!(timers.check_due(at.timestamp().as_second(), &at).unwrap().id, first.id);
        timers.dismiss();
        assert!(timers.check_due(at.timestamp().as_second(), &at).is_none());
        let at = now_at(3);
        assert_eq!(timers.check_due(at.timestamp().as_second(), &at).unwrap().id, first.id);
        assert!(!timers.is_pending(&first.id));
        assert!(reminder_schedule(&at, &tool).is_err());

        let reply = timers.create_voice("напомни дойти до магазина раз в час до 20:00", &now, DismissMode::Both).unwrap();
        assert!(reply.contains("до 20:00") && reply.ends_with("дойти до магазина."), "{reply}");
        timers.dismiss();
        let at = now_at(4);
        assert!(timers.check_due(at.timestamp().as_second(), &at).is_none());
        assert!(timers.list().iter().all(|i| !i.active()));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn recurring_reminders_validate_rules_and_skip_nonexistent_local_times() {
        let now: jiff::Zoned = "2026-03-28T15:00:00+01:00[Europe/Berlin]".parse().unwrap();
        for args in [
            json!({"repeat_seconds": 0}),
            json!({"repeat_seconds": 3600, "repeat_days": [0]}),
            json!({"time": "09:00", "repeat_days": [256]}),
            json!({"time": "09:00", "repeat_until": "20:00"}),
        ] {
            assert!(reminder_schedule(&now, &args).is_err(), "{args}");
        }
        let schedule = reminder_schedule(&now, &json!({"time": "02:30", "repeat_days": [6]})).unwrap();
        let at = jiff::Timestamp::from_second(schedule.fire_at).unwrap().to_zoned(now.time_zone().clone());
        assert_eq!(at.strftime("%Y-%m-%d %H:%M").to_string(), "2026-04-05 02:30");
    }

    #[test]
    fn spoken_durations_dates_and_partial_commands() {
        let z = test_now();
        let now = z.timestamp().as_second();
        assert_eq!(parse_voice_command("начни отсчёт", &z), None);
        assert_eq!(parse_voice_command("засеки время", &z), None);
        for phrase in ["начни отсчёт на пять минут", "таймер 5 минут", "засеки пять минут", "добавь таймер на 5 мин",
            "можешь поставить мне таймер на 5мин", "Jarvis, поставь, пожалуйста, таймер минут на пять"] {
            let cmd = parse_voice_command(phrase, &z);
            assert_eq!(cmd, Some(TimerCmd::SetTimer { secs: 300, label: String::new() }), "{phrase}");
        }
        assert_eq!(parse_voice_command("таймер чай на 1 минуту и 12 секунд", &z),
            Some(TimerCmd::SetTimer { secs: 72, label: "чай".into() }));
        assert_eq!(parse_voice_command("поставь напоминание на 5 минут достать пирог", &z),
            Some(TimerCmd::SetReminder { schedule: ReminderSchedule::once(now + 300), label: "достать пирог".into() }));
        assert_eq!(parse_voice_command("поставь мне напоминание на завтра в 12:30 забрать заказ", &z),
            Some(TimerCmd::SetReminder { schedule: ReminderSchedule::once(now + 26 * 3600 + 1800), label: "забрать заказ".into() }));
        assert_eq!(parse_voice_command("разбуди завтра в 12", &z),
            Some(TimerCmd::SetAlarm { hour: 12, minute: 0, relative_s: Some(26 * 3600),
                repeat_days: vec![], label: String::new() }));
        for phrase in ["не ставь таймер на 5 минут", "расскажи про таймер на 5 минут", "напомни как готовить рис"] {
            assert!(parse_voice_command(phrase, &z).is_none(), "{phrase}");
        }
        let p = std::env::temp_dir().join(format!("partial-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        for phrase in ["поставь напоминание", "напомни через минуту", "напомни сегодня в 9 проверить свет",
            "таймер на", "таймер на 0 минут", "таймер на 25 часов", "поставь будильник"] {
            assert!(t.matches_voice(phrase, &z), "{phrase}");
            assert!(t.create_voice(phrase, &z, DismissMode::Both).is_err(), "{phrase}");
        }
        assert!(t.list().is_empty());
        assert!(!p.exists());
    }

    #[test]
    fn only_a_ringing_timer_pulses_until_dismissed() {
        let p = std::env::temp_dir().join(format!("panel-{}.json", rand_hex(6)));
        let z = test_now();
        let now = z.timestamp().as_second();
        let t = Timers::open(&p);
        for (offset, kind) in [(1, Kind::Timer), (2, Kind::Alarm), (3, Kind::Reminder)] {
            t.add(kind, now + offset, offset, "Тест".into(), vec![]);
        }
        assert!(t.display_items().1.is_none());
        for (offset, kind) in [(1, Kind::Timer), (2, Kind::Alarm), (3, Kind::Reminder)] {
            assert_eq!(t.check_due(now + offset, &z).unwrap().kind, kind);
            let (items, elapsed) = t.display_items();
            assert_eq!(elapsed.is_some(), kind == Kind::Timer);
            assert!(items.iter().all(|i| i.kind != Kind::Timer));
            assert!(t.dismiss());
            assert!(t.display_items().1.is_none());
        }
        let _ = std::fs::remove_file(p);
    }

    /// #484: remaining с kind=reminder отвечал «Подходящих таймеров нет.», и модель ставила дубль.
    #[test]
    fn schedule_remaining_reports_the_nearest_reminder() {
        let p = std::env::temp_dir().join(format!("remaining-{}.json", rand_hex(6)));
        let z = test_now();
        let t = Timers::open(&p);
        let ask = |args: Value| t.handle_tool(&args, &z);
        assert_eq!(ask(json!({"action":"remaining", "kind":"reminder"})), "Напоминаний нет.");

        ask(json!({"action":"set_timer", "minutes":1}));
        assert_eq!(ask(json!({"action":"remaining", "kind":"reminder"})), "Напоминаний нет.");

        ask(json!({"action":"set_reminder", "seconds":900, "label":"Позвонить маме"}));
        ask(json!({"action":"set_reminder", "seconds":330, "label":"Проверить рис"}));
        let nearest = "До напоминания «Проверить рис» осталось 5 минут 30 секунд.";
        assert_eq!(ask(json!({"action":"remaining", "kind":"reminder"})), nearest);

        // Модель может назвать напоминание не слово в слово или прислать id.
        let mum = "До напоминания «Позвонить маме» осталось 15 минут.";
        assert_eq!(ask(json!({"action":"remaining", "kind":"reminder", "label":"маме"})), mum);
        let id = t.list().into_iter().find(|i| i.label == "Позвонить маме").unwrap().id;
        assert_eq!(ask(json!({"action":"remaining", "kind":"reminder", "id":id})), mum);

        // Чужое название не выдаём за найденное, но и не прячем то, что стоит.
        assert_eq!(ask(json!({"action":"remaining", "kind":"reminder", "label":"полить цветы"})),
            format!("Такого напоминания нет. Ближайшее: {nearest}"));

        // Вопрос про таймер по-прежнему отвечает про таймер.
        assert_eq!(ask(json!({"action":"remaining", "kind":"timer"})), "Таймер — осталось 1 минута.");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn schedule_cancel_reminder_never_removes_or_dismisses_timer() {
        let p = std::env::temp_dir().join(format!("cancel-{}.json", rand_hex(6)));
        let z = test_now();
        let now = z.timestamp().as_second();
        let t = Timers::open(&p);
        t.handle_tool(&json!({"action":"set_timer", "minutes":5}), &z);
        let timer = t.list()[0].clone();
        t.handle_tool(&json!({"action":"set_reminder", "seconds":330, "label":"Проверить рис"}), &z);
        assert_eq!(t.list().len(), 2);
        t.handle_tool(&json!({"action":"cancel", "kind":"reminder", "id":timer.id}), &z);
        assert_eq!(t.list().len(), 2);
        t.handle_tool(&json!({"action":"cancel", "kind":"reminder"}), &z);
        t.handle_tool(&json!({"action":"cancel"}), &z);
        assert_eq!(Timers::open(&p).list(), vec![timer.clone()]);
        assert_eq!(t.check_due(now + 300, &z), Some(timer.clone()));
        t.handle_tool(&json!({"action":"dismiss", "kind":"reminder"}), &z);
        assert_eq!(t.ringing_item(), Some(timer));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn failed_write_never_acknowledges_or_starts_a_signal() {
        let p = std::env::temp_dir().join(format!("storage-{}.json", rand_hex(6)));
        let blocked = p.with_extension("json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        let t = Timers::open(&p);
        let z = test_now();
        t.set_on_reminder(Box::new(|_| panic!("не должна запускаться озвучка")));
        assert!(t.handle_voice("поставь таймер на 5 минут", &z).unwrap().contains("Не удалось сохранить"));
        assert!(t.create_voice("напомни через минуту проверить чай", &z, DismissMode::Both).is_err());
        assert!(t.handle_tool(&json!({"action":"set_alarm","time":"07:00"}), &z).contains("Не удалось сохранить"));
        assert!(t.list().is_empty());
        assert!(t.preview().is_none());
        std::fs::remove_dir(&blocked).unwrap();
        let timer = t.add(Kind::Timer, z.timestamp().as_second() + 60, 60, "".into(), vec![]);
        std::fs::create_dir(&blocked).unwrap();
        assert!(t.remove(&timer.id).is_err());
        assert!(t.timer_action(&timer.id, "pause", z.timestamp().as_second()).is_err());
        assert_eq!(t.get(&timer.id), Some(timer));
        assert_eq!(t.list(), Timers::open(&p).list());
        std::fs::remove_dir(blocked).unwrap();
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn checking_an_alarm_never_removes_it_and_cancel_uses_explicit_time() {
        let p = std::env::temp_dir().join(format!("check-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let z = test_now();
        let now = z.timestamp().as_second();
        let a = t.add(Kind::Alarm, now+3600, 0, "".into(), vec![]);
        t.add(Kind::Alarm, now+7200, 0, "".into(), vec![]);
        assert!(t.handle_voice("проверь будильники", &z).unwrap().contains("11:00"));
        t.show_clock();
        assert!(t.preview().is_none() && t.clock_requested());
        assert!(t.handle_voice("выключи будильник", &z).unwrap().contains("Уточните"));
        assert_eq!(t.list().len(), 2);
        t.handle_voice("выключи будильник на 12:00", &z);
        assert_eq!(t.list().len(), 1);
        assert!(t.get(&a.id).is_some());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn model_dismiss_for_pending_alarm_never_cancels_other_items() {
        let p = std::env::temp_dir().join(format!("alarm-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let z = test_now();
        let now = z.timestamp().as_second();
        let timer = t.add(Kind::Timer, now+60, 60, "".into(), vec![]);
        t.add(Kind::Alarm, now+600, 0, "".into(), vec![]);
        assert_eq!(t.handle_tool(&json!({"action":"dismiss","kind":"alarm"}), &z), "Отменено.");
        assert_eq!(t.list().len(), 1);
        assert!(t.get(&timer.id).is_some());
        t.handle_tool(&json!({"action":"resume","kind":"timer","minutes":2}), &z);
        assert_eq!(t.get(&timer.id).unwrap().remaining(now), 180);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn shift_keeps_identity_pause_and_ringing_timer() {
        let p = std::env::temp_dir().join(format!("shift-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let z = test_now();
        let now = z.timestamp().as_second();
        let i = t.add(Kind::Timer, now+60, 60, "чай".into(), vec![]);
        assert!(t.handle_voice("перенеси таймер на две минуты", &z).unwrap().contains("3 минуты"));
        assert_eq!(t.preview().unwrap().id, i.id);
        t.timer_action(&i.id, "pause", now).unwrap();
        t.handle_voice("продли таймер чай на минуту", &z).unwrap();
        assert_eq!(Timers::open(&p).get(&i.id).unwrap().paused_s, Some(240));
        let j = t.add(Kind::Timer, now, 60, "кофе".into(), vec![]);
        assert!(t.handle_voice("перенеси таймер на 2 минуты", &z).unwrap().contains("Какой"));
        t.check_due(now, &z).unwrap();
        t.handle_tool(&json!({"action":"extend","minutes":2}), &z);
        assert!(!t.is_ringing());
        assert_eq!(t.get(&j.id).unwrap().fire_at, now+120);
        assert_eq!(t.list().len(), 2);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn ringing_commands_require_a_complete_phrase() {
        assert_eq!(ringing_delay("отложи"),Some(600));
        assert_eq!(ringing_delay("Ещё пять минут"),Some(300));
        assert_eq!(ringing_delay("продли таймер на 2 минуты"),Some(120));
        assert_eq!(ringing_delay("ещё пять минут музыки"),None);
        assert_eq!(ringing_delay("перенеси встречу на десять минут"),None);
    }

    #[test]
    fn missed_messages_are_kept_and_told_once() {
        let p = std::env::temp_dir().join(format!("missed-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let z = test_now();
        let now = z.timestamp().as_second();
        assert_eq!(t.missed_reply("который час", &z), None);
        assert_eq!(t.missed_reply("Что я пропустил?", &z).unwrap(), "Вы ничего не пропустили.");
        t.add_missed(true, "Позвонить маме", now - 3600);
        t.add_missed(false, "Стирка закончилась.", now - 60);
        t.add_missed(false, "Стирка закончилась.", now);
        t.add_missed(false, "  ", now);
        t.add_missed(false, "старое", now - MISSED_FOR_S - 1);
        // переживает перезапуск
        let t = Timers::open(&p);
        let reply = t.missed_reply("Джарвис, что я пропустила пока спала?", &z).unwrap();
        assert_eq!(reply.matches("Стирка закончилась.").count(), 1, "{reply}");
        assert!(reply.contains("напоминание: Позвонить маме."), "{reply}");
        assert!(!reply.contains("старое"), "{reply}");
        assert!(reply.find("Позвонить").unwrap() < reply.find("Стирка").unwrap(), "{reply}");
        assert_eq!(t.missed_reply("что я пропустил", &z).unwrap(), "Вы ничего не пропустили.");
        assert_eq!(Timers::open(&p).missed_reply("что я пропустил", &z).unwrap(), "Вы ничего не пропустили.");
        for i in 0..MISSED_LIMIT + 5 {
            t.add_missed(false, &format!("номер {i}"), now);
        }
        let reply = t.missed_reply("пропущенные объявления", &z).unwrap();
        assert_eq!(reply.matches("объявление:").count(), MISSED_LIMIT);
        assert!(!reply.contains("номер 0."), "{reply}");
        let _ = std::fs::remove_file(p.with_file_name(missed_file(&p)));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn plugin_notes_wait_for_what_is_new() {
        let p = std::env::temp_dir().join(format!("notes-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let z = test_now();
        let now = z.timestamp().as_second();
        // Пусто: «что нового» уходит ассистенту, «что я пропустил» отвечает сама колонка.
        assert!(!t.answers("Джарвис, что нового?", now));
        assert_eq!(t.missed_reply("что нового", &z), None);
        assert_eq!(t.missed_reply("какие новости", &z), None);
        assert_eq!(t.missed_reply("что я пропустил", &z).unwrap(), "Вы ничего не пропустили.");
        assert_eq!(t.add_note("books", "Аудиокниги", "  ", None, None, now), Err("empty"));
        assert_eq!(t.add_note("books", "Аудиокниги", &"я".repeat(301), None, None, now), Err("too_long"));
        assert_eq!(t.add_note("books", "Аудиокниги", "x", Some(""), None, now), Err("invalid_id"));
        let week_ago = now - 6 * 86400;
        assert_eq!(t.add_note("books", "Аудиокниги", "Вышла новая глава.", Some("ch"), None, week_ago), Ok(true));
        assert_eq!(t.add_note("books", "Аудиокниги", "Вышла новая глава.", Some("ch"), None, week_ago), Ok(false));
        assert_eq!(t.add_note("books", "Аудиокниги", "Вышла глава 7.", Some("ch"), None, week_ago), Ok(true), "тот же ключ заменяет");
        assert_eq!(t.add_note("short", "", "Короткая", None, Some(60), now - 2 * 3600), Ok(true), "срок не меньше часа");
        assert_eq!(t.add_note("gone", "Ушёл", "Удалят", None, None, now), Ok(true));
        assert!(t.drop_source("gone") && !t.drop_source("gone"));
        // Своя запись ядра не стирает недельную запись плагина.
        t.add_missed(true, "Позвонить маме", now);
        assert!(t.answers("что новенького", now));
        // переживает перезапуск; старый файл без новых полей тоже читается
        let t = Timers::open(&p);
        let reply = t.missed_reply("Джарвис, что нового?", &z).unwrap();
        assert!(reply.starts_with("Вот что нового."), "{reply}");
        assert!(reply.contains("в 10:00 плагин «Аудиокниги»: Вышла глава 7."), "{reply}");
        assert!(reply.contains("22 ноября"), "{reply}");
        assert!(!reply.contains("новая глава") && !reply.contains("Короткая"), "{reply}");
        assert!(reply.contains("напоминание: Позвонить маме."), "{reply}");
        assert_eq!(t.missed_reply("что нового", &z), None, "рассказано один раз");
        let old: Vec<Missed> = serde_json::from_str(r#"[{"at":1,"reminder":true,"text":"старое"}]"#).unwrap();
        assert_eq!(old[0], Missed { at: 1, reminder: true, text: "старое".into(), ..Default::default() });
        // Ключ отменяет, у плагина не больше пяти записей, а звать часто нельзя.
        assert_eq!(t.add_note("books", "Аудиокниги", "Отменят", Some("x"), None, now), Ok(true));
        assert!(t.cancel_note("books", "x") && !t.cancel_note("books", "x") && !t.cancel_note("other", "ch"));
        for i in 0..7 {
            t.add_note("books", "Аудиокниги", &format!("глава {i}"), None, None, now).unwrap();
        }
        for i in 0..12 {
            t.add_note("books", "Аудиокниги", &format!("лишнее {i}"), None, None, now).unwrap();
        }
        assert_eq!(t.add_note("books", "Аудиокниги", "ещё", None, None, now), Err("rate_limited"));
        assert_eq!(t.add_note("books", "Аудиокниги", "ещё", None, None, now + 3600), Ok(true));
        let reply = t.missed_reply("что я пропустил", &z).unwrap();
        assert_eq!(reply.matches("плагин «Аудиокниги»").count(), NOTES_PER_PLUGIN, "{reply}");
        // Длинный список читаем частями, а прежняя версия уведомлений плагинов не увидит.
        for i in 0..4 {
            t.add_note("a", "А", &format!("{i}{}", "я".repeat(290)), None, None, now).unwrap();
            t.add_note("b", "Б", &format!("коротко {i}"), None, None, now).unwrap();
        }
        assert!(!p.with_file_name(missed_file(&p)).exists()
            || std::fs::read_to_string(p.with_file_name(missed_file(&p))).unwrap() == "[]");
        let mut parts = 0;
        while let Some(reply) = t.missed_reply("что нового", &z) {
            parts += 1;
            assert_eq!(reply.contains("спросите ещё раз"), t.answers("что нового", now), "{reply}");
            assert!(parts < 9);
        }
        assert!(parts > 1);
        let _ = std::fs::remove_file(p.with_file_name(missed_file(&p)));
        let _ = std::fs::remove_file(p.with_file_name(notes_file(&p)));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn bluetooth_confusion_only_dismisses_a_ringing_alarm() {
        let p = std::env::temp_dir().join(format!("dismiss-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let z = test_now();
        let now = z.timestamp().as_second();
        t.add(Kind::Alarm, now, 0, "".into(), vec![]);
        assert!(t.handle_voice("выключи блютуз", &z).is_none());
        t.check_due(now, &z).unwrap();
        assert!(t.handle_voice("выключи блютуз", &z).is_some());
        assert!(!t.is_ringing());
        t.handle_voice("поставь будильник на 7:30", &z).unwrap();
        assert_eq!(t.preview().unwrap().kind, Kind::Alarm);
        assert_eq!(t.handle_tool(&json!({"action":"set_reminder","in_minutes":7}), &z), "О чём напомнить?");
        assert_eq!(t.preview().unwrap().kind, Kind::Alarm);
        assert!(t.handle_tool(&json!({"action":"set_reminder","in_minutes":7,"label":"Чай"}), &z).contains("10:07"));
        assert_eq!(t.preview().unwrap().kind, Kind::Reminder);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn reminder_is_spoken_in_the_chosen_language() {
        assert_eq!(reminder_speech("Выключить плиту.", "ru"), "Напоминаю: выключить плиту.");
        assert_eq!(reminder_speech("Check the fridge", "en"), "Reminder: check the fridge.");
        assert_eq!(reminder_speech("Вимкнути плиту", "uk"), "Нагадую: вимкнути плиту.");
        assert_eq!(reminder_speech("Дәрі ішу", "kk"), "Еске саламын: дәрі ішу.");
        assert_eq!(reminder_speech("", "kk"), "Еске саламын: уақыты болды, еске салуды сұраған едіңіз.");
        assert_eq!(reminder_speech(" ", "en"), "Reminder: it's time, you asked me to remind you.");
        // Язык не выбран: по самому напоминанию.
        assert_eq!(reminder_speech("Check the fridge", ""), "Reminder: check the fridge.");
        assert_eq!(reminder_speech("Полити квіти", ""), "Нагадую: полити квіти.");
        assert_eq!(reminder_speech("Гүлге су құю", ""), "Еске саламын: гүлге су құю.");
        assert_eq!(reminder_speech("Дәрі ішу", ""), "Еске саламын: дәрі ішу.");
        assert_eq!(reminder_speech("Позвонить в IKEA", ""), "Напоминаю: позвонить в IKEA.");
        assert_eq!(reminder_speech("", ""), "Напоминаю: пора, вы просили напомнить.");
        assert_eq!(reminder_speech("TV repair", "en"), "Reminder: TV repair.");
        assert_eq!(reminder_speech("I need milk", "en"), "Reminder: I need milk.");
    }

    #[test]
    fn reminder_uses_speaker_date_and_keeps_text_before_or_after_time() {
        let z = test_now();
        let fire_at = z.timestamp().as_second() + 26 * 3600;
        for phrase in ["напомни мне завтра в 12:00 забрать заказ", "напомни забрать заказ завтра в двенадцать"] {
            assert_eq!(parse_voice_command(phrase, &z), Some(TimerCmd::SetReminder {schedule: ReminderSchedule::once(fire_at), label:"забрать заказ".into()}));
        }
        assert_eq!(reminder_fire(&z, &json!({"date":"2026-11-29","time":"12:00"})), Ok(fire_at));
        assert!(reminder_fire(&z, &json!({"date":"2026-11-28","time":"08:00"})).is_err());
        assert!(reminder_fire(&z, &json!({"date":"2026-11-31","time":"12:00"})).is_err());
        assert!(reminder_fire(&z, &json!({"in_minutes":i64::MAX})).is_err());
    }

    /// ChatGPT по подписке заполняет все поля: чего нет, то пустая строка и нули (#350).
    #[test]
    fn empty_time_and_date_mean_not_given() {
        let z = test_now();
        let now = z.timestamp().as_second();
        let full = |seconds: i64, minutes: i64, time: &str, date: &str| json!({"seconds":seconds,"minutes":minutes,"hours":0,"time":time,"date":date,"id":"","all":false});
        assert_eq!(reminder_fire(&z, &full(60, 0, "", "")), Ok(now + 60));
        assert_eq!(reminder_fire(&z, &full(0, 1, "", "")), Ok(now + 60));
        assert_eq!(reminder_fire(&z, &full(0, 1, " ", " ")), Ok(now + 60));
        // Время назвали, а дату оставили пустой: ближайшее такое время.
        assert_eq!(reminder_fire(&z, &full(0, 0, "12:00", "")), reminder_fire(&z, &json!({"time":"12:00"})));
        // Не назвали ничего: по-прежнему просим время.
        assert!(reminder_fire(&z, &full(0, 0, "", "")).is_err());
        assert!(reminder_fire(&z, &full(0, 0, "", "2026-11-29")).is_err());
    }

    #[test]
    fn parses_timers_alarms_reminders_and_cancels() {
        let now = test_now();
        assert_eq!(
            parse_voice_command("Джарвис, поставь таймер на 5 минут", &now),
            Some(TimerCmd::SetTimer { secs: 300, label: String::new() })
        );
        assert_eq!(
            parse_voice_command("засеки 1 минуту 30 секунд яйца", &now),
            Some(TimerCmd::SetTimer { secs: 90, label: "яйца".into() })
        );
        assert_eq!(
            parse_voice_command("поставь будильник на 7:30 по будням", &now),
            Some(TimerCmd::SetAlarm { hour: 7, minute: 30, relative_s: None, repeat_days: vec![0, 1, 2, 3, 4], label: String::new() })
        );
        assert_eq!(
            parse_voice_command("разбуди меня в восемь вечера", &now),
            Some(TimerCmd::SetAlarm { hour: 20, minute: 0, relative_s: None, repeat_days: vec![], label: String::new() })
        );
        assert_eq!(
            parse_voice_command("напомни через 15 минут проверить духовку", &now),
            Some(TimerCmd::SetReminder {
                schedule: ReminderSchedule::once(now.timestamp().as_second() + 900),
                label: "проверить духовку".into()
            })
        );
        assert_eq!(
            parse_voice_command("отмени все будильники", &now),
            Some(TimerCmd::Cancel { kind: Some(Kind::Alarm), all: true })
        );
    }

    #[test]
    fn timer_with_a_question_goes_to_the_model() {
        let z = test_now();
        for phrase in [
            "поставь таймер на 9 минут и скажи сколько будет 12 умножить на 12",
            "засеки пять минут и скажи какая погода",
            "поставь таймер на 10 минут сколько будет два плюс два",
        ] {
            assert_eq!(parse_voice_command(phrase, &z), None, "{phrase}");
        }
        // Обычные команды и вопросы об остатке остаются местными.
        assert!(matches!(parse_voice_command("поставь таймер на 9 минут", &z), Some(TimerCmd::SetTimer { secs: 540, .. })));
        assert!(matches!(parse_voice_command("поставь таймер на 9 минут яйца и чай", &z), Some(TimerCmd::SetTimer { secs: 540, .. })));
        assert!(matches!(parse_voice_command("сколько осталось на таймере", &z), Some(TimerCmd::Control("remaining", _))));
        assert!(matches!(parse_voice_command("скажи сколько осталось на таймере на 5 минут", &z), Some(TimerCmd::Control("remaining", _))));
    }

    #[test]
    fn configured_timer_duration_is_not_remaining() {
        let path = std::env::temp_dir().join(format!("timers-duration-{}.json", rand_hex(6)));
        let t = Timers::open(&path);
        let now = test_now();
        let u = now.timestamp().as_second();
        let tea = t.add(Kind::Timer, u+120, 300, "чай".into(), vec![]);
        let rice = t.add(Kind::Timer, u+60, 600, "рис".into(), vec![]);
        t.timer_action(&rice.id, "pause", u).unwrap();
        let before = t.list();
        for phrase in ["на сколько поставлены таймеры", "Джарвис, скажи на сколько были поставлены таймеры",
            "какая исходная длительность таймеров", "сколько минут поставил таймер чай"] {
            assert!(matches!(parse_voice_command(phrase, &now), Some(TimerCmd::Control("duration", _))), "{phrase}");
        }
        for phrase in ["сколько осталось на таймере", "на сколько еще осталось таймеру", "сколько таймеров"] {
            assert!(!asks_timer_duration(phrase), "{phrase}");
        }
        assert!(!asks_timer_duration("поставь таймер на пять минут"));
        assert!(!asks_timer_duration("на сколько ставить таймер для яиц"));
        assert!(!asks_timer_duration("на сколько продлить таймер"));
        assert!(!asks_timer_duration("отмени таймер на сколько он поставлен"));
        let all = t.handle_voice("на сколько поставлены таймеры", &now).unwrap();
        assert!(all.contains("5 минут") && all.contains("10 минут") && all.contains("На паузе"), "{all}");
        assert!(!all.contains("осталось"));
        let named = t.handle_voice("на сколько поставлен таймер чай", &now).unwrap();
        assert!(named.contains("5 минут") && !named.contains("10 минут"), "{named}");
        assert!(t.handle_voice("сколько осталось на таймере чай", &now).unwrap().contains("2 минуты"));
        let by_id = t.handle_tool(&json!({"action":"duration", "kind":"timer", "id":tea.id}), &now);
        assert!(by_id.contains("5 минут") && !by_id.contains("10 минут"));
        let values: Value = serde_json::from_str(&t.handle_tool(&json!({"action":"list", "kind":"timer"}), &now)).unwrap();
        let first = values.as_array().unwrap().iter().find(|v| v["label"] == "чай").unwrap();
        assert_eq!(first["duration_s"], 300);
        assert_eq!(first["remaining_s"], 120);
        assert_eq!(t.list(), before);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn paused_timer_and_snooze_survive_restart() {
        let p = std::env::temp_dir().join(format!("timers-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let z = test_now();
        let u = z.timestamp().as_second();
        let id = t.add(Kind::Timer,u+70,70,"чай".into(),vec![]).id;
        t.add(Kind::Timer,u+70,70,"рис".into(),vec![]);
        assert!(t.handle_voice("поставь таймер чай на паузу",&z).unwrap().contains("паузе"));
        assert!(t.handle_voice("сколько осталось на таймере чай",&z).unwrap().contains("1 минута 10 секунд"));
        t.add(Kind::Alarm,u,0,String::new(),vec![1,3]);
        t.check_due(u,&z).unwrap();
        t.handle_voice("ещё десять минут",&z).unwrap();
        let t = Timers::open(&p);
        assert!(t.handle_voice("сколько мне осталось спать",&z).unwrap().contains("10 минут"));
        assert_eq!(t.get(&id).unwrap().paused_s,Some(70));
        t.handle_voice("продолжи таймер чай",&z).unwrap();
        t.check_due(u+70,&z).unwrap();
        assert!(t.check_due(u+70,&z).is_none());
        t.dismiss();
        t.check_due(u+70,&z).unwrap();
        t.dismiss();
        assert_eq!(t.check_due(u+600,&z).unwrap().kind,Kind::Alarm);
        assert!(t.list()[0].enabled);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn stores_fires_and_dismisses_timers() {
        let p = std::env::temp_dir().join(format!("jarvis-timers-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let now = test_now();
        let now_u = now.timestamp().as_second();
        let msg = t.handle_voice("поставь таймер на 10 секунд чай", &now).unwrap();
        assert!(msg.contains("10 сек"));
        assert!(t.check_due(now_u + 5, &now).is_none());
        let fired = t.check_due(now_u + 11, &now).unwrap();
        assert_eq!(fired.label, "чай");
        assert!(t.is_ringing());
        assert!(t.dismiss());
        assert!(!t.is_ringing());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn spoken_timer_replies_use_russian_pluralization() {
        let p = std::env::temp_dir().join(format!("jarvis-timers-spoken-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let now = test_now();
        assert_eq!(
            t.handle_voice("поставь таймер на 30 минут", &now).unwrap(),
            "Хорошо, 30 минут, отсчёт пошёл."
        );
        assert_eq!(
            t.handle_voice("поставь таймер на 1 минуту", &now).unwrap(),
            "Хорошо, 1 минута, отсчёт пошёл."
        );
        assert_eq!(
            t.handle_voice("поставь таймер на 2 минуты", &now).unwrap(),
            "Хорошо, 2 минуты, отсчёт пошёл."
        );
        assert_eq!(
            t.handle_voice("поставь таймер на 10 секунд чай", &now).unwrap(),
            "Хорошо, 10 секунд на «чай», отсчёт пошёл."
        );
        assert_eq!(format_duration_spoken_ru(3660), "1 час 1 минута");
        assert_eq!(format_duration_spoken_ru(7500), "2 часа 5 минут");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn alarm_button_only_blocks_voice_and_tool_dismiss_for_alarm_only() {
        let p = std::env::temp_dir().join(format!("jarvis-timers-btn-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let now = test_now();
        let now_u = now.timestamp().as_second();

        t.add_alarm(now_u - 1, "Подъём".into(), vec![], DismissMode::Button, DEFAULT_ALARM_FADE_IN_S, true);
        assert!(t.check_due(now_u, &now).is_some());
        assert!(t.ringing_is_alarm());
        assert_eq!(t.ringing_dismiss_mode(), Some(DismissMode::Button));

        assert_eq!(
            t.handle_voice_with("выключи сигнал", &now, DismissMode::Button).as_deref(),
            Some(ALARM_BUTTON_ONLY_REPLY)
        );
        assert!(t.is_ringing());
        assert_eq!(
            t.handle_voice_with("выключи будильник", &now, DismissMode::Button).as_deref(),
            Some(ALARM_BUTTON_ONLY_REPLY)
        );
        assert!(t.is_ringing());
        assert_eq!(
            t.handle_tool_with(&json!({"action": "dismiss"}), &now, DismissMode::Button),
            ALARM_BUTTON_ONLY_REPLY
        );
        assert!(t.is_ringing());
        assert!(t.dismiss());
        assert!(!t.is_ringing());

        // Режим «Только голос»: голос выключает, а кнопка запрещена политикой
        t.add_alarm(now_u - 1, "Голосовой".into(), vec![], DismissMode::Voice, 15, true);
        assert!(t.check_due(now_u, &now).is_some());
        assert_eq!(t.ringing_dismiss_mode(), Some(DismissMode::Voice));
        assert!(DismissMode::Voice.allows_voice());
        assert!(!DismissMode::Voice.allows_button());
        assert_eq!(
            t.handle_voice_with("отключи будильник", &now, DismissMode::Both).as_deref(),
            Some("Сигнал выключен.")
        );
        assert!(!t.is_ringing());

        // Обновление будильника сохраняется на диск
        let added = t.add_alarm(now_u + 3600, "Утро".into(), vec![0, 1], DismissMode::Both, 30, true);
        let updated = t
            .update(&added.id, |it| {
                it.enabled = false;
                it.dismiss_mode = DismissMode::Voice;
                it.fade_in_s = 60;
                Ok(())
            })
            .unwrap();
        assert!(!updated.enabled);
        assert_eq!(updated.dismiss_mode, DismissMode::Voice);
        assert_eq!(updated.fade_in_s, 60);
        let reloaded = Timers::open(&p);
        assert_eq!(reloaded.get(&added.id).unwrap().dismiss_mode, DismissMode::Voice);

        // Обычный таймер продолжает выключаться голосом даже при режиме Button по умолчанию
        t.add(Kind::Timer, now_u - 1, 5, "".into(), vec![]);
        assert!(t.check_due(now_u, &now).is_some());
        assert!(!t.ringing_is_alarm());
        assert_eq!(
            t.handle_voice_with("отключи сигнал", &now, DismissMode::Button).as_deref(),
            Some("Выключил сигнал.")
        );
        assert!(!t.is_ringing());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn alarm_stream_url_persists_and_legacy_json_loads_empty() {
        let now = jiff::Timestamp::from_second(1_770_000_000)
            .unwrap()
            .to_zoned(jiff::tz::TimeZone::UTC);
        let now_u = now.timestamp().as_second();
        let p = std::env::temp_dir().join(format!("jarvis-timers-stream-{}.json", rand_hex(6)));
        std::fs::write(
            &p,
            r#"[{"id":"legacy1","kind":"alarm","fire_at":1770003600,"duration_s":0,"label":"Старый","repeat_days":[],"enabled":true,"dismiss_mode":"both","fade_in_s":30}]"#,
        )
        .unwrap();

        let t = Timers::open(&p);
        let legacy = t.get("legacy1").unwrap();
        assert_eq!(legacy.stream_url, "");

        let added = t.add_alarm_with_stream(
            now_u + 7200,
            "Бодрое утро".into(),
            vec![0, 1],
            DismissMode::Button,
            45,
            true,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
        );
        assert_eq!(added.stream_url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");

        let reloaded = Timers::open(&p);
        assert_eq!(
            reloaded.get(&added.id).unwrap().stream_url,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(reloaded.get("legacy1").unwrap().stream_url, "");
        assert_eq!(reloaded.get("legacy1").unwrap().volume, DEFAULT_ALARM_VOLUME);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn alarm_volume_defaults_clamps_and_persists() {
        let p = std::env::temp_dir().join(format!("jarvis-timers-vol-{}.json", rand_hex(6)));
        std::fs::write(
            &p,
            r#"[
              {"id":"leg","kind":"alarm","fire_at":1770003600,"duration_s":0,"label":"Старый","repeat_days":[],"enabled":true,"dismiss_mode":"both","fade_in_s":30},
              {"id":"low","kind":"alarm","fire_at":1770007200,"duration_s":0,"label":"Тихий","repeat_days":[],"enabled":true,"dismiss_mode":"both","fade_in_s":30,"volume":0},
              {"id":"high","kind":"alarm","fire_at":1770010800,"duration_s":0,"label":"Громкий","repeat_days":[],"enabled":true,"dismiss_mode":"both","fade_in_s":30,"volume":99}
            ]"#,
        )
        .unwrap();
        let t = Timers::open(&p);
        assert_eq!(t.get("leg").unwrap().volume, DEFAULT_ALARM_VOLUME);
        assert_eq!(t.get("leg").unwrap().effective_volume(), 7);
        assert_eq!(t.get("low").unwrap().volume, 1);
        assert_eq!(t.get("low").unwrap().effective_volume(), 1);
        assert_eq!(t.get("high").unwrap().volume, 10);
        assert_eq!(t.get("high").unwrap().effective_volume(), 10);

        let now = test_now();
        t.handle_tool_with(&json!({"action": "set_alarm", "time": "07:15", "volume": 10}), &now, DismissMode::Both);
        t.handle_tool_with(&json!({"action": "set_alarm", "time": "08:00"}), &now, DismissMode::Both);
        let items = t.list();
        assert!(items.iter().any(|it| it.kind == Kind::Alarm && it.id.len() == 8
            && it.volume == 7 && it.fade_in_s == GENTLE_RAMP_S));
        assert!(items.iter().any(|it| it.kind == Kind::Alarm && it.id.len() == 8 && it.volume == 10));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn relative_wakeup_sets_alarm_instead_of_timer() {
        let now_1300: jiff::Zoned = "2026-12-10T13:00:00+03:00[Europe/Moscow]".parse().unwrap();
        let now_u = now_1300.timestamp().as_second();

        assert_eq!(
            parse_voice_command("Jarvis, разбуди меня через 10 часов.", &now_1300),
            Some(TimerCmd::SetAlarm {
                hour: 23,
                minute: 0,
                relative_s: Some(36000),
                repeat_days: vec![],
                label: String::new(),
            })
        );
        assert_eq!(
            parse_voice_command("можешь разбудить меня через 2 часа 30 минут", &now_1300),
            Some(TimerCmd::SetAlarm {
                hour: 15,
                minute: 30,
                relative_s: Some(9000),
                repeat_days: vec![],
                label: String::new(),
            })
        );

        assert!(wants_alarm_not_timer("Jarvis, разбуди меня через 10 часов."));
        assert!(!wants_alarm_not_timer("поставь таймер на 10 часов"));
        // #598: «не разбудить» — не просьба разбудить.
        let quiet = "Включи песню так, чтобы не разбудить человека, который спит. Важно его не разбудить.";
        assert!(!wants_alarm_not_timer(quiet) && parse_voice_command(quiet, &now_1300).is_none());
        assert!(!wants_alarm_not_timer("не надо будильник ставить, включи музыку"));
        assert!(wants_alarm_not_timer("разбуди меня в 7 утра") && wants_alarm_not_timer("не забудь поставить будильник на 7"));

        let p = std::env::temp_dir().join(format!("jarvis-timers-relalarm-{}.json", rand_hex(6)));
        let t = Timers::open(&p);
        let reply = t.handle_tool_with(
            &json!({"action": "set_alarm", "hours": 10}),
            &now_1300,
            DismissMode::Both,
        );
        assert_eq!(reply, "Будильник поставлен на 23:00.");
        let items = t.list();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, Kind::Alarm);
        assert_eq!(items[0].fire_at, now_u + 36_000);
        t.handle_voice("разбуди меня через десять секунд", &now_1300).unwrap();
        assert!(t.list().iter().any(|i| i.fire_at == now_u + 10));
        assert!(!t.matches_voice("еще пять минут", &now_1300));
        let _ = std::fs::remove_file(&p);
    }
}
