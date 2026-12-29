//! Typed, data-only local home provider contract v1. No generic command transport.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
pub const MAX_DEVICES: usize = 64;
pub const MAX_PROVIDERS: usize = 8;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Light,
    Socket,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ready,
    Stale,
    Unreachable,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EffectChoice {
    pub id: String,
    pub label: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub power: bool,
    pub brightness: bool,
    pub rgb: bool,
    pub temperature_mired: Option<(u16, u16)>,
    pub effects: Vec<EffectChoice>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub on: Option<bool>,
    pub brightness: Option<u8>,
    pub rgb: Option<String>,
    pub temperature_mired: Option<u16>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    pub running: bool,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub capabilities: Capabilities,
    pub state: State,
    pub status: Status,
    pub effect: Option<Effect>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub locked: bool,
    pub devices: Vec<Device>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Power { on: bool },
    Brightness { percent: u8 },
    Rgb { hex: String },
    Temperature { mired: u16 },
    EffectStart { preset: String },
    EffectStop,
    Refresh,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlRequest {
    pub id: String,
    pub command: Command,
}
pub fn parse_control(v: crate::Value) -> Result<ControlRequest, String> {
    let req: ControlRequest =
        serde_json::from_value(v).map_err(|_| "Некорректная команда дома.")?;
    if !id(&req.id) {
        return Err("Некорректный идентификатор устройства.".into());
    }
    Ok(req)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub device: Device,
    pub confirmed: bool,
}

pub fn id(s: &str) -> bool {
    let b = s.as_bytes();
    (2..=32).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}
fn preset_id(s: &str) -> bool {
    let b = s.as_bytes();
    (2..=32).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(*c, b'-' | b'_'))
}
pub fn label(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 120 && !s.chars().any(char::is_control)
}
fn rgb(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}
fn percent(v: u8) -> bool {
    (1..=100).contains(&v)
}
impl Device {
    pub fn valid(&self) -> bool {
        let c = &self.capabilities;
        let s = &self.state;
        let mut choices = HashSet::new();
        id(&self.id)
            && label(&self.name)
            && (!matches!(self.kind, Kind::Socket)
                || (c.effects.is_empty() && self.effect.is_none()))
            && c.temperature_mired
                .is_none_or(|(lo, hi)| lo >= 1 && lo <= hi && hi <= 65279)
            && c.effects.len() <= 16
            && c.effects
                .iter()
                .all(|e| preset_id(&e.id) && label(&e.label) && choices.insert(&e.id))
            && (c.power || s.on.is_none())
            && s.brightness.is_none_or(|p| c.brightness && percent(p))
            && s.rgb.as_deref().is_none_or(|x| c.rgb && rgb(x))
            && s.temperature_mired.is_none_or(|m| {
                c.temperature_mired
                    .is_some_and(|(lo, hi)| (lo..=hi).contains(&m))
            })
            && self.effect.as_ref().is_none_or(|e| {
                !c.effects.is_empty()
                    && e.message.chars().count() <= 500
                    && !e.message.chars().any(char::is_control)
            })
    }
    pub fn permits(&self, cmd: &Command) -> bool {
        let c = &self.capabilities;
        match cmd {
            Command::Power { .. } => c.power,
            Command::Brightness { percent: p } => c.brightness && percent(*p),
            Command::Rgb { hex } => c.rgb && rgb(hex) && !hex.eq_ignore_ascii_case("#000000"),
            Command::Temperature { mired } => c
                .temperature_mired
                .is_some_and(|(lo, hi)| (lo..=hi).contains(mired)),
            Command::EffectStart { preset } => {
                matches!(self.kind, Kind::Light) && c.effects.iter().any(|e| e.id == *preset)
            }
            Command::EffectStop => matches!(self.kind, Kind::Light) && !c.effects.is_empty(),
            Command::Refresh => true,
        }
    }
}
impl Snapshot {
    pub fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        self.error.as_ref().is_none_or(|e| label(e))
            && (!self.locked || self.devices.is_empty())
            && self.devices.len() <= MAX_DEVICES
            && self.devices.iter().all(|d| d.valid() && ids.insert(&d.id))
    }
}
impl Control {
    pub fn valid_for(&self, key: &str, cmd: &Command) -> bool {
        if self.device.id != key || !self.device.valid() || !self.device.permits(cmd) {
            return false;
        }
        let state = &self.device.state;
        match cmd {
            Command::Power { on } => {
                self.confirmed && self.device.status == Status::Ready && state.on == Some(*on)
            }
            // Protocol-specific quantization/gamut may map requested value to another validated readback.
            Command::Brightness { .. } => {
                self.confirmed && self.device.status == Status::Ready && state.brightness.is_some()
            }
            Command::Rgb { .. } => {
                self.confirmed && self.device.status == Status::Ready && state.rgb.is_some()
            }
            Command::Temperature { mired } => {
                self.confirmed
                    && self.device.status == Status::Ready
                    && state.temperature_mired == Some(*mired)
            }
            Command::Refresh => self.confirmed && self.device.status == Status::Ready,
            // Start accepts the job, not a finished scene; Stop confirms the scheduler actually stopped.
            Command::EffectStart { .. } => {
                !self.confirmed && self.device.effect.as_ref().is_some_and(|e| e.running)
            }
            Command::EffectStop => {
                self.confirmed && self.device.effect.as_ref().is_some_and(|e| !e.running)
            }
        }
    }
}

