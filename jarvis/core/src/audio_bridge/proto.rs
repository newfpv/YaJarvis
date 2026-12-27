//! Бинарный протокол и разбор управляющих сообщений аудиомоста.

use crate::bluetooth::AudioRole;
use serde_json::Value;

pub const HEADER_LEN: usize = 8;
pub const TS_HEADER_LEN: usize = 16;
pub const MAX_FRAME_PAYLOAD: usize = 32768;
pub const MAX_WIRE_LEN: usize = 65536;

pub const KIND_VOICE: u8 = 0x01;
pub const KIND_MUSIC: u8 = 0x02;
pub const KIND_CUE: u8 = 0x03;
pub const KIND_MIC: u8 = 0x10;

pub const FLAG_STREAM_START: u8 = 0x01;
pub const FLAG_TIMESTAMPED: u8 = 0x02;

pub const MSG_AUDIO: u8 = 0x01;
pub const MSG_CONTROL: u8 = 0x02;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlAction {
    Trigger(String),
    Cancel(String),
    Media(String), // "play_pause" | "next" | "prev"
    HouseAction { node_id: String, payload: Value },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutePlan {
    pub play_local: bool,
    pub send_bridge: bool,
    pub sync_timed: bool,
}

impl Default for RoutePlan {
    fn default() -> Self {
        Self { play_local: true, send_bridge: false, sync_timed: false }
    }
}

impl RoutePlan {
    pub(super) fn from_flags(local: bool, bridge: bool, sync_timed: bool) -> Self {
        if !local && !bridge {
            Self::default()
        } else {
            Self { play_local: local, send_bridge: bridge, sync_timed }
        }
    }

    pub(super) fn from_json(v: &Value) -> Option<Self> {
        let local = v.get("local").and_then(Value::as_bool)?;
        let bridge = v.get("bridge").and_then(Value::as_bool)?;
        let sync_timed = v.get("sync_timed").and_then(Value::as_bool).unwrap_or(false);
        Some(Self::from_flags(local, bridge, sync_timed))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum InboundControl {
    Defaults {
        sync_buffer_ms: Option<u64>,
        voice: Option<RoutePlan>,
        cue: Option<Option<RoutePlan>>,
        music: Option<RoutePlan>,
    },
    MicRoute {
        voice: RoutePlan,
        music: RoutePlan,
    },
    SessionMusic {
        sync_buffer_ms: Option<u64>,
        auto: bool,
        music: Option<RoutePlan>,
    },
    ClockPing {
        id: Value,
    },
    HouseRefresh,
    Action(ControlAction),
}

pub fn encode_audio_frame(kind: u8, flags: u8, channels: u8, rate: u16, seq: u16, pcm: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + pcm.len());
    out.push(kind);
    out.push(flags);
    out.push(channels);
    out.push(0u8);
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

pub fn encode_audio_frame_at(
    kind: u8,
    flags: u8,
    channels: u8,
    rate: u16,
    seq: u16,
    at_us: i64,
    pcm: &[u8],
) -> Vec<u8> {
    if at_us <= 0 {
        return encode_audio_frame(kind, flags & !FLAG_TIMESTAMPED, channels, rate, seq, pcm);
    }
    let mut out = Vec::with_capacity(TS_HEADER_LEN + pcm.len());
    out.push(kind);
    out.push(flags | FLAG_TIMESTAMPED);
    out.push(channels);
    out.push(0u8);
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&at_us.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

pub(super) fn decode_mic_pcm(raw: &[u8]) -> Option<Vec<i16>> {
    if raw.len() <= HEADER_LEN {
        return None;
    }
    let kind = raw[0];
    let channels = raw[2];
    let rate = u16::from_le_bytes([raw[4], raw[5]]);
    if kind != KIND_MIC || channels != 1 || rate != 16000 {
        return None;
    }
    let pcm = &raw[HEADER_LEN..];
    if pcm.is_empty() || pcm.len() > MAX_FRAME_PAYLOAD || pcm.len() % 2 != 0 {
        return None;
    }
    Some(pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect())
}

pub(super) fn role_stream_name(role: AudioRole) -> (&'static str, u8) {
    match role {
        AudioRole::Voice => ("voice", KIND_VOICE),
        AudioRole::SystemSound | AudioRole::Cue => ("cue", KIND_CUE),
        AudioRole::Music => ("music", KIND_MUSIC),
    }
}

pub(super) fn parse_inbound_control(payload: &[u8]) -> Option<InboundControl> {
    let v = serde_json::from_slice::<Value>(payload).ok()?;
    match v["type"].as_str().unwrap_or("") {
        "defaults" => Some(InboundControl::Defaults {
            sync_buffer_ms: v.get("sync_buffer_ms").and_then(Value::as_u64),
            voice: v.get("voice").and_then(RoutePlan::from_json),
            cue: v.get("cue").and_then(|c| {
                if c.is_null() {
                    Some(None)
                } else {
                    RoutePlan::from_json(c).map(Some)
                }
            }),
            music: v.get("music").and_then(RoutePlan::from_json),
        }),
        "mic_route" => {
            let voice = v.get("voice").and_then(RoutePlan::from_json).unwrap_or_default();
            let music = v.get("music").and_then(RoutePlan::from_json).unwrap_or(voice);
            Some(InboundControl::MicRoute { voice, music })
        }
        "session_music" => Some(InboundControl::SessionMusic {
            sync_buffer_ms: v.get("sync_buffer_ms").and_then(Value::as_u64),
            auto: v["auto"] == true,
            music: RoutePlan::from_json(&v),
        }),
        "clock_ping" => Some(InboundControl::ClockPing {
            id: v.get("id").cloned().unwrap_or(Value::Null),
        }),
        "trigger" => {
            let source = v["source"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("удалённый микрофон")
                .to_string();
            Some(InboundControl::Action(ControlAction::Trigger(source)))
        }
        "cancel" => {
            let reason = v["reason"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("удалённая кнопка")
                .to_string();
            Some(InboundControl::Action(ControlAction::Cancel(reason)))
        }
        "media" => {
            let op = v["action"].as_str()?;
            matches!(op, "play_pause" | "next" | "prev")
                .then(|| InboundControl::Action(ControlAction::Media(op.to_string())))
        }
        "house_refresh" => Some(InboundControl::HouseRefresh),
        "house_action" => {
            let node_id = v["node_id"].as_str().unwrap_or("").to_string();
            let payload = v.get("payload").cloned().unwrap_or(Value::Null);
            Some(InboundControl::Action(ControlAction::HouseAction { node_id, payload }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn route_plan_never_drops_both_outputs() {
        assert_eq!(RoutePlan::from_flags(false, false, true), RoutePlan::default());
        assert_eq!(
            RoutePlan::from_json(&json!({"local": false, "bridge": true, "sync_timed": true})),
            Some(RoutePlan { play_local: false, send_bridge: true, sync_timed: true }),
        );
        assert_eq!(RoutePlan::from_json(&json!({"local": false})), None);
    }

    #[test]
    fn encode_and_decode_frames() {
        let ts_frame = encode_audio_frame_at(KIND_MUSIC, FLAG_STREAM_START, 2, 48000, 9, 1_234_567, &[1, 2, 3, 4]);
        assert_eq!(ts_frame.len(), TS_HEADER_LEN + 4);
        assert_eq!(ts_frame[1], FLAG_STREAM_START | FLAG_TIMESTAMPED);
        assert_eq!(i64::from_le_bytes(ts_frame[8..16].try_into().unwrap()), 1_234_567);

        let plain_frame = encode_audio_frame_at(KIND_MUSIC, FLAG_STREAM_START, 2, 48000, 9, 0, &[1, 2, 3, 4]);
        assert_eq!(plain_frame.len(), HEADER_LEN + 4);
        assert_eq!(plain_frame[1], FLAG_STREAM_START);

        let mic_pcm: Vec<u8> = (0i16..160).flat_map(|s| s.to_le_bytes()).collect();
        let mic_frame = encode_audio_frame(KIND_MIC, FLAG_STREAM_START, 1, 16000, 1, &mic_pcm);
        let decoded = decode_mic_pcm(&mic_frame).unwrap();
        assert_eq!(decoded.len(), 160);
        assert_eq!(decoded[159], 159);

        // Wrong rate, wrong kind, and odd PCM byte length are rejected.
        let bad_rate = encode_audio_frame(KIND_MIC, 0, 1, 48000, 1, &mic_pcm);
        assert!(decode_mic_pcm(&bad_rate).is_none());
        let bad_kind = encode_audio_frame(KIND_VOICE, 0, 1, 16000, 1, &mic_pcm);
        assert!(decode_mic_pcm(&bad_kind).is_none());
        let odd_pcm = encode_audio_frame(KIND_MIC, 0, 1, 16000, 1, &[1, 2, 3]);
        assert!(decode_mic_pcm(&odd_pcm).is_none());
    }

    #[test]
    fn parse_inbound_control_validates_media_and_defaults() {
        assert_eq!(
            parse_inbound_control(br#"{"type":"trigger","source":"pc-1"}"#),
            Some(InboundControl::Action(ControlAction::Trigger("pc-1".into()))),
        );
        assert_eq!(
            parse_inbound_control(br#"{"type":"trigger","source":"   "}"#),
            Some(InboundControl::Action(ControlAction::Trigger("удалённый микрофон".into()))),
        );
        assert_eq!(
            parse_inbound_control(r#"{"type":"cancel","reason":"кнопка ПК"}"#.as_bytes()),
            Some(InboundControl::Action(ControlAction::Cancel("кнопка ПК".into()))),
        );
        assert_eq!(
            parse_inbound_control(br#"{"type":"cancel"}"#),
            Some(InboundControl::Action(ControlAction::Cancel("удалённая кнопка".into()))),
        );
        assert_eq!(
            parse_inbound_control(br#"{"type":"media","action":"play_pause"}"#),
            Some(InboundControl::Action(ControlAction::Media("play_pause".into()))),
        );
        assert_eq!(parse_inbound_control(br#"{"type":"media","action":"delete_all"}"#), None);
        assert_eq!(parse_inbound_control(br#"{"type":"media"}"#), None);
        assert_eq!(parse_inbound_control(b"not-json"), None);
    }
}
