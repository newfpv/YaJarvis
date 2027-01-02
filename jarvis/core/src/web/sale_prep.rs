use super::{App, bad, reply};
use axum::{Json, extract::State, http::StatusCode, response::Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
pub struct PrepareForSaleReq {
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default = "default_true")]
    pub reset_alice: bool,
    #[serde(default = "default_true")]
    pub reset_wifi: bool,
    #[serde(default)]
    pub remove_plugins: bool,
}

#[derive(Deserialize)]
pub struct RebindAliceReq {
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Clone)]
pub(crate) struct MaintenanceCtx {
    pub store: crate::settings::Store,
    pub plugins: std::sync::Arc<crate::plugins::Host>,
    pub data_dir: PathBuf,
    pub sale_prep_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SalePrepOptions {
    pub reset_alice: bool,
    pub reset_wifi: bool,
    pub remove_plugins: bool,
}

impl From<&PrepareForSaleReq> for SalePrepOptions {
    fn from(req: &PrepareForSaleReq) -> Self {
        Self {
            reset_alice: req.reset_alice,
            reset_wifi: req.reset_wifi || req.reset_alice,
            remove_plugins: req.remove_plugins,
        }
    }
}

#[derive(Clone, Debug, Default)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct SalePrepReport {
    pub removed_jarvis: usize,
    pub removed_alice: usize,
    pub wifi_reset: bool,
    pub bluetooth_cleared: bool,
    pub errors: Vec<String>,
}

pub(crate) const PRESERVE_JARVIS_FILES: &[&str] = &[
    "jarvisd",
    "jarvis-supervisor",
    "jarvisd.sh",
    "S98jarvisd",
    "vqe_tap.so",
    "spotcmd",
    "mini1-pcm",
    "jarvis-vqe",
    "jarvis-bio",
    "wake.bin",
    "oww.bin",
    "wake_oww.bin",
    "jarvisd.next-rust",
    "jarvisd.prev-rust",
    "jarvis-supervisor.new",
    "vqe_tap.so.new",
    "jarvis-vqe.new",
    "jarvis-bio.new",
];

const WIPE_JARVIS_ITEMS: &[&str] = &[
    "settings.json",
    "secrets.key",
    "settings.json.tmp",
    super::auth::SESSIONS_FILE,
    "panel-sessions.write",
    "speaker-group.json",
    "speaker-home.json",
    "speaker-sync",
    "mic-muted",
    "mic-adc-cut",
    "settings.json.bak",
    "seed.json",
    "chatgpt-chat.json",
    "chatgpt-chat.bak.json",
    "chatgpt-chat-archive.jsonl",
    "profile-memory",
    "gemini-quota.json",
    "mcp-tools.json",
    "timers.json",
    "delayed.json",
    "timers-missed.json",
    "timers-notes.json",
    "voiceprints.json",
    "libtflite.so",
    "bio_lingware",
    "music-recent.json",
    "music-blocklist.json",
    "counter.json",
    "restore-plugins.json",
    ".restore-transaction",
    "home-devices.json",
    "home-scenarios.json",
    "zigbee-devices",
    "update-rust.json",
    "update-rust.error",
    "wake-profiles.json",
    "wake-profiles",
    "training",
    "backups",
    "maintenance.json",
    "cache",
    "sounds-custom",
    "alarm-sound.bin",
    "alarm-sound.json",
    "alarm-sounds",
    "scenario-sounds",
    "voice-samples",
    "wake-replies",
    "ha-phrases",
    "say-cache",
    "speaker-volume",
    "alice-level",
    "night-level",
    "jarvisd.log",
    "jarvisd.prev.log",
    "boot.log",
    "panel-port",
    "journal",
    "remote-access.json",
    "wireguard.conf",
    "xray.json",
    "adb.lan-closed",
    "ssh.lan-closed",
    "panel",
    "panel-tls.crt",
    "panel-tls.key",
    "panel-tls.json",
];

const WIPE_PLUGIN_USER_ITEMS: &[&str] = &[
    "data.json",
    "settings.json",
    "cookies.txt",
    "token.json",
    "tokens.json",
    "state.json",
    "history.json",
    "cache.json",
    "data",
];

const PRESERVE_ALICE_DATA: &[&str] = &[
    "spotter.json",
    "spotter_model",
    "sounds",
    "animations_cache",
    "monotonic_time",
];

const SENSITIVE_PLUGIN_KEYS: &[&str] = &[
    "settings",
    "config",
    "token",
    "secret",
    "cookie",
    "wake_access",
    "approved_prefixes",
];

const WPA_CLEAN_HEADER: &str = "ctrl_interface=/var/run/wpa_supplicant\nupdate_config=1\n";

