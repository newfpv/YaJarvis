//! Сведения о прошивке колонки для отчёта баг-репорта: версия Quasar, Factory-образ, ОС, сборка ядра и безопасные параметры загрузки.

use regex_lite::Regex;
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const MAX_META_BYTES: usize = 16 << 10;
const MAX_SWUPDATE_BYTES: usize = 64 << 10;
const MAX_QUASAR_CFG_BYTES: usize = 128 << 10;
const MAX_INIT_SCRIPTS: usize = 60;

const OS_RELEASE_KEYS: &[&str] = &[
    "PRETTY_NAME",
    "VERSION",
    "VERSION_ID",
    "BUILD_ID",
    "BUILD_TYPE",
    "VARIANT",
    "VARIANT_ID",
    "IMAGE_ID",
    "IMAGE_VERSION",
];

const BUILD_PROP_EXACT: &[&str] = &[
    "ro.build.display.id",
    "ro.build.id",
    "ro.build.version.incremental",
    "ro.build.version.release",
    "ro.build.version.sdk",
    "ro.build.type",
    "ro.build.tags",
    "ro.build.description",
    "ro.build.fingerprint",
    "ro.build.date",
    "ro.product.model",
    "ro.product.device",
    "ro.product.name",
    "ro.product.board",
    "ro.product.manufacturer",
    "ro.hardware",
    "ro.board.platform",
];

const BUILD_PROP_PREFIXES: &[&str] = &[
    "ro.yndx.",
    "ro.yandex.",
    "ro.quasar.",
    "ro.factory.",
    "ro.firmware.",
];

const FORBIDDEN_PROP_WORDS: &[&str] = &[
    "serial",
    "deviceid",
    "device_id",
    "mac",
    "uuid",
    "token",
    "secret",
    "password",
    "key",
    "wifi",
    "ssid",
    "puid",
    "uid",
];

const BOOT_EXACT: &[&str] = &[
    "androidboot.bootloader",
    "androidboot.hardware",
    "androidboot.verifiedbootstate",
    "androidboot.slot_suffix",
    "androidboot.rh_unlock",
    "androidboot.rpmb_state",
    "androidboot.mode",
    "androidboot.localization",
    "root",
    "rootfstype",
    "ubi.mtd",
];

const BOOT_PREFIXES: &[&str] = &["androidboot.factory", "androidboot.flavor", "factory"];

