//! Versioned Classic streaming speech-to-text over the existing process RPC.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

pub const CAPABILITY: &str = "stt_stream";
pub const VERSION: u16 = 1;
pub const OPEN: &str = "stt.stream.open";
pub const FEED: &str = "stt.stream.feed";
pub const END: &str = "stt.stream.end";
pub const CANCEL: &str = "stt.stream.cancel";
pub const RATE: u32 = 16_000;
pub const MAX_FRAME_SAMPLES: u32 = 1600;
pub const MAX_SAMPLES: u32 = 46 * RATE;
pub const MAX_TEXT_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    PcmS16le,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Open {
    pub session: u64,
    pub version: u16,
    pub format: Format,
    pub rate: u32,
    pub channels: u8,
    pub max_frame_samples: u32,
    pub max_samples: u32,
    pub model: String,
    pub language: String,
}

impl Open {
    /// Checks the entire v1 offer before the provider allocates a decoder.
    pub fn supported(&self) -> bool {
        self.session != 0
            && self.version == VERSION
            && self.format == Format::PcmS16le
            && self.rate == RATE
            && self.channels == 1
            && (1..=MAX_FRAME_SAMPLES).contains(&self.max_frame_samples)
            && (self.max_frame_samples..=MAX_SAMPLES).contains(&self.max_samples)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OpenReply {
    Ready { session: u64, version: u16 },
    Unsupported,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Audio {
    pub session: u64,
    pub offset: u32,
    pub samples: u32,
    pub pcm: String,
}

impl Audio {
    pub fn from_pcm(session: u64, offset: u32, pcm: &[i16]) -> Result<Self, &'static str> {
        if pcm.is_empty() || pcm.len() > MAX_FRAME_SAMPLES as usize {
            return Err("invalid_frame_length");
        }
        let samples = pcm.len() as u32;
        if offset > MAX_SAMPLES - samples {
            return Err("audio_limit");
        }
        let bytes: Vec<u8> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
        Ok(Self {
            session,
            offset,
            samples,
            pcm: STANDARD.encode(bytes),
        })
    }

    /// Validate the declared length, continuity and negotiated limits before decoding.
    pub fn decode(&self, offer: &Open, expected_offset: u32) -> Result<Vec<i16>, &'static str> {
        if self.session != offer.session || self.offset != expected_offset {
            return Err("unexpected_offset_or_session");
        }
        if !(1..=offer.max_frame_samples.min(MAX_FRAME_SAMPLES)).contains(&self.samples) {
            return Err("invalid_frame_length");
        }
        if self
            .offset
            .checked_add(self.samples)
            .is_none_or(|end| end > offer.max_samples.min(MAX_SAMPLES))
        {
            return Err("audio_limit");
        }
        let length = self.samples as usize * 2;
        if self.pcm.len() != length.div_ceil(3) * 4 {
            return Err("invalid_pcm");
        }
        let bytes = STANDARD.decode(&self.pcm).map_err(|_| "invalid_pcm")?;
        if bytes.len() != length {
            return Err("invalid_pcm");
        }
        Ok(bytes
            .chunks_exact(2)
            .map(|v| i16::from_le_bytes([v[0], v[1]]))
            .collect())
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Ack {
    pub session: u64,
    pub received: u32,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct End {
    pub session: u64,
    pub samples: u32,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Final {
    pub session: u64,
    pub samples: u32,
    /// An empty string is a successful no-speech result.
    pub text: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Cancel {
    pub session: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer() -> Open {
        Open {
            session: 7,
            version: VERSION,
            format: Format::PcmS16le,
            rate: RATE,
            channels: 1,
            max_frame_samples: MAX_FRAME_SAMPLES,
            max_samples: MAX_SAMPLES,
            model: String::new(),
            language: String::new(),
        }
    }

    #[test]
    fn exact_signed_pcm_and_partial_block() {
        let input = [i16::MIN, 0x0102, i16::MAX];
        let frame = Audio::from_pcm(7, 320, &input).unwrap();
        assert_eq!(frame.pcm, "AIACAf9/");
        assert_eq!(frame.decode(&offer(), 320).unwrap(), input);
        assert_eq!(
            frame.decode(&offer(), 319),
            Err("unexpected_offset_or_session")
        );
        assert!(Audio::from_pcm(7, 0, &[]).is_err());
    }

    #[test]
    fn negotiation_and_input_bounds() {
        let mut open = offer();
        assert!(open.supported());
        open.version += 1;
        assert!(!open.supported());
        open.version = VERSION;
        open.channels = 2;
        assert!(!open.supported());
        open.channels = 1;
        open.max_samples = 1600;
        let mut frame = Audio::from_pcm(7, 1599, &[1, 2]).unwrap();
        assert_eq!(frame.decode(&open, 1599), Err("audio_limit"));
        frame.offset = 0;
        frame.pcm.truncate(4);
        assert_eq!(frame.decode(&open, 0), Err("invalid_pcm"));
        assert!(
            serde_json::from_value::<OpenReply>(serde_json::json!({"status":"future"})).is_err()
        );
    }
}
