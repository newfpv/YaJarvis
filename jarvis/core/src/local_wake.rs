//! Opt-in for the tested Station 2 firmware. Nothing is written to Quasar.
//! A non-recursive bind of the parent keeps both original models available.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread::sleep,
    time::Duration,
};

const ROOT: &str = "/system/vendor/quasar/spotter_models/activation";
const ORIGINAL: &str = "/tmp/jarvis-wake-original";
const ENABLE: &str = "/data/opt/jarvisd/local-wake-station2";
pub fn enabled() -> bool {
    static ACTIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ACTIVE.get_or_init(|| {
        cfg!(target_os = "linux")
            && Path::new(ENABLE).is_file()
            && crate::hardware::station_model().id == "station2"
            && prepare()
    })
}

fn run(bin: &str, args: &[&str]) -> bool {
    Command::new(bin)
        .args(args)
        .status()
        .is_ok_and(|s| s.success())
}

fn mounted(dst: &str) -> Option<String> {
    let info = fs::read_to_string("/proc/self/mountinfo").ok()?;
    let mut matched = info
        .lines()
        .filter(|l| l.split_whitespace().nth(4) == Some(dst));
    let Some(first) = matched.next() else {
        return Some(String::new());
    };
    if matched.next().is_some() || first.split_whitespace().nth(5)?.split(',').next() != Some("ro")
    {
        return None;
    }
    Some(first.split_whitespace().nth(3)?.to_owned())
}

fn prepare() -> bool {
    let p = Path::new(ORIGINAL);
    match mounted(ORIGINAL).as_deref() {
        Some("") => {
            if mounted(&format!("{ROOT}/alisa")).as_deref() != Some("")
                || mounted(&format!("{ROOT}/yandex")).as_deref() != Some("")
            {
                return false;
            }
            if fs::create_dir(p).is_err() && !fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
                return false;
            }
            if !run("/bin/mount", &["-o", "bind", ROOT, ORIGINAL]) {
                return false;
            }
        }
        Some(src) if src == ROOT => (),
        _ => return false,
    }
    mounted(ORIGINAL).as_deref() == Some(ROOT)
        && [("alisa", 1873223), ("yandex", 588143)]
            .iter()
            .all(|(d, len)| {
                fs::metadata(p.join(d).join("acoustic_model.nnet")).is_ok_and(|m| m.len() == *len)
            })
}

pub fn models(kind: &str) -> Vec<PathBuf> {
    if enabled() {
        vec![Path::new(ORIGINAL).join(kind)]
    } else {
        crate::cmdspot::activation_model_dirs_for(kind)
    }
}

fn baseline() -> &'static str {
    let Ok(buf) = fs::read("/data/quasar/data/user_config.dat") else {
        return "unknown";
    };
    for n in ["alice", "yandex"] {
        if super::configured_wake(&buf, n) == n {
            return n;
        }
    }
    "unknown"
}

fn dir(n: &str) -> &'static str {
    if n == "alice" { "alisa" } else { "yandex" }
}
fn opposite(n: &str) -> &'static str {
    if n == "alice" { "yandex" } else { "alice" }
}

fn overlay(base: &str) -> Option<bool> {
    if !matches!(base, "alice" | "yandex") {
        return None;
    }
    let src = format!("{ROOT}/{}", dir(opposite(base)));
    if !mounted(&src)?.is_empty() {
        return None;
    }
    let actual = mounted(&format!("{ROOT}/{}", dir(base)))?;
    if actual.is_empty() {
        Some(false)
    } else if actual == src {
        Some(true)
    } else {
        None
    }
}

#[cfg(unix)]
fn loaded(path: &Path, base: &str, expected: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = fs::metadata(format!("{ORIGINAL}/{}/acoustic_model.nnet", dir(expected))) else {
        return false;
    };
    let Ok(maps) = fs::read_to_string(path.join("maps")) else {
        return false;
    };
    let mut rows = maps
        .lines()
        .filter(|l| l.contains("/activation/") && l.ends_with("/acoustic_model.nnet"));
    let Some(row) = rows.next() else { return false };
    rows.next().is_none()
        && row.ends_with(&format!(" {ROOT}/{}/acoustic_model.nnet", dir(base)))
        && row
            .split_whitespace()
            .nth(4)
            .and_then(|v| v.parse::<u64>().ok())
            == Some(meta.ino())
}
#[cfg(not(unix))]
fn loaded(_: &Path, _: &str, _: &str) -> bool {
    false
}

pub fn current(path: &Path) -> &'static str {
    let base = baseline();
    let Some(swapped) = overlay(base) else {
        return "unknown";
    };
    let name = if swapped { opposite(base) } else { base };
    if loaded(path, base, name) {
        name
    } else {
        "unknown"
    }
}
fn platform() -> Option<PathBuf> {
    let mut ps = super::voice_daemon_processes();
    let (p, false) = ps.next()? else { return None };
    if ps.next().is_some()
        || !fs::read(p.join("cmdline"))
            .ok()?
            .split(|b| *b == 0)
            .any(|a| a == b"--platformd")
    {
        return None;
    }
    let status = fs::read_to_string(p.join("status")).ok()?;
    let parent = status
        .lines()
        .find_map(|l| l.strip_prefix("PPid:"))?
        .trim()
        .parse::<u32>()
        .ok()?;
    (fs::read_link(format!("/proc/{parent}/exe")).ok()?
        == Path::new("/system/vendor/quasar/quasar_launcher2"))
    .then_some(p)
}
fn apply(base: &str, swap: bool) -> bool {
    let Some(now) = overlay(base) else {
        return false;
    };
    if now == swap {
        return true;
    }
    let dst = format!("{ROOT}/{}", dir(base));
    if swap {
        run(
            "/bin/mount",
            &[
                "-o",
                "bind",
                &format!("{ROOT}/{}", dir(opposite(base))),
                &dst,
            ],
        )
    } else {
        run("/bin/umount", &["-l", &dst])
    }
}

fn restart(p: &Path) -> bool {
    if platform().as_deref() != Some(p) {
        return false;
    }
    let Some(pid) = p
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&n| n > 1)
    else {
        return false;
    };
    #[cfg(unix)]
    // SAFETY: the single positive PID belongs to the supervised platformd above.
    unsafe {
        libc::kill(pid, libc::SIGTERM) == 0
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}
fn wait(name: &str) -> bool {
    for _ in 0..35 {
        sleep(Duration::from_secs(1));
        if super::factory_wake() == name {
            sleep(Duration::from_secs(1));
            if super::factory_wake() == name {
                return true;
            }
        }
    }
    false
}
pub fn switch(from: &str, to: &str) -> bool {
    if !enabled() || !matches!((from, to), ("alice", "yandex") | ("yandex", "alice")) {
        return false;
    }
    let base = baseline();
    let Some(p) = platform() else { return false };
    if current(&p) != from || !apply(base, base != to) {
        return false;
    }
    let signalled = restart(&p);
    if signalled && wait(to) {
        return true;
    }
    log::warn!("Hybrid: rollback to {from}");
    if apply(base, base != from) && signalled {
        if let Some(proc) = platform() {
            let _ = restart(&proc);
        }
        let _ = wait(from);
    }
    false
}
#[test]
fn guards() {
    assert_eq!(opposite("alice"), "yandex");
    assert_eq!(dir(opposite("yandex")), "alisa");
    assert_eq!(overlay("unknown"), None);
    assert!(!switch("unknown", "alice"));
}
