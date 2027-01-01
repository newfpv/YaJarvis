//! Локальное управление Wi-Fi через `wpa_cli -i wlan0` для автономной работы без maind/wifid.
//! Никогда не логирует пароли Wi-Fi (PSK) и отклоняет управляющие символы.

use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WifiStatus {
    pub supported: bool,
    pub connected: bool,
    pub ssid: String,
    pub ip: String,
    pub state: String,
    pub id: Option<u32>,
    pub bssid: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScanEntry {
    pub ssid: String,
    pub signal: i32,
    pub secured: bool,
    #[serde(default)]
    pub freq: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SavedNetwork {
    pub id: u32,
    pub ssid: String,
    pub bssid: String,
    pub current: bool,
    pub disabled: bool,
}

pub fn decode_wpa_ssid(raw: &str) -> String {
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1] == b'x' {
            if let Ok(hex) = std::str::from_utf8(&b[i + 2..i + 4])
                && let Ok(val) = u8::from_str_radix(hex, 16)
            {
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_status(raw: &str) -> WifiStatus {
    let mut st = WifiStatus {
        supported: true,
        ..Default::default()
    };
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "ssid" => st.ssid = decode_wpa_ssid(v),
                "ip_address" => st.ip = v.trim().to_string(),
                "id" => st.id = v.trim().parse().ok(),
                "bssid" => st.bssid = v.trim().to_ascii_lowercase(),
                "wpa_state" => {
                    st.state = v.trim().to_string();
                    st.connected = st.state == "COMPLETED";
                }
                _ => {}
            }
        }
    }
    st
}

pub fn parse_scan_results(raw: &str) -> Vec<ScanEntry> {
    let mut by_ssid: std::collections::BTreeMap<String, ScanEntry> = std::collections::BTreeMap::new();
    for line in raw.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let ssid = decode_wpa_ssid(cols[4].trim());
        if ssid.is_empty() {
            continue;
        }
        let freq = cols[1].trim().parse::<u32>().unwrap_or(0);
        let signal = cols[2].trim().parse::<i32>().unwrap_or(-100);
        let flags = cols[3];
        let secured = flags.contains("WPA") || flags.contains("WEP") || flags.contains("RSN");
        by_ssid
            .entry(ssid.clone())
            .and_modify(|e| {
                if signal > e.signal {
                    e.signal = signal;
                    e.secured = secured;
                    e.freq = freq;
                }
            })
            .or_insert(ScanEntry { ssid, signal, secured, freq });
    }
    let mut out: Vec<ScanEntry> = by_ssid.into_values().collect();
    out.sort_by(|a, b| b.signal.cmp(&a.signal));
    out
}

pub fn parse_list_networks(raw: &str) -> Vec<SavedNetwork> {
    let mut out = vec![];
    for line in raw.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 2 {
            continue;
        }
        let Ok(id) = cols[0].trim().parse::<u32>() else {
            continue;
        };
        let flags = cols.get(3).copied().unwrap_or("");
        if flags.contains("[P2P-PERSISTENT]") { continue; }
        out.push(SavedNetwork {
            id,
            ssid: decode_wpa_ssid(cols[1]),
            bssid: cols.get(2).copied().filter(|s|!s.trim().is_empty()).unwrap_or("any").trim().to_ascii_lowercase(),
            current: flags.contains("[CURRENT]"),
            disabled: flags.contains("[DISABLED]"),
        });
    }
    out
}

pub const WPA_CONF_PATH: &str = "/bkupgrade/data/wpa_supplicant.conf";
pub const ALT_WPA_CONF_PATH: &str = "/data/wpa_supplicant.conf";

pub fn parse_wpa_conf_from_cmdline(cmdline: &[u8]) -> Option<std::path::PathBuf> {
    let mut expect_arg = false;
    for raw in cmdline.split(|&b| b == 0) {
        let Ok(arg) = std::str::from_utf8(raw) else { continue };
        let arg = arg.trim();
        if arg.is_empty() {
            continue;
        }
        if expect_arg {
            return Some(std::path::PathBuf::from(arg));
        }
        if arg == "-c" {
            expect_arg = true;
        } else if let Some(rest) = arg.strip_prefix("-c")
            && !rest.is_empty()
        {
            return Some(std::path::PathBuf::from(rest));
        }
    }
    None
}

