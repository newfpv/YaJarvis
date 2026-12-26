//! DNS-серверы из панели: Linux — /etc/resolv.conf с возвратом исходного файла,
//! Android — netd текущей Wi-Fi сети (ndc resolver setnetdns).

use crate::settings::Store;
use std::{
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::Duration,
};

static APPLY_LOCK: Mutex<()> = Mutex::new(());

pub const MAX_SERVERS: usize = 3;

/// Проверяет и приводит список адресов к виду «1.1.1.1, 8.8.8.8». Пусто — автоматический DNS.
pub fn normalize_text(text: &str) -> Result<String, String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split(|c: char| c == ',' || c.is_whitespace()).filter(|w| !w.is_empty()) {
        let ip: IpAddr = word
            .parse()
            .map_err(|_| format!("«{word}» — не IP-адрес. Пример: 1.1.1.1, 8.8.8.8"))?;
        let ip = ip.to_string();
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    if out.len() > MAX_SERVERS {
        return Err(format!("Можно указать не больше {MAX_SERVERS} DNS-серверов"));
    }
    Ok(out.join(", "))
}

pub fn servers(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// Переписывает resolv.conf: search/domain/options остаются, nameserver заменяются.
fn render_resolv(original: &str, servers: &[String]) -> String {
    let mut out = String::new();
    for line in original.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("nameserver") {
            if rest.chars().next().is_none_or(|c| c.is_whitespace()) {
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    for server in servers {
        out.push_str("nameserver ");
        out.push_str(server);
        out.push('\n');
    }
    out
}

/// Атомарно пишет файл; если путь — симлинк, пишет в его цель, не ломая ссылку.
#[cfg(any(target_os = "linux", test))]
fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target.parent().ok_or_else(|| format!("нет каталога для {}", target.display()))?;
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("resolv.conf");
    let tmp = dir.join(format!(".{name}.jarvis-{}", std::process::id()));
    fs::write(&tmp, data).map_err(|e| format!("не удалось записать {}: {e}", dir.display()))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))
        .map_err(|e| format!("не удалось выставить права: {e}"))?;
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("не удалось заменить {}: {e}", target.display())
    })
}

/// Linux: первый пользовательский DNS сохраняет исходный resolv.conf в data_dir,
/// пустое значение возвращает его обратно. Путь параметризован для тестов.
#[cfg(any(target_os = "linux", test))]
fn apply_linux_files(conf: &Path, backup: &Path, servers: &[String]) -> Result<(), String> {
    if servers.is_empty() {
        let Ok(original) = fs::read(backup) else {
            return Ok(());
        };
        write_file(conf, &original, 0o644)?;
        let _ = fs::remove_file(backup);
        return Ok(());
    }
    if !backup.exists() {
        let current = fs::read(conf)
            .map_err(|e| format!("не удалось прочитать {}: {e}", conf.display()))?;
        fs::write(backup, &current).map_err(|e| format!("не удалось сохранить исходный DNS: {e}"))?;
    }
    let original = fs::read_to_string(backup)
        .map_err(|e| format!("не удалось прочитать сохранённый DNS: {e}"))?;
    let desired = render_resolv(&original, servers);
    if fs::read(conf).ok().as_deref() != Some(desired.as_bytes()) {
        write_file(conf, desired.as_bytes(), 0o644)?;
    }
    Ok(())
}

/// Текущая Wi-Fi сеть из `dumpsys connectivity` (Android 6): netid, домены и автоматические DNS.
#[derive(Debug, Clone, PartialEq)]
struct AndroidNet {
    netid: String,
    domains: String,
    dns: Vec<String>,
}