const FORBIDDEN_BOOT_WORDS: &[&str] = &[
    "serial",
    "deviceid",
    "device_id",
    "mac",
    "ethaddr",
    "wifi",
    "ssid",
    "token",
    "secret",
    "password",
    "key",
    "uid",
    "puid",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FirmwareInfo {
    pub summary: String,
    pub variant: String,
    pub section: String,
}

fn join(root: &Path, rel: &str) -> PathBuf {
    root.join(rel.trim_start_matches('/'))
}

fn read_capped(path: &Path, max: usize) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(max as u64).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn first_line_from(root: &Path, paths: &[&str]) -> Option<String> {
    paths.iter().find_map(|rel| {
        let text = read_capped(&join(root, rel), MAX_META_BYTES)?;
        text.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned)
    })
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cap_chars(text: &str, limit: usize) -> String {
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i >= limit {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn parse_os_release_map(text: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for &key in OS_RELEASE_KEYS {
        let val = text.lines().find_map(|line| {
            let line = line.trim();
            let raw = line.strip_prefix(key)?.strip_prefix('=')?;
            let clean = raw.trim().trim_matches(['"', '\'']).trim();
            (!clean.is_empty()).then(|| clean.to_owned())
        });
        if let Some(v) = val {
            out.push((key, v));
        }
    }
    out
}

/// Короткая сводка сборки ОС из `/etc/os-release` (совместима с `diagnostics::firmware_build`).
pub(crate) fn os_release_summary(os_release: &str) -> String {
    let fields = parse_os_release_map(os_release);
    let get = |name: &str| fields.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str());
    let system = [get("PRETTY_NAME"), get("BUILD_TYPE")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    match get("BUILD_ID") {
        Some(build) if system.is_empty() => build.into(),
        Some(build) => format!("{build} ({system})"),
        None => system,
    }
}

fn allowed_build_prop(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if FORBIDDEN_PROP_WORDS.iter().any(|bad| lower.contains(bad)) {
        return false;
    }
    BUILD_PROP_EXACT.contains(&lower.as_str())
        || BUILD_PROP_PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
}

fn collect_build_props(root: &Path) -> BTreeMap<String, String> {
    let mut props = BTreeMap::new();
    for rel in [
        "/system/build.prop",
        "/vendor/build.prop",
        "/system/vendor/build.prop",
        "/product/build.prop",
        "/default.prop",
    ] {
        let Some(text) = read_capped(&join(root, rel), MAX_META_BYTES * 2) else {
            continue;
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            if !val.is_empty() && allowed_build_prop(key) {
                props.entry(key.to_owned()).or_insert_with(|| cap_chars(val, 200));
            }
        }
    }
    props
}

fn parse_device_type(cfg: &str) -> Option<String> {
    let idx = cfg.find("\"deviceType\"")?;
    let rest = &cfg[idx + "\"deviceType\"".len()..];
    let rest = &rest[rest.find(':')? + 1..];
    let rest = &rest[rest.find('"')? + 1..];
    let val = rest[..rest.find('"')?].trim();
    (!val.is_empty()).then(|| val.to_owned())
}

fn collect_device_tree(root: &Path) -> String {
    let mut parts = Vec::new();
    for (label, rel) in [
        ("model", "/proc/device-tree/model"),
        ("compatible", "/proc/device-tree/compatible"),
        ("amlogic_dt_id", "/proc/device-tree/amlogic-dt-id"),
    ] {
        if let Some(raw) = read_capped(&join(root, rel), 4096) {
            let clean = collapse_ws(&raw.replace('\0', " "));
            if !clean.is_empty() {
                parts.push(format!("{label}={clean}"));
            }
        }
    }
    if let Some(cfg) = read_capped(&join(root, "/system/vendor/quasar/quasar.cfg"), MAX_QUASAR_CFG_BYTES)
        && let Some(device_type) = parse_device_type(&cfg)
    {
        parts.push(format!("deviceType={device_type}"));
    }
    parts.join("; ")
}

fn collect_kernel_build(root: &Path) -> String {
    let Some(raw) = read_capped(&join(root, "/proc/version"), 4096) else {
        return String::new();
    };
    let line = raw.lines().next().unwrap_or("").trim();
    let re = Regex::new(r"\([^()]*@[^()]*\)").expect("kernel user@host regex");
    cap_chars(&collapse_ws(&re.replace_all(line, "")), 300)
}

fn allowed_boot_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if FORBIDDEN_BOOT_WORDS.iter().any(|bad| lower.contains(bad)) {
        return false;
    }
    BOOT_EXACT.contains(&lower.as_str())
        || BOOT_PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
}

fn collect_boot_params(root: &Path) -> Vec<(String, String)> {
    let Some(raw) = read_capped(&join(root, "/proc/cmdline"), 8192) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for tok in raw.split_whitespace() {
        let (key, val) = match tok.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => (tok.trim(), ""),
        };
        if !key.is_empty() && allowed_boot_key(key) {
            out.push((key.to_owned(), val.to_owned()));
        }
    }
    out
}

fn strip_swupdate_prefix(line: &str) -> &str {
    match line.rsplit_once("] :") {
        Some((_, rest)) => rest.trim(),
        None => line.trim(),
    }
}

fn collect_ota(root: &Path) -> (String, String, String) {
    let mut parts = Vec::new();
    let mut swupdate_text = String::new();
    let mut sw_versions = String::new();

    if let Some(log) = read_capped(&join(root, "/ota/swupdate.log"), MAX_SWUPDATE_BYTES) {
        let mut swupdate_ver = None;
        let mut running_on = None;
        let mut description = None;
        let mut hw_rev = None;
        let mut pkg_ver = None;
        for line in log.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if swupdate_ver.is_none() && line.starts_with("SWUpdate ") {
                swupdate_ver = Some(cap_chars(line, 120));
            }
            let body = strip_swupdate_prefix(line);
            if body.starts_with("Running on ") {
                running_on = Some(cap_chars(body, 120));
            } else if body.starts_with("Description ") {
                description = Some(cap_chars(body, 120));
            } else if body.starts_with("Accepted Hw Revision") {
                hw_rev = Some(cap_chars(body, 120));
            } else if body.starts_with("Version ") {
                pkg_ver = Some(cap_chars(body, 80));
            }
        }
        let found: Vec<String> = [swupdate_ver, running_on, description, hw_rev, pkg_ver]
            .into_iter()
            .flatten()
            .collect();
        if !found.is_empty() {
            swupdate_text = found.join(" | ");
            parts.push(swupdate_text.clone());
        }
    }
    if let Some(status) = read_capped(&join(root, "/ota/swupdate.status"), 128) {
        let st = status.trim();
        if !st.is_empty() {
            parts.push(format!("status={}", cap_chars(st, 40)));
        }
    }
    if let Some(vers) = read_capped(&join(root, "/etc/sw-versions"), 4096) {
        let joined = vers
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        if !joined.is_empty() {
            sw_versions = cap_chars(&joined, 300);
            parts.push(format!("sw_versions={sw_versions}"));
        }
    }
    if let Some(fw_ver) = read_capped(&join(root, "/data/fw_version"), 512) {
        let clean = collapse_ws(&fw_ver);
        if !clean.is_empty() {
            parts.push(cap_chars(&clean, 160));
        }
    }
    let has_noupdate = join(root, "/data/opt/yandex-noupdate.sh").exists();
    let script_blocked = read_capped(&join(root, "/system/vendor/quasar/device_ota_update.sh"), 4096)
        .is_some_and(|s| s.contains("noupdate") || s.contains("exit 0"));
    let ota_blocked = has_noupdate || script_blocked;
    parts.push(format!("ota_blocked={ota_blocked}"));

    (parts.join("; "), swupdate_text, sw_versions)
}

