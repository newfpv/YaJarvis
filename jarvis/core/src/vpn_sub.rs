//! VPN-подписки по URL: загрузка, декодирование Base64/plaintext и разбор списка узлов VLESS.
//! Секреты (полный URL подписки с токеном и ссылки `vless://`) никогда не отдаются на UI и не пишутся в логи.

use crate::settings::{VpnSubNode, rand_hex};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::time::Duration;

pub const MAX_SUBSCRIPTIONS: usize = 10;
pub const MAX_NODES_PER_SUB: usize = 200;
pub const MAX_SUB_BODY: usize = 4 << 20;
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
const PREVIOUS_TRANSPORT_ERROR: &str = "Этот транспорт VLESS ещё не перенесён в Rust VPN";
const PREVIOUS_XHTTP_STREAM_ONE_ERROR: &str =
    "Режим XHTTP пока поддерживает только auto и packet-up";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSubscription {
    pub links: Vec<String>,
    pub skipped_other: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubHeaders {
    pub hwid: String,
    pub device_os: String,
    pub ver_os: String,
    pub device_model: String,
    pub app_version: String,
}

/// Детерминированный хеш идентификатора колонки, чтобы не отдавать наружу сырой serial/MAC.
pub fn compute_hwid(seed: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"yajarvis-vpn-hwid-v1:");
    h.update(seed.trim().as_bytes());
    hex::encode(h.finalize())[..32].to_string()
}

pub fn ascii_device_model(model_id: &str) -> &'static str {
    match model_id {
        "mini3pro" => "Yandex Station Mini 3 Pro",
        "mini3" => "Yandex Station Mini 3",
        "midi" => "Yandex Station Midi",
        "station3" => "Yandex Station 3",
        "lite2" => "Yandex Station Lite 2",
        "street" => "Yandex Station Street",
        "fiero" => "Fiero Hi",
        "mini2" => "Yandex Station Mini 2",
        "station2" => "Yandex Station 2",
        "max" => "Yandex Station Max",
        "station1" => "Yandex Station",
        "hub" => "Yandex Smart Hub",
        "lite" => "Yandex Station Lite",
        "mini1" => "Yandex Station Mini",
        "jbl" => "JBL Link",
        _ => "Yandex Station",
    }
}

fn read_device_seed() -> Option<String> {
    for path in [
        "/etc/machine-id",
        "/var/lib/dbus/machine-id",
        "/proc/device-tree/serial-number",
        "/sys/class/net/wlan0/address",
        "/sys/class/net/eth0/address",
    ] {
        let Ok(raw) = std::fs::read_to_string(path) else {
            continue;
        };
        let cleaned = raw.replace('\0', "").trim().to_string();
        if !cleaned.is_empty() && cleaned != "00:00:00:00:00:00" {
            return Some(cleaned);
        }
    }
    None
}

fn read_os_version() -> String {
    if let Ok(raw) = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        && let Some(tok) = raw.split_whitespace().next()
    {
        let clean: String = tok.chars().filter(|c| c.is_ascii_graphic()).take(64).collect();
        if !clean.is_empty() {
            return clean;
        }
    }
    std::env::consts::ARCH.to_string()
}

pub fn device_headers(session_key: &str) -> SubHeaders {
    let seed = read_device_seed().unwrap_or_else(|| session_key.to_string());
    SubHeaders {
        hwid: compute_hwid(&seed),
        device_os: "Linux".into(),
        ver_os: read_os_version(),
        device_model: ascii_device_model(crate::hardware::station_model().id).into(),
        app_version: crate::version().into(),
    }
}

pub fn validate_sub_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return Err("Укажите корректную ссылку подписки (http:// или https://)".into());
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| "Неверная ссылка подписки (нужен http:// или https://)".to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err("Подписка должна начинаться с http:// или https://".into());
    }
    Ok(url)
}

/// Безопасная маска URL для показа в панели — никогда не раскрывает путь с токеном целиком.
pub fn mask_sub_url(raw: &str) -> String {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return "скрыта".into();
    };
    let host = url.host_str().unwrap_or("vpn");
    let seg = url
        .path_segments()
        .and_then(|mut s| s.rfind(|part| !part.is_empty()))
        .unwrap_or("");
    let tail: String = seg
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tail.len() >= 4 && seg.chars().count() > 6 {
        format!("{host}/…{tail}")
    } else if !seg.is_empty() {
        format!("{host}/…")
    } else {
        host.to_string()
    }
}

pub fn decode_profile_title(header: &str) -> Option<String> {
    let trimmed = header.trim();
    if trimmed.is_empty() {
        return None;
    }
    let text = if let Some(b64) = trimmed
        .strip_prefix("base64:")
        .or_else(|| trimmed.strip_prefix("BASE64:"))
    {
        let clean: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = STANDARD
            .decode(&clean)
            .or_else(|_| STANDARD_NO_PAD.decode(&clean))
            .or_else(|_| URL_SAFE.decode(&clean))
            .or_else(|_| URL_SAFE_NO_PAD.decode(&clean))
            .ok()?;
        String::from_utf8(bytes).ok()?
    } else {
        crate::web::state::pct(trimmed)
    };
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect::<String>()
        .trim()
        .to_string();
    (!clean.is_empty()).then_some(clean)
}

fn contains_proxy_scheme(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["vless://", "vmess://", "trojan://", "ss://", "hy2://", "hysteria2://", "tuic://"]
        .iter()
        .any(|p| lower.contains(p))
}

fn decode_sub_base64(text: &str) -> Option<String> {
    let compact: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if compact.len() < 8 {
        return None;
    }
    let bytes = STANDARD
        .decode(&compact)
        .or_else(|_| STANDARD_NO_PAD.decode(&compact))
        .or_else(|_| URL_SAFE.decode(&compact))
        .or_else(|_| URL_SAFE_NO_PAD.decode(&compact))
        .ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    contains_proxy_scheme(&decoded).then_some(decoded)
}

fn is_other_scheme(line_lower: &str) -> bool {
    ["vmess://", "trojan://", "ss://", "ssr://", "hysteria://", "tuic://", "wireguard://", "wg://"]
        .iter()
        .any(|p| line_lower.starts_with(p))
}

fn is_stub_host_str(raw: &str) -> bool {
    let host = raw.trim().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_unspecified() || ip.is_loopback())
}

fn format_host_port(host: &str, port: u16) -> String {
    let clean = host.trim().trim_start_matches('[').trim_end_matches(']');
    if clean.contains(':') {
        format!("[{clean}]:{port}")
    } else {
        format!("{clean}:{port}")
    }
}

fn pct_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            let hex = b"0123456789ABCDEF";
            out.push(hex[(b >> 4) as usize] as char);
            out.push(hex[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn push_qp(params: &mut Vec<(String, String)>, key: &str, val: &str) {
    if !val.is_empty() {
        params.push((key.to_string(), val.to_string()));
    }
}

fn build_query(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn encode_fragment(name: &str) -> String {
    if name.trim().is_empty() {
        return String::new();
    }
    let clean: String = name.chars().filter(|c| !c.is_control()).take(120).collect();
    format!("#{}", pct_encode(clean.trim()))
}

fn xray_vless_uri(outbound: &Value, remark: &str) -> Option<String> {
    let vnext = outbound.pointer("/settings/vnext/0")?;
    let host = vnext.get("address").and_then(Value::as_str)?.trim();
    let port = vnext.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok())?;
    if is_stub_host_str(host) || matches!(port, 0 | 1) {
        return None;
    }
    let user = vnext.pointer("/users/0")?;
    let uuid = user.get("id").and_then(Value::as_str)?.trim();
    if uuid.is_empty() || is_dummy_user(uuid) {
        return None;
    }
    let enc = user.get("encryption").and_then(Value::as_str).unwrap_or("none");
    if !enc.is_empty() && enc != "none" {
        return None;
    }
    let flow = user.get("flow").and_then(Value::as_str).unwrap_or("");
    let ss = outbound.get("streamSettings");
    let net_raw = ss.and_then(|s| s.get("network")).and_then(Value::as_str).unwrap_or("tcp");
    let net = match net_raw.to_ascii_lowercase().as_str() {
        "" | "tcp" | "raw" => "tcp",
        "ws" | "websocket" => "ws",
        "xhttp" | "splithttp" => "xhttp",
        _ => return None,
    };
    let sec_raw = ss.and_then(|s| s.get("security")).and_then(Value::as_str).unwrap_or("none");
    let sec = sec_raw.to_ascii_lowercase();
    if !matches!(sec.as_str(), "" | "none" | "tls" | "reality") {
        return None;
    }
    let mut params = Vec::new();
    push_qp(&mut params, "encryption", "none");
    push_qp(&mut params, "flow", flow);
    push_qp(&mut params, "type", net);
    push_qp(&mut params, "security", if sec.is_empty() { "none" } else { sec.as_str() });

    if sec == "tls" && let Some(tls) = ss.and_then(|s| s.get("tlsSettings")) {
        push_qp(&mut params, "sni", tls.get("serverName").and_then(Value::as_str).unwrap_or(""));
        push_qp(&mut params, "fp", tls.get("fingerprint").and_then(Value::as_str).unwrap_or(""));
        if tls.get("allowInsecure").and_then(Value::as_bool).unwrap_or(false) {
            push_qp(&mut params, "allowInsecure", "1");
        }
        if let Some(alpn) = tls.get("alpn").and_then(Value::as_array) {
            let joined: Vec<&str> = alpn.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).collect();
            if !joined.is_empty() {
                push_qp(&mut params, "alpn", &joined.join(","));
            }
        }
        if let Some(pcs) = tls.get("pinnedPeerCertSha256").and_then(Value::as_str) {
            push_qp(&mut params, "pcs", pcs);
        }
        if let Some(vcn) = tls.get("verifyPeerCertByName").and_then(Value::as_str) {
            push_qp(&mut params, "vcn", vcn);
        }
    } else if sec == "reality" && let Some(rs) = ss.and_then(|s| s.get("realitySettings")) {
        push_qp(&mut params, "sni", rs.get("serverName").and_then(Value::as_str).unwrap_or(""));
        push_qp(&mut params, "fp", rs.get("fingerprint").and_then(Value::as_str).unwrap_or(""));
        let pbk = rs.get("publicKey").and_then(Value::as_str).unwrap_or("");
        if pbk.is_empty() {
            return None;
        }
        push_qp(&mut params, "pbk", pbk);
        push_qp(&mut params, "sid", rs.get("shortId").and_then(Value::as_str).unwrap_or(""));
        push_qp(&mut params, "spx", rs.get("spiderX").and_then(Value::as_str).unwrap_or(""));
    }

    if net == "ws" && let Some(ws) = ss.and_then(|s| s.get("wsSettings")) {
        let host_hdr = ws.get("host").and_then(Value::as_str)
            .or_else(|| ws.pointer("/headers/Host").and_then(Value::as_str))
            .or_else(|| ws.pointer("/headers/host").and_then(Value::as_str))
            .unwrap_or("");
        push_qp(&mut params, "host", host_hdr);
        push_qp(&mut params, "path", ws.get("path").and_then(Value::as_str).unwrap_or(""));
    } else if net == "xhttp" && let Some(xh) = ss.and_then(|s| s.get("xhttpSettings").or_else(|| s.get("splithttpSettings"))) {
        push_qp(&mut params, "host", xh.get("host").and_then(Value::as_str).unwrap_or(""));
        push_qp(&mut params, "path", xh.get("path").and_then(Value::as_str).unwrap_or(""));
        push_qp(&mut params, "mode", xh.get("mode").and_then(Value::as_str).unwrap_or(""));
        if let Some(extra) = xh.get("extra").filter(|v| !v.is_null()) {
            let extra_str = if let Some(s) = extra.as_str() {
                s.to_string()
            } else {
                serde_json::to_string(extra).unwrap_or_default()
            };
            push_qp(&mut params, "extra", &extra_str);
        }
    }

    let qs = build_query(&params);
    Some(format!(
        "vless://{}@{}?{}{}",
        pct_encode(uuid),
        format_host_port(host, port),
        qs,
        encode_fragment(remark)
    ))
}

fn xray_hysteria2_uri(outbound: &Value, remark: &str) -> Option<String> {
    let settings = outbound.get("settings")?;
    let host = settings.get("address").and_then(Value::as_str)?.trim();
    let port = settings.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).unwrap_or(443);
    let version = settings.get("version").and_then(Value::as_u64).unwrap_or(2);
    if version != 2 || is_stub_host_str(host) || matches!(port, 0 | 1) {
        return None;
    }
    let ss = outbound.get("streamSettings")?;
    let hs = ss.get("hysteriaSettings")?;
    let auth = hs.get("auth").and_then(Value::as_str)?.trim();
    if auth.is_empty() {
        return None;
    }
    let mut params = Vec::new();
    if let Some(tls) = ss.get("tlsSettings") {
        push_qp(&mut params, "sni", tls.get("serverName").and_then(Value::as_str).unwrap_or(""));
        if tls.get("allowInsecure").and_then(Value::as_bool).unwrap_or(false) {
            push_qp(&mut params, "insecure", "1");
        }
        if let Some(alpn) = tls.get("alpn").and_then(Value::as_array) {
            let joined: Vec<&str> = alpn.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).collect();
            if !joined.is_empty() {
                push_qp(&mut params, "alpn", &joined.join(","));
            }
        }
        if let Some(pcs) = tls.get("pinnedPeerCertSha256").and_then(Value::as_str) {
            push_qp(&mut params, "pinSHA256", pcs);
        }
        if let Some(vcn) = tls.get("verifyPeerCertByName").and_then(Value::as_str) {
            push_qp(&mut params, "vcn", vcn);
        }
    }
    if let Some(udphop) = hs.get("udphop").and_then(|u| u.get("port")).and_then(Value::as_str) {
        push_qp(&mut params, "mport", udphop);
    }
    if let Some(udp_masks) = ss.pointer("/finalmask/udp").and_then(Value::as_array) {
        for mask in udp_masks {
            if mask.get("type").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case("salamander"))
                && let Some(pw) = mask.pointer("/settings/password").and_then(Value::as_str).filter(|s| !s.is_empty())
            {
                push_qp(&mut params, "obfs", "salamander");
                push_qp(&mut params, "obfs-password", pw);
                break;
            }
        }
    }
    let qs = if params.is_empty() { String::new() } else { format!("?{}", build_query(&params)) };
    Some(format!(
        "hysteria2://{}@{}{}{}",
        pct_encode(auth),
        format_host_port(host, port),
        qs,
        encode_fragment(remark)
    ))
}

