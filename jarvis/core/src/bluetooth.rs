//! Управление Bluetooth на колонке поверх BlueZ (D-Bus), `bluealsad`/`bluealsa` и `bluealsa-aplay`.
//! Поддерживает два режима:
//! - `sink` (Колонка): телефон или компьютер подключается к колонке;
//! - `source` (Гарнитура / модем): колонка подключается к наушникам/гарнитуре с выбором маршрутизации
//!   микрофона, голоса, музыки и системных звуков и без принудительного HFP, если микрофон выключен.

use crate::settings::{BtSavedDevice, Settings};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::collections::HashMap;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

pub(crate) mod media;
mod adapter;
pub(crate) mod mix;
pub(crate) use adapter::{asks_status, status_reply};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioRole {
    Voice,
    SystemSound,
    /// Короткий щелчок поверх музыки: приглушать её ради него не надо.
    Cue,
    Music,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BlueAlsaKind {
    BlueAlsaD,
    #[default]
    BlueAlsaLegacy,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BtRoutes {
    pub mic: bool,
    pub voice: bool,
    pub music: bool,
    pub sounds: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceInfo {
    pub mac: String,
    pub name: String,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub rssi: Option<i64>,
    pub icon: String,
    #[serde(default)]
    pub a2dp_sink: bool,
    pub auto_connect: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BtStatus {
    pub supported: bool,
    pub powered: bool,
    pub discoverable: bool,
    pub pairable: bool,
    pub alias: String,
    pub connected: Vec<String>,
    #[serde(default)]
    pub connections_known: bool,
    #[serde(default)]
    pub idle_timeout_s: u64,
    #[serde(default)]
    pub sync_volume: bool,
    pub mode: String,
    pub codec_quality: String,
    pub auto_connect: bool,
    pub active_mac: String,
    pub active_codec: String,
    pub active_profile: String,
    pub mic_active: bool,
    pub supports_xq: bool,
    pub scanning: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub connecting_mac: String,
    pub routes: BtRoutes,
    pub devices: Vec<DeviceInfo>,
    pub saved: Vec<BtSavedDevice>,
}

/// Подключённая в режиме `source` Bluetooth-колонка/наушники с готовым A2DP для `OutputPicker`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputTarget {
    pub mac: String,
    pub name: String,
    pub icon: String,
    pub codec: String,
    pub active: bool,
}

/// Сохранённое, но сейчас не подключённое по A2DP Bluetooth-устройство для `OutputPicker`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedOutput {
    pub mac: String,
    pub name: String,
    pub auto_connect: bool,
}

/// Снимок состояния Bluetooth для селектора `OutputPicker` (без D-Bus запросов).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputPickerState {
    pub mode: String,
    pub active: Option<OutputTarget>,
    pub saved: Vec<SavedOutput>,
}

#[derive(Clone, Debug)]
struct BtRuntime {
    mode: String,
    codec_quality: String,
    auto_connect: bool,
    active_mac: String,
    saved: Vec<BtSavedDevice>,
    route_mic: bool,
    route_voice: bool,
    route_music: bool,
    route_sounds: bool,
    connected_mac: Option<String>,
    connected_codec: String,
    connected_name: String,
    connected_icon: String,
    has_a2dp_pcm: bool,
    has_sco_pcm: bool,
    mic_active: bool,
    bluealsa_kind: BlueAlsaKind,
    last_scan: Vec<DeviceInfo>,
    last_scan_at: Option<Instant>,
}

impl Default for BtRuntime {
    fn default() -> Self {
        Self {
            mode: "sink".into(),
            codec_quality: "auto".into(),
            auto_connect: true,
            active_mac: String::new(),
            saved: Vec::new(),
            route_mic: false,
            route_voice: true,
            route_music: true,
            route_sounds: true,
            connected_mac: None,
            connected_codec: String::new(),
            connected_name: String::new(),
            connected_icon: String::new(),
            has_a2dp_pcm: false,
            has_sco_pcm: false,
            mic_active: false,
            bluealsa_kind: BlueAlsaKind::BlueAlsaLegacy,
            last_scan: Vec::new(),
            last_scan_at: None,
        }
    }
}

static RUNTIME: LazyLock<RwLock<BtRuntime>> = LazyLock::new(|| RwLock::new(BtRuntime::default()));
static SCAN_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static MODE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
#[cfg(unix)]
static CONNECT_LOCK: Mutex<()> = Mutex::new(());
static SCANNING: AtomicBool = AtomicBool::new(false);
static CONNECTING_MAC: LazyLock<Mutex<String>> = LazyLock::new(|| Mutex::new(String::new()));

#[cfg(any(unix, test))]
fn needs_classic_rediscovery(dev: Option<&DeviceInfo>) -> bool {
    dev.is_none_or(|d| !d.paired && !d.a2dp_sink && !d.icon.starts_with("audio"))
}

fn is_mac_like(raw: &str, mac: &str) -> bool {
    normalize_mac(raw).is_some_and(|norm| norm == mac)
}

fn is_audio_uuid(uuid: &str) -> bool {
    let lower = uuid.trim().to_ascii_lowercase();
    ["0000110a", "0000110b", "00001108", "0000111e", "0000110d", "0000110e"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn is_audio_class(class: u32) -> bool {
    (class & 0x1f00) == 0x0400
}

fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                while let Some(&nc) = chars.peek() {
                    chars.next();
                    if ('@'..='~').contains(&nc) {
                        break;
                    }
                }
            }
            continue;
        }
        if matches!(c, '\x01' | '\x02' | '\r') {
            continue;
        }
        out.push(c);
    }
    out
}

pub fn parse_bluetoothctl_scan(raw: &str) -> Vec<DeviceInfo> {
    struct Entry {
        info: DeviceInfo,
        real_name: bool,
        audio: bool,
    }
    let clean = strip_ansi(raw);
    let mut order: Vec<String> = Vec::new();
    let mut map: std::collections::HashMap<String, Entry> = std::collections::HashMap::new();

    for line in clean.lines() {
        let trimmed = line.trim();
        let Some(dev_pos) = trimmed.find("Device ") else { continue };
        let after = trimmed[dev_pos + 7..].trim_start();
        let (mac_tok, tail_raw) = after.split_once(' ').unwrap_or((after, ""));
        let Some(mac) = normalize_mac(mac_tok) else { continue };
        let tail = tail_raw.trim();
        if !map.contains_key(&mac) {
            order.push(mac.clone());
            map.insert(
                mac.clone(),
                Entry {
                    info: DeviceInfo {
                        mac: mac.clone(),
                        name: mac.clone(),
                        ..Default::default()
                    },
                    real_name: false,
                    audio: false,
                },
            );
        }
        let entry = map.get_mut(&mac).unwrap();
        if tail.is_empty() {
            continue;
        }
        if let Some(v) = tail.strip_prefix("Name:").map(str::trim) {
            if !v.is_empty() && !is_mac_like(v, &mac) {
                entry.info.name = v.to_string();
                entry.real_name = true;
            }
        } else if let Some(v) = tail.strip_prefix("Alias:").map(str::trim) {
            if !entry.real_name && !v.is_empty() && !is_mac_like(v, &mac) {
                entry.info.name = v.to_string();
            }
        } else if let Some(v) = tail.strip_prefix("Icon:").map(str::trim) {
            if !v.is_empty() {
                entry.info.icon = v.to_string();
                if v.contains("audio") || v.contains("headset") || v.contains("headphone") {
                    entry.audio = true;
                }
            }
        } else if let Some(v) = tail.strip_prefix("Paired:").map(str::trim) {
            entry.info.paired = v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("true");
        } else if let Some(v) = tail.strip_prefix("Trusted:").map(str::trim) {
            entry.info.trusted = v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("true");
        } else if let Some(v) = tail.strip_prefix("Connected:").map(str::trim) {
            entry.info.connected = v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("true");
        } else if let Some(v) = tail.strip_prefix("RSSI:").map(str::trim) {
            let parsed = v
                .rfind('(')
                .and_then(|s| v[s + 1..].strip_suffix(')'))
                .or(Some(v))
                .and_then(|s| s.trim().parse::<i64>().ok());
            if let Some(rssi) = parsed.filter(|r| (-127..=20).contains(r)) {
                entry.info.rssi = Some(rssi);
            }
        } else if let Some(v) = tail.strip_prefix("Class:").map(str::trim) {
            let hex_tok = v.split_whitespace().next().unwrap_or("");
            if let Ok(cls) = u32::from_str_radix(hex_tok.trim_start_matches("0x").trim_start_matches("0X"), 16)
                && is_audio_class(cls)
            {
                entry.audio = true;
                if entry.info.icon.is_empty() {
                    entry.info.icon = "audio-headset".into();
                }
            }
        } else if let Some(v) = tail.strip_prefix("UUIDs:").map(str::trim) {
            if is_audio_uuid(v) {
                entry.info.a2dp_sink |= v.to_ascii_lowercase().starts_with("0000110b");
                entry.audio = true;
                if entry.info.icon.is_empty() {
                    entry.info.icon = "audio-headset".into();
                }
            }
        } else if !trimmed.starts_with("[CHG]")
            && !trimmed.starts_with("[DEL]")
            && !is_mac_like(tail, &mac)
            && (!entry.real_name || is_mac_like(&entry.info.name, &mac))
        {
            entry.info.name = tail.to_string();
            entry.real_name = true;
        }
    }

    let mut out = Vec::new();
    for mac in order {
        let Some(entry) = map.remove(&mac) else { continue };
        let keep = entry.info.paired
            || entry.info.connected
            || entry.info.trusted
            || entry.audio
            || !entry.info.icon.is_empty()
            || !is_mac_like(&entry.info.name, &entry.info.mac);
        if keep {
            out.push(entry.info);
        }
    }
    out
}

pub fn parse_hcitool_scan(raw: &str) -> Vec<DeviceInfo> {
    let mut out: Vec<DeviceInfo> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("Scanning ...") || trimmed.starts_with("Scanning") {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(mac_raw) = parts.next() else { continue };
        let Some(mac) = normalize_mac(mac_raw) else { continue };
        let tail = parts.next().unwrap_or("").trim();
        let name = if tail.is_empty() || tail.eq_ignore_ascii_case("n/a") || is_mac_like(tail, &mac) {
            mac.clone()
        } else {
            tail.to_string()
        };
        if let Some(existing) = out.iter_mut().find(|d| d.mac == mac) {
            if is_mac_like(&existing.name, &mac) && !is_mac_like(&name, &mac) {
                existing.name = name;
            }
        } else {
            out.push(DeviceInfo {
                mac,
                name,
                ..Default::default()
            });
        }
    }
    out
}

fn merge_device_lists(base: &mut Vec<DeviceInfo>, extra: Vec<DeviceInfo>, from_cache: bool) {
    for mut item in extra {
        let Some(mac) = normalize_mac(&item.mac) else { continue };
        item.mac = mac.clone();
        if let Some(existing) = base.iter_mut().find(|d| d.mac == mac) {
            if is_mac_like(&existing.name, &mac) && !is_mac_like(&item.name, &mac) && !item.name.trim().is_empty() {
                existing.name = item.name;
            }
            existing.a2dp_sink |= item.a2dp_sink;
            if existing.icon.is_empty() && !item.icon.is_empty() {
                existing.icon = item.icon;
            }
            if existing.rssi.is_none() && item.rssi.is_some() {
                existing.rssi = item.rssi;
            }
            if !from_cache {
                existing.paired |= item.paired;
                existing.trusted |= item.trusted;
                existing.connected |= item.connected;
            }
        } else {
            if from_cache {
                item.connected = false;
                item.paired = false;
                item.trusted = false;
            }
            if item.name.trim().is_empty() {
                item.name = mac;
            }
            base.push(item);
        }
    }
}

