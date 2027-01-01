//! Explicit reconciliation of auto-connect flags only. No selection, restart or reload.
use super::*;
use std::collections::BTreeMap;

type Flags = BTreeMap<u32, bool>;
type SavedFlags = BTreeMap<(String, String), bool>;

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PolicyChoice {
    RestoreSaved,
    CurrentOnly,
}
#[derive(serde::Deserialize)]
pub(crate) struct PolicyRequest {
    pub revision: String,
    pub policy: PolicyChoice,
    pub confirm: bool,
}
#[derive(Serialize)]
pub(crate) struct PolicyView {
    state: &'static str,
    revision: Option<String>,
    can_restore_saved: bool,
    can_current_only: bool,
    current_only: bool,
}
impl PolicyView {
    pub(crate) fn unsupported() -> Self {
        Self {
            state: "unsupported",
            revision: None,
            can_restore_saved: false,
            can_current_only: false,
            current_only: false,
        }
    }
}
fn runtime_flags(s: &Snapshot) -> Flags {
    s.networks.iter().map(|n| (n.id, n.disabled)).collect()
}
fn saved_flags(s: &Snapshot, saved: &SavedFlags) -> Result<Flags, String> {
    let runtime = super::runtime_flags(s).ok_or("Сохранённые профили неоднозначны")?;
    if runtime.keys().ne(saved.keys()) {
        return Err("Списки сохранённых и текущих сетей отличаются".into());
    }
    s.networks
        .iter()
        .map(|n| {
            Ok((
                n.id,
                *saved
                    .get(&(n.ssid.clone(), n.bssid.clone()))
                    .ok_or("Списки сохранённых и текущих сетей отличаются")?,
            ))
        })
        .collect()
}
fn policy_revision(s: &Snapshot, flags: &SavedFlags) -> String {
    // Only public network identities and flags enter the revision, never raw config or credentials.
    let rows: Vec<_> = flags.iter().collect();
    let data = serde_json::to_vec(&(s.revision(), rows)).expect("serializable network policy");
    format!("{:x}", Sha256::digest(data))
}
fn current_only_flags(s: &Snapshot, current: u32) -> Flags {
    s.networks.iter().map(|n| (n.id, n.id != current)).collect()
}
pub(super) fn view_flags(s: &Snapshot, saved: &SavedFlags) -> Result<PolicyView, String> {
    let current = s.current()?;
    if !s.ready(current) {
        return Err("Нет подтверждённого адреса текущей сети".into());
    }
    let identities = super::runtime_flags(s).ok_or("Сохранённые профили неоднозначны")?;
    if identities.keys().ne(saved.keys()) {
        return Ok(PolicyView {
            state: "runtime_profiles_differ",
            ..PolicyView::unsupported()
        });
    }
    let disk = saved_flags(s, saved)?;
    let runtime = runtime_flags(s);
    let single = current_only_flags(s, current);
    let matched = runtime == disk;
    let current_only = runtime == single && disk == single;
    Ok(PolicyView {
        state: if matched {
            "matched"
        } else {
            "runtime_flags_differ"
        },
        revision: Some(policy_revision(s, saved)),
        can_restore_saved: !matched && disk.get(&current) == Some(&false),
        can_current_only: !current_only,
        current_only,
    })
}
fn view_raw(s: &Snapshot, raw: &str) -> Result<PolicyView, String> {
    view_flags(s, &config_flags(raw)?)
}
pub(crate) fn policy_view(s: &Snapshot) -> PolicyView {
    add::read_config(&wifi::detect_wpa_conf_path())
        .and_then(|raw| view_raw(s, &raw))
        .unwrap_or_else(|_| PolicyView::unsupported())
}