pub fn resolve_wpa_conf_path(
    proc_cmdline: Option<&[u8]>,
    exists: impl Fn(&std::path::Path) -> bool,
) -> std::path::PathBuf {
    if let Some(bytes) = proc_cmdline
        && let Some(p) = parse_wpa_conf_from_cmdline(bytes)
    {
        return p;
    }
    for candidate in [WPA_CONF_PATH, ALT_WPA_CONF_PATH] {
        let p = std::path::Path::new(candidate);
        if exists(p) {
            return p.to_path_buf();
        }
    }
    if exists(std::path::Path::new("/bkupgrade/data")) || exists(std::path::Path::new("/bkupgrade")) {
        return std::path::PathBuf::from(WPA_CONF_PATH);
    }
    if exists(std::path::Path::new("/data")) {
        return std::path::PathBuf::from(ALT_WPA_CONF_PATH);
    }
    std::path::PathBuf::from(WPA_CONF_PATH)
}

pub fn detect_wpa_conf_path() -> std::path::PathBuf {
    let mut running_cmdline: Option<Vec<u8>> = None;
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for entry in rd.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let Ok(bytes) = std::fs::read(entry.path().join("cmdline")) else {
                continue;
            };
            let first = bytes.split(|&b| b == 0).next().unwrap_or_default();
            let bin = std::str::from_utf8(first).unwrap_or("");
            if bin.rsplit('/').next() == Some("wpa_supplicant")
                && parse_wpa_conf_from_cmdline(&bytes).is_some()
            {
                running_cmdline = Some(bytes);
                break;
            }
        }
    }
    resolve_wpa_conf_path(running_cmdline.as_deref(), |p| p.exists())
}

pub(crate) fn validate_ssid(ssid: &str) -> Result<String, String> {
    let s = ssid.trim();
    if s.is_empty() || s.len() > 32 || s.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
        return Err("Некорректное имя сети (SSID)".into());
    }
    Ok(s.to_string())
}

pub(crate) fn validate_psk(psk: &str) -> Result<(), String> {
    if psk.is_empty() {
        return Ok(());
    }
    if !(8..=63).contains(&psk.len()) || psk.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
        return Err("Пароль Wi-Fi должен быть от 8 до 63 символов без спецсимволов кавычек".into());
    }
    Ok(())
}

fn block_field<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    for line in block.lines() {
        let trimmed = line.trim();
        let Some((k, v)) = trimmed.split_once('=') else { continue };
        if k.trim() == key {
            return Some(v.trim());
        }
    }
    None
}

fn block_ssid(block: &str) -> Option<String> {
    let val = block_field(block, "ssid")?;
    if let Some(inner) = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(inner.to_string())
    } else {
        Some(decode_wpa_ssid(val))
    }
}

/// Объединяет сохранённый `wpa_supplicant.conf` с новой сетью (или сбрасывает старые при `forget_old`).
/// Никогда не логирует пароль сети (PSK).
pub fn merge_wpa_supplicant_conf(existing: &str, ssid: &str, psk: &str, forget_old: bool) -> Result<String, String> {
    let ssid = validate_ssid(ssid)?;
    validate_psk(psk)?;

    let mut headers: Vec<String> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    let mut cur_block: Option<String> = None;

    for raw_line in existing.lines() {
        let trimmed = raw_line.trim();
        if let Some(ref mut block) = cur_block {
            block.push('\n');
            block.push_str(raw_line);
            if trimmed == "}" {
                blocks.push(std::mem::take(block));
                cur_block = None;
            }
            continue;
        }
        if trimmed.starts_with("network=") && trimmed.ends_with('{') {
            cur_block = Some(raw_line.to_string());
        } else if !trimmed.is_empty() {
            headers.push(raw_line.to_string());
        }
    }

    let has_ctrl = headers.iter().any(|l| l.trim_start().starts_with("ctrl_interface="));
    let has_upd = headers.iter().any(|l| l.trim_start().starts_with("update_config="));
    if !has_ctrl {
        headers.insert(0, "ctrl_interface=/var/run/wpa_supplicant".into());
    }
    if !has_upd {
        let pos = usize::from(!has_ctrl);
        headers.insert(pos.min(headers.len()), "update_config=1".into());
    }

    let kept: Vec<String> = if forget_old {
        Vec::new()
    } else {
        blocks
            .into_iter()
            .filter(|b| block_ssid(b).as_deref() != Some(ssid.as_str()))
            .collect()
    };

    let next_prio = if forget_old {
        10
    } else {
        let max_prio = kept
            .iter()
            .filter_map(|b| block_field(b, "priority")?.parse::<i32>().ok())
            .fold(0i32, |acc, p| acc.max(p));
        max_prio.saturating_add(10)
    };

    let mut out = headers.join("\n");
    out.push_str("\n");
    for b in &kept {
        out.push('\n');
        out.push_str(b.trim());
        out.push('\n');
    }
    out.push('\n');
    out.push_str("network={\n");
    out.push_str(&format!("\tssid=\"{ssid}\"\n"));
    out.push_str("\tscan_ssid=1\n");
    if psk.is_empty() {
        out.push_str("\tkey_mgmt=NONE\n");
    } else {
        out.push_str(&format!("\tpsk=\"{psk}\"\n"));
        out.push_str("\tkey_mgmt=WPA-PSK\n");
        out.push_str("\tauth_alg=OPEN\n");
    }
    out.push_str(&format!("\tpriority={next_prio}\n"));
    out.push_str("}\n");
    Ok(out)
}

