//! Guarded saved-profile management. Never handles credentials from the web panel.

#[cfg(test)]
mod tests {
    use super::*;

    fn snap() -> Snapshot {
        let status = wifi::WifiStatus {
            supported: true, connected: true, id: Some(3), ssid: "Дом".into(),
            bssid: "00:11:22:33:44:55".into(), ip: "192.168.10.2".into(),
            state: "COMPLETED".into(),
        };
        let networks = vec![
            wifi::SavedNetwork { id: 3, ssid: "Дом".into(), bssid: "any".into(), current: true, disabled: false },
            wifi::SavedNetwork { id: 7, ssid: "Дом".into(), bssid: "00:aa:bb:cc:dd:ee".into(), current: false, disabled: true },
            wifi::SavedNetwork { id: 9, ssid: "Резерв".into(), bssid: "any".into(), current: false, disabled: false },
        ];
        Snapshot { status, networks }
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
        let mut unknown = original.clone(); unknown.status.id = None;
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
        for n in &mut after.networks { n.current = n.id == 7; n.disabled = n.id != 7; }
        assert_eq!(flag_changes(&original, &after, 7).unwrap(), vec![(3, false),(9,false)]);
        after.networks[1].bssid = "other".into();
        assert!(flag_changes(&original, &after, 7).is_err());
        // Rollback restores the temporary disabled target too.
        let mut rollback = original.clone();
        rollback.networks[1].disabled = false;
        assert_eq!(flag_changes(&original, &rollback, 3).unwrap(), vec![(7,true)]);
    }
}
