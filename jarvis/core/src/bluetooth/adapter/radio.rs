//! Recovery for an explicit pairing request, after normal BlueZ power-on failed.
//! Never address a switch by number. An index can belong to Wi-Fi on another board.
use std::{
    fs,
    path::{Path, PathBuf},
};

fn read(path: &Path, key: &str) -> Option<String> {
    Some(fs::read_to_string(path.join(key)).ok()?.trim().to_owned())
}

/// bluetoothctl uses the default controller, which may differ from BlueZ hci0.
pub(super) fn only_hci0(root: &Path) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    let mut found = false;
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return false;
        };
        if let Some(id) = name.strip_prefix("hci") {
            if id == "0" {
                found = true;
            } else if id.parse::<u32>().is_ok() {
                return false;
            }
        }
    }
    found
}

fn blocked_switch(root: &Path) -> Option<PathBuf> {
    let mut candidate = None;
    let (mut hci, mut board) = (false, false);
    for entry in fs::read_dir(root).ok()? {
        let path = entry.ok()?.path();
        let name = path.file_name()?.to_str()?;
        if !name
            .strip_prefix("rfkill")
            .is_some_and(|id| id.parse::<u32>().is_ok())
        {
            continue;
        }
        if read(&path, "type")?.as_str() != "bluetooth" {
            continue;
        }
        if read(&path, "hard")? != "0" {
            return None;
        }
        match read(&path, "name")?.as_str() {
            "hci0" if !hci => hci = true,
            "bt-dev" if !board => board = true,
            _ => return None, // ambiguous hardware, including a second controller
        }
        match read(&path, "soft")?.as_str() {
            "0" => (),
            "1" if candidate.is_none() => candidate = Some(path),
            _ => return None,
        }
    }
    candidate
}

pub(super) fn retry(root: &Path, power_on: impl FnOnce() -> bool) -> bool {
    let Some(path) = blocked_switch(root) else {
        return false;
    };
    let soft = path.join("soft");
    // Open an existing sysfs attribute only. Do not start/stop firmware services.
    use std::io::{Seek, Write};
    let Ok(mut switch) = fs::OpenOptions::new().write(true).open(&soft) else {
        return false;
    };
    // A controller could have disappeared or changed while opening the attribute.
    if blocked_switch(root).as_deref() != Some(&path) || switch.write_all(b"0").is_err() {
        return false;
    }
    if power_on() {
        return true;
    }
    // A failed attempt must not leave the previously blocked radio enabled.
    if read(&path, "type").as_deref() == Some("bluetooth")
        && read(&path, "soft").as_deref() == Some("0")
    {
        let _ = switch.rewind().and_then(|_| switch.write_all(b"1"));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_controller_requires_a_single_visible_hci0() {
        let root =
            std::env::temp_dir().join(format!("jarvis-hci-{}", crate::settings::rand_hex(8)));
        assert!(!only_hci0(&root));
        fs::create_dir(&root).unwrap();
        assert!(!only_hci0(&root));
        fs::create_dir(root.join("hci0")).unwrap();
        #[cfg(unix)]
        fs::create_dir(root.join("hci0:1")).unwrap();
        assert!(only_hci0(&root));
        fs::create_dir(root.join("hci1")).unwrap();
        assert!(!only_hci0(&root));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_a_known_soft_blocked_controller_can_be_retried() {
        let root =
            std::env::temp_dir().join(format!("jarvis-radio-{}", crate::settings::rand_hex(8)));
        let add = |index: u8, kind: &str, name: &str, soft: &str| {
            let path = root.join(format!("rfkill{index}"));
            fs::create_dir_all(&path).unwrap();
            for (file, value) in [
                ("type", kind),
                ("name", name),
                ("hard", "0"),
                ("soft", soft),
            ] {
                fs::write(path.join(file), value).unwrap();
            }
            path
        };
        let wifi = add(0, "wlan", "wlan0", "1");
        assert!(!retry(&root, || panic!("Wi-Fi")));
        let bt = add(5, "bluetooth", "bt-dev", "1");
        let hci = add(7, "bluetooth", "hci0", "0");
        assert!(!retry(&root, || false));
        assert_eq!(read(&bt, "soft").unwrap(), "1");
        assert!(retry(&root, || true));
        assert_eq!(read(&bt, "soft").unwrap(), "0");
        assert_eq!(read(&wifi, "soft").unwrap(), "1");
        assert!(!retry(&root, || panic!("already unblocked")));
        fs::write(hci.join("soft"), "1").unwrap();
        fs::write(hci.join("hard"), "1").unwrap();
        assert!(!retry(&root, || panic!("hard blocked")));
        fs::write(hci.join("hard"), "0").unwrap();
        fs::write(bt.join("soft"), "1").unwrap();
        assert!(!retry(&root, || panic!("two blocked switches")));
        fs::write(bt.join("soft"), "0").unwrap();
        add(9, "bluetooth", "hci1", "0");
        assert!(!retry(&root, || panic!("ambiguous controller")));
        assert_eq!(read(&hci, "soft").unwrap(), "1");
        fs::remove_dir_all(root).unwrap();
    }
}