pub fn detect_bluealsa_kind() -> BlueAlsaKind {
    #[cfg(unix)]
    if std::path::Path::new("/usr/bin/bluealsad").exists() {
        return BlueAlsaKind::BlueAlsaD;
    }
    BlueAlsaKind::BlueAlsaLegacy
}

pub fn normalize_mac(raw: &str) -> Option<String> {
    let up = raw.trim().to_ascii_uppercase().replace(['_', '-'], ":");
    let parts: Vec<&str> = up.split(':').collect();
    if parts.len() != 6 || parts.iter().any(|p| p.len() != 2 || !p.bytes().all(|b| b.is_ascii_hexdigit())) {
        return None;
    }
    Some(parts.join(":"))
}

pub fn quality_fallback_chain(kind: BlueAlsaKind, quality: &str) -> Vec<&'static str> {
    match kind {
        BlueAlsaKind::BlueAlsaD => match quality.trim().to_ascii_lowercase().as_str() {
            "auto" | "xq+" | "" => vec!["xq+", "xq", "high"],
            "xq" => vec!["xq", "high"],
            "medium" => vec!["medium", "high"],
            _ => vec!["high"],
        },
        BlueAlsaKind::BlueAlsaLegacy => match quality.trim().to_ascii_lowercase().as_str() {
            "medium" => vec!["medium", "high"],
            _ => vec!["high"],
        },
    }
}

pub fn bluealsa_args(kind: BlueAlsaKind, mode: &str, quality: &str, with_mic: bool) -> Vec<String> {
    let mut args = Vec::new();
    if mode != "source" {
        args.extend(["-p".into(), "a2dp-sink".into()]);
        if kind == BlueAlsaKind::BlueAlsaLegacy {
            // Retain existing Lite multi-profile sink default cleanly
            args.extend(["-p".into(), "a2dp-source".into(), "-p".into(), "hfp-ag".into()]);
        }
        args.push("--sbc-quality=high".into());
        if kind == BlueAlsaKind::BlueAlsaD {
            args.push("-S".into());
        }
        return args;
    }

    args.extend(["-p".into(), "a2dp-source".into()]);
    // CRITICAL: Keep headset out of HFP/HSP call mode unless headset mic routing is explicitly ON.
    if with_mic {
        args.extend(["-p".into(), "hfp-ag".into()]);
        if kind == BlueAlsaKind::BlueAlsaD {
            args.extend(["-p".into(), "hsp-ag".into()]);
        }
    }
    let q = quality_fallback_chain(kind, quality)
        .into_iter()
        .next()
        .unwrap_or("high");
    args.push(format!("--sbc-quality={q}"));
    if kind == BlueAlsaKind::BlueAlsaD {
        args.push("-S".into());
    }
    args
}

pub fn sync_settings(s: &Settings) {
    let kind = detect_bluealsa_kind();
    let mut rt = RUNTIME.write().unwrap();
    let quality = if s.bt_codec_quality.is_empty() { "auto" } else { &s.bt_codec_quality };
    if s.bt_mode != "source" || s.bt_route_mic != rt.route_mic || quality != rt.codec_quality {
        rt.set_output(None);
    }
    rt.mode = if s.bt_mode == "source" { "source".into() } else { "sink".into() };
    rt.codec_quality = quality.to_owned();
    rt.auto_connect = s.bt_auto_connect;
    rt.active_mac = normalize_mac(&s.bt_active_mac).unwrap_or_default();
    rt.saved = s.bt_devices.clone();
    rt.route_mic = s.bt_route_mic;
    rt.route_voice = s.bt_route_voice;
    rt.route_music = s.bt_route_music;
    rt.route_sounds = s.bt_route_sounds;
    rt.bluealsa_kind = kind;
}

fn output_pcm_from(rt: &BtRuntime, role: AudioRole) -> Option<String> {
    if rt.mode != "source" {
        return None;
    }
    let mac = rt.connected_mac.as_deref()?;
    let enabled = match role {
        AudioRole::Voice => rt.route_voice,
        AudioRole::SystemSound | AudioRole::Cue => rt.route_sounds,
        AudioRole::Music => rt.route_music,
    };
    if !enabled {
        return None;
    }
    let profile = if role != AudioRole::Music
        && rt.has_sco_pcm
        && (rt.mic_active || !rt.has_a2dp_pcm)
    {
        "sco"
    } else if rt.has_a2dp_pcm {
        "a2dp"
    } else {
        return None;
    };
    Some(format!("bluealsa:DEV={mac},PROFILE={profile}"))
}

/// Имя ALSA-устройства Bluetooth для заданной роли звука (если режим гарнитуры активен и переключатель включён).
pub fn output_pcm_for(role: AudioRole) -> Option<String> {
    // Voice and cues open a new playback process. Check again in case the
    // headset vanished since the supervisor poll. Music calls us per packet.
    if role != AudioRole::Music && is_source_mode() {
        let pcms = audio_pcms();
        let mut rt = RUNTIME.write().unwrap();
        let selected = configured_output(&pcms, &rt.active_mac, rt.auto_connect, &rt.saved);
        rt.set_output(selected);
        return output_pcm_from(&rt, role);
    }
    let output = output_pcm_from(&RUNTIME.read().unwrap(), role);
    if role == AudioRole::Music && output.is_some() && crate::multiroom::group_output_active() {
        return None;
    }
    output
}

/// У внешней колонки эхо приходит позже окна AEC. В потоке микрофона
/// читаем только кеш выхода. Имя и «стоп» работают независимо от VAD.
pub fn voice_on_speaker() -> bool {
    external_voice(&RUNTIME.read().unwrap())
}

fn external_voice(rt: &BtRuntime) -> bool {
    rt.mode == "source" && rt.route_voice && rt.connected_mac.is_some()
        && rt.connected_icon == "speaker" && rt.has_a2dp_pcm
        && !(rt.has_sco_pcm && rt.mic_active)
}

pub fn is_source_mode() -> bool {
    RUNTIME.read().unwrap().mode == "source"
}

pub fn current_routes() -> BtRoutes {
    let rt = RUNTIME.read().unwrap();
    BtRoutes {
        mic: rt.route_mic,
        voice: rt.route_voice,
        music: rt.route_music,
        sounds: rt.route_sounds,
    }
}

fn bt_icon_kind(bluez_icon: &str) -> &'static str {
    let low = bluez_icon.trim().to_ascii_lowercase();
    match low.as_str() {
        "audio-headphones" | "audio-headset" | "headphones" | "headset" => "headphones",
        "audio-card" | "audio-speakers" | "audio-speaker" | "speaker" => "speaker",
        _ => "unknown",
    }
}

fn output_target_from(rt: &BtRuntime) -> Option<OutputTarget> {
    if rt.mode != "source" || !rt.has_a2dp_pcm {
        return None;
    }
    let mac = rt.connected_mac.as_deref()?;
    fn pick_name<'a>(raw: &'a str, mac: &str) -> Option<&'a str> {
        let trimmed = raw.trim();
        (!trimmed.is_empty() && !is_mac_like(trimmed, mac)).then_some(trimmed)
    }
    let name = pick_name(&rt.connected_name, mac)
        .or_else(|| {
            rt.saved
                .iter()
                .find(|d| normalize_mac(&d.mac).as_deref() == Some(mac))
                .and_then(|d| pick_name(&d.name, mac))
        })
        .or_else(|| {
            rt.last_scan
                .iter()
                .find(|d| d.mac == mac)
                .and_then(|d| pick_name(&d.name, mac))
        })
        .unwrap_or("Bluetooth-колонка")
        .to_owned();
    let icon = if rt.connected_icon == "headphones" {
        "headphones"
    } else {
        "speaker"
    }
    .to_owned();
    Some(OutputTarget {
        mac: mac.to_owned(),
        name,
        icon,
        codec: rt.connected_codec.clone(),
        active: rt.route_music,
    })
}

/// Только для явного выбора выхода в панели. Не доверяем устаревшему снимку,
/// иначе пропажа наушников может разорвать действующую группу.
pub(super) fn music_output_ready(mac: &str) -> bool {
    let pcms = audio_pcms();
    let rt = RUNTIME.read().unwrap();
    rt.mode == "source" && rt.connected_mac.as_deref() == Some(mac)
        && pcms.iter().any(|p| p.a2dp && p.mac == mac)
}

fn output_picker_state_from(rt: &BtRuntime) -> OutputPickerState {
    let active = output_target_from(rt);
    let active_mac = active.as_ref().map(|a| a.mac.as_str());
    let mut seen = std::collections::HashSet::new();
    let mut saved = Vec::new();
    for d in &rt.saved {
        let Some(mac) = normalize_mac(&d.mac) else { continue };
        if active_mac == Some(mac.as_str()) || !seen.insert(mac.clone()) {
            continue;
        }
        let trimmed = d.name.trim();
        let name = if trimmed.is_empty() {
            mac.clone()
        } else {
            trimmed.to_owned()
        };
        saved.push(SavedOutput {
            mac,
            name,
            auto_connect: d.auto_connect,
        });
    }
    OutputPickerState {
        mode: rt.mode.clone(),
        active,
        saved,
    }
}

/// Полное кешированное состояние Bluetooth для селектора `OutputPicker` (без D-Bus запросов).
pub fn output_picker_state() -> OutputPickerState {
    let mut state = output_picker_state_from(&RUNTIME.read().unwrap());
    if let Some(target) = &mut state.active {
        target.active &= !crate::multiroom::group_output_active();
    }
    state
}

#[derive(Clone, Debug, Default)]
struct AudioPcms {
    mac: String,
    a2dp: bool,
    sco: bool,
    mic: bool,
    codec: String,
}

impl AudioPcms {
    fn profile(&self) -> &'static str {
        match (self.a2dp, self.sco) {
            (true, true) => "A2DP + HFP",
            (true, false) => "A2DP",
            (false, true) => "HFP",
            _ => "",
        }
    }

    fn ready(&self, need_music: bool) -> bool {
        self.a2dp || (!need_music && self.sco)
    }
}

impl BtRuntime {
    fn set_output(&mut self, pcm: Option<&AudioPcms>) {
        let mac = pcm.map(|p| p.mac.clone());
        if mac != self.connected_mac {
            self.connected_name.clear();
            self.connected_icon.clear();
        }
        if mac != self.connected_mac || !pcm.is_some_and(|p| p.mic) {
            self.mic_active = false;
        }
        self.connected_mac = mac;
        self.connected_codec = pcm.map(|p| p.codec.clone()).unwrap_or_default();
        self.has_a2dp_pcm = pcm.is_some_and(|p| p.a2dp);
        self.has_sco_pcm = pcm.is_some_and(|p| p.sco);
    }

    fn set_device_meta(&mut self, mac: &str, name: &str, icon: &str) {
        if self.connected_mac.as_deref() != Some(mac) {
            return;
        }
        let trimmed = name.trim();
        if !trimmed.is_empty() && (!is_mac_like(trimmed, mac) || self.connected_name.is_empty()) {
            self.connected_name = trimmed.to_owned();
        }
        if !icon.trim().is_empty() {
            self.connected_icon = bt_icon_kind(icon).to_owned();
        }
    }
}

