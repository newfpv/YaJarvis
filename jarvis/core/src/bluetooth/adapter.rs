//! BlueZ keeps controller power, discovery, pairing and connections separate.
//! Only a positive Powered=false reading confirms a successful power-off.
#[cfg(any(target_os = "linux", test))]
mod radio;

use super::{BtStatus, norm};
#[cfg(unix)]
use super::{dbus_prop_get_all, dbus_prop_set, is_source_mode};
use std::time::Duration;
#[cfg(any(unix, test))]
use std::time::Instant;
#[cfg(unix)]
use std::{process::Command, sync::Mutex};

pub(super) const IDLE: Duration = Duration::from_secs(120);
#[cfg(unix)]
static PAIRING: Mutex<Option<Instant>> = Mutex::new(None);

#[cfg(any(unix, test))]
pub(super) fn parse_properties(raw: &str) -> BtStatus {
    let mut st = BtStatus::default();
    let mut key = "";
    for line in raw.lines().map(str::trim) {
        if line.starts_with("object path ") || line.starts_with("string \"org.bluez.") {
            break;
        }
        if let Some(name) = line
            .strip_prefix("string \"")
            .and_then(|s| s.strip_suffix('"'))
        {
            key = name;
        } else if let Some(v) = line.strip_prefix("variant") {
            match (key, v.trim()) {
                ("Powered", b @ ("boolean true" | "boolean false")) => {
                    st.supported = true;
                    st.powered = b == "boolean true";
                }
                ("Discoverable", b) => st.discoverable = b == "boolean true",
                ("Pairable", b) => st.pairable = b == "boolean true",
                ("Alias" | "Name", name) if key == "Alias" || st.alias.is_empty() => {
                    if let Some(s) = name
                        .strip_prefix("string \"")
                        .and_then(|s| s.strip_suffix('"'))
                    {
                        st.alias = s.to_owned();
                    }
                }
                _ => {}
            }
            key = "";
        }
    }
    st
}

#[cfg(any(unix, test))]
pub(super) fn snapshot(raw: &str) -> BtStatus {
    let mut st = raw
        .split("object path \"/org/bluez/hci0\"")
        .skip(1)
        .filter_map(|s| {
            s.split("object path \"")
                .next()?
                .split_once("string \"org.bluez.Adapter1\"")
        })
        .map(|(_, props)| parse_properties(props))
        .find(|s| s.supported)
        .unwrap_or_default();
    st.devices = super::parse_managed_devices(raw);
    st.connections_known = st.supported;
    st.connected = st
        .devices
        .iter()
        .filter(|d| d.connected)
        .map(|d| d.name.clone())
        .collect();
    st
}

#[cfg(unix)]
pub(super) fn properties() -> BtStatus {
    dbus_prop_get_all()
        .as_deref()
        .map(parse_properties)
        .unwrap_or_default()
}

pub(super) fn status_words(normalized: &str) -> bool {
    let mut bluetooth = false;
    let mut status = false;
    for word in normalized.split_whitespace() {
        match word {
            "блютуз" | "блютус" | "bluetooth" | "блютузу" | "блютусу" | "блютуза" | "блютуса" => {
                bluetooth = true
            }
            "включен"
            | "выключен"
            | "отключен"
            | "подключен"
            | "подключено"
            | "подключены"
            | "активен"
            | "работает"
            | "состояние"
            | "статус"
            | "включил"
            | "отключил"
            | "выключил"
            | "виден" => status = true,
            "включи" | "выключи" | "подключи" | "отключи" | "открой" | "сделай" | "запусти"
            | "почему" | "зачем" | "как" | "если" => return false,
            _ => {}
        }
    }
    bluetooth && status
}

pub(crate) fn asks_status(text: &str) -> bool {
    status_words(
        &norm(text)
            .replace("блю туз", "блютуз")
            .replace("блю тус", "блютус"),
    )
}

fn describe(st: &BtStatus) -> String {
    if !st.supported {
        return "Не удалось проверить состояние Bluetooth.".into();
    }
    if !st.powered {
        return "Bluetooth выключен.".into();
    }
    let devices = if !st.connections_known {
        "Не удалось проверить подключённые устройства.".into()
    } else {
        match st.connected.len() {
            0 => "Подключённых устройств нет.".into(),
            1 => "Подключено одно устройство.".into(),
            n => format!("Подключено устройств — {n}."),
        }
    };
    let pairing = if st.discoverable && st.pairable {
        "Можно подключить новое устройство."
    } else if st.discoverable {
        "Колонка видна, но сопряжение закрыто."
    } else {
        "Колонка скрыта для поиска."
    };
    format!("Bluetooth включён. {devices} {pairing}")
}

pub(crate) async fn status_reply() -> String {
    tokio::task::spawn_blocking(|| describe(&super::status()))
        .await
        .unwrap_or_else(|_| describe(&BtStatus::default()))
}