fn valid_domain(token: &str) -> bool {
    !token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn parse_android_dumpsys(text: &str) -> Option<AndroidNet> {
    for line in text.lines() {
        if !line.contains("NetworkAgentInfo{")
            || !line.contains("type: WIFI")
            || !line.contains("state: CONNECTED/CONNECTED")
            || !line.contains("InterfaceName: wlan0")
        {
            continue;
        }
        let after = |marker: &str| line.split_once(marker).map(|(_, rest)| rest);
        let Some(netid) = after("network{").and_then(|r| r.split_once('}')).map(|(id, _)| id.trim()) else {
            continue;
        };
        if netid.is_empty() {
            continue;
        }
        let dns: Vec<String> = after("DnsAddresses: [")
            .and_then(|r| r.split_once(']'))
            .map(|(list, _)| {
                list.split(',')
                    .map(str::trim)
                    .filter(|s| s.parse::<IpAddr>().is_ok())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let domains = after("Domains: ")
            .and_then(|r| r.split_whitespace().next())
            .filter(|d| valid_domain(d))
            .unwrap_or("lan")
            .to_string();
        return Some(AndroidNet { netid: netid.to_string(), domains, dns });
    }
    None
}

/// Аргументы `ndc resolver setnetdns`: пустой список серверов возвращает автоматические DNS сети.
fn android_args(net: &AndroidNet, servers: &[String]) -> Vec<String> {
    let list: &[String] = if servers.is_empty() { &net.dns } else { servers };
    let mut args = vec!["resolver".to_string(), "setnetdns".to_string(), net.netid.clone(), net.domains.clone()];
    args.extend(list.iter().cloned());
    args
}

#[cfg(target_os = "android")]
static ANDROID_APPLIED: Mutex<Option<((String, String, String), std::time::Instant)>> = Mutex::new(None);

#[cfg(target_os = "android")]
fn android_network() -> Result<Option<AndroidNet>, String> {
    let out = std::process::Command::new("/system/bin/dumpsys")
        .arg("connectivity")
        .output()
        .map_err(|e| format!("dumpsys недоступен: {e}"))?;
    if !out.status.success() {
        return Err("dumpsys connectivity завершился с ошибкой".into());
    }
    Ok(parse_android_dumpsys(&String::from_utf8_lossy(&out.stdout)))
}

#[cfg(target_os = "android")]
fn run_ndc(args: &[String]) -> Result<(), String> {
    let out = std::process::Command::new("/system/bin/ndc")
        .args(args)
        .output()
        .map_err(|e| format!("ndc недоступен: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() || !stdout.trim_start().starts_with("200") {
        let msg = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
        return Err(format!("ndc resolver: {msg}"));
    }
    Ok(())
}

/// Android: применяет DNS к текущей Wi-Fi сети. Пока настройка задана, повторно
/// применяет её после переподключения (netid/домены сменились).
#[cfg(target_os = "android")]
pub fn apply(data_dir: &Path, servers: &[String]) -> Result<(), String> {
    let _guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let marker = data_dir.join("dns-android.active");
    let Some(net) = android_network()? else {
        if servers.is_empty() {
            let _ = fs::remove_file(&marker);
            return Ok(());
        }
        return Err("сеть Wi-Fi ещё не подключена".into());
    };
    if servers.is_empty() {
        if !marker.exists() {
            return Ok(());
        }
        if !net.dns.is_empty() {
            run_ndc(&android_args(&net, &[]))?;
        }
        let _ = fs::remove_file(&marker);
        if let Ok(mut applied) = ANDROID_APPLIED.lock() {
            *applied = None;
        }
        return Ok(());
    }
    let key = (net.netid.clone(), net.domains.clone(), servers.join(","));
    // netd не виден в dumpsys, поэтому обновляем его по смене сети и раз в 5 минут:
    // так DNS восстановится, если его перезапишет DHCP/ConnectivityService.
    let same = marker.exists()
        && ANDROID_APPLIED
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .is_some_and(|(saved, at)| saved == key && at.elapsed() < Duration::from_secs(300));
    if same {
        return Ok(());
    }
    run_ndc(&android_args(&net, servers))?;
    fs::write(&marker, servers.join(", ")).map_err(|e| format!("не удалось сохранить отметку DNS: {e}"))?;
    if let Ok(mut applied) = ANDROID_APPLIED.lock() {
        *applied = Some((key, std::time::Instant::now()));
    }
    Ok(())
}

/// Linux: применяет DNS к /etc/resolv.conf; пустое значение возвращает исходный файл.
#[cfg(any(target_os = "linux", test))]
pub fn apply(data_dir: &Path, servers: &[String]) -> Result<(), String> {
    let _guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    apply_linux_files(
        Path::new("/etc/resolv.conf"),
        &data_dir.join("dns-resolv.conf.auto"),
        servers,
    )
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn apply(_data_dir: &Path, servers: &[String]) -> Result<(), String> {
    if servers.is_empty() {
        Ok(())
    } else {
        Err("Настройка DNS пока поддерживается только на Linux-колонках и Android".into())
    }
}

/// Раз в 15 секунд поддерживает выбранный DNS после переподключений и DHCP.
pub fn spawn_watch(store: Store, data_dir: PathBuf) {
    let _ = thread::Builder::new().name("dns".into()).spawn(move || loop {
        let list = servers(&store.with(|s| s.dns_servers.clone()));
        if let Err(e) = apply(&data_dir, &list) {
            log::warn!("DNS: {e}");
        }
        thread::sleep(Duration::from_secs(15));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jarvis-dns-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn normalizes_only_ip_addresses() {
        assert_eq!(normalize_text(" 1.1.1.1, 8.8.8.8  1.1.1.1 ").unwrap(), "1.1.1.1, 8.8.8.8");
        assert_eq!(normalize_text("").unwrap(), "");
        assert_eq!(normalize_text("2606:4700:4700:0::1111").unwrap(), "2606:4700:4700::1111");
        for bad in ["1.1.1", "dns.google", "1.1.1.1:53", "1.1.1.1; reboot"] {
            assert!(normalize_text(bad).is_err(), "{bad}");
        }
        assert!(normalize_text("1.1.1.1 8.8.8.8 9.9.9.9 4.2.2.1").is_err());
    }

    #[test]
    fn linux_resolv_conf_keeps_search_and_restores_auto() {
        let dir = tmp("linux");
        let conf = dir.join("resolv.conf");
        let backup = dir.join("resolv.auto");
        let original = "domain lan\nsearch lan\nnameserver 127.0.0.1\noptions edns0\n";
        std::fs::write(&conf, original).unwrap();

        apply_linux_files(&conf, &backup, &["1.1.1.1".into(), "8.8.8.8".into()]).unwrap();
        let body = std::fs::read_to_string(&conf).unwrap();
        assert!(body.contains("search lan"));
        assert!(body.contains("options edns0"));
        assert!(body.contains("nameserver 1.1.1.1\n"));
        assert!(body.contains("nameserver 8.8.8.8\n"));
        assert!(!body.contains("127.0.0.1"));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);

        apply_linux_files(&conf, &backup, &["9.9.9.9".into()]).unwrap();
        let body = std::fs::read_to_string(&conf).unwrap();
        assert!(body.contains("nameserver 9.9.9.9\n"));
        assert!(body.contains("search lan"));
        assert!(!body.contains("1.1.1.1"));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);

        apply_linux_files(&conf, &backup, &[]).unwrap();
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), original);
        assert!(!backup.exists());
        apply_linux_files(&conf, &backup, &[]).unwrap();
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_android_wifi_dns_and_builds_ndc_arguments() {
        let text = r#"Current Networks:
  NetworkAgentInfo{ ni{[type: WIFI[], state: CONNECTED/CONNECTED, reason: (unspecified), extra: "AfiNo4ka", roaming: false, failover: false, isAvailable: true]}  network{100}  lp{{InterfaceName: wlan0 LinkAddresses: [fe80::1/64,192.168.1.150/24,]  Routes: [0.0.0.0/0 -> 192.168.1.1 wlan0,] DnsAddresses: [fdab:f6f0:9d60::1,192.168.1.1,] Domains: lan MTU: 0 TcpBufferSizes: 524288,1048576}}  nc{[ Transports: WIFI Capabilities: INTERNET&NOT_RESTRICTED ]} }
"#;
        let net = parse_android_dumpsys(text).unwrap();
        assert_eq!(net.netid, "100");
        assert_eq!(net.domains, "lan");
        assert_eq!(net.dns, ["fdab:f6f0:9d60::1", "192.168.1.1"]);
        assert_eq!(
            android_args(&net, &["1.1.1.1".into(), "8.8.8.8".into()]),
            ["resolver", "setnetdns", "100", "lan", "1.1.1.1", "8.8.8.8"]
        );
        assert_eq!(
            android_args(&net, &[]),
            ["resolver", "setnetdns", "100", "lan", "fdab:f6f0:9d60::1", "192.168.1.1"]
        );
        assert!(parse_android_dumpsys("Active default network: 100\n").is_none());
    }
}
