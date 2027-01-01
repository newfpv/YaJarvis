//! Transactional direct provisioning, sharing the saved-network operation and rollback policy.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Security {
    Open,
    WpaPsk,
}
#[derive(serde::Deserialize)]
pub(crate) struct AddRequest {
    pub ssid: String,
    pub psk: String,
    pub revision: String,
    pub security: Security,
    #[serde(default)]
    pub hidden: bool,
}
fn prepare_add(s: &Snapshot, request: &AddRequest) -> Result<String, String> {
    check_revision(s, &request.revision)?;
    if !s.ready(s.current()?) {
        return Err("Нет подтверждённого адреса текущей сети".into());
    }
    let ssid = wifi::validate_ssid(&request.ssid)?;
    wifi::validate_psk(&request.psk)?;
    if (request.security == Security::Open) != request.psk.is_empty() {
        return Err("Неверный пароль для выбранного типа сети".into());
    }
    if s.networks.iter().any(|n| n.ssid == ssid) {
        return Err("Сеть уже сохранена. Выберите её в списке".into());
    }
    Ok(ssid)
}
fn read_config(path: &std::path::Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|_| "Не удалось проверить сохранённые сети".into())
}
fn socket_available() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::symlink_metadata("/var/run/wpa_supplicant/wlan0")
            .is_ok_and(|m| m.file_type().is_socket())
    }
    #[cfg(not(unix))]
    {
        false
    }
}
pub(crate) fn add_supported(s: &Snapshot) -> bool {
    socket_available()
        && s.current().is_ok_and(|id| s.ready(id))
        && read_config(&wifi::detect_wpa_conf_path()).is_ok_and(|raw| config_matches(&raw, s))
}
trait AddBackend: Backend {
    fn config(&mut self) -> Result<String, String>;
    fn allocate(&mut self) -> Result<u32, String>;
    fn configure(&mut self, id: u32, ssid: &str, request: &AddRequest) -> Result<(), String>;
    fn remove(&mut self, id: u32) -> Result<(), String>;
    fn save(&mut self) -> Result<(), String>;
    fn restore_config(&mut self, raw: &str) -> Result<(), String>;
}
struct RealAdd {
    path: std::path::PathBuf,
}
impl Backend for RealAdd {
    fn snapshot(&mut self) -> Result<Snapshot, String> {
        let mut status = wifi::manager_status()?;
        let interface_ip = wifi::manager_interface_ipv4()?;
        status.ip = if status.connected {
            interface_ip.clone().unwrap_or_default()
        } else {
            String::new()
        };
        Ok(Snapshot {
            status,
            networks: wifi::manager_list_networks_allow_blank()?,
            interface_ip,
        })
    }
    fn select(&mut self, id: u32) -> Result<(), String> {
        Real.select(id)
    }
    fn flag(&mut self, id: u32, disabled: bool) -> Result<(), String> {
        Real.flag(id, disabled)
    }
}
impl AddBackend for RealAdd {
    fn config(&mut self) -> Result<String, String> {
        read_config(&self.path)
    }
    fn allocate(&mut self) -> Result<u32, String> {
        wifi::run_wpa(&["add_network"])?
            .trim()
            .parse()
            .map_err(|_| "Не удалось подтвердить создание нового профиля".into())
    }
    fn configure(&mut self, id: u32, ssid: &str, request: &AddRequest) -> Result<(), String> {
        // SSID is hex encoded, not a quoted control command; PSK never reaches process argv.
        let encoded = ssid
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let id_text = id.to_string();
        command(&["set_network", &id_text, "ssid", &encoded])?;
        command(&[
            "set_network",
            &id_text,
            "key_mgmt",
            if request.security == Security::Open {
                "NONE"
            } else {
                "WPA-PSK"
            },
        ])?;
        if request.hidden {
            command(&["set_network", &id_text, "scan_ssid", "1"])?;
        }
        if request.security == Security::WpaPsk {
            crate::wifi_psk::set_psk(id, &request.psk)?;
        }
        Ok(())
    }
    fn remove(&mut self, id: u32) -> Result<(), String> {
        command(&["remove_network", &id.to_string()])
    }
    fn save(&mut self) -> Result<(), String> {
        command(&["save_config"])
    }
    fn restore_config(&mut self, raw: &str) -> Result<(), String> {
        wifi::write_wpa_supplicant_conf(&self.path, raw)
    }
}
// Check the complete roster and the identity of the newly allocated profile before mutating it.
fn owned_snapshot(
    original: &Snapshot,
    s: &Snapshot,
    id: u32,
    ssid: &str,
    allow_blank: bool,
) -> Result<Snapshot, String> {
    if original.networks.iter().any(|n| n.id == id)
        || s.networks.len() != original.networks.len() + 1
    {
        return Err("Список сетей изменился; требуется ручная проверка".into());
    }
    let new = s
        .networks
        .iter()
        .find(|n| n.id == id)
        .ok_or("Новый профиль исчез")?;
    if new.bssid != "any"
        || !(new.ssid == ssid || (allow_blank && new.ssid.is_empty() && new.disabled))
    {
        return Err("Новый профиль изменился; требуется ручная проверка".into());
    }
    let mut old = s.clone();
    old.networks.retain(|n| n.id != id);
    flag_changes(original, &old, original.current()?)?;
    Ok(old)
}
fn restore_old_flags(
    b: &mut impl AddBackend,
    original: &Snapshot,
    id: u32,
    ssid: &str,
    current: u32,
) -> Result<Snapshot, String> {
    let now = b.snapshot()?;
    let old = owned_snapshot(original, &now, id, ssid, false)?;
    for (profile, disabled) in flag_changes(original, &old, current)? {
        b.flag(profile, disabled)?;
    }
    let after = b.snapshot()?;
    let old = owned_snapshot(original, &after, id, ssid, false)?;
    if !flag_changes(original, &old, current)?.is_empty() {
        return Err("Не восстановились параметры сохранённых сетей".into());
    }
    Ok(after)
}
impl Manager {
    pub(crate) fn begin_add(
        &self,
        s: &Snapshot,
        request: &AddRequest,
    ) -> Result<Operation, String> {
        let ssid = prepare_add(s, request)?;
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
            kind: "add",
            target_id: None,
            target_ssid: ssid,
            phase: Phase::Connecting,
            ip: String::new(),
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
    pub(crate) fn run_add(
        &self,
        original: Snapshot,
        request: AddRequest,
        notify: impl FnMut(&str),
    ) {
        let mut b = RealAdd {
            path: wifi::detect_wpa_conf_path(),
        };
        self.run_add_with(original, request, &mut b, &mut SystemClock, notify);
    }
    fn run_add_with(
        &self,
        original: Snapshot,
        request: AddRequest,
        b: &mut impl AddBackend,
        clock: &mut impl Clock,
        mut notify: impl FnMut(&str),
    ) {
        let previous = match original.current() {
            Ok(id) => id,
            Err(e) => {
                self.update(Phase::Failed, String::new(), e, None);
                return;
            }
        };
        let ssid = match prepare_add(&original, &request) {
            Ok(s) => s,
            Err(e) => {
                self.update(Phase::Failed, String::new(), e, None);
                return;
            }
        };
        let saved = match b.config() {
            Ok(s) if config_matches(&s, &original) => s,
            _ => {
                self.update(
                    Phase::Failed,
                    String::new(),
                    "Текущие параметры Wi-Fi отличаются от сохранённых".into(),
                    None,
                );
                return;
            }
        };
        let mut owned = None;
        let mut selected = false;
        clock.sleep(Duration::from_millis(500));
        let result = (|| -> Result<(), String> {
            if self.decision() == Some(false) {
                return Err("Отменено".into());
            }
            if !b
                .snapshot()
                .is_ok_and(|s| s.revision() == original.revision() && s.ready(previous))
                || b.config()? != saved
            {
                return Err("Список сетей изменился".into());
            }
            let id = b.allocate()?;
            if original.networks.iter().any(|n| n.id == id) {
                return Err("Не удалось подтвердить новый идентификатор".into());
            }
            let blank = b.snapshot()?;
            owned_snapshot(&original, &blank, id, &ssid, true)?;
            if !blank
                .networks
                .iter()
                .any(|n| n.id == id && n.ssid.is_empty() && n.disabled && !n.current)
            {
                return Err("Не удалось подтвердить создание пустого профиля".into());
            }
            owned = Some(id);
            self.pending
                .lock()
                .unwrap()
                .as_mut()
                .expect("reserved operation")
                .operation
                .target_id = Some(id);
            b.configure(id, &ssid, &request)?;
            let configured = b.snapshot()?;
            owned_snapshot(&original, &configured, id, &ssid, false)?;
            if !configured.ready(previous)
                || !configured
                    .networks
                    .iter()
                    .any(|n| n.id == id && n.disabled && !n.current)
            {
                return Err("Новый профиль изменился".into());
            }
            if self.decision() == Some(false) {
                return Err("Отменено".into());
            }
            selected = true; // SELECT may mutate even if response lost.
            b.select(id)?;
            let deadline = clock.now() + Duration::from_secs(45);
            let mut gap = false;
            let mut accepted = false;
            while clock.now() < deadline {
                if self.decision() == Some(false) {
                    return Err("Отменено".into());
                }
                if let Ok(now) = b.snapshot() {
                    gap |= now.interface_ip.is_none();
                    if now.current() == Ok(id) {
                        let restored = restore_old_flags(b, &original, id, &ssid, id)?;
                        if restored.ready(id)
                            && (restored.interface_ip != original.interface_ip || gap)
                        {
                            accepted = true;
                            break;
                        }
                    }
                }
                clock.sleep(Duration::from_millis(500));
            }
            let now = restore_old_flags(b, &original, id, &ssid, id)?;
            if !accepted || !now.ready(id) || (now.interface_ip == original.interface_ip && !gap) {
                return Err("Новая сеть не получила адрес".into());
            }
            self.update(
                Phase::AwaitingConfirmation,
                now.status.ip.clone(),
                String::new(),
                Some(clock.now() + Duration::from_secs(75)),
            );
            notify(&now.status.ip);
            loop {
                match self.confirmation_step(clock.now()) {
                    Confirmation::Cancel => return Err("Отменено".into()),
                    Confirmation::Expired => return Err("Нет подтверждения новой сети".into()),
                    Confirmation::Wait => clock.sleep(Duration::from_millis(250)),
                    Confirmation::Accept => break,
                }
            }
            let now = b.snapshot()?;
            let old = owned_snapshot(&original, &now, id, &ssid, false)?;
            if !now.ready(id)
                || (now.interface_ip == original.interface_ip && !gap)
                || !flag_changes(&original, &old, id)?.is_empty()
                || b.config()? != saved
            {
                return Err("Состояние сетей изменилось; сохранение отменено".into());
            }
            let persisted =
                b.save().is_ok() && b.config().is_ok_and(|raw| config_matches(&raw, &now));
            if !persisted {
                let restored = b.restore_config(&saved).is_ok();
                return Err(if restored {
                    "Не удалось сохранить новую сеть; исходный файл восстановлен"
                } else {
                    "Не удалось восстановить сохранённые настройки"
                }
                .into());
            }
            self.update(Phase::Confirmed, now.status.ip, String::new(), None);
            Ok(())
        })();
        if let Err(error) = result {
            self.update(Phase::RollingBack, String::new(), error.clone(), None);
            let rolled = (|| -> Result<String, String> {
                let Some(id) = owned else {
                    let now = b.snapshot()?;
                    if now.revision() == original.revision() && now.ready(previous) {
                        return Ok(now.status.ip);
                    }
                    return Err(
                        "Не удалось подтвердить состояние профилей; требуется ручная проверка"
                            .into(),
                    );
                };
                let before = b.snapshot()?;
                owned_snapshot(&original, &before, id, &ssid, true)?;
                let rollback_ip = before.interface_ip.clone();
                let mut gap = rollback_ip.is_none();
                if selected {
                    // A lost SELECT reply does not imply it did not happen. Cleanup still owns only the new ID.
                    let _ = b.select(previous);
                }
                let now = b.snapshot()?;
                owned_snapshot(&original, &now, id, &ssid, true)?;
                gap |= now.interface_ip.is_none();
                b.remove(id)?;
                let after = restore_flags(b, &original, previous)?;
                gap |= after.interface_ip.is_none();
                if b.config()? != saved {
                    return Err("Не удалось подтвердить восстановление настроек".into());
                }
                if !selected && after.ready(previous) {
                    return Ok(after.status.ip);
                }
                if selected && after.ready(previous) && (after.interface_ip != rollback_ip || gap) {
                    return Ok(after.status.ip);
                }
                let deadline = clock.now() + Duration::from_secs(30);
                while clock.now() < deadline {
                    if let Ok(now) = b.snapshot() {
                        gap |= now.interface_ip.is_none();
                        if !flag_changes(&original, &now, previous)?.is_empty() {
                            return Err("Параметры прежней сети изменились".into());
                        }
                        if now.ready(previous)
                            && (!selected || now.interface_ip != rollback_ip || gap)
                        {
                            return Ok(now.status.ip);
                        }
                    }
                    clock.sleep(Duration::from_millis(500));
                }
                Err("Не удалось подтвердить восстановление прежней сети".into())
            })();
            match rolled {
                Ok(ip) => {
                    if selected {
                        notify(&ip);
                    }
                    self.update(Phase::RolledBack, ip, error, None)
                }
                Err(e) => self.update(Phase::Failed, String::new(), format!("{error}. {e}"), None),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn original() -> Snapshot {
        super::super::tests::snap()
    }
    fn request(ssid: &str, security: Security, psk: &str) -> AddRequest {
        AddRequest {
            ssid: ssid.into(),
            psk: psk.into(),
            revision: original().revision(),
            security,
            hidden: false,
        }
    }
    #[test]
    fn new_network_requires_explicit_consistent_security_and_unique_profile() {
        let s = original();
        assert!(prepare_add(&s, &request("Дом", Security::Open, "")).is_err());
        assert!(prepare_add(&s, &request("Новая", Security::Open, "password")).is_err());
        assert!(prepare_add(&s, &request("Новая", Security::WpaPsk, "")).is_err());
        assert!(prepare_add(&s, &request("Новая", Security::WpaPsk, "bad\npass")).is_err());
        assert!(prepare_add(&s, &request("Новая", Security::WpaPsk, "safe passphrase")).is_ok());
        assert!(prepare_add(&s, &request("Новая", Security::Open, "")).is_ok());
    }
    const BASE: &str = "network={\nssid=\"Дом\"\n}\nnetwork={\nssid=\"Дом\"\nbssid=00:aa:bb:cc:dd:ee\ndisabled=1\n}\nnetwork={\nssid=\"Резерв\"\n}\n";
    struct FakeAdd {
        s: Snapshot,
        raw: String,
        commands: Vec<&'static str>,
        bad_config: bool,
        bad_save: bool,
        bad_ip: bool,
    }
    impl FakeAdd {
        fn new() -> Self {
            Self {
                s: original(),
                raw: BASE.into(),
                commands: vec![],
                bad_config: false,
                bad_save: false,
                bad_ip: false,
            }
        }
    }
    impl Backend for FakeAdd {
        fn snapshot(&mut self) -> Result<Snapshot, String> {
            Ok(self.s.clone())
        }
        fn select(&mut self, id: u32) -> Result<(), String> {
            self.commands
                .push(if id == 3 { "select-old" } else { "select-new" });
            let row = self.s.networks.iter().find(|r| r.id == id).unwrap();
            self.s.status.id = Some(id);
            self.s.status.ssid = row.ssid.clone();
            self.s.status.bssid = "00:11:22:33:44:55".into();
            self.s.status.ip = if id == 3 {
                "192.168.10.2"
            } else if self.bad_ip {
                ""
            } else {
                "192.168.20.2"
            }
            .into();
            self.s.interface_ip = if self.s.status.ip.is_empty() {
                None
            } else {
                Some(self.s.status.ip.clone())
            };
            for row in &mut self.s.networks {
                row.current = row.id == id;
                row.disabled = row.id != id;
            }
            Ok(())
        }
        fn flag(&mut self, id: u32, disabled: bool) -> Result<(), String> {
            self.commands.push("flag");
            self.s
                .networks
                .iter_mut()
                .find(|r| r.id == id)
                .unwrap()
                .disabled = disabled;
            Ok(())
        }
    }
    impl AddBackend for FakeAdd {
        fn config(&mut self) -> Result<String, String> {
            Ok(self.raw.clone())
        }
        fn allocate(&mut self) -> Result<u32, String> {
            self.commands.push("allocate");
            self.s.networks.push(wifi::SavedNetwork {
                id: 10,
                ssid: String::new(),
                bssid: "any".into(),
                current: false,
                disabled: true,
            });
            Ok(10)
        }
        fn configure(&mut self, id: u32, ssid: &str, _: &AddRequest) -> Result<(), String> {
            self.commands.push("configure");
            self.s
                .networks
                .iter_mut()
                .find(|n| n.id == id)
                .unwrap()
                .ssid = ssid.into();
            if self.bad_config {
                Err("configure failed".into())
            } else {
                Ok(())
            }
        }
        fn remove(&mut self, id: u32) -> Result<(), String> {
            assert_eq!(id, 10);
            self.commands.push("remove-owned");
            self.s.networks.retain(|n| n.id != id);
            Ok(())
        }
        fn save(&mut self) -> Result<(), String> {
            self.commands.push("save");
            self.raw = format!("{BASE}network={{\nssid=\"Новая\"\n}}\n");
            if self.bad_save {
                Err("save failed".into())
            } else {
                Ok(())
            }
        }
        fn restore_config(&mut self, raw: &str) -> Result<(), String> {
            self.commands.push("restore-file");
            self.raw = raw.into();
            Ok(())
        }
    }
    struct TestClock(Instant);
    impl Clock for TestClock {
        fn now(&self) -> Instant {
            self.0
        }
        fn sleep(&mut self, d: Duration) {
            self.0 += d;
        }
    }
    #[test]
    fn direct_add_only_persists_after_confirm_and_preserves_flags() {
        let s = original();
        let req = request("Новая", Security::WpaPsk, "safe passphrase");
        let mgr = Manager::default();
        let op = mgr.begin_add(&s, &req).unwrap();
        assert_eq!(op.target_id, None);
        assert!(mgr.decide(op.id, true).is_err());
        let mut b = FakeAdd::new();
        let mut clock = TestClock(Instant::now());
        mgr.run_add_with(s.clone(), req, &mut b, &mut clock, |ip| {
            assert_eq!(ip, "192.168.20.2");
            assert_eq!(mgr.operation().unwrap().target_id, Some(10));
            mgr.decide(op.id, true).unwrap();
        });
        assert_eq!(mgr.operation().unwrap().phase, Phase::Confirmed);
        assert_eq!(b.commands.last(), Some(&"save"));
        assert_eq!(b.commands.iter().filter(|c| **c == "save").count(), 1);
        assert!(config_matches(&b.raw, &b.s));
        let old = owned_snapshot(&s, &b.s, 10, "Новая", false).unwrap();
        assert!(flag_changes(&s, &old, 10).unwrap().is_empty());
    }
    #[test]
    fn cancellation_timeout_failed_credentials_address_and_save_cleanup_only_owned_id() {
        for mode in ["cancel", "timeout", "credential", "no-ip", "save-fail"] {
            let s = original();
            let req = request("Новая", Security::WpaPsk, "safe passphrase");
            let mgr = Manager::default();
            let op = mgr.begin_add(&s, &req).unwrap();
            let mut b = FakeAdd::new();
            let mut clock = TestClock(Instant::now());
            b.bad_config = mode == "credential";
            b.bad_ip = mode == "no-ip";
            b.bad_save = mode == "save-fail";
            mgr.run_add_with(s.clone(), req, &mut b, &mut clock, |ip| {
                if ip == "192.168.20.2" {
                    if mode == "cancel" {
                        mgr.decide(op.id, false).unwrap();
                    }
                    if mode == "save-fail" {
                        mgr.decide(op.id, true).unwrap();
                    }
                }
            });
            assert_eq!(mgr.operation().unwrap().phase, Phase::RolledBack, "{mode}");
            assert_eq!(b.s.networks, s.networks, "{mode}");
            assert_eq!(b.raw, BASE, "{mode}");
            assert_eq!(
                b.commands.iter().filter(|c| **c == "remove-owned").count(),
                1,
                "{mode}"
            );
            assert_eq!(b.commands.contains(&"save"), mode == "save-fail");
            assert_eq!(b.commands.contains(&"restore-file"), mode == "save-fail");
        }
    }
    #[test]
    fn persistence_policy_mismatch_is_rejected_before_allocation() {
        let s = original();
        let req = request("Новая", Security::Open, "");
        let mgr = Manager::default();
        mgr.begin_add(&s, &req).unwrap();
        let mut b = FakeAdd::new();
        b.raw = BASE.replace("disabled=1", "disabled=0");
        let mut clock = TestClock(Instant::now());
        mgr.run_add_with(s, req, &mut b, &mut clock, |_| {
            panic!("no operation expected")
        });
        assert_eq!(mgr.operation().unwrap().phase, Phase::Failed);
        assert!(b.commands.is_empty());
    }
}