// Deliberately no select() method: policy reconciliation cannot initiate an association.
trait PolicyBackend: ConfigBackend {
    fn snapshot(&mut self) -> Result<Snapshot, String>;
    fn flag(&mut self, id: u32, disabled: bool) -> Result<(), String>;
}
struct RealPolicy {
    file: FileConfig,
}
impl PolicyBackend for RealPolicy {
    fn snapshot(&mut self) -> Result<Snapshot, String> {
        snapshot()
    }
    fn flag(&mut self, id: u32, disabled: bool) -> Result<(), String> {
        Real.flag(id, disabled)
    }
}
impl ConfigBackend for RealPolicy {
    fn config(&mut self) -> Result<String, String> {
        self.file.config()
    }
    fn save(&mut self) -> Result<(), String> {
        self.file.save()
    }
    fn restore_config(&mut self, raw: &str) -> Result<(), String> {
        self.file.restore_config(raw)
    }
}
fn stable_current(original: &Snapshot, now: &Snapshot, current: u32) -> Result<(), String> {
    flag_changes(original, now, current)?; // exact complete roster/identity; ignore flag delta here.
    if !now.ready(current)
        || now.status.ssid != original.status.ssid
        || now.status.bssid != original.status.bssid
        || now.interface_ip != original.interface_ip
    {
        return Err("Текущее подключение изменилось; требуется ручная проверка".into());
    }
    Ok(())
}
fn check_runtime(
    b: &mut impl PolicyBackend,
    original: &Snapshot,
    current: u32,
    expected: &Flags,
) -> Result<(), String> {
    let now = b.snapshot()?;
    stable_current(original, &now, current)?;
    if runtime_flags(&now) != *expected {
        return Err("Параметры сетей изменились".into());
    }
    Ok(())
}
fn apply_runtime(
    b: &mut impl PolicyBackend,
    original: &Snapshot,
    current: u32,
    before: &Flags,
    desired: &Flags,
    attempted: &mut Vec<u32>,
) -> Result<(), String> {
    if desired.get(&current) != Some(&false) {
        return Err("Нельзя отключить текущую сеть".into());
    }
    check_runtime(b, original, current, before)?;
    let mut expected = before.clone();
    if expected.len() != desired.len() || expected.keys().ne(desired.keys()) {
        return Err("Список сетей изменился".into());
    }
    for (&id, &disabled) in desired {
        if expected.get(&id) == Some(&disabled) {
            continue;
        }
        if id == current {
            return Err("Нельзя изменить текущую сеть".into());
        }
        // Recheck identity, current association and exact flags before every individual mutation.
        check_runtime(b, original, current, &expected)?;
        attempted.push(id); // a lost reply does not prove that the command had no effect.
        b.flag(id, disabled)?;
        expected.insert(id, disabled);
        check_runtime(b, original, current, &expected)?;
    }
    check_runtime(b, original, current, desired)
}
fn rollback_runtime(
    b: &mut impl PolicyBackend,
    original: &Snapshot,
    current: u32,
    before: &Flags,
    attempted: &[u32],
) -> Result<(), String> {
    let now = b.snapshot()?;
    stable_current(original, &now, current)?;
    let mut expected = runtime_flags(&now);
    // Only undo IDs this transaction actually attempted: never clobber unrelated flag edits.
    for &id in attempted.iter().rev() {
        if id == current {
            return Err("Нельзя изменить текущую сеть".into());
        }
        let disabled = *before.get(&id).ok_or("Список сетей изменился")?;
        if expected.get(&id) == Some(&disabled) {
            continue;
        }
        check_runtime(b, original, current, &expected)?;
        b.flag(id, disabled)?;
        expected.insert(id, disabled);
        check_runtime(b, original, current, &expected)?;
    }
    check_runtime(b, original, current, before)
}
fn desired_saved(s: &Snapshot, flags: &Flags) -> Result<SavedFlags, String> {
    s.networks
        .iter()
        .map(|n| {
            Ok((
                (n.ssid.clone(), n.bssid.clone()),
                *flags.get(&n.id).ok_or("Список сетей изменился")?,
            ))
        })
        .collect()
}
fn reconcile_with(b: &mut impl PolicyBackend, request: &PolicyRequest) -> Result<(), String> {
    if !request.confirm {
        return Err("Подтвердите изменение автоподключения".into());
    }
    let original = b.snapshot()?;
    let current = original.current()?;
    let saved = b.config()?;
    let flags = config_flags(&saved)?;
    let view = view_flags(&original, &flags)?;
    if view.revision.as_deref() != Some(&request.revision) {
        return Err("Параметры Wi-Fi изменились. Обновите список".into());
    }
    let disk = saved_flags(&original, &flags)?;
    let before = runtime_flags(&original);
    let desired = match request.policy {
        PolicyChoice::RestoreSaved if view.can_restore_saved => disk.clone(),
        PolicyChoice::CurrentOnly if view.can_current_only => {
            current_only_flags(&original, current)
        }
        _ => return Err("Выбранное изменение автоподключения недоступно".into()),
    };
    let persistent = request.policy == PolicyChoice::CurrentOnly && desired != disk;
    let wanted = desired_saved(&original, &desired)?;
    check_runtime(b, &original, current, &before)?;
    if b.config()? != saved {
        return Err("Сохранённые сети изменились".into());
    }
    let mut observation: Option<SaveObservation> = None;
    let mut attempted = Vec::new();
    let result = (|| -> Result<(), String> {
        apply_runtime(b, &original, current, &before, &desired, &mut attempted)?;
        if b.config()? != saved {
            return Err("Сохранённые сети изменились; сохранение отменено".into());
        }
        check_runtime(b, &original, current, &desired)?;
        if persistent {
            let saved_now = save_observed(b, |raw| add::verify_saved_policy(&saved, raw, &wanted));
            let verified = saved_now.verified;
            observation = Some(saved_now);
            if !verified {
                return Err("Не удалось подтвердить сохранение автоподключения".into());
            }
        } else if !config_flags(&saved).is_ok_and(|flags| flags == wanted) {
            return Err("Сохранённые параметры не соответствуют выбранной политике".into());
        }
        check_runtime(b, &original, current, &desired)?;
        // If another writer changed the file before this final observation, do not report success.
        if persistent {
            if !observation.as_ref().is_some_and(|ours| ours.matches(b)) {
                return Err("Сохранённые сети изменились после сохранения".into());
            }
        } else if b.config()? != saved {
            return Err("Сохранённые сети изменились".into());
        }
        Ok(())
    })();
    if let Err(error) = result {
        // Restore only if the exact immediately observed post-save bytes are still present,
        // and the original roster/current association is trustworthy. No reconfigure/reload.
        let disk_ok = if let Some(ours) = observation.as_ref() {
            let stable = b
                .snapshot()
                .is_ok_and(|now| stable_current(&original, &now, current).is_ok());
            restore_observed_config(b, &saved, ours, stable)
        } else {
            b.config().is_ok_and(|raw| raw == saved)
        };
        let runtime_ok = rollback_runtime(b, &original, current, &before, &attempted).is_ok();
        return Err(if disk_ok && runtime_ok {
            format!("{error}. Исходные параметры восстановлены.")
        } else {
            format!("{error}. Не удалось подтвердить полный откат; проверьте настройки Wi-Fi.")
        });
    }
    Ok(())
}
pub(crate) fn reconcile_policy(request: &PolicyRequest) -> Result<(), String> {
    reconcile_with(
        &mut RealPolicy {
            file: FileConfig::current(),
        },
        request,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seven_profiles() -> Snapshot {
        let mut s = super::super::tests::snap();
        for id in 10..14 {
            s.networks.push(wifi::SavedNetwork {
                id,
                ssid: format!("Fixture {id}"),
                bssid: "any".into(),
                current: false,
                disabled: true,
            });
        }
        for n in &mut s.networks {
            n.disabled = n.id != 3;
        }
        s
    }
    fn render(s: &Snapshot, flags: &Flags) -> String {
        let mut raw = "update_config=1\n".to_owned();
        for row in &s.networks {
            raw.push_str(&format!("network={{\nssid=\"{}\"\nkey_mgmt=WPA-PSK\npsk=\"fixture passphrase\"\npriority=5\n",row.ssid));
            if row.bssid != "any" {
                raw.push_str(&format!("bssid={}\n", row.bssid));
            }
            if flags[&row.id] {
                raw.push_str("disabled=1\n");
            }
            raw.push_str("}\n");
        }
        raw
    }
    #[derive(PartialEq, Eq, Debug)]
    enum Call {
        Flag(u32, bool),
        Save,
        Restore,
    }
    struct FakePolicy {
        now: Snapshot,
        raw: String,
        commands: Vec<Call>,
        fail_flag: Option<u32>,
        corrupt_save: Option<&'static str>,
        replace_identity: bool,
        change_unrelated: bool,
        external_after_save: bool,
        external_before_first_read: bool,
        external_during_flag: bool,
        save_reads: Option<usize>,
    }
    impl FakePolicy {
        fn new() -> Self {
            let now = seven_profiles();
            let disk = now.networks.iter().map(|n| (n.id, false)).collect();
            let raw = render(&now, &disk);
            Self {
                now,
                raw,
                commands: vec![],
                fail_flag: None,
                corrupt_save: None,
                replace_identity: false,
                change_unrelated: false,
                external_after_save: false,
                external_before_first_read: false,
                external_during_flag: false,
                save_reads: None,
            }
        }
        fn request(&self, policy: PolicyChoice) -> PolicyRequest {
            PolicyRequest {
                revision: view_raw(&self.now, &self.raw).unwrap().revision.unwrap(),
                policy,
                confirm: true,
            }
        }
    }
    impl ConfigBackend for FakePolicy {
        fn config(&mut self) -> Result<String, String> {
            if let Some(reads) = self.save_reads.as_mut() {
                *reads += 1;
                if *reads
                    == if self.external_before_first_read {
                        1
                    } else {
                        2
                    }
                {
                    self.raw = self.raw.replacen("priority=5", "priority=23", 1);
                }
            }
            Ok(self.raw.clone())
        }
        fn save(&mut self) -> Result<(), String> {
            self.commands.push(Call::Save);
            if self.external_after_save || self.external_before_first_read {
                self.save_reads = Some(0);
            }
            self.raw = render(&self.now, &runtime_flags(&self.now));
            if let Some(mode) = self.corrupt_save {
                self.raw = match mode {
                    "priority" => self.raw.replacen("priority=5", "priority=8", 1),
                    "credential" => self
                        .raw
                        .replacen("fixture passphrase", "other passphrase", 1),
                    _ => unreachable!(),
                };
            }
            Ok(())
        }
        fn restore_config(&mut self, raw: &str) -> Result<(), String> {
            self.commands.push(Call::Restore);
            self.raw = raw.into();
            Ok(())
        }
    }
    impl PolicyBackend for FakePolicy {
        fn snapshot(&mut self) -> Result<Snapshot, String> {
            Ok(self.now.clone())
        }
        fn flag(&mut self, id: u32, disabled: bool) -> Result<(), String> {
            assert_ne!(id, 3, "current must never be mutated");
            self.commands.push(Call::Flag(id, disabled));
            if self.external_during_flag {
                self.external_during_flag = false;
                self.raw = self.raw.replacen("priority=5", "priority=29", 1);
            }
            self.now
                .networks
                .iter_mut()
                .find(|n| n.id == id)
                .unwrap()
                .disabled = disabled;
            if self.replace_identity {
                self.replace_identity = false;
                self.now
                    .networks
                    .iter_mut()
                    .find(|n| n.id == id)
                    .unwrap()
                    .ssid = "new identity".into();
            }
            if self.change_unrelated {
                self.change_unrelated = false;
                let row = self.now.networks.iter_mut().find(|n| n.id == 13).unwrap();
                row.disabled = !row.disabled;
            }
            if self.fail_flag == Some(id) {
                self.fail_flag = None;
                return Err("fake flag lost response".into());
            }
            Ok(())
        }
    }
    #[test]
    fn policy_view_exposes_actual_mismatch_and_revision_tracks_disk_and_runtime_flags() {
        let b = FakePolicy::new();
        let view = view_raw(&b.now, &b.raw).unwrap();
        assert_eq!(view.state, "runtime_flags_differ");
        assert!(view.can_restore_saved && view.can_current_only);
        assert!(!view.current_only);
        assert_eq!(b.now.networks.iter().filter(|n| n.disabled).count(), 6);
        let mut changed = b.now.clone();
        changed.networks[1].disabled = false;
        assert_ne!(view.revision, view_raw(&changed, &b.raw).unwrap().revision);
        let mut flags: Flags = b.now.networks.iter().map(|n| (n.id, false)).collect();
        flags.insert(7, true);
        assert_ne!(
            view.revision,
            view_raw(&b.now, &render(&b.now, &flags)).unwrap().revision
        );
        // The public revision intentionally does not derive from private credential bytes.
        assert_eq!(
            view.revision,
            view_raw(
                &b.now,
                &b.raw.replacen("fixture passphrase", "other passphrase", 1)
            )
            .unwrap()
            .revision
        );
    }
    #[test]
    fn selected_only_mismatch_persists_without_any_runtime_mutation() {
        let mut b = FakePolicy::new();
        let req = b.request(PolicyChoice::CurrentOnly);
        let before = b.now.clone();
        reconcile_with(&mut b, &req).unwrap();
        assert_eq!(b.commands, [Call::Save]);
        assert_eq!(b.now.networks, before.networks);
        assert!(view_raw(&b.now, &b.raw).unwrap().current_only);
        assert!(config_matches(&b.raw, &b.now));
    }
    #[test]
    fn restore_saved_enables_only_other_profiles_without_save() {
        let mut b = FakePolicy::new();
        let req = b.request(PolicyChoice::RestoreSaved);
        let raw = b.raw.clone();
        reconcile_with(&mut b, &req).unwrap();
        assert_eq!(b.raw, raw);
        assert!(b.now.networks.iter().all(|n| !n.disabled));
        assert_eq!(
            b.commands,
            [7, 9, 10, 11, 12, 13].map(|id| Call::Flag(id, false))
        );
        assert_eq!(view_raw(&b.now, &b.raw).unwrap().state, "matched");
    }
    #[test]
    fn current_only_from_all_enabled_changes_only_others_then_saves() {
        let mut b = FakePolicy::new();
        for row in &mut b.now.networks {
            row.disabled = false;
        }
        let req = b.request(PolicyChoice::CurrentOnly);
        reconcile_with(&mut b, &req).unwrap();
        let mut expected: Vec<_> = [7, 9, 10, 11, 12, 13].map(|id| Call::Flag(id, true)).into();
        expected.push(Call::Save);
        assert_eq!(b.commands, expected);
        assert!(view_raw(&b.now, &b.raw).unwrap().current_only);
    }
    #[test]
    fn unknown_first_save_semantics_preserves_file_and_restores_runtime() {
        for mode in ["priority", "credential"] {
            let mut b = FakePolicy::new();
            for row in &mut b.now.networks {
                row.disabled = false;
            }
            let original = b.now.clone();
            let raw = b.raw.clone();
            let req = b.request(PolicyChoice::CurrentOnly);
            b.corrupt_save = Some(mode);
            let err = reconcile_with(&mut b, &req).unwrap_err();
            assert!(err.contains("проверьте"));
            assert_ne!(b.raw, raw);
            assert_eq!(b.now.networks, original.networks);
            assert!(b.commands.contains(&Call::Save) && !b.commands.contains(&Call::Restore));
            assert!(!err.contains("fixture passphrase"));
        }
    }
    #[test]
    fn partial_flag_failure_undoes_only_attempted_ids_in_reverse_order() {
        let mut b = FakePolicy::new();
        let original = b.now.clone();
        let req = b.request(PolicyChoice::RestoreSaved);
        b.fail_flag = Some(9);
        assert!(reconcile_with(&mut b, &req).is_err());
        assert_eq!(b.now.networks, original.networks);
        assert_eq!(
            b.commands,
            [
                Call::Flag(7, false),
                Call::Flag(9, false),
                Call::Flag(9, true),
                Call::Flag(7, true)
            ]
        );
    }
    #[test]
    fn stale_confirmation_unsafe_current_and_identity_mismatch_are_mutation_free() {
        let mut b = FakePolicy::new();
        let mut req = b.request(PolicyChoice::CurrentOnly);
        req.confirm = false;
        assert!(reconcile_with(&mut b, &req).is_err());
        req.confirm = true;
        req.revision = "stale".into();
        assert!(reconcile_with(&mut b, &req).is_err());
        let mut disk: Flags = b.now.networks.iter().map(|n| (n.id, false)).collect();
        disk.insert(3, true);
        b.raw = render(&b.now, &disk);
        let view = view_raw(&b.now, &b.raw).unwrap();
        assert!(!view.can_restore_saved && view.can_current_only);
        let req = b.request(PolicyChoice::RestoreSaved);
        assert!(reconcile_with(&mut b, &req).is_err());
        b.now.networks[1].ssid = "reused id".into();
        assert_eq!(
            view_raw(&b.now, &b.raw).unwrap().state,
            "runtime_profiles_differ"
        );
        assert!(b.commands.is_empty());
    }
    #[test]
    fn reused_id_mid_operation_never_gets_rollback_command() {
        let mut b = FakePolicy::new();
        let req = b.request(PolicyChoice::RestoreSaved);
        b.replace_identity = true;
        let err = reconcile_with(&mut b, &req).unwrap_err();
        assert!(err.contains("ручная") || err.contains("проверьте"));
        assert_eq!(b.commands, [Call::Flag(7, false)]);
    }
    #[test]
    fn unrelated_external_flag_change_is_not_overwritten_on_rollback() {
        let mut b = FakePolicy::new();
        let req = b.request(PolicyChoice::RestoreSaved);
        b.change_unrelated = true;
        let err = reconcile_with(&mut b, &req).unwrap_err();
        assert!(err.contains("проверьте"));
        assert_eq!(b.commands, [Call::Flag(7, false), Call::Flag(7, true)]);
        assert!(!b.now.networks.iter().find(|n| n.id == 13).unwrap().disabled);
    }
    #[test]
    fn external_file_change_after_verified_save_is_never_overwritten() {
        let mut b = FakePolicy::new();
        let req = b.request(PolicyChoice::CurrentOnly);
        b.external_after_save = true;
        let err = reconcile_with(&mut b, &req).unwrap_err();
        assert!(err.contains("проверьте"));
        assert_eq!(b.commands, [Call::Save]);
        assert!(b.raw.contains("priority=23"));
    }
    #[test]
    fn external_file_change_before_save_preserved_and_not_reported_as_full_rollback() {
        let mut b = FakePolicy::new();
        let req = b.request(PolicyChoice::RestoreSaved);
        let original = b.now.clone();
        b.external_during_flag = true;
        let err = reconcile_with(&mut b, &req).unwrap_err();
        assert!(err.contains("проверьте"));
        assert!(b.raw.contains("priority=29"));
        assert!(!b.commands.contains(&Call::Save) && !b.commands.contains(&Call::Restore));
        assert_eq!(b.now.networks, original.networks);
    }
    #[test]
    fn valid_disk_runtime_roster_mismatch_has_explicit_nonmutating_view() {
        let mut b = FakePolicy::new();
        b.now.networks.retain(|n| n.id != 7);
        let view = view_raw(&b.now, &b.raw).unwrap();
        assert_eq!(view.state, "runtime_profiles_differ");
        assert!(view.revision.is_none() && !view.can_current_only && !view.can_restore_saved);
    }
    #[test]
    fn external_file_change_before_first_post_save_read_is_not_owned() {
        let mut b = FakePolicy::new();
        let req = b.request(PolicyChoice::CurrentOnly);
        b.external_before_first_read = true;
        let err = reconcile_with(&mut b, &req).unwrap_err();
        assert!(err.contains("проверьте"));
        assert_eq!(b.commands, [Call::Save]);
        assert!(b.raw.contains("priority=23"));
    }
}
