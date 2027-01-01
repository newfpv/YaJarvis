//! Guarded saved-profile management. Never handles credentials from the web panel.
use crate::wifi;
#[path = "wifi_add.rs"]
mod add;
pub(crate) use add::{AddRequest, add_supported};
#[path = "wifi_policy.rs"]
mod policy;
pub(crate) use policy::{PolicyRequest, PolicyView, policy_view, reconcile_policy};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub status: wifi::WifiStatus,
    pub networks: Vec<wifi::SavedNetwork>,
    interface_ip: Option<String>,
}
impl Snapshot {
    pub(crate) fn revision(&self) -> String {
        let mut networks = self.networks.clone();
        networks.sort_by_key(|n| n.id);
        let data =
            serde_json::to_vec(&(self.status.id, networks)).expect("serializable network snapshot");
        format!("{:x}", Sha256::digest(data))
    }
    fn current(&self) -> Result<u32, String> {
        let id = self.status.id.ok_or("Текущая сеть неизвестна")?;
        let mut ids = std::collections::BTreeSet::new();
        let bssid_parts: Vec<_> = self.status.bssid.split(':').collect();
        let valid_bssid = bssid_parts.len() == 6
            && bssid_parts
                .iter()
                .all(|p| p.len() == 2 && p.bytes().all(|c| c.is_ascii_hexdigit()));
        if !self.status.connected
            || !valid_bssid
            || self.networks.iter().filter(|n| n.current).count() != 1
            || !self.networks.iter().any(|n| {
                n.id == id
                    && n.current
                    && !n.disabled
                    && n.ssid == self.status.ssid
                    && (n.bssid == "any" || n.bssid == self.status.bssid)
            })
            || self.networks.iter().any(|n| !ids.insert(n.id))
        {
            return Err("Текущая сеть неизвестна".into());
        }
        Ok(id)
    }
    fn ready(&self, id: u32) -> bool {
        self.current() == Ok(id) && wifi::parse_usable_sta_ipv4(&self.status.ip).is_some()
    }
}

pub(crate) fn snapshot() -> Result<Snapshot, String> {
    if !cfg!(target_os = "linux") {
        return Err("Настройка сохранённых сетей не поддерживается".into());
    }
    let mut status = wifi::manager_status()?;
    let interface_ip = wifi::manager_interface_ipv4()?;
    status.ip = if status.connected {
        interface_ip.clone().unwrap_or_default()
    } else {
        String::new()
    };
    Ok(Snapshot {
        status,
        networks: wifi::manager_list_networks()?,
        interface_ip,
    })
}

