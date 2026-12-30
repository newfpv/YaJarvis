//! Вокруг будильника: за несколько минут включить свет и открыть шторы, после выключения —
//! короткая сводка. Всё выключено, пока не настроено; ворота, гараж и замок не трогаем.
//! Здесь же события будильника для сценариев умного дома.

use crate::timers::{Item, Kind, Timers};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::{Duration, Instant}};

const WEEKDAYS: [&str; 7] = ["понедельник", "вторник", "среда", "четверг", "пятница", "суббота", "воскресенье"];
const MONTHS: [&str; 12] = ["января", "февраля", "марта", "апреля", "мая", "июня",
    "июля", "августа", "сентября", "октября", "ноября", "декабря"];

/// Сколько после начала окна подготовки ещё не поздно её выполнить. Будильник, заведённый
/// ближе этого, свет не включает: человек только что сам его поставил.
const PREPARE_WINDOW_S: i64 = 90;

#[derive(Default)]
pub struct Watch {
    ringing: Option<(String, Instant)>,
    prepared: Option<(String, i64)>,
}

impl Watch {
    /// Пора ли готовить комнату к ближайшему будильнику.
    pub fn prepare(&mut self, items: &[Item], now: i64, lead_s: i64) -> bool {
        let Some(next) = items.iter()
            .filter(|i| i.kind == Kind::Alarm && i.enabled && i.fire_at > now)
            .min_by_key(|i| i.fire_at) else { return false };
        let left = next.fire_at - now;
        let key = (next.id.clone(), next.fire_at);
        if left > lead_s || left <= lead_s - PREPARE_WINDOW_S || self.prepared.as_ref() == Some(&key) {
            return false;
        }
        self.prepared = Some(key);
        true
    }

    /// Будильник только что выключил человек: не отложил и не отзвонил сам по себе.
    pub fn dismissed(&mut self, ringing: Option<&Item>, items: &[Item], at: Instant) -> bool {
        let alarm = ringing.filter(|i| i.kind == Kind::Alarm);
        if let Some(item) = alarm
            && self.ringing.as_ref().is_some_and(|(id, _)| *id == item.id)
        {
            return false;
        }
        let ended = self.ringing.take();
        self.ringing = alarm.map(|i| (i.id.clone(), at));
        ended.is_some_and(|(id, since)| {
            at.saturating_duration_since(since) + Duration::from_secs(5) < crate::timers::RING_FOR
                && !items.iter().any(|i| i.id == id && i.snooze_at.is_some())
        })
    }
}

/// Команды выбранным устройствам: свет включить, шторы открыть.
pub fn actions(devices: &[String], catalog: &[Value]) -> Vec<Value> {
    devices.iter().filter(|id| !crate::ha_scene::is_gate_or_lock(id, catalog)).filter_map(|id| {
        let action = match id.split_once('.')?.0 {
            "light" | "switch" | "input_boolean" => "turn_on",
            "cover" => "open_cover",
            _ => return None,
        };
        Some(json!({"entity_id": id, "action": action}))
    }).collect()
}

/// Текст сводки: приветствие, время и дата, погода (если есть плагин), напоминания на сегодня.
pub fn summary(now: &jiff::Zoned, items: &[Item], weather: Option<&str>) -> String {
    let hello = if (4..12).contains(&now.hour()) { "Доброе утро!" } else { "Вот сводка." };
    let mut text = format!("{hello} Сейчас {:02}:{:02}, {}, {} {}.", now.hour(), now.minute(),
        WEEKDAYS[now.weekday().to_monday_zero_offset() as usize], now.day(), MONTHS[now.month() as usize - 1]);
    if let Some(weather) = weather.map(str::trim).filter(|w| !w.is_empty()) {
        text.push(' ');
        text.push_str(weather);
        if !weather.ends_with(['.', '!', '?']) {
            text.push('.');
        }
    }
    let mut today: Vec<_> = items.iter()
        .filter(|i| i.kind == Kind::Reminder && i.enabled && i.fire_at > now.timestamp().as_second())
        .filter_map(|i| {
            let at = jiff::Timestamp::from_second(i.fire_at).ok()?.to_zoned(now.time_zone().clone());
            (at.date() == now.date()).then_some((i.fire_at, at, i.label.trim()))
        })
        .collect();
    today.sort_by_key(|r| r.0);
    if !today.is_empty() {
        let list = today.iter().take(5).map(|(_, at, label)| {
            let label = label.trim_end_matches(['.', '!']);
            format!("в {:02}:{:02} {}", at.hour(), at.minute(), if label.is_empty() { "без названия" } else { label })
        }).collect::<Vec<_>>().join("; ");
        text.push_str(&format!(" Сегодня напомню: {list}."));
    }
    text
}