fn xray_outbound_uri(outbound: &Value, tag_override: Option<&str>) -> Option<(String, String)> {
    let proto = outbound.get("protocol").and_then(Value::as_str)?.to_ascii_lowercase();
    if matches!(proto.as_str(), "direct" | "freedom" | "blackhole" | "dns" | "loopback") {
        return None;
    }
    let tag = outbound.get("tag").and_then(Value::as_str).unwrap_or("").to_string();
    let remark = tag_override.unwrap_or(&tag);
    let uri = match proto.as_str() {
        "vless" => xray_vless_uri(outbound, remark)?,
        "hysteria" | "hysteria2" => xray_hysteria2_uri(outbound, remark)?,
        _ => return None,
    };
    Some((tag, uri))
}

fn parse_xray_entry(entry: &Value) -> Option<(String, usize)> {
    let outs = entry.get("outbounds")?.as_array()?;
    let remark = entry.get("remarks").and_then(Value::as_str).unwrap_or("").trim();
    let mut converted = Vec::new();
    let mut skipped = 0usize;
    for out in outs {
        let proto = out.get("protocol").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
        if matches!(proto.as_str(), "" | "direct" | "freedom" | "blackhole" | "dns" | "loopback") {
            continue;
        }
        if let Some(pair) = xray_outbound_uri(out, None) {
            converted.push(pair);
        } else {
            skipped += 1;
        }
    }
    if converted.is_empty() {
        return None;
    }
    if converted.len() == 1 {
        let out = outs.iter().find(|o| xray_outbound_uri(o, None).is_some())?;
        let (_, uri) = xray_outbound_uri(out, (!remark.is_empty()).then_some(remark))?;
        return Some((uri, skipped));
    }
    let mut primary = Vec::new();
    let mut fallback = Vec::new();
    let mut strategy = "least_load";
    if let Some(bal) = entry.pointer("/routing/balancers/0") {
        if let Some(st) = bal.pointer("/strategy/type").and_then(Value::as_str)
            && !matches!(st.to_ascii_lowercase().as_str(), "leastload" | "leastping")
        {
            strategy = "fallback";
        }
        let selectors: Vec<&str> = bal
            .get("selector")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let fb_tag = bal.get("fallbackTag").and_then(Value::as_str).unwrap_or("");
        for (tag, uri) in &converted {
            if !selectors.is_empty() && selectors.iter().any(|p| tag.starts_with(p)) {
                if !primary.contains(uri) {
                    primary.push(uri.clone());
                }
            } else if !fb_tag.is_empty() && (tag == fb_tag || tag.starts_with(fb_tag)) {
                if !fallback.contains(uri) && !primary.contains(uri) {
                    fallback.push(uri.clone());
                }
            }
        }
    }
    if primary.is_empty() && fallback.is_empty() {
        for (_, uri) in converted {
            if !primary.contains(&uri) {
                primary.push(uri);
            }
        }
    } else if primary.is_empty() {
        primary = std::mem::take(&mut fallback);
    }
    if primary.len() + fallback.len() == 1 {
        let only = primary.into_iter().next().or_else(|| fallback.into_iter().next())?;
        return Some((only, skipped));
    }
    let bal_json = json!({
        "type": "balancer",
        "name": if remark.is_empty() { "Автовыбор" } else { remark },
        "strategy": strategy,
        "primary": primary,
        "fallback": fallback,
    });
    Some((serde_json::to_string(&bal_json).ok()?, skipped))
}

fn singbox_outbound_uri(out: &Value) -> Option<(String, String)> {
    let kind = out.get("type").and_then(Value::as_str)?.to_ascii_lowercase();
    let tag = out.get("tag").and_then(Value::as_str).unwrap_or("").to_string();
    match kind.as_str() {
        "vless" => {
            let host = out.get("server").and_then(Value::as_str)?.trim();
            let port = out.get("server_port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok())?;
            let uuid = out.get("uuid").and_then(Value::as_str)?.trim();
            if is_stub_host_str(host) || matches!(port, 0 | 1) || uuid.is_empty() || is_dummy_user(uuid) {
                return None;
            }
            let mut params = Vec::new();
            push_qp(&mut params, "encryption", "none");
            push_qp(&mut params, "flow", out.get("flow").and_then(Value::as_str).unwrap_or(""));
            let transport_type = out.pointer("/transport/type").and_then(Value::as_str).unwrap_or("tcp");
            let net = match transport_type {
                "" | "tcp" => "tcp",
                "ws" => "ws",
                "xhttp" | "http" => "xhttp",
                _ => return None,
            };
            push_qp(&mut params, "type", net);
            let tls_on = out.pointer("/tls/enabled").and_then(Value::as_bool).unwrap_or(false);
            let reality_on = out.pointer("/tls/reality/enabled").and_then(Value::as_bool).unwrap_or(false);
            let sec = if reality_on { "reality" } else if tls_on { "tls" } else { "none" };
            push_qp(&mut params, "security", sec);
            if tls_on {
                push_qp(&mut params, "sni", out.pointer("/tls/server_name").and_then(Value::as_str).unwrap_or(""));
                push_qp(&mut params, "fp", out.pointer("/tls/utls/fingerprint").and_then(Value::as_str).unwrap_or(""));
                if out.pointer("/tls/insecure").and_then(Value::as_bool).unwrap_or(false) {
                    push_qp(&mut params, "allowInsecure", "1");
                }
                if reality_on {
                    let pbk = out.pointer("/tls/reality/public_key").and_then(Value::as_str).unwrap_or("");
                    if pbk.is_empty() {
                        return None;
                    }
                    push_qp(&mut params, "pbk", pbk);
                    push_qp(&mut params, "sid", out.pointer("/tls/reality/short_id").and_then(Value::as_str).unwrap_or(""));
                }
            }
            if net == "ws" {
                push_qp(&mut params, "path", out.pointer("/transport/path").and_then(Value::as_str).unwrap_or(""));
                push_qp(&mut params, "host", out.pointer("/transport/headers/Host").and_then(Value::as_str).unwrap_or(""));
            }
            Some((
                tag.clone(),
                format!(
                    "vless://{}@{}?{}{}",
                    pct_encode(uuid),
                    format_host_port(host, port),
                    build_query(&params),
                    encode_fragment(&tag)
                ),
            ))
        }
        "hysteria2" => {
            let host = out.get("server").and_then(Value::as_str)?.trim();
            let port = out.get("server_port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).unwrap_or(443);
            let auth = out.get("password").and_then(Value::as_str)?.trim();
            if is_stub_host_str(host) || matches!(port, 0 | 1) || auth.is_empty() {
                return None;
            }
            let mut params = Vec::new();
            push_qp(&mut params, "sni", out.pointer("/tls/server_name").and_then(Value::as_str).unwrap_or(""));
            if out.pointer("/tls/insecure").and_then(Value::as_bool).unwrap_or(false) {
                push_qp(&mut params, "insecure", "1");
            }
            if out.pointer("/obfs/type").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case("salamander")) {
                push_qp(&mut params, "obfs", "salamander");
                push_qp(&mut params, "obfs-password", out.pointer("/obfs/password").and_then(Value::as_str).unwrap_or(""));
            }
            let qs = if params.is_empty() { String::new() } else { format!("?{}", build_query(&params)) };
            Some((
                tag.clone(),
                format!(
                    "hysteria2://{}@{}{}{}",
                    pct_encode(auth),
                    format_host_port(host, port),
                    qs,
                    encode_fragment(&tag)
                ),
            ))
        }
        _ => None,
    }
}

fn parse_json_body(trimmed: &str) -> Option<Result<ParsedSubscription, String>> {
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let mut links = Vec::new();
    let mut seen = BTreeSet::new();
    let mut skipped_other = 0usize;

    match val {
        Value::Array(items) => {
            for item in items {
                if item.get("outbounds").is_none() {
                    continue;
                }
                if let Some((link, sk)) = parse_xray_entry(&item) {
                    if seen.insert(link.clone()) {
                        links.push(link);
                        if links.len() >= MAX_NODES_PER_SUB {
                            break;
                        }
                    }
                    let _ = sk;
                } else {
                    skipped_other += 1;
                }
            }
        }
        Value::Object(ref map) if map.contains_key("outbounds") => {
            let outs = map.get("outbounds").and_then(Value::as_array)?;
            let is_xray = outs.iter().any(|o| o.get("protocol").is_some());
            if is_xray {
                if let Some((link, sk)) = parse_xray_entry(&val) {
                    links.push(link);
                    skipped_other = sk;
                }
            } else {
                // Sing-box config JSON
                let mut by_tag = std::collections::HashMap::new();
                for out in outs {
                    let tp = out.get("type").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
                    if matches!(tp.as_str(), "selector" | "urltest" | "direct" | "block" | "dns" | "") {
                        continue;
                    }
                    if let Some((tag, uri)) = singbox_outbound_uri(out) {
                        by_tag.insert(tag, uri.clone());
                        if seen.insert(uri.clone()) {
                            links.push(uri);
                            if links.len() >= MAX_NODES_PER_SUB {
                                break;
                            }
                        }
                    } else {
                        skipped_other += 1;
                    }
                }
                for out in outs {
                    if out.get("type").and_then(Value::as_str) != Some("urltest") {
                        continue;
                    }
                    let name = out.get("tag").and_then(Value::as_str).unwrap_or("Автовыбор");
                    let members: Vec<String> = out
                        .get("outbounds")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).filter_map(|t| by_tag.get(t).cloned()).collect())
                        .unwrap_or_default();
                    if members.len() >= 2 && links.len() < MAX_NODES_PER_SUB {
                        let bal = json!({"type": "balancer", "name": name, "strategy": "least_load", "primary": members, "fallback": []});
                        if let Ok(s) = serde_json::to_string(&bal) && seen.insert(s.clone()) {
                            links.insert(0, s);
                        }
                    }
                }
            }
        }
        _ => return None,
    }

    if links.is_empty() {
        return Some(Err(if skipped_other > 0 {
            format!("В JSON-подписке нет поддерживаемых узлов vless/hysteria2 (пропущено: {skipped_other})")
        } else {
            "В JSON-подписке не найдено ни одного рабочего узла".into()
        }));
    }
    Some(Ok(ParsedSubscription { links, skipped_other }))
}