// BlueZ Connected can mean a BLE control link. Only a BlueALSA playback
// endpoint (local PCM sink) on the same device can be passed to aplay.
fn parse_bluealsa_pcms(raw: &str) -> Vec<AudioPcms> {
    let mut devices: Vec<AudioPcms> = Vec::new();
    let mut current: Option<(usize, bool)> = None;
    let mut codec = false;
    for line in raw.lines().map(str::trim) {
        if line.starts_with("object path ") || line.starts_with("/org/bluealsa/") {
            current = None;
            codec = false;
            let path = line.strip_prefix("object path ").unwrap_or(line).trim_matches('"');
            let Some(tail) = path.strip_prefix("/org/bluealsa/hci0/dev_") else { continue };
            let Some((address, endpoint)) = tail.split_once('/') else { continue };
            let Some(mac) = normalize_mac(address) else { continue };
            let (a2dp, sco, mic) = match endpoint {
                "a2dpsrc/sink" => (true, false, false),
                "hfpag/sink" | "hspag/sink" => (false, true, false),
                "hfpag/source" | "hspag/source" => (false, false, true),
                _ => continue,
            };
            let i = devices.iter().position(|p| p.mac == mac).unwrap_or_else(|| {
                devices.push(AudioPcms { mac, ..Default::default() });
                devices.len() - 1
            });
            let pcm = &mut devices[i];
            pcm.a2dp |= a2dp;
            pcm.sco |= sco;
            pcm.mic |= mic;
            if !mic { current = Some((i, a2dp)); }
        } else if codec {
            if let Some((i, a2dp)) = current
                && (a2dp || !devices[i].a2dp)
                && let Some((_, name)) = line.split_once("string \"")
            {
                devices[i].codec = name.trim_end_matches('"').to_owned();
            }
            codec = false;
        } else {
            codec = line == "string \"Codec\"";
        }
    }
    devices.retain(|p| p.a2dp || p.sco);
    devices
}

fn select_output<'a>(pcms: &'a [AudioPcms], preferred: &str) -> Option<&'a AudioPcms> {
    let preferred = normalize_mac(preferred);
    pcms.iter().max_by_key(|p| (p.a2dp, Some(&p.mac) == preferred.as_ref()))
}

/// При пропаже выбранного выхода не используем случайный PCM другого устройства.
/// Исключение — сохранённые приёмники, для которых включено автоподключение.
fn configured_output<'a>(
    pcms: &'a [AudioPcms], preferred: &str, auto: bool, saved: &[BtSavedDevice],
) -> Option<&'a AudioPcms> {
    if let Some(mac) = normalize_mac(preferred) {
        if let Some(pcm) = pcms.iter().find(|p| p.mac == mac) {
            return Some(pcm);
        }
    } else if saved.is_empty() && pcms.len() == 1 {
        return select_output(pcms, "");
    }
    if !auto { return None; }
    saved.iter().filter(|d| d.auto_connect)
        .filter_map(|d| normalize_mac(&d.mac))
        .filter_map(|mac| pcms.iter().find(|p| p.mac == mac))
        .max_by_key(|p| p.a2dp)
}

pub fn parse_managed_devices(raw: &str) -> Vec<DeviceInfo> {
    let mut devices = Vec::new();
    let mut current: Option<(DeviceInfo, bool, bool)> = None;
    let mut in_device_iface = false;
    let mut pending_key: Option<String> = None;
    let mut in_uuids = false;

    let flush = |cur: &mut Option<(DeviceInfo, bool, bool)>, out: &mut Vec<DeviceInfo>| {
        if let Some((mut d, has_real_name, is_audio)) = cur.take() {
            if let Some(mac) = normalize_mac(&d.mac) {
                d.mac = mac;
                let has_audio = is_audio || !d.icon.is_empty();
                if d.icon.is_empty() && is_audio {
                    d.icon = "audio-headset".into();
                }
                if d.name.trim().is_empty() || is_mac_like(&d.name, &d.mac) {
                    d.name = d.mac.clone();
                }
                let keep = d.paired
                    || d.connected
                    || d.trusted
                    || has_audio
                    || (has_real_name && !is_mac_like(&d.name, &d.mac));
                if keep && !out.iter().any(|existing: &DeviceInfo| existing.mac == d.mac) {
                    out.push(d);
                }
            }
        }
    };

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("object path \"")
            && let Some(path) = rest.strip_suffix('"')
        {
            in_uuids = false;
            if let Some(tail) = path.strip_prefix("/org/bluez/hci0/dev_") {
                if !tail.contains('/') {
                    flush(&mut current, &mut devices);
                    let mac = normalize_mac(&tail.replace('_', ":")).unwrap_or_default();
                    current = Some((
                        DeviceInfo {
                            mac,
                            ..Default::default()
                        },
                        false,
                        false,
                    ));
                    in_device_iface = false;
                    pending_key = None;
                    continue;
                }
            } else if path.starts_with("/org/bluez") {
                flush(&mut current, &mut devices);
                in_device_iface = false;
                pending_key = None;
                continue;
            }
        }
        let Some((dev, has_real_name, is_audio)) = current.as_mut() else { continue };
        if let Some(iface) = line.strip_prefix("string \"").and_then(|s| s.strip_suffix('"'))
            && iface.starts_with("org.bluez.")
        {
            in_device_iface = iface == "org.bluez.Device1";
            pending_key = None;
            in_uuids = false;
            continue;
        }
        if !in_device_iface {
            continue;
        }
        if in_uuids {
            if line.starts_with(']') {
                in_uuids = false;
                continue;
            }
            if let Some(uuid) = line.strip_prefix("string \"").and_then(|s| s.strip_suffix('"'))
                && is_audio_uuid(uuid)
            {
                *is_audio = true;
                dev.a2dp_sink |= uuid.to_ascii_lowercase().starts_with("0000110b");
            }
            continue;
        }
        if let Some(k) = line.strip_prefix("string \"").and_then(|s| s.strip_suffix('"')) {
            if matches!(k, "Address" | "Name" | "Alias" | "Icon" | "Paired" | "Trusted" | "Connected" | "RSSI" | "Class" | "UUIDs") {
                pending_key = Some(k.to_string());
                continue;
            }
        }
        if let Some(key) = pending_key.take() {
            if key == "UUIDs" {
                if line.contains('[') && !line.contains(']') {
                    in_uuids = true;
                }
                continue;
            }
            if let Some(val_pos) = line.find("string \"") {
                let tail = &line[val_pos + 8..];
                if let Some(end) = tail.rfind('"') {
                    let v = tail[..end].trim();
                    match key.as_str() {
                        "Address" => {
                            if let Some(mac) = normalize_mac(v) {
                                dev.mac = mac;
                            }
                        }
                        "Name" => {
                            if !v.is_empty() && !is_mac_like(v, &dev.mac) {
                                dev.name = v.to_string();
                                *has_real_name = true;
                            }
                        }
                        "Alias" => {
                            if !*has_real_name && !v.is_empty() && !is_mac_like(v, &dev.mac) {
                                dev.name = v.to_string();
                                *has_real_name = true;
                            }
                        }
                        "Icon" => {
                            dev.icon = v.to_string();
                            if v.contains("audio") || v.contains("headset") || v.contains("headphone") {
                                *is_audio = true;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
            }
            if let Some(b_pos) = line.find("boolean ") {
                let v = line[b_pos + 8..].trim_start().starts_with("true");
                match key.as_str() {
                    "Paired" => dev.paired = v,
                    "Trusted" => dev.trusted = v,
                    "Connected" => dev.connected = v,
                    _ => {}
                }
                continue;
            }
            if let Some(i_pos) = line.find("int16 ")
                && key == "RSSI"
                && let Ok(rssi) = line[i_pos + 6..].trim().parse::<i64>()
            {
                dev.rssi = Some(rssi);
                continue;
            }
            if let Some(u_pos) = line.find("uint32 ")
                && key == "Class"
                && let Ok(cls) = line[u_pos + 7..].trim().parse::<u32>()
                && is_audio_class(cls)
            {
                *is_audio = true;
            }
        }
    }
    flush(&mut current, &mut devices);
    devices
}

fn norm(s: &str) -> String {
    s.to_lowercase()
        .replace('ё', "е")
        .chars()
        .map(|c| if c.is_alphanumeric() || c.is_whitespace() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Слово означает «не сейчас» или «не надо»: такую фразу разбирает модель.
fn not_now(word: &str) -> bool {
    matches!(word, "не" | "если" | "когда" | "после" | "потом" | "позже" | "завтра" | "час" | "часа" | "часов" | "часик" | "полчаса"
        | "утра" | "утром" | "вечера" | "вечером" | "ночи" | "ночью")
        || word.starts_with("минут")
        || word.starts_with("секунд")
}

/// Быстрое распознавание голосовой команды для Bluetooth без LLM.
/// `Some(true)` -> включить видимость/сопряжение, `Some(false)` -> выключить Bluetooth/видимость.
pub fn parse_bt_command(text: &str) -> Option<bool> {
    let norm_s = norm(text).replace("блю туз", "блютуз").replace("блю тус", "блютус");
    if adapter::status_words(&norm_s) {
        return None;
    }
    let mut words: Vec<&str> = norm_s.split_whitespace().collect();
    while words
        .first()
        .is_some_and(|w| matches!(*w, "эй" | "слушай" | "так" | "ну" | "джарвис" | "jarvis" | "пожалуйста" | "давай" | "а"))
    {
        words.remove(0);
    }
    while words.last().is_some_and(|w| *w == "пожалуйста") {
        words.pop();
    }
    let clean = words.join(" ");
    if clean.is_empty()
        || ["как ", "почему ", "зачем ", "что ", "расскажи ", "есть ли ", "где "].iter().any(|q| clean.starts_with(q))
        || words.contains(&"ли")
        || words.iter().any(|w| not_now(w))
    {
        return None;
    }
    let has_bt = words
        .iter()
        .any(|w| w.starts_with("блютуз") || w.starts_with("блютус") || w.starts_with("bluetooth"));
    let has = |stems: &[&str]| words.iter().any(|w| stems.iter().any(|s| w.starts_with(s)));
    if has_bt {
        if has(&["выключ", "выруб", "отключ", "останов", "убери", "спрячь"]) {
            return Some(false);
        }
        if has(&["включ", "вруб", "запуст", "активир", "подключ", "найд", "сопряг", "сопряж", "поиск", "открой", "стань", "сделай", "дай", "разреш", "режим"]) {
            return Some(true);
        }
        return None;
    }
    if clean.contains("режим сопряжен") || clean.contains("стань видимой") {
        return Some(true);
    }
    None
}

#[cfg(unix)]
fn dbus_prop_set(prop: &str, typ: &str, val: &str) -> bool {
    let arg = format!("variant:{typ}:{val}");
    Command::new("dbus-send")
        .args([
            "--system",
            "--print-reply",
            "--reply-timeout=1500",
            "--dest=org.bluez",
            "/org/bluez/hci0",
            "org.freedesktop.DBus.Properties.Set",
            "string:org.bluez.Adapter1",
            &format!("string:{prop}"),
            &arg,
        ])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[cfg(unix)]
fn dbus_prop_get_all() -> Option<String> {
    dbus(&["/org/bluez/hci0", "org.freedesktop.DBus.Properties.GetAll", "string:org.bluez.Adapter1"])
}

/// Имя для Bluetooth: без управляющих символов, 1–32 символа.
pub fn clean_name(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && name.chars().count() <= 32 && !name.chars().any(char::is_control)).then(|| name.to_string())
}

#[cfg(unix)]
fn current_alias() -> Option<String> {
    let out = Command::new("dbus-send")
        .args([
            "--system",
            "--print-reply",
            "--dest=org.bluez",
            "/org/bluez/hci0",
            "org.freedesktop.DBus.Properties.Get",
            "string:org.bluez.Adapter1",
            "string:Alias",
        ])
        .output()
        .ok()?;
    let raw = String::from_utf8_lossy(&out.stdout);
    let i = raw.find("string \"")?;
    let rest = &raw[i + 8..];
    Some(rest[..rest.rfind('"')?].to_string())
}

/// Переименовать колонку в Bluetooth.
pub fn set_alias(name: &str) -> Result<String, String> {
    let Some(name) = clean_name(name) else {
        return Err("Имя должно быть от 1 до 32 символов.".into());
    };
    #[cfg(unix)]
    {
        if dbus_prop_set("Alias", "string", &name) {
            return Ok(format!("В Bluetooth колонка теперь называется «{name}»."));
        }
        Err("Не удалось переименовать колонку в Bluetooth.".into())
    }
    #[cfg(not(unix))]
    {
        let _ = name;
        Err("Bluetooth управляется только на колонке.".into())
    }
}

/// Держит имя из настроек: после загрузки штатные службы ставят своё («Алиса»), а BlueZ имя не хранит.
/// Первые 10 минут проверяем каждые 30 с, потом раз в 5 минут.
#[cfg(unix)]
pub fn keep_name(store: crate::settings::Store) {
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        loop {
            let early = started.elapsed() < std::time::Duration::from_secs(600);
            std::thread::sleep(std::time::Duration::from_secs(if early { 30 } else { 300 }));
            let Some(want) = clean_name(&store.with(|s| s.bt_name.clone())) else { continue };
            if current_alias().is_some_and(|now| now != want) && dbus_prop_set("Alias", "string", &want) {
                log::info!("bluetooth: имя колонки снова «{want}»");
            }
        }
    });
}

#[cfg(unix)]
fn dbus(args: &[&str]) -> Option<String> {
    let out = Command::new("dbus-send").args(["--system", "--print-reply", "--reply-timeout=1500", "--dest=org.bluez"]).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(unix)]
pub(crate) fn has_running_comm(names: &[&str]) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else { return false };
    for entry in entries.flatten() {
        let pid_name = entry.file_name();
        if !pid_name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm"))
            && names.contains(&comm.trim())
        {
            return true;
        }
    }
    false
}

/// Время запуска процесса в тиках с загрузки: 22-е поле `/proc/<pid>/stat`. Имя процесса может содержать пробелы.
#[cfg(any(unix, test))]
fn start_ticks(stat: &str) -> Option<u64> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

/// Штатный агент, который разрешает телефонам подключаться к колонке, регистрируется в bluetoothd один раз.
/// Если bluetoothd перезапустился позже, новый демон про агента не знает и молча сбрасывает подключения (#202).
#[cfg(any(unix, test))]
fn agent_is_stale(daemon: Option<u64>, agent: Option<u64>) -> bool {
    daemon.is_some_and(|daemon| agent.is_none_or(|agent| agent < daemon))
}

#[cfg(unix)]
fn started_at(exe: &str) -> Option<u64> {
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        entry.file_name().to_str()?.parse::<u32>().ok()?;
        let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
        let arg0 = cmdline.split(|b| *b == 0).next()?;
        if arg0.rsplit(|b| *b == b'/').next()? != exe.as_bytes() {
            return None;
        }
        start_ticks(&std::fs::read_to_string(entry.path().join("stat")).ok()?)
    })
}

