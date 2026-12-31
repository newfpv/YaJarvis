//! DNS из панели. На Linux-колонках управляем источником конфига штатного
//! Unbound (`/data/unbound.conf.head`, который читает dhcpcd-хук), на Android —
//! netd текущей Wi-Fi сети. `/etc/resolv.conf` на Linux не трогаем.

use std::net::IpAddr;

pub const MAX_SERVERS: usize = 3;

const OLD_HEAD_MARKERS: &[&str] = &["# jarvis-dns: managed-head", "# jarvis-dns: managed"];
const HOOK_MARKER: &str = "# jarvis-dns-filter";
#[cfg(any(target_os = "linux", test))]
const HOOK_ANCHOR: &str = "if change_file /etc/unbound/unbound.conf \"$ucf\"; then";
#[cfg(target_os = "linux")]
const UNBOUND_CONF: &str = "/etc/unbound/unbound.conf";
#[cfg(target_os = "linux")]
const UNBOUND_HEAD: &str = "/data/unbound.conf.head";
#[cfg(target_os = "linux")]
const UNBOUND_HEAD_DEFAULT: &str = "/usr/share/unbound/unbound.conf.head";
#[cfg(target_os = "linux")]
const UNBOUND_INIT: &str = "/etc/init.d/S70unbound";
#[cfg(target_os = "linux")]
const HOOK_DIRS: &[&str] = &[
    "/lib/dhcpcd/dhcpcd-hooks",
    "/usr/lib/dhcpcd/dhcpcd-hooks",
    "/usr/libexec/dhcpcd-hooks",
];
#[cfg(target_os = "linux")]
const CA_BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/ssl/cert.pem",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ca-certificates/extracted/tls-ca-bundle.pem",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Dhcp,
    Custom,
}

impl Mode {
    pub fn parse(s: &str) -> Mode {
        match s.trim().to_ascii_lowercase().as_str() {
            "dhcp" => Mode::Dhcp,
            "custom" => Mode::Custom,
            _ => Mode::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Dhcp => "dhcp",
            Mode::Custom => "custom",
        }
    }