#[derive(Clone, Debug)]
struct Selection {
    previous: u32,
    target: u32,
}
fn check_revision(s: &Snapshot, revision: &str) -> Result<(), String> {
    if revision != s.revision() {
        return Err("Список сетей изменился. Обновите его.".into());
    }
    Ok(())
}
fn prepare_select(s: &Snapshot, revision: &str, id: u32) -> Result<Selection, String> {
    check_revision(s, revision)?;
    let previous = s.current()?;
    if !s.ready(previous) {
        return Err("Нет подтверждённого адреса текущей сети".into());
    }
    if !s.networks.iter().any(|n| n.id == id) {
        return Err("Сеть больше не сохранена".into());
    }
    Ok(Selection {
        previous,
        target: id,
    })
}
fn prepare_forget(s: &Snapshot, revision: &str, id: u32, confirm: bool) -> Result<(), String> {
    check_revision(s, revision)?;
    if !confirm {
        return Err("Подтвердите удаление сети".into());
    }
    let current = s.current()?;
    if !s.ready(current)
        || id == current
        || s.networks.len() < 2
        || !s.networks.iter().any(|n| n.id == id)
    {
        return Err("Нельзя забыть текущую или последнюю сеть".into());
    }
    Ok(())
}
fn flag_changes(
    original: &Snapshot,
    now: &Snapshot,
    current: u32,
) -> Result<Vec<(u32, bool)>, String> {
    if original.networks.len() != now.networks.len() {
        return Err("Список сетей изменился".into());
    }
    let mut result = vec![];
    for old in &original.networks {
        let row = now
            .networks
            .iter()
            .find(|n| n.id == old.id)
            .ok_or("Список сетей изменился")?;
        if row.ssid != old.ssid || row.bssid != old.bssid {
            return Err("Список сетей изменился".into());
        }
        let disabled = old.disabled && old.id != current;
        if row.disabled != disabled {
            result.push((old.id, disabled));
        }
    }
    Ok(result)
}
trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&mut self, duration: Duration);
}
struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration)
    }
}
trait Backend {
    fn snapshot(&mut self) -> Result<Snapshot, String>;
    fn select(&mut self, id: u32) -> Result<(), String>;
    fn flag(&mut self, id: u32, disabled: bool) -> Result<(), String>;
}
struct Real;
fn command(args: &[&str]) -> Result<(), String> {
    let answer = wifi::run_wpa(args)?;
    if answer.trim() == "OK" {
        Ok(())
    } else {
        Err("Команда Wi-Fi не выполнена".into())
    }
}
impl Backend for Real {
    fn snapshot(&mut self) -> Result<Snapshot, String> {
        snapshot()
    }
    fn select(&mut self, id: u32) -> Result<(), String> {
        command(&["select_network", &id.to_string()])
    }
    fn flag(&mut self, id: u32, disabled: bool) -> Result<(), String> {
        if disabled {
            command(&["disable_network", &id.to_string()])
        } else {
            command(&["enable_network", &id.to_string(), "no-connect"])
        }
    }
}
fn restore_flags(
    b: &mut impl Backend,
    original: &Snapshot,
    current: u32,
) -> Result<Snapshot, String> {
    for (id, disabled) in flag_changes(original, &b.snapshot()?, current)? {
        b.flag(id, disabled)?;
    }
    let after = b.snapshot()?;
    if !flag_changes(original, &after, current)?.is_empty() {
        return Err("Не восстановились параметры сохранённых сетей".into());
    }
    Ok(after)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Connecting,
    AwaitingConfirmation,
    Confirmed,
    RollingBack,
    RolledBack,
    Failed,
}
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Operation {
    pub id: u64,
    pub kind: &'static str,
    pub target_id: Option<u32>,
    pub target_ssid: String,
    pub phase: Phase,
    pub ip: String,
    pub remaining_seconds: u32,
    pub error: String,
}
#[derive(Debug, PartialEq, Eq)]
enum Confirmation {
    Accept,
    Cancel,
    Wait,
    Expired,
}
struct Pending {
    operation: Operation,
    deadline: Option<Instant>,
    decision: Option<bool>,
}
#[derive(Default)]
pub(crate) struct Manager {
    pending: Mutex<Option<Pending>>,
    next: std::sync::atomic::AtomicU64,
}
impl Manager {
    pub fn operation(&self) -> Option<Operation> {
        let state = self.pending.lock().unwrap();
        state.as_ref().map(|p| {
            let mut out = p.operation.clone();
            out.remaining_seconds = p
                .deadline
                .map(|d| d.saturating_duration_since(Instant::now()).as_secs() as u32)
                .unwrap_or(0);
            out
        })
    }
    pub fn begin(&self, original: &Snapshot, revision: &str, id: u32) -> Result<Operation, String> {
        let mut state = self.pending.lock().unwrap();
        if state.as_ref().is_some_and(|p| {
            matches!(
                p.operation.phase,
                Phase::Connecting | Phase::AwaitingConfirmation | Phase::RollingBack
            )
        }) {
            return Err("Уже выполняется операция Wi-Fi".into());
        }
        let selected = prepare_select(original, revision, id)?;
        let phase = if selected.previous == id {
            Phase::Confirmed
        } else {
            Phase::Connecting
        };
        let op = Operation {
            id: self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
            kind: "select",
            target_id: Some(selected.target),
            target_ssid: original
                .networks
                .iter()
                .find(|n| n.id == id)
                .unwrap()
                .ssid
                .clone(),
            phase,
            ip: if phase == Phase::Confirmed {
                original.status.ip.clone()
            } else {
                String::new()
            },
            remaining_seconds: 0,
            error: String::new(),
        };
        *state = Some(Pending {
            operation: op.clone(),
            deadline: None,
            decision: None,
        });
        Ok(op)
    }
    pub fn decide(&self, id: u64, confirm: bool) -> Result<Operation, String> {
        let mut state = self.pending.lock().unwrap();
        let p = state
            .as_mut()
            .filter(|p| p.operation.id == id)
            .ok_or("Операция Wi-Fi уже закончилась")?;
        if p.decision.is_some()
            || (confirm
                && (p.operation.phase != Phase::AwaitingConfirmation
                    || p.deadline.is_none_or(|d| Instant::now() >= d)))
            || (!confirm
                && !matches!(
                    p.operation.phase,
                    Phase::Connecting | Phase::AwaitingConfirmation
                ))
        {
            return Err("Операция Wi-Fi уже закончилась или недоступна для подтверждения".into());
        }
        p.decision = Some(confirm);
        Ok(p.operation.clone())
    }
    fn decision(&self) -> Option<bool> {
        self.pending
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|p| p.decision)
    }
    fn confirmation_step(&self, now: Instant) -> Confirmation {
        let mut state = self.pending.lock().unwrap();
        let p = state.as_mut().expect("reserved operation");
        match p.decision {
            Some(true) => Confirmation::Accept,
            Some(false) => Confirmation::Cancel,
            None if p.deadline.is_none_or(|d| now >= d) => {
                // Serialize expiry with the HTTP decision. Once expired no later confirmation is admitted.
                p.operation.phase = Phase::RollingBack;
                p.deadline = None;
                Confirmation::Expired
            }
            None => Confirmation::Wait,
        }
    }
    fn update(&self, phase: Phase, ip: String, error: String, deadline: Option<Instant>) {
        let mut state = self.pending.lock().unwrap();
        let p = state.as_mut().expect("reserved operation");
        p.operation.phase = phase;
        p.operation.ip = ip;
        p.operation.error = error;
        p.deadline = deadline;
    }
    // Runs only in the blocking worker while the shared operation reservation is held.
    pub fn run(&self, original: Snapshot, target: u32, network_changed: impl FnMut(&str)) {
        self.run_with(
            original,
            target,
            &mut Real,
            &mut SystemClock,
            network_changed,
        );
    }
    fn run_with(
        &self,
        original: Snapshot,
        target: u32,
        b: &mut impl Backend,
        clock: &mut impl Clock,
        mut network_changed: impl FnMut(&str),
    ) {
        if self
            .operation()
            .is_none_or(|op| op.phase != Phase::Connecting)
        {
            return;
        }
        let previous = match original.current() {
            Ok(id) => id,
            Err(e) => {
                self.update(Phase::Failed, String::new(), e, None);
                return;
            }
        };
        clock.sleep(Duration::from_millis(500));
        if self.decision() == Some(false) {
            self.update(
                Phase::RolledBack,
                original.status.ip,
                "Отменено".into(),
                None,
            );
            return;
        }
        if !b
            .snapshot()
            .is_ok_and(|s| s.revision() == original.revision() && s.ready(previous))
        {
            self.update(
                Phase::Failed,
                String::new(),
                "Список сетей изменился".into(),
                None,
            );
            return;
        }
        let result = (|| -> Result<(), String> {
            b.select(target)?;
            let deadline = clock.now() + Duration::from_secs(45);
            let mut initial_flags_restored = false;
            let mut saw_address_absent = false;
            let mut accepted_address = false;
            while clock.now() < deadline {
                if self.decision() == Some(false) {
                    return Err("Отменено".into());
                }
                if let Ok(now) = b.snapshot() {
                    saw_address_absent |= now.interface_ip.is_none();
                    if now.current() == Ok(target) && !initial_flags_restored {
                        restore_flags(b, &original, target)?;
                        initial_flags_restored = true;
                    }
                    if now.ready(target)
                        && (now.interface_ip != original.interface_ip || saw_address_absent)
                    {
                        // A retained address alone does not establish a fresh lease, even in the same subnet.
                        accepted_address = true;
                        break;
                    }
                }
                clock.sleep(Duration::from_millis(500));
            }
            let actual = b.snapshot()?;
            if !accepted_address || !actual.ready(target) {
                return Err("Новая сеть не получила адрес".into());
            }
            let now = restore_flags(b, &original, target)?;
            if !now.ready(target)
                || (now.interface_ip == original.interface_ip && !saw_address_absent)
            {
                return Err("Не подтверждён новый адрес сети".into());
            }
            // Never commit automatically on an address; authenticated confirmation is mandatory.
            let deadline = clock.now() + Duration::from_secs(75);
            self.update(
                Phase::AwaitingConfirmation,
                now.status.ip.clone(),
                String::new(),
                Some(deadline),
            );
            network_changed(&now.status.ip);
            loop {
                match self.confirmation_step(clock.now()) {
                    Confirmation::Cancel => return Err("Отменено".into()),
                    Confirmation::Accept => {
                        let confirmed = b.snapshot()?;
                        if !confirmed.ready(target)
                            || (confirmed.interface_ip == original.interface_ip
                                && !saw_address_absent)
                            || !flag_changes(&original, &confirmed, target)?.is_empty()
                        {
                            return Err("Соединение с новой сетью потеряно".into());
                        }
                        self.update(Phase::Confirmed, confirmed.status.ip, String::new(), None);
                        return Ok(());
                    }
                    Confirmation::Expired => break,
                    Confirmation::Wait => {}
                }
                clock.sleep(Duration::from_millis(250));
            }
            Err("Нет подтверждения новой сети".into())
        })();
        if let Err(error) = result {
            self.update(Phase::RollingBack, String::new(), error.clone(), None);
            let rolled = (|| -> Result<String, String> {
                // Never reselect an id after the runtime roster was replaced or reused externally.
                let before = b.snapshot()?;
                flag_changes(&original, &before, previous)?;
                let rollback_ip = before.interface_ip;
                let mut saw_address_absent = rollback_ip.is_none();
                if let Err(e) = b.select(previous) {
                    if let Ok(now) = b.snapshot() {
                        let preserve = now.current().unwrap_or(previous);
                        let _ = restore_flags(b, &original, preserve);
                    }
                    return Err(e);
                }
                let deadline = clock.now() + Duration::from_secs(30);
                while clock.now() < deadline {
                    if let Ok(now) = b.snapshot() {
                        saw_address_absent |= now.interface_ip.is_none();
                        if now.current() == Ok(previous) {
                            let after = restore_flags(b, &original, previous)?;
                            saw_address_absent |= after.interface_ip.is_none();
                            if after.ready(previous)
                                && (after.interface_ip != rollback_ip || saw_address_absent)
                            {
                                return Ok(after.status.ip);
                            }
                        }
                    }
                    clock.sleep(Duration::from_millis(500));
                }
                // Restore original fallback flags even if old AP itself is unavailable.
                if let Ok(now) = b.snapshot() {
                    let preserve = now.current().unwrap_or(previous);
                    let _ = restore_flags(b, &original, preserve);
                }
                Err("Не удалось восстановить прежнее подключение".into())
            })();
            match rolled {
                Ok(ip) => {
                    network_changed(&ip);
                    self.update(Phase::RolledBack, ip, error, None)
                }
                Err(e) => self.update(Phase::Failed, String::new(), format!("{error}. {e}"), None),
            }
        }
    }
}

