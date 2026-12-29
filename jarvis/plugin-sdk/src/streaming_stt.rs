//! Versioned Classic streaming speech-to-text over the existing process RPC.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

/// Manifest capability for API 2 providers that also support WAV transcription.
pub const CAPABILITY: &str = "stt_stream";
/// Streaming protocol version, independent of the process API version.
pub const VERSION: u16 = 1;
/// Negotiate an utterance with [Open] and [OpenReply].
pub const OPEN: &str = "stt.stream.open";
/// Submit one [Audio] frame and wait for its [Ack].
pub const FEED: &str = "stt.stream.feed";
/// Finish the utterance with [End] and receive one [Final].
pub const END: &str = "stt.stream.end";
/// Discard a session with [Cancel]. The reply is JSON null.
pub const CANCEL: &str = "stt.stream.cancel";
/// Mono PCM sample rate in Hz.
pub const RATE: u32 = 16_000;
/// Maximum samples per frame (100 ms).
pub const MAX_FRAME_SAMPLES: u32 = 1600;
/// Maximum samples per utterance, including pre-roll.
pub const MAX_SAMPLES: u32 = 46 * RATE;
/// Maximum UTF-8 byte length of [Final::text].
pub const MAX_TEXT_BYTES: usize = 16 * 1024;

/// Wire encoding for audio frames.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Signed 16-bit samples, least significant byte first.
    PcmS16le,
}

/// Offer for a single utterance on this connection.
#[derive(Debug, Deserialize, Serialize)]
pub struct Open {
    /// Nonzero ID assigned by the host.
    pub session: u64,
    /// Requested protocol version.
    pub version: u16,
    /// Encoding of each sample.
    pub format: Format,
    /// Sample rate in Hz.
    pub rate: u32,
    /// Channel count. Version 1 requires mono.
    pub channels: u8,
    /// Inclusive frame size limit.
    pub max_frame_samples: u32,
    /// Inclusive utterance size limit.
    pub max_samples: u32,
    /// Provider-specific model hint.
    pub model: String,
    /// Language hint from Classic.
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

/// The only negotiation outcome that selects WAV is [OpenReply::Unsupported].
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OpenReply {
    /// Accept the exact offer.
    Ready {
        /// Session ID from [Open].
        session: u64,
        /// Accepted protocol version.
        version: u16,
    },
    /// Decline before allocating a session or accepting any audio.
    Unsupported,
}

/// One contiguous frame. Use [Audio::decode] before accepting it.
#[derive(Deserialize, Serialize)]
pub struct Audio {
    /// Session ID from [Open].
    pub session: u64,
    /// Number of samples accepted before this frame.
    pub offset: u32,
    /// Number of samples in this frame.
    pub samples: u32,
    /// Standard padded base64 of little-endian PCM bytes.
    pub pcm: String,
}

impl std::fmt::Debug for Audio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Audio")
            .field("samples", &self.samples)
            .finish_non_exhaustive()
    }
}

impl Audio {
    /// Encode one frame at a sample offset.
    ///
    /// # Errors
    /// Rejects a zero session, empty or oversized frame, or an offset
    /// that would put the frame beyond [MAX_SAMPLES].
    pub fn from_pcm(session: u64, offset: u32, pcm: &[i16]) -> Result<Self, &'static str> {
        if session == 0 {
            return Err("unexpected_offset_or_session");
        }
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
    ///
    /// # Errors
    /// Rejects an unsupported offer, mismatched session, discontinuity, exceeded limit,
    /// malformed base64, or a byte count inconsistent with the declared samples.
    pub fn decode(&self, offer: &Open, expected_offset: u32) -> Result<Vec<i16>, &'static str> {
        if self.session == 0 || self.session != offer.session || self.offset != expected_offset {
            return Err("unexpected_offset_or_session");
        }
        if !offer.supported() {
            return Err("unsupported_offer");
        }
        if !(1..=offer.max_frame_samples).contains(&self.samples) {
            return Err("invalid_frame_length");
        }
        if self
            .offset
            .checked_add(self.samples)
            .is_none_or(|end| end > offer.max_samples)
        {
            return Err("audio_limit");
        }
        let length = self.samples as usize * 2;
        if self.pcm.len() != length.div_ceil(3) * 4 {
            return Err("invalid_pcm");
        }
        let bytes = STANDARD.decode(&self.pcm).map_err(|_| "invalid_pcm")?;
        let (samples, remainder) = bytes.as_chunks::<2>();
        if !remainder.is_empty() || samples.len() != self.samples as usize {
            return Err("invalid_pcm");
        }
        Ok(samples.iter().copied().map(i16::from_le_bytes).collect())
    }
}

/// Receipt for all samples up to a given offset.
#[derive(Debug, Deserialize, Serialize)]
pub struct Ack {
    /// Session ID from [Open].
    pub session: u64,
    /// Cumulative sample count, including this frame.
    pub received: u32,
}

/// Request the final transcript after all frames were acknowledged.
#[derive(Debug, Deserialize, Serialize)]
pub struct End {
    /// Session ID from [Open].
    pub session: u64,
    /// Total samples acknowledged by the provider.
    pub samples: u32,
}

/// The single result of a matching [End] request.
#[derive(Deserialize, Serialize)]
pub struct Final {
    /// Session ID from [Open].
    pub session: u64,
    /// Total samples processed, copied from [End].
    pub samples: u32,
    /// An empty string is a successful no-speech result.
    pub text: String,
}

impl std::fmt::Debug for Final {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Final")
            .field("samples", &self.samples)
            .finish_non_exhaustive()
    }
}

/// Idempotent request to stop work and release one session.
#[derive(Debug, Deserialize, Serialize)]
pub struct Cancel {
    /// Session ID from [Open].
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
    fn zero_session_is_never_valid() {
        assert!(Audio::from_pcm(0, 0, &[1]).is_err());
        let mut open = offer();
        let mut frame = Audio::from_pcm(7, 0, &[1]).unwrap();
        open.session = 0;
        frame.session = 0;
        assert!(frame.decode(&open, 0).is_err());
    }

    #[test]
    fn debug_omits_voice_and_text() {
        let frame = Audio::from_pcm(7, 0, &[42]).unwrap();
        let result = Final {
            session: 7,
            samples: 1,
            text: "private transcript".into(),
        };
        assert!(!format!("{frame:?}").contains(&frame.pcm));
        assert!(!format!("{result:?}").contains(&result.text));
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
    fn decode_requires_supported_negotiation() {
        let frame = Audio::from_pcm(7, 0, &[1]).unwrap();
        for invalid in [
            Open {
                version: VERSION + 1,
                ..offer()
            },
            Open {
                rate: 8000,
                ..offer()
            },
            Open {
                channels: 2,
                ..offer()
            },
            Open {
                max_samples: MAX_SAMPLES + 1,
                ..offer()
            },
            Open {
                max_frame_samples: MAX_FRAME_SAMPLES + 1,
                ..offer()
            },
        ] {
            assert!(!invalid.supported());
            assert!(frame.decode(&invalid, 0).is_err());
        }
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