#[cfg(unix)]
fn set_flag(name: &str, value: bool, fallback: &str) {
    if !dbus_prop_set(name, "boolean", if value { "true" } else { "false" }) {
        // bluetoothctl без выбора устройства работает с адаптером по умолчанию.
        // Когда их несколько, используем только адресный вызов BlueZ выше.
        #[cfg(target_os = "linux")]
        if std::fs::read_dir("/sys/class/bluetooth").is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.strip_prefix("hci").is_some_and(|id| id.parse::<u32>().is_ok() && id != "0")
            })
        }) { return; }
        use std::process::Stdio;
        let Ok(mut child) = Command::new("bluetoothctl")
            .args(["--timeout", "3", fallback, if value { "on" } else { "off" }])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        else { return };
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn power_on() -> bool {
    set_flag("Powered", true, "power");
    for attempt in 0..3 {
        if attempt != 0 { std::thread::sleep(Duration::from_millis(100)); }
        let st = properties();
        if st.supported && st.powered { return true; }
        if !st.supported { break; }
    }
    false
}

pub fn enable_pairing(alias: Option<&str>) -> Result<String, String> {
    #[cfg(unix)]
    {
        let mut opened = PAIRING.lock().unwrap();
        #[cfg(target_os = "linux")]
        if !power_on() && !radio::retry(std::path::Path::new("/sys/class/rfkill"), power_on) {
            return Err("Не удалось включить Bluetooth. Сопряжение не открыто.".into());
        }
        #[cfg(not(target_os = "linux"))]
        set_flag("Powered", true, "power");
        super::ensure_pairing_agent();
        if let Some(name) = alias.and_then(super::clean_name) {
            let _ = dbus_prop_set("Alias", "string", &name);
        }
        let seconds = IDLE.as_secs().to_string();
        // Some firmware accepts the switches but ignores the BlueZ timeouts.
        // The local deadline also covers a partial failure below.
        let _ = dbus_prop_set("PairableTimeout", "uint32", &seconds);
        let _ = dbus_prop_set("DiscoverableTimeout", "uint32", &seconds);
        *opened = Some(Instant::now());
        set_flag("Pairable", true, "pairable");
        set_flag("Discoverable", true, "discoverable");
        let st = properties();
        if !(st.supported && st.powered && st.pairable && st.discoverable) {
            return Err("Не удалось подтвердить открытие Bluetooth для сопряжения.".into());
        }
        Ok(if st.alias.is_empty() {
            "Bluetooth включён. Сопряжение открыто на 2 минуты.".into()
        } else {
            format!(
                "Bluetooth включён. Подключайтесь к «{}» в течение 2 минут.",
                st.alias
            )
        })
    }
    #[cfg(not(unix))]
    {
        let _ = alias;
        Err("Bluetooth управляется только на колонке.".into())
    }
}

#[cfg(any(unix, test))]
fn confirm_off(st: &BtStatus) -> Result<String, String> {
    if !st.supported {
        Err("Не удалось проверить, выключился ли Bluetooth.".into())
    } else if st.powered {
        Err("Bluetooth по-прежнему включён.".into())
    } else {
        Ok("Bluetooth выключен.".into())
    }
}