fn remove_path(path: &Path, removed: &mut usize, errors: &mut Vec<String>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    let res = if meta.is_dir() && !meta.file_type().is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match res {
        Ok(()) => *removed += 1,
        Err(e) => errors.push(format!("{}: {e}", path.display())),
    }
}

fn sanitize_plugins_json(path: &Path, removed: &mut usize, errors: &mut Vec<String>) {
    if !path.is_file() {
        return;
    }
    let raw = match fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            errors.push(format!("{}: {e}", path.display()));
            return;
        }
    };
    let Ok(Value::Object(mut root)) = serde_json::from_slice::<Value>(&raw) else {
        remove_path(path, removed, errors);
        return;
    };
    for entry in root.values_mut() {
        let Some(obj) = entry.as_object_mut() else {
            continue;
        };
        for key in SENSITIVE_PLUGIN_KEYS {
            obj.remove(*key);
        }
    }
    match serde_json::to_vec_pretty(&Value::Object(root)) {
        Ok(bytes) => {
            if let Err(e) = crate::settings::write_atomic(path, &bytes, 0o600) {
                errors.push(format!("{}: {e}", path.display()));
            }
        }
        Err(e) => errors.push(format!("{}: {e}", path.display())),
    }
}

pub(crate) fn wipe_jarvis_data(data_dir: &Path, opts: &SalePrepOptions) -> (usize, Vec<String>) {
    let mut removed = 0usize;
    let mut errors = Vec::new();

    for name in WIPE_JARVIS_ITEMS {
        if PRESERVE_JARVIS_FILES.contains(name) {
            continue;
        }
        remove_path(&data_dir.join(name), &mut removed, &mut errors);
    }

    if opts.reset_alice {
        remove_path(&data_dir.join("no-alice"), &mut removed, &mut errors);
    }

    remove_path(&data_dir.join("plugins-data"), &mut removed, &mut errors);

    let plugins_dir = data_dir.join("plugins");
    let plugins_json = data_dir.join("plugins.json");
    if opts.remove_plugins {
        remove_path(&plugins_dir, &mut removed, &mut errors);
        remove_path(&plugins_json, &mut removed, &mut errors);
    } else {
        if let Ok(entries) = fs::read_dir(&plugins_dir) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let plugin_path = entry.path();
                for item in WIPE_PLUGIN_USER_ITEMS {
                    remove_path(&plugin_path.join(item), &mut removed, &mut errors);
                }
            }
        }
        sanitize_plugins_json(&plugins_json, &mut removed, &mut errors);
    }

    (removed, errors)
}

fn is_adb_marker(name: &str) -> bool {
    name.starts_with("activate_adb") || name.starts_with("activate_network")
}

pub(crate) fn wipe_alice_state(quasar_dir: &Path) -> (usize, Vec<String>) {
    let mut removed = 0usize;
    let mut errors = Vec::new();
    let Ok(entries) = fs::read_dir(quasar_dir) else {
        return (0, errors);
    };

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if is_adb_marker(&name) {
            continue;
        }
        if name == "data" {
            let data_path = entry.path();
            if let Ok(sub_entries) = fs::read_dir(&data_path) {
                for sub in sub_entries.flatten() {
                    let sub_name = sub.file_name().to_string_lossy().to_string();
                    if is_adb_marker(&sub_name) || PRESERVE_ALICE_DATA.contains(&sub_name.as_str()) {
                        continue;
                    }
                    remove_path(&sub.path(), &mut removed, &mut errors);
                }
            }
            continue;
        }
        remove_path(&entry.path(), &mut removed, &mut errors);
    }

    (removed, errors)
}