fn collect_rootfs_mounts(root: &Path) -> Vec<String> {
    let Some(raw) = read_capped(&join(root, "/proc/mounts"), MAX_META_BYTES) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let mut cols = line.split_whitespace();
        let (Some(_src), Some(mp), Some(fstype), Some(opts)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let interesting = matches!(mp, "/" | "/system" | "/vendor" | "/data" | "/ota")
            || mp.starts_with("/system/vendor/quasar/");
        if !interesting {
            continue;
        }
        let rw = opts
            .split(',')
            .find(|o| matches!(*o, "ro" | "rw"))
            .unwrap_or("?");
        out.push(format!("{mp} {fstype} {rw}"));
    }
    out
}

fn collect_quasar_binaries(root: &Path) -> Vec<String> {
    let qdir = join(root, "/system/vendor/quasar");
    let mut out = Vec::new();
    if let Ok(meta) = fs::metadata(qdir.join("maind")) {
        let stamp = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| jiff::Timestamp::from_second(d.as_secs() as i64).ok())
            .map(|ts| ts.to_string())
            .unwrap_or_else(|| "?".into());
        out.push(format!("maind={}B({stamp})", meta.len()));
    }
    for name in ["quasar_launcher2", "quasar_launcher", "bulbik", "zigbee", "matter"] {
        if qdir.join(name).exists() {
            out.push(name.to_owned());
        }
    }
    out
}

fn collect_firmware_mods(root: &Path) -> String {
    let mut mods = Vec::new();
    let mut init_scripts = Vec::new();
    if let Ok(rd) = fs::read_dir(join(root, "/etc/init.d")) {
        for entry in rd.flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                init_scripts.push(name);
            }
        }
        init_scripts.sort();
    }
    let has_init = |needle: &str| init_scripts.iter().any(|n| n.to_ascii_lowercase().contains(needle));

    if join(root, "/data/opt/yandex-noupdate.sh").exists() {
        mods.push("yandex-noupdate");
    }
    if join(root, "/usr/sbin/dropbear").exists() || has_init("dropbear") {
        mods.push("dropbear");
    }
    if join(root, "/usr/sbin/sshd").exists() || has_init("sshd") {
        mods.push("sshd");
    }
    if join(root, "/data/opt/yapanel").exists() || has_init("yapanel") {
        mods.push("yapanel");
    }

    let mut parts = Vec::new();
    if !mods.is_empty() {
        parts.push(mods.join(", "));
    }
    if !init_scripts.is_empty() && init_scripts.len() <= MAX_INIT_SCRIPTS {
        parts.push(format!("init.d=[{}]", init_scripts.join(", ")));
    }
    parts.join("; ")
}