/// Перезапустить устаревшего агента. Для одного и того же bluetoothd — не больше раза,
/// чтобы сломанный агент не перезапускался по кругу.
#[cfg(unix)]
fn ensure_pairing_agent() {
    const INIT: &str = "/etc/init.d/S54default-bluez-agent";
    static FIXED_FOR: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);
    if !std::path::Path::new(INIT).exists() {
        return;
    }
    let mut fixed = FIXED_FOR.lock().unwrap_or_else(|e| e.into_inner());
    let daemon = started_at("bluetoothd");
    if *fixed == daemon || !agent_is_stale(daemon, started_at("just-works-bluez-agent")) {
        return;
    }
    *fixed = daemon;
    log::info!("bluetooth: bluetoothd перезапускался, заново регистрирую агент сопряжения");
    if !Command::new("sh").args([INIT, "restart"]).output().is_ok_and(|o| o.status.success()) {
        log::warn!("bluetooth: агент сопряжения не перезапустился");
    }
}

#[cfg(unix)]
fn running_bluealsa_args() -> Option<(String, Vec<String>)> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let pid_name = entry.file_name();
        if !pid_name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let comm = std::fs::read_to_string(entry.path().join("comm")).ok();
        let Some(comm) = comm.as_deref().map(str::trim) else { continue };
        if !matches!(comm, "bluealsad" | "bluealsa") {
            continue;
        }
        let raw = std::fs::read(entry.path().join("cmdline")).ok()?;
        let parts: Vec<String> = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        if let Some((bin, args)) = parts.split_first() {
            return Some((bin.clone(), args.to_vec()));
        }
    }
    None
}

#[cfg(unix)]
fn stop_bluealsa_daemons() {
    let _ = Command::new("killall").args(["-q", "bluealsa-aplay"]).status();
    let _ = Command::new("killall").args(["-q", "bluealsad", "bluealsa"]).status();
    for _ in 0..15 {
        if running_bluealsa_args().is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    let _ = Command::new("killall").args(["-q", "-KILL", "bluealsad", "bluealsa"]).status();
    std::thread::sleep(Duration::from_millis(120));
}

#[cfg(unix)]
fn reap_child(mut child: std::process::Child) {
    let _ = std::thread::Builder::new()
        .name("bt-reap".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let _ = child.wait();
        });
}

#[cfg(unix)]
fn spawn_detached(bin: &str, args: &[String]) -> std::io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            let _ = libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()
}

#[cfg(unix)]
fn audio_pcms() -> Vec<AudioPcms> {
    // Both daemon versions provide ObjectManager. Lite does not ship bluealsactl.
    if let Ok(out) = Command::new("dbus-send").args([
        "--system", "--print-reply", "--reply-timeout=1500", "--dest=org.bluealsa",
        "/org/bluealsa", "org.freedesktop.DBus.ObjectManager.GetManagedObjects",
    ]).output() && out.status.success() {
        return parse_bluealsa_pcms(&String::from_utf8_lossy(&out.stdout));
    }
    Command::new("bluealsactl").arg("list-pcms").output().ok()
        .filter(|o| o.status.success())
        .map(|o| parse_bluealsa_pcms(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default()
}

#[cfg(not(unix))]
fn audio_pcms() -> Vec<AudioPcms> { Vec::new() }

/// Переключить демоны BlueALSA в режим колонки (`sink`) или гарнитуры/модема (`source`).
pub fn ensure_bluealsa_mode(mode: &str, quality: &str, with_mic: bool) -> Result<String, String> {
    let _guard = MODE_LOCK.lock().unwrap();
    #[cfg(unix)]
    {
        let kind = detect_bluealsa_kind();
        let bin = match kind {
            BlueAlsaKind::BlueAlsaD => "/usr/bin/bluealsad",
            BlueAlsaKind::BlueAlsaLegacy => "/usr/bin/bluealsa",
        };
        if !std::path::Path::new(bin).exists() {
            return Err("BlueALSA не установлена на этой прошивке".into());
        }
        if mode != "source" {
            let need_restart = match running_bluealsa_args() {
                Some((_, args)) => {
                    let is_sink = args.windows(2).any(|w| w == ["-p", "a2dp-sink"]);
                    let source_only = args.windows(2).any(|w| w == ["-p", "a2dp-source"]) && !is_sink;
                    !is_sink || source_only
                }
                None => true,
            };
            if need_restart {
                stop_bluealsa_daemons();
                if std::path::Path::new("/etc/init.d/S52bluealsa").exists() {
                    let _ = Command::new("sh").args(["/etc/init.d/S52bluealsa", "start"]).output();
                } else {
                    let args = bluealsa_args(kind, "sink", "high", false);
                    if let Ok(child) = spawn_detached(bin, &args) {
                        reap_child(child);
                    }
                }
                std::thread::sleep(Duration::from_millis(350));
            }
            if !has_running_comm(&["bluealsa-aplay"]) && std::path::Path::new("/etc/init.d/S53bluealsa-aplay").exists() {
                let _ = Command::new("sh").args(["/etc/init.d/S53bluealsa-aplay", "start"]).output();
            }
            ensure_pairing_agent();
            return Ok("sink".into());
        }

        let chain = quality_fallback_chain(kind, quality);
        let aplay_running = has_running_comm(&["bluealsa-aplay"]);
        if !aplay_running
            && let Some((cur_bin, cur_args)) = running_bluealsa_args()
            && cur_bin.ends_with(match kind {
                BlueAlsaKind::BlueAlsaD => "bluealsad",
                BlueAlsaKind::BlueAlsaLegacy => "bluealsa",
            })
        {
            for &q in &chain {
                if cur_args == bluealsa_args(kind, "source", q, with_mic) {
                    return Ok(q.to_string());
                }
            }
        }

        if aplay_running {
            if std::path::Path::new("/etc/init.d/S53bluealsa-aplay").exists() {
                let _ = Command::new("sh").args(["/etc/init.d/S53bluealsa-aplay", "stop"]).output();
            }
            let _ = Command::new("killall").args(["-q", "bluealsa-aplay"]).output();
        }

        for q in chain {
            let want_args = bluealsa_args(kind, "source", q, with_mic);
            if let Some((cur_bin, cur_args)) = running_bluealsa_args()
                && cur_bin.ends_with(match kind {
                    BlueAlsaKind::BlueAlsaD => "bluealsad",
                    BlueAlsaKind::BlueAlsaLegacy => "bluealsa",
                })
                && cur_args == want_args
            {
                return Ok(q.to_string());
            }
            stop_bluealsa_daemons();
            let mut child = spawn_detached(bin, &want_args)
                .map_err(|e| format!("Не удалось запустить BlueALSA ({bin}): {e}"))?;
            let mut alive = true;
            for _ in 0..8 {
                std::thread::sleep(Duration::from_millis(50));
                if let Ok(Some(_)) = child.try_wait() {
                    alive = false;
                    break;
                }
            }
            if alive {
                reap_child(child);
                let _ = dbus_prop_set("Powered", "boolean", "true");
                std::thread::sleep(Duration::from_millis(200));
                return Ok(q.to_string());
            }
            let _ = child.kill();
            let _ = child.wait();
            log::warn!("bluetooth: режим качества {q} не поддерживается {bin}, пробую следующий");
        }
        Err("Не удалось переключить Bluetooth в режим гарнитуры".into())
    }
    #[cfg(not(unix))]
    {
        let _ = (mode, quality, with_mic);
        Ok(quality.to_string())
    }
}

#[cfg(unix)]
fn live_managed_devices() -> Vec<DeviceInfo> {
    dbus(&["/", "org.freedesktop.DBus.ObjectManager.GetManagedObjects"])
        .map(|raw| parse_managed_devices(&raw))
        .unwrap_or_default()
}

pub fn list_devices(saved: &[BtSavedDevice]) -> Vec<DeviceInfo> {
    #[cfg(unix)]
    let devices = live_managed_devices();
    #[cfg(not(unix))]
    let devices: Vec<DeviceInfo> = Vec::new();
    with_saved_devices(devices, saved)
}

fn with_saved_devices(mut devices: Vec<DeviceInfo>, saved: &[BtSavedDevice]) -> Vec<DeviceInfo> {
    if let Ok(rt) = RUNTIME.read()
        && rt.last_scan_at.is_some_and(|at| at.elapsed() < Duration::from_secs(300))
    {
        merge_device_lists(&mut devices, rt.last_scan.clone(), true);
    }

    for entry in saved {
        let Some(mac) = normalize_mac(&entry.mac) else { continue };
        if let Some(existing) = devices.iter_mut().find(|d| d.mac == mac) {
            existing.auto_connect = entry.auto_connect;
            if existing.name == existing.mac && !entry.name.trim().is_empty() {
                existing.name = entry.name.trim().to_string();
            }
        } else {
            devices.push(DeviceInfo {
                mac: mac.clone(),
                name: if entry.name.trim().is_empty() { mac } else { entry.name.trim().to_string() },
                paired: true,
                trusted: true,
                connected: false,
                rssi: None,
                auto_connect: entry.auto_connect,
                ..Default::default()
            });
        }
    }

    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.a2dp_sink.cmp(&a.a2dp_sink))
            .then_with(|| b.paired.cmp(&a.paired))
            .then_with(|| b.icon.starts_with("audio").cmp(&a.icon.starts_with("audio")))
            .then_with(|| b.rssi.unwrap_or(i64::MIN).cmp(&a.rssi.unwrap_or(i64::MIN)))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    devices
}

#[cfg(unix)]
fn hcitool_resolve_name(mac: &str) -> Option<String> {
    use std::process::Stdio;
    let mut child = Command::new("hcitool")
        .args(["name", mac])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    for _ in 0..16 {
        if let Ok(Some(_)) = child.try_wait() {
            let out = child.wait_with_output().ok()?;
            let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (!name.is_empty() && !is_mac_like(&name, mac)).then_some(name);
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

#[cfg(unix)]
fn run_btctl_scan(mode_arg: &str, timeout_secs: u64, sample_ms: u64) -> (Vec<DeviceInfo>, String) {
    use std::io::Read;
    use std::process::Stdio;

    let timeout_str = timeout_secs.to_string();
    let Ok(mut child) = Command::new("bluetoothctl")
        .args(["--timeout", &timeout_str, "scan", mode_arg])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return (Vec::new(), String::new());
    };

    std::thread::sleep(Duration::from_millis(sample_ms));
    // Снимаем список до выхода bluetoothctl, пока BlueZ не удалил временные устройства.
    let found = live_managed_devices();

    for _ in 0..30 {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    if let Ok(None) = child.try_wait() {
        let _ = child.kill();
    }
    let mut raw_scan = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut raw_scan);
    }
    let _ = child.wait();
    (found, raw_scan)
}

#[cfg(unix)]
fn hcitool_scan_classic() -> Vec<DeviceInfo> {
    use std::io::Read;
    use std::process::Stdio;

    let Ok(mut child) = Command::new("hcitool")
        .arg("scan")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    for _ in 0..75 {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    if let Ok(None) = child.try_wait() {
        let _ = child.kill();
    }
    let mut raw = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut raw);
    }
    let _ = child.wait();
    parse_hcitool_scan(&raw)
}

pub fn scan_devices(saved: &[BtSavedDevice]) -> Result<Vec<DeviceInfo>, String> {
    let _guard = SCAN_LOCK.lock().unwrap();
    struct ScanReset;
    impl Drop for ScanReset {
        fn drop(&mut self) {
            SCANNING.store(false, Ordering::Release);
        }
    }
    SCANNING.store(true, Ordering::Release);
    let _reset = ScanReset;

    #[cfg(unix)]
    {
        let _ = dbus_prop_set("Powered", "boolean", "true");
        // На BlueZ 5.83 (Миди) общий `scan on` (`type 7`) нередко пропускает Classic BR/EDR:
        // делаем раздельно BR/EDR + `hcitool scan` и короткий проход LE.
        let (mut found, raw_bredr) = run_btctl_scan("bredr", 7, 5200);
        merge_device_lists(&mut found, parse_bluetoothctl_scan(&raw_bredr), false);
        merge_device_lists(&mut found, hcitool_scan_classic(), false);

        let (le_managed, raw_le) = run_btctl_scan("le", 4, 2800);
        merge_device_lists(&mut found, le_managed, false);
        merge_device_lists(&mut found, parse_bluetoothctl_scan(&raw_le), false);

        if let Ok(out) = Command::new("bluetoothctl").arg("devices").output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            merge_device_lists(&mut found, parse_bluetoothctl_scan(&text), false);
        }

        let mut name_lookups = 0;
        for dev in &mut found {
            if name_lookups >= 4 {
                break;
            }
            if (!dev.icon.is_empty() || dev.rssi.is_some()) && is_mac_like(&dev.name, &dev.mac) {
                name_lookups += 1;
                if let Some(resolved) = hcitool_resolve_name(&dev.mac) {
                    dev.name = resolved;
                }
            }
        }

        if let Ok(mut rt) = RUNTIME.write() {
            rt.last_scan = found.clone();
            rt.last_scan_at = Some(Instant::now());
        }
        Ok(list_devices(saved))
    }
    #[cfg(not(unix))]
    {
        let _ = saved;
        Err("Поиск Bluetooth-устройств работает только на колонке.".into())
    }
}

