//! Управление автономным аудиодемоном `jarvis-vqe` по Unix DGRAM сокету `/tmp/jarvisd/vqe.ctl`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(unix)]
use std::path::Path;

pub const DEFAULT_CTL_SOCKET: &str = "/tmp/jarvisd/vqe.ctl";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct VqeStatus {
    pub available: bool,
    pub preset: String,
    pub doa_deg: Option<f64>,
    pub active_zone: Option<i64>,
    pub omni_mic: Option<i64>,
    pub degraded: bool,
    pub mic_health: Vec<f64>,
    pub speak_shift_ms: Option<f64>,
    pub frames: u64,
    pub xruns: u64,
    pub muted: bool,
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn elf_userland(path: &std::path::Path) -> Option<&'static str> {
    use std::io::Read;
    let mut header = [0u8; 20];
    std::fs::File::open(path).ok()?.read_exact(&mut header).ok()?;
    if !header.starts_with(b"\x7fELF") || header[5] != 1 {
        return None;
    }
    match (header[4], u16::from_le_bytes([header[18], header[19]])) {
        (1, 40) => Some("armhf"),
        (2, 183) => Some("arm64"),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn detect_userland_in(paths: &[&std::path::Path]) -> Option<&'static str> {
    paths.iter().find_map(|p| elf_userland(p))
}

#[cfg(target_os = "linux")]
pub(crate) fn detect_station_userland(data_dir: &std::path::Path) -> Option<&'static str> {
    let tap = data_dir.join("vqe_tap.so");
    if let Some(ul) = detect_userland_in(&[
        std::path::Path::new("/system/vendor/quasar/libs/libyandex_evil.so"),
        std::path::Path::new("/system/vendor/quasar/maind"),
        tap.as_path(),
    ]) {
        return Some(ul);
    }
    let has_a64 = std::path::Path::new("/lib/ld-linux-aarch64.so.1").is_file();
    let has_a32 = std::path::Path::new("/lib/ld-linux-armhf.so.3").is_file();
    match (has_a64, has_a32) {
        (true, false) => Some("arm64"),
        (false, true) => Some("armhf"),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
#[allow(dead_code)]
fn write_executable_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("bin");
    let tmp = path.with_file_name(format!(".{fname}.tmp"));
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        }
        f.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        let _ = jarvis_station::sync_dir(parent);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn bundled_vqe(userland: &str) -> Option<&'static [u8]> {
    match userland {
        #[cfg(bundled_vqe_armhf)]
        "armhf" => Some(include_bytes!(env!("JARVIS_VQE_ARMHF_PATH"))),
        #[cfg(bundled_vqe_arm64)]
        "arm64" => Some(include_bytes!(env!("JARVIS_VQE_ARM64_PATH"))),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn bundled_bio(userland: &str) -> Option<&'static [u8]> {
    match userland {
        #[cfg(bundled_bio_armhf)]
        "armhf" => Some(include_bytes!(env!("JARVIS_BIO_ARMHF_PATH"))),
        #[cfg(bundled_bio_arm64)]
        "arm64" => Some(include_bytes!(env!("JARVIS_BIO_ARM64_PATH"))),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn ensure_helper(data_dir: &std::path::Path, name: &str, userland: &str, bytes: &[u8]) {
    let target = data_dir.join(name);
    let existed = target.is_file();
    if existed && std::fs::read(&target).as_deref().is_ok_and(|cur| cur == bytes) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&target)
            && (meta.permissions().mode() & 0o111) == 0
        {
            let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
        }
        return;
    }
    match write_executable_atomic(&target, bytes) {
        Ok(()) => log::info!(
            "автономный режим: {} {name} ({userland})",
            if existed { "обновлён" } else { "установлен" }
        ),
        Err(e) => log::warn!("автономный режим: не удалось записать {name}: {e}"),
    }
}

/// Устанавливает/обновляет встроенные бинарники `jarvis-vqe` и `jarvis-bio` на колонке.
pub fn ensure_station_helpers(data_dir: &std::path::Path) {
    #[cfg(target_os = "linux")]
    {
        if !data_dir.join("jarvisd.sh").is_file() {
            return;
        }
        let Some(ul) = detect_station_userland(data_dir) else {
            return;
        };
        if let Some(bytes) = bundled_vqe(ul) {
            ensure_helper(data_dir, "jarvis-vqe", ul, bytes);
        }
        if let Some(bytes) = bundled_bio(ul) {
            ensure_helper(data_dir, "jarvis-bio", ul, bytes);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = data_dir;
}

#[cfg(any(unix, test))]
fn verify_no_alice_ready_at(
    data_dir: &std::path::Path,
    expected_userland: Option<&str>,
) -> Result<(), String> {
    let script_path = data_dir.join("jarvisd.sh");
    if !script_path.is_file() {
        return Ok(());
    }
    let vqe_path = data_dir.join("jarvis-vqe");
    if !vqe_path.is_file() {
        return Err(
            "Режим без Алисы пока недоступен на этой колонке: нет модуля микрофона jarvis-vqe. Обновите Джарвиса через панель или установщик."
                .into(),
        );
    }
    if let (Some(expected), Some(actual)) = (expected_userland, elf_userland(&vqe_path))
        && expected != actual
    {
        return Err(
            "Модуль микрофона jarvis-vqe собран под другую архитектуру — обновите Джарвиса через панель или установщик."
                .into(),
        );
    }
    let script = std::fs::read_to_string(&script_path).unwrap_or_default();
    if !script.contains("no_alice_on") || !script.contains("jarvis-vqe") {
        return Err(
            "Служба запуска jarvisd.sh устарела и не поддерживает режим без Алисы — обновите Джарвиса через панель или установщик."
                .into(),
        );
    }
    Ok(())
}

/// Проверяет готовность колонки к безопасному включению режима «Без Алисы».
pub fn verify_no_alice_ready(data_dir: &std::path::Path) -> Result<(), String> {
    ensure_station_helpers(data_dir);
    #[cfg(unix)]
    {
        #[cfg(target_os = "linux")]
        let expected = detect_station_userland(data_dir);
        #[cfg(not(target_os = "linux"))]
        let expected = {
            let tap = data_dir.join("vqe_tap.so");
            detect_userland_in(&[tap.as_path()])
        };
        verify_no_alice_ready_at(data_dir, expected)
    }
    #[cfg(not(unix))]
    {
        let _ = data_dir;
        Ok(())
    }
}

pub fn ctl_path() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("JARVIS_VQE_CTL") {
        return std::path::PathBuf::from(p);
    }
    let android = std::path::Path::new("/data/local/tmp/jarvisd/vqe.ctl");
    if !Path::new(DEFAULT_CTL_SOCKET).exists() && android.exists() {
        return android.to_path_buf();
    }
    std::path::PathBuf::from(DEFAULT_CTL_SOCKET)
}

pub fn is_standalone_vqe() -> bool {
    cfg!(unix) && ctl_path().exists()
}

pub fn parse_status(raw: &str) -> Option<VqeStatus> {
    let mut s: VqeStatus = serde_json::from_str(raw).ok()?;
    s.available = true;
    Some(s)
}

#[cfg(unix)]
fn send_only(payload: &Value) -> bool {
    use std::os::unix::net::UnixDatagram;
    let p = ctl_path();
    if !p.exists() {
        return false;
    }
    let Ok(sock) = UnixDatagram::unbound() else {
        return false;
    };
    let _ = sock.set_nonblocking(true);
    sock.send_to(payload.to_string().as_bytes(), &p).is_ok()
}

#[cfg(not(unix))]
fn send_only(_payload: &Value) -> bool {
    false
}

#[cfg(unix)]
fn request(payload: &Value, timeout_ms: u64) -> Result<String, String> {
    use std::os::unix::net::UnixDatagram;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    let dst = ctl_path();
    if !Path::new(&dst).exists() {
        return Err("автономный VQE не запущен".into());
    }
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let reply_dir = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("/tmp"));
    let reply_path = reply_dir.join(format!(".ctl-reply-{}-{ns}.sock", std::process::id()));
    struct Guard(std::path::PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _guard = Guard(reply_path.clone());
    let sock = UnixDatagram::bind(&reply_path).map_err(|e| format!("vqe ctl bind: {e}"))?;
    let _ = sock.set_read_timeout(Some(Duration::from_millis(timeout_ms)));
    sock.send_to(payload.to_string().as_bytes(), &dst)
        .map_err(|e| format!("vqe ctl send: {e}"))?;
    let mut buf = [0u8; 4096];
    let n = sock.recv(&mut buf).map_err(|e| format!("vqe ctl recv: {e}"))?;
    Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
}

#[cfg(not(unix))]
fn request(_payload: &Value, _timeout_ms: u64) -> Result<String, String> {
    Err("vqe.ctl доступен только на колонке".into())
}

pub fn set_volume(level_0_10: i64) -> bool {
    send_only(&json!({"op": "volume", "level": level_0_10.clamp(0, 10)}))
}

pub fn set_asr_mode(active: bool) -> bool {
    send_only(&json!({"op": "asr", "active": active}))
}

pub fn set_mute(muted: bool) -> bool {
    send_only(&json!({"op": "mute", "muted": muted}))
}

pub fn status() -> Option<VqeStatus> {
    let raw = request(&json!({"op": "status"}), 400).ok()?;
    parse_status(&raw)
}

pub fn loopback_test() -> Result<Value, String> {
    let raw = request(&json!({"op": "loopback_test"}), 6000)?;
    serde_json::from_str(&raw).map_err(|_| "неверный ответ loopback_test".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vqe_status_json() {
        let raw = r#"{"preset":"yandexmicro","doa_deg":127.5,"active_zone":2,"omni_mic":0,"degraded":false,"mic_health":[0.98,0.97,0.96,0.99],"speak_shift_ms":14.2,"frames":4200,"xruns":0,"muted":false}"#;
        let st = parse_status(raw).unwrap();
        assert!(st.available);
        assert_eq!(st.preset, "yandexmicro");
        assert_eq!(st.doa_deg, Some(127.5));
        assert_eq!(st.active_zone, Some(2));
        assert_eq!(st.mic_health.len(), 4);
        assert!(!st.degraded);
    }

    #[test]
    fn reads_elf_userland_and_verifies_no_alice_readiness() {
        let dir = std::env::temp_dir().join(format!("jarvis-vqe-test-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();

        let make_elf = |class: u8, machine: u16| -> Vec<u8> {
            let mut h = vec![0u8; 20];
            h[..6].copy_from_slice(b"\x7fELF\x00\x01");
            h[4] = class;
            h[18..20].copy_from_slice(&machine.to_le_bytes());
            h
        };

        let p_hf = dir.join("bin-hf");
        let p_64 = dir.join("bin-64");
        let p_bad = dir.join("not-elf");
        std::fs::write(&p_hf, make_elf(1, 40)).unwrap();
        std::fs::write(&p_64, make_elf(2, 183)).unwrap();
        std::fs::write(&p_bad, b"#!/bin/sh\n").unwrap();
        assert_eq!(elf_userland(&p_hf), Some("armhf"));
        assert_eq!(elf_userland(&p_64), Some("arm64"));
        assert_eq!(elf_userland(&p_bad), None);
        assert_eq!(detect_userland_in(&[p_bad.as_path(), p_64.as_path()]), Some("arm64"));

        // Without jarvisd.sh it is considered non-station / ready
        assert!(verify_no_alice_ready_at(&dir, Some("arm64")).is_ok());

        // Outdated jarvisd.sh + missing jarvis-vqe
        std::fs::write(dir.join("jarvisd.sh"), "#!/bin/sh\necho legacy\n").unwrap();
        let err_missing = verify_no_alice_ready_at(&dir, Some("arm64")).unwrap_err();
        assert!(err_missing.contains("jarvis-vqe"));

        // Mismatched userland
        write_executable_atomic(&dir.join("jarvis-vqe"), &make_elf(1, 40)).unwrap();
        let err_arch = verify_no_alice_ready_at(&dir, Some("arm64")).unwrap_err();
        assert!(err_arch.contains("архитектуру"));

        // Matching arch, but outdated jarvisd.sh
        write_executable_atomic(&dir.join("jarvis-vqe"), &make_elf(2, 183)).unwrap();
        let err_sh = verify_no_alice_ready_at(&dir, Some("arm64")).unwrap_err();
        assert!(err_sh.contains("jarvisd.sh"));

        // Updated jarvisd.sh + matching jarvis-vqe
        std::fs::write(dir.join("jarvisd.sh"), "#!/bin/sh\nno_alice_on() { exec \"$D/jarvis-vqe\"; }\n").unwrap();
        assert!(verify_no_alice_ready_at(&dir, Some("arm64")).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
