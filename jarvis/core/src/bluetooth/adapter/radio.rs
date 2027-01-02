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

// None means that the hardware cannot be identified safely. Some(None)
// means that a known controller is present and already unblocked.
fn controller(root: &Path) -> Option<Option<PathBuf>> {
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
    (hci || board).then_some(candidate)
}

fn blocked_switch(root: &Path) -> Option<PathBuf> {
    controller(root).flatten()
}

#[cfg(target_os = "linux")]
fn restart_hci(script: &Path, limit: std::time::Duration) -> bool {
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        time::Instant,
    };
    let Ok(mut child) = Command::new(script)
        .arg("restart")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < limit => {
                std::thread::sleep(std::time::Duration::from_millis(25))
            }
            _ => {
                // A stuck init script may be waiting for its own subprocess.
                // We created a private process group for this attempt.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn recover(
    root: &Path,
    hci: &Path,
    model: &str,
    power: impl Fn() -> bool,
    restart: impl FnOnce() -> bool,
) -> bool {
    if power() {
        return true;
    }
    let fallback = || {
        model == "midi"
            && only_hci0(hci)
            && matches!(controller(root), Some(None))
            && restart()
            && power()
    };
    match controller(root) {
        // Keep rollback in retry() if both the normal and firmware recovery fail.
        Some(Some(_)) => retry(root, || power() || fallback()),
        Some(None) => fallback(),
        None => false,
    }
}

#[cfg(target_os = "linux")]
pub(super) fn power_for_pairing(power: impl Fn() -> bool) -> bool {
    recover(
        Path::new("/sys/class/rfkill"),
        Path::new("/sys/class/bluetooth"),
        crate::hardware::station_model().id,
        power,
        || {
            restart_hci(
                Path::new("/etc/init.d/S50hci0"),
                std::time::Duration::from_secs(3),
            )
        },
    )
}

pub(super) fn retry(root: &Path, power_on: impl FnOnce() -> bool) -> bool {
    let Some(path) = blocked_switch(root) else {
        return false;
    };
    let soft = path.join("soft");
    // Open an existing sysfs attribute only.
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
    fn only_a_failed_midi_retry_can_restart_a_single_known_radio() {
        let dir =
            std::env::temp_dir().join(format!("jarvis-recover-{}", crate::settings::rand_hex(8)));
        let bt = dir.join("rfkill5");
        fs::create_dir_all(&bt).unwrap();
        fs::create_dir(dir.join("hci0")).unwrap();
        for (attr, value) in [
            ("type", "bluetooth"),
            ("name", "hci0"),
            ("hard", "0"),
            ("soft", "1"),
        ] {
            fs::write(bt.join(attr), value).unwrap();
        }
        let never = || panic!("unexpected HCI restart");
        assert!(recover(&dir, &dir, "midi", || true, never));
        assert_eq!(read(&bt, "soft").unwrap(), "1");
        assert!(recover(
            &dir,
            &dir,
            "midi",
            || read(&bt, "soft").unwrap() == "0",
            never
        ));
        assert!(!recover(&dir, &dir, "mini3", || false, never));
        let running = std::cell::Cell::new(false);
        assert!(recover(
            &dir,
            &dir,
            "midi",
            || running.get(),
            || {
                running.set(true);
                true
            }
        ));
        fs::write(bt.join("soft"), "1").unwrap();
        assert!(!recover(&dir, &dir, "midi", || false, || false));
        assert_eq!(read(&bt, "soft").unwrap(), "1");
        fs::write(bt.join("hard"), "1").unwrap();
        assert!(!recover(&dir, &dir, "midi", || false, never));
        fs::write(bt.join("hard"), "0").unwrap();
        fs::create_dir(dir.join("hci1")).unwrap();
        assert!(!recover(&dir, &dir, "midi", || false, never));
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stuck_hci_script_is_bounded() {
        use std::{
            os::unix::fs::PermissionsExt,
            time::{Duration, Instant},
        };
        let script = std::env::temp_dir().join(format!(
            "jarvis-hci-script-{}",
            crate::settings::rand_hex(8)
        ));
        fs::write(&script, "#!/bin/sh\nsleep 10\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let start = Instant::now();
        assert!(!restart_hci(&script, Duration::from_millis(100)));
        assert!(start.elapsed() < Duration::from_secs(2));
        fs::remove_file(script).unwrap();
    }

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