    /// Пустой режим у старых настроек: непустые серверы означают custom.
    pub fn effective(mode: &str, servers_text: &str) -> Mode {
        if mode.trim().is_empty() {
            if servers_text.trim().is_empty() {
                Mode::Auto
            } else {
                Mode::Custom
            }
        } else {
            Mode::parse(mode)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub ip: IpAddr,
    /// Some(имя) — DoT через `tls://IP#имя`; None — обычный DNS по IP.
    pub tls_name: Option<String>,
}

impl Entry {
    fn is_tls(&self) -> bool {
        self.tls_name.is_some()
    }
}

fn valid_host(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

fn parse_entry(token: &str) -> Result<Entry, String> {
    if let Some(rest) = token.strip_prefix("tls://") {
        let (ip_part, name) = rest
            .split_once('#')
            .ok_or_else(|| "Для DoT укажите имя сервера: tls://1.1.1.1#cloudflare-dns.com".to_string())?;
        let ip: IpAddr = ip_part
            .parse()
            .map_err(|_| format!("«{token}» — не IP-адрес. Пример: tls://1.1.1.1#cloudflare-dns.com"))?;
        let name = name.trim().trim_end_matches('.').to_ascii_lowercase();
        if !valid_host(&name) {
            return Err(format!("«{token}» — некорректное имя сервера для проверки сертификата"));
        }
        Ok(Entry { ip, tls_name: Some(name) })
    } else {
        let ip: IpAddr = token
            .parse()
            .map_err(|_| format!("«{token}» — не IP-адрес. Пример: 1.1.1.1, 8.8.8.8"))?;
        Ok(Entry { ip, tls_name: None })
    }
}

fn entry_text(e: &Entry) -> String {
    match &e.tls_name {
        Some(name) => format!("tls://{}#{name}", e.ip),
        None => e.ip.to_string(),
    }
}

/// Проверяет и приводит список серверов к виду «1.1.1.1, tls://1.1.1.1#name».
pub fn normalize_text(text: &str) -> Result<String, String> {
    let mut out: Vec<Entry> = Vec::new();
    for word in text.split(|c: char| c == ',' || c.is_whitespace()).filter(|w| !w.is_empty()) {
        let entry = parse_entry(word)?;
        if let Some(first) = out.first() {
            if first.is_tls() != entry.is_tls() {
                return Err("Нельзя смешивать обычные IP и tls:// в одном списке".into());
            }
        }
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    if out.len() > MAX_SERVERS {
        return Err(format!("Можно указать не больше {MAX_SERVERS} DNS-серверов"));
    }
    Ok(out.iter().map(entry_text).collect::<Vec<_>>().join(", "))
}

pub fn servers(text: &str) -> Vec<Entry> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .filter_map(|w| parse_entry(w).ok())
        .fold(Vec::new(), |mut out, entry| {
            if !out.contains(&entry) {
                out.push(entry);
            }
            out
        })
}

/// Отвечает ли хоть один сервер. С опечаткой в адресе колонка осталась бы без интернета.
pub fn answers(entries: &[Entry]) -> Result<(), String> {
    use std::sync::mpsc;
    let (found, wait) = mpsc::channel();
    for entry in entries.iter().cloned() {
        let found = found.clone();
        std::thread::spawn(move || {
            let ok = if entry.is_tls() { dot_answers(entry.ip) } else { udp_answers((entry.ip, 53).into()) };
            let _ = found.send(ok);
        });
    }
    drop(found);
    if wait.iter().any(|ok| ok) {
        return Ok(());
    }
    let list = entries.iter().map(|e| e.ip.to_string()).collect::<Vec<_>>().join(", ");
    Err(format!("DNS не ответил: {list}. Проверьте адрес, настройка не изменилась."))
}

fn dot_answers(ip: IpAddr) -> bool {
    std::net::TcpStream::connect_timeout(&(ip, 853).into(), std::time::Duration::from_secs(4)).is_ok()
}

fn udp_answers(server: std::net::SocketAddr) -> bool {
    const ASK: &[u8] = b"\x59\x4a\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x02ya\x02ru\x00\x00\x01\x00\x01";
    let local = if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let Ok(socket) = std::net::UdpSocket::bind(local) else { return false };
    if socket.connect(server).is_err() || socket.set_read_timeout(Some(std::time::Duration::from_millis(1300))).is_err() {
        return false;
    }
    let mut reply = [0; 512];
    (0..3).any(|_| {
        socket.send(ASK).is_ok()
            && socket.recv(&mut reply).is_ok_and(|n| n >= 12 && reply[..2] == ASK[..2] && reply[2] & 0x80 != 0)
    })
}

fn dns_error_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("dns").join("error.txt")
}

fn read_dns_error(data_dir: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(dns_error_path(data_dir)).ok()?;
    let text = text.trim();
    if text.is_empty() { None } else { Some(text.to_string()) }
}

#[cfg(target_os = "linux")]
fn write_dns_error(data_dir: &std::path::Path, error: &str) {
    let path = dns_error_path(data_dir);
    let _ = std::fs::create_dir_all(data_dir.join("dns"));
    let _ = atomic_write(&path, format!("{error}\n").as_bytes(), 0o600);
}

#[cfg(target_os = "linux")]
fn clear_dns_error(data_dir: &std::path::Path) {
    let _ = std::fs::remove_file(dns_error_path(data_dir));
}

#[cfg(target_os = "linux")]
fn record_dns_result(data_dir: &std::path::Path, result: Result<(), String>) -> Result<(), String> {
    match &result {
        Ok(()) => clear_dns_error(data_dir),
        Err(e) => write_dns_error(data_dir, e),
    }
    result
}

pub fn info(data_dir: &std::path::Path) -> serde_json::Value {
    #[cfg(target_os = "android")]
    let mut out = serde_json::json!({"backend": "android", "dot": false});
    #[cfg(target_os = "linux")]
    let mut out = {
        static DOT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let unbound = unbound_available();
        serde_json::json!({
            "backend": if unbound { "unbound" } else { "none" },
            "dot": unbound && *DOT.get_or_init(|| ca_bundle().is_some() && unbound_tls_supported()),
        })
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let mut out = serde_json::json!({"backend": "none", "dot": false});
    if let Some(error) = read_dns_error(data_dir) {
        out["error"] = error.into();
    }
    out
}

// ---------- Unbound: разбор и генерация конфига (чистые функции) ----------

fn section_keyword(line: &str) -> Option<String> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    let (k, rest) = t.split_once(':')?;
    let rest = rest.trim();
    if rest.is_empty() || rest.starts_with('#') {
        Some(k.trim().to_ascii_lowercase())
    } else {
        None
    }
}

fn is_section(line: &str) -> bool {
    matches!(
        section_keyword(line).as_deref(),
        Some(
            "server"
                | "remote-control"
                | "stub-zone"
                | "forward-zone"
                | "auth-zone"
                | "view"
                | "python"
                | "dynlib"
                | "dnscrypt"
                | "cachedb"
                | "dnstap"
                | "rpz"
        )
    )
}

fn forward_blocks(lines: &[&str]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if section_keyword(lines[i]).as_deref() == Some("forward-zone") {
            let start = i;
            i += 1;
            while i < lines.len() && !is_section(lines[i]) {
                i += 1;
            }
            out.push((start, i));
        } else {
            i += 1;
        }
    }
    out
}

fn block_zone_name(lines: &[&str], block: (usize, usize)) -> Option<String> {
    for line in &lines[block.0 + 1..block.1] {
        let t = line.trim();
        let (k, rest) = t.split_once(':')?;
        if k.trim() != "name" {
            continue;
        }
        let v = rest.trim().split_whitespace().next().unwrap_or("");
        let v = v.trim_matches('"').trim_matches('\'').trim_end_matches('.');
        return Some(v.to_ascii_lowercase());
    }
    None
}

fn root_forward_block(lines: &[&str]) -> Option<(usize, usize)> {
    forward_blocks(lines)
        .into_iter()
        .find(|b| block_zone_name(lines, *b).as_deref() == Some(""))
}

fn option_value(line: &str, key: &str) -> Option<String> {
    let t = line.trim();
    let (k, rest) = t.split_once(':')?;
    if k.trim() != key {
        return None;
    }
    rest.split_whitespace().next().map(String::from)
}

fn forward_addrs(block: &[&str]) -> Vec<String> {
    block
        .iter()
        .filter_map(|l| option_value(l, "forward-addr"))
        .collect()
}

fn addr_ip(token: &str) -> Option<String> {
    token
        .split(['@', '#'])
        .next()?
        .parse::<IpAddr>()
        .ok()
        .map(|ip| ip.to_string())
}

fn parse_saved_dhcp(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(ip) = line.trim().parse::<IpAddr>() else {
            continue;
        };
        let ip = ip.to_string();
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

fn search_domains(resolv: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in resolv.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let mut words = t.split_whitespace();
        let Some(kind) = words.next() else {
            continue;
        };
        if kind != "search" && kind != "domain" {
            continue;
        }
        for word in words {
            let d = word.trim_matches('"').trim_end_matches('.').to_ascii_lowercase();
            if d.is_empty()
                || d.len() > 253
                || d.starts_with('.')
                || !d.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
            {
                continue;
            }
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    out
}

fn existing_zone_names(lines: &[&str]) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    for (s, e) in forward_blocks(lines) {
        if let Some(n) = block_zone_name(lines, (s, e)) {
            if !n.is_empty() {
                names.insert(n);
            }
        }
    }
    for block in ["stub-zone", "auth-zone"] {
        let mut i = 0;
        while i < lines.len() {
            if section_keyword(lines[i]).as_deref() == Some(block) {
                let start = i;
                i += 1;
                while i < lines.len() && !is_section(lines[i]) {
                    i += 1;
                }
                if let Some(n) = block_zone_name(lines, (start, i)) {
                    if !n.is_empty() {
                        names.insert(n);
                    }
                }
            } else {
                i += 1;
            }
        }
    }
    for line in lines {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("local-zone:") {
            if let Some(tok) = rest.split_whitespace().next() {
                let n = tok.trim_matches('"').trim_end_matches('.').to_ascii_lowercase();
                if !n.is_empty() {
                    names.insert(n);
                }
            }
        }
    }
    names
}

fn has_old_marker(text: &str) -> bool {
    OLD_HEAD_MARKERS
        .iter()
        .any(|m| text.lines().any(|l| l.trim() == *m))
}

fn forwarder_lines(entries: &[Entry], indent: &str) -> Vec<String> {
    let mut out = Vec::new();
    if entries.first().is_some_and(Entry::is_tls) {
        out.push(format!("{indent}forward-tls-upstream: yes"));
    }
    for e in entries {
        match &e.tls_name {
            Some(name) => out.push(format!("{indent}forward-addr: {}@853#{name}", e.ip)),
            None => out.push(format!("{indent}forward-addr: {}", e.ip)),
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct DhcpState {
    #[serde(default)]
    servers: Vec<String>,
    #[serde(default)]
    domains: Vec<String>,
}

fn parse_domain_list(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let d = word.trim_matches('"').trim_end_matches('.').to_ascii_lowercase();
        if valid_host(&d) && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

fn parse_ip_list(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        if let Ok(ip) = word.parse::<IpAddr>() {
            let ip = ip.to_string();
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

fn parse_dhcp_env(get: &dyn Fn(&str) -> Option<String>) -> DhcpState {
    let reason = get("reason").unwrap_or_default();
    let v6 = matches!(reason.as_str(), "BOUND6" | "RENEW6" | "REBIND6" | "REBOOT6" | "INFORM6");
    let servers_var = if v6 { "new_dhcp6_name_servers" } else { "new_domain_name_servers" };
    let domains_var = if v6 { "new_dhcp6_domain_search" } else { "new_domain_search" };
    let servers = parse_ip_list(&get(servers_var).unwrap_or_default());
    let mut domains = parse_domain_list(&get(domains_var).unwrap_or_default());
    if !v6 {
        for d in parse_domain_list(&get("new_domain_name").unwrap_or_default()) {
            if !domains.contains(&d) {
                domains.push(d);
            }
        }
    }
    DhcpState { servers, domains }
}

#[cfg(any(target_os = "linux", test))]
fn dhcp_lease_ended(reason: &str) -> bool {
    matches!(
        reason,
        "EXPIRE" | "EXPIRE6" | "RELEASE" | "RELEASE6" | "NAK" | "NAK6" | "TIMEOUT" | "STOP" | "DEPARTED"
    )
}

/// Актуальное состояние аренды после события dhcpcd: без данных прошлой аренды.
#[cfg(any(target_os = "linux", test))]
fn current_dhcp_state(
    reason: &str,
    env: DhcpState,
    uservers: Vec<String>,
    resolv_domains: Vec<String>,
) -> DhcpState {
    // 21-unbound.conf уже удалил завершённую аренду и собрал $uservers
    // и resolv.conf из оставшихся. Игнорируем только данные события.
    let mut state = if dhcp_lease_ended(reason) { DhcpState::default() } else { env };
    if !uservers.is_empty() {
        state.servers = uservers;
    }
    if state.servers.is_empty() {
        state.domains.clear();
    } else if state.domains.is_empty() {
        state.domains = resolv_domains;
    }
    state
}

fn uservers_text(servers: &[String]) -> String {
    let mut out = String::new();
    for ip in servers {
        out.push_str(&format!("\tforward-addr: \"{ip}\"\n"));
    }
    out
}

/// Отделяет штатный head от строк DHCP, которые хук 21-unbound.conf дописал в конец файла.
fn strip_uservers(conf: &str, uservers: &str) -> String {
    if uservers.is_empty() {
        return conf.to_string();
    }
    if let Some(head) = conf.strip_suffix(uservers) {
        return head.to_string();
    }
    let ulines: Vec<&str> = uservers
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut lines: Vec<&str> = conf.lines().collect();
    let mut removed = 0;
    while removed < ulines.len() {
        let Some(last) = lines.last() else { break };
        if ulines.contains(&last.trim()) {
            lines.pop();
            removed += 1;
        } else {
            break;
        }
    }
    let mut out = lines.join("\n");
    if conf.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    out
}

fn parse_uservers(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(val) = option_value(line, "forward-addr") else { continue };
        let tok = val.trim_matches(|c| c == '"' || c == '\'').trim_end_matches(',');
        let Some(ip) = addr_ip(tok) else { continue };
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// Итоговый unbound.conf: штатный head, отфильтрованный по режиму, плюс DHCP DNS и split-DNS.
fn render_conf(
    stock_head: &str,
    mode: Mode,
    entries: &[Entry],
    dhcp: &DhcpState,
    ca: Option<&str>,
) -> Result<String, String> {
    if mode == Mode::Auto {
        let mut out = stock_head.to_string();
        if !dhcp.servers.is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&uservers_text(&dhcp.servers));
        }
        return Ok(out);
    }
    let lines: Vec<&str> = stock_head.lines().collect();
    let root = root_forward_block(&lines);
    let indent = {
        let mut ind = None;
        if let Some((s, e)) = root {
            for line in &lines[s + 1..e] {
                if line.starts_with(' ') || line.starts_with('\t') {
                    let ws: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
                    if !ws.is_empty() {
                        ind = Some(ws);
                        break;
                    }
                }
            }
        }
        ind.unwrap_or_else(|| "    ".to_string())
    };
    let first_tls = entries.first().is_some_and(Entry::is_tls);
    if mode == Mode::Custom {
        if entries.len() > MAX_SERVERS {
            return Err(format!("Можно указать не больше {MAX_SERVERS} DNS-серверов"));
        }
        if entries.is_empty() {
            return Err("Укажите хотя бы один DNS-сервер".into());
        }
        if entries.iter().any(|e| e.is_tls() != first_tls) {
            return Err("Нельзя смешивать обычные IP и tls:// в одном списке".into());
        }
    }
    if mode == Mode::Dhcp && dhcp.servers.is_empty() {
        return Err("DNS из DHCP не найден — не удалось определить серверы для режима DHCP".into());
    }
    let need_ca = mode == Mode::Custom && first_tls;
    let ca_path = if need_ca {
        let ca = ca.ok_or_else(|| "DoT недоступен: не найден CA-сертификат для проверки TLS".to_string())?;
        let has_ca = lines.iter().any(|l| {
            let t = l.trim();
            t.starts_with("tls-cert-bundle:")
                || t.starts_with("tls-system-cert:")
                || t.starts_with("ssl-cert-bundle:")
        });
        if has_ca { None } else { Some(ca) }
    } else {
        None
    };

    let has_server_section = lines.iter().any(|l| section_keyword(l).as_deref() == Some("server"));
    let mut out: Vec<String> = Vec::new();
    if let Some(ca) = ca_path {
        if !has_server_section {
            out.push("server:".to_string());
            out.push(format!("{indent}tls-cert-bundle: \"{ca}\""));
        }
    }
    let mut ca_inserted = ca_path.is_none() || !has_server_section;
    let mut i = 0;
    let mut inserted = false;
    while i < lines.len() {
        if root.is_some_and(|(s, _)| s == i) {
            let (s, e) = root.unwrap();
            out.push(lines[s].to_string());
            for line in &lines[s + 1..e] {
                let t = line.trim();
                if t.starts_with("forward-addr:") || t.starts_with("forward-tls-upstream:") {
                    continue;
                }
                out.push((*line).to_string());
            }
            match mode {
                Mode::Custom => out.extend(forwarder_lines(entries, &indent)),
                Mode::Dhcp => {
                    for ip in &dhcp.servers {
                        out.push(format!("{indent}forward-addr: {ip}"));
                    }
                }
                Mode::Auto => unreachable!(),
            }
            inserted = true;
            i = e;
            continue;
        }
        out.push(lines[i].to_string());
        if !ca_inserted && section_keyword(lines[i]).as_deref() == Some("server") {
            if let Some(ca) = ca_path {
                out.push(format!("{indent}tls-cert-bundle: \"{ca}\""));
                ca_inserted = true;
            }
        }
        i += 1;
    }
    if !inserted {
        out.push("forward-zone:".to_string());
        out.push(format!("{indent}name: \".\""));
        match mode {
            Mode::Custom => out.extend(forwarder_lines(entries, &indent)),
            Mode::Dhcp => {
                for ip in &dhcp.servers {
                    out.push(format!("{indent}forward-addr: {ip}"));
                }
            }
            Mode::Auto => {}
        }
    }
    if mode == Mode::Custom && !dhcp.servers.is_empty() {
        let refs: Vec<&str> = out.iter().map(String::as_str).collect();
        let mut existing = existing_zone_names(&refs);
        for domain in &dhcp.domains {
            if !existing.insert(domain.clone()) {
                continue;
            }
            out.push("forward-zone:".to_string());
            out.push(format!("{indent}name: \"{domain}\""));
            for ip in &dhcp.servers {
                out.push(format!("{indent}forward-addr: {ip}"));
            }
        }
    }
    Ok(format!("{}\n", out.join("\n").trim_end_matches('\n')))
}

/// Fail-closed конфиг на время потери DHCP-аренды: убирает корневой forward-zone
/// (облачные и прошлые DHCP-серверы) и отвечает REFUSED на внешние имена.
#[cfg(any(target_os = "linux", test))]
fn render_blocked_conf(stock_head: &str) -> String {
    let mut lines: Vec<&str> = stock_head.lines().collect();
    if let Some((s, e)) = root_forward_block(&lines) {
        lines.drain(s..e);
    }
    let has_root_local = lines.iter().any(|l| {
        option_value(l, "local-zone").is_some_and(|v| {
            v.trim_matches(|c| c == '"' || c == '\'').trim_end_matches('.').is_empty()
        })
    });
    let mut out: Vec<String> = Vec::new();
    let mut inserted = has_root_local;
    for line in lines {
        out.push(line.to_string());
        if !inserted && section_keyword(line).as_deref() == Some("server") {
            out.push("    local-zone: \".\" refuse".to_string());
            inserted = true;
        }
    }
    if !inserted {
        out.insert(0, "    local-zone: \".\" refuse".to_string());
        out.insert(0, "server:".to_string());
    }
    format!("{}\n", out.join("\n").trim_end_matches('\n'))
}

// ---------- Linux: управление /data/unbound.conf.head и штатным Unbound ----------

#[cfg(target_os = "linux")]
fn find_tool(name: &str) -> Option<std::path::PathBuf> {
    const DIRS: &[&str] = &["/usr/sbin", "/sbin", "/usr/bin", "/bin", "/usr/local/sbin", "/usr/local/bin"];
    for d in DIRS {
        let p = std::path::Path::new(d).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for d in path.split(':') {
            if d.is_empty() {
                continue;
            }
            let p = std::path::Path::new(d).join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Имена колонки ищет её собственный Unbound. Если в resolv.conf стоит роутер, менять Unbound бесполезно.
#[cfg(any(target_os = "linux", test))]
fn resolves_locally(resolv: &str) -> bool {
    resolv.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some("nameserver") && words.next().is_some_and(|ip| ip.starts_with("127.") || ip == "::1")
    })
}

/// Есть ли что возвращать в режиме «Автоматически». Нет: DNS на этой колонке не трогали, и системные файлы остаются как были.
#[cfg(any(target_os = "linux", test))]
fn was_managed(hook: Option<&str>, head: &str, backup: bool, old_hooks: bool) -> bool {
    backup || old_hooks || hook.is_some_and(|text| text.contains(HOOK_MARKER)) || has_old_marker(head)
}

#[cfg(target_os = "linux")]
fn unbound_available() -> bool {
    std::path::Path::new(UNBOUND_CONF).is_file()
        && std::fs::read_to_string("/etc/resolv.conf").is_ok_and(|text| resolves_locally(&text))
}

#[cfg(target_os = "linux")]
fn ca_bundle() -> Option<std::path::PathBuf> {
    CA_BUNDLES
        .iter()
        .map(std::path::PathBuf::from)
        .find(|p| p.is_file())
}

#[cfg(target_os = "linux")]
fn unbound_tls_supported() -> bool {
    let Some(bin) = find_tool("unbound") else {
        return false;
    };
    let Ok(out) = std::process::Command::new(bin).arg("-V").output() else {
        return false;
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .to_ascii_lowercase();
    text.contains("--with-ssl")
        || text.contains("--with-openssl")
        || text.contains("--with-libtls")
        || text.contains("--with-mbedtls")
}

#[cfg(target_os = "linux")]
fn root_mount_ro() -> bool {
    let Ok(mounts) = std::fs::read_to_string("/proc/mounts") else {
        return false;
    };
    mounts.lines().any(|line| {
        let mut cols = line.split_whitespace();
        let Some(_dev) = cols.next() else { return false };
        let Some(mp) = cols.next() else { return false };
        let Some(_fstype) = cols.next() else { return false };
        mp == "/" && cols.next().is_some_and(|opts| opts.split(',').any(|o| o == "ro"))
    })
}

#[cfg(target_os = "linux")]
fn command_ok(program: &str, args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Err(format!("{program}: {}", msg.trim()))
    }
}

#[cfg(target_os = "linux")]
fn atomic_write(path: &std::path::Path, data: &[u8], mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target.parent().ok_or_else(|| format!("нет каталога для {}", target.display()))?;
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(".{name}.jarvis-{}", std::process::id()));
    let res = (|| -> Result<(), String> {
        std::fs::write(&tmp, data).map_err(|e| format!("не удалось записать {}: {e}", tmp.display()))?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("не удалось выставить права: {e}"))?;
        std::fs::rename(&tmp, &target).map_err(|e| format!("не удалось заменить {}: {e}", target.display()))
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

#[cfg(target_os = "linux")]
fn write_system_file(path: &std::path::Path, data: &[u8], mode: u32) -> Result<(), String> {
    if atomic_write(path, data, mode).is_ok() {
        return Ok(());
    }
    let was_ro = root_mount_ro();
    let mut remounted = false;
    if was_ro {
        command_ok("mount", &["-o", "remount,rw", "/"])?;
        remounted = true;
    }
    let res = atomic_write(path, data, mode);
    let _ = std::process::Command::new("sync").status();
    if remounted {
        if let Err(e) = command_ok("mount", &["-o", "remount,ro", "/"]) {
            return Err(match res {
                Err(w) => format!("{w}; {e}"),
                Ok(()) => e,
            });
        }
    }
    res
}

#[cfg(target_os = "linux")]
fn remove_system_file(path: &std::path::Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    if std::fs::remove_file(path).is_ok() {
        return Ok(());
    }
    let was_ro = root_mount_ro();
    let mut remounted = false;
    if was_ro {
        command_ok("mount", &["-o", "remount,rw", "/"])?;
        remounted = true;
    }
    let res = std::fs::remove_file(path).map_err(|e| format!("не удалось удалить {}: {e}", path.display()));
    let _ = std::process::Command::new("sync").status();
    if remounted {
        if let Err(e) = command_ok("mount", &["-o", "remount,ro", "/"]) {
            return Err(match res {
                Err(w) => format!("{w}; {e}"),
                Ok(()) => e,
            });
        }
    }
    res
}

#[cfg(target_os = "linux")]
fn lock_dns_dir(data_dir: &std::path::Path) -> Result<std::fs::File, String> {
    use std::os::unix::io::AsRawFd;
    let dir = data_dir.join("dns");
    std::fs::create_dir_all(&dir).map_err(|e| format!("не удалось создать {}: {e}", dir.display()))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(dir.join("lock"))
        .map_err(|e| format!("не удалось открыть lock DNS: {e}"))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(format!("не удалось заблокировать DNS: {}", std::io::Error::last_os_error()));
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
fn ioctl_get_flags(path: &std::path::Path) -> Result<libc::c_long, String> {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    let mut flags: libc::c_long = 0;
    let size = std::mem::size_of::<libc::c_long>() as u32;
    let get = (2u32 << 30) | (size << 16) | ((b'f' as u32) << 8) | 1;
    if unsafe { libc::ioctl(file.as_raw_fd(), get as _, &mut flags) } < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(flags)
}

#[cfg(target_os = "linux")]
fn ioctl_set_flags(path: &std::path::Path, flags: libc::c_long) -> Result<(), String> {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    let size = std::mem::size_of::<libc::c_long>() as u32;
    let set = (1u32 << 30) | (size << 16) | ((b'f' as u32) << 8) | 2;
    let mut value = flags;
    if unsafe { libc::ioctl(file.as_raw_fd(), set as _, &mut value) } < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn is_immutable(path: &std::path::Path) -> bool {
    ioctl_get_flags(path).is_ok_and(|flags| flags & 0x10 != 0)
}

#[cfg(target_os = "linux")]
fn set_immutable(path: &std::path::Path, on: bool) -> Result<(), String> {
    let res = ioctl_get_flags(path).and_then(|flags| {
        let want = if on { flags | 0x10 } else { flags & !0x10 };
        if want == flags {
            Ok(())
        } else {
            ioctl_set_flags(path, want)
        }
    });
    if res.is_ok() {
        return Ok(());
    }
    let flag = if on { "+i" } else { "-i" };
    command_ok("chattr", &[flag, &path.to_string_lossy()])
        .map_err(|e| format!("не удалось изменить immutable на {}: {e}", path.display()))
}

#[cfg(target_os = "linux")]
fn validate_unbound(text: &str, data_dir: &std::path::Path) -> Result<(), String> {
    let Some(check) = find_tool("unbound-checkconf") else {
        log::warn!("DNS: unbound-checkconf не найден, проверка конфига пропущена");
        return Ok(());
    };
    let dir = data_dir.join("dns");
    let _ = std::fs::create_dir_all(&dir);
    let candidate = dir.join(format!("unbound.check.{}.conf", std::process::id()));
    std::fs::write(&candidate, text).map_err(|e| format!("не удалось записать проверочный конфиг: {e}"))?;
    let out = std::process::Command::new(&check).arg(&candidate).output();
    let _ = std::fs::remove_file(&candidate);
    let out = out.map_err(|e| format!("unbound-checkconf: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Err(format!("unbound-checkconf: {}", msg.trim()))
    }
}

#[cfg(target_os = "linux")]
fn reload_unbound() -> Result<(), String> {
    let mut last = String::from("команда перезапуска не найдена");
    if std::path::Path::new(UNBOUND_INIT).is_file() {
        match command_ok("sh", &[UNBOUND_INIT, "restart"]) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    if let Some(control) = find_tool("unbound-control") {
        match command_ok(control.to_string_lossy().as_ref(), &["reload"]) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    match command_ok("killall", &["-HUP", "unbound"]) {
        Ok(()) => Ok(()),
        Err(e) => Err(format!("не удалось перезапустить unbound: {last}; {e}")),
    }
}

#[cfg(target_os = "linux")]
fn dhcp_state_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("dns").join("dhcp.json")
}

#[cfg(target_os = "linux")]
fn read_dhcp_state(data_dir: &std::path::Path) -> DhcpState {
    let dir = data_dir.join("dns");
    if let Ok(text) = std::fs::read_to_string(dir.join("dhcp.json")) {
        if let Ok(state) = serde_json::from_str::<DhcpState>(&text) {
            return state;
        }
    }
    if let Ok(text) = std::fs::read_to_string(dir.join("unbound.dhcp")) {
        let servers = parse_saved_dhcp(&text);
        if !servers.is_empty() {
            return DhcpState { servers, domains: Vec::new() };
        }
    }
    DhcpState::default()
}

#[cfg(target_os = "linux")]
fn save_dhcp_state(data_dir: &std::path::Path, state: &DhcpState) -> Result<(), String> {
    let dir = data_dir.join("dns");
    let _ = std::fs::create_dir_all(&dir);
    let data = serde_json::to_vec_pretty(state).map_err(|e| format!("не удалось сохранить DNS из DHCP: {e}"))?;
    atomic_write(&dhcp_state_path(data_dir), &data, 0o600)
}

#[cfg(target_os = "linux")]
fn read_current_head() -> (String, bool) {
    if let Ok(text) = std::fs::read_to_string(UNBOUND_HEAD) {
        (text, true)
    } else {
        (std::fs::read_to_string(UNBOUND_HEAD_DEFAULT).unwrap_or_default(), false)
    }
}

#[cfg(any(target_os = "linux", test))]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(any(target_os = "linux", test))]
fn gated_hook_anchor() -> String {
    let rest = HOOK_ANCHOR.strip_prefix("if ").unwrap_or(HOOK_ANCHOR);
    format!("if [ -z \"${{_jarvis_dns_failed:-}}\" ] && {rest}")
}

#[cfg(any(target_os = "linux", test))]
fn patch_hook_text(stock: &str, exe: &str, data_dir: &str) -> Result<String, String> {
    if stock.contains(HOOK_MARKER) {
        return Ok(stock.to_string());
    }
    let Some(pos) = stock.lines().position(|l| l.contains(HOOK_ANCHOR)) else {
        return Err("в штатном хуке 21-unbound.conf не найден вызов change_file для unbound.conf".into());
    };
    let lines: Vec<&str> = stock.lines().collect();
    let ind: String = lines[pos].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
    let qexe = shell_quote(exe);
    let qdata = shell_quote(data_dir);
    let gated = gated_hook_anchor();
    let snippet = format!(
        "{ind}{HOOK_MARKER}\n\
         {ind}_jarvis_dns_failed=\n\
         {ind}if [ -x {qexe} ] && {qexe} core-info 2>/dev/null | grep -q '\"dns_filter\":true'; then\n\
         {ind}{ind}{qexe} dns-filter {qdata} \"$ucf\" \"$uservers\" >/dev/null 2>&1 || _jarvis_dns_failed=1\n\
         {ind}fi\n"
    );
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i == pos {
            out.push_str(&snippet);
            out.push_str(&line.replacen(HOOK_ANCHOR, &gated, 1));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if !stock.ends_with('\n') {
        out.pop();
    }
    Ok(out)
}

#[cfg(any(target_os = "linux", test))]
fn unpatch_hook_text(text: &str) -> Option<String> {
    if !text.contains(HOOK_MARKER) {
        return Some(text.to_string());
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() != HOOK_MARKER {
            out.push(lines[i]);
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let mut depth = 0i32;
        let mut closed = false;
        while j < lines.len() {
            let t = lines[j].trim();
            if t == "if" || t.starts_with("if ") || t.ends_with("; then") {
                depth += 1;
            }
            if t == "fi" || t.starts_with("fi ") || t.starts_with("fi;") {
                depth -= 1;
                if depth <= 0 {
                    j += 1;
                    closed = true;
                    break;
                }
            }
            j += 1;
        }
        if !closed || depth != 0 {
            return None;
        }
        i = j;
    }
    let gated = gated_hook_anchor();
    let mut res = out.join("\n").replace(&gated, HOOK_ANCHOR);
    if text.ends_with('\n') && !res.is_empty() {
        res.push('\n');
    }
    Some(res)
}

#[cfg(target_os = "linux")]
fn hook_path() -> Option<std::path::PathBuf> {
    HOOK_DIRS
        .iter()
        .map(|d| std::path::Path::new(d).join("21-unbound.conf"))
        .find(|p| p.is_file())
}

#[cfg(target_os = "linux")]
fn hook_backup_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("dns").join("21-unbound.conf.stock")
}

#[cfg(target_os = "linux")]
fn old_hook_paths() -> impl Iterator<Item = std::path::PathBuf> {
    HOOK_DIRS.iter().flat_map(|dir| ["20-jarvis-dns", "22-jarvis-dns"].map(|name| std::path::Path::new(dir).join(name)))
}

#[cfg(target_os = "linux")]
fn remove_old_hooks() {
    for path in old_hook_paths().filter(|path| path.exists()) {
        if let Err(e) = remove_system_file(&path) {
            log::warn!("DNS: не удалось удалить старый хук {}: {e}", path.display());
        }
    }
}

#[cfg(target_os = "linux")]
fn restore_stock_hook(data_dir: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let backup = hook_backup_path(data_dir);
    if let Some(path) = hook_path() {
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        if current.contains(HOOK_MARKER) {
            let stock = std::fs::read_to_string(&backup)
                .ok()
                .or_else(|| unpatch_hook_text(&current))
                .ok_or_else(|| {
                    format!("не найден исходный хук {} и не удалось восстановить его из патча", backup.display())
                })?;
            let mode = std::fs::metadata(&path)
                .map(|m| m.permissions().mode() & 0o777)
                .unwrap_or(0o644);
            write_system_file(&path, stock.as_bytes(), mode)?;
        }
    }
    if backup.exists() {
        let _ = std::fs::remove_file(&backup);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_patched_hook(data_dir: &std::path::Path, exe: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let path = hook_path()
        .ok_or_else(|| "не найден штатный хук dhcpcd 21-unbound.conf".to_string())?;
    let current = std::fs::read_to_string(&path)
        .map_err(|e| format!("не удалось прочитать {}: {e}", path.display()))?;
    let backup = hook_backup_path(data_dir);
    let stock = if current.contains(HOOK_MARKER) {
        match std::fs::read_to_string(&backup) {
            Ok(s) => s,
            Err(_) => {
                let s = unpatch_hook_text(&current).ok_or_else(|| {
                    format!("не найден исходный хук {} для повторного патча", backup.display())
                })?;
                let _ = std::fs::create_dir_all(data_dir.join("dns"));
                let _ = atomic_write(&backup, s.as_bytes(), 0o600);
                s
            }
        }
    } else {
        let _ = std::fs::create_dir_all(data_dir.join("dns"));
        atomic_write(&backup, current.as_bytes(), 0o600)
            .map_err(|e| format!("не удалось сохранить исходный хук 21-unbound.conf: {e}"))?;
        current.clone()
    };
    let patched = patch_hook_text(&stock, &exe.to_string_lossy(), &data_dir.to_string_lossy())?;
    let mode = std::fs::metadata(&path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0o644);
    if patched != current {
        write_system_file(&path, patched.as_bytes(), mode)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn migrate_old_managed(data_dir: &std::path::Path) -> Result<(), String> {
    let head_path = std::path::Path::new(UNBOUND_HEAD);
    let stock_path = data_dir.join("dns").join("unbound.conf.head.stock");
    let (head, from_data) = read_current_head();
    if from_data && has_old_marker(&head) {
        let stock = std::fs::read_to_string(&stock_path)
            .or_else(|_| std::fs::read_to_string(UNBOUND_HEAD_DEFAULT))
            .map_err(|e| {
                format!(
                    "старый Jarvis подменил unbound.conf.head, но не найден его исходник {}: {e}",
                    stock_path.display()
                )
            })?;
        if is_immutable(head_path) {
            set_immutable(head_path, false)?;
        }
        write_system_file(head_path, stock.as_bytes(), 0o644)?;
    }
    let _ = std::fs::remove_file(&stock_path);
    let legacy = data_dir.join("dns").join("unbound.dhcp");
    if legacy.exists() {
        if !dhcp_state_path(data_dir).exists() {
            if let Ok(text) = std::fs::read_to_string(&legacy) {
                let servers = parse_saved_dhcp(&text);
                if !servers.is_empty() {
                    let _ = save_dhcp_state(data_dir, &DhcpState { servers, domains: Vec::new() });
                }
            }
        }
        let _ = std::fs::remove_file(&legacy);
    }
    remove_old_hooks();
    Ok(())
}

#[cfg(target_os = "linux")]
fn replace_file(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path.parent().ok_or_else(|| format!("нет каталога для {}", path.display()))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(".{name}.jarvis-{}", std::process::id()));
    let res = (|| -> Result<(), String> {
        std::fs::write(&tmp, data).map_err(|e| format!("не удалось записать {}: {e}", tmp.display()))?;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644));
        std::fs::rename(&tmp, path).map_err(|e| format!("не удалось заменить {}: {e}", path.display()))
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

#[cfg(any(target_os = "linux", test))]
fn appended_uservers(current_conf: &str, head: &str) -> Option<Vec<String>> {
    let rest = current_conf.strip_prefix(head)?;
    for line in rest.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if option_value(t, "forward-addr").is_none() {
            return None;
        }
    }
    Some(parse_uservers(rest))
}

#[cfg(any(target_os = "linux", test))]
fn resolve_dhcp_state(current_conf: &str, head: &str, saved: DhcpState, resolv: &str) -> DhcpState {
    let resolv_domains = parse_domain_list(&search_domains(resolv).join(" "));
    if let Some(servers) = appended_uservers(current_conf, head) {
        let domains = if servers.is_empty() { Vec::new() } else { resolv_domains };
        return DhcpState { servers, domains };
    }
    let mut dhcp = saved;
    if dhcp.servers.is_empty() {
        dhcp.domains.clear();
    } else if !resolv_domains.is_empty() {
        dhcp.domains = resolv_domains;
    }
    dhcp
}

#[cfg(target_os = "linux")]
fn filter_conf_file(data_dir: &std::path::Path, conf_path: &std::path::Path, uservers: &str) -> Result<Option<String>, String> {
    let _lock = lock_dns_dir(data_dir)?;
    let s = load_settings(data_dir)?;
    let mode = Mode::effective(&s.dns_mode, &s.dns_servers);
    let entries = servers(&s.dns_servers);
    let old = read_dhcp_state(data_dir);
    let env_state = parse_dhcp_env(&|k| std::env::var(k).ok());
    let uv = parse_uservers(uservers);
    let reason = std::env::var("reason").unwrap_or_default();
    let resolv = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let resolv_domains = parse_domain_list(&search_domains(&resolv).join(" "));
    let state = current_dhcp_state(&reason, env_state, uv, resolv_domains);
    if state != old {
        save_dhcp_state(data_dir, &state)?;
    }
    if mode == Mode::Auto {
        return Ok(None);
    }
    let conf = std::fs::read_to_string(conf_path)
        .map_err(|e| format!("не удалось прочитать {}: {e}", conf_path.display()))?;
    let head = strip_uservers(&conf, uservers);
    if mode == Mode::Custom && entries.iter().any(Entry::is_tls) && !unbound_tls_supported() {
        return Err("Сборка штатного Unbound не поддерживает DoT (TLS)".into());
    }
    let ca_path = ca_bundle();
    let ca = ca_path.as_deref().and_then(|p| p.to_str());
    let mut warning = None;
    let target = if mode == Mode::Dhcp && state.servers.is_empty() {
        warning = Some(
            "DNS из DHCP не найден — внешнее DNS-разрешение временно заблокировано до получения новой аренды"
                .to_string(),
        );
        render_blocked_conf(&head)
    } else {
        render_conf(&head, mode, &entries, &state, ca)?
    };
    validate_unbound(&target, data_dir)?;
    if target != conf {
        replace_file(conf_path, target.as_bytes())?;
    }
    Ok(warning)
}

#[cfg(target_os = "linux")]
fn sync_unbound(data_dir: &std::path::Path, mode: Mode, entries: &[Entry]) -> Result<(), String> {
    if mode == Mode::Auto {
        let hook = hook_path().and_then(|path| std::fs::read_to_string(path).ok());
        let old_hooks = old_hook_paths().any(|path| path.exists());
        if !was_managed(hook.as_deref(), &read_current_head().0, hook_backup_path(data_dir).exists(), old_hooks) {
            return Ok(());
        }
    }
    let _lock = lock_dns_dir(data_dir)?;
    migrate_old_managed(data_dir)?;
    let conf_path = std::path::Path::new(UNBOUND_CONF);
    if !conf_path.is_file() {
        if mode == Mode::Auto {
            return Ok(());
        }
        return Err("Штатный Unbound не найден — настройка DNS на этой модели недоступна".into());
    }
    if mode == Mode::Custom && entries.iter().any(Entry::is_tls) && !unbound_tls_supported() {
        return Err("Сборка штатного Unbound не поддерживает DoT (TLS)".into());
    }
    let ca_path = ca_bundle();
    let ca = ca_path.as_deref().and_then(|p| p.to_str());
    let (head, _from_data) = read_current_head();
    let current_conf = std::fs::read_to_string(conf_path).unwrap_or_default();
    let resolv = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let dhcp = resolve_dhcp_state(&current_conf, &head, read_dhcp_state(data_dir), &resolv);
    let target = render_conf(&head, mode, entries, &dhcp, ca)?;
    validate_unbound(&target, data_dir)?;
    let exe = std::env::current_exe().map_err(|e| format!("не удалось определить путь jarvis: {e}"))?;
    if mode == Mode::Auto {
        restore_stock_hook(data_dir)?;
    } else {
        install_patched_hook(data_dir, &exe)?;
    }
    if target != current_conf {
        let write_res = write_system_file(conf_path, target.as_bytes(), 0o644);
        let installed = write_res.is_ok()
            || std::fs::read_to_string(conf_path).is_ok_and(|conf| conf == target);
        if !installed {
            return write_res;
        }
        if let Err(e) = reload_unbound() {
            let _ = write_system_file(conf_path, current_conf.as_bytes(), 0o644);
            let _ = reload_unbound();
            return Err(e);
        }
        write_res?;
    }
    if dhcp != read_dhcp_state(data_dir) {
        let _ = save_dhcp_state(data_dir, &dhcp);
    }
    Ok(())
}

// ---------- Android: netd текущей Wi-Fi сети ----------

#[cfg(any(target_os = "android", test))]
#[derive(Debug, Clone, PartialEq)]
struct AndroidNet {
    netid: String,
    domains: String,
    dns: Vec<String>,
}

#[cfg(any(target_os = "android", test))]
fn valid_domain(token: &str) -> bool {
    !token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

#[cfg(any(target_os = "android", test))]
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

#[cfg(any(target_os = "android", test))]
fn android_args(net: &AndroidNet, list: &[String]) -> Vec<String> {
    let mut args = vec!["resolver".to_string(), "setnetdns".to_string(), net.netid.clone(), net.domains.clone()];
    args.extend(list.iter().cloned());
    args
}

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;

    #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
    struct AutoDns {
        netid: String,
        #[serde(default)]
        dns: Vec<String>,
    }

    static APPLIED: Mutex<Option<(String, String, String)>> = Mutex::new(None);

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

    fn files(data_dir: &Path) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let dir = data_dir.join("dns");
        let _ = fs::create_dir_all(&dir);
        (dir.join("android.active"), dir.join("android.auto"), dir.join("lock"))
    }

    fn restore_auto(data_dir: &Path, net: Option<AndroidNet>) -> Result<(), String> {
        let (active, auto_path, _) = files(data_dir);
        if !active.is_file() {
            return Ok(());
        }
        let Some(net) = net else {
            return Ok(());
        };
        let saved: Option<AutoDns> = fs::read_to_string(&auto_path).ok().and_then(|s| serde_json::from_str(&s).ok());
        let list = match saved.filter(|a| a.netid == net.netid && !a.dns.is_empty()) {
            Some(a) => a.dns,
            None => net.dns.clone(),
        };
        if !list.is_empty() {
            run_ndc(&android_args(&net, &list))?;
        }
        let _ = fs::remove_file(&active);
        let _ = fs::remove_file(&auto_path);
        if let Ok(mut g) = APPLIED.lock() {
            *g = None;
        }
        Ok(())
    }

    pub fn apply(data_dir: &Path, mode: Mode, entries: &[Entry]) -> Result<(), String> {
        let (active, auto_path, lock_path) = files(data_dir);
        let _lock = fs::OpenOptions::new().create(true).read(true).write(true).open(lock_path).ok();
        let want_servers = if mode == Mode::Custom { entries } else { &[] };
        if want_servers.iter().any(Entry::is_tls) {
            return Err("DoT не поддерживается системным DNS Android 6".into());
        }
        if want_servers.is_empty() {
            if !active.is_file() {
                return Ok(());
            }
            let net = match android_network() {
                Ok(n) => n,
                Err(e) => {
                    log::warn!("DNS: {e}");
                    return Ok(());
                }
            };
            return restore_auto(data_dir, net);
        }
        let net = match android_network()? {
            Some(n) => n,
            None => return Ok(()),
        };
        let list: Vec<String> = want_servers.iter().map(|e| e.ip.to_string()).collect();
        let joined = list.join(", ");
        let key = (net.netid.clone(), net.domains.clone(), joined.clone());
        if active.is_file() && APPLIED.lock().ok().and_then(|g| g.clone()).is_some_and(|saved| saved == key) {
            return Ok(());
        }
        let saved: Option<AutoDns> = fs::read_to_string(&auto_path).ok().and_then(|s| serde_json::from_str(&s).ok());
        if saved.is_none_or(|a| a.netid != net.netid) && !net.dns.is_empty() {
            let auto = AutoDns { netid: net.netid.clone(), dns: net.dns.clone() };
            if let Ok(data) = serde_json::to_string(&auto) {
                let _ = fs::write(&auto_path, data);
            }
        }
        run_ndc(&android_args(&net, &list))?;
        fs::write(&active, &joined).map_err(|e| format!("не удалось сохранить отметку DNS: {e}"))?;
        if let Ok(mut g) = APPLIED.lock() {
            *g = Some(key);
        }
        Ok(())
    }

    pub fn watch(store: crate::settings::Store, data_dir: std::path::PathBuf) {
        let _ = std::thread::Builder::new().name("dns".into()).spawn(move || {
            let mut last_err = String::new();
            loop {
                let (mode_text, servers_text) = store.with(|s| (s.dns_mode.clone(), s.dns_servers.clone()));
                let mode = Mode::effective(&mode_text, &servers_text);
                let entries = servers(&servers_text);
                if let Err(e) = apply(&data_dir, mode, &entries) {
                    if e != last_err {
                        log::warn!("DNS: {e}");
                        last_err = e;
                    }
                } else {
                    last_err.clear();
                }
                std::thread::sleep(std::time::Duration::from_secs(10));
            }
        });
    }
}

// ---------- Общий вход ----------

fn string_or_null<'de, D>(de: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(<Option<String> as serde::Deserialize>::deserialize(de)?.unwrap_or_default())
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct DnsSettings {
    #[serde(deserialize_with = "string_or_null")]
    dns_mode: String,
    #[serde(deserialize_with = "string_or_null")]
    dns_servers: String,
}

fn load_settings(data_dir: &std::path::Path) -> Result<DnsSettings, String> {
    let path = data_dir.join("settings.json");
    let data = std::fs::read(&path).map_err(|e| format!("не удалось прочитать {}: {e}", path.display()))?;
    serde_json::from_slice(&data).map_err(|e| format!("некорректный settings.json: {e}"))
}

/// Вызывается из пропатченного dhcpcd-хука: правит итоговый unbound.conf по настройкам Jarvis.
pub fn cli_filter(
    data_dir: &std::path::Path,
    conf_path: &std::path::Path,
    uservers: &str,
) -> Result<Option<String>, String> {
    #[cfg(target_os = "linux")]
    {
        let result = filter_conf_file(data_dir, conf_path, uservers);
        match &result {
            Ok(Some(error)) => write_dns_error(data_dir, error),
            Ok(None) => clear_dns_error(data_dir),
            Err(error) => write_dns_error(data_dir, error),
        }
        return result;
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (data_dir, conf_path, uservers);
        Ok(None)
    }
}

#[cfg(target_os = "linux")]
pub fn apply(data_dir: &std::path::Path, mode: Mode, entries: &[Entry]) -> Result<(), String> {
    record_dns_result(data_dir, sync_unbound(data_dir, mode, entries))
}

#[cfg(target_os = "android")]
pub fn apply(data_dir: &std::path::Path, mode: Mode, entries: &[Entry]) -> Result<(), String> {
    android::apply(data_dir, mode, entries)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn apply(_data_dir: &std::path::Path, mode: Mode, entries: &[Entry]) -> Result<(), String> {
    if mode == Mode::Auto || mode == Mode::Dhcp || entries.is_empty() {
        Ok(())
    } else {
        Err("Настройка DNS пока поддерживается только на Linux-колонках и Android".into())
    }
}

pub fn restore_hook(data_dir: &std::path::Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return restore_stock_hook(data_dir);
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = data_dir;
        Ok(())
    }
}

pub fn init(store: crate::settings::Store, data_dir: std::path::PathBuf) {
    #[cfg(target_os = "linux")]
    {
        let (mode_text, servers_text) = store.with(|s| (s.dns_mode.clone(), s.dns_servers.clone()));
        let mode = Mode::effective(&mode_text, &servers_text);
        let entries = servers(&servers_text);
        // Перезапуск Unbound занимает секунды, запуск ядра его не ждёт.
        let _ = std::thread::Builder::new().name("dns".into()).stack_size(256 * 1024).spawn(move || {
            if let Err(e) = apply(&data_dir, mode, &entries) {
                log::warn!("DNS: {e}");
            }
        });
    }
    #[cfg(target_os = "android")]
    {
        android::watch(store, data_dir);
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (store, data_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = r#"server:
    local-zone: "clck.yandex.net." refuse
forward-zone:
    name: "."
    forward-addr: 77.88.8.1
    forward-addr: 77.88.8.8
"#;

    fn entries(text: &str) -> Vec<Entry> {
        servers(&normalize_text(text).unwrap())
    }

    #[test]
    fn untouched_speaker_keeps_its_system_files() {
        let stock = "if change_file /etc/unbound/unbound.conf \"$ucf\"; then\n";
        assert!(!was_managed(Some(stock), "server:\n", false, false));
        assert!(!was_managed(None, "", false, false));
        let patched = patch_hook_text(stock, "/opt/jarvis", "/data/opt/jarvis").unwrap();
        assert!(was_managed(Some(&patched), "", false, false));
        assert!(was_managed(Some(stock), "", true, false));
        assert!(was_managed(Some(stock), "", false, true));
        assert!(was_managed(Some(stock), "# jarvis-dns: managed-head\n", false, false));
    }

    #[test]
    fn unbound_matters_only_when_the_speaker_asks_it() {
        assert!(resolves_locally("domain lan\nnameserver 127.0.0.1\n"));
        assert!(!resolves_locally("# nameserver 127.0.0.1\nnameserver 192.168.1.1\n"));
        assert!(!resolves_locally(""));
    }

    #[test]
    fn silent_server_is_refused_and_a_live_one_is_accepted() {
        let server = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let live = std::thread::spawn(move || {
            let mut buf = [0; 512];
            let (n, from) = server.recv_from(&mut buf).unwrap();
            buf[2] |= 0x80;
            server.send_to(&buf[..n], from).unwrap();
            server // дальше сервер молчит
        });
        assert!(udp_answers(address));
        let _silent = live.join().unwrap();
        assert!(!udp_answers(address));
        assert!(answers(&[]).is_err());
    }

    #[test]
    fn normalizes_plain_and_tls() {
        assert_eq!(normalize_text(" 1.1.1.1, 8.8.8.8  1.1.1.1 ").unwrap(), "1.1.1.1, 8.8.8.8");
        assert_eq!(normalize_text("").unwrap(), "");
        assert_eq!(normalize_text("2606:4700:4700:0::1111").unwrap(), "2606:4700:4700::1111");
        assert_eq!(
            normalize_text("tls://1.1.1.1#Cloudflare-DNS.com.").unwrap(),
            "tls://1.1.1.1#cloudflare-dns.com"
        );
        assert_eq!(
            normalize_text("tls://1.1.1.1#cloudflare-dns.com, tls://8.8.8.8#dns.google").unwrap(),
            "tls://1.1.1.1#cloudflare-dns.com, tls://8.8.8.8#dns.google"
        );
    }

    #[test]
    fn rejects_bad_lists() {
        for bad in ["1.1.1", "dns.google", "1.1.1.1:53", "1.1.1.1; reboot", "tls://1.1.1.1", "tls://1.1.1.1#"] {
            assert!(normalize_text(bad).is_err(), "{bad}");
        }
        assert!(normalize_text("1.1.1.1 8.8.8.8 9.9.9.9 4.2.2.1").is_err());
        assert!(normalize_text("1.1.1.1 tls://8.8.8.8#dns.google").is_err());
    }

        #[test]
    fn renders_custom_conf_with_split_dns() {
        let list = entries("1.1.1.1, 8.8.8.8");
        let dhcp = DhcpState { servers: vec!["192.168.1.1".into()], domains: vec!["lan".into()] };
        let conf = render_conf(HEAD, Mode::Custom, &list, &dhcp, None).unwrap();
        assert!(conf.contains("local-zone: \"clck.yandex.net.\" refuse"));
        assert!(!conf.contains("77.88.8.1"));
        assert!(conf.contains("name: \".\"\n    forward-addr: 1.1.1.1\n    forward-addr: 8.8.8.8\n"));
        assert!(conf.contains("name: \"lan\"\n    forward-addr: 192.168.1.1\n"));
        assert_eq!(conf.matches("forward-zone:").count(), 2);
    }

    #[test]
    fn renders_blocked_conf_without_forwarders() {
        let blocked = render_blocked_conf(HEAD);
        assert!(blocked.contains("local-zone: \"clck.yandex.net.\" refuse"));
        assert!(blocked.contains("local-zone: \".\" refuse"));
        assert!(!blocked.contains("forward-zone:"));
        assert!(!blocked.contains("forward-addr:"));
        assert_eq!(blocked.matches("server:").count(), 1);
        let no_server = "forward-zone:\n    name: \".\"\n    forward-addr: 77.88.8.1\n";
        let blocked = render_blocked_conf(no_server);
        assert!(blocked.starts_with("server:\n    local-zone: \".\" refuse\n"));
        assert!(!blocked.contains("forward-zone:"));
    }

    #[test]
    fn renders_dhcp_conf_without_cloud_addrs() {
        let dhcp = DhcpState { servers: vec!["192.168.1.1".into(), "fdab::1".into()], domains: vec![] };
        let conf = render_conf(HEAD, Mode::Dhcp, &[], &dhcp, None).unwrap();
        assert!(!conf.contains("77.88.8.1"));
        assert!(!conf.contains("forward-addr: 1.1.1.1"));
        assert!(conf.contains("name: \".\"\n    forward-addr: 192.168.1.1\n    forward-addr: fdab::1\n"));
        assert_eq!(conf.matches("forward-zone:").count(), 1);
        let empty = render_conf(HEAD, Mode::Dhcp, &[], &DhcpState::default(), None).unwrap_err();
        assert!(empty.contains("DHCP"));
    }

    #[test]
    fn renders_dot_with_ca_bundle() {
        let list = entries("tls://1.1.1.1#cloudflare-dns.com");
        let dhcp = DhcpState::default();
        let conf = render_conf(HEAD, Mode::Custom, &list, &dhcp, Some("/etc/ssl/certs/ca-certificates.crt")).unwrap();
        assert_eq!(conf.matches("forward-tls-upstream: yes").count(), 1);
        assert_eq!(conf.matches("server:").count(), 1);
        assert!(conf.contains("forward-addr: 1.1.1.1@853#cloudflare-dns.com"));
        assert!(conf.contains("tls-cert-bundle: \"/etc/ssl/certs/ca-certificates.crt\""));
        assert!(conf.find("tls-cert-bundle").unwrap() < conf.find("forward-zone:").unwrap());
        let err = render_conf(HEAD, Mode::Custom, &list, &dhcp, None).unwrap_err();
        assert!(err.contains("DoT"));
    }

    #[test]
    fn renders_dot_without_server_section_and_reuses_existing_ca() {
        let list = entries("tls://1.1.1.1#cloudflare-dns.com");
        let dhcp = DhcpState::default();
        let no_server = "forward-zone:\n    name: \".\"\n    forward-addr: 77.88.8.1\n";
        let conf = render_conf(no_server, Mode::Custom, &list, &dhcp, Some("/ca.pem")).unwrap();
        assert_eq!(conf.matches("server:").count(), 1);
        assert!(conf.contains("tls-cert-bundle: \"/ca.pem\""));
        assert_eq!(conf.matches("forward-tls-upstream: yes").count(), 1);
        let has_ca = "server:\n    tls-system-cert: yes\nforward-zone:\n    name: \".\"\n    forward-addr: 77.88.8.1\n";
        let conf = render_conf(has_ca, Mode::Custom, &list, &dhcp, Some("/ca.pem")).unwrap();
        assert!(!conf.contains("/ca.pem"));
        assert_eq!(conf.matches("tls-system-cert: yes").count(), 1);
    }

    #[test]
    fn renders_without_root_zone_and_skips_existing_split_zone() {
        let list = entries("1.1.1.1");
        let no_root = "server:\n    local-zone: \"x.\" refuse\n";
        let dhcp = DhcpState { servers: vec!["192.168.1.1".into()], domains: vec!["lan".into()] };
        let conf = render_conf(no_root, Mode::Custom, &list, &dhcp, None).unwrap();
        assert_eq!(conf.matches("forward-zone:").count(), 2);
        assert!(conf.contains("name: \".\"\n    forward-addr: 1.1.1.1"));
        let with_lan = "forward-zone:\n    name: \".\"\n    forward-addr: 77.88.8.1\nforward-zone:\n    name: \"lan\"\n    forward-addr: 192.168.1.1\n";
        let dhcp = DhcpState { servers: vec!["192.168.1.1".into()], domains: vec!["lan".into(), "home.lan".into()] };
        let conf = render_conf(with_lan, Mode::Custom, &list, &dhcp, None).unwrap();
        assert_eq!(conf.matches("forward-zone:").count(), 3);
        assert_eq!(conf.matches("name: \"lan\"").count(), 1);
        assert!(conf.contains("name: \"home.lan\"\n    forward-addr: 192.168.1.1"));
    }

    #[test]
    fn rejects_too_many_servers_seeded_past_panel_limit() {
        let list = servers("1.1.1.1 8.8.8.8 9.9.9.9 4.2.2.1");
        assert_eq!(list.len(), 4);
        let err = render_conf(HEAD, Mode::Custom, &list, &DhcpState::default(), None).unwrap_err();
        assert!(err.contains("не больше 3"));
    }

    #[test]
    fn strips_reformatted_uservers_suffix() {
        let uv = uservers_text(&["192.168.1.1".into()]);
        let candidate = format!("{HEAD}    forward-addr: \"192.168.1.1\"\n");
        assert_eq!(strip_uservers(&candidate, &uv), HEAD);
    }

    #[test]
    fn resolves_live_append_and_uses_saved_only_for_filtered_conf() {
        let saved = DhcpState { servers: vec!["192.168.1.1".into()], domains: vec!["old.lan".into()] };
        let live_uv = uservers_text(&["192.168.1.2".into()]);
        let current = format!("{HEAD}{live_uv}");
        let resolved = resolve_dhcp_state(&current, HEAD, saved.clone(), "search new.lan\n");
        assert_eq!(resolved.servers, ["192.168.1.2"]);
        assert_eq!(resolved.domains, ["new.lan"]);
        let filtered = render_conf(HEAD, Mode::Custom, &entries("1.1.1.1"), &saved, None).unwrap();
        let resolved = resolve_dhcp_state(&filtered, HEAD, saved.clone(), "");
        assert_eq!(resolved.servers, ["192.168.1.1"]);
        assert_eq!(resolved.domains, ["old.lan"]);
        let stock_no_dns = resolve_dhcp_state(HEAD, HEAD, saved.clone(), "");
        assert!(stock_no_dns.servers.is_empty());
        let custom_no_dns = render_conf(HEAD, Mode::Custom, &entries("1.1.1.1"), &DhcpState::default(), None).unwrap();
        let resolved = resolve_dhcp_state(&custom_no_dns, HEAD, DhcpState::default(), "search old.lan\n");
        assert!(resolved.servers.is_empty(), "custom DNS must not be treated as DHCP");
        assert!(resolved.domains.is_empty());
    }

    #[test]
    fn auto_render_guards_missing_trailing_newline() {
        let dhcp = DhcpState { servers: vec!["192.168.1.1".into()], domains: vec![] };
        let conf = render_conf(HEAD.trim_end_matches('\n'), Mode::Auto, &[], &dhcp, None).unwrap();
        assert!(conf.contains("\n\tforward-addr: \"192.168.1.1\"\n"));
    }

    #[test]
    fn auto_conf_keeps_stock_and_appends_dhcp() {
        let dhcp = DhcpState { servers: vec!["192.168.1.1".into()], domains: vec![] };
        let conf = render_conf(HEAD, Mode::Auto, &[], &dhcp, None).unwrap();
        assert_eq!(conf, format!("{HEAD}\tforward-addr: \"192.168.1.1\"\n"));
        assert!(conf.contains("forward-addr: 77.88.8.1"));
    }

    #[test]
    fn strips_dhcp_lines_from_hook_candidate() {
        let dhcp = DhcpState { servers: vec!["192.168.1.1".into(), "fdab::1".into()], domains: vec!["lan".into()] };
        let uv = uservers_text(&dhcp.servers);
        let candidate = format!("{HEAD}{uv}");
        assert_eq!(parse_uservers(&uv), ["192.168.1.1", "fdab::1"]);
        assert_eq!(strip_uservers(&candidate, &uv), HEAD);
        let list = entries("1.1.1.1");
        let filtered = render_conf(&strip_uservers(&candidate, &uv), Mode::Custom, &list, &dhcp, None).unwrap();
        assert!(!filtered.contains("77.88.8.1"));
        assert!(filtered.contains("forward-addr: 1.1.1.1"));
        assert!(filtered.contains("name: \"lan\"\n    forward-addr: 192.168.1.1"));
    }

    #[test]
    fn patches_stock_hook_idempotently() {
        let stock = "build_resolv_conf()\n{\n\tprintf %s \"$uservers\" >> $ucf\n\tif change_file /etc/unbound/unbound.conf \"$ucf\"; then\n\t\treload\n\tfi\n}\n";
        let patched = patch_hook_text(stock, "/opt/jarvis", "/data/opt/jarvisd").unwrap();
        assert!(patched.contains(HOOK_MARKER));
        assert!(patched.find(HOOK_MARKER).unwrap() < patched.find("change_file /etc/unbound/unbound.conf").unwrap());
        let expected = "\t# jarvis-dns-filter\n\t_jarvis_dns_failed=\n\tif [ -x '/opt/jarvis' ] && '/opt/jarvis' core-info 2>/dev/null | grep -q '\"dns_filter\":true'; then\n\t\t'/opt/jarvis' dns-filter '/data/opt/jarvisd' \"$ucf\" \"$uservers\" >/dev/null 2>&1 || _jarvis_dns_failed=1\n\tfi\n\tif [ -z \"${_jarvis_dns_failed:-}\" ] && change_file";
        assert!(patched.contains(expected), "{patched}");
        assert!(!patched.lines().any(|l| l.trim_start().starts_with("exit")));
        assert_eq!(patch_hook_text(&patched, "/other/jarvis", "/other").unwrap(), patched);
        assert_eq!(unpatch_hook_text(&patched).unwrap(), stock);
        assert_eq!(unpatch_hook_text(stock).unwrap(), stock);
        let old_patch = "build_resolv_conf()\n{\n\tprintf %s \"$uservers\" >> $ucf\n\t# jarvis-dns-filter\n\tif [ -x /opt/jarvis ]; then\n\t\t/opt/jarvis dns-filter /data \"$ucf\" \"$uservers\" >/dev/null 2>&1 || :\n\tfi\n\tif change_file /etc/unbound/unbound.conf \"$ucf\"; then\n\t\treload\n\tfi\n}\n";
        assert_eq!(unpatch_hook_text(old_patch).unwrap(), stock);
        let patched = patch_hook_text(stock, "/opt/a'b", "/data/x y").unwrap();
        assert!(patched.contains("'/opt/a'\\''b'"));
        assert!(patched.contains("'/data/x y'"));
        assert!(patch_hook_text("#!/bin/sh\necho no anchor\n", "/x", "/y").is_err());
        assert!(unpatch_hook_text("# jarvis-dns-filter\nif foo; then\n").is_none());
    }

    #[test]
    fn parses_dhcp_env_ipv4_ipv6_and_domains() {
        let v4 = parse_dhcp_env(&|k| match k {
            "reason" => Some("BOUND".into()),
            "new_domain_name_servers" => Some("192.168.1.1 fdab::1 192.168.1.1".into()),
            "new_domain_search" => Some("lan home.lan".into()),
            "new_domain_name" => Some("lan".into()),
            _ => None,
        });
        assert_eq!(v4.servers, ["192.168.1.1", "fdab::1"]);
        assert_eq!(v4.domains, ["lan", "home.lan"]);
        let v6 = parse_dhcp_env(&|k| match k {
            "reason" => Some("RENEW6".into()),
            "new_dhcp6_name_servers" => Some("fdab::1".into()),
            "new_dhcp6_domain_search" => Some("home.lan".into()),
            "new_domain_name_servers" => Some("9.9.9.9".into()),
            _ => None,
        });
        assert_eq!(v6.servers, ["fdab::1"]);
        assert_eq!(v6.domains, ["home.lan"]);
    }

    #[test]
    fn lease_end_keeps_servers_and_search_domains_of_the_other_protocol() {
        for (reason, expired, remaining) in [
            ("EXPIRE", "192.0.2.3", "2001:db8::3"),
            ("EXPIRE6", "2001:db8::3", "192.0.2.3"),
        ] {
            let env = DhcpState { servers: vec![expired.into()], domains: vec!["expired.lan".into()] };
            let state = current_dhcp_state(reason, env, vec![remaining.into()], vec!["active.lan".into()]);
            assert_eq!(state.servers, [remaining], "{reason}");
            assert_eq!(state.domains, ["active.lan"], "{reason}");
        }
    }

    #[test]
    fn resets_lease_on_expire_and_uses_only_current_event_data() {
        let old = DhcpState { servers: vec!["192.168.1.1".into()], domains: vec!["lan".into()] };
        for reason in ["EXPIRE", "EXPIRE6", "RELEASE", "RELEASE6", "NAK", "NAK6", "TIMEOUT", "STOP", "DEPARTED"] {
            let state = current_dhcp_state(
                reason,
                old.clone(),
                vec![],
                vec!["stale.lan".into()],
            );
            assert_eq!(state, DhcpState::default(), "{reason}");
        }
        let empty_bound = current_dhcp_state("BOUND", DhcpState::default(), vec![], vec!["stale.lan".into()]);
        assert_eq!(empty_bound, DhcpState::default());
        let current = current_dhcp_state(
            "BOUND",
            DhcpState { servers: vec!["10.0.0.1".into()], domains: vec!["new.lan".into()] },
            vec!["192.168.1.2".into()],
            vec!["old.lan".into()],
        );
        assert_eq!(current.servers, ["192.168.1.2"]);
        assert_eq!(current.domains, ["new.lan"]);
        let with_resolv = current_dhcp_state(
            "RENEW",
            DhcpState { servers: vec!["192.168.1.2".into()], domains: vec![] },
            vec![],
            vec!["home.lan".into()],
        );
        assert_eq!(with_resolv.domains, ["home.lan"]);
        let domains_without_servers = current_dhcp_state(
            "BOUND",
            DhcpState { servers: vec![], domains: vec!["loan.lan".into()] },
            vec![],
            vec!["stale.lan".into()],
        );
        assert_eq!(domains_without_servers, DhcpState::default());
    }

    #[test]
    fn info_includes_persisted_error_and_ignores_empty() {
        let dir = std::env::temp_dir().join(format!("jarvis-dns-info-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("dns").join("error.txt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "не удалось применить DNS\n").unwrap();
        assert_eq!(info(&dir)["error"], "не удалось применить DNS");
        std::fs::write(&path, " \n").unwrap();
        assert!(info(&dir).get("error").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_settings_ignores_encrypted_vpn_fingerprint() {
        let dir = std::env::temp_dir().join(format!("jarvis-dns-enc-{}", crate::settings::rand_hex(4)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");

        std::fs::write(
            &path,
            r#"{"dns_mode":"custom","dns_servers":"1.1.1.1","vpn_subscriptions":[{"id":"s1","fingerprint":"enc:v1:AAAA"}]}"#,
        )
        .unwrap();
        let s = load_settings(&dir).unwrap();
        assert_eq!(s.dns_mode, "custom");
        assert_eq!(s.dns_servers, "1.1.1.1");

        std::fs::write(
            &path,
            r#"{"dns_mode":null,"dns_servers":null,"vpn_subscriptions":[{"id":"s1","fingerprint":"enc:v1:BBBB"}]}"#,
        )
        .unwrap();
        let s = load_settings(&dir).unwrap();
        assert_eq!(s.dns_mode, "");
        assert_eq!(s.dns_servers, "");

        std::fs::write(&path, r#"{"vpn_subscriptions":[{"id":"s1","fingerprint":"enc:v1:CCCC"}]}"#).unwrap();
        let s = load_settings(&dir).unwrap();
        assert_eq!(s.dns_mode, "");
        assert_eq!(s.dns_servers, "");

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
        assert!(parse_android_dumpsys("Active default network: 100\n").is_none());
    }
}