async fn prepare_room(plugins: &Arc<crate::plugins::Host>, config: &Value, devices: &[String]) {
    let catalog = match crate::ha_scene::catalog(plugins, config).await {
        Ok(catalog) => catalog,
        Err(e) => return log::warn!("перед будильником: {e}"),
    };
    for args in actions(devices, &catalog) {
        if let Err(e) = crate::ha_scene::control(plugins, config, args.clone()).await {
            log::warn!("перед будильником: {}: {e}", args["entity_id"]);
        }
    }
}

async fn summary_weather(plugins: &crate::plugins::Host) -> Option<String> {
    use crate::plugins::bridge::{CallError, new_request_id};

    for attempt in 1..=2 {
        let result = plugins.call_plugin(
            "alarm-summary", "weather", "get_weather", json!({"day": "today"}),
            Duration::from_secs(12), &new_request_id("alarm-summary"), false,
        ).await;
        match result {
            Ok(Value::String(answer)) if !answer.trim().is_empty() => {
                crate::led::show_weather_text(&answer);
                log::info!("сводка после будильника: погода получена, попытка {attempt}");
                return Some(answer);
            }
            Err(CallError::NotFound(_)) => return None,
            Err(error) => log::info!("сводка после будильника: погода, попытка {attempt}, {}", error.code()),
            Ok(_) => log::info!("сводка после будильника: пустой ответ о погоде, попытка {attempt}"),
        }
    }
    Some("Не удалось получить прогноз погоды.".into())
}

async fn say_summary(timers: Arc<Timers>, store: crate::settings::Store, plugins: Arc<crate::plugins::Host>,
    engine: Arc<crate::engine::Engine>) {
    let weather = summary_weather(&plugins).await;
    // Дать договорить «сигнал выключен»; новый сигнал сводку отменяет.
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if timers.is_ringing() {
            return;
        }
        if !engine.talking() {
            let text = summary(&store.with(|s| s.now()), &timers.list(), weather.as_deref());
            // Озвучка синхронно ждёт голосовую сессию, которая работает на Tokio.
            tokio::task::spawn_blocking(move || {
                if !timers.is_ringing() {
                    engine.say_text(&text);
                }
            });
            return;
        }
    }
}

/// Сценарии «за N минут до будильника»: у каждого N своё окно. Возвращает N, которым пора.
pub fn scenario_leads(watches: &mut HashMap<u16, Watch>, leads: &[u16], items: &[Item], now: i64) -> Vec<u16> {
    watches.retain(|m, _| leads.contains(m));
    leads.iter().copied().filter(|m| watches.entry(*m).or_default().prepare(items, now, i64::from(*m) * 60)).collect()
}

