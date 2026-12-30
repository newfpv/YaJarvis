//! Сценарии Джарвиса: «когда» (фраза, время, кнопка, состояние устройства, будильник,
//! двойное касание) → «если» → «сделать».

use super::{Home, Signal};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Weak, mpsc},
    time::Duration,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Trigger {
    Phrase { phrases: Vec<String> },
    /// «07:30», дни недели 1–7 (пн–вс); пусто — каждый день.
    Time {
        at: String,
        #[serde(default)]
        days: Vec<u8>,
    },
    Device {
        device: String,
        property: String,
        #[serde(default = "eq")]
        op: String,
        #[serde(default)]
        value: Value,
        /// Сколько секунд состояние должно держаться, прежде чем сценарий сработает (0 — сразу).
        #[serde(default, rename = "for", skip_serializing_if = "is_zero")]
        hold: f64,
    },
    Button {
        device: String,
        #[serde(default)]
        action: String,
    },
    /// «before» — за minutes минут до будильника, «dismissed» — будильник выключили.
    Alarm {
        when: String,
        #[serde(default)]
        minutes: u16,
    },
    /// Двойное касание кнопки на колонке.
    DoubleTap,
}

/// События колонки для сценариев.
pub const ALARM_BEFORE: &str = "alarm_before";
pub const ALARM_DISMISSED: &str = "alarm_dismissed";
pub const DOUBLE_TAP: &str = "double_tap";

fn eq() -> String {
    "eq".into()
}

/// Для файла. Версии до 0.11.10 на незнакомом условии теряли весь список, поэтому события колонки
/// лежат отдельным полем: старая версия его не заметит, и сценарий останется с остальными условиями.
pub fn to_file(list: &[Scenario]) -> Value {
    let mut out = json!(list);
    for s in out.as_array_mut().into_iter().flatten() {
        let Some(all) = s["triggers"].as_array().cloned() else { continue };
        let (events, rest): (Vec<Value>, Vec<Value>) =
            all.into_iter().partition(|t| matches!(t["type"].as_str(), Some("alarm" | "double_tap")));
        s["triggers"] = json!(rest);
        if !events.is_empty() {
            s["events"] = json!(events);
        }
    }
    out
}

/// Из файла. Сценарий, который эта версия не понимает, пропускаем, остальные остаются.
pub fn from_file(bytes: &[u8]) -> Vec<Scenario> {
    let list: Vec<Value> = serde_json::from_slice(bytes).unwrap_or_default();
    list.into_iter()
        .filter_map(|mut s| {
            if let Some(events) = s.get_mut("events").and_then(Value::as_array_mut).map(std::mem::take)
                && let Some(triggers) = s.get_mut("triggers").and_then(Value::as_array_mut)
            {
                triggers.extend(events);
            }
            serde_json::from_value(s).map_err(|e| log::warn!("сценарий не прочитан: {e}")).ok()
        })
        .collect()
}