#[cfg(unix)]
fn dbus_timeout(args: &[&str], timeout_secs: u64) -> Option<String> {
    let mut cmd = Command::new("dbus-send");
    cmd.args([
        "--system",
        &format!("--reply-timeout={}", timeout_secs * 1000),
        "--print-reply",
        "--dest=org.bluez",
    ])
    .args(args);
    let out = cmd.output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(unix)]
fn pair_with_agent(mac: &str) -> bool {
    use std::io::Write;
    use std::process::Stdio;

    let Ok(mut child) = Command::new("bluetoothctl")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    };
    let script = format!("agent NoInputNoOutput\ndefault-agent\npair {mac}\n");
    if stdin.write_all(script.as_bytes()).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    }
    let _ = stdin.flush();
    let mut paired = false;
    for _ in 0..25 {
        std::thread::sleep(Duration::from_millis(450));
        if live_managed_devices().into_iter().any(|d| d.mac == mac && d.paired) {
            paired = true;
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
    }
    let _ = stdin.write_all(b"quit\n");
    let _ = stdin.flush();
    drop(stdin);
    std::thread::sleep(Duration::from_millis(100));
    if let Ok(None) = child.try_wait() {
        let _ = child.kill();
    }
    let _ = child.wait();
    paired
}

#[cfg(unix)]
fn wait_for_audio(mac: &str, need_music: bool, tries: usize) -> Option<AudioPcms> {
    for attempt in 0..tries {
        if attempt != 0 { std::thread::sleep(Duration::from_millis(200)); }
        if let Some(pcm) = audio_pcms().into_iter().find(|p| p.mac == mac && p.ready(need_music)) {
            return Some(pcm);
        }
    }
    None
}

#[cfg(unix)]
fn connect_audio(mac: &str, linked: bool, need_music: bool) -> Option<AudioPcms> {
    let path = format!("/org/bluez/hci0/dev_{}", mac.replace(':', "_"));
    if !linked {
        let _ = dbus_timeout(&[&path, "org.bluez.Device1.Connect"], 8);
    }
    if let Some(pcm) = wait_for_audio(mac, need_music, if linked { 1 } else { 6 }) {
        return Some(pcm);
    }
    // A control connection or a previous daemon can leave BlueZ connected
    // without an audio transport. Explicitly request the remote Audio Sink.
    let _ = dbus_timeout(&[
        &path, "org.bluez.Device1.ConnectProfile",
        "string:0000110b-0000-1000-8000-00805f9b34fb",
    ], 6);
    wait_for_audio(mac, need_music, 14)
}

#[cfg(unix)]
fn discover_device_for_connect(mac: &str) -> Option<DeviceInfo> {
    use std::process::Stdio;
    let mut found_dev = None;
    for (mode_arg, t_sec, polls) in [("bredr", "8", 14usize), ("on", "6", 10usize)] {
        if let Ok(mut scan_proc) = Command::new("bluetoothctl")
            .args(["--timeout", t_sec, "scan", mode_arg])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            for _ in 0..polls {
                std::thread::sleep(Duration::from_millis(500));
                if let Some(found) = live_managed_devices()
                    .into_iter()
                    .find(|d| d.mac == mac && (mode_arg != "bredr" || d.a2dp_sink || d.icon.starts_with("audio")))
                {
                    found_dev = Some(found);
                    break;
                }
            }
            let _ = scan_proc.kill();
            let _ = scan_proc.wait();
            // Give the UART BT controller time to settle after stopping discovery before Pair/Connect.
            std::thread::sleep(Duration::from_millis(400));
        }
        if found_dev.is_some() {
            break;
        }
    }
    found_dev
}

pub fn connect_device(mac: &str, need_music: bool) -> Result<String, String> {
    let Some(mac) = normalize_mac(mac) else {
        return Err("Неверный MAC-адрес Bluetooth".into());
    };
    #[cfg(unix)]
    {
        struct ConnectReset;
        impl Drop for ConnectReset {
            fn drop(&mut self) {
                CONNECTING_MAC.lock().unwrap().clear();
            }
        }
        let _guard = CONNECT_LOCK.lock().unwrap();
        *CONNECTING_MAC.lock().unwrap() = mac.clone();
        let _reset = ConnectReset;
        let _ = dbus_prop_set("Powered", "boolean", "true");
        let path = format!("/org/bluez/hci0/dev_{}", mac.replace(':', "_"));
        let mut dev = live_managed_devices().into_iter().find(|d| d.mac == mac);
        // A cached LE advertisement may precede the Classic discovery for the same address.
        if needs_classic_rediscovery(dev.as_ref())
            && let Some(found) = discover_device_for_connect(&mac)
        {
            dev = Some(found);
        }
        let cached_name = RUNTIME
            .read()
            .ok()
            .and_then(|rt| rt.last_scan.iter().find(|d| d.mac == mac).map(|d| d.name.clone()));
        let mut dev = dev.ok_or_else(|| format!("Устройство {mac} не найдено рядом. Переведите Bluetooth-устройство в режим сопряжения и повторите поиск."))?;
        if is_mac_like(&dev.name, &mac)
            && let Some(cname) = cached_name.filter(|n| !is_mac_like(n, &mac))
        {
            dev.name = cname;
        }
        if !dev.paired {
            let mut paired = dbus_timeout(&[&path, "org.bluez.Device1.Pair"], 12).is_some();
            if !paired {
                std::thread::sleep(Duration::from_millis(400));
                // BlueZ deletes temporary devices immediately after a transient 0x04 Page Timeout;
                // re-discover before retrying Pair / pair_with_agent so the object exists again.
                if !live_managed_devices().into_iter().any(|d| d.mac == mac) {
                    let _ = discover_device_for_connect(&mac);
                }
                paired = dbus_timeout(&[&path, "org.bluez.Device1.Pair"], 12).is_some()
                    || pair_with_agent(&mac);
            }
            if !paired {
                return Err(format!("Не удалось выполнить сопряжение с {}", dev.name));
            }
        }
        let pcm = connect_audio(&mac, dev.connected, need_music).ok_or_else(|| {
            format!("У {} нет аудиовыхода. Включите режим сопряжения, повторите поиск и выберите устройство с A2DP.", dev.name)
        })?;
        let _ = Command::new("dbus-send")
            .args([
                "--system", "--print-reply", "--dest=org.bluez", &path,
                "org.freedesktop.DBus.Properties.Set", "string:org.bluez.Device1", "string:Trusted", "variant:boolean:true",
            ])
            .output();
        {
            let mut rt = RUNTIME.write().unwrap();
            rt.set_output(Some(&pcm));
            rt.set_device_meta(&mac, &dev.name, &dev.icon);
        }
        Ok(format!("Подключено: {}", dev.name))
    }
    #[cfg(not(unix))]
    {
        let _ = (mac, need_music);
        Err("Bluetooth управляется только на колонке.".into())
    }
}

