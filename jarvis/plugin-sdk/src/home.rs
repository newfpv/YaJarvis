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

#[cfg(test)]
mod tests {
    use super::*;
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