fn is_zero(v: &f64) -> bool {
    *v <= 0.0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Condition {
    /// Время между «22:00» и «06:00» (через полночь — тоже).
    Time { from: String, to: String },
    Days { days: Vec<u8> },
    Device {
        device: String,
        property: String,
        #[serde(default = "eq")]
        op: String,
        #[serde(default)]
        value: Value,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// {on, brightness, color, temperature_k, toggle}
    Device { devices: Vec<String>, command: Value },
    /// Устройства Home Assistant (или совместимого сервера): та же команда, что и своим.
    Ha { entities: Vec<String>, command: Value },
    Say { text: String },
    Music { query: String },
    MusicControl { command: String },
    Delay { seconds: f64 },
    /// Команда другим источникам умного дома так, как её сказали бы голосом.
    Command { text: String },
    Plugin { id: String, text: String },
    Scenario { id: String },
    Volume { level: i64 },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Scenario {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub triggers: Vec<Trigger>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub actions: Vec<Action>,
    /// Что сказать после запуска голосом («Спокойной ночи!»). Пусто — короткий звук.
    #[serde(default)]
    pub reply: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<i64>,
}

fn yes() -> bool {
    true
}

pub fn parse_hm(s: &str) -> Option<(u8, u8)> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m) = (h.trim().parse::<u8>().ok()?, m.trim().parse::<u8>().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

impl Scenario {
    pub fn normalize(&mut self) -> Result<(), String> {
        self.name = self.name.trim().chars().take(80).collect();
        if self.name.is_empty() {
            return Err("Назовите сценарий.".into());
        }
        if self.actions.is_empty() {
            return Err("Добавьте хотя бы одно действие.".into());
        }
        for t in &mut self.triggers {
            match t {
                Trigger::Phrase { phrases } => {
                    phrases.iter_mut().for_each(|p| *p = p.trim().to_string());
                    phrases.retain(|p| !p.is_empty());
                    if phrases.is_empty() {
                        return Err("Впишите фразу для запуска голосом.".into());
                    }
                }
                Trigger::Time { at, days } => {
                    let (h, m) = parse_hm(at).ok_or("Время запуска — в формате ЧЧ:ММ.")?;
                    *at = format!("{h:02}:{m:02}");
                    days.retain(|d| (1..=7).contains(d));
                    days.sort();
                    days.dedup();
                }
                Trigger::Device { device, property, op, hold, .. } => {
                    if device.is_empty() || property.is_empty() {
                        return Err("Выберите устройство и что отслеживать.".into());
                    }
                    *hold = if op == "changed" { 0.0 } else { hold.clamp(0.0, 86_400.0) };
                }
                Trigger::Button { device, .. } if device.is_empty() => return Err("Выберите кнопку.".into()),
                Trigger::Alarm { when, minutes } => match when.as_str() {
                    "before" => *minutes = (*minutes).clamp(1, 60),
                    "dismissed" => *minutes = 0,
                    _ => return Err("Выберите, когда срабатывать: до будильника или после его выключения.".into()),
                },
                _ => {}
            }
        }
        for c in &self.conditions {
            if let Condition::Time { from, to } = c
                && (parse_hm(from).is_none() || parse_hm(to).is_none())
            {
                return Err("Время в условии — в формате ЧЧ:ММ.".into());
            }
        }
        for a in &mut self.actions {
            if let Action::Plugin { id, text } = a {
                *text = text.trim().to_owned();
                if !crate::plugins::valid_id(id) {
                    return Err("Выберите плагин для команды.".into());
                }
                if text.is_empty() || text.chars().count() > 300 {
                    return Err("Введите команду плагина от 1 до 300 символов.".into());
                }
            }
            if let Action::Ha { entities, command } = a {
                if entities.is_empty() {
                    return Err("Отметьте хотя бы одно устройство Home Assistant.".into());
                }
                for id in entities.iter() {
                    ha_args(id, command)?;
                }
            }
            if let Action::Delay { seconds } = a {
                *seconds = seconds.clamp(0.0, 3600.0);
            }
        }
        Ok(())
    }
}

pub fn compare(actual: Option<&Value>, op: &str, want: &Value) -> bool {
    let Some(a) = actual else { return false };
    match op {
        "changed" => true,
        "gt" | "lt" | "ge" | "le" => match (a.as_f64(), want.as_f64()) {
            (Some(x), Some(y)) => match op {
                "gt" => x > y,
                "lt" => x < y,
                "ge" => x >= y,
                _ => x <= y,
            },
            _ => false,
        },
        "ne" => a != want,
        _ => a == want || a.as_f64().zip(want.as_f64()).is_some_and(|(x, y)| (x - y).abs() < 1e-9),
    }
}

fn minutes(h: u8, m: u8) -> u32 {
    h as u32 * 60 + m as u32
}

pub fn conditions_hold(home: &Home, s: &Scenario, now: &jiff::Zoned) -> bool {
    let cur = minutes(now.hour() as u8, now.minute() as u8);
    let wd = now.weekday().to_monday_one_offset() as u8;
    s.conditions.iter().all(|c| match c {
        Condition::Time { from, to } => {
            let (Some((fh, fm)), Some((th, tm))) = (parse_hm(from), parse_hm(to)) else { return true };
            let (f, t) = (minutes(fh, fm), minutes(th, tm));
            if f <= t { cur >= f && cur < t } else { cur >= f || cur < t }
        }
        Condition::Days { days } => days.is_empty() || days.contains(&wd),
        Condition::Device { device, property, op, value } => home.device(device).is_some_and(|d| compare(d.state.get(property), op, value)),
    })
}

/// Фраза сценария, если текст — это она (без «Джарвис», «пожалуйста» и т. п.).
pub fn phrase_match<'a>(list: &'a [Scenario], text: &str) -> Option<&'a Scenario> {
    let said = crate::fastcmd::strip_lead(&crate::fastcmd::norm_text(text));
    let said = said.trim();
    if said.is_empty() {
        return None;
    }
    list.iter().filter(|s| s.enabled).find(|s| {
        s.triggers.iter().any(|t| match t {
            Trigger::Phrase { phrases } => phrases.iter().any(|p| {
                let p = crate::fastcmd::strip_lead(&crate::fastcmd::norm_text(p));
                !p.is_empty() && p.trim() == said
            }),
            _ => false,
        })
    })
}

/// Подходит ли условие запуска к событию колонки.
pub fn event_match(t: &Trigger, kind: &str, minutes: u16) -> bool {
    match t {
        Trigger::Alarm { when, minutes: m } => match kind {
            ALARM_BEFORE => when == "before" && *m == minutes,
            ALARM_DISMISSED => when == "dismissed",
            _ => false,
        },
        Trigger::DoubleTap => kind == DOUBLE_TAP,
        _ => false,
    }
}

/// Включённые сценарии, которые запускает событие колонки.
pub fn event_targets<'a>(list: &'a [Scenario], kind: &str, minutes: u16) -> Vec<&'a Scenario> {
    list.iter().filter(|s| s.enabled && s.triggers.iter().any(|t| event_match(t, kind, minutes))).collect()
}