fn find_factory_token(text: &str) -> Option<String> {
    let re = Regex::new(r"(?i)(?:^|[^a-z0-9])(factory(?:[-_.][a-z0-9]+)*)").expect("factory token regex");
    re.captures(text).map(|c| c[1].to_ascii_lowercase())
}

fn collect_marker_files(root: &Path) -> Vec<(String, String)> {
    let mut markers = Vec::new();
    for dir_rel in ["/etc", "/system/vendor/quasar"] {
        let Ok(rd) = fs::read_dir(join(root, dir_rel)) else {
            continue;
        };
        let mut paths = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.to_ascii_lowercase().contains("factory") {
                paths.push((format!("{dir_rel}/{name}"), entry.path()));
            }
        }
        paths.sort_by(|a, b| a.0.cmp(&b.0));
        for (display, path) in paths {
            let line = if path.is_file() {
                read_capped(&path, 200)
                    .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            markers.push((display, line));
        }
    }
    for rel in ["/etc/build-info", "/etc/firmware_version"] {
        if let Some(line) = first_line_from(root, &[rel]) {
            markers.push((rel.to_owned(), cap_chars(&line, 200)));
        }
    }
    markers
}

pub(crate) fn collect() -> FirmwareInfo {
    collect_from(Path::new("/"))
}