#[cfg(unix)]
fn power_off() -> Result<String, String> {
    let _ = dbus_prop_set("Discoverable", "boolean", "false");
    let _ = dbus_prop_set("Pairable", "boolean", "false");
    set_flag("Powered", false, "power");
    let mut st = properties();
    for _ in 0..3 {
        if st.supported && !st.powered {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        st = properties();
    }
    confirm_off(&st)
}

pub fn disable() -> Result<String, String> {
    #[cfg(unix)]
    {
        let mut opened = PAIRING.lock().unwrap();
        let result = power_off();
        if result.is_ok() {
            *opened = None;
        }
        result
    }
    #[cfg(not(unix))]
    Err("Bluetooth управляется только на колонке.".into())
}

#[cfg(any(unix, test))]
#[derive(Default)]
pub(super) struct IdleTimer(Option<Instant>);

#[cfg(any(unix, test))]
impl IdleTimer {
    // Count only consecutive observations of an idle standalone sink.
    // Renewing pairing starts a full new window even if already powered.
    pub(super) fn due(&mut self, now: Instant, idle: bool, opened: Option<Instant>) -> bool {
        if !idle {
            self.0 = None;
            return false;
        }
        let since = self.0.get_or_insert(now);
        if let Some(t) = opened {
            *since = (*since).max(t);
        }
        if now.saturating_duration_since(*since) < IDLE {
            return false;
        }
        *since = now;
        true
    }
}

#[cfg(any(unix, test))]
pub(super) fn idle(st: &BtStatus, has_player: bool) -> bool {
    st.supported && st.powered && st.connections_known && st.connected.is_empty() && !has_player
}

#[cfg(unix)]
pub(super) async fn check_idle(
    timer: &mut IdleTimer,
    eligible: bool,
    store: &crate::settings::Store,
) {
    let Ok(opened) = PAIRING.try_lock().map(|t| *t) else {
        return;
    };
    let shutdown = timer.due(Instant::now(), eligible, opened);
    let end_pairing = opened.is_some_and(|t| t.elapsed() >= IDLE);
    if !shutdown && !end_pairing {
        return;
    }
    let store = store.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let mut current = PAIRING.lock().unwrap();
        if *current != opened {
            return;
        }
        if end_pairing {
            // End discovery without disconnecting an already paired phone.
            set_flag("Discoverable", false, "discoverable");
            set_flag("Pairable", false, "pairable");
            *current = None;
        }
        if !shutdown || is_source_mode() || !store.with(|s| s.standalone_no_alice) {
            return;
        }
        // A phone can connect or the user can renew pairing while the timer fires.
        let Some(raw) = super::dbus(&["/", "org.freedesktop.DBus.ObjectManager.GetManagedObjects"])
        else {
            return;
        };
        if !idle(
            &snapshot(&raw),
            super::media::read_remote(&raw, None).is_some(),
        ) || is_source_mode()
        {
            return;
        }
        match power_off() {
            Ok(_) => {
                *current = None;
                log::info!("Bluetooth выключен после двух минут без подключённых устройств");
            }
            Err(err) => log::warn!("Bluetooth: {err}"),
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADAPTER: &str = r#"
        object path "/org/bluez/hci0"
        string "org.bluez.Adapter1"
            string "Name"
            variant string "Station"
            string "Alias"
            variant string "Колонка в большой комнате"
            string "Powered"
            variant boolean true
            string "Discoverable"
            variant boolean false
            string "Pairable"
            variant boolean false
    "#;
    const LINK: &str = r#"
        object path "/org/bluez/hci0/dev_00_01_02_03_04_05"
        string "org.bluez.Device1"
            string "Adapter"
            variant object path "/org/bluez/hci0"
            string "Alias"
            variant string "Телефон"
            string "Connected"
            variant boolean true
        string "org.bluez.MediaControl1"
            string "Connected"
            variant boolean false
    "#;

    #[test]
    fn hidden_is_not_off_and_unavailable_is_not_off() {
        let hidden = snapshot(ADAPTER);
        assert!(hidden.supported && hidden.powered && !hidden.discoverable);
        assert_eq!(hidden.alias, "Колонка в большой комнате");
        assert!(describe(&hidden).contains("включён"));
        assert!(describe(&hidden).contains("скрыта"));
        assert!(confirm_off(&hidden).is_err());
        let off = snapshot(&ADAPTER.replace("boolean true", "boolean false"));
        assert_eq!(confirm_off(&off), Ok(describe(&off)));
        let unknown = snapshot(&ADAPTER.replace("boolean true", "uint32 0"));
        assert!(!unknown.supported && !unknown.connections_known);
        assert!(confirm_off(&unknown).is_err());
        assert!(!describe(&unknown).contains("выключен"));
        let no_devices = parse_properties("string \"Powered\"\n variant boolean true");
        assert!(!idle(&no_devices, false));
        assert!(describe(&no_devices).contains("Не удалось"));
    }

    #[test]
    fn connected_device_without_a_media_player_keeps_radio_on() {
        for raw in [format!("{ADAPTER}{LINK}"), format!("{LINK}{ADAPTER}")] {
            let st = snapshot(&raw);
            assert_eq!(st.connected, ["Телефон"]);
            assert!(!idle(&st, false));
            assert!(describe(&st).contains("одно устройство"));
            assert!(!describe(&st).contains("Телефон"));
        }
        assert!(!idle(&snapshot(ADAPTER), true));
        assert!(idle(&snapshot(ADAPTER), false));
    }

    #[test]
    fn idle_poweroff_requires_two_full_minutes_after_last_connection_or_pair_request() {
        let mut timer = IdleTimer::default();
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        assert!(!timer.due(t, true, None));
        assert!(!timer.due(at(119), true, None));
        assert!(!timer.due(at(120), true, Some(at(119))));
        assert!(!timer.due(at(238), true, Some(at(119))));
        assert!(timer.due(at(239), true, Some(at(119))));
        assert!(!timer.due(at(240), true, None));
        // A live device, a role change or an unknown snapshot cancels the elapsed idle time.
        assert!(!timer.due(at(359), false, None));
        assert!(!timer.due(at(500), true, None));
        assert!(!timer.due(at(619), true, None));
        assert!(timer.due(at(620), true, None));
    }

    #[test]
    fn status_questions_never_change_power_or_pairing() {
        for q in [
            "Включён ли Bluetooth?",
            "Джарвис, блютуз включен?",
            "Ты выключил блю туз?",
            "Статус блютуса",
            "Что подключено по Bluetooth?",
            "Блютуз выключен",
        ] {
            assert!(asks_status(q), "{q}");
            assert_eq!(super::super::parse_bt_command(q), None, "{q}");
        }
        for cmd in [
            "включи блютуз",
            "выключи блютуз",
            "как подключить телефон по bluetooth",
            "пауза по блютузу",
            "статус таймера",
        ] {
            assert!(!asks_status(cmd), "{cmd}");
        }
    }
}