pub fn disconnect_device(mac: &str) -> Result<String, String> {
    let Some(mac) = normalize_mac(mac) else {
        return Err("Неверный MAC-адрес Bluetooth".into());
    };
    #[cfg(unix)]
    {
        let path = format!("/org/bluez/hci0/dev_{}", mac.replace(':', "_"));
        let ok = dbus_timeout(&[&path, "org.bluez.Device1.Disconnect"], 6).is_some()
            || Command::new("bluetoothctl").args(["--timeout", "6", "disconnect", &mac]).output().is_ok_and(|o| o.status.success());
        if let Ok(mut rt) = RUNTIME.write() {
            rt.last_scan.retain(|d| d.mac != mac);
            if rt.connected_mac.as_deref() == Some(mac.as_str()) {
                rt.set_output(None);
            }
        }
        if ok {
            Ok("Устройство отключено.".into())
        } else {
            Err("Не удалось отключить устройство.".into())
        }
    }
    #[cfg(not(unix))]
    {
        let _ = mac;
        Err("Bluetooth управляется только на колонке.".into())
    }
}

pub fn forget_device(mac: &str) -> Result<String, String> {
    let Some(mac) = normalize_mac(mac) else {
        return Err("Неверный MAC-адрес Bluetooth".into());
    };
    #[cfg(unix)]
    {
        let path = format!("/org/bluez/hci0/dev_{}", mac.replace(':', "_"));
        let _ = dbus_timeout(&[&path, "org.bluez.Device1.Disconnect"], 4);
        let obj_arg = format!("objectpath:{path}");
        let ok = dbus_timeout(&["/org/bluez/hci0", "org.bluez.Adapter1.RemoveDevice", &obj_arg], 6).is_some()
            || Command::new("bluetoothctl").args(["--timeout", "6", "remove", &mac]).output().is_ok_and(|o| o.status.success());
        if let Ok(mut rt) = RUNTIME.write() {
            rt.last_scan.retain(|d| d.mac != mac);
            if rt.connected_mac.as_deref() == Some(mac.as_str()) {
                rt.set_output(None);
            }
        }
        if ok {
            Ok("Устройство удалено.".into())
        } else {
            Ok("Устройство удалено из списка.".into())
        }
    }
    #[cfg(not(unix))]
    {
        let _ = mac;
        Ok("Устройство удалено из списка.".into())
    }
}

#[cfg(unix)]
struct ScoMicBridge {
    mac: String,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl ScoMicBridge {
    fn stop_and_join(&mut self, mic: &crate::audio::Mic) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        mic.set_external_override(false);
        if let Some(th) = self.thread.take() {
            th.thread().unpark();
            let _ = th.join();
        }
        mic.set_external_override(false);
        if let Ok(mut rt) = RUNTIME.write() {
            rt.mic_active = false;
        }
    }