pub fn start(timers: Arc<Timers>, store: crate::settings::Store, plugins: Arc<crate::plugins::Host>,
    engine: Arc<crate::engine::Engine>) {
    tokio::spawn(async move {
        let mut watch = Watch::default();
        let mut scenario_watches: HashMap<u16, Watch> = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (prep, config) = store.with(|s| (s.alarm_prep.clone(), s.home_assistant.clone()));
            let items = timers.display_items().0;
            let ringing = timers.ringing_item();
            let dismissed = watch.dismissed(ringing.as_ref(), &items, Instant::now());
            if dismissed && prep.summary {
                tokio::spawn(say_summary(timers.clone(), store.clone(), plugins.clone(), engine.clone()));
            }
            if let Some(home) = crate::home::get() {
                if dismissed {
                    home.fire_event(crate::home::scenarios::ALARM_DISMISSED, 0);
                }
                let leads = home.alarm_leads();
                let now = store.with(|s| s.now()).timestamp().as_second();
                for minutes in scenario_leads(&mut scenario_watches, &leads, &items, now) {
                    log::info!("перед будильником: сценарии за {minutes} мин");
                    home.fire_event(crate::home::scenarios::ALARM_BEFORE, minutes);
                }
            }
            let lead = i64::from(prep.minutes) * 60;
            if !prep.devices.is_empty() && watch.prepare(&items, store.with(|s| s.now()).timestamp().as_second(), lead) {
                log::info!("перед будильником: свет и шторы ({} устр.)", prep.devices.len());
                let plugins = plugins.clone();
                tokio::spawn(async move { prepare_room(&plugins, &config, &prep.devices).await });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alarm(id: &str, fire_at: i64) -> Item {
        Item { id: id.into(), kind: Kind::Alarm, fire_at, ..Item::default() }
    }

    #[test]
    fn room_is_prepared_once_at_the_start_of_the_window() {
        let mut w = Watch::default();
        let items = [alarm("a", 10_000)];
        assert!(!w.prepare(&items, 10_000 - 901, 900), "ещё рано");
        assert!(w.prepare(&items, 10_000 - 900, 900));
        assert!(!w.prepare(&items, 10_000 - 880, 900), "только один раз");
        // заведён уже внутри окна
        assert!(!Watch::default().prepare(&items, 10_000 - 300, 900));
        let off = [Item { enabled: false, ..alarm("a", 10_000) }];
        assert!(!Watch::default().prepare(&off, 10_000 - 900, 900));
        // следующий день того же будильника готовится снова
        assert!(w.prepare(&[alarm("a", 96_400)], 96_400 - 900, 900));
    }

    #[test]
    fn scenario_leads_fire_each_in_its_own_window() {
        let mut w = HashMap::new();
        let items = [alarm("a", 10_000)];
        let leads = [5, 10];
        assert!(scenario_leads(&mut w, &leads, &items, 10_000 - 601).is_empty());
        assert_eq!(scenario_leads(&mut w, &leads, &items, 10_000 - 600), [10]);
        assert!(scenario_leads(&mut w, &leads, &items, 10_000 - 590).is_empty(), "только один раз");
        assert_eq!(scenario_leads(&mut w, &leads, &items, 10_000 - 300), [5]);
        assert!(scenario_leads(&mut w, &leads, &items, 10_000 - 290).is_empty());
        // сценарий убрали — его окно забыто
        assert!(scenario_leads(&mut w, &[5], &items, 10_000 - 280).is_empty());
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn summary_follows_only_a_dismissed_alarm() {
        let item = alarm("a", 100);
        let items = [item.clone()];
        let start = Instant::now();
        let later = start + Duration::from_secs(20);

        let mut w = Watch::default();
        assert!(!w.dismissed(Some(&item), &items, start));
        assert!(!w.dismissed(Some(&item), &items, later));
        assert!(w.dismissed(None, &items, later));
        assert!(!w.dismissed(None, &items, later), "один раз");

        // отложили
        let snoozed = [Item { snooze_at: Some(700), ..item.clone() }];
        assert!(!w.dismissed(Some(&item), &items, start));
        assert!(!w.dismissed(None, &snoozed, later));

        // отзвонил своё, никто не подошёл
        assert!(!w.dismissed(Some(&item), &items, start));
        assert!(!w.dismissed(None, &items, start + crate::timers::RING_FOR));

        // таймер — не повод для сводки
        let timer = Item { kind: Kind::Timer, ..item.clone() };
        assert!(!w.dismissed(Some(&timer), &items, start));
        assert!(!w.dismissed(None, &items, later));
    }

    #[test]
    fn gates_and_locks_never_move_before_an_alarm() {
        let catalog: Vec<Value> = serde_json::from_value(json!([
            {"entity_id": "cover.yard", "attributes": {"device_class": "gate"}},
        ]))
        .unwrap();
        let devices = ["light.bed", "cover.blind", "cover.yard", "lock.door", "switch.garage", "climate.x"].map(String::from);
        assert_eq!(actions(&devices, &catalog), vec![
            json!({"entity_id": "light.bed", "action": "turn_on"}),
            json!({"entity_id": "cover.blind", "action": "open_cover"}),
        ]);
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn summary_retries_weather_and_reports_unavailability() {
        let dir = std::env::temp_dir().join(format!("jarvis-alarm-weather-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins/weather");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.json"), json!({
            "id": "weather", "name": "Погода", "version": "1", "kind": "lua", "category": "info",
            "main": "main.lua", "permissions": ["tools"],
        }).to_string()).unwrap();
        std::fs::write(plugin.join("main.lua"), r#"
            local calls = 0
            return {tools = {{name = "get_weather", description = "Погода",
                parameters = {type = "object"},
                handler = function(args)
                    calls = calls + 1
                    assert(args.day == "today")
                    if calls ~= 2 then error("нет ответа (таймаут)") end
                    return "Сейчас +2 градуса, без осадков."
                end
            }}}
        "#).unwrap();
        let host = crate::plugins::Host::new(dir.clone(), Default::default());
        assert_eq!(summary_weather(&host).await, None);
        host.load().await;
        assert_eq!(summary_weather(&host).await.as_deref(), Some("Сейчас +2 градуса, без осадков."));
        assert_eq!(summary_weather(&host).await.as_deref(), Some("Не удалось получить прогноз погоды."));
        host.stop_all().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn summary_tells_date_weather_and_todays_reminders() {
        let now: jiff::Zoned = "2026-12-22T07:00:00[Europe/Moscow]".parse().unwrap();
        let at = |s: &str| s.parse::<jiff::Zoned>().unwrap().timestamp().as_second();
        let reminder = |when: &str, label: &str| Item { kind: Kind::Reminder, fire_at: at(when), label: label.into(), ..Item::default() };
        let items = [
            reminder("2026-12-22T12:30:00[Europe/Moscow]", "Позвонить маме."),
            reminder("2026-12-23T09:00:00[Europe/Moscow]", "завтрашнее"),
            alarm("a", at("2026-12-22T09:00:00[Europe/Moscow]")),
        ];
        assert_eq!(summary(&now, &items, Some("Сейчас -5 градусов, снег")),
            "Доброе утро! Сейчас 07:00, вторник, 22 декабря. Сейчас -5 градусов, снег. Сегодня напомню: в 12:30 Позвонить маме.");
        assert_eq!(summary(&now, &[], None), "Доброе утро! Сейчас 07:00, вторник, 22 декабря.");
    }
}