pub fn parse_body(raw: &[u8]) -> Result<ParsedSubscription, String> {
    if raw.len() > MAX_SUB_BODY {
        return Err("Ответ подписки слишком большой".into());
    }
    let text = String::from_utf8_lossy(raw);
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err("Подписка пустая".into());
    }
    if (trimmed.starts_with('[') || trimmed.starts_with('{'))
        && let Some(res) = parse_json_body(trimmed)
    {
        return res;
    }
    let expanded = if contains_proxy_scheme(trimmed) {
        trimmed.to_string()
    } else if let Some(decoded) = decode_sub_base64(trimmed) {
        decoded
    } else {
        trimmed.to_string()
    };

    let mut links = Vec::new();
    let mut seen = BTreeSet::new();
    let mut skipped_other = 0usize;
    for raw_line in expanded.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let normalized = if lower.starts_with("vless://") {
            Some(if line.starts_with("vless://") {
                line.to_string()
            } else {
                format!("vless://{}", &line["vless://".len()..])
            })
        } else if lower.starts_with("hysteria2://") {
            Some(format!("hysteria2://{}", &line["hysteria2://".len()..]))
        } else if lower.starts_with("hy2://") {
            Some(format!("hy2://{}", &line["hy2://".len()..]))
        } else {
            None
        };
        if let Some(link) = normalized {
            if seen.insert(link.clone()) {
                links.push(link);
                if links.len() >= MAX_NODES_PER_SUB {
                    break;
                }
            }
        } else if is_other_scheme(&lower) {
            skipped_other += 1;
        }
    }
    if links.is_empty() {
        return Err(if skipped_other > 0 {
            format!("В подписке нет ссылок vless:// или hysteria2:// (найдены только другие протоколы: {skipped_other})")
        } else {
            "В подписке не найдено ни одной ссылки vless:// или hysteria2://".into()
        });
    }
    Ok(ParsedSubscription { links, skipped_other })
}

pub fn node_id(link: &str) -> String {
    let mut h = Sha256::new();
    h.update(link.as_bytes());
    hex::encode(h.finalize())[..12].to_string()
}

pub fn new_sub_id() -> String {
    format!("s{}", rand_hex(4))
}