pub(crate) fn reset_wpa_conf(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    crate::settings::write_atomic(path, WPA_CLEAN_HEADER.as_bytes(), 0o600)
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub(crate) fn wipe_bluetooth_dir(bluez_dir: &Path) -> (usize, Vec<String>) {
    let mut removed = 0usize;
    let mut errors = Vec::new();
    let Ok(entries) = fs::read_dir(bluez_dir) else {
        return (0, errors);
    };
    for entry in entries.flatten() {
        remove_path(&entry.path(), &mut removed, &mut errors);
    }
    (removed, errors)
}

pub(crate) fn wipe_dhcpcd_leases(dhcpcd_dir: &Path) -> (usize, Vec<String>) {
    let mut removed = 0usize;
    let mut errors = Vec::new();
    let Ok(entries) = fs::read_dir(dhcpcd_dir) else {
        return (0, errors);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("wlan0-") {
            remove_path(&entry.path(), &mut removed, &mut errors);
        }
    }
    (removed, errors)
}

#[cfg(target_os = "linux")]
async fn stop_quasar_daemons() {
    for proc_name in ["quasar_launcher2", "maind"] {
        let _ = tokio::process::Command::new("pkill")
            .args(["-TERM", proc_name])
            .status()
            .await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    for proc_name in ["quasar_launcher2", "maind"] {
        let _ = tokio::process::Command::new("pkill")
            .args(["-KILL", proc_name])
            .status()
            .await;
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn run_sale_wipes(
    data_dir: &Path,
    opts: &SalePrepOptions,
    quasar_dir: &Path,
    bluez_dir: &Path,
    wpa_path: &Path,
    dhcpcd_dir: &Path,
) -> SalePrepReport {
    let mut report = SalePrepReport::default();
    let (removed_jarvis, jarvis_errs) = wipe_jarvis_data(data_dir, opts);
    report.removed_jarvis = removed_jarvis;
    report.errors.extend(jarvis_errs);

    if opts.reset_alice {
        let (removed_alice, alice_errs) = wipe_alice_state(quasar_dir);
        report.removed_alice = removed_alice;
        report.errors.extend(alice_errs);

        let (removed_bt, bt_errs) = wipe_bluetooth_dir(bluez_dir);
        report.bluetooth_cleared = removed_bt > 0 || bt_errs.is_empty();
        report.errors.extend(bt_errs);
    }

    if opts.reset_wifi {
        match reset_wpa_conf(wpa_path) {
            Ok(()) => report.wifi_reset = true,
            Err(e) => report.errors.push(e),
        }
        let (_, dhcp_errs) = wipe_dhcpcd_leases(dhcpcd_dir);
        report.errors.extend(dhcp_errs);
    }

    report
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn run_alice_rebind_wipes(
    data_dir: &Path,
    quasar_dir: &Path,
    bluez_dir: &Path,
    wpa_path: &Path,
    dhcpcd_dir: &Path,
) -> SalePrepReport {
    let mut report = SalePrepReport::default();
    let mut removed_jarvis = 0usize;
    remove_path(&data_dir.join("no-alice"), &mut removed_jarvis, &mut report.errors);
    report.removed_jarvis = removed_jarvis;

    let (removed_alice, alice_errs) = wipe_alice_state(quasar_dir);
    report.removed_alice = removed_alice;
    report.errors.extend(alice_errs);

    let (removed_bt, bt_errs) = wipe_bluetooth_dir(bluez_dir);
    report.bluetooth_cleared = removed_bt > 0 || bt_errs.is_empty();
    report.errors.extend(bt_errs);

    match reset_wpa_conf(wpa_path) {
        Ok(()) => report.wifi_reset = true,
        Err(e) => report.errors.push(e),
    }
    let (_, dhcp_errs) = wipe_dhcpcd_leases(dhcpcd_dir);
    report.errors.extend(dhcp_errs);

    report
}

async fn verify_maintenance_password(
    ctx: &MaintenanceCtx,
    password: String,
    allow_empty_when_unset: bool,
) -> Result<(), Response> {
    let hash = ctx.store.with(|s| s.password_hash.clone());
    if hash.is_empty() {
        if allow_empty_when_unset {
            return Ok(());
        }
        return Err(reply(StatusCode::FORBIDDEN, json!({"error": "Неверный пароль"})));
    }
    if !super::auth::verify(password, hash).await {
        return Err(reply(StatusCode::FORBIDDEN, json!({"error": "Неверный пароль"})));
    }
    Ok(())
}

pub(crate) async fn execute_sale_prep(
    ctx: MaintenanceCtx,
    wifi_setup: std::sync::Arc<crate::wifi_ap::WifiSetupManager>,
    req: PrepareForSaleReq,
    allow_empty_when_unset: bool,
) -> Response {
    if !req.confirm {
        return bad("Подтвердите сброс галочкой");
    }
    if let Err(resp) = verify_maintenance_password(&ctx, req.password.clone(), allow_empty_when_unset).await {
        return resp;
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (wifi_setup, req);
        return bad("Подготовка к продаже доступна только на колонке");
    }

    #[cfg(target_os = "linux")]
    {
        if !Path::new("/sbin/reboot").exists() {
            return bad("Команда /sbin/reboot не найдена");
        }
        let Ok(guard) = ctx.sale_prep_lock.clone().try_lock_owned() else {
            return reply(
                StatusCode::CONFLICT,
                json!({"error": "Операция обслуживания уже выполняется"}),
            );
        };
        let opts = SalePrepOptions::from(&req);
        let opts_resp = opts.clone();
        let data_dir = ctx.data_dir.clone();
        let plugins = ctx.plugins.clone();
        log::warn!(
            "безопасность: запущена подготовка к продаже (reset_alice={}, reset_wifi={}, remove_plugins={})",
            opts.reset_alice,
            opts.reset_wifi,
            opts.remove_plugins
        );
        tokio::spawn(async move {
            let _guard = guard;
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            wifi_setup.stop_servers_for_reboot().await;
            plugins.stop_all().await;
            if opts.reset_alice {
                stop_quasar_daemons().await;
            }
            let wpa_conf = crate::wifi::detect_wpa_conf_path();
            crate::home::stop_saving();
            let report = tokio::task::spawn_blocking(move || {
                run_sale_wipes(
                    &data_dir,
                    &opts,
                    Path::new("/data/quasar"),
                    Path::new("/data/bluez_data"),
                    &wpa_conf,
                    Path::new("/var/db/dhcpcd"),
                )
            })
            .await
            .unwrap_or_default();
            log::warn!(
                "подготовка к продаже завершена: jarvis={}, alice={}, wifi_reset={}, bt={}, ошибок={}",
                report.removed_jarvis,
                report.removed_alice,
                report.wifi_reset,
                report.bluetooth_cleared,
                report.errors.len()
            );
            for err in &report.errors {
                log::warn!("подготовка к продаже (ошибка очистки): {err}");
            }
            let _ = fs::write("/tmp/jarvisd/jarvisd.log", b"");
            let _ = tokio::process::Command::new("sync").status().await;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let _ = tokio::process::Command::new("/sbin/reboot").status().await;
        });

        reply(
            StatusCode::OK,
            json!({
                "ok": true,
                "rebooting": true,
                "reset_alice": opts_resp.reset_alice,
                "reset_wifi": opts_resp.reset_wifi,
                "remove_plugins": opts_resp.remove_plugins,
            }),
        )
    }
}

pub(crate) async fn execute_alice_rebind(
    ctx: MaintenanceCtx,
    wifi_setup: std::sync::Arc<crate::wifi_ap::WifiSetupManager>,
    req: RebindAliceReq,
    allow_empty_when_unset: bool,
) -> Response {
    if !req.confirm {
        return bad("Подтвердите сброс привязки галочкой");
    }
    if let Err(resp) = verify_maintenance_password(&ctx, req.password.clone(), allow_empty_when_unset).await {
        return resp;
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (wifi_setup, req);
        return bad("Перепривязка аккаунта Алисы доступна только на колонке");
    }

    #[cfg(target_os = "linux")]
    {
        if !Path::new("/sbin/reboot").exists() {
            return bad("Команда /sbin/reboot не найдена");
        }
        let Ok(guard) = ctx.sale_prep_lock.clone().try_lock_owned() else {
            return reply(
                StatusCode::CONFLICT,
                json!({"error": "Операция обслуживания уже выполняется"}),
            );
        };
        let store = ctx.store.clone();
        let data_dir = ctx.data_dir.clone();
        log::warn!("безопасность: запущена перепривязка аккаунта Алисы («Дом с Алисой»)");
        tokio::spawn(async move {
            let _guard = guard;
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            wifi_setup.stop_servers_for_reboot().await;
            if let Err(e) = store.update(|s| -> std::io::Result<()> {
                s.standalone_no_alice = false;
                Ok(())
            }) {
                log::warn!("перепривязка Алисы (ошибка settings.json): {e}");
            }
            stop_quasar_daemons().await;
            let wpa_conf = crate::wifi::detect_wpa_conf_path();
            let report = tokio::task::spawn_blocking(move || {
                run_alice_rebind_wipes(
                    &data_dir,
                    Path::new("/data/quasar"),
                    Path::new("/data/bluez_data"),
                    &wpa_conf,
                    Path::new("/var/db/dhcpcd"),
                )
            })
            .await
            .unwrap_or_default();
            log::warn!(
                "перепривязка Алисы завершена: no_alice={}, alice={}, wifi_reset={}, bt={}, ошибок={}",
                report.removed_jarvis,
                report.removed_alice,
                report.wifi_reset,
                report.bluetooth_cleared,
                report.errors.len()
            );
            for err in &report.errors {
                log::warn!("перепривязка Алисы (ошибка очистки): {err}");
            }
            let _ = tokio::process::Command::new("sync").status().await;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let _ = tokio::process::Command::new("/sbin/reboot").status().await;
        });

        reply(
            StatusCode::OK,
            json!({
                "ok": true,
                "rebooting": true,
                "reset_alice": true,
                "reset_wifi": true,
            }),
        )
    }
}

pub async fn prepare_for_sale(State(app): State<App>, Json(req): Json<PrepareForSaleReq>) -> Response {
    let ctx = MaintenanceCtx {
        store: app.store.clone(),
        plugins: app.plugins.clone(),
        data_dir: app.data_dir.clone(),
        sale_prep_lock: app.sale_prep_lock.clone(),
    };
    execute_sale_prep(ctx, app.wifi_setup.clone(), req, false).await
}

pub async fn rebind_alice(State(app): State<App>, Json(req): Json<RebindAliceReq>) -> Response {
    let ctx = MaintenanceCtx {
        store: app.store.clone(),
        plugins: app.plugins.clone(),
        data_dir: app.data_dir.clone(),
        sale_prep_lock: app.sale_prep_lock.clone(),
    };
    execute_alice_rebind(ctx, app.wifi_setup.clone(), req, false).await
}

// Keep unused imports clean across platforms where only serde_json::Map or PathBuf is used in one cfg.
#[allow(dead_code)]
fn _type_anchors() {
    let _: Option<Map<String, Value>> = None;
    let _: Option<PathBuf> = None;
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::sync::Arc;
    use crate::{
        audio::{Mic, Player, RawMicBuf},
        bio::BioStore,
        engine::Engine,
        journal::Journal,
        led::Leds,
        music::Music,
        plugins::{Hooks, Host},
        settings::{Store, default_led, rand_hex},
        timers::Timers,
        tools::Tools,
        vpn::Proxy,
        wake::Listener,
    };
    use axum::http::StatusCode;

    pub(in crate::web) struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}-{}", rand_hex(6)));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn wipe_jarvis_data_clears_secrets_and_preserves_binaries_and_models() {
        let dir = TempDir::new("jarvis-sale-prep");
        let root = dir.path();

        for keep in PRESERVE_JARVIS_FILES {
            fs::write(root.join(keep), b"keep-binary").unwrap();
        }
        for secret in [
            "settings.json",
            "secrets.key",
            super::super::auth::SESSIONS_FILE,
            "panel-sessions.write",
            "seed.json",
            "chatgpt-chat.json",
            "timers.json",
            "delayed.json",
            "timers-missed.json",
            "voiceprints.json",
            "music-recent.json",
            "counter.json",
            "gemini-quota.json",
            "remote-access.json",
            "wireguard.conf",
            "xray.json",
            "no-alice",
            "alarm-sound.bin",
            "alarm-sound.json",
            "jarvisd.prev.log",
        ] {
            fs::write(root.join(secret), b"user-secret").unwrap();
        }
        fs::create_dir_all(root.join("alarm-sounds")).unwrap();
        fs::write(root.join("alarm-sounds/a1.bin"), b"audio").unwrap();
        fs::create_dir_all(root.join("training")).unwrap();
        fs::write(root.join("training/sample.wav"), b"audio").unwrap();
        fs::create_dir_all(root.join("plugins-data")).unwrap();
        fs::write(root.join("plugins-data/demo.json"), b"secret").unwrap();

        let pdir = root.join("plugins/yandex-music");
        fs::create_dir_all(pdir.join("data")).unwrap();
        fs::write(pdir.join("plugin.json"), br#"{"id":"yandex-music","name":"YM"}"#).unwrap();
        fs::write(pdir.join("data.json"), br#"{"token":"secret"}"#).unwrap();
        fs::write(pdir.join("data/cache.db"), b"cache").unwrap();

        fs::write(
            root.join("plugins.json"),
            serde_json::to_vec_pretty(&json!({
                "yandex-music": {
                    "enabled": true,
                    "source": "github",
                    "official": true,
                    "settings": {"token": "ym-secret-token", "quality": "lossless"},
                    "wake_access": {"token": "w"}
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let opts = SalePrepOptions {
            reset_alice: true,
            reset_wifi: true,
            remove_plugins: false,
        };
        let (removed, errors) = wipe_jarvis_data(root, &opts);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(removed > 0);

        for keep in PRESERVE_JARVIS_FILES {
            assert!(root.join(keep).exists(), "missing preserved file: {keep}");
        }
        for gone in [
            "settings.json",
            super::super::auth::SESSIONS_FILE,
            "panel-sessions.write",
            "seed.json",
            "chatgpt-chat.json",
            "timers.json",
            "delayed.json",
            "timers-missed.json",
            "voiceprints.json",
            "music-recent.json",
            "counter.json",
            "gemini-quota.json",
            "remote-access.json",
            "wireguard.conf",
            "xray.json",
            "no-alice",
            "alarm-sound.bin",
            "alarm-sound.json",
            "alarm-sounds",
            "jarvisd.prev.log",
            "training",
            "plugins-data",
        ] {
            assert!(!root.join(gone).exists(), "should be wiped: {gone}");
        }
        assert!(pdir.join("plugin.json").exists());
        assert!(!pdir.join("data.json").exists());
        assert!(!pdir.join("data").exists());

        let sanitized: Value =
            serde_json::from_slice(&fs::read(root.join("plugins.json")).unwrap()).unwrap();
        assert_eq!(sanitized["yandex-music"]["enabled"], true);
        assert!(sanitized["yandex-music"].get("settings").is_none());
        assert!(sanitized["yandex-music"].get("wake_access").is_none());

        // Now verify remove_plugins: true removes both plugins/ and plugins.json
        let (_, errors2) = wipe_jarvis_data(
            root,
            &SalePrepOptions {
                reset_alice: true,
                reset_wifi: true,
                remove_plugins: true,
            },
        );
        assert!(errors2.is_empty());
        assert!(!root.join("plugins").exists());
        assert!(!root.join("plugins.json").exists());
    }

    #[test]
    fn smart_home_and_leftovers_do_not_reach_the_new_owner() {
        let dir = std::env::temp_dir().join(format!("jarvis-sale-home-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(dir.join("zigbee-devices")).unwrap();
        std::fs::create_dir_all(dir.join(".restore-transaction")).unwrap();
        for name in ["home-devices.json", "home-scenarios.json", "zigbee-devices/my.json", ".restore-transaction/old-0"] {
            std::fs::write(dir.join(name), "личное").unwrap();
        }
        std::fs::write(dir.join("jarvisd"), "программа").unwrap();
        let (_, errors) = wipe_jarvis_data(&dir, &SalePrepOptions { reset_alice: false, reset_wifi: false, remove_plugins: false });
        assert!(errors.is_empty(), "{errors:?}");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(left, ["jarvisd"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wipe_alice_state_removes_account_and_wifi_but_preserves_adb_markers_and_spotters() {
        let dir = TempDir::new("alice-sale-prep");
        let q = dir.path();

        fs::write(q.join("activate_adb_quasmodrom"), b"1").unwrap();
        fs::write(q.join("activate_network_adb"), b"1").unwrap();
        for name in [
            "account_storage.dat",
            "registered",
            "initialized",
            "first_greeting_done",
            "devices.json",
            "launcher2.log",
        ] {
            fs::write(q.join(name), b"user").unwrap();
        }
        fs::create_dir_all(q.join("logs")).unwrap();
        fs::write(q.join("logs/quasar.log"), b"log").unwrap();

        let qd = q.join("data");
        fs::create_dir_all(qd.join("spotter_model/alisa")).unwrap();
        fs::write(qd.join("spotter.json"), b"{}").unwrap();
        fs::write(qd.join("spotter_model/alisa/model.bin"), b"bin").unwrap();
        fs::create_dir_all(qd.join("sounds")).unwrap();
        fs::write(qd.join("sounds/ding.wav"), b"wav").unwrap();
        fs::create_dir_all(qd.join("animations_cache")).unwrap();
        fs::write(qd.join("monotonic_time"), b"123").unwrap();

        for name in ["user_config.dat", "wifi.dat", "bt_known_devices.dat", "geosync.state"] {
            fs::write(qd.join(name), b"secret").unwrap();
        }
        fs::create_dir_all(qd.join("capability_states.lmdb")).unwrap();
        fs::write(qd.join("capability_states.lmdb/data.mdb"), b"db").unwrap();
        fs::create_dir_all(qd.join("matter")).unwrap();
        fs::create_dir_all(qd.join("zenoh")).unwrap();

        let (removed, errors) = wipe_alice_state(q);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(removed >= 10);

        assert!(q.join("activate_adb_quasmodrom").exists());
        assert!(q.join("activate_network_adb").exists());
        assert!(qd.join("spotter.json").exists());
        assert!(qd.join("spotter_model/alisa/model.bin").exists());
        assert!(qd.join("sounds/ding.wav").exists());
        assert!(qd.join("animations_cache").exists());
        assert!(qd.join("monotonic_time").exists());

        for gone in [
            "account_storage.dat",
            "registered",
            "initialized",
            "first_greeting_done",
            "devices.json",
            "launcher2.log",
            "logs",
        ] {
            assert!(!q.join(gone).exists(), "quasar item must be removed: {gone}");
        }
        for gone in [
            "user_config.dat",
            "wifi.dat",
            "bt_known_devices.dat",
            "geosync.state",
            "capability_states.lmdb",
            "matter",
            "zenoh",
        ] {
            assert!(!qd.join(gone).exists(), "quasar/data item must be removed: {gone}");
        }
    }

    #[test]
    fn reset_wpa_conf_replaces_credentials_with_clean_header() {
        let dir = TempDir::new("wpa-sale-prep");
        let wpa = dir.path().join("wpa_supplicant.conf");
        fs::write(
            &wpa,
            "ctrl_interface=/var/run/wpa_supplicant\nupdate_config=1\nnetwork={\n\tssid=\"Home\"\n\tpsk=\"secret123\"\n}\n",
        )
        .unwrap();

        reset_wpa_conf(&wpa).unwrap();
        let clean = fs::read_to_string(&wpa).unwrap();
        assert_eq!(clean, WPA_CLEAN_HEADER);
        assert!(!clean.contains("Home"));
        assert!(!clean.contains("secret123"));
    }

    #[test]
    fn wipe_bluetooth_dir_clears_paired_devices() {
        let dir = TempDir::new("bt-sale-prep");
        let bt = dir.path().join("bluez_data");
        fs::create_dir_all(bt.join("AA-BB-CC-DD-EE-FF/11-22-33-44-55-66")).unwrap();
        fs::write(bt.join("AA-BB-CC-DD-EE-FF/settings"), b"[General]").unwrap();

        let (removed, errors) = wipe_bluetooth_dir(&bt);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(removed, 1);
        assert!(bt.exists());
        assert_eq!(fs::read_dir(&bt).unwrap().count(), 0);
    }

    pub(in crate::web) fn test_app(password_hash: String) -> (App, TempDir) {
        let temp = TempDir::new("jarvis-sale-handler");
        let dir = temp.path().to_path_buf();
        let store = Store::open(dir.join("settings.json")).unwrap();
        store
            .update(|s| -> std::io::Result<()> {
                s.password_hash = password_hash;
                Ok(())
            })
            .unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        let proxy = Proxy::new(store.clone());
        let mic = Mic::new(dir.join("mic.sock"), Box::new(|| 0));
        let player = Player::new(Path::new(""), Box::new(|| 40), Box::new(|| 1.0));
        let leds = Leds::new(Box::new(default_led));
        let journal = Arc::new(Journal::default());
        let tools = Arc::new(Tools::new(host.clone(), store.clone()));
        let (listener, _) = Listener::new(&dir, &store, false);
        let music = Arc::new(Music::default());
        let timers = Timers::open(dir.join("timers.json"));
        let bio = Arc::new(BioStore::open(&dir));
        let raw_mic = RawMicBuf::new(16000 * 3);
        let engine = Engine::new(
            tokio::runtime::Handle::current(),
            store.clone(),
            host.clone(),
            proxy.clone(),
            mic,
            player,
            leds,
            journal,
            tools,
            listener,
            dir.clone(),
            music,
            timers.clone(),
            bio.clone(),
            raw_mic,
        );
        let app = super::super::Web::new(store, host, proxy, dir, engine, timers, bio);
        (app, temp)
    }

    #[test]
    fn wipe_dhcpcd_leases_removes_wlan_leases_but_preserves_duid_and_secret() {
        let dir = TempDir::new("dhcpcd-sale-prep");
        let dhcp = dir.path();
        fs::write(dhcp.join("duid"), b"duid").unwrap();
        fs::write(dhcp.join("secret"), b"secret").unwrap();
        fs::write(dhcp.join("wlan0-HomeNet.lease"), b"lease").unwrap();
        fs::write(dhcp.join("wlan0-HomeNet.lease6"), b"lease6").unwrap();

        let (removed, errors) = wipe_dhcpcd_leases(dhcp);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(removed, 2);
        assert!(dhcp.join("duid").exists());
        assert!(dhcp.join("secret").exists());
        assert!(!dhcp.join("wlan0-HomeNet.lease").exists());
        assert!(!dhcp.join("wlan0-HomeNet.lease6").exists());
    }

    #[test]
    fn wipe_jarvis_data_removes_panel_and_tls_key() {
        let dir = TempDir::new("jarvis-panel-tls-wipe");
        let root = dir.path();
        fs::create_dir_all(root.join("panel/wallpapers")).unwrap();
        fs::write(root.join("panel/notes.json"), b"private notes").unwrap();
        fs::write(root.join("panel/wallpapers/bg.png"), b"png").unwrap();
        fs::write(root.join("panel-tls.crt"), b"cert").unwrap();
        fs::write(root.join("panel-tls.key"), b"key").unwrap();
        fs::write(root.join("panel-tls.json"), b"{}").unwrap();
        fs::write(root.join("jarvisd"), b"bin").unwrap();

        let (removed, errors) = wipe_jarvis_data(root, &SalePrepOptions { reset_alice: false, reset_wifi: false, remove_plugins: false });
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(removed >= 3);
        assert!(!root.join("panel").exists());
        assert!(!root.join("panel-tls.crt").exists());
        assert!(!root.join("panel-tls.key").exists());
        assert!(!root.join("panel-tls.json").exists());
        assert!(root.join("jarvisd").exists());
    }

    #[test]
    fn alice_rebind_wipes_alice_and_wifi_while_preserving_jarvis_config_and_keys() {
        let dir = TempDir::new("alice-rebind");
        let root = dir.path().join("jarvis");
        let q = dir.path().join("quasar");
        let bt = dir.path().join("bluez");
        let dhcp = dir.path().join("dhcpcd");
        let wpa = dir.path().join("wpa_supplicant.conf");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(q.join("data/spotter_model")).unwrap();
        fs::create_dir_all(bt.join("AA-BB")).unwrap();
        fs::create_dir_all(&dhcp).unwrap();

        fs::write(root.join("settings.json"), br#"{"gemini_key":"keep-me"}"#).unwrap();
        fs::write(root.join("seed.json"), b"seed").unwrap();
        fs::create_dir_all(root.join("plugins/youtube")).unwrap();
        fs::write(root.join("no-alice"), b"").unwrap();
        fs::write(q.join("activate_adb_quasmodrom"), b"1").unwrap();
        fs::write(q.join("account_storage.dat"), b"alice-user").unwrap();
        fs::write(q.join("registered"), b"1").unwrap();
        fs::write(q.join("data/wifi.dat"), b"wifi").unwrap();
        fs::write(bt.join("AA-BB/info"), b"phone").unwrap();
        fs::write(&wpa, "ctrl_interface=/var/run/wpa_supplicant\nnetwork={\n\tssid=\"Home\"\n}\n").unwrap();
        fs::write(dhcp.join("wlan0-Home.lease"), b"lease").unwrap();
        fs::write(dhcp.join("duid"), b"duid").unwrap();

        let report = run_alice_rebind_wipes(&root, &q, &bt, &wpa, &dhcp);
        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        assert_eq!(report.removed_jarvis, 1);
        assert!(report.wifi_reset);
        assert!(!root.join("no-alice").exists());
        assert!(root.join("settings.json").exists());
        assert!(root.join("seed.json").exists());
        assert!(root.join("plugins/youtube").exists());
        assert!(q.join("activate_adb_quasmodrom").exists());
        assert!(q.join("data/spotter_model").exists());
        assert!(!q.join("account_storage.dat").exists());
        assert!(!q.join("registered").exists());
        assert!(!q.join("data/wifi.dat").exists());
        assert_eq!(fs::read_dir(&bt).unwrap().count(), 0);
        assert_eq!(fs::read_to_string(&wpa).unwrap(), WPA_CLEAN_HEADER);
        assert!(!dhcp.join("wlan0-Home.lease").exists());
        assert!(dhcp.join("duid").exists());
    }

    #[tokio::test]
    async fn handler_rejects_missing_confirm_and_wrong_password() {
        let hash = bcrypt::hash("correct-pass", 4).unwrap();
        let (app, _dir) = test_app(hash);

        let no_confirm = prepare_for_sale(
            State(app.clone()),
            Json(PrepareForSaleReq {
                password: "correct-pass".into(),
                confirm: false,
                reset_alice: true,
                reset_wifi: true,
                remove_plugins: false,
            }),
        )
        .await;
        assert_eq!(no_confirm.status(), StatusCode::BAD_REQUEST);

        let wrong_pw = prepare_for_sale(
            State(app.clone()),
            Json(PrepareForSaleReq {
                password: "wrong-pass".into(),
                confirm: true,
                reset_alice: true,
                reset_wifi: true,
                remove_plugins: false,
            }),
        )
        .await;
        assert_eq!(wrong_pw.status(), StatusCode::FORBIDDEN);

        let rebind_no_confirm = rebind_alice(
            State(app.clone()),
            Json(RebindAliceReq {
                password: "correct-pass".into(),
                confirm: false,
            }),
        )
        .await;
        assert_eq!(rebind_no_confirm.status(), StatusCode::BAD_REQUEST);

        let rebind_wrong_pw = rebind_alice(
            State(app),
            Json(RebindAliceReq {
                password: "wrong-pass".into(),
                confirm: true,
            }),
        )
        .await;
        assert_eq!(rebind_wrong_pw.status(), StatusCode::FORBIDDEN);
    }
}