pub fn write_wpa_supplicant_conf(path: &std::path::Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    crate::settings::write_atomic(path, content.as_bytes(), 0o600)
        .map_err(|e| format!("запись {}: {e}", path.display()))?;
    #[cfg(target_os = "linux")]
    if std::path::Path::new("/sbin/restorecon").exists() {
        if let Err(e) = std::process::Command::new("/sbin/restorecon").arg(path).status() {
            log::warn!("restorecon {}: {e}", path.display());
        }
    }
    Ok(())
}

pub fn parse_usable_sta_ipv4(raw: &str) -> Option<std::net::Ipv4Addr> {
    let ip: std::net::Ipv4Addr = raw.trim().parse().ok()?;
    let oct = ip.octets();
    if ip.is_loopback() || ip.is_unspecified() || (oct[0] == 169 && oct[1] == 254) || oct == crate::wifi_ap::AP_IP {
        return None;
    }
    Some(ip)
}

pub fn parse_wlan0_ipv4(ip_output: &str) -> Option<String> {
    for line in ip_output.lines() {
        let mut tokens = line.split_whitespace();
        while let Some(tok) = tokens.next() {
            if tok != "inet" {
                continue;
            }
            let Some(cidr) = tokens.next() else { break };
            let ip_str = cidr.split('/').next().unwrap_or("");
            if let Some(ip) = parse_usable_sta_ipv4(ip_str) {
                return Some(ip.to_string());
            }
        }
    }
    None
}