pub fn parse_node_fallback(link: &str) -> VpnSubNode {
    let view = crate::web::state::vless_view(link);
    let str_of = |k: &str| view[k].as_str().unwrap_or("").to_string();
    VpnSubNode {
        id: node_id(link),
        link: link.to_string(),
        name: str_of("name"),
        host: str_of("host"),
        port: view["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(0),
        network: str_of("network"),
        security: str_of("security"),
        sni: str_of("sni"),
        supported: true,
        error: String::new(),
    }
}

fn build_client(tunnel: Option<&crate::vpn::Tunnel>, agent: &str) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(agent)
        .connect_timeout(Duration::from_secs(8))
        .timeout(FETCH_TIMEOUT);
    if let Some(t) = tunnel {
        let proxy = reqwest::Proxy::all(format!("socks5h://{}", t.socks))
            .map_err(|e| e.to_string())?
            .basic_auth(&t.user, &t.pass);
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(|e| format!("HTTP-клиент: {e}"))
}

async fn send_fetch(
    client: &reqwest::Client,
    url: &reqwest::Url,
    headers: Option<&SubHeaders>,
) -> Result<(Option<String>, Vec<u8>), (bool, String)> {
    let mut req = client.get(url.clone());
    if let Some(h) = headers {
        for (name, val) in [
            ("x-hwid", h.hwid.as_str()),
            ("x-device-os", h.device_os.as_str()),
            ("x-ver-os", h.ver_os.as_str()),
            ("x-device-model", h.device_model.as_str()),
            ("x-app-version", h.app_version.as_str()),
        ] {
            if !val.is_empty()
                && let Ok(hv) = reqwest::header::HeaderValue::from_str(val)
            {
                req = req.header(name, hv);
            }
        }
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| (e.is_connect() || e.is_timeout(), crate::net::short(&e.without_url())))?;
    let code = resp.status().as_u16();
    if !(200..300).contains(&code) {
        return Err((false, format!("сервер подписки ответил {code}")));
    }
    let title = resp
        .headers()
        .get("profile-title")
        .and_then(|v| v.to_str().ok())
        .and_then(decode_profile_title);
    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| (e.is_timeout(), crate::net::short(&e.without_url())))?
    {
        if bytes.len() + chunk.len() > MAX_SUB_BODY {
            return Err((false, format!("Ответ подписки превышает {} МБ", MAX_SUB_BODY >> 20)));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((title, bytes))
}

pub async fn fetch_subscription(
    raw_url: &str,
    proxy: &crate::vpn::Proxy,
    headers: Option<&SubHeaders>,
) -> Result<(String, Option<String>, ParsedSubscription), String> {
    let url = validate_sub_url(raw_url)?;
    let default_name = url.host_str().unwrap_or("VPN подписка").to_string();
    let (title, parsed) = match fetch_as_clients(None, &url, headers).await {
        Ok(res) => res,
        Err((retryable, err)) => {
            if retryable && let crate::vpn::Route::Tunnel(t) = proxy.route("") {
                fetch_as_clients(Some(&t), &url, headers).await.map_err(|(_, e2)| e2)?
            } else {
                return Err(err);
            }
        }
    };
    Ok((default_name, title, parsed))
}

/// Клиенты, под которых панели (Remnawave, Marzban и подобные) охотно отдают список
/// ссылок или JSON с балансировщиками. Незнакомому User-Agent часть панелей отвечает 403 или заглушкой.
const SUB_CLIENT_AGENTS: [&str; 2] = ["Happ/3.2.1", "v2rayNG/1.10.5"];

/// Ответ похож на отказ незнакомому клиенту, а не на неверную ссылку или сбой сети.
fn rejected_client(err: &str) -> bool {
    ["401", "403", "404", "406"].iter().any(|code| err.ends_with(&format!("ответил {code}")))
}

/// Remnawave с ограничением устройств отвечает 404 тому, кто не прислал HWID: ссылка при этом верная.
fn refusal(err: &str, sent_hwid: bool) -> String {
    let tried = format!("{err} (пробовал и как v2rayNG, и как Happ).");
    if !rejected_client(err) {
        return tried;
    }
    if sent_hwid {
        format!("{tried} HWID отправлен: возможно, в подписке кончилось место для новых устройств. Проверьте список устройств у провайдера.")
    } else {
        format!("{tried} Если в других программах ссылка работает, включите «Отправлять HWID устройства» и добавьте подписку ещё раз.")
    }
}

fn is_dummy_user(raw: &str) -> bool {
    let user = raw.replace('-', "").to_ascii_lowercase();
    !user.is_empty()
        && (user.bytes().all(|b| b == b'0')
            || (user.len() >= 16 && user.bytes().all(|b| b == user.as_bytes()[0])))
}

/// Узел-заглушка «в никуда». Такими Remnawave отвечает неподдерживаемому приложению,
/// а также истёкшей, отключённой или исчерпанной подписке: текст — в названии узла.
fn is_stub_link(link: &str) -> bool {
    let trimmed = link.trim_start();
    if trimmed.starts_with('{') {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    let host = url.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']');
    let ip = host.parse::<std::net::IpAddr>().ok();
    let is_unspec = ip.is_some_and(|ip| ip.is_unspecified());
    let is_loopback = host.eq_ignore_ascii_case("localhost") || ip.is_some_and(|ip| ip.is_loopback());
    let bad_port = matches!(url.port(), Some(0 | 1));
    if matches!(url.scheme(), "hy2" | "hysteria2") {
        return is_unspec || bad_port || is_loopback;
    }
    let security = url
        .query_pairs()
        .find(|(k, _)| k.eq_ignore_ascii_case("security"))
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    let no_tls = security.is_empty() || security == "none";
    let dummy_user = is_dummy_user(url.username());
    is_unspec || bad_port || dummy_user || (is_loopback && no_tls)
}

fn has_loopback_placeholder(link: &str) -> bool {
    let trimmed = link.trim_start();
    if trimmed.starts_with('{') {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    let host = url.host_str().unwrap_or("");
    is_stub_host_str(host) || matches!(url.port(), Some(0 | 1))
}

fn has_any_balancer(parsed: &ParsedSubscription) -> bool {
    parsed.links.iter().any(|l| l.trim_start().starts_with('{'))
}

fn subscription_quality(parsed: &ParsedSubscription) -> (bool, usize, usize) {
    let bal = has_any_balancer(parsed);
    let real = parsed.links.iter().filter(|l| !has_loopback_placeholder(l)).count();
    let total = parsed.links.len();
    (bal, real, total)
}

/// Все узлы — заглушки. Отдельные заглушки среди настоящих узлов (срок, трафик) не мешают.
pub fn is_stub_list(parsed: &ParsedSubscription) -> bool {
    !parsed.links.is_empty() && parsed.links.iter().all(|link| is_stub_link(link))
}

/// Текст провайдера из заглушки и совет. О HWID говорим, только если текст не про сам аккаунт.
fn stub_refusal(text: &str, sent_hwid: bool) -> String {
    let said = if text.is_empty() {
        "Провайдер прислал заглушку вместо серверов".to_string()
    } else {
        format!("Провайдер прислал заглушку вместо серверов: «{text}»")
    };
    let lower = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    // «Превышен лимит устройств» — это как раз про HWID, а не про оплату.
    let account = !has(&["устройств", "device", "hwid"])
        && has(&[
            "истек", "истёк", "законч", "отключ", "заблок", "лимит", "трафик", "оплат", "продл",
            "expired", "disabled", "limit", "traffic",
        ]);
    if account {
        format!("{said}. Проверьте подписку в личном кабинете провайдера.")
    } else if sent_hwid {
        format!("{said}. HWID отправлен: проверьте срок подписки и список устройств в личном кабинете провайдера.")
    } else {
        format!("{said}. Если в других программах подписка работает, включите «Отправлять HWID устройства» и обновите подписку.")
    }
}

async fn fetch_as_clients(
    tunnel: Option<&crate::vpn::Tunnel>,
    url: &reqwest::Url,
    headers: Option<&SubHeaders>,
) -> Result<(Option<String>, ParsedSubscription), (bool, String)> {
    let own = format!("YaJarvis/{}", crate::version());
    let mut first: Option<String> = None;
    let mut stub: Option<String> = None;
    let mut fallback: Option<(String, Option<String>, ParsedSubscription)> = None;
    for agent in std::iter::once(own.as_str()).chain(SUB_CLIENT_AGENTS) {
        let client = build_client(tunnel, agent).map_err(|e| (false, e))?;
        let err = match send_fetch(&client, url, headers).await {
            Ok((title, body)) => match parse_body(&body) {
                // Заглушку считаем отказом этому приложению и пробуем следующее.
                // Сохраняем ответ более нового кандидата (v2rayNG/Happ), т.к. YaJarvis часто получает общую заглушку.
                Ok(parsed) if is_stub_list(&parsed) => {
                    let name: String = parse_node_fallback(&parsed.links[0]).name.chars().take(120).collect();
                    if stub.is_none() || !name.trim().is_empty() {
                        stub = Some(name);
                    }
                    continue;
                }
                Ok(parsed) => {
                    let needs_upgrade = agent == own
                        && !has_any_balancer(&parsed)
                        && (parsed.skipped_other > 0
                            || parsed.links.iter().any(|l| has_loopback_placeholder(l)));
                    if needs_upgrade {
                        fallback = Some((agent.to_string(), title, parsed));
                        continue;
                    }
                    if let Some((_, _, ref prev)) = fallback {
                        if subscription_quality(&parsed) < subscription_quality(prev) {
                            continue;
                        }
                    }
                    if agent != own {
                        log::info!("VPN-подписка: сервер отдал список только как {agent}");
                    }
                    return Ok((title, parsed));
                }
                Err(e) => e,
            },
            Err((false, e)) if rejected_client(&e) => e,
            Err(e) => {
                if let Some((_, title, parsed)) = fallback {
                    return Ok((title, parsed));
                }
                return Err(e);
            }
        };
        first.get_or_insert(err);
    }
    if let Some((agent, title, mut parsed)) = fallback {
        let real_only: Vec<String> = parsed
            .links
            .iter()
            .filter(|l| !has_loopback_placeholder(l))
            .cloned()
            .collect();
        if !real_only.is_empty() {
            parsed.links = real_only;
        }
        if agent != own {
            log::info!("VPN-подписка: использован ответ как {agent}");
        }
        return Ok((title, parsed));
    }
    // Другому приложению могли ответить точнее, например что серверов vless в подписке нет.
    if let Some(text) = stub && first.as_ref().is_none_or(|e| rejected_client(e)) {
        return Err((false, stub_refusal(text.trim(), headers.is_some())));
    }
    Err((false, refusal(&first.unwrap_or_default(), headers.is_some())))
}

async fn validate_nodes_with_provider(
    provider: Option<crate::plugins::Runtime>,
    links: Vec<String>,
    fingerprint: crate::settings::SubscriptionFingerprint,
) -> Vec<VpnSubNode> {
    let mut out = Vec::with_capacity(links.len());
    for link in links {
        let mut node = parse_node_fallback(&link);
        if let Some(p) = &provider {
            let effective = effective_link(&link, fingerprint);
            match p
                .request("vpn.validate", json!({"link": effective}), Duration::from_secs(3))
                .await
            {
                Ok(info) => {
                    if let Some(name) = info["name"].as_str().filter(|s| !s.is_empty()) {
                        node.name = name.to_string();
                    }
                    if let Some(h) = info["host"].as_str().filter(|s| !s.is_empty()) {
                        node.host = h.to_string();
                    }
                    if let Some(port) = info["port"].as_u64().and_then(|v| u16::try_from(v).ok()) {
                        node.port = port;
                    }
                    if let Some(net) = info["network"].as_str() {
                        node.network = net.to_string();
                    }
                    if let Some(sec) = info["security"].as_str() {
                        node.security = sec.to_string();
                    }
                    node.supported = true;
                    node.error.clear();
                }
                Err(e) => {
                    node.supported = false;
                    node.error = e;
                }
            }
        }
        out.push(node);
    }
    out
}

pub async fn validate_nodes(
    host: &crate::plugins::Host,
    links: Vec<String>,
    fingerprint: crate::settings::SubscriptionFingerprint,
) -> Vec<VpnSubNode> {
    validate_nodes_with_provider(crate::vpn::vpn_provider(host).ok(), links, fingerprint).await
}

pub fn effective_link(link: &str, fingerprint: crate::settings::SubscriptionFingerprint) -> std::borrow::Cow<'_, str> {
    use crate::settings::SubscriptionFingerprint::*;
    let fp = match fingerprint {
        Original => return link.into(),
        Chrome => "chrome",
        Firefox => "firefox",
    };
    if link.trim_start().starts_with('{') {
        let Ok(mut val) = serde_json::from_str::<Value>(link) else {
            return link.into();
        };
        for key in ["primary", "fallback"] {
            if let Some(arr) = val.get_mut(key).and_then(Value::as_array_mut) {
                for item in arr.iter_mut() {
                    if let Some(s) = item.as_str() {
                        *item = Value::String(effective_link(s, fingerprint).into_owned());
                    }
                }
            }
        }
        return serde_json::to_string(&val).map(Into::into).unwrap_or_else(|_| link.into());
    }
    let Ok(mut url) = reqwest::Url::parse(link) else { return link.into() };
    if url.scheme() != "vless"
        || !url.query_pairs().any(|(key, value)| key == "security" && value.eq_ignore_ascii_case("reality"))
    {
        return link.into();
    }
    let pairs: Vec<_> = url.query_pairs().filter(|(key, _)| key != "fp")
        .map(|(key, value)| (key.into_owned(), value.into_owned())).collect();
    url.query_pairs_mut().clear().extend_pairs(pairs).append_pair("fp", fp);
    String::from(url).into()
}

#[derive(Clone)]
struct CachedNodeSnapshot {
    subscription_id: String,
    node_id: String,
    link: String,
    error: String,
    kind: CachedNodeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CachedNodeKind {
    TcpTls,
    XhttpStreamOne,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CachedTcpTlsCounts {
    total: usize,
    supported: usize,
    redundant_metadata_total: usize,
    redundant_metadata_supported: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CachedXhttpStreamOneCounts {
    total: usize,
    supported: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CachedNodeUpdateCounts {
    tcp_tls: usize,
    xhttp_stream_one: usize,
}

impl CachedNodeUpdateCounts {
    fn total(self) -> usize {
        self.tcp_tls + self.xhttp_stream_one
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CachedNodeUpdateError {
    NoChanges,
    Save(std::io::ErrorKind),
}

impl From<std::io::Error> for CachedNodeUpdateError {
    fn from(error: std::io::Error) -> Self {
        Self::Save(error.kind())
    }
}

fn cached_vless_query(link: &str) -> Option<std::collections::BTreeMap<String, String>> {
    let url = reqwest::Url::parse(link).ok()?;
    if url.scheme() != "vless" {
        return None;
    }
    let mut query = std::collections::BTreeMap::new();
    for (key, value) in url.query_pairs() {
        if query.insert(key.into_owned(), value.into_owned()).is_some() {
            return None;
        }
    }
    Some(query)
}

/// Classify saved VLESS raw/default/TCP+TLS links and whether they carry the
/// older redundant mode/serviceName metadata that the compatibility retry handles.
fn classify_cached_tcp_tls_link(link: &str) -> Option<bool> {
    let query = cached_vless_query(link)?;
    let get = |key: &str| query.get(key).map(String::as_str).unwrap_or("");
    if !matches!(get("type"), "" | "tcp" | "raw") || get("security") != "tls" {
        return None;
    }
    Some(!get("mode").is_empty() || !get("serviceName").is_empty())
}

/// Select only saved TLS XHTTP/SplitHTTP stream-one links. The VPN provider
/// performs full link validation; this check only scopes startup retries.
fn is_cached_xhttp_stream_one_link(link: &str) -> bool {
    let Some(query) = cached_vless_query(link) else {
        return false;
    };
    let get = |key: &str| query.get(key).map(String::as_str).unwrap_or("");
    matches!(get("type"), "xhttp" | "splithttp")
        && get("mode") == "stream-one"
        && get("security") == "tls"
}

fn is_cached_tcp_tls_compatibility_failure(node: &VpnSubNode) -> bool {
    !node.supported
        && node.error == PREVIOUS_TRANSPORT_ERROR
        && classify_cached_tcp_tls_link(&node.link) == Some(true)
}

fn is_cached_xhttp_stream_one_revalidation_required(node: &VpnSubNode) -> bool {
    !node.supported && is_cached_xhttp_stream_one_link(&node.link)
}

fn cached_node_revalidation_kind(node: &VpnSubNode) -> Option<CachedNodeKind> {
    if is_cached_tcp_tls_compatibility_failure(node) {
        Some(CachedNodeKind::TcpTls)
    } else if is_cached_xhttp_stream_one_revalidation_required(node) {
        Some(CachedNodeKind::XhttpStreamOne)
    } else {
        None
    }
}

fn cached_tcp_tls_counts(settings: &crate::settings::Settings) -> CachedTcpTlsCounts {
    let mut counts = CachedTcpTlsCounts::default();
    for node in settings
        .vpn_subscriptions
        .iter()
        .flat_map(|sub| sub.nodes.iter())
    {
        let Some(has_redundant_metadata) = classify_cached_tcp_tls_link(&node.link) else {
            continue;
        };
        counts.total += 1;
        counts.supported += usize::from(node.supported);
        if has_redundant_metadata {
            counts.redundant_metadata_total += 1;
            counts.redundant_metadata_supported += usize::from(node.supported);
        }
    }
    counts
}

fn cached_xhttp_stream_one_counts(
    settings: &crate::settings::Settings,
) -> CachedXhttpStreamOneCounts {
    let mut counts = CachedXhttpStreamOneCounts::default();
    for node in settings
        .vpn_subscriptions
        .iter()
        .flat_map(|sub| sub.nodes.iter())
        .filter(|node| is_cached_xhttp_stream_one_link(&node.link))
    {
        counts.total += 1;
        counts.supported += usize::from(node.supported);
    }
    counts
}

fn apply_cached_node_validations(
    settings: &mut crate::settings::Settings,
    validations: Vec<(CachedNodeSnapshot, VpnSubNode)>,
) -> CachedNodeUpdateCounts {
    let mut updated = CachedNodeUpdateCounts::default();
    for (snapshot, validated) in validations {
        if !validated.supported
            || validated.id != snapshot.node_id
            || validated.link != snapshot.link
        {
            continue;
        }
        let Some(node) = settings
            .vpn_subscriptions
            .iter_mut()
            .find(|sub| sub.id == snapshot.subscription_id)
            .and_then(|sub| {
                sub.nodes
                    .iter_mut()
                    .find(|node| node.id == snapshot.node_id)
            })
        else {
            continue;
        };
        // The slow provider check must not overwrite a concurrent refresh or selection.
        if node.supported || node.link != snapshot.link || node.error != snapshot.error {
            continue;
        }
        node.name = validated.name;
        node.host = validated.host;
        node.port = validated.port;
        node.network = validated.network;
        node.security = validated.security;
        node.sni = validated.sni;
        node.supported = true;
        node.error.clear();
        match snapshot.kind {
            CachedNodeKind::TcpTls => updated.tcp_tls += 1,
            CachedNodeKind::XhttpStreamOne => updated.xhttp_stream_one += 1,
        }
    }
    updated
}

fn update_cached_node_validations(
    store: &crate::settings::Store,
    validations: Vec<(CachedNodeSnapshot, VpnSubNode)>,
) -> Result<CachedNodeUpdateCounts, CachedNodeUpdateError> {
    let mut applied = CachedNodeUpdateCounts::default();
    store.update(|settings| -> Result<(), CachedNodeUpdateError> {
        applied = apply_cached_node_validations(settings, validations);
        if applied.total() == 0 {
            return Err(CachedNodeUpdateError::NoChanges);
        }
        Ok(())
    })?;
    Ok(applied)
}

/// Retry local validation for previously rejected TCP/TLS and XHTTP stream-one
/// subscription nodes. This only calls the VPN provider's parse-only `vpn.validate`
/// RPC; it fetches no subscription data and never changes the active VLESS link.
pub async fn revalidate_cached_tcp_tls(
    host: &crate::plugins::Host,
    store: &crate::settings::Store,
) {
    let snapshots = store.with(|settings| {
        settings
            .vpn_subscriptions
            .iter()
            .flat_map(|sub| {
                sub.nodes.iter().filter_map(|node| {
                    cached_node_revalidation_kind(node).map(|kind| CachedNodeSnapshot {
                        subscription_id: sub.id.clone(),
                        node_id: node.id.clone(),
                        link: node.link.clone(),
                        error: node.error.clone(),
                        kind,
                    })
                })
            })
            .collect::<Vec<_>>()
    });
    let candidate_count = snapshots.len();
    let tcp_tls_candidates = snapshots
        .iter()
        .filter(|node| node.kind == CachedNodeKind::TcpTls)
        .count();
    let xhttp_stream_one_candidates = snapshots
        .iter()
        .filter(|node| node.kind == CachedNodeKind::XhttpStreamOne)
        .count();
    let mut provider_status = "not_needed";
    let mut tcp_tls_validated = 0;
    let mut xhttp_stream_one_validated = 0;
    let mut tcp_tls_rejected = 0;
    let mut xhttp_stream_one_rejected = 0;
    let mut updated = 0;
    let mut skipped_stale = 0;
    let mut xhttp_stream_one_recovered = 0;
    let mut xhttp_stream_one_skipped_stale = 0;
    let mut save_error = None;
    if candidate_count > 0 {
        match crate::vpn::vpn_provider(host) {
            Ok(provider) => {
                provider_status = "available";
                let checked = validate_nodes_with_provider(
                    Some(provider),
                    snapshots.iter().map(|node| node.link.clone()).collect(),
                    // This migration selects plain TLS nodes, so use the stored link as-is.
                    crate::settings::SubscriptionFingerprint::Original,
                )
                .await;
                for (snapshot, node) in snapshots.iter().zip(&checked) {
                    if node.supported {
                        match snapshot.kind {
                            CachedNodeKind::TcpTls => tcp_tls_validated += 1,
                            CachedNodeKind::XhttpStreamOne => xhttp_stream_one_validated += 1,
                        }
                    }
                }
                tcp_tls_rejected = tcp_tls_candidates.saturating_sub(tcp_tls_validated);
                xhttp_stream_one_rejected =
                    xhttp_stream_one_candidates.saturating_sub(xhttp_stream_one_validated);
                let validations: Vec<_> = snapshots
                    .into_iter()
                    .zip(checked)
                    .filter(|(_, node)| node.supported)
                    .collect();
                if !validations.is_empty() {
                    match update_cached_node_validations(store, validations) {
                        Ok(applied) => {
                            updated = applied.tcp_tls;
                            skipped_stale = tcp_tls_validated.saturating_sub(updated);
                            xhttp_stream_one_recovered = applied.xhttp_stream_one;
                            xhttp_stream_one_skipped_stale = xhttp_stream_one_validated
                                .saturating_sub(xhttp_stream_one_recovered);
                        }
                        Err(CachedNodeUpdateError::NoChanges) => {
                            skipped_stale = tcp_tls_validated;
                            xhttp_stream_one_skipped_stale = xhttp_stream_one_validated;
                        }
                        Err(CachedNodeUpdateError::Save(kind)) => save_error = Some(kind),
                    }
                }
            }
            Err(_) => provider_status = "unavailable",
        }
    }

    // Read again after any update attempt so the aggregate reports persisted state.
    let counts_after = store.with(cached_tcp_tls_counts);
    let xhttp_stream_one_counts_after = store.with(cached_xhttp_stream_one_counts);
    log::info!(
        target: "jarvis::native_status",
        "vpn cached TCP/TLS revalidation: total={} supported_after={} redundant_metadata_total={} redundant_metadata_supported_after={} candidates={} valid={} rejected={} updated={} skipped_stale={} xhttp_stream_one_total={} xhttp_stream_one_supported_after={} xhttp_stream_one_candidates={} xhttp_stream_one_valid={} xhttp_stream_one_rejected={} xhttp_stream_one_recovered={} xhttp_stream_one_skipped_stale={} provider={} save_error={:?}",
        counts_after.total,
        counts_after.supported,
        counts_after.redundant_metadata_total,
        counts_after.redundant_metadata_supported,
        tcp_tls_candidates,
        tcp_tls_validated,
        tcp_tls_rejected,
        updated,
        skipped_stale,
        xhttp_stream_one_counts_after.total,
        xhttp_stream_one_counts_after.supported,
        xhttp_stream_one_candidates,
        xhttp_stream_one_validated,
        xhttp_stream_one_rejected,
        xhttp_stream_one_recovered,
        xhttp_stream_one_skipped_stale,
        provider_status,
        save_error,
    );
}

pub fn subscription_view(sub: &crate::settings::VpnSubscription, active_link: &str) -> Value {
    let nodes: Vec<Value> = sub
        .nodes
        .iter()
        .map(|n| {
            json!({
                "id": n.id,
                "name": n.name,
                "host": n.host,
                "port": n.port,
                "network": n.network,
                "security": n.security,
                "sni": n.sni,
                "supported": n.supported,
                "error": n.error,
                "active": !active_link.is_empty() && effective_link(&n.link, sub.fingerprint) == active_link,
            })
        })
        .collect();
    let supported = sub.nodes.iter().filter(|n| n.supported).count();
    json!({
        "id": sub.id,
        "name": sub.name,
        "manual": sub.url.is_empty(),
        "url_masked": mask_sub_url(&sub.url),
        "updated_at": sub.updated_at,
        "error": sub.error,
        "send_hwid": sub.send_hwid,
        "fingerprint": sub.fingerprint,
        "count": sub.nodes.len(),
        "supported": supported,
        "nodes": nodes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cached_unsupported_node(link: &str) -> VpnSubNode {
        cached_unsupported_node_with_error(link, PREVIOUS_TRANSPORT_ERROR)
    }

    fn cached_unsupported_node_with_error(link: &str, error: &str) -> VpnSubNode {
        VpnSubNode {
            id: node_id(link),
            link: link.to_string(),
            supported: false,
            error: error.into(),
            ..Default::default()
        }
    }

    #[test]
    fn cached_revalidation_selects_only_old_raw_tcp_tls_metadata_failures() {
        for link in [
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?security=tls&mode=auto",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=tcp&security=tls&serviceName=cdn.example.org",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=raw&security=tls&mode=gun&serviceName=cdn.example.org",
        ] {
            assert!(
                is_cached_tcp_tls_compatibility_failure(&cached_unsupported_node(link)),
                "{link}"
            );
        }

        for link in [
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?security=tls",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=tcp&security=tls",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=raw&security=tls",
        ] {
            assert_eq!(classify_cached_tcp_tls_link(link), Some(false), "{link}");
        }

        for link in [
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=grpc&security=tls&mode=auto",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=auto",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=http&security=tls&mode=auto",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=ws&security=tls&serviceName=cdn.example.org",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?security=reality&mode=auto",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?security=none&mode=auto",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?security=tls&mode=auto&mode=gun",
            "https://example.org/subscription",
        ] {
            assert!(
                !is_cached_tcp_tls_compatibility_failure(&cached_unsupported_node(link)),
                "{link}"
            );
        }

        let mut supported = cached_unsupported_node(
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?security=tls&mode=auto",
        );
        supported.supported = true;
        assert!(!is_cached_tcp_tls_compatibility_failure(&supported));
        let mut different_error = cached_unsupported_node(
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?security=tls&mode=auto",
        );
        different_error.error = "другая ошибка".into();
        assert!(!is_cached_tcp_tls_compatibility_failure(&different_error));
    }

    #[test]
    fn cached_revalidation_selects_unsupported_tls_stream_one_links_independent_of_error() {
        for (link, error) in [
            (
                "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=stream-one",
                PREVIOUS_XHTTP_STREAM_ONE_ERROR,
            ),
            (
                "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=splithttp&security=tls&mode=stream-one",
                PREVIOUS_XHTTP_STREAM_ONE_ERROR,
            ),
            (
                "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=stream-one",
                PREVIOUS_TRANSPORT_ERROR,
            ),
            (
                "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=splithttp&security=tls&mode=stream-one",
                PREVIOUS_TRANSPORT_ERROR,
            ),
        ] {
            let node = cached_unsupported_node_with_error(link, error);
            assert_eq!(
                cached_node_revalidation_kind(&node),
                Some(CachedNodeKind::XhttpStreamOne),
                "{link}"
            );
        }

        for link in [
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=auto",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=packet-up",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=stream-up",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=splithttp&security=reality&mode=stream-one",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=splithttp&security=none&mode=stream-one",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=splithttp&mode=stream-one",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=grpc&security=tls&mode=stream-one",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=stream-one&mode=packet-up",
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&type=splithttp&security=tls&mode=stream-one",
            "https://example.org/subscription",
        ] {
            let node = cached_unsupported_node_with_error(link, PREVIOUS_XHTTP_STREAM_ONE_ERROR);
            assert_eq!(cached_node_revalidation_kind(&node), None, "{link}");
        }

        let link = "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=stream-one";
        let mut supported =
            cached_unsupported_node_with_error(link, PREVIOUS_XHTTP_STREAM_ONE_ERROR);
        supported.supported = true;
        assert_eq!(cached_node_revalidation_kind(&supported), None);

        for error in ["", "newer validation error", "another saved failure"] {
            let different_error = cached_unsupported_node_with_error(link, error);
            assert_eq!(
                cached_node_revalidation_kind(&different_error),
                Some(CachedNodeKind::XhttpStreamOne),
                "{error}"
            );
        }
    }

    #[test]
    fn cached_tcp_tls_aggregate_reports_saved_nodes_when_there_are_no_candidates() {
        let mut recovered = cached_unsupported_node(
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=raw&security=tls&mode=gun",
        );
        recovered.supported = true;
        recovered.error.clear();
        let supported_without_redundant_metadata = parse_node_fallback(
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=tcp&security=tls",
        );
        let other_transport = cached_unsupported_node(
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=grpc&security=tls&mode=gun",
        );
        let mut settings = crate::settings::Settings::default();
        settings
            .vpn_subscriptions
            .push(crate::settings::VpnSubscription {
                id: "sub-1".into(),
                nodes: vec![
                    recovered,
                    supported_without_redundant_metadata,
                    other_transport,
                ],
                ..Default::default()
            });

        let candidate_count = settings.vpn_subscriptions[0]
            .nodes
            .iter()
            .filter(|node| is_cached_tcp_tls_compatibility_failure(node))
            .count();
        let counts = cached_tcp_tls_counts(&settings);
        assert_eq!(candidate_count, 0);
        assert_eq!(
            counts,
            CachedTcpTlsCounts {
                total: 2,
                supported: 2,
                redundant_metadata_total: 1,
                redundant_metadata_supported: 1,
            }
        );
    }

    #[test]
    fn cached_tcp_tls_aggregate_counts_nodes_after_recovery() {
        let link = "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=tcp&security=tls&serviceName=edge.example.org";
        let node = cached_unsupported_node(link);
        let snapshot = CachedNodeSnapshot {
            subscription_id: "sub-1".into(),
            node_id: node.id.clone(),
            link: link.into(),
            error: node.error.clone(),
            kind: CachedNodeKind::TcpTls,
        };
        let mut settings = crate::settings::Settings::default();
        settings
            .vpn_subscriptions
            .push(crate::settings::VpnSubscription {
                id: "sub-1".into(),
                nodes: vec![node],
                ..Default::default()
            });

        assert_eq!(
            cached_tcp_tls_counts(&settings),
            CachedTcpTlsCounts {
                total: 1,
                supported: 0,
                redundant_metadata_total: 1,
                redundant_metadata_supported: 0,
            }
        );
        let mut validated = cached_unsupported_node(link);
        validated.supported = true;
        validated.error.clear();
        validated.network = "tcp".into();
        validated.security = "tls".into();
        assert_eq!(
            apply_cached_node_validations(&mut settings, vec![(snapshot, validated)]),
            CachedNodeUpdateCounts {
                tcp_tls: 1,
                xhttp_stream_one: 0,
            }
        );
        assert_eq!(
            cached_tcp_tls_counts(&settings),
            CachedTcpTlsCounts {
                total: 1,
                supported: 1,
                redundant_metadata_total: 1,
                redundant_metadata_supported: 1,
            }
        );
    }

    #[test]
    fn cached_revalidation_applies_only_when_the_saved_node_still_matches() {
        let link =
            "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?security=tls&mode=auto";
        let node = cached_unsupported_node(link);
        let snapshot = CachedNodeSnapshot {
            subscription_id: "sub-1".into(),
            node_id: node.id.clone(),
            link: link.into(),
            error: node.error.clone(),
            kind: CachedNodeKind::TcpTls,
        };
        let mut settings = crate::settings::Settings::default();
        settings.vless = "vless://active.example.org".into();
        settings
            .vpn_subscriptions
            .push(crate::settings::VpnSubscription {
                id: "sub-1".into(),
                nodes: vec![node],
                ..Default::default()
            });
        let mut validated = cached_unsupported_node(link);
        validated.supported = true;
        validated.error.clear();
        validated.network = "tcp".into();
        validated.security = "tls".into();
        validated.host = "example.org".into();

        settings.vpn_subscriptions[0].nodes[0].link = "vless://replacement.example.org".into();
        let updated = apply_cached_node_validations(
            &mut settings,
            vec![(snapshot.clone(), validated.clone())],
        );
        assert_eq!(updated, CachedNodeUpdateCounts::default());
        assert!(!settings.vpn_subscriptions[0].nodes[0].supported);
        assert_eq!(settings.vless, "vless://active.example.org");

        settings.vpn_subscriptions[0].nodes[0].link = link.into();
        settings.vpn_subscriptions[0].nodes[0].error = "newer validation error".into();
        let updated = apply_cached_node_validations(
            &mut settings,
            vec![(snapshot.clone(), validated.clone())],
        );
        assert_eq!(updated, CachedNodeUpdateCounts::default());
        assert!(!settings.vpn_subscriptions[0].nodes[0].supported);

        settings.vpn_subscriptions[0].nodes[0].error = PREVIOUS_TRANSPORT_ERROR.into();
        let updated = apply_cached_node_validations(&mut settings, vec![(snapshot, validated)]);
        assert_eq!(
            updated,
            CachedNodeUpdateCounts {
                tcp_tls: 1,
                xhttp_stream_one: 0,
            }
        );
        let recovered = &settings.vpn_subscriptions[0].nodes[0];
        assert!(recovered.supported);
        assert!(recovered.error.is_empty());
        assert_eq!(recovered.network, "tcp");
        assert_eq!(recovered.security, "tls");
        assert_eq!(settings.vless, "vless://active.example.org");
    }

    #[test]
    fn cached_xhttp_revalidation_requires_the_snapshot_error_and_keeps_active_link() {
        let link = "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=splithttp&security=tls&mode=stream-one";
        let node = cached_unsupported_node_with_error(link, PREVIOUS_XHTTP_STREAM_ONE_ERROR);
        let snapshot = CachedNodeSnapshot {
            subscription_id: "sub-1".into(),
            node_id: node.id.clone(),
            link: node.link.clone(),
            error: node.error.clone(),
            kind: CachedNodeKind::XhttpStreamOne,
        };
        let mut settings = crate::settings::Settings::default();
        settings.vless = "vless://active.example.org".into();
        settings
            .vpn_subscriptions
            .push(crate::settings::VpnSubscription {
                id: "sub-1".into(),
                nodes: vec![node],
                ..Default::default()
            });
        let mut validated = cached_unsupported_node_with_error(link, "");
        validated.supported = true;
        validated.network = "xhttp".into();
        validated.security = "tls".into();
        validated.host = "example.org".into();

        settings.vpn_subscriptions[0].nodes[0].error = PREVIOUS_TRANSPORT_ERROR.into();
        let updated = apply_cached_node_validations(
            &mut settings,
            vec![(snapshot.clone(), validated.clone())],
        );
        assert_eq!(updated, CachedNodeUpdateCounts::default());
        assert!(!settings.vpn_subscriptions[0].nodes[0].supported);

        settings.vpn_subscriptions[0].nodes[0].error = snapshot.error.clone();
        let updated = apply_cached_node_validations(&mut settings, vec![(snapshot, validated)]);
        assert_eq!(
            updated,
            CachedNodeUpdateCounts {
                tcp_tls: 0,
                xhttp_stream_one: 1,
            }
        );
        let recovered = &settings.vpn_subscriptions[0].nodes[0];
        assert!(recovered.supported);
        assert!(recovered.error.is_empty());
        assert_eq!(recovered.network, "xhttp");
        assert_eq!(recovered.security, "tls");
        assert_eq!(settings.vless, "vless://active.example.org");
    }

    #[test]
    fn cached_revalidation_does_not_save_when_every_validated_row_is_stale() {
        let link = "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=stream-one";
        let node = cached_unsupported_node_with_error(link, PREVIOUS_XHTTP_STREAM_ONE_ERROR);
        let snapshot = CachedNodeSnapshot {
            subscription_id: "sub-1".into(),
            node_id: node.id.clone(),
            link: node.link.clone(),
            error: node.error.clone(),
            kind: CachedNodeKind::XhttpStreamOne,
        };
        let dir = std::env::temp_dir().join(format!("jarvis-sub-cache-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let store = crate::settings::Store::open(&path).unwrap();
        store
            .update(|settings| -> Result<(), std::io::Error> {
                settings
                    .vpn_subscriptions
                    .push(crate::settings::VpnSubscription {
                        id: "sub-1".into(),
                        nodes: vec![node],
                        ..Default::default()
                    });
                Ok(())
            })
            .unwrap();
        store
            .update(|settings| -> Result<(), std::io::Error> {
                settings.vpn_subscriptions[0].nodes[0].error = "newer validation error".into();
                Ok(())
            })
            .unwrap();
        let mut validated = cached_unsupported_node_with_error(link, "");
        validated.supported = true;
        let before = std::fs::read(&path).unwrap();

        assert_eq!(
            update_cached_node_validations(&store, vec![(snapshot.clone(), validated.clone())]),
            Err(CachedNodeUpdateError::NoChanges)
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!store.with(|settings| settings.vpn_subscriptions[0].nodes[0].supported));

        store
            .update(|settings| -> Result<(), std::io::Error> {
                settings.vpn_subscriptions[0].nodes[0].error = snapshot.error.clone();
                Ok(())
            })
            .unwrap();
        let before_success = std::fs::read(&path).unwrap();
        assert_eq!(
            update_cached_node_validations(&store, vec![(snapshot, validated)]),
            Ok(CachedNodeUpdateCounts {
                tcp_tls: 0,
                xhttp_stream_one: 1,
            })
        );
        assert_ne!(std::fs::read(&path).unwrap(), before_success);
        assert!(store.with(|settings| settings.vpn_subscriptions[0].nodes[0].supported));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cached_xhttp_stream_one_aggregate_counts_only_eligible_saved_links() {
        let recovered_link = "vless://00112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=stream-one";
        let rejected_link = "vless://11112233-4455-6677-8899-aabbccddeeff@example.org:443?type=splithttp&security=tls&mode=stream-one";
        let other_mode_link = "vless://22112233-4455-6677-8899-aabbccddeeff@example.org:443?type=xhttp&security=tls&mode=packet-up";
        let mut recovered =
            cached_unsupported_node_with_error(recovered_link, PREVIOUS_XHTTP_STREAM_ONE_ERROR);
        recovered.supported = true;
        recovered.error.clear();
        let rejected = cached_unsupported_node(rejected_link);
        let other_mode =
            cached_unsupported_node_with_error(other_mode_link, PREVIOUS_XHTTP_STREAM_ONE_ERROR);
        let mut settings = crate::settings::Settings::default();
        settings
            .vpn_subscriptions
            .push(crate::settings::VpnSubscription {
                id: "sub-1".into(),
                nodes: vec![recovered, rejected, other_mode],
                ..Default::default()
            });

        assert_eq!(
            settings.vpn_subscriptions[0]
                .nodes
                .iter()
                .filter(|node| cached_node_revalidation_kind(node)
                    == Some(CachedNodeKind::XhttpStreamOne))
                .count(),
            1
        );
        assert_eq!(
            cached_xhttp_stream_one_counts(&settings),
            CachedXhttpStreamOneCounts {
                total: 2,
                supported: 1,
            }
        );
    }

    #[test]
    fn fingerprint_override_changes_only_reality_nodes_and_keeps_source_link() {
        use crate::settings::SubscriptionFingerprint::{Chrome, Firefox, Original};
        let link = "vless://test@example.org:443?security=reality&type=tcp&fp=firefox#Test";
        assert_eq!(effective_link(link, Original), link);
        let changed = effective_link(link, Chrome);
        assert_eq!(changed, "vless://test@example.org:443?security=reality&type=tcp&fp=chrome#Test");
        assert_eq!(effective_link(&changed, Firefox), link);
        let tls = "vless://test@example.org:443?security=tls&fp=firefox";
        assert_eq!(effective_link(tls, Chrome), tls);
    }

    /// pcs и vcn разбирает плагин VPN: ядро должно донести ссылку до него без изменений (#413).
    #[test]
    fn subscription_keeps_certificate_parameters_of_a_link() {
        use crate::settings::SubscriptionFingerprint::Chrome;
        let link = "vless://00112233-4455-6677-8899-aabbccddeeff@vpn1.example.org:443?security=tls&sni=a.example.org&pcs=AB:CD:EF&vcn=b.example.org,c.example.org#Berlin";
        for body in [link.to_string(), STANDARD.encode(link)] {
            assert_eq!(parse_body(body.as_bytes()).unwrap().links, [link]);
        }
        assert_eq!(effective_link(link, Chrome), link);
    }

    #[test]
    fn parses_plain_and_base64_subscriptions_with_dedup_and_other_schemes() {
        let plain = "\
# comment
vless://11111111-1111-1111-1111-111111111111@nl.example.org:443?type=tcp&security=reality&sni=google.com#NL%201
vmess://eyJhZGQiOiIxIn0=
VLESS://11111111-1111-1111-1111-111111111111@nl.example.org:443?type=tcp&security=reality&sni=google.com#NL%201
trojan://pass@de.example.org:443
vless://22222222-2222-2222-2222-222222222222@fi.example.org:8443?type=ws&security=tls#FI%20WS
";
        let parsed = parse_body(plain.as_bytes()).unwrap();
        assert_eq!(parsed.links.len(), 2);
        assert_eq!(parsed.skipped_other, 2);
        assert!(parsed.links[0].starts_with("vless://"));
        assert!(parsed.links[1].contains("fi.example.org"));

        let b64_std = STANDARD.encode(plain.as_bytes());
        assert_eq!(parse_body(b64_std.as_bytes()).unwrap(), parsed);

        let b64_url = URL_SAFE_NO_PAD.encode(plain.as_bytes());
        assert_eq!(parse_body(b64_url.as_bytes()).unwrap(), parsed);
    }

    #[test]
    fn rejects_empty_or_vless_less_subscriptions() {
        assert!(parse_body(b"   ").is_err());
        let only_other = STANDARD_NO_PAD.encode(b"trojan://abc@example.org:443\nss://xyz@example.org:443");
        let err = parse_body(only_other.as_bytes()).unwrap_err();
        assert!(err.contains("2"));
    }

    #[test]
    fn validates_and_masks_urls_without_leaking_tokens() {
        assert!(validate_sub_url("file:///etc/passwd").is_err());
        assert!(validate_sub_url("not-a-url").is_err());
        assert!(validate_sub_url("https://sub.example.org/sub/secret-token-123456").is_ok());
        let masked = mask_sub_url("https://sub.example.org/sub/secret-token-123456");
        assert!(masked.starts_with("sub.example.org/"));
        assert!(!masked.contains("secret-token"));
        assert!(masked.ends_with("3456"));
        assert_eq!(
            decode_profile_title(&format!("base64:{}", STANDARD.encode("Мой VPN".as_bytes()))),
            Some("Мой VPN".into())
        );
    }

    #[tokio::test]
    async fn fetches_and_parses_subscription_from_http_server() {
        use axum::{Router, http::HeaderMap, routing::get};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let body = STANDARD.encode(
            b"vless://00112233-4455-6677-8899-aabbccddeeff@vpn1.example.org:443?type=tcp&security=tls#Berlin\n\
              vless://00112233-4455-6677-8899-aabbccddeeff@vpn2.example.org:8443?type=ws&security=tls#Finland\n",
        );
        let saw_hwid = Arc::new(AtomicBool::new(false));
        let saw_hwid_srv = saw_hwid.clone();
        let app = Router::new().route(
            "/sub/tok",
            get(move |req_headers: HeaderMap| {
                let body = body.clone();
                let saw_hwid_srv = saw_hwid_srv.clone();
                async move {
                    if req_headers.contains_key("x-hwid") {
                        saw_hwid_srv.store(true, Ordering::SeqCst);
                    }
                    let mut h = HeaderMap::new();
                    h.insert(
                        "profile-title",
                        format!("base64:{}", STANDARD.encode("FastVPN".as_bytes()))
                            .parse()
                            .unwrap(),
                    );
                    (h, body)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let dir = std::env::temp_dir().join(format!("jarvis-sub-fetch-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let proxy = crate::vpn::Proxy::new(store);

        let (def_name, title, parsed) =
            fetch_subscription(&format!("http://{addr}/sub/tok"), &proxy, None)
                .await
                .unwrap();
        assert_eq!(def_name, "127.0.0.1");
        assert_eq!(title.as_deref(), Some("FastVPN"));
        assert_eq!(parsed.links.len(), 2);
        assert!(!saw_hwid.load(Ordering::SeqCst));

        srv.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Большие подписки весят больше 512 КБ: нужные узлы среди них должны доехать.
    #[tokio::test]
    async fn big_subscription_loads_and_a_huge_one_is_refused() {
        async fn load(filler: usize) -> Result<ParsedSubscription, String> {
            let mut body = "vmess://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n".repeat(filler / 64);
            body.push_str("vless://11111111-1111-4111-8111-111111111111@example.com:443?security=tls#Big\n");
            let app = axum::Router::new().route("/sub", axum::routing::get(move || async move { body }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
            let url = reqwest::Url::parse(&format!("http://{addr}/sub")).unwrap();
            let result = fetch_as_clients(None, &url, None).await.map(|(_, parsed)| parsed).map_err(|(_, e)| e);
            srv.abort();
            result
        }
        assert_eq!(load(3 * 1024 * 1024).await.unwrap().links.len(), 1);
        let error = load(5 * 1024 * 1024).await.unwrap_err();
        assert!(error.contains("4 МБ"), "{error}");
    }

    #[tokio::test]
    async fn refused_subscription_tells_about_the_device_id() {
        use axum::{Router, http::{HeaderMap, StatusCode}, routing::get};
        let body = "vless://00112233-4455-6677-8899-aabbccddeeff@vpn1.example.org:443?type=tcp&security=tls#Berlin\n";
        // Remnawave с ограничением устройств: без HWID отвечает 404
        let app = Router::new()
            .route("/sub/limited", get(move |h: HeaderMap| async move {
                if h.contains_key("x-hwid") { (StatusCode::OK, body.to_string()) } else { (StatusCode::NOT_FOUND, String::new()) }
            }))
            .route("/sub/full", get(|| async { (StatusCode::NOT_FOUND, String::new()) }))
            .route("/sub/broken", get(|| async { (StatusCode::OK, "<html>".to_string()) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let dir = std::env::temp_dir().join(format!("jarvis-sub-hwid-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let proxy = crate::vpn::Proxy::new(crate::settings::Store::open(dir.join("settings.json")).unwrap());
        let headers = device_headers("key");
        let url = |path: &str| format!("http://{addr}/sub/{path}");

        let err = fetch_subscription(&url("limited"), &proxy, None).await.unwrap_err();
        assert!(err.contains("404") && err.contains("«Отправлять HWID устройства»"), "{err}");
        assert_eq!(fetch_subscription(&url("limited"), &proxy, Some(&headers)).await.unwrap().2.links.len(), 1);
        let err = fetch_subscription(&url("full"), &proxy, Some(&headers)).await.unwrap_err();
        assert!(err.contains("список устройств") && !err.contains("включите"), "{err}");
        let err = fetch_subscription(&url("broken"), &proxy, None).await.unwrap_err();
        assert!(!err.contains("HWID"), "{err}");
        srv.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn retries_subscription_as_known_client_after_403() {
        use axum::{
            Router,
            http::{HeaderMap, StatusCode},
            routing::get,
        };
        let body = "vless://00112233-4455-6677-8899-aabbccddeeff@vpn1.example.org:443?type=tcp&security=tls#Berlin\n";
        let app = Router::new().route(
            "/sub/ua",
            get(move |h: HeaderMap| async move {
                let ua = h.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
                if ua.starts_with("v2rayNG/") {
                    (StatusCode::OK, body.to_string())
                } else {
                    (StatusCode::FORBIDDEN, "forbidden".to_string())
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let dir = std::env::temp_dir().join(format!("jarvis-sub-ua-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let proxy = crate::vpn::Proxy::new(crate::settings::Store::open(dir.join("settings.json")).unwrap());

        let (_, _, parsed) = fetch_subscription(&format!("http://{addr}/sub/ua"), &proxy, None)
            .await
            .unwrap();
        assert_eq!(parsed.links.len(), 1);
        let err = fetch_subscription(&format!("http://{addr}/nope"), &proxy, None)
            .await
            .unwrap_err();
        assert!(err.contains("ответил 404") && err.contains("v2rayNG"), "{err}");

        srv.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    const STUB: &str = "vless://00000000-0000-0000-0000-000000000000@0.0.0.0:1?encryption=none&type=tcp&security=none#%D0%9F%D1%80%D0%B8%D0%BB%D0%BE%D0%B6%D0%B5%D0%BD%D0%B8%D0%B5%20%D0%BD%D0%B5%20%D0%BF%D0%BE%D0%B4%D0%B4%D0%B5%D1%80%D0%B6%D0%B8%D0%B2%D0%B0%D0%B5%D1%82%D1%81%D1%8F";
    const REAL: &str = "vless://00112233-4455-6677-8899-aabbccddeeff@vpn1.example.org:443?type=tcp&security=tls#Berlin";

    #[test]
    fn stub_list_needs_every_node_to_lead_nowhere() {
        let list = |links: &[&str]| ParsedSubscription {
            links: links.iter().map(|link| link.to_string()).collect(),
            skipped_other: 0,
        };
        assert!(is_stub_list(&list(&[STUB])));
        assert!(is_stub_list(&list(&[
            "vless://00112233-4455-6677-8899-aabbccddeeff@127.0.0.1:443?security=none#Срок",
            "vless://00112233-4455-6677-8899-aabbccddeeff@[::1]:443#Трафик",
            "vless://00112233-4455-6677-8899-aabbccddeeff@localhost:443#A",
            "vless://00112233-4455-6677-8899-aabbccddeeff@vpn1.example.org:0#B",
            "vless://00000000000000000000000000000000@vpn1.example.org:443#C",
        ])));
        // Строки со сроком и трафиком среди настоящих узлов — обычная подписка.
        assert!(!is_stub_list(&list(&[STUB, REAL])));
        assert!(!is_stub_list(&list(&[REAL])));
        assert!(!is_stub_list(&list(&[])));
        // Реальный локальный туннель (TLS/Reality с живым UUID и портом) — не заглушка.
        assert!(!is_stub_list(&list(&[
            "vless://9b8c7d6e-5f4a-4b3c-8d2e-1f0a9b8c7d6e@127.0.0.1:443?security=reality&sni=example.org#LocalTunnel"
        ])));
    }

    #[tokio::test]
    async fn placeholder_list_counts_as_refusal_and_shows_the_providers_text() {
        use axum::{Router, http::HeaderMap, routing::get};
        let app = Router::new()
            // Как Remnawave для незнакомого приложения: настоящие узлы только v2rayNG.
            .route("/sub/app", get(|h: HeaderMap| async move {
                let ua = h.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
                if ua.starts_with("v2rayNG/") { REAL.to_string() } else { STUB.to_string() }
            }))
            .route("/sub/hwid", get(|h: HeaderMap| async move {
                if h.contains_key("x-hwid") { REAL.to_string() } else { STUB.to_string() }
            }))
            .route("/sub/stub", get(|| async { STUB.to_string() }))
            .route("/sub/other", get(|h: HeaderMap| async move {
                let ua = h.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
                if ua.starts_with("v2rayNG/") { "trojan://p@vpn1.example.org:443#A".to_string() } else { STUB.to_string() }
            }))
            .route("/sub/expired", get(|| async {
                "vless://00000000-0000-0000-0000-000000000000@0.0.0.0:1#%D0%9F%D0%BE%D0%B4%D0%BF%D0%B8%D1%81%D0%BA%D0%B0%20%D0%B8%D1%81%D1%82%D0%B5%D0%BA%D0%BB%D0%B0".to_string()
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let dir = std::env::temp_dir().join(format!("jarvis-sub-stub-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let proxy = crate::vpn::Proxy::new(crate::settings::Store::open(dir.join("settings.json")).unwrap());
        let headers = device_headers("key");
        let url = |path: &str| format!("http://{addr}/sub/{path}");

        let (_, _, parsed) = fetch_subscription(&url("app"), &proxy, None).await.unwrap();
        assert_eq!(parsed.links, vec![REAL.to_string()]);
        let err = fetch_subscription(&url("hwid"), &proxy, None).await.unwrap_err();
        assert!(err.contains("«Приложение не поддерживается»") && err.contains("включите «Отправлять HWID устройства»"), "{err}");
        assert_eq!(fetch_subscription(&url("hwid"), &proxy, Some(&headers)).await.unwrap().2.links.len(), 1);
        let err = fetch_subscription(&url("stub"), &proxy, Some(&headers)).await.unwrap_err();
        assert!(err.contains("список устройств") && !err.contains("включите"), "{err}");
        // Текст провайдера о сроке: HWID тут ни при чём.
        let err = fetch_subscription(&url("expired"), &proxy, None).await.unwrap_err();
        assert!(err.contains("«Подписка истекла»") && !err.contains("HWID"), "{err}");
        // Одному приложению — заглушка, другому — точная причина: показываем её, а не совет про HWID.
        let err = fetch_subscription(&url("other"), &proxy, None).await.unwrap_err();
        assert!(err.contains("другие протоколы") && !err.contains("заглушк"), "{err}");
        // Лимит устройств — это про HWID, а не про оплату.
        assert!(stub_refusal("Превышен лимит устройств", true).contains("список устройств"));
        assert!(stub_refusal("Device limit reached", false).contains("HWID"));
        assert!(!stub_refusal("Лимит трафика исчерпан", false).contains("HWID"));
        srv.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_client_rejections_trigger_agent_retry() {
        assert!(rejected_client("сервер подписки ответил 403"));
        assert!(rejected_client("сервер подписки ответил 404"));
        assert!(!rejected_client("сервер подписки ответил 500"));
        assert!(!rejected_client("connection refused"));
    }

    #[tokio::test]
    async fn fetches_subscription_with_hwid_headers_when_enabled() {
        use axum::{Router, http::HeaderMap, routing::get};
        use std::sync::{Arc, Mutex};
        let body = STANDARD.encode(
            b"vless://00112233-4455-6677-8899-aabbccddeeff@vpn1.example.org:443?type=tcp&security=tls#Node1\n",
        );
        let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let captured_srv = captured.clone();
        let app = Router::new().route(
            "/sub/hwid",
            get(move |req_headers: HeaderMap| {
                let body = body.clone();
                let captured_srv = captured_srv.clone();
                async move {
                    let mut got = captured_srv.lock().unwrap();
                    for name in ["x-hwid", "x-device-os", "x-ver-os", "x-device-model", "x-app-version"] {
                        if let Some(val) = req_headers.get(name).and_then(|v| v.to_str().ok()) {
                            got.push((name.to_string(), val.to_string()));
                        }
                    }
                    body
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let dir = std::env::temp_dir().join(format!("jarvis-sub-hwid-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let proxy = crate::vpn::Proxy::new(store);
        let headers = SubHeaders {
            hwid: compute_hwid("unit-test-seed"),
            device_os: "Linux".into(),
            ver_os: "5.15.0".into(),
            device_model: "Yandex Station Midi".into(),
            app_version: "0.10.27".into(),
        };

        let (_, _, parsed) =
            fetch_subscription(&format!("http://{addr}/sub/hwid"), &proxy, Some(&headers))
                .await
                .unwrap();
        assert_eq!(parsed.links.len(), 1);
        let got = captured.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![
                ("x-hwid".into(), headers.hwid),
                ("x-device-os".into(), "Linux".into()),
                ("x-ver-os".into(), "5.15.0".into()),
                ("x-device-model".into(), "Yandex Station Midi".into()),
                ("x-app-version".into(), "0.10.27".into()),
            ]
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hwid_is_deterministic_hashed_and_device_models_are_ascii() {
        let a = compute_hwid("raw-serial-12345");
        let b = compute_hwid("  raw-serial-12345 \n");
        let c = compute_hwid("other-serial");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|ch| matches!(ch, '0'..='9' | 'a'..='f')));
        assert!(!a.contains("raw-serial-12345"));

        for id in [
            "mini3pro", "mini3", "midi", "station3", "lite2", "street", "fiero",
            "mini2", "station2", "max", "station1", "hub", "lite", "mini1", "jbl", "unknown",
        ] {
            let model = ascii_device_model(id);
            assert!(!model.is_empty());
            assert!(model.chars().all(|ch| ch.is_ascii() && !ch.is_control()));
        }
    }

    #[test]
    fn parses_xray_json_balancers_hysteria2_and_singbox_json() {
        let pbk = URL_SAFE_NO_PAD.encode([3u8; 32]);
        let xray = json!([
            {
                "remarks": "EU Auto",
                "routing": {
                    "balancers": [{
                        "tag": "balancer_group",
                        "selector": ["proxy"],
                        "strategy": {"type": "leastLoad"},
                        "fallbackTag": "bridge"
                    }]
                },
                "outbounds": [
                    {"tag": "direct", "protocol": "freedom"},
                    {
                        "tag": "proxy-1",
                        "protocol": "vless",
                        "settings": {"vnext": [{"address": "a.example.org", "port": 443, "users": [{"id": "11111111-1111-4111-8111-111111111111", "flow": "xtls-rprx-vision"}]}]},
                        "streamSettings": {"network": "tcp", "security": "reality", "realitySettings": {"serverName": "cover.example.org", "publicKey": pbk, "fingerprint": "firefox"}}
                    },
                    {
                        "tag": "proxy-2",
                        "protocol": "hysteria",
                        "settings": {"address": "b.example.org", "port": 30443, "version": 2},
                        "streamSettings": {
                            "network": "hysteria",
                            "security": "tls",
                            "hysteriaSettings": {"version": 2, "auth": "hy-pw"},
                            "tlsSettings": {"serverName": "cover.example.org", "alpn": ["h3"]},
                            "finalmask": {"udp": [{"type": "salamander", "settings": {"password": "sal"}}]}
                        }
                    },
                    {
                        "tag": "proxy-stub",
                        "protocol": "vless",
                        "settings": {"vnext": [{"address": "127.0.0.1", "port": 443, "users": [{"id": "22222222-2222-4222-8222-222222222222"}]}]},
                        "streamSettings": {"network": "tcp", "security": "reality", "realitySettings": {"serverName": "s.example.org", "publicKey": pbk}}
                    },
                    {
                        "tag": "bridge",
                        "protocol": "vless",
                        "settings": {"vnext": [{"address": "c.example.org", "port": 8443, "users": [{"id": "33333333-3333-4333-8333-333333333333"}]}]},
                        "streamSettings": {"network": "xhttp", "security": "reality", "xhttpSettings": {"mode": "auto", "host": "c.example.org"}, "realitySettings": {"serverName": "c.example.org", "publicKey": pbk}}
                    }
                ]
            },
            {
                "remarks": "Single Hy2",
                "outbounds": [
                    {
                        "tag": "proxy",
                        "protocol": "hysteria",
                        "settings": {"address": "d.example.org", "port": 443, "version": 2},
                        "streamSettings": {"network": "hysteria", "security": "tls", "hysteriaSettings": {"version": 2, "auth": "pw2"}, "tlsSettings": {"serverName": "d.example.org"}}
                    }
                ]
            }
        ]);
        let parsed = parse_body(xray.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.links.len(), 2);
        let bal: Value = serde_json::from_str(&parsed.links[0]).unwrap();
        assert_eq!(bal["type"], "balancer");
        assert_eq!(bal["name"], "EU Auto");
        assert_eq!(bal["primary"].as_array().unwrap().len(), 2);
        assert_eq!(bal["fallback"].as_array().unwrap().len(), 1);
        assert!(parsed.links[0].contains("obfs=salamander"));
        assert!(parsed.links[1].starts_with("hysteria2://"));

        // effective_link updates fp inside balancer candidates too.
        let rewritten = effective_link(&parsed.links[0], crate::settings::SubscriptionFingerprint::Chrome);
        assert!(rewritten.contains("fp=chrome"));

        // vless_view never leaks passwords or candidate hosts for balancers.
        let view = crate::web::state::vless_view(&parsed.links[0]);
        assert_eq!(view["network"], "balancer");
        assert_eq!(view["candidates"], 3);
        assert!(!view.to_string().contains("hy-pw"));
        assert!(!view.to_string().contains("a.example.org"));

        let hy_view = crate::web::state::vless_view(&parsed.links[1]);
        assert_eq!(hy_view["network"], "hysteria2");
        assert_eq!(hy_view["host"], "d.example.org");
        assert!(!hy_view.to_string().contains("pw2"));

        // Sing-box JSON with urltest
        let singbox = json!({
            "outbounds": [
                {"type": "urltest", "tag": "Auto", "outbounds": ["n1", "n2"]},
                {"type": "vless", "tag": "n1", "server": "sb1.example.org", "server_port": 443, "uuid": "11111111-1111-4111-8111-111111111111", "tls": {"enabled": true, "server_name": "sb1.example.org"}},
                {"type": "hysteria2", "tag": "n2", "server": "sb2.example.org", "server_port": 443, "password": "pw", "tls": {"server_name": "sb2.example.org"}}
            ]
        });
        let sb_parsed = parse_body(singbox.to_string().as_bytes()).unwrap();
        assert_eq!(sb_parsed.links.len(), 3);
        assert!(sb_parsed.links[0].starts_with('{'));
    }

    #[tokio::test]
    async fn upgrades_partial_stub_response_to_happ_json_balancers() {
        use axum::{Router, http::HeaderMap, routing::get};
        let uri_with_stub = "ss://stub@127.0.0.1:1234#Auto\nvless://11111111-1111-4111-8111-111111111111@127.0.0.1:443?security=reality&sni=a.example.org#Stub\nvless://22222222-2222-4222-8222-222222222222@real.example.org:443?security=tls#Real\n";
        let happ_json = json!([{
            "remarks": "RealGroup",
            "outbounds": [
                {"tag": "proxy-1", "protocol": "hysteria", "settings": {"address": "h1.example.org", "port": 443, "version": 2}, "streamSettings": {"network": "hysteria", "security": "tls", "hysteriaSettings": {"version": 2, "auth": "a1"}, "tlsSettings": {"serverName": "h1.example.org"}}},
                {"tag": "proxy-2", "protocol": "hysteria", "settings": {"address": "h2.example.org", "port": 443, "version": 2}, "streamSettings": {"network": "hysteria", "security": "tls", "hysteriaSettings": {"version": 2, "auth": "a2"}, "tlsSettings": {"serverName": "h2.example.org"}}}
            ]
        }]).to_string();
        let app = Router::new().route(
            "/sub",
            get(move |h: HeaderMap| {
                let happ_json = happ_json.clone();
                async move {
                    let ua = h.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
                    if ua.starts_with("Happ/") {
                        happ_json
                    } else {
                        uri_with_stub.to_string()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let dir = std::env::temp_dir().join(format!("jarvis-sub-upgrade-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let proxy = crate::vpn::Proxy::new(crate::settings::Store::open(dir.join("settings.json")).unwrap());
        let (_, _, parsed) = fetch_subscription(&format!("http://{addr}/sub"), &proxy, None)
            .await
            .unwrap();
        assert_eq!(parsed.links.len(), 1);
        assert!(parsed.links[0].contains("\"type\":\"balancer\""));
        srv.abort();
        let _ = std::fs::remove_dir_all(dir);
    }
}