// A persistent save rewrites every live profile, not just the one being removed.
// A mismatch (including an unrelated temporarily disabled network) must fail closed.
fn config_flags(raw: &str) -> Result<std::collections::BTreeMap<(String, String), bool>, String> {
    let mut result = std::collections::BTreeMap::new();
    let mut block: Option<(Option<String>, String, bool)> = None;
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with("network=") && t.ends_with('{') {
            if block.is_some() {
                return Err("Неподдерживаемый формат сохранённых сетей".into());
            }
            block = Some((None, "any".into(), false));
            continue;
        }
        if t == "}" {
            if let Some((ssid, bssid, disabled)) = block.take() {
                let ssid = ssid.ok_or("Неподдерживаемый формат сохранённых сетей")?;
                if result.insert((ssid, bssid), disabled).is_some() {
                    return Err("Сохранённые профили неоднозначны".into());
                }
            }
            continue;
        }
        let Some((ssid, bssid, disabled)) = block.as_mut() else {
            continue;
        };
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "ssid" => {
                let value =
                    if let Some(inner) = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
                        if inner.contains('\\') || inner.contains('"') {
                            return Err("Неподдерживаемый формат SSID".into());
                        }
                        inner.to_string()
                    } else {
                        if v.len() % 2 != 0 {
                            return Err("Неподдерживаемый формат SSID".into());
                        }
                        let bytes = (0..v.len())
                            .step_by(2)
                            .map(|i| v.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()))
                            .collect::<Option<Vec<_>>>()
                            .ok_or("Неподдерживаемый формат SSID")?;
                        String::from_utf8(bytes).map_err(|_| "Неподдерживаемый формат SSID")?
                    };
                *ssid = Some(value);
            }
            "bssid" => *bssid = v.to_ascii_lowercase(),
            "disabled" => {
                *disabled = match v {
                    "0" => false,
                    "1" => true,
                    _ => return Err("Неподдерживаемый формат сохранённых сетей".into()),
                }
            }
            _ => {}
        }
    }
    if block.is_some() {
        return Err("Неподдерживаемый формат сохранённых сетей".into());
    }
    Ok(result)
}
fn config_matches(raw: &str, s: &Snapshot) -> bool {
    let mut runtime = std::collections::BTreeMap::new();
    for n in &s.networks {
        if runtime
            .insert((n.ssid.clone(), n.bssid.clone()), n.disabled)
            .is_some()
        {
            return false;
        }
    }
    config_flags(raw).is_ok_and(|flags| flags == runtime)
}
pub(crate) fn forget(id: u32, revision: &str, confirm: bool) -> Result<(), String> {
    let before = snapshot()?;
    prepare_forget(&before, revision, id, confirm)?;
    let path = wifi::detect_wpa_conf_path();
    let saved = add::read_config(&path)?;
    if !config_matches(&saved, &before) || !add::valid_semantic_config(&saved) {
        return Err(
            "Текущие параметры Wi-Fi отличаются от сохранённых. Не удалось безопасно забыть сеть."
                .into(),
        );
    }
    // Recheck identity immediately before removal. No arbitrary text reaches the command.
    let now = snapshot()?;
    prepare_forget(&now, revision, id, confirm)?;
    let current = now.current()?;
    let removed = now
        .networks
        .iter()
        .find(|n| n.id == id)
        .ok_or("Сеть больше не сохранена")?
        .clone();
    if add::read_config(&path)? != saved {
        return Err("Сохранённые сети изменились".into());
    }
    command(&["remove_network", &id.to_string()])?;
    let expected: Vec<_> = now
        .networks
        .iter()
        .filter(|n| n.id != id)
        .cloned()
        .collect();
    let after = snapshot()?;
    if !after.ready(current) || after.networks != expected {
        return Err("Состояние сетей изменилось; удаление не сохранено".into());
    }
    if add::read_config(&path)? != saved {
        return Err("Сохранённые сети изменились; удаление не сохранено".into());
    }
    persist_verified_forget(
        &saved,
        &after,
        &removed,
        || command(&["save_config"]),
        || add::read_config(&path),
        |raw| wifi::write_wpa_supplicant_conf(&path, raw),
    )
}
fn persist_verified_forget(
    saved: &str,
    after: &Snapshot,
    removed: &wifi::SavedNetwork,
    save: impl FnOnce() -> Result<(), String>,
    read: impl FnOnce() -> Result<String, String>,
    restore: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    let persistent = save().is_ok()
        && read().is_ok_and(|raw| {
            config_matches(&raw, after) && add::verify_saved_forget(saved, &raw, removed)
        });
    if persistent {
        return Ok(());
    }
    // Save may fail after modifying the file. Restore exact old private bytes; don't restart Wi-Fi.
    let restored = restore(saved).is_ok();
    Err(if restored {
        "Не удалось сохранить удаление. Старые настройки сохранены на диске."
    } else {
        "Не удалось подтвердить сохранение удаления; проверьте настройки Wi-Fi."
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn snap() -> Snapshot {
        let status = wifi::WifiStatus {
            supported: true,
            connected: true,
            id: Some(3),
            ssid: "Дом".into(),
            bssid: "00:11:22:33:44:55".into(),
            ip: "192.168.10.2".into(),
            state: "COMPLETED".into(),
        };
        let networks = vec![
            wifi::SavedNetwork {
                id: 3,
                ssid: "Дом".into(),
                bssid: "any".into(),
                current: true,
                disabled: false,
            },
            wifi::SavedNetwork {
                id: 7,
                ssid: "Дом".into(),
                bssid: "00:aa:bb:cc:dd:ee".into(),
                current: false,
                disabled: true,
            },
            wifi::SavedNetwork {
                id: 9,
                ssid: "Резерв".into(),
                bssid: "any".into(),
                current: false,
                disabled: false,
            },
        ];
        Snapshot {
            status,
            networks,
            interface_ip: Some("192.168.10.2".into()),
        }
    }

    #[test]
    fn identity_revision_and_current_guard_are_not_ssid_only() {
        let original = snap();
        let rev = original.revision();
        let target = prepare_select(&original, &rev, 7).unwrap();
        assert_eq!((target.previous, target.target), (3, 7));
        assert!(prepare_select(&original, "old", 7).is_err());
        assert!(prepare_select(&original, &rev, 99).is_err());
        let mut changed = original.clone();
        changed.networks[1].bssid = "00:aa:bb:cc:dd:ff".into();
        assert_ne!(rev, changed.revision());
        let mut unknown = original.clone();
        unknown.status.id = None;
        assert!(prepare_select(&unknown, &unknown.revision(), 7).is_err());
        assert!(prepare_forget(&original, &rev, 3, true).is_err());
        assert!(prepare_forget(&original, &rev, 7, false).is_err());
        assert!(prepare_forget(&original, &rev, 7, true).is_ok());
    }

    #[test]
    fn restoring_flags_does_not_enable_originally_disabled_other_profiles() {
        let original = snap();
        let mut after = original.clone();
        after.status.id = Some(7);
        for n in &mut after.networks {
            n.current = n.id == 7;
            n.disabled = n.id != 7;
        }
        assert_eq!(
            flag_changes(&original, &after, 7).unwrap(),
            vec![(3, false), (9, false)]
        );
        after.networks[1].bssid = "other".into();
        assert!(flag_changes(&original, &after, 7).is_err());
        // Rollback restores the temporary disabled target too.
        let mut rollback = original.clone();
        rollback.networks[1].disabled = false;
        assert_eq!(
            flag_changes(&original, &rollback, 3).unwrap(),
            vec![(7, true)]
        );
    }

    struct FakeClock(Instant);
    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.0
        }
        fn sleep(&mut self, duration: Duration) {
            self.0 += duration;
        }
    }
    struct Fake {
        now: Snapshot,
        commands: Vec<String>,
        no_target_ip: bool,
        refuse_flag: bool,
        same_ip: bool,
        gap: bool,
        pending_gap: bool,
        stale_rollback: bool,
        external_replacement: std::rc::Rc<std::cell::Cell<bool>>,
    }
    impl Fake {
        fn new() -> Self {
            Self {
                now: snap(),
                commands: vec![],
                no_target_ip: false,
                refuse_flag: false,
                same_ip: false,
                gap: false,
                pending_gap: false,
                stale_rollback: false,
                external_replacement: Default::default(),
            }
        }
    }
    impl Backend for Fake {
        fn snapshot(&mut self) -> Result<Snapshot, String> {
            let mut snapshot = self.now.clone();
            if self.external_replacement.get() {
                snapshot.networks[0].ssid = "reused id".into();
            }
            if self.pending_gap {
                self.pending_gap = false;
                snapshot.interface_ip = None;
                snapshot.status.ip.clear();
            }
            Ok(snapshot)
        }
        fn select(&mut self, id: u32) -> Result<(), String> {
            self.commands.push(format!("select {id}"));
            let target = self
                .now
                .networks
                .iter()
                .find(|n| n.id == id)
                .unwrap()
                .clone();
            self.now.status.id = Some(id);
            self.now.status.ssid = target.ssid;
            self.now.status.bssid = if target.bssid == "any" {
                "00:11:22:33:44:55".into()
            } else {
                target.bssid
            };
            let old_ip = self.now.status.ip.clone();
            self.now.status.ip = if id == 3 && self.stale_rollback {
                old_ip
            } else if id == 3 || self.same_ip {
                "192.168.10.2".into()
            } else if self.no_target_ip {
                String::new()
            } else {
                "192.168.20.2".into()
            };
            self.pending_gap = self.gap && id == 7;
            self.now.interface_ip = if self.now.status.ip.is_empty() {
                None
            } else {
                Some(self.now.status.ip.clone())
            };
            for n in &mut self.now.networks {
                n.current = n.id == id;
                n.disabled = n.id != id;
            }
            Ok(())
        }
        fn flag(&mut self, id: u32, disabled: bool) -> Result<(), String> {
            self.commands.push(format!(
                "{} {id}",
                if disabled {
                    "disable"
                } else {
                    "enable no-connect"
                }
            ));
            if self.refuse_flag {
                return Err("test flag refused".into());
            }
            self.now
                .networks
                .iter_mut()
                .find(|n| n.id == id)
                .unwrap()
                .disabled = disabled;
            Ok(())
        }
    }

    #[test]
    fn confirmed_switch_is_runtime_only_and_restores_exact_other_flags() {
        let manager = Manager::default();
        let original = snap();
        let op = manager.begin(&original, &original.revision(), 7).unwrap();
        assert!(manager.decide(op.id, true).is_err());
        assert!(manager.begin(&original, &original.revision(), 9).is_err());
        let mut b = Fake::new();
        let mut clock = FakeClock(Instant::now());
        manager.run_with(original.clone(), 7, &mut b, &mut clock, |ip| {
            assert_eq!(ip, "192.168.20.2");
            assert_eq!(
                manager.operation().unwrap().phase,
                Phase::AwaitingConfirmation
            );
            assert!(manager.decide(op.id + 1, true).is_err());
            manager.decide(op.id, true).unwrap();
            assert!(manager.decide(op.id, true).is_err());
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::Confirmed);
        assert_eq!(
            b.commands,
            ["select 7", "enable no-connect 3", "enable no-connect 9"]
        );
        assert!(flag_changes(&original, &b.now, 7).unwrap().is_empty());
    }

    #[test]
    fn timeout_or_unusable_address_rolls_back_without_save_or_enable_all() {
        for no_target_ip in [false, true] {
            let manager = Manager::default();
            let original = snap();
            manager.begin(&original, &original.revision(), 7).unwrap();
            let mut b = Fake::new();
            b.no_target_ip = no_target_ip;
            let mut clock = FakeClock(Instant::now());
            manager.run_with(original.clone(), 7, &mut b, &mut clock, |_| {});
            assert_eq!(manager.operation().unwrap().phase, Phase::RolledBack);
            assert_eq!(b.now.current(), Ok(3));
            assert_eq!(b.now.networks, original.networks);
            assert_eq!(
                b.commands,
                [
                    "select 7",
                    "enable no-connect 3",
                    "enable no-connect 9",
                    "select 3",
                    "enable no-connect 9"
                ]
            );
        }
    }
    #[test]
    fn persistent_forget_rejects_runtime_policy_mismatch_and_ambiguous_config() {
        let original = snap();
        let saved = "network={\nssid=\"Дом\"\n}\nnetwork={\nssid=\"Дом\"\nbssid=00:aa:bb:cc:dd:ee\ndisabled=1\n}\nnetwork={\nssid=\"Резерв\"\n}\n";
        assert!(config_matches(saved, &original));
        let mut temporary = original.clone();
        temporary.networks[1].disabled = false;
        assert!(!config_matches(saved, &temporary));
        assert!(!config_matches(
            &format!("{saved}network={{\nssid=\"Дом\"\n}}\n"),
            &original
        ));
        assert!(config_flags("network={\nssid=00bad1\n}").is_err());
    }
    #[test]
    fn forget_save_false_ok_changed_unrelated_fields_restores_exact_original() {
        let before = snap();
        let removed = before.networks[1].clone();
        let mut after = before.clone();
        after.networks.remove(1);
        let old = "network={\nssid=\"Дом\"\npriority=5\n}\nnetwork={\nssid=\"Дом\"\nbssid=00:aa:bb:cc:dd:ee\ndisabled=1\n}\nnetwork={\nssid=\"Резерв\"\n}\n";
        let correct = "network={\nssid=\"Дом\"\npriority=5\n}\nnetwork={\nssid=\"Резерв\"\n}\n";
        assert!(
            persist_verified_forget(
                old,
                &after,
                &removed,
                || Ok(()),
                || Ok(correct.into()),
                |_| panic!("no restore on valid save")
            )
            .is_ok()
        );
        let mut restored = None;
        assert!(
            persist_verified_forget(
                old,
                &after,
                &removed,
                || Ok(()),
                || Ok(correct.replace("priority=5", "priority=7")),
                |raw| {
                    restored = Some(raw.to_owned());
                    Ok(())
                }
            )
            .is_err()
        );
        assert_eq!(restored.as_deref(), Some(old));
    }
    #[test]
    fn same_address_requires_real_transition() {
        for gap in [false, true] {
            let manager = Manager::default();
            let original = snap();
            let op = manager.begin(&original, &original.revision(), 7).unwrap();
            let mut b = Fake::new();
            b.same_ip = true;
            b.gap = gap;
            let mut clock = FakeClock(Instant::now());
            let mut callbacks = 0;
            manager.run_with(original, 7, &mut b, &mut clock, |ip| {
                callbacks += 1;
                assert_eq!(ip, "192.168.10.2");
                manager.decide(op.id, true).unwrap();
            });
            assert_eq!(
                manager.operation().unwrap().phase,
                if gap { Phase::Confirmed } else { Phase::Failed }
            );
            assert_eq!(callbacks, usize::from(gap));
        }
    }
    #[test]
    fn rollback_does_not_accept_stale_new_lease_or_reused_id() {
        let manager = Manager::default();
        let original = snap();
        let op = manager.begin(&original, &original.revision(), 7).unwrap();
        let mut b = Fake::new();
        b.stale_rollback = true;
        let mut clock = FakeClock(Instant::now());
        let mut callbacks = 0;
        manager.run_with(original.clone(), 7, &mut b, &mut clock, |ip| {
            callbacks += 1;
            assert_eq!(ip, "192.168.20.2");
            manager.decide(op.id, false).unwrap();
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::Failed);
        assert_eq!(callbacks, 1);
        assert_eq!(b.now.networks, original.networks);
        let manager = Manager::default();
        let op = manager.begin(&original, &original.revision(), 7).unwrap();
        let mut b = Fake::new();
        let replacement = b.external_replacement.clone();
        let mut clock = FakeClock(Instant::now());
        manager.run_with(original.clone(), 7, &mut b, &mut clock, |_| {
            replacement.set(true);
            manager.decide(op.id, false).unwrap();
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::Failed);
        assert!(!b.commands.iter().any(|c| c == "select 3"));
        let mut changed = original.clone();
        changed.status.bssid.clear();
        assert!(changed.current().is_err());
    }
    #[test]
    fn confirmation_expiry_and_decision_are_serialized() {
        for confirm in [false, true] {
            let manager = Manager::default();
            let s = snap();
            let op = manager.begin(&s, &s.revision(), 7).unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            manager.update(
                Phase::AwaitingConfirmation,
                "192.168.20.2".into(),
                String::new(),
                Some(deadline),
            );
            if confirm {
                manager.decide(op.id, true).unwrap();
            }
            assert_eq!(
                manager.confirmation_step(deadline + Duration::from_secs(1)),
                if confirm {
                    Confirmation::Accept
                } else {
                    Confirmation::Expired
                }
            );
            assert!(manager.decide(op.id, true).is_err());
        }
    }
}