pub(crate) fn collect_from(root: &Path) -> FirmwareInfo {
    let vfull = first_line_from(root, &["/system/vendor/quasar/version_full", "/vendor/quasar/version_full"]);
    let qver = first_line_from(
        root,
        &[
            "/system/vendor/quasar/VERSION",
            "/vendor/quasar/VERSION",
            "/system/vendor/quasar/version",
            "/system/vendor/quasar/BUILD",
            "/etc/yandex-release",
            "/etc/version",
        ],
    );
    let os_raw = read_capped(&join(root, "/etc/os-release"), MAX_META_BYTES)
        .or_else(|| read_capped(&join(root, "/usr/lib/os-release"), MAX_META_BYTES))
        .unwrap_or_default();
    let os_fields = parse_os_release_map(&os_raw);
    let os_get = |k: &str| os_fields.iter().find(|(name, _)| *name == k).map(|(_, v)| v.as_str());
    let os_sum = os_release_summary(&os_raw);

    let props = collect_build_props(root);
    let device_tree = collect_device_tree(root);
    let kernel_build = collect_kernel_build(root);
    let boot = collect_boot_params(root);
    let (ota_line, swupdate_text, sw_versions) = collect_ota(root);
    let mounts = collect_rootfs_mounts(root);
    let bins = collect_quasar_binaries(root);
    let mods = collect_firmware_mods(root);
    let markers = collect_marker_files(root);

    // Поиск Factory-образа строго по разрешённым источникам (quasar.cfg не сканируем).
    let mut factory_hits: Vec<(String, String)> = Vec::new();
    let mut push_hit = |source: String, text: &str| {
        if let Some(tok) = find_factory_token(text) {
            factory_hits.push((tok, source));
        }
    };
    if let Some(v) = &vfull {
        push_hit("version_full".into(), v);
    }
    for key in ["BUILD_TYPE", "VERSION", "PRETTY_NAME", "IMAGE_ID", "IMAGE_VERSION", "VARIANT", "VARIANT_ID"] {
        if let Some(val) = os_get(key) {
            push_hit(format!("os-release:{key}"), val);
        }
    }
    for (k, v) in &props {
        let low = k.to_ascii_lowercase();
        let is_src = matches!(
            low.as_str(),
            "ro.build.display.id" | "ro.build.type" | "ro.build.tags" | "ro.build.description" | "ro.build.fingerprint"
        ) || ["ro.factory.", "ro.yandex.", "ro.yndx.", "ro.quasar."]
            .iter()
            .any(|p| low.starts_with(p));
        if is_src {
            push_hit(format!("build.prop:{k}"), v);
        }
    }
    if !swupdate_text.is_empty() {
        push_hit("swupdate.log".into(), &swupdate_text);
    }
    if !sw_versions.is_empty() {
        push_hit("sw-versions".into(), &sw_versions);
    }
    for (path, line) in &markers {
        if !line.is_empty() {
            push_hit(path.clone(), line);
        } else if path.to_ascii_lowercase().contains("factory") {
            push_hit(path.clone(), path);
        }
    }
    for (k, v) in &boot {
        let low = k.to_ascii_lowercase();
        if low == "androidboot.mode"
            || low.starts_with("androidboot.factory")
            || low.starts_with("androidboot.flavor")
            || low.starts_with("factory")
        {
            push_hit(format!("cmdline:{k}"), &format!("{k}={v}"));
        }
    }

    let build_type = os_get("BUILD_TYPE")
        .or_else(|| props.get("ro.build.type").map(String::as_str))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let (variant, factory_image) = if let Some((best_tok, best_src)) = factory_hits
        .iter()
        .find(|(tok, _)| tok.len() > "factory".len())
        .or_else(|| factory_hits.first())
    {
        let mut details = vec![best_src.clone()];
        for (path, line) in &markers {
            if !line.is_empty() && path != best_src && line.to_ascii_lowercase().contains("factory") {
                details.push(format!("{path}={line}"));
            }
        }
        (best_tok.clone(), format!("{best_tok} ({})", details.join("; ")))
    } else if let Some(bt) = build_type.as_deref() {
        if bt == "userdebug" || bt == "eng" {
            (bt.to_owned(), format!("не обнаружен (сборка {bt})"))
        } else if bt == "user" {
            ("user".to_owned(), "не обнаружен (обычная прошивка user)".to_owned())
        } else {
            (bt.to_owned(), format!("не обнаружен (сборка {bt})"))
        }
    } else {
        (String::new(), "не обнаружен".to_owned())
    };

    let android_sum = match (props.get("ro.build.display.id"), props.get("ro.build.type")) {
        (Some(d), Some(t)) => format!("{d}, {t}"),
        (Some(d), None) => d.clone(),
        (None, Some(t)) => t.clone(),
        (None, None) => String::new(),
    };
    let os_part = if !os_sum.is_empty() { os_sum } else { android_sum };
    let summary = match (vfull.as_deref(), os_part.as_str()) {
        (Some(v), p) if !p.is_empty() => format!("{v} ({p})"),
        (Some(v), _) => v.to_owned(),
        (None, p) if !p.is_empty() => p.to_owned(),
        (None, _) => qver.clone().unwrap_or_default(),
    };

    let mut lines = Vec::new();
    lines.push(format!("quasar_version_full: {}", vfull.as_deref().unwrap_or("(нет)")));
    lines.push(format!("quasar_version: {}", qver.as_deref().unwrap_or("(нет)")));
    lines.push(format!("factory_image: {factory_image}"));
    if !os_fields.is_empty() {
        let formatted = os_fields
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!("os_release: {formatted}"));
    }
    if !props.is_empty() {
        let formatted = props
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        lines.push(format!("android_build: {formatted}"));
    }
    if !device_tree.is_empty() {
        lines.push(format!("device_tree: {device_tree}"));
    }
    if !kernel_build.is_empty() {
        lines.push(format!("kernel_build: {kernel_build}"));
    }
    if !boot.is_empty() {
        let formatted = boot
            .iter()
            .map(|(k, v)| if v.is_empty() { k.clone() } else { format!("{k}={v}") })
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!("boot: {formatted}"));
    }
    if !ota_line.is_empty() {
        lines.push(format!("ota: {ota_line}"));
    }
    if !mounts.is_empty() {
        lines.push(format!("rootfs_mounts: {}", mounts.join("; ")));
    }
    if !bins.is_empty() {
        lines.push(format!("quasar_binaries: {}", bins.join(", ")));
    }
    if !mods.is_empty() {
        lines.push(format!("firmware_mods: {mods}"));
    }

    FirmwareInfo {
        summary,
        variant,
        section: lines.join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::diagnostics::{ReportData, render_report, scrub_personal};
    use serde_json::json;
    use std::fs;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jarvis-fw-{tag}-{}", crate::settings::rand_hex(6)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_file(root: &Path, rel: &str, content: &[u8]) {
        let path = root.join(rel.trim_start_matches('/'));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn sample_report(fw: &FirmwareInfo) -> ReportData {
        ReportData {
            timestamp: "2026-12-29T02:00:00Z".into(),
            version: "0.11.9-pre.1".into(),
            arch: "arm64".into(),
            model_name: "Яндекс Станция Миди".into(),
            model_id: "midi".into(),
            uptime_s: 100,
            no_alice: false,
            mic_online: true,
            mic_delivery: String::new(),
            mic_muted: false,
            mic_why: String::new(),
            mic_seen: String::new(),
            mic_diag: String::new(),
            mic_diag_age_s: None,
            leds_available: true,
            wake_model_ready: true,
            speaker_volume: 10,
            free_data_mb: 1000,
            firmware: fw.summary.clone(),
            firmware_variant: fw.variant.clone(),
            profiles_count: 1,
            active_engine: "gemini".into(),
            active_model: "gemini-live".into(),
            active_classic: false,
            active_idle_s: 8.0,
            active_stt_silence_s: 0.7,
            active_stt_engine: String::new(),
            active_llm_engine: String::new(),
            active_tts_engine: String::new(),
            wake_enabled: true,
            wake_sensitivity: 5,
            wake_check: false,
            wake_interrupt: true,
            wake_reply_enabled: true,
            voice_error_alice: true,
            mic_boost_db: 0,
            mic_gain_db: 0,
            own_voice: String::new(),
            follow_up_s: 6.0,
            train_mode: false,
            train_voice_review: false,
            lan_only: true,
            home_via: "alice".into(),
            radio_off: false,
            gemini_keys_count: 0,
            eleven_keys_count: 0,
            has_openai: false,
            has_grok: false,
            has_chatgpt: false,
            has_vless: false,
            vless_error: String::new(),
            vpn_subscriptions_count: 0,
            vpn_enabled_services: vec![],
            initial_audio: json!({}),
            plugins: json!({}),
            telemetry: None,
            jarvis_log: Ok(vec![]),
            alice_log: Ok(vec![]),
            media_log: Ok(vec![]),
            sections: vec![("firmware".into(), fw.section.clone())],
            private_words: vec![],
        }
    }

    #[test]
    fn midi_stock_buildroot_reports_full_composition_without_serial_or_email() {
        let root = temp_root("midi");
        write_file(&root, "/system/vendor/quasar/version_full", b"0.379.1.10.4923786594.20261207.170\n");
        write_file(&root, "/system/vendor/quasar/VERSION", b"3.21\n");
        write_file(&root, "/etc/os-release", b"NAME=Buildroot\nVERSION=-g32038a65\nID=buildroot\nVERSION_ID=2023.11.1\nPRETTY_NAME=\"Buildroot 2023.11.1\"\nBUILD_ID=4923786594\nBUILD_TYPE=user\n");
        write_file(&root, "/proc/cmdline", b"console= root=PARTLABEL=system ro androidboot.bootloader=01.01.261207.153021 androidboot.hardware=amlogic androidboot.localization=RU.RU androidboot.wificountrycode=US androidboot.serialno=R104WGC005FD4T androidboot.rh_unlock=0 androidboot.verifiedbootstate=green\n");
        write_file(&root, "/proc/version", b"Linux version 5.4.180 (sandbox@sandbox4570-18-04-12074239767-0) (aarch64-linux-gnu-gcc 6.3.1) #2 SMP PREEMPT Mon Dec 7 15:30:05 MSK 2026\n");
        write_file(&root, "/proc/device-tree/model", b"Yandex Cucumber Revision C EMMC 4 GiB\0");
        write_file(&root, "/proc/device-tree/compatible", b"yandex,cucumber-4g\0yandex,cucumber\0amlogic,a5\0");
        write_file(&root, "/proc/device-tree/amlogic-dt-id", b"a5_cucumber_4g\0");
        write_file(&root, "/system/vendor/quasar/quasar.cfg", br#"{ "common": { "deviceType": "cucumber" }, "hybrid_request_factory": {} }"#);
        write_file(&root, "/ota/swupdate.log", b"SWUpdate v2023.05 (Buildroot -g83ab7c4b)\n[INFO ] : SWUPDATE running :  [main] : Running on cucumber Revision encrypt\n[TRACE] : SWUPDATE running :  [get_common_fields] : Version 1.0\n[TRACE] : SWUPDATE running :  [get_common_fields] : Description Cucumber firmware update\n[TRACE] : SWUPDATE running :  [parse_hw_compatibility] : Accepted Hw Revision : encrypt\n");
        write_file(&root, "/ota/swupdate.status", b"0\n");
        write_file(&root, "/data/fw_version", b"fw_version: data = 47.17, number = 0x6699\n");
        write_file(&root, "/data/opt/yandex-noupdate.sh", b"#!/bin/sh\n");
        write_file(&root, "/system/vendor/quasar/device_ota_update.sh", b"#!/bin/sh\n# disabled by yandex-noupdate.sh\nexit 0\n");
        write_file(&root, "/proc/mounts", b"/dev/root / ext4 ro,relatime 0 0\n/dev/ota /ota ext4 rw,noatime 0 0\n/dev/data /data ext4 rw,noatime 0 0\ntmpfs /tmp tmpfs rw 0 0\ntmpfs /system/vendor/quasar/launch.json tmpfs rw,relatime 0 0\n");
        write_file(&root, "/system/vendor/quasar/maind", b"ELF");
        write_file(&root, "/system/vendor/quasar/quasar_launcher2", b"ELF");
        fs::create_dir_all(root.join("system/vendor/quasar/zigbee")).unwrap();
        write_file(&root, "/etc/init.d/S96jarvisd", b"");
        write_file(&root, "/etc/init.d/S97quasar", b"");

        let fw = collect_from(&root);
        let report = render_report(&sample_report(&fw), &[]);

        assert_eq!(fw.variant, "user");
        assert!(fw.summary.contains("0.379.1.10.4923786594.20261207.170"));
        assert!(fw.summary.contains("4923786594"));
        assert!(report.contains("firmware_variant: user"));
        assert!(report.contains("[firmware]"));
        assert!(report.contains("quasar_version_full: 0.379.1.10.4923786594.20261207.170"));
        assert!(report.contains("quasar_version: 3.21"));
        assert!(report.contains("factory_image: не обнаружен (обычная прошивка user)"));
        assert!(report.contains("VERSION=-g32038a65"));
        assert!(report.contains("Yandex Cucumber Revision C EMMC 4 GiB"));
        assert!(report.contains("deviceType=cucumber"));
        assert!(report.contains("ota_blocked=true"));
        assert!(report.contains("Cucumber firmware update"));
        assert!(report.contains("47.17"));
        assert!(report.contains("SWUpdate v2023.05"));
        assert!(report.contains("/system/vendor/quasar/launch.json tmpfs rw"));
        assert!(!report.contains("/tmp tmpfs"));
        assert!(report.contains("yandex-noupdate"));
        assert!(report.contains("S96jarvisd"));
        assert!(report.contains("maind=3B("));
        assert!(report.contains("zigbee"));
        assert!(!report.contains("R104WGC005FD4T"));
        assert!(!report.contains("wificountrycode"));
        assert!(!report.contains("[EMAIL]"));
        assert!(!report.contains("sandbox@"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn factory_buildroot_image_is_detected_and_version_survives_scrub() {
        let root = temp_root("factory");
        write_file(&root, "/system/vendor/quasar/version_full", b"0.13.1.36.1234567890.20250410.factory-13\n");
        write_file(&root, "/etc/os-release", b"PRETTY_NAME=\"Buildroot 2023.11.1\"\nBUILD_ID=1234567890\nBUILD_TYPE=userdebug\n");
        write_file(&root, "/etc/factory-version", b"cucumber-factory-13\n");

        let fw = collect_from(&root);
        let report = render_report(&sample_report(&fw), &[]);

        assert!(fw.variant.contains("factory-13"), "variant={}", fw.variant);
        assert!(fw.section.contains("factory_image: factory-13"), "section={}", fw.section);
        assert!(report.contains("0.13.1.36.1234567890.20250410.factory-13"), "report={report}");
        assert!(!report.contains("[IP].1234567890"), "version scrubbed as IP: {report}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn lite_ubifs_strips_serial_and_device_id() {
        let root = temp_root("lite");
        write_file(&root, "/system/vendor/quasar/version_full", b"0.369.1.46.4778262442.20261013.297\n");
        write_file(&root, "/system/vendor/quasar/VERSION", b"3.21\n");
        write_file(&root, "/etc/os-release", b"NAME=Buildroot\nVERSION=2020.02.1-ge4999fe\nID=buildroot\nVERSION_ID=2020.02.1\nPRETTY_NAME=\"Buildroot 2020.02.1\"\nBUILD_ID=4778262442\nBUILD_TYPE=user\n");
        write_file(&root, "/proc/cmdline", b"androidboot.serialno=LR00000000000022137700004fe26f2b androidboot.deviceid=LR00000000000022137700004fe26f2b androidboot.localization=RU.RU androidboot.rpmb_state=0 androidboot.rh_unlock=0 ubi.mtd=system root=ubi0:rootfs rootfstype=ubifs ubi.mtd=bkupgrade\n");
        write_file(&root, "/proc/device-tree/model", b"Yandex Station Micro v1.2\0");

        let fw = collect_from(&root);
        let report = render_report(&sample_report(&fw), &[]);

        assert_eq!(fw.variant, "user");
        assert!(report.contains("0.369.1.46.4778262442.20261013.297"));
        assert!(report.contains("rootfstype=ubifs"));
        assert!(report.contains("ubi.mtd=system"));
        assert!(report.contains("ubi.mtd=bkupgrade"));
        assert!(report.contains("Yandex Station Micro v1.2"));
        assert!(!report.contains("LR0000"));
        assert!(!report.contains("deviceid"));
        assert!(!report.contains("serialno"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn android_build_prop_uses_allowlist_and_detects_factory() {
        let root = temp_root("android");
        write_file(&root, "/system/build.prop", b"# comment\nro.build.display.id=yandexstation_2-factory-9\nro.build.id=PQ3A\nro.build.type=factory\nro.build.version.release=9\nro.build.fingerprint=yandex/station2:9/PQ3A:factory/release-keys\nro.yndx.quasar.platform=yandexstation_2\nro.serialno=SECRET123\nro.yndx.device_id=DEV999\npersist.wifi.password=pw123\nro.quasar.secret_token=tok999\n");

        let fw = collect_from(&root);
        let report = render_report(&sample_report(&fw), &[]);

        assert!(fw.variant.contains("factory-9") || fw.variant == "factory", "variant={}", fw.variant);
        assert!(report.contains("android_build:"));
        assert!(report.contains("ro.build.display.id=yandexstation_2-factory-9"));
        assert!(report.contains("ro.yndx.quasar.platform=yandexstation_2"));
        assert!(report.contains("factory_image: factory-9"));
        for secret in ["SECRET123", "DEV999", "pw123", "tok999", "ro.serialno", "device_id", "wifi.password", "secret_token"] {
            assert!(!report.contains(secret), "leaked `{secret}` in `{report}`");
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn scrub_personal_keeps_zero_prefixed_versions_and_masks_ips() {
        let text = "v1=0.13.1.36.1234567890.20250410.factory-13 v2=0.170.1.28 ip1=192.168.1.50 ip2=10.0.0.1";
        let out = scrub_personal(text, &[]);
        assert!(out.contains("0.13.1.36.1234567890.20250410.factory-13"), "{out}");
        assert!(out.contains("0.170.1.28"), "{out}");
        assert!(!out.contains("192.168.1.50"), "{out}");
        assert!(!out.contains("10.0.0.1"), "{out}");
        assert!(out.contains("ip1=[IP] ip2=[IP]"), "{out}");
    }
}
