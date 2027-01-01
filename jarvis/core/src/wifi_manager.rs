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
    snapshot_with_blank(false)
}
fn snapshot_with_blank(allow_blank: bool) -> Result<Snapshot, String> {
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
        networks: if allow_blank {
            wifi::manager_list_networks_allow_blank()?
        } else {
            wifi::manager_list_networks()?
        },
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
// A transient read failure must not spend the entire rollback opportunity. A successful
// observation is returned immediately; callers validate identity once and never retry drift.
fn rollback_snapshot(
    b: &mut impl Backend,
    clock: &mut impl Clock,
    deadline: Instant,
) -> Result<Snapshot, String> {
    // One bounded read is still useful for safe cleanup even if a previous command
    // consumed the budget. Only transient failures are retried while time remains.
    loop {
        if let Ok(now) = b.snapshot() {
            return Ok(now);
        }
        if clock.now() >= deadline {
            return Err("Не удалось прочитать сети для безопасного отката".into());
        }
        clock.sleep(Duration::from_millis(500));
    }
}
fn stable_snapshot(expected: &Snapshot, now: &Snapshot) -> bool {
    expected.current().is_ok_and(|id| now.ready(id))
        && expected.revision() == now.revision()
        && expected.status.bssid == now.status.bssid
        && expected.interface_ip == now.interface_ip
}
trait ConfigBackend {
    fn config(&mut self) -> Result<String, String>;
    fn save(&mut self) -> Result<(), String>;
    fn restore_config(&mut self, raw: &str) -> Result<(), String>;
}
struct FileConfig {
    path: std::path::PathBuf,
}
impl FileConfig {
    fn current() -> Self {
        Self {
            path: wifi::detect_wpa_conf_path(),
        }
    }
}
impl ConfigBackend for FileConfig {
    fn config(&mut self) -> Result<String, String> {
        add::read_config(&self.path)
    }
    fn save(&mut self) -> Result<(), String> {
        command(&["save_config"])
    }
    fn restore_config(&mut self, raw: &str) -> Result<(), String> {
        wifi::write_wpa_supplicant_conf(&self.path, raw)
    }
}
struct SaveObservation {
    bytes: Option<String>,
    owned: bool,
    verified: bool,
}
impl SaveObservation {
    fn matches(&self, b: &mut impl ConfigBackend) -> bool {
        self.bytes
            .as_ref()
            .is_some_and(|ours| b.config().is_ok_and(|raw| &raw == ours))
    }
}
fn save_observed(b: &mut impl ConfigBackend, verify: impl FnOnce(&str) -> bool) -> SaveObservation {
    let result = b.save();
    // Read even on a lost/error reply; bytes immediately after our attempt are the only
    // available ownership witness. They are never exposed or logged.
    let bytes = b.config().ok();
    // A reply is not ownership. Unknown semantic changes may belong to another writer.
    let owned = bytes.as_deref().is_some_and(verify);
    let verified = result.is_ok() && owned;
    SaveObservation {
        bytes,
        owned,
        verified,
    }
}
fn restore_observed_config(
    b: &mut impl ConfigBackend,
    saved: &str,
    observation: &SaveObservation,
    stable: bool,
) -> bool {
    if !stable || !observation.matches(b) {
        return false;
    }
    if observation.bytes.as_deref() == Some(saved) {
        return true;
    }
    if !observation.owned {
        return false;
    }
    b.restore_config(saved).is_ok() && b.config().is_ok_and(|raw| raw == saved)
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
fn restore_profile_flags(
    b: &mut impl Backend,
    original: &Snapshot,
    current: u32,
    clock: &mut impl Clock,
    deadline: Instant,
    project: impl Fn(&Snapshot) -> Result<Snapshot, String>,
) -> Result<Snapshot, String> {
    let current_snapshot = rollback_snapshot(b, clock, deadline)?;
    for (id, disabled) in flag_changes(original, &project(&current_snapshot)?, current)? {
        let now = rollback_snapshot(b, clock, deadline)?;
        let fresh = flag_changes(original, &project(&now)?, current)?;
        if !fresh.contains(&(id, disabled)) {
            continue;
        }
        if disabled && now.current() == Ok(id) {
            return Err("Нельзя отключить текущее подключение".into());
        }
        b.flag(id, disabled)?;
    }
    let after = rollback_snapshot(b, clock, deadline)?;
    if !flag_changes(original, &project(&after)?, current)?.is_empty() {
        return Err("Не восстановились параметры сохранённых сетей".into());
    }
    Ok(after)
}
fn restore_flags(
    b: &mut impl Backend,
    original: &Snapshot,
    current: u32,
    clock: &mut impl Clock,
    deadline: Instant,
) -> Result<Snapshot, String> {
    restore_profile_flags(b, original, current, clock, deadline, |s| Ok(s.clone()))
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
    fn reserve_operation(
        &self,
        kind: &'static str,
        target_id: Option<u32>,
        target_ssid: String,
        phase: Phase,
        ip: String,
    ) -> Result<Operation, String> {
        let mut state = self.pending.lock().unwrap();
        if state.as_ref().is_some_and(|p| {
            matches!(
                p.operation.phase,
                Phase::Connecting | Phase::AwaitingConfirmation | Phase::RollingBack
            )
        }) {
            return Err("Уже выполняется операция Wi-Fi".into());
        }
        let op = Operation {
            id: self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
            kind,
            target_id,
            target_ssid,
            phase,
            ip,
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
    pub fn begin(&self, original: &Snapshot, revision: &str, id: u32) -> Result<Operation, String> {
        let selected = prepare_select(original, revision, id)?;
        let phase = if selected.previous == id {
            Phase::Confirmed
        } else {
            Phase::Connecting
        };
        let ssid = original
            .networks
            .iter()
            .find(|n| n.id == id)
            .unwrap()
            .ssid
            .clone();
        let ip = if phase == Phase::Confirmed {
            original.status.ip.clone()
        } else {
            String::new()
        };
        self.reserve_operation("select", Some(selected.target), ssid, phase, ip)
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
    // Common connection budget. Each caller retains its identity/flag policy and its
    // separate persistence/ownership rules; no address is accepted without observed freshness.
    fn wait_target<B: Backend, C: Clock>(
        &self,
        b: &mut B,
        clock: &mut C,
        target: u32,
        prior_ip: &Option<String>,
        restore_each_ready: bool,
        mut restore: impl FnMut(&mut B, &mut C, Instant) -> Result<Snapshot, String>,
    ) -> Result<(Snapshot, bool), String> {
        let deadline = clock.now() + Duration::from_secs(45);
        let mut restored_once = false;
        let mut gap = false;
        let mut accepted = false;
        while clock.now() < deadline {
            if self.decision() == Some(false) {
                return Err("Отменено".into());
            }
            if let Ok(now) = b.snapshot() {
                if clock.now() >= deadline {
                    break;
                }
                gap |= now.interface_ip.is_none();
                let observed =
                    if now.current() == Ok(target) && (!restored_once || restore_each_ready) {
                        restored_once = true;
                        restore(b, clock, deadline)?
                    } else {
                        now
                    };
                gap |= observed.interface_ip.is_none();
                if clock.now() >= deadline {
                    break;
                }
                if observed.ready(target) && (&observed.interface_ip != prior_ip || gap) {
                    accepted = true;
                    break;
                }
            }
            clock.sleep(Duration::from_millis(500));
        }
        if !accepted {
            return Err("Новая сеть не получила адрес".into());
        }
        let now = restore(b, clock, deadline)?;
        if clock.now() >= deadline || !now.ready(target) || (&now.interface_ip == prior_ip && !gap)
        {
            return Err("Не подтверждён новый адрес сети".into());
        }
        Ok((now, gap))
    }
    fn wait_confirmation(&self, clock: &mut impl Clock) -> Result<(), String> {
        loop {
            match self.confirmation_step(clock.now()) {
                Confirmation::Cancel => return Err("Отменено".into()),
                Confirmation::Accept => return Ok(()),
                Confirmation::Expired => return Err("Нет подтверждения новой сети".into()),
                Confirmation::Wait => clock.sleep(Duration::from_millis(250)),
            }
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
            let (now, saw_address_absent) = self.wait_target(
                b,
                clock,
                target,
                &original.interface_ip,
                false,
                |b, clock, deadline| restore_flags(b, &original, target, clock, deadline),
            )?;
            // Never commit automatically on an address; authenticated confirmation is mandatory.
            let deadline = clock.now() + Duration::from_secs(75);
            self.update(
                Phase::AwaitingConfirmation,
                now.status.ip.clone(),
                String::new(),
                Some(deadline),
            );
            network_changed(&now.status.ip);
            self.wait_confirmation(clock)?;
            let confirmed = b.snapshot()?;
            if !confirmed.ready(target)
                || (confirmed.interface_ip == original.interface_ip && !saw_address_absent)
                || !flag_changes(&original, &confirmed, target)?.is_empty()
            {
                return Err("Соединение с новой сетью потеряно".into());
            }
            self.update(Phase::Confirmed, confirmed.status.ip, String::new(), None);
            Ok(())
        })();
        if let Err(error) = result {
            self.update(Phase::RollingBack, String::new(), error.clone(), None);
            let rolled = (|| -> Result<String, String> {
                // Never reselect an id after the runtime roster was replaced or reused externally.
                let deadline = clock.now() + Duration::from_secs(30);
                let before = rollback_snapshot(b, clock, deadline)?;
                flag_changes(&original, &before, previous)?;
                let rollback_ip = before.interface_ip;
                let mut saw_address_absent = rollback_ip.is_none();
                if let Err(e) = b.select(previous) {
                    if let Ok(now) = rollback_snapshot(b, clock, deadline) {
                        let preserve = now.current().unwrap_or(previous);
                        let _ = restore_flags(b, &original, preserve, clock, deadline);
                    }
                    return Err(e);
                }
                while clock.now() < deadline {
                    if let Ok(now) = b.snapshot() {
                        flag_changes(&original, &now, previous)?;
                        saw_address_absent |= now.interface_ip.is_none();
                        if now.current() == Ok(previous) {
                            let after = restore_flags(b, &original, previous, clock, deadline)?;
                            saw_address_absent |= after.interface_ip.is_none();
                            if clock.now() < deadline
                                && after.ready(previous)
                                && (after.interface_ip != rollback_ip || saw_address_absent)
                            {
                                return Ok(after.status.ip);
                            }
                        }
                    }
                    clock.sleep(Duration::from_millis(500));
                }
                // Restore original fallback flags even if old AP itself is unavailable.
                if let Ok(now) = rollback_snapshot(b, clock, deadline) {
                    let preserve = now.current().unwrap_or(previous);
                    let _ = restore_flags(b, &original, preserve, clock, deadline);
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

// A persistent save rewrites every live profile, not just the intended one.
// One strict parser serves both nonsecret flags and full semantic readback.
type SavedFlags = std::collections::BTreeMap<(String, String), bool>;
fn config_flags(raw: &str) -> Result<SavedFlags, String> {
    add::config_flags(raw)
}
fn runtime_flags(s: &Snapshot) -> Option<SavedFlags> {
    let mut runtime = SavedFlags::new();
    for n in &s.networks {
        if runtime
            .insert((n.ssid.clone(), n.bssid.clone()), n.disabled)
            .is_some()
        {
            return None;
        }
    }
    Some(runtime)
}
fn config_matches(raw: &str, s: &Snapshot) -> bool {
    config_flags(raw).is_ok_and(|flags| runtime_flags(s).is_some_and(|runtime| flags == runtime))
}
// GET only: one bounded private read and one strict parse; never cache secrets or derive credentials here.
pub(crate) fn view_features(s: &Snapshot) -> (bool, PolicyView) {
    let Ok(flags) =
        add::read_config(&wifi::detect_wpa_conf_path()).and_then(|raw| config_flags(&raw))
    else {
        return (false, PolicyView::unsupported());
    };
    (
        add::add_supported_from_flags(s, &flags),
        policy::view_flags(s, &flags).unwrap_or_else(|_| PolicyView::unsupported()),
    )
}
const FORGET_UNCERTAIN: &str = "Удаление не подтверждено: текущий и сохранённый списки сетей могут расходиться. Обновите список; восстановление сохранённых профилей требует осознанного перечитывания настроек или ручного перезапуска колонки. Автоматический перезапуск не выполнялся.";
const FORGET_DISK_RESTORED: &str = "Удаление не сохранено: профиль удалён из текущего списка, но остался в сохранённом файле. Списки расходятся. Обновите список; профиль может вернуться при ручном перезапуске колонки. Автоматический перезапуск не выполнялся.";
pub(crate) fn forget(id: u32, revision: &str, confirm: bool) -> Result<(), String> {
    let before = snapshot()?;
    prepare_forget(&before, revision, id, confirm)?;
    let mut file = FileConfig::current();
    let saved = file.config()?;
    if !config_matches(&saved, &before) {
        return Err(
            "Текущие параметры Wi-Fi отличаются от сохранённых. Не удалось безопасно забыть сеть."
                .into(),
        );
    }
    // Recheck identity immediately before removal. No arbitrary text reaches the command.
    let now = snapshot()?;
    prepare_forget(&now, revision, id, confirm)?;
    let removed = now
        .networks
        .iter()
        .find(|n| n.id == id)
        .ok_or("Сеть больше не сохранена")?
        .clone();
    if file.config()? != saved {
        return Err("Сохранённые сети изменились".into());
    }
    if command(&["remove_network", &id.to_string()]).is_err() {
        return Err(FORGET_UNCERTAIN.into());
    }
    let mut expected = now.clone();
    expected.networks.retain(|n| n.id != id);
    let after = snapshot().map_err(|_| FORGET_UNCERTAIN.to_owned())?;
    if !stable_snapshot(&expected, &after) || !file.config().is_ok_and(|raw| raw == saved) {
        return Err(FORGET_UNCERTAIN.into());
    }
    persist_verified_forget(&saved, &after, &removed, &mut file, snapshot)
}
fn persist_verified_forget(
    saved: &str,
    after: &Snapshot,
    removed: &wifi::SavedNetwork,
    b: &mut impl ConfigBackend,
    mut snapshot: impl FnMut() -> Result<Snapshot, String>,
) -> Result<(), String> {
    let observation = save_observed(b, |raw| {
        config_matches(raw, after) && add::verify_saved_forget(saved, raw, removed)
    });
    let stable = snapshot().is_ok_and(|now| stable_snapshot(after, &now));
    if observation.verified && stable && observation.matches(b) {
        return Ok(());
    }
    let stable = snapshot().is_ok_and(|now| stable_snapshot(after, &now));
    // File rollback does not recreate a removed runtime profile. Never reload/restart automatically.
    let restored = restore_observed_config(b, saved, &observation, stable);
    Err(if restored {
        FORGET_DISK_RESTORED
    } else {
        FORGET_UNCERTAIN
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
    pub(super) struct SharedClock(pub(super) std::rc::Rc<std::cell::Cell<Instant>>);
    impl Clock for SharedClock {
        fn now(&self) -> Instant {
            self.0.get()
        }
        fn sleep(&mut self, d: Duration) {
            self.0.set(self.0.get() + d);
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
        snapshot_errors: std::rc::Rc<std::cell::Cell<usize>>,
        rollback_select_error: bool,
        errors_after_flag: usize,
        slow_target_read: Option<std::rc::Rc<std::cell::Cell<Instant>>>,
        slow_rollback_flag: Option<std::rc::Rc<std::cell::Cell<Instant>>>,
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
                snapshot_errors: Default::default(),
                rollback_select_error: false,
                errors_after_flag: 0,
                slow_target_read: None,
                slow_rollback_flag: None,
            }
        }
    }
    impl Backend for Fake {
        fn snapshot(&mut self) -> Result<Snapshot, String> {
            if self.snapshot_errors.get() > 0 {
                self.snapshot_errors.set(self.snapshot_errors.get() - 1);
                return Err("temporary snapshot error".into());
            }
            if self.now.status.id == Some(7)
                && let Some(clock) = self.slow_target_read.take()
            {
                clock.set(clock.get() + Duration::from_secs(46));
            }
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
            if id == 3 && self.rollback_select_error {
                self.snapshot_errors.set(1);
                return Err("select response lost".into());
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
            if self.now.status.id == Some(3)
                && id == 9
                && let Some(clock) = self.slow_rollback_flag.take()
            {
                clock.set(clock.get() + Duration::from_secs(31));
            }
            self.now
                .networks
                .iter_mut()
                .find(|n| n.id == id)
                .unwrap()
                .disabled = disabled;
            if self.now.status.id == Some(3) && self.errors_after_flag > 0 {
                self.snapshot_errors
                    .set(std::mem::take(&mut self.errors_after_flag));
            }
            Ok(())
        }
    }

    #[test]
    fn rollback_retries_first_temporary_snapshot_failure() {
        let manager = Manager::default();
        let original = snap();
        let op = manager.begin(&original, &original.revision(), 7).unwrap();
        let mut b = Fake::new();
        let errors = b.snapshot_errors.clone();
        let mut clock = FakeClock(Instant::now());
        manager.run_with(original.clone(), 7, &mut b, &mut clock, |ip| {
            if ip == "192.168.20.2" {
                errors.set(1);
                manager.decide(op.id, false).unwrap();
            }
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::RolledBack);
        assert_eq!(b.now.networks, original.networks);
    }
    #[test]
    fn rollback_retries_transient_inner_flag_read_without_repeating_mutation() {
        let manager = Manager::default();
        let original = snap();
        let op = manager.begin(&original, &original.revision(), 7).unwrap();
        let mut b = Fake::new();
        b.errors_after_flag = 1;
        let mut clock = FakeClock(Instant::now());
        manager.run_with(original.clone(), 7, &mut b, &mut clock, |ip| {
            if ip == "192.168.20.2" {
                manager.decide(op.id, false).unwrap();
            }
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::RolledBack);
        assert_eq!(b.now.networks, original.networks);
        assert_eq!(
            b.commands
                .iter()
                .filter(|c| *c == "enable no-connect 9")
                .count(),
            2
        );
    }
    #[test]
    fn lost_rollback_select_reply_retries_cleanup_but_never_claims_success() {
        let manager = Manager::default();
        let original = snap();
        let op = manager.begin(&original, &original.revision(), 7).unwrap();
        let mut b = Fake::new();
        b.rollback_select_error = true;
        let mut clock = FakeClock(Instant::now());
        manager.run_with(original.clone(), 7, &mut b, &mut clock, |ip| {
            if ip == "192.168.20.2" {
                manager.decide(op.id, false).unwrap();
            }
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::Failed);
        assert_eq!(b.now.networks, original.networks);
        assert_eq!(b.commands.iter().filter(|c| *c == "select 3").count(), 1);
    }
    #[test]
    fn rollback_inner_read_exhausts_shared_budget_without_repeating_mutation() {
        let manager = Manager::default();
        let original = snap();
        let op = manager.begin(&original, &original.revision(), 7).unwrap();
        let mut b = Fake::new();
        b.errors_after_flag = 1000;
        let mut clock = FakeClock(Instant::now());
        let start = clock.now();
        manager.run_with(original.clone(), 7, &mut b, &mut clock, |ip| {
            if ip == "192.168.20.2" {
                manager.decide(op.id, false).unwrap();
            }
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::Failed);
        assert_eq!(b.now.networks, original.networks);
        assert_eq!(
            b.commands
                .iter()
                .filter(|c| *c == "enable no-connect 9")
                .count(),
            2
        );
        assert!(clock.now() - start <= Duration::from_secs(31));
    }
    #[test]
    fn rollback_read_budget_exhaustion_never_selects_unverified_id() {
        let manager = Manager::default();
        let original = snap();
        let op = manager.begin(&original, &original.revision(), 7).unwrap();
        let mut b = Fake::new();
        let errors = b.snapshot_errors.clone();
        let mut clock = FakeClock(Instant::now());
        manager.run_with(original, 7, &mut b, &mut clock, |ip| {
            if ip == "192.168.20.2" {
                errors.set(1000);
                manager.decide(op.id, false).unwrap();
            }
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::Failed);
        assert!(!b.commands.iter().any(|c| c == "select 3"));
    }
    #[test]
    fn late_ready_read_does_not_open_confirmation_but_safe_rollback_runs() {
        let manager = Manager::default();
        let original = snap();
        manager.begin(&original, &original.revision(), 7).unwrap();
        let mut b = Fake::new();
        let time = std::rc::Rc::new(std::cell::Cell::new(Instant::now()));
        b.slow_target_read = Some(time.clone());
        let mut clock = SharedClock(time);
        let mut ips = vec![];
        manager.run_with(original.clone(), 7, &mut b, &mut clock, |ip| {
            ips.push(ip.to_owned())
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::RolledBack);
        assert_eq!(ips, ["192.168.10.2"]);
        assert_eq!(b.now.networks, original.networks);
    }
    #[test]
    fn late_rollback_flag_restore_is_not_claimed_as_timely_success() {
        let manager = Manager::default();
        let original = snap();
        let op = manager.begin(&original, &original.revision(), 7).unwrap();
        let mut b = Fake::new();
        let time = std::rc::Rc::new(std::cell::Cell::new(Instant::now()));
        b.slow_rollback_flag = Some(time.clone());
        let mut clock = SharedClock(time);
        let mut ips = vec![];
        manager.run_with(original.clone(), 7, &mut b, &mut clock, |ip| {
            ips.push(ip.to_owned());
            if ip == "192.168.20.2" {
                manager.decide(op.id, false).unwrap();
            }
        });
        assert_eq!(manager.operation().unwrap().phase, Phase::Failed);
        assert_eq!(ips, ["192.168.20.2"]);
        assert_eq!(b.now.networks, original.networks);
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
    struct FakeConfig {
        raw: String,
        post: String,
        fail: bool,
        drift_at: Option<usize>,
        reads: usize,
        restored: bool,
    }
    impl ConfigBackend for FakeConfig {
        fn config(&mut self) -> Result<String, String> {
            self.reads += 1;
            if self.drift_at == Some(self.reads) {
                self.raw = self.raw.replace("priority=5", "priority=23");
            }
            Ok(self.raw.clone())
        }
        fn save(&mut self) -> Result<(), String> {
            self.raw = self.post.clone();
            if self.fail {
                Err("lost save reply".into())
            } else {
                Ok(())
            }
        }
        fn restore_config(&mut self, raw: &str) -> Result<(), String> {
            self.restored = true;
            self.raw = raw.into();
            Ok(())
        }
    }
    #[test]
    fn forget_save_false_ok_changed_unrelated_fields_restores_exact_original() {
        let before = snap();
        let removed = before.networks[1].clone();
        let mut after = before.clone();
        after.networks.remove(1);
        let old = "network={\nssid=\"Дом\"\npriority=5\n}\nnetwork={\nssid=\"Дом\"\nbssid=00:aa:bb:cc:dd:ee\ndisabled=1\n}\nnetwork={\nssid=\"Резерв\"\n}\n";
        let correct = "network={\nssid=\"Дом\"\npriority=5\n}\nnetwork={\nssid=\"Резерв\"\n}\n";
        for mode in [
            "ok",
            "false-ok",
            "lost-reply",
            "drift",
            "first-read-drift",
            "roster-drift",
        ] {
            let mut file = FakeConfig {
                raw: old.into(),
                post: if mode == "false-ok" {
                    correct.replace("priority=5", "priority=7")
                } else {
                    correct.into()
                },
                fail: mode == "lost-reply",
                drift_at: if mode == "drift" {
                    Some(2)
                } else if mode == "first-read-drift" {
                    Some(1)
                } else {
                    None
                },
                reads: 0,
                restored: false,
            };
            let result = persist_verified_forget(old, &after, &removed, &mut file, || {
                let mut now = after.clone();
                if mode == "roster-drift" {
                    now.networks[0].ssid = "replacement".into();
                }
                Ok(now)
            });
            if mode == "ok" {
                assert!(result.is_ok());
                assert!(!file.restored);
            } else if mode == "lost-reply" {
                assert_eq!(result.unwrap_err(), FORGET_DISK_RESTORED);
                assert!(file.restored);
                assert_eq!(file.raw, old);
                assert!(file.reads >= 2);
            } else {
                assert_eq!(result.unwrap_err(), FORGET_UNCERTAIN);
                assert!(!file.restored);
                if mode == "drift" || mode == "first-read-drift" {
                    assert!(file.raw.contains("priority=23"));
                }
                if mode == "false-ok" {
                    assert!(file.raw.contains("priority=7"));
                }
            }
        }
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