fn read_wlan0_ipv4_output() -> Option<String> {
    if !cfg!(unix) {
        return None;
    }
    let bin = if std::path::Path::new("/sbin/ip").exists() {
        "/sbin/ip"
    } else {
        "ip"
    };
    let out = Command::new(bin)
        .args(["-4", "-o", "addr", "show", "dev", "wlan0"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

// A failed observation is not evidence that dhcpcd removed the previous address.
pub(crate) fn manager_interface_ipv4() -> Result<Option<String>, String> {
    let output = read_wlan0_ipv4_output().ok_or("Не удалось прочитать адрес интерфейса")?;
    let mut addresses = output.lines().filter_map(parse_wlan0_ipv4);
    let first = addresses.next();
    if addresses.next().is_some() {
        return Err("Неоднозначный адрес интерфейса".into());
    }
    Ok(first)
}

pub fn has_ipv4_on_wlan0() -> Option<String> {
    read_wlan0_ipv4_output().as_deref().and_then(parse_wlan0_ipv4)
}

pub fn evaluate_sta_connectivity(
    wpa: Option<&WifiStatus>,
    ip_stdout: Option<&str>,
    operstate: Option<&str>,
    carrier: Option<&str>,
) -> Option<std::net::Ipv4Addr> {
    if let Some(st) = wpa
        && st.supported
    {
        if !st.connected {
            return None;
        }
    } else {
        let up = operstate.map(str::trim) == Some("up");
        let link = carrier.map(str::trim) == Some("1");
        if !up || !link {
            return None;
        }
    }
    ip_stdout
        .and_then(parse_wlan0_ipv4)
        .and_then(|s| parse_usable_sta_ipv4(&s))
        .or_else(|| wpa.and_then(|s| parse_usable_sta_ipv4(&s.ip)))
}

pub fn connected_sta_ipv4() -> (Option<std::net::Ipv4Addr>, String) {
    if !cfg!(unix) {
        return (None, "non-unix".into());
    }
    let wpa = run_wpa(&["status"]).ok().map(|raw| parse_status(&raw));
    let ip_stdout = read_wlan0_ipv4_output();
    let operstate = std::fs::read_to_string("/sys/class/net/wlan0/operstate").ok();
    let carrier = std::fs::read_to_string("/sys/class/net/wlan0/carrier").ok();

    let ip = evaluate_sta_connectivity(
        wpa.as_ref(),
        ip_stdout.as_deref(),
        operstate.as_deref(),
        carrier.as_deref(),
    );
    let diag = if let Some(ref st) = wpa
        && st.supported
    {
        let ip_diag = if ip.is_some() {
            "ok"
        } else if st.connected {
            "no-ipv4"
        } else {
            "disconnected"
        };
        format!(
            "wpa_state={},{}",
            if st.state.is_empty() { "?" } else { st.state.as_str() },
            ip_diag
        )
    } else {
        format!(
            "operstate={},carrier={}",
            operstate.as_deref().map(str::trim).unwrap_or("?"),
            carrier.as_deref().map(str::trim).unwrap_or("?")
        )
    };
    (ip, diag)
}

pub(crate) fn run_wpa(args: &[&str]) -> Result<String, String> {
    if !cfg!(unix) {
        return Err("Wi-Fi настраивается только на колонке".into());
    }
    let bin = if std::path::Path::new("/usr/sbin/wpa_cli").exists() {
        "/usr/sbin/wpa_cli"
    } else {
        "wpa_cli"
    };
    use std::{io::Read, process::Stdio, time::{Duration, Instant}};
    let mut child = Command::new(bin)
        .args(["-i", "wlan0"])
        .args(args)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("wpa_cli: {e}"))?;
    let stdout = child.stdout.take().ok_or("Нет вывода wpa_cli")?;
    let reader = std::thread::spawn(move || {
        let mut bytes = vec![];
        stdout.take(1 << 20).read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => { let _ = child.kill(); let _ = child.wait(); break None; }
        }
    };
    let bytes = reader.join().map_err(|_| "Ошибка чтения wpa_cli")?.map_err(|_| "Ошибка чтения wpa_cli")?;
    if bytes.len() == 1 << 20 {return Err("Слишком большой ответ wpa_cli".into());}
    match status {
        Some(s) if s.success() => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        None => Err("Нет ответа wpa_cli".into()),
        _ => Err("wpa_cli завершился с ошибкой".into()),
    }
}

pub fn status() -> WifiStatus {
    run_wpa(&["status"]).map(|s| parse_status(&s)).unwrap_or_default()
}

pub(crate) fn manager_status() -> Result<WifiStatus, String> {
    let mut status = parse_status(&run_wpa(&["status"])?);
    if status.state.is_empty() { return Err("Нет статуса Wi-Fi".into()); }
    // Never use stale wpa_cli ip_address for an operation. Read the actual WLAN interface.
    status.ip.clear();
    Ok(status)
}

pub fn list_networks() -> Result<Vec<SavedNetwork>, String> {
    let raw = run_wpa(&["list_networks"])?;
    if !raw.lines().next().is_some_and(|s| s.starts_with("network id / ssid")) {
        return Err("Не удалось прочитать сохранённые сети Wi-Fi".into());
    }
    Ok(parse_list_networks(&raw))
}


pub(crate) fn manager_list_networks() -> Result<Vec<SavedNetwork>,String>{
    parse_manager_list_networks(&run_wpa(&["list_networks"])?)
}
pub(crate) fn manager_list_networks_allow_blank()->Result<Vec<SavedNetwork>,String>{
    parse_manager_list_networks_inner(&run_wpa(&["list_networks"])?,true)
}
fn parse_manager_list_networks(raw:&str)->Result<Vec<SavedNetwork>,String>{
    parse_manager_list_networks_inner(raw,false)
}
fn parse_manager_list_networks_inner(raw:&str,allow_blank:bool)->Result<Vec<SavedNetwork>,String>{
    let mut lines=raw.lines();
    if !lines.next().is_some_and(|s|s.starts_with("network id / ssid")) {return Err("Нет списка сохранённых сетей".into());}
    for line in lines {
        let cols:Vec<_>=line.split('\t').collect();
        if cols.len()!=4 || cols[0].parse::<u32>().is_err() || cols[3].contains("[P2P-PERSISTENT]"){
            return Err("Формат сохранённых сетей не поддерживается".into());
        }
        let ssid=decode_wpa_ssid(cols[1]);
        let bssid=cols[2];
        let valid_bssid=bssid=="any" || {
            let parts:Vec<_>=bssid.split(':').collect();parts.len()==6 && parts.iter().all(|p|p.len()==2 && p.bytes().all(|c|c.is_ascii_hexdigit()))
        };
        if (ssid.is_empty() && (!allow_blank || !cols[3].contains("[DISABLED]"))) || ssid.contains('\u{fffd}') || ssid.chars().any(|c| c.is_control()) || !valid_bssid{return Err("Неподдерживаемый профиль сети".into());}
    }
    let result=parse_list_networks(raw);
    let mut ids=std::collections::BTreeSet::new();
    if result.iter().any(|n|!ids.insert(n.id)){return Err("Неоднозначные идентификаторы сетей".into());}
    Ok(result)
}

pub fn scan() -> Result<Vec<ScanEntry>, String> {
    let before_raw = run_wpa(&["scan_results"]).unwrap_or_default();
    let mut best = parse_scan_results(&before_raw);
    if let Ok(resp) = run_wpa(&["scan"])
        && resp.contains("FAIL-BUSY")
    {
        std::thread::sleep(std::time::Duration::from_millis(600));
        let _ = run_wpa(&["scan"]);
    }
    let start = std::time::Instant::now();
    let mut last_count = best.len();
    let mut stable = 0u32;
    let mut last_err: Option<String> = None;
    while start.elapsed() < std::time::Duration::from_millis(4800) {
        std::thread::sleep(std::time::Duration::from_millis(400));
        match run_wpa(&["scan_results"]) {
            Ok(raw) => {
                let parsed = parse_scan_results(&raw);
                if parsed.len() > best.len()
                    || (!parsed.is_empty() && raw != before_raw && parsed.len() >= best.len())
                {
                    best = parsed;
                }
                if best.len() == last_count {
                    stable += 1;
                } else {
                    last_count = best.len();
                    stable = 0;
                }
                if start.elapsed() >= std::time::Duration::from_millis(2800)
                    && best.len() >= 2
                    && stable >= 2
                {
                    break;
                }
            }
            Err(e) => last_err = Some(e),
        }
    }
    if best.is_empty()
        && let Some(e) = last_err
    {
        return Err(e);
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wpa_outputs_and_utf8_ssids() {
        let st = parse_status("bssid=00:11:22:33:44:55\nssid=Dom_\\xd0\\x94\\xd0\\xbe\\xd0\\xbc\nip_address=192.168.2.72\nwpa_state=COMPLETED\n");
        assert!(st.connected);
        assert_eq!(st.ssid, "Dom_Дом");
        assert_eq!(st.ip, "192.168.2.72");

        let scan = parse_scan_results(
            "bssid / frequency / signal level / flags / ssid\n00:11:22:33:44:55\t5180\t-45\t[WPA2-PSK-CCMP][ESS]\tHomeNet\n00:11:22:33:44:66\t2412\t-70\t[WPA2-PSK-CCMP][ESS]\tHomeNet\n00:11:22:33:44:77\t2437\t-60\t[ESS]\tGuest\n",
        );
        assert_eq!(scan.len(), 2);
        assert_eq!(scan[0], ScanEntry { ssid: "HomeNet".into(), signal: -45, secured: true, freq: 5180 });
        assert_eq!(scan[1], ScanEntry { ssid: "Guest".into(), signal: -60, secured: false, freq: 2437 });

        let nets = parse_list_networks("network id / ssid / bssid / flags\n0\tHomeNet\tany\t[CURRENT]\n");
        assert_eq!(nets, vec![SavedNetwork { id: 0, ssid: "HomeNet".into(), bssid: "any".into(), current: true, disabled: false }]);
    }

    #[test]
    fn managed_roster_never_silently_omits_profiles() {
        let header="network id / ssid / bssid / flags\n";
        let good=format!("{header}3\tSame\tany\t[CURRENT]\n7\tSame\t00:aa:bb:cc:dd:ee\t[DISABLED]\n");
        let list=parse_manager_list_networks(&good).unwrap();
        assert_eq!(list.len(),2);assert_eq!(list[1].bssid,"00:aa:bb:cc:dd:ee");
        for row in ["oops\tSame\tany\t[DISABLED]\n","7\tSame\tany\t[P2P-PERSISTENT]\n","7\tSame\tany\n","7\tSame\tinvalid\t[DISABLED]\n","3\tSame\tany\t[DISABLED]\n"] {
            assert!(parse_manager_list_networks(&format!("{good}{row}")).is_err());
        }
    }

    #[test]
    fn validates_ssid_and_psk_against_injection() {
        assert!(validate_ssid("Home\"Net").is_err());
        assert!(validate_ssid("").is_err());
        assert!(validate_ssid("HomeNet").is_ok());
        assert!(validate_psk("short").is_err());
        assert!(validate_psk("bad\"pass123").is_err());
        assert!(validate_psk("validpass123").is_ok());
        assert!(validate_psk("").is_ok());
    }

    #[test]
    fn merge_wpa_supplicant_preserves_replaces_and_forgets() {
        let existing = "\
ctrl_interface=/var/run/wpa_supplicant
update_config=1

network={
\tssid=\"NewFPV_5G\"
\tpsk=\"secret123\"
\tkey_mgmt=WPA-PSK
\tpriority=2222
}

network={
\tssid=\"OldNet\"
\tpsk=\"oldsecret\"
\tkey_mgmt=WPA-PSK
}
";
        let added = merge_wpa_supplicant_conf(existing, "GuestWiFi", "guestpass12", false).unwrap();
        assert!(added.contains("ssid=\"NewFPV_5G\""));
        assert!(added.contains("ssid=\"OldNet\""));
        assert!(added.contains("ssid=\"GuestWiFi\""));
        assert!(added.contains("priority=2232"));

        // Повторное сохранение той же сети заменяет старый блок, а не плодит дубликат
        let updated = merge_wpa_supplicant_conf(existing, "NewFPV_5G", "newpass1234", false).unwrap();
        assert_eq!(updated.matches("ssid=\"NewFPV_5G\"").count(), 1);
        assert!(updated.contains("psk=\"newpass1234\""));
        assert!(updated.contains("ssid=\"OldNet\""));
        assert!(updated.contains("priority=10"));

        // Сброс старых сетей + открытая сеть
        let forgotten = merge_wpa_supplicant_conf(existing, "OpenCafe", "", true).unwrap();
        assert!(!forgotten.contains("NewFPV_5G"));
        assert!(!forgotten.contains("OldNet"));
        assert!(forgotten.contains("ssid=\"OpenCafe\""));
        assert!(forgotten.contains("key_mgmt=NONE"));
        assert!(forgotten.contains("priority=10"));

        // Пустой конфиг + инъекция
        let fresh = merge_wpa_supplicant_conf("", "HomeNet", "password12", false).unwrap();
        assert!(fresh.contains("ctrl_interface=/var/run/wpa_supplicant"));
        assert!(fresh.contains("update_config=1"));
        assert!(fresh.contains("priority=10"));
        assert!(merge_wpa_supplicant_conf("", "Bad\"Net", "password12", false).is_err());
    }

    #[test]
    fn parse_wlan0_ipv4_filters_ap_and_link_local() {
        assert_eq!(
            parse_wlan0_ipv4("3: wlan0    inet 192.168.2.72/24 brd 192.168.2.255 scope global wlan0\n"),
            Some("192.168.2.72".to_string())
        );
        assert_eq!(
            parse_wlan0_ipv4("3: wlan0    inet 169.254.1.2/16 scope global wlan0\n"),
            None
        );
        assert_eq!(
            parse_wlan0_ipv4("3: wlan0    inet 192.168.4.1/24 scope global wlan0\n"),
            None
        );
        assert_eq!(
            parse_wlan0_ipv4("1: lo       inet 127.0.0.1/8 scope host lo\n"),
            None
        );
    }

    /// #342: домашняя сеть 192.168.4.0/24 подходит, не подходит только адрес самой точки доступа.
    #[test]
    fn home_network_may_use_the_same_subnet_as_the_setup_hotspot() {
        assert_eq!(
            parse_wlan0_ipv4("3: wlan0    inet 192.168.4.23/24 brd 192.168.4.255 scope global wlan0\n"),
            Some("192.168.4.23".to_string())
        );
        assert_eq!(parse_usable_sta_ipv4("192.168.4.254\n"), Some(std::net::Ipv4Addr::new(192, 168, 4, 254)));
        assert_eq!(parse_usable_sta_ipv4(crate::wifi_ap::AP_IP_STR), None);
    }

    #[test]
    fn evaluate_sta_connectivity_ignores_stale_ip_when_disconnected() {
        let ip_out = "3: wlan0    inet 192.168.2.72/24 brd 192.168.2.255 scope global wlan0\n";
        let disconn = WifiStatus {
            supported: true,
            connected: false,
            ssid: String::new(),
            ip: "192.168.2.72".into(),
            state: "DISCONNECTED".into(),
            ..Default::default()
        };
        assert_eq!(
            evaluate_sta_connectivity(Some(&disconn), Some(ip_out), Some("down"), Some("0")),
            None
        );

        let scanning = WifiStatus {
            state: "SCANNING".into(),
            ..disconn.clone()
        };
        assert_eq!(
            evaluate_sta_connectivity(Some(&scanning), Some(ip_out), Some("up"), Some("1")),
            None
        );

        let ap_ip = WifiStatus {
            supported: true,
            connected: true,
            ssid: "Home".into(),
            ip: "192.168.4.1".into(),
            state: "COMPLETED".into(),
            ..Default::default()
        };
        assert_eq!(
            evaluate_sta_connectivity(Some(&ap_ip), Some("3: wlan0 inet 192.168.4.1/24"), None, None),
            None
        );

        let ok = WifiStatus {
            supported: true,
            connected: true,
            ssid: "Home".into(),
            ip: String::new(),
            state: "COMPLETED".into(),
            ..Default::default()
        };
        assert_eq!(
            evaluate_sta_connectivity(Some(&ok), Some(ip_out), None, None),
            Some(std::net::Ipv4Addr::new(192, 168, 2, 72))
        );

        // wpa_cli недоступен: проверяем operstate + carrier
        let unsupported = WifiStatus::default();
        assert_eq!(
            evaluate_sta_connectivity(Some(&unsupported), Some(ip_out), Some("down"), Some("0")),
            None
        );
        assert_eq!(
            evaluate_sta_connectivity(Some(&unsupported), Some(ip_out), Some("up\n"), Some("1\n")),
            Some(std::net::Ipv4Addr::new(192, 168, 2, 72))
        );
    }

    #[test]
    fn resolves_wpa_conf_path_from_cmdline_or_filesystem() {
        use std::path::PathBuf;
        assert_eq!(
            parse_wpa_conf_from_cmdline(b"/usr/sbin/wpa_supplicant\0-B\0-iwlan0\0-c/data/wpa_supplicant.conf\0"),
            Some(PathBuf::from("/data/wpa_supplicant.conf"))
        );
        assert_eq!(
            parse_wpa_conf_from_cmdline(b"wpa_supplicant\0-c\0/custom/wpa.conf\0"),
            Some(PathBuf::from("/custom/wpa.conf"))
        );
        assert_eq!(
            resolve_wpa_conf_path(
                Some(b"/usr/sbin/wpa_supplicant\0-c/data/wpa_supplicant.conf\0"),
                |_| false
            ),
            PathBuf::from("/data/wpa_supplicant.conf")
        );
        assert_eq!(
            resolve_wpa_conf_path(None, |p| p == std::path::Path::new("/data")),
            PathBuf::from(ALT_WPA_CONF_PATH)
        );
        assert_eq!(
            resolve_wpa_conf_path(None, |p| p == std::path::Path::new(WPA_CONF_PATH) || p == std::path::Path::new("/data")),
            PathBuf::from(WPA_CONF_PATH)
        );
        assert_eq!(
            resolve_wpa_conf_path(None, |p| p == std::path::Path::new("/bkupgrade/data")),
            PathBuf::from(WPA_CONF_PATH)
        );
    }
}