    fn start(mac: String, mic: Arc<crate::audio::Mic>) -> Self {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        use std::process::Stdio;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_th = stop.clone();
        let mac_th = mac.clone();
        let th = std::thread::Builder::new()
            .name("bt-sco-mic".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let dev = format!("bluealsa:DEV={mac_th},PROFILE=sco");
                while !stop_th.load(std::sync::atomic::Ordering::Acquire) {
                    let mut child = match Command::new(if std::path::Path::new("/usr/bin/arecord").exists() { "/usr/bin/arecord" } else { "arecord" })
                        .args(["-q", "-D", &dev, "-t", "raw", "-f", "S16_LE", "-c", "1", "-r", "16000"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(c) => c,
                        Err(_) => {
                            std::thread::park_timeout(Duration::from_secs(2));
                            continue;
                        }
                    };
                    let mut out = child.stdout.take();
                    let mut buf = [0u8; 320]; // 10 мс @ 16 кГц моно
                    let mut activated = false;
                    if let Some(ref mut stdout) = out {
                        let mut fd = libc::pollfd { fd: stdout.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                        let mut last = Instant::now();
                        let mut filled = 0;
                        while !stop_th.load(std::sync::atomic::Ordering::Acquire) {
                            // BlueALSA может оставить pipe открытым без единого
                            // байта. read_exact не годится и для оборванного кадра.
                            if last.elapsed() > Duration::from_millis(if activated { 500 } else { 3500 }) { break; }
                            match unsafe { libc::poll(&mut fd, 1, 100) } {
                                0 => continue,
                                n if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => continue,
                                n if n < 0 || fd.revents & libc::POLLIN == 0 => break,
                                _ => {}
                            }
                            match stdout.read(&mut buf[filled..]) {
                                Ok(0) => break,
                                Ok(n) => {
                                    filled += n;
                                    if filled < buf.len() { continue; }
                                    filled = 0;
                                    last = Instant::now();
                                    if stop_th.load(Ordering::Acquire) || mic.is_muted() { break; }
                                    if !activated {
                                        let mut rt = RUNTIME.write().unwrap();
                                        if rt.mode != "source" || !rt.route_mic
                                            || rt.connected_mac.as_deref() != Some(&mac_th) { break; }
                                        activated = true;
                                        mic.set_external_override(true);
                                        rt.mic_active = true;
                                        log::info!("bluetooth: микрофон гарнитуры активен (SCO)");
                                    } else if !mic.is_external_override() {
                                        break;
                                    }
                                    let pcm: Vec<i16> = buf
                                        .chunks_exact(2)
                                        .map(|c| i16::from_le_bytes([c[0], c[1]]))
                                        .collect();
                                    mic.publish_external(pcm);
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    if activated {
                        mic.set_external_override(false);
                        if let Ok(mut rt) = RUNTIME.write() {
                            rt.mic_active = false;
                        }
                        log::info!("bluetooth: микрофон гарнитуры отключён, возврат микрофонов колонки");
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    if stop_th.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    std::thread::park_timeout(Duration::from_secs(2));
                }
            })
            .ok();
        Self { mac, stop, thread: th }
    }
}

/// Фоновый менеджер Bluetooth-гарнитуры:
/// - переключает `bluealsad` при старте, если сохранён режим `source`,
/// - автоматически подключает наушники, когда их достают из кейса,
/// - захватывает микрофон по SCO только при включённом `bt_route_mic`.
#[cfg(unix)]
pub fn spawn_supervisor(store: crate::settings::Store, mic: Arc<crate::audio::Mic>) {
    std::thread::Builder::new()
        .name("bt-supervisor".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            let s0 = store.get();
            sync_settings(&s0);
            if s0.bt_mode == "source" {
                let _ = ensure_bluealsa_mode("source", &s0.bt_codec_quality, s0.bt_route_mic);
            }
            let mut sco: Option<ScoMicBridge> = None;
            let mut last_attempt: HashMap<String, Instant> = HashMap::new();
            let mut agent_checked: Option<Instant> = None;
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let s = store.get();
                sync_settings(&s);
                if s.bt_mode != "source" {
                    if let Some(mut br) = sco.take() {
                        br.stop_and_join(&mic);
                    }
                    if let Ok(mut rt) = RUNTIME.write() {
                        rt.set_output(None);
                    }
                    if agent_checked.is_none_or(|at| at.elapsed() >= Duration::from_secs(30)) {
                        ensure_pairing_agent();
                        agent_checked = Some(Instant::now());
                    }
                    continue;
                }

                let Ok(_guard) = CONNECT_LOCK.try_lock() else { continue };
                let pcms = audio_pcms();
                let mut output = configured_output(&pcms, &s.bt_active_mac, s.bt_auto_connect, &s.bt_devices).cloned();
                // Invalidate a vanished endpoint before a potentially slow reconnect.
                RUNTIME.write().unwrap().set_output(output.as_ref());
                let need_music = s.bt_route_music || !s.bt_route_mic;
                if !output.as_ref().is_some_and(|p| p.ready(need_music)) && s.bt_auto_connect {
                    let mut targets: Vec<_> = s.bt_devices.iter().filter(|d| d.auto_connect)
                        .filter_map(|d| normalize_mac(&d.mac)).collect();
                    let preferred = normalize_mac(&s.bt_active_mac);
                    targets.sort_by_key(|mac| Some(mac) != preferred.as_ref());
                    let devices = live_managed_devices();
                    for mac in targets {
                        if last_attempt.get(&mac).is_some_and(|at| at.elapsed() < Duration::from_secs(20)) {
                            continue;
                        }
                        // Never initiate pairing from the background, especially for LE advertisements.
                        let Some(dev) = devices.iter().find(|d| d.mac == mac && d.paired) else { continue };
                        last_attempt.insert(mac.clone(), Instant::now());
                        if let Some(pcm) = connect_audio(&mac, dev.connected, need_music) {
                            log::info!("bluetooth: автоподключение, аудиовыход {} готов", pcm.profile());
                            output = Some(pcm);
                            break;
                        }
                    }
                }
                if store.with(|current| current.bt_mode != "source" || current.bt_active_mac != s.bt_active_mac
                    || current.bt_route_mic != s.bt_route_mic || current.bt_codec_quality != s.bt_codec_quality) {
                    continue;
                }
                let need_meta = {
                    let mut rt = RUNTIME.write().unwrap();
                    rt.set_output(output.as_ref());
                    output.as_ref().is_some_and(|_| rt.connected_name.is_empty() || rt.connected_icon.is_empty())
                };
                drop(_guard);
                #[cfg(unix)]
                if output.as_ref().is_some_and(|p| p.a2dp) && (s.bt_route_music || s.bt_route_voice || s.bt_route_sounds) {
                    crate::speakervol::refresh_bt_gain();
                }
                if need_meta && let Some(ref pcm) = output
                    && let Some(dev) = live_managed_devices().into_iter().find(|d| d.mac == pcm.mac)
                {
                    RUNTIME.write().unwrap().set_device_meta(&pcm.mac, &dev.name, &dev.icon);
                }
                let want_mic = s.bt_route_mic && !mic.is_muted();
                let connected_mac = output.filter(|p| p.mic).map(|p| p.mac);
                match (want_mic, connected_mac) {
                    (true, Some(mac)) => {
                        let same = sco.as_ref().is_some_and(|br| br.mac == mac);
                        if !same {
                            if let Some(mut old) = sco.take() {
                                old.stop_and_join(&mic);
                            }
                            sco = Some(ScoMicBridge::start(mac, mic.clone()));
                        }
                    }
                    _ => {
                        if let Some(mut old) = sco.take() {
                            old.stop_and_join(&mic);
                        }
                    }
                }
            }
        })
        .ok();
}

pub fn status_for(s: &Settings) -> BtStatus {
    let mut st = status();
    st.mode = if s.bt_mode == "source" { "source".into() } else { "sink".into() };
    if s.standalone_no_alice && st.mode == "sink" {
        st.idle_timeout_s = adapter::IDLE.as_secs();
    }
    st.codec_quality = if s.bt_codec_quality.is_empty() { "auto".into() } else { s.bt_codec_quality.clone() };
    st.auto_connect = s.bt_auto_connect;
    st.sync_volume = s.bt_sync_volume;
    st.saved = s.bt_devices.clone();
    st.supports_xq = detect_bluealsa_kind() == BlueAlsaKind::BlueAlsaD;
    st.routes = BtRoutes {
        mic: s.bt_route_mic,
        voice: s.bt_route_voice,
        music: s.bt_route_music,
        sounds: s.bt_route_sounds,
    };
    st.devices = with_saved_devices(st.devices, &s.bt_devices);
    st.active_mac = normalize_mac(&s.bt_active_mac).unwrap_or_default();
    if st.mode == "source" {
        st.connected.clear();
        let pcms = audio_pcms();
        if st.powered && let Some(pcm) = configured_output(&pcms, &st.active_mac, s.bt_auto_connect, &s.bt_devices) {
            st.active_mac = pcm.mac.clone();
            st.active_profile = pcm.profile().into();
            st.active_codec = pcm.codec.clone();
            let mut meta_update = None;
            if let Some(dev) = st.devices.iter_mut().find(|d| d.mac == pcm.mac) {
                dev.connected = true;
                st.connected.push(dev.name.clone());
                meta_update = Some((dev.name.clone(), dev.icon.clone()));
            }
            {
                let rt = RUNTIME.read().unwrap();
                st.mic_active = pcm.mic && rt.mic_active && rt.connected_mac.as_ref() == Some(&pcm.mac);
            }
            if let Some((dev_name, dev_icon)) = meta_update {
                RUNTIME.write().unwrap().set_device_meta(&pcm.mac, &dev_name, &dev_icon);
            }
        }
    } else {
        st.active_mac = st.devices.iter().find(|d| d.connected).map(|d| d.mac.clone()).unwrap_or_default();
    }
    st.scanning = SCANNING.load(Ordering::Acquire);
    st.connecting_mac = CONNECTING_MAC.lock().unwrap().clone();
    st
}

pub fn status() -> BtStatus {
    #[cfg(unix)]
    {
        if let Some(raw) = dbus(&["/", "org.freedesktop.DBus.ObjectManager.GetManagedObjects"]) {
            let state = adapter::snapshot(&raw);
            if state.supported {
                return state;
            }
        }
        // A failed object listing is not evidence that the radio is off or idle.
        adapter::properties()
    }
    #[cfg(not(unix))]
    BtStatus::default()
}

pub use adapter::{disable, enable_pairing};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_older_than_bluetoothd_is_stale() {
        // Живые строки с Миди: демон 229, агент 700 — агент зарегистрирован.
        let daemon = start_ticks("289 (bluetoothd) S 1 288 288 0 -1 4210944 120 0 22 0 1321 411 0 0 20 0 1 0 229 4943872 838");
        let agent = start_ticks("411 (just-works blue) S 1 410 410 0 -1 4210688 89 0 1 0 280 354 0 0 20 0 1 0 700 4120576 130");
        assert_eq!((daemon, agent), (Some(229), Some(700)));
        assert!(!agent_is_stale(daemon, agent));
        assert!(agent_is_stale(Some(120_000), agent));
        assert!(agent_is_stale(daemon, None));
        assert!(!agent_is_stale(None, agent));
    }

    #[test]
    fn parses_bt_voice_commands() {
        assert_eq!(parse_bt_command("Джарвис, включи блютуз"), Some(true));
        assert_eq!(parse_bt_command("подключи bluetooth пожалуйста"), Some(true));
        assert_eq!(parse_bt_command("выключи блютуз"), Some(false));
        assert_eq!(parse_bt_command("отключи bluetooth"), Some(false));
        assert_eq!(parse_bt_command("как подключить блютуз к телефону"), None);
        assert_eq!(parse_bt_command("включи свет"), None);
        assert_eq!(parse_bt_command("подключись по блютузу"), Some(true));
        assert_eq!(parse_bt_command("можешь включить блютус"), Some(true));
        assert_eq!(parse_bt_command("стань блютуз колонкой"), Some(true));
        assert_eq!(parse_bt_command("давай по bluetooth подключимся"), Some(true));
        assert_eq!(parse_bt_command("режим блютуз"), Some(true));
        assert_eq!(parse_bt_command("вырубай блютуз"), Some(false));
        assert_eq!(parse_bt_command("включен ли блютуз"), None);
        assert_eq!(parse_bt_command("что такое блютуз"), None);
        assert_eq!(parse_bt_command("подключи телефон к свету"), None);
    }

    #[test]
    fn bt_command_leaves_negation_and_delay_to_the_model() {
        for text in ["не выключай блютуз", "Джарвис, не отключай bluetooth, я слушаю", "не включай блютуз",
            "сделай так, чтобы минут через сорок блютуз на колонке сам выключился",
            "когда песня закончится, выключи блютуз", "выключишь потом блютуз", "если телефон отключится, выключи блютуз",
            "выключи блютуз в десять вечера", "через полчаса пусть блютуз выключится"] {
            assert_eq!(parse_bt_command(text), None, "{text}");
        }
        // «Через» в значении «по» отсрочкой не считается.
        assert_eq!(parse_bt_command("подключи телефон через блютуз"), Some(true));
        assert_eq!(parse_bt_command("выключи блютуз сейчас"), Some(false));
    }

    #[test]
    fn bluetooth_name_is_checked() {
        assert_eq!(clean_name("  Jarvis "), Some("Jarvis".into()));
        assert_eq!(clean_name(""), None);
        assert_eq!(clean_name("a\nb"), None);
        assert_eq!(clean_name(&"я".repeat(33)), None);
        assert_eq!(clean_name(&"я".repeat(32)), Some("я".repeat(32)));
    }

    #[test]
    fn parses_dbus_adapter_properties() {
        let sample = r#"
   array [
      dict entry(
         string "Alias"
         variant             string "Jarvis Speaker"
      )
      dict entry(
         string "Powered"
         variant             boolean true
      )
      dict entry(
         string "Discoverable"
         variant             boolean true
      )
      dict entry(
         string "Pairable"
         variant             boolean false
      )
   ]
"#;
        let st = adapter::parse_properties(sample);
        assert!(st.supported);
        assert!(st.powered);
        assert!(st.discoverable);
        assert!(!st.pairable);
        assert_eq!(st.alias, "Jarvis Speaker");
    }

    #[test]
    fn bluealsa_args_never_enable_hfp_unless_mic_routed() {
        let a2dp_only = bluealsa_args(BlueAlsaKind::BlueAlsaD, "source", "auto", false);
        assert!(a2dp_only.windows(2).any(|w| w == ["-p", "a2dp-source"]));
        assert!(!a2dp_only.iter().any(|a| a.contains("hfp") || a.contains("hsp")));
        assert!(a2dp_only.contains(&"--sbc-quality=xq+".to_string()));

        let with_mic = bluealsa_args(BlueAlsaKind::BlueAlsaD, "source", "xq", true);
        assert!(with_mic.windows(2).any(|w| w == ["-p", "hfp-ag"]));
        assert!(with_mic.windows(2).any(|w| w == ["-p", "hsp-ag"]));
        assert!(with_mic.contains(&"--sbc-quality=xq".to_string()));

        let legacy_source = bluealsa_args(BlueAlsaKind::BlueAlsaLegacy, "source", "auto", false);
        assert!(!legacy_source.iter().any(|a| a.contains("hfp")));
        assert!(legacy_source.contains(&"--sbc-quality=high".to_string()));
    }

    #[test]
    fn parses_managed_devices_and_filters_subpaths() {
        let raw = r#"
      dict entry(
         object path "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"
         array [
            dict entry(
               string "org.bluez.Device1"
               array [
                  dict entry(
                     string "Address"
                     variant                         string "AA:BB:CC:DD:EE:FF"
                  )
                  dict entry(
                     string "Name"
                     variant                         string "AirPods Pro"
                  )
                  dict entry(
                     string "Paired"
                     variant                         boolean true
                  )
                  dict entry(
                     string "Connected"
                     variant                         boolean true
                  )
                  dict entry(
                     string "RSSI"
                     variant                         int16 -48
                  )
               ]
            )
         ]
      )
      dict entry(
         object path "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/player0"
         array [
            dict entry(
               string "org.bluez.MediaPlayer1"
               array [
                  dict entry(
                     string "Name"
                     variant                         string "Should Ignore"
                  )
               ]
            )
         ]
      )
"#;
        let list = parse_managed_devices(raw);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].mac, "AA:BB:CC:DD:EE:FF");
        assert_eq!(list[0].name, "AirPods Pro");
        assert!(list[0].paired && list[0].connected);
        assert_eq!(list[0].rssi, Some(-48));
    }

    #[test]
    fn bluealsa_matches_address_and_direction_instead_of_control_links() {
        let listing = r#"
          object path "/org/bluealsa/hci0/dev_AA_BB_CC_DD_EE_01/a2dpsnk/source"
          object path "/org/bluealsa/hci0/dev_AA_BB_CC_DD_EE_02/hfpag/source"
          object path "/org/bluealsa/hci0/dev_AA_BB_CC_DD_EE_03/a2dpsrc/sink"
            string "org.bluealsa.PCM1"
            string "Device"
            variant object path "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_03"
            string "Codec"
            variant              string "SBC"
          object path "/org/bluealsa/hci0/dev_AA_BB_CC_DD_EE_03/hfpag/sink"
            string "Codec"
            variant              string "mSBC"
          object path "/org/bluealsa/hci0/dev_AA_BB_CC_DD_EE_03/hfpag/source"
          object path "/org/bluealsa/hci0/dev_AA_BB_CC_DD_EE_04/hspag/sink"
          object path "/org/bluealsa/hci0/dev_BAD_ADDRESS/a2dpsrc/sink"
        "#;
        let pcms = parse_bluealsa_pcms(listing);
        assert_eq!(pcms.len(), 2);
        let music = select_output(&pcms, "AA:BB:CC:DD:EE:04").unwrap();
        assert_eq!(music.mac, "AA:BB:CC:DD:EE:03");
        assert_eq!(music.codec, "SBC");
        assert!(music.a2dp && music.sco && music.mic);
        let phone = pcms.iter().find(|p| p.mac.ends_with(":04")).unwrap();
        assert!(phone.ready(false) && !phone.ready(true) && !phone.mic);
        assert!(parse_bluealsa_pcms("Profiles: A2DP-source : SBC").is_empty());
    }

    #[test]
    fn a_missing_output_only_falls_back_to_explicit_auto_connect() {
        let a = "00:11:22:33:44:55";
        let b = "00:11:22:33:44:66";
        let pcms = parse_bluealsa_pcms("/org/bluealsa/hci0/dev_00_11_22_33_44_55/a2dpsrc/sink\n/org/bluealsa/hci0/dev_00_11_22_33_44_66/a2dpsrc/sink");
        let mut saved = [BtSavedDevice { mac: b.into(), name: "test".into(), auto_connect: false }];
        assert_eq!(configured_output(&pcms, a, false, &saved).unwrap().mac, a);
        assert!(configured_output(&pcms[1..], a, true, &saved).is_none());
        saved[0].auto_connect = true;
        assert!(configured_output(&pcms[1..], a, false, &saved).is_none());
        assert_eq!(configured_output(&pcms[1..], a, true, &saved).unwrap().mac, b);
        assert!(configured_output(&pcms, "", true, &[]).is_none());
    }

    #[test]
    fn bluealsa_prefers_selected_headphones_and_clears_stale_routes() {
        let pcms = parse_bluealsa_pcms("/org/bluealsa/hci0/dev_00_11_22_33_44_55/a2dpsrc/sink\n/org/bluealsa/hci0/dev_00_11_22_33_44_66/a2dpsrc/sink");
        let mut rt = BtRuntime {mode:"source".into(), ..Default::default()};
        rt.set_output(select_output(&pcms, "00:11:22:33:44:55"));
        assert_eq!(output_pcm_from(&rt, AudioRole::Music).as_deref(), Some("bluealsa:DEV=00:11:22:33:44:55,PROFILE=a2dp"));
        rt.set_output(None);
        assert_eq!(output_pcm_from(&rt, AudioRole::Music), None);
        assert_eq!(output_pcm_from(&rt, AudioRole::Voice), None);
    }

    #[test]
    fn routing_matrix_respects_mode_and_switches() {
        let mut rt = BtRuntime::default();
        rt.connected_mac = Some("AA:BB:CC:DD:EE:FF".into());
        assert_eq!(output_pcm_from(&rt, AudioRole::Music), None);

        rt.mode = "source".into();
        assert_eq!(output_pcm_from(&rt, AudioRole::Voice), None);
        assert_eq!(output_pcm_from(&rt, AudioRole::Music), None);
        rt.has_a2dp_pcm = true;
        assert_eq!(
            output_pcm_from(&rt, AudioRole::Voice).as_deref(),
            Some("bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=a2dp")
        );
        rt.route_music = false;
        assert_eq!(output_pcm_from(&rt, AudioRole::Music), None);

        rt.route_music = true;
        rt.mic_active = true;
        rt.has_a2dp_pcm = false;
        rt.has_sco_pcm = true;
        assert_eq!(
            output_pcm_from(&rt, AudioRole::Voice).as_deref(),
            Some("bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=sco")
        );
        assert_eq!(output_pcm_from(&rt, AudioRole::Music), None);

        rt.has_a2dp_pcm = true;
        assert_eq!(
            output_pcm_from(&rt, AudioRole::Voice).as_deref(),
            Some("bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=sco")
        );
        assert_eq!(
            output_pcm_from(&rt, AudioRole::SystemSound).as_deref(),
            Some("bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=sco")
        );
        assert_eq!(
            output_pcm_from(&rt, AudioRole::Music).as_deref(),
            Some("bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=a2dp")
        );

        rt.mic_active = false;
        assert_eq!(
            output_pcm_from(&rt, AudioRole::Voice).as_deref(),
            Some("bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=a2dp")
        );
        assert_eq!(
            output_pcm_from(&rt, AudioRole::SystemSound).as_deref(),
            Some("bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=a2dp")
        );
        assert_eq!(
            output_pcm_from(&rt, AudioRole::Music).as_deref(),
            Some("bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=a2dp")
        );
    }

    #[test]
    fn parses_bluetoothctl_scan_strips_ansi_and_filters_unnamed_non_audio() {
        let raw = concat!(
            "\x1b[0;93m[NEW]\x1b[0m Device 11:22:33:44:55:66 11-22-33-44-55-66\r\n",
            "\x1b[0;93m[NEW]\x1b[0m Device F4:4E:FC:3F:34:72 F4-4E-FC-3F-34-72\r\n",
            "[  CHG  ] Device F4:4E:FC:3F:34:72 RSSI: 0xffffffc3 (-61)\n",
            "[  CHG  ] Device F4:4E:FC:3F:34:72 Class: 0x00240404 (2360324)\n",
            "[  CHG  ] Device F4:4E:FC:3F:34:72 Icon: audio-headset\n",
            "[  CHG  ] Device F4:4E:FC:3F:34:72 Name: actions BT\n",
            "[NEW] Device FF:FF:1A:B3:02:43 LEDCAR-01-0243\n",
        );
        let parsed = parse_bluetoothctl_scan(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].mac, "F4:4E:FC:3F:34:72");
        assert_eq!(parsed[0].name, "actions BT");
        assert_eq!(parsed[0].rssi, Some(-61));
        assert_eq!(parsed[0].icon, "audio-headset");
        assert_eq!(parsed[1].mac, "FF:FF:1A:B3:02:43");
        assert_eq!(parsed[1].name, "LEDCAR-01-0243");
    }