/// Optional cache-only observation metadata; no change to legacy Snapshot.
/// Age is monotonic seconds since an actual confirmed observation, not GET time.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub id: String,
    pub age_seconds: Option<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observations {
    pub devices: Vec<Observation>,
}
impl Observations {
    pub fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        self.devices.len() <= MAX_DEVICES
            && self.devices.iter().all(|d| {
                id(&d.id)
                    && ids.insert(&d.id)
                    && d.age_seconds.is_none_or(|v| v <= 30 * 24 * 60 * 60)
            })
    }
}
/// Optional, explicitly declared provider measurement extension. No commands.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryCapabilities {
    pub devices: Vec<String>,
}
impl TelemetryCapabilities {
    pub fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        self.devices.len() <= MAX_DEVICES && self.devices.iter().all(|d| id(d) && ids.insert(d))
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    Voltage,
    ActiveCurrent,
    ActivePower,
    ReactivePower,
    ApparentPower,
    RmsVoltage,
    RmsCurrent,
    RmsPower,
    Frequency,
    PowerFactor,
    CumulativeEnergyImported,
    CumulativeEnergyExported,
    PeriodicEnergyImported,
    PeriodicEnergyExported,
}
impl Metric {
    fn bounds(self) -> (&'static str, usize, i128, i128) {
        const LIM: i128 = 1_i128 << 62;
        match self {
            Self::Voltage | Self::RmsVoltage => ("V", 3, -LIM, LIM),
            Self::ActiveCurrent | Self::RmsCurrent => ("A", 3, -LIM, LIM),
            Self::ActivePower | Self::RmsPower => ("W", 3, -LIM, LIM),
            Self::ReactivePower => ("var", 3, -LIM, LIM),
            Self::ApparentPower => ("VA", 3, -LIM, LIM),
            Self::Frequency => ("Hz", 3, 0, 1_000_000),
            Self::PowerFactor => ("%", 2, -10000, 10000),
            _ => ("kWh", 6, 0, LIM),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reading {
    pub metric: Metric,
    pub unit: String,
    pub value: Option<String>,
}
impl Reading {
    fn valid(&self) -> bool {
        let (unit, decimals, min, max) = self.metric.bounds();
        if self.unit != unit {
            return false;
        }
        let Some(s) = &self.value else {
            return true;
        };
        if s.is_empty() || s.len() > 24 || !s.is_ascii() {
            return false;
        }
        let (negative, v) = s
            .strip_prefix('-')
            .map_or((false, s.as_str()), |v| (true, v));
        let (whole, frac) = match v.split_once('.') {
            Some((w, f)) if !f.is_empty() => (w, f),
            Some(_) => return false,
            None => (v, ""),
        };
        if whole.is_empty()
            || (whole.len() > 1 && whole.starts_with('0'))
            || !whole.bytes().all(|c| c.is_ascii_digit())
            || frac.len() > decimals
            || !frac.bytes().all(|c| c.is_ascii_digit())
            || frac.ends_with('0')
        {
            return false;
        }
        let Ok(w) = whole.parse::<i128>() else {
            return false;
        };
        let f = if frac.is_empty() {
            0
        } else {
            match frac.parse::<i128>() {
                Ok(n) => n,
                Err(_) => return false,
            }
        };
        let Some(raw) = w
            .checked_mul(10_i128.pow(decimals as u32))
            .and_then(|n| n.checked_add(f * 10_i128.pow((decimals - frac.len()) as u32)))
        else {
            return false;
        };
        if negative && raw == 0 {
            return false;
        }
        let raw = if negative { -raw } else { raw };
        (min..=max).contains(&raw)
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryStatus {
    Ready,
    Partial,
    Unsupported,
    Unavailable,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Telemetry {
    pub id: String,
    pub status: TelemetryStatus,
    pub readings: Vec<Reading>,
}
impl Telemetry {
    pub fn valid_for(&self, key: &str) -> bool {
        let mut seen = HashSet::new();
        if self.id != key
            || !id(key)
            || self.readings.len() > 14
            || !self
                .readings
                .iter()
                .all(|r| r.valid() && seen.insert(r.metric))
        {
            return false;
        }
        let count = self.readings.iter().filter(|r| r.value.is_some()).count();
        match self.status {
            TelemetryStatus::Ready => count > 0 && count == self.readings.len(),
            // Some declared cluster lists may have failed; even every returned
            // value can be valid in a partial response. Never invent absent values.
            TelemetryStatus::Partial => count > 0,
            TelemetryStatus::Unsupported => self.readings.is_empty(),
            TelemetryStatus::Unavailable => count == 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn optional_observations_are_bounded_and_typed() {
        let good = serde_json::json!({"devices":[{"id":"lamp-1","age_seconds":42},{"id":"socket-1","age_seconds":null}]});
        assert!(
            serde_json::from_value::<Observations>(good.clone())
                .unwrap()
                .valid()
        );
        let mut bad = good.clone();
        bad["devices"][0]["age_seconds"] = serde_json::json!(2592001);
        assert!(!serde_json::from_value::<Observations>(bad).unwrap().valid());
        let mut bad = good.clone();
        bad["devices"][1]["id"] = serde_json::json!("lamp-1");
        assert!(!serde_json::from_value::<Observations>(bad).unwrap().valid());
        let mut bad = good;
        bad["devices"][0]["age_seconds"] = serde_json::json!("1");
        assert!(serde_json::from_value::<Observations>(bad).is_err());
    }
    #[test]
    fn telemetry_strict_metric_units_status_and_numbers() {
        let good = serde_json::json!({"id":"socket-1","status":"partial","readings":[{"metric":"voltage","unit":"V","value":"230.125"},{"metric":"active_current","unit":"A","value":"-1.234"},{"metric":"reactive_power","unit":"var","value":null}]});
        let t: Telemetry = serde_json::from_value(good.clone()).unwrap();
        assert!(t.valid_for("socket-1"));
        assert!(!t.valid_for("socket-2"));
        for (metric, unit, value) in [
            ("voltage", "W", "230"),
            ("frequency", "Hz", "1000.001"),
            ("power_factor", "%", "100.1"),
            ("cumulative_energy_imported", "kWh", "-1"),
            ("voltage", "V", "1e2"),
            ("voltage", "V", "00"),
            ("voltage", "V", "1.000"),
            ("voltage", "V", "-0"),
            ("voltage", "V", "999999999999999999999999"),
        ] {
            let raw = serde_json::json!({"id":"socket-1","status":"ready","readings":[{"metric":metric,"unit":unit,"value":value}]});
            assert!(
                !serde_json::from_value::<Telemetry>(raw)
                    .unwrap()
                    .valid_for("socket-1")
            );
        }
        let mut bad = good.clone();
        bad["status"] = serde_json::json!("ready");
        assert!(
            !serde_json::from_value::<Telemetry>(bad)
                .unwrap()
                .valid_for("socket-1")
        );
        let mut bad = good.clone();
        bad["readings"][1] = bad["readings"][0].clone();
        assert!(
            !serde_json::from_value::<Telemetry>(bad)
                .unwrap()
                .valid_for("socket-1")
        );
        let mut bad = good;
        bad["on"] = serde_json::json!(true);
        assert!(serde_json::from_value::<Telemetry>(bad).is_err());
        assert!(
            !TelemetryCapabilities {
                devices: vec!["socket-1".into(), "socket-1".into()]
            }
            .valid()
        );
    }
    #[test]
    fn no_unknown_commands_or_fields() {
        for raw in [
            r#"{"type":"power","on":true,"cluster":6}"#,
            r#"{"type":"arbitrary","command":0}"#,
            r#"{"type":"brightness","percent":"50"}"#,
        ] {
            assert!(serde_json::from_str::<Command>(raw).is_err());
        }
    }
    #[test]
    fn bounded_state_and_socket_rules() {
        let mut d = Device {
            id: "light-1".into(),
            name: "Лента".into(),
            kind: Kind::Light,
            capabilities: Capabilities {
                power: true,
                brightness: true,
                rgb: true,
                temperature_mired: Some((153, 500)),
                effects: vec![EffectChoice {
                    id: "reading".into(),
                    label: "Чтение".into(),
                }],
            },
            state: State::default(),
            status: Status::Stale,
            effect: None,
        };
        assert!(d.valid() && d.permits(&Command::Brightness { percent: 1 }));
        assert!(
            !d.permits(&Command::Brightness { percent: 0 })
                && !d.permits(&Command::Rgb {
                    hex: "#000000".into()
                })
                && !d.permits(&Command::Temperature { mired: 501 })
        );
        assert!(d.permits(&Command::EffectStart {
            preset: "reading".into()
        }));
        assert!(preset_id("new_year") && !id("new_year"));
        assert!(
            !Snapshot {
                locked: false,
                devices: vec![d.clone(), d.clone()],
                error: None
            }
            .valid()
        );
        assert!(
            !Snapshot {
                locked: true,
                devices: vec![d.clone()],
                error: None
            }
            .valid()
        );
        d.kind = Kind::Socket;
        assert!(
            !d.valid()
                && !d.permits(&Command::EffectStart {
                    preset: "reading".into()
                })
        );
        d.capabilities.effects.clear();
        assert!(d.valid());
        d.state.brightness = Some(0);
        assert!(!d.valid());
    }
    #[test]
    fn contradictory_confirmation_fails() {
        let mut d = Device {
            id: "light-1".into(),
            name: "Light".into(),
            kind: Kind::Light,
            capabilities: Capabilities {
                power: true,
                brightness: true,
                rgb: true,
                temperature_mired: Some((153, 500)),
                effects: vec![EffectChoice {
                    id: "reading".into(),
                    label: "Reading".into(),
                }],
            },
            state: State::default(),
            status: Status::Ready,
            effect: None,
        };
        let check = |d: Device, confirmed, cmd: Command| {
            Control {
                device: d,
                confirmed,
            }
            .valid_for("light-1", &cmd)
        };
        assert!(!check(d.clone(), true, Command::Power { on: true }));
        d.state.on = Some(false);
        assert!(!check(d.clone(), true, Command::Power { on: true }));
        assert!(check(d.clone(), true, Command::Power { on: false }));
        assert!(!check(d.clone(), true, Command::Brightness { percent: 70 }));
        d.state.brightness = Some(69);
        assert!(check(d.clone(), true, Command::Brightness { percent: 70 }));
        d.state.temperature_mired = Some(300);
        assert!(!check(d.clone(), true, Command::Temperature { mired: 301 }));
        assert!(!check(
            d.clone(),
            false,
            Command::EffectStart {
                preset: "reading".into()
            }
        ));
        d.effect = Some(Effect {
            running: true,
            message: "Accepted".into(),
        });
        assert!(check(
            d.clone(),
            false,
            Command::EffectStart {
                preset: "reading".into()
            }
        ));
        assert!(!check(d.clone(), true, Command::EffectStop));
        d.effect.as_mut().unwrap().running = false;
        assert!(check(d, true, Command::EffectStop));
    }
}