/// Двойное касание занято включённым сценарием.
pub fn has_double_tap(list: &[Scenario]) -> bool {
    !event_targets(list, DOUBLE_TAP, 0).is_empty()
}

/// За сколько минут до будильника ждут включённые сценарии (без повторов).
pub fn alarm_leads(list: &[Scenario]) -> Vec<u16> {
    let mut v: Vec<u16> = list
        .iter()
        .filter(|s| s.enabled)
        .flat_map(|s| s.triggers.iter())
        .filter_map(|t| match t {
            Trigger::Alarm { when, minutes } if when == "before" && *minutes > 0 => Some(*minutes),
            _ => None,
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

pub(crate) fn spawn_engine(home: Weak<Home>, rx: mpsc::Receiver<Signal>) {
    let _ = std::thread::Builder::new().name("home-scenarios".into()).stack_size(256 * 1024).spawn(move || {
        let mut last_minute: Option<(i16, i8, i8, i8, i8)> = None;
        // защита от дребезга: один и тот же сценарий не чаще раза в 2 с от событий устройств
        let mut recent: HashMap<String, std::time::Instant> = HashMap::new();
        // Триггеры «держаться N секунд»: (сценарий, номер триггера) → когда сработать.
        let mut pending: Vec<(String, usize, std::time::Instant)> = vec![];
        loop {
            let wait = pending
                .iter()
                .map(|(_, _, at)| at.saturating_duration_since(std::time::Instant::now()))
                .min()
                .map_or(Duration::from_secs(5), |d| d.min(Duration::from_secs(5)).max(Duration::from_millis(50)));
            let sig = rx.recv_timeout(wait);
            let Some(h) = home.upgrade() else { return };
            let Some(hooks) = h.hooks.get() else { continue };
            let now = (hooks.now)();
            let stamp = (now.year(), now.month(), now.day(), now.hour(), now.minute());
            let list = h.scenarios();
            let mut fire: Vec<(Scenario, String)> = vec![];
            if last_minute != Some(stamp) {
                last_minute = Some(stamp);
                let wd = now.weekday().to_monday_one_offset() as u8;
                for s in list.iter().filter(|s| s.enabled) {
                    let hit = s.triggers.iter().any(|t| match t {
                        Trigger::Time { at, days } => {
                            parse_hm(at) == Some((now.hour() as u8, now.minute() as u8)) && (days.is_empty() || days.contains(&wd))
                        }
                        _ => false,
                    });
                    if hit {
                        fire.push((s.clone(), "по времени".into()));
                    }
                }
            }
            match sig {
                Ok(Signal::Changed { device, property, value }) => {
                    for s in list.iter().filter(|s| s.enabled) {
                        let mut hit = false;
                        for (i, t) in s.triggers.iter().enumerate() {
                            let Trigger::Device { device: d, property: p, op, value: want, hold } = t else { continue };
                            if *d != device || *p != property {
                                continue;
                            }
                            let matched = compare(Some(&value), op, want);
                            if *hold > 0.0 && op != "changed" {
                                // Сработает, только если состояние продержится hold секунд.
                                let (id, idx) = (s.id.clone(), i);
                                let waiting = pending.iter().any(|(x, y, _)| *x == id && *y == idx);
                                if matched {
                                    if !waiting {
                                        pending.push((id, idx, std::time::Instant::now() + Duration::from_secs_f64(*hold)));
                                    }
                                } else {
                                    pending.retain(|(x, y, _)| !(*x == id && *y == idx));
                                }
                            } else if matched {
                                hit = true;
                            }
                        }
                        if hit {
                            fire.push((s.clone(), "по датчику".into()));
                        }
                    }
                }
                Ok(Signal::Button { device, action }) => {
                    for s in list.iter().filter(|s| s.enabled) {
                        let hit = s.triggers.iter().any(|t| match t {
                            Trigger::Button { device: d, action: a } => *d == device && (a.is_empty() || *a == action),
                            _ => false,
                        });
                        if hit {
                            fire.push((s.clone(), "кнопкой".into()));
                        }
                    }
                }
                Ok(Signal::Event { kind, minutes }) => {
                    let reason = match kind {
                        ALARM_BEFORE => format!("за {minutes} мин до будильника"),
                        ALARM_DISMISSED => "после будильника".into(),
                        _ => "двойным касанием".into(),
                    };
                    for s in event_targets(&list, kind, minutes) {
                        fire.push((s.clone(), reason.clone()));
                    }
                }
                Ok(Signal::Run { id, reason }) => {
                    if let Some(s) = list.iter().find(|s| s.id == id) {
                        // ручной запуск и голос — без условий
                        run(&h, s.clone(), reason, false);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            // Отложенные срабатывания: состояние всё ещё должно совпадать.
            let now_instant = std::time::Instant::now();
            let due: Vec<(String, usize)> = pending.iter().filter(|(_, _, at)| *at <= now_instant).map(|(id, i, _)| (id.clone(), *i)).collect();
            for (id, i) in due {
                pending.retain(|(x, y, _)| !(*x == id && *y == i));
                let Some(s) = list.iter().find(|s| s.id == id && s.enabled) else { continue };
                let Some(Trigger::Device { device, property, op, value: want, .. }) = s.triggers.get(i) else { continue };
                if h.device(device).is_some_and(|d| compare(d.state.get(property), op, want)) {
                    fire.push((s.clone(), "по датчику".into()));
                }
            }
            // Забыть ожидания по удалённым, выключенным или изменённым сценариям.
            pending.retain(|(id, i, _)| list.iter().any(|s| s.enabled && s.id == *id && s.triggers.get(*i).is_some()));
            for (s, reason) in fire {
                if recent.get(&s.id).is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                    continue;
                }
                recent.insert(s.id.clone(), std::time::Instant::now());
                run(&h, s, reason, true);
            }
            recent.retain(|_, t| t.elapsed() < Duration::from_secs(10));
        }
    });
}

fn run(h: &Arc<Home>, s: Scenario, reason: String, check: bool) {
    let Some(hooks) = h.hooks.get() else { return };
    if check && !conditions_hold(h, &s, &(hooks.now)()) {
        log::info!("сценарий «{}»: условия не выполнены", s.name);
        return;
    }
    {
        let mut l = h.scenarios.lock().unwrap();
        if let Some(x) = l.iter_mut().find(|x| x.id == s.id) {
            x.last_run = Some(jiff::Timestamp::now().as_second());
        }
    }
    h.save_scenarios();
    h.push_log(&format!("Сценарий «{}» запущен {reason}", s.name));
    log::info!("сценарий «{}» запущен {reason}", s.name);
    let w = Arc::downgrade(h);
    let _ = std::thread::Builder::new().name("home-scenario".into()).stack_size(256 * 1024).spawn(move || {
        for a in &s.actions {
            let Some(h) = w.upgrade() else { return };
            if let Err(e) = act(&h, a, 0) {
                log::warn!("сценарий «{}»: {e}", s.name);
                h.push_log(&format!("«{}»: {e}", s.name));
            }
        }
    });
}

/// Команда сценария («вкл», яркость, цвет) → действие Home Assistant для конкретного устройства.
/// Замки сценарии не трогают.
pub fn ha_args(entity_id: &str, command: &Value) -> Result<Value, String> {
    let domain = entity_id.split_once('.').map_or("", |(d, _)| d);
    let toggle = command["toggle"].as_bool() == Some(true);
    let on = command["on"].as_bool() != Some(false);
    let action = match domain {
        "light" | "switch" | "input_boolean" | "fan" | "humidifier" | "media_player" | "climate" => {
            if toggle { "toggle" } else if on { "turn_on" } else { "turn_off" }
        }
        "cover" => if toggle { "toggle" } else if on { "open_cover" } else { "close_cover" },
        "vacuum" => if on { "start" } else { "return_to_base" },
        "scene" | "script" => "turn_on",
        _ => return Err(format!("«{entity_id}» сценарием не управляется.")),
    };
    let mut args = json!({"entity_id": entity_id, "action": action});
    if domain == "light" && action == "turn_on" {
        if let Some(level) = command["brightness"].as_f64() {
            args["brightness_pct"] = json!(level.clamp(1.0, 100.0));
        }
        if let Some(kelvin) = command["temperature_k"].as_f64() {
            args["color_temp_kelvin"] = json!(kelvin);
        }
        if let Some(color) = command["color"].as_str() {
            let hex = color.trim_start_matches('#');
            let channel = |i: usize| hex.get(i..i + 2).and_then(|c| u8::from_str_radix(c, 16).ok());
            let (Some(r), Some(g), Some(b)) = (channel(0), channel(2), channel(4)) else {
                return Err("Цвет — в виде #rrggbb.".into());
            };
            args["rgb_color"] = json!([r, g, b]);
        }
    }
    Ok(args)
}

/// Выполнить одно действие прямо из редактора — кнопка «Проверить».
pub fn try_action(h: &Arc<Home>, a: &Action) -> Result<(), String> {
    act(h, a, 0)
}

fn act(h: &Arc<Home>, a: &Action, depth: u8) -> Result<(), String> {
    let hooks = h.hooks.get().ok_or("дом ещё не готов")?;
    match a {
        Action::Device { devices, command } => {
            let mut errs = vec![];
            for d in devices {
                if let Err(e) = h.control(d, command) {
                    errs.push(format!("{}: {e}", h.device(d).map(|x| x.name).unwrap_or_else(|| d.clone())));
                }
            }
            if errs.is_empty() { Ok(()) } else { Err(errs.join("; ")) }
        }
        Action::Ha { entities, command } => {
            let mut errs = vec![];
            for id in entities {
                if let Err(e) = ha_args(id, command).and_then(|args| hooks.rt.block_on((hooks.ha)(args))) {
                    errs.push(format!("{id}: {e}"));
                }
            }
            if errs.is_empty() { Ok(()) } else { Err(errs.join("; ")) }
        }
        Action::Say { text } => {
            (hooks.say)(text.clone());
            Ok(())
        }
        Action::Music { query } => {
            let r = hooks.rt.block_on((hooks.music)(query.clone()));
            log::info!("сценарий: музыка «{query}»: {r}");
            Ok(())
        }
        Action::MusicControl { command } => {
            hooks.rt.block_on((hooks.music_ctl)(command.clone()));
            Ok(())
        }
        Action::Delay { seconds } => {
            std::thread::sleep(Duration::from_secs_f64(seconds.clamp(0.0, 3600.0)));
            Ok(())
        }
        Action::Plugin { id, text } => {
            hooks.rt.block_on((hooks.plugin)(id.clone(), text.clone()))
        }
        Action::Command { text } => {
            if phrase_match(&h.scenarios(), text).is_some() {
                return Err(format!("команда «{text}» запускает сценарий — так нельзя, будет петля"));
            }
            let r = hooks.rt.block_on((hooks.command)(text.clone()));
            log::info!("сценарий: команда «{text}»: {r}");
            Ok(())
        }
        Action::Scenario { id } => {
            if depth > 3 {
                return Err("слишком глубокая вложенность сценариев".into());
            }
            let s = h.scenarios().into_iter().find(|s| s.id == *id).ok_or("вложенный сценарий не найден")?;
            for a in &s.actions {
                act(h, a, depth + 1)?;
            }
            Ok(())
        }
        Action::Volume { level } => {
            (hooks.volume)((*level).clamp(0, 10));
            Ok(())
        }
    }
}

/// Готовые заготовки для пустого списка.
pub fn templates() -> Value {
    json!([
        {"name": "Спокойной ночи", "triggers": [{"type": "phrase", "phrases": ["спокойной ночи"]}],
         "actions": [{"type": "device", "devices": [], "command": {"on": false}}, {"type": "music_control", "command": "стоп"}], "reply": "Спокойной ночи!"},
        {"name": "Доброе утро", "triggers": [{"type": "time", "at": "07:30", "days": [1, 2, 3, 4, 5]}],
         "actions": [{"type": "device", "devices": [], "command": {"on": true, "brightness": 60, "temperature_k": 4000}}]},
        {"name": "Я дома", "triggers": [{"type": "phrase", "phrases": ["я дома"]}],
         "actions": [{"type": "device", "devices": [], "command": {"on": true}}], "reply": "С возвращением!"},
        {"name": "Утро после будильника", "triggers": [{"type": "alarm", "when": "dismissed"}],
         "actions": [{"type": "device", "devices": [], "command": {"on": true, "brightness": 60, "temperature_k": 4000}}, {"type": "say", "text": "Доброе утро!"}]},
        {"name": "Двойное касание — свет", "triggers": [{"type": "double_tap"}],
         "actions": [{"type": "device", "devices": [], "command": {"toggle": true}}]}
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenario_commands_become_home_assistant_actions() {
        let args = ha_args("light.lamp", &json!({"on": true, "brightness": 40, "color": "#ff7a00"})).unwrap();
        assert_eq!(args, json!({"entity_id": "light.lamp", "action": "turn_on", "brightness_pct": 40.0, "rgb_color": [255, 122, 0]}));
        assert_eq!(ha_args("switch.strip", &json!({"on": true, "brightness": 40})).unwrap(), json!({"entity_id": "switch.strip", "action": "turn_on"}));
        assert_eq!(ha_args("cover.blind", &json!({"on": false})).unwrap()["action"], "close_cover");
        assert_eq!(ha_args("scene.evening", &json!({"on": false})).unwrap()["action"], "turn_on");
        assert!(ha_args("lock.door", &json!({"on": false})).is_err());
        let mut empty: Scenario = serde_json::from_value(json!({"name": "x", "actions": [{"type": "ha", "entities": [], "command": {"on": true}}]})).unwrap();
        assert!(empty.normalize().is_err());
    }

    #[test]
    fn normalizes_and_validates() {
        let mut s: Scenario = serde_json::from_value(json!({
            "name": " Ночь ", "triggers": [{"type": "time", "at": "7:5", "days": [1, 9, 1]}],
            "actions": [{"type": "say", "text": "пора"}]
        }))
        .unwrap();
        s.normalize().unwrap();
        assert_eq!(s.name, "Ночь");
        assert_eq!(s.triggers[0], Trigger::Time { at: "07:05".into(), days: vec![1] });
        let mut bad = s.clone();
        bad.actions.clear();
        assert!(bad.normalize().is_err());
    }

    #[test]
    fn plugin_target_is_required_and_command_is_literal() {
        let mut s: Scenario = serde_json::from_value(json!({
            "name":"Радио", "triggers":[],
            "actions":[{"type":"plugin","id":"my-radio","text":"  Включи мою волну  "}]
        })).unwrap();
        s.normalize().unwrap();
        assert_eq!(s.actions[0], Action::Plugin { id:"my-radio".into(), text:"Включи мою волну".into() });
        for (id, text) in [("", "пуск"), ("../bad", "пуск"), ("my-radio", "   ")] {
            s.actions[0] = Action::Plugin { id:id.into(), text:text.into() };
            assert!(s.normalize().is_err());
        }
    }

    #[test]
    fn compares_values() {
        assert!(compare(Some(&json!(25.5)), "gt", &json!(25)));
        assert!(!compare(Some(&json!(true)), "eq", &json!(false)));
        assert!(compare(Some(&json!(1)), "eq", &json!(1.0)));
        assert!(!compare(None, "changed", &json!(null)));
    }

    #[test]
    fn device_trigger_holds_for_seconds() {
        let mut s: Scenario = serde_json::from_value(json!({
            "name": "Свет в ванной", "triggers": [{"type": "device", "device": "zb:1", "property": "motion", "op": "eq", "value": false, "for": 180}],
            "actions": [{"type": "say", "text": "x"}]
        }))
        .unwrap();
        s.normalize().unwrap();
        assert_eq!(s.triggers[0], Trigger::Device { device: "zb:1".into(), property: "motion".into(), op: "eq".into(), value: json!(false), hold: 180.0 });
        let back = serde_json::to_value(&s).unwrap();
        assert_eq!(back["triggers"][0]["for"], json!(180.0));
        // Без «for» — сразу, и в JSON поле не пишется.
        let mut plain: Scenario = serde_json::from_value(json!({
            "name": "x", "triggers": [{"type": "device", "device": "zb:1", "property": "motion", "op": "eq", "value": true}],
            "actions": [{"type": "say", "text": "x"}]
        }))
        .unwrap();
        plain.normalize().unwrap();
        let back = serde_json::to_value(&plain).unwrap();
        assert!(back["triggers"][0].get("for").is_none());
        // «изменилось» нечего держать, а отрицательное/огромное — зажимаем.
        let mut changed: Scenario = serde_json::from_value(json!({
            "name": "x", "triggers": [{"type": "device", "device": "zb:1", "property": "motion", "op": "changed", "value": true, "for": 30}],
            "actions": [{"type": "say", "text": "x"}]
        }))
        .unwrap();
        changed.normalize().unwrap();
        assert!(matches!(changed.triggers[0], Trigger::Device { hold, .. } if hold == 0.0));
        let mut wild: Scenario = serde_json::from_value(json!({
            "name": "x", "triggers": [{"type": "device", "device": "zb:1", "property": "motion", "op": "eq", "value": false, "for": 999999}],
            "actions": [{"type": "say", "text": "x"}]
        }))
        .unwrap();
        wild.normalize().unwrap();
        assert!(matches!(wild.triggers[0], Trigger::Device { hold, .. } if hold == 86_400.0));
    }

    #[test]
    fn alarm_and_double_tap_triggers_round_trip() {
        let mut s: Scenario = serde_json::from_value(json!({
            "id": "a", "name": "Утро", "triggers": [
                {"type": "alarm", "when": "before", "minutes": 0},
                {"type": "alarm", "when": "dismissed", "minutes": 15},
                {"type": "alarm", "when": "before", "minutes": 500},
                {"type": "double_tap"}
            ],
            "actions": [{"type": "say", "text": "x"}]
        }))
        .unwrap();
        s.normalize().unwrap();
        assert_eq!(s.triggers, vec![
            Trigger::Alarm { when: "before".into(), minutes: 1 },
            Trigger::Alarm { when: "dismissed".into(), minutes: 0 },
            Trigger::Alarm { when: "before".into(), minutes: 60 },
            Trigger::DoubleTap,
        ]);
        let back = serde_json::to_value(&s).unwrap();
        assert_eq!(back["triggers"][1], json!({"type": "alarm", "when": "dismissed", "minutes": 0}));
        assert_eq!(back["triggers"][3], json!({"type": "double_tap"}));
        assert_eq!(serde_json::from_value::<Scenario>(back).unwrap(), s);
        // без minutes тоже читается
        let t: Trigger = serde_json::from_value(json!({"type": "alarm", "when": "dismissed"})).unwrap();
        assert_eq!(t, Trigger::Alarm { when: "dismissed".into(), minutes: 0 });
        let mut bad = s.clone();
        bad.triggers = vec![Trigger::Alarm { when: "ringing".into(), minutes: 5 }];
        assert!(bad.normalize().is_err());
        // заготовки проходят проверку
        for t in templates().as_array().unwrap() {
            let mut s: Scenario = serde_json::from_value(t.clone()).unwrap();
            s.normalize().unwrap();
        }
    }

    #[test]
    fn older_version_keeps_the_scenarios() {
        let s: Scenario = serde_json::from_value(json!({
            "id": "a", "name": "Утро", "triggers": [{"type": "double_tap"}, {"type": "phrase", "phrases": ["утро"]}],
            "actions": [{"type": "say", "text": "x"}]
        }))
        .unwrap();
        let file = to_file(std::slice::from_ref(&s));
        assert_eq!(file[0]["triggers"], json!([{"type": "phrase", "phrases": ["утро"]}]), "незнакомого старой версии нет");
        let back = from_file(&serde_json::to_vec(&file).unwrap());
        assert_eq!(back[0].triggers, [s.triggers[1].clone(), Trigger::DoubleTap]);
        // Файл прежней версии и сценарий из будущей.
        let mixed = json!([{"id": "b", "name": "Свет", "triggers": [], "actions": []}, {"id": "c", "name": "?", "triggers": [{"type": "новое"}], "actions": []}]);
        assert_eq!(from_file(&serde_json::to_vec(&mixed).unwrap()).iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["b"]);
        assert!(from_file(b"broken").is_empty());
    }

    #[test]
    fn device_events_pick_enabled_scenarios() {
        let make = |id: &str, enabled: bool, trigger: Value| -> Scenario {
            serde_json::from_value(json!({"id": id, "name": id, "enabled": enabled, "triggers": [trigger], "actions": [{"type": "say", "text": "x"}]})).unwrap()
        };
        let list = vec![
            make("ten", true, json!({"type": "alarm", "when": "before", "minutes": 10})),
            make("five", true, json!({"type": "alarm", "when": "before", "minutes": 5})),
            make("off", false, json!({"type": "alarm", "when": "before", "minutes": 20})),
            make("after", true, json!({"type": "alarm", "when": "dismissed"})),
            make("tap", true, json!({"type": "double_tap"})),
            make("phrase", true, json!({"type": "phrase", "phrases": ["утро"]})),
        ];
        let ids = |kind, minutes| event_targets(&list, kind, minutes).iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(ALARM_BEFORE, 10), ["ten"]);
        assert_eq!(ids(ALARM_BEFORE, 5), ["five"]);
        assert!(ids(ALARM_BEFORE, 20).is_empty(), "выключенный не запускается");
        assert_eq!(ids(ALARM_DISMISSED, 0), ["after"]);
        assert_eq!(ids(DOUBLE_TAP, 0), ["tap"]);
        assert_eq!(alarm_leads(&list), [5, 10]);
        assert!(has_double_tap(&list));
        assert!(!has_double_tap(&list[..4]));
    }

    #[test]
    fn phrase_ignores_name_and_case() {
        let s: Scenario = serde_json::from_value(json!({
            "id": "a", "name": "Ночь", "triggers": [{"type": "phrase", "phrases": ["Спокойной ночи"]}],
            "actions": [{"type": "say", "text": "x"}]
        }))
        .unwrap();
        let list = vec![s];
        assert!(phrase_match(&list, "Джарвис, спокойной ночи!").is_some());
        assert!(phrase_match(&list, "спокойной ночи всем").is_none());
    }
}