    #[test]
    fn managed_devices_keep_audio_class_without_name_and_drop_ble_spam() {
        let raw = r#"
      dict entry(
         object path "/org/bluez/hci0/dev_11_22_33_44_55_66"
         array [
            dict entry(
               string "org.bluez.Device1"
               array [
                  dict entry(
                     string "Address"
                     variant                         string "11:22:33:44:55:66"
                  )
                  dict entry(
                     string "Alias"
                     variant                         string "11-22-33-44-55-66"
                  )
               ]
            )
         ]
      )
      dict entry(
         object path "/org/bluez/hci0/dev_F4_4E_FC_3F_34_72"
         array [
            dict entry(
               string "org.bluez.Device1"
               array [
                  dict entry(
                     string "Address"
                     variant                         string "F4:4E:FC:3F:34:72"
                  )
                  dict entry(
                     string "Alias"
                     variant                         string "F4-4E-FC-3F-34-72"
                  )
                  dict entry(
                     string "Class"
                     variant                         uint32 2360324
                  )
                  dict entry(
                     string "UUIDs"
                     variant                         array [
                           string "0000110b-0000-1000-8000-00805f9b34fb"
                        ]
                  )
               ]
            )
         ]
      )
"#;
        let list = parse_managed_devices(raw);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].mac, "F4:4E:FC:3F:34:72");
        assert_eq!(list[0].name, "F4:4E:FC:3F:34:72");
        assert_eq!(list[0].icon, "audio-headset");
        assert!(list[0].a2dp_sink);
    }

    #[test]
    fn parse_hcitool_scan_parses_named_and_na_devices() {
        let raw = "Scanning ...\n\tF4:4E:FC:3F:34:72\tactions BT\n\t34:6F:24:F7:97:50\tn/a\n";
        let list = parse_hcitool_scan(raw);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].mac, "F4:4E:FC:3F:34:72");
        assert_eq!(list[0].name, "actions BT");
        assert_eq!(list[1].mac, "34:6F:24:F7:97:50");
        assert_eq!(list[1].name, "34:6F:24:F7:97:50");
    }

    #[test]
    fn only_a_known_external_voice_speaker_suppresses_barge_in() {
        let mut rt = BtRuntime { mode: "source".into(), ..Default::default() };
        let pcm = AudioPcms { mac: "AA:BB:CC:DD:EE:FF".into(), a2dp: true, ..Default::default() };
        rt.set_output(Some(&pcm));
        for icon in ["", "phone", "audio-headphones", "audio-headset"] {
            rt.set_device_meta(&pcm.mac, "test", icon);
            assert!(!external_voice(&rt));
        }
        rt.set_device_meta(&pcm.mac, "test", "audio-card");
        assert!(external_voice(&rt));
        rt.route_voice = false;
        assert!(!external_voice(&rt));
        rt.route_voice = true;
        rt.set_output(Some(&AudioPcms { mac: "00:11:22:33:44:55".into(), ..pcm.clone() }));
        rt.set_device_meta(&pcm.mac, "late", "audio-card");
        assert!(!external_voice(&rt));
    }

    #[test]
    fn output_target_reflects_source_a2dp_meta_and_fallbacks() {
        let mut rt = BtRuntime::default();
        let pcm = AudioPcms {
            mac: "AA:BB:CC:DD:EE:FF".into(),
            a2dp: true,
            sco: false,
            mic: false,
            codec: "SBC-XQ".into(),
        };
        rt.set_output(Some(&pcm));
        assert_eq!(output_target_from(&rt), None, "sink mode must not expose output target");

        rt.mode = "source".into();
        let fallback = output_target_from(&rt).unwrap();
        assert_eq!(fallback.name, "Bluetooth-колонка");
        assert_eq!(fallback.icon, "speaker");
        assert_eq!(fallback.codec, "SBC-XQ");
        assert!(fallback.active);

        rt.saved.push(BtSavedDevice {
            mac: "aa:bb:cc:dd:ee:ff".into(),
            name: "JBL Charge 5".into(),
            auto_connect: true,
        });
        assert_eq!(output_target_from(&rt).unwrap().name, "JBL Charge 5");

        rt.set_device_meta("AA:BB:CC:DD:EE:FF", "AirPods Pro", "audio-headphones");
        rt.route_music = false;
        let hp = output_target_from(&rt).unwrap();
        assert_eq!(hp.name, "AirPods Pro");
        assert_eq!(hp.icon, "headphones");
        assert!(!hp.active);

        let sco_only = AudioPcms {
            mac: "AA:BB:CC:DD:EE:FF".into(),
            a2dp: false,
            sco: true,
            mic: true,
            codec: "CVSD".into(),
        };
        rt.set_output(Some(&sco_only));
        assert_eq!(output_target_from(&rt), None, "SCO-only headset must not expose music target");

        let other = AudioPcms {
            mac: "11:22:33:44:55:66".into(),
            a2dp: true,
            sco: false,
            mic: false,
            codec: "SBC".into(),
        };
        rt.set_output(Some(&other));
        let next = output_target_from(&rt).unwrap();
        assert_eq!(next.name, "Bluetooth-колонка", "changing MAC must clear cached name");
        assert_eq!(next.icon, "speaker", "changing MAC must clear cached icon");
        assert_eq!(next.codec, "SBC");
    }

    #[test]
    fn output_picker_state_deduplicates_and_excludes_active_mac() {
        let mut rt = BtRuntime {
            mode: "source".into(),
            route_music: true,
            ..Default::default()
        };
        rt.saved.push(BtSavedDevice {
            mac: "aa:bb:cc:dd:ee:ff".into(),
            name: "JBL Charge 5".into(),
            auto_connect: true,
        });
        rt.saved.push(BtSavedDevice {
            mac: "11:22:33:44:55:66".into(),
            name: "Marshall".into(),
            auto_connect: false,
        });
        rt.saved.push(BtSavedDevice {
            mac: "11-22-33-44-55-66".into(),
            name: "Duplicate Marshall".into(),
            auto_connect: true,
        });
        rt.saved.push(BtSavedDevice {
            mac: "22:33:44:55:66:77".into(),
            name: " ".into(),
            auto_connect: true,
        });
        let pcm = AudioPcms {
            mac: "AA:BB:CC:DD:EE:FF".into(),
            a2dp: true,
            sco: false,
            mic: false,
            codec: "SBC-XQ".into(),
        };
        rt.set_output(Some(&pcm));

        let st = output_picker_state_from(&rt);
        assert_eq!(st.mode, "source");
        assert_eq!(st.active.as_ref().map(|a| a.name.as_str()), Some("JBL Charge 5"));
        assert_eq!(st.saved.len(), 2);
        assert_eq!(st.saved[0].mac, "11:22:33:44:55:66");
        assert_eq!(st.saved[0].name, "Marshall");
        assert!(!st.saved[0].auto_connect);
        assert_eq!(st.saved[1].mac, "22:33:44:55:66:77");
        assert_eq!(st.saved[1].name, "22:33:44:55:66:77");
    }

    #[test]
    fn needs_classic_rediscovery_skips_already_discovered_audio_devices() {
        assert!(needs_classic_rediscovery(None));
        let le_only = DeviceInfo {
            mac: "AA:BB:CC:DD:EE:01".into(),
            name: "LE test".into(),
            ..Default::default()
        };
        assert!(needs_classic_rediscovery(Some(&le_only)));
        let classic_speaker = DeviceInfo {
            mac: "AA:BB:CC:DD:EE:02".into(),
            name: "Test Soundbar".into(),
            icon: "audio-card".into(),
            ..Default::default()
        };
        assert!(!needs_classic_rediscovery(Some(&classic_speaker)));
        let headphones = DeviceInfo {
            mac: "AA:BB:CC:DD:EE:FF".into(),
            name: "Headphones".into(),
            icon: "audio-headphones".into(),
            ..Default::default()
        };
        assert!(!needs_classic_rediscovery(Some(&headphones)));
    }
}
