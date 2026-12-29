//! Streaming voice playback reference, reduced to the 16 kHz microphone rate.
//!
//! At 48 kHz, picking every third sample aliases the output's 8–12 kHz
//! harmonics into 4–8 kHz, precisely where AEC compares the capture. Filter
//! before decimating; retain both phase and filter history across writes.

use std::collections::VecDeque;

const RATE: usize = 16000;
const CUTOFF_HZ: f64 = 7000.0;

#[derive(Default)]
pub struct RenderResampler {
    rate: usize,
    phase: usize,
    taps: Vec<f32>,
    history: Vec<f32>,
    pos: usize,
}

impl RenderResampler {
    pub fn reset(&mut self) {
        self.phase = 0;
        self.pos = 0;
        self.history.fill(0.0);
    }

    fn set_rate(&mut self, rate: usize) {
        if self.rate == rate {
            return;
        }
        self.rate = rate;
        self.taps.clear();
        // Keep the 16 kHz path bit-exact. At 48 kHz this is 61 taps
        // (~0.625 ms delay), computed at output rate only.
        if rate > RATE {
            let n = (rate / 800).clamp(15, 127) | 1;
            let mid = (n - 1) as f64 / 2.0;
            let fc = CUTOFF_HZ / rate as f64;
            let h: Vec<f64> = (0..n)
                .map(|k| {
                    let t = k as f64 - mid;
                    let a = std::f64::consts::TAU * k as f64 / (n - 1) as f64;
                    let sinc = if t == 0.0 {
                        2.0 * fc
                    } else {
                        (std::f64::consts::TAU * fc * t).sin() / (std::f64::consts::PI * t)
                    };
                    sinc * (0.42 - 0.5 * a.cos() + 0.08 * (2.0 * a).cos())
                })
                .collect();
            let sum: f64 = h.iter().sum();
            self.taps.extend(h.iter().map(|x| (x / sum) as f32));
        }
        self.history.resize(self.taps.len(), 0.0);
        self.reset();
    }

    /// Reference PCM uses s16le mono frames, already shaped/resampled by the player.
    /// No batching latency: emits floor(total_samples * 16000 / rate) samples.
    pub fn append(&mut self, pcm: &[u8], rate: usize, mut emit: impl FnMut(i16)) {
        if rate == 0 {
            return;
        }
        self.set_rate(rate);
        for pair in pcm.chunks_exact(2) {
            let sample = i16::from_le_bytes([pair[0], pair[1]]);
            if !self.history.is_empty() {
                self.history[self.pos] = f32::from(sample);
                self.pos += 1;
                if self.pos == self.history.len() {
                    self.pos = 0;
                }
            }
            self.phase += RATE;
            if self.phase < rate {
                continue;
            }

            let value = if self.taps.is_empty() {
                sample
            } else {
                // Both slices traverse the ring in chronological order. The
                // symmetric FIR has the same response in either direction.
                let samples = self.history[self.pos..]
                    .iter()
                    .chain(&self.history[..self.pos]);
                self.taps
                    .iter()
                    .zip(samples)
                    .map(|(h, x)| h * x)
                    .sum::<f32>()
                    .round()
                    .clamp(-32768.0, 32767.0) as i16
            };
            // Player normally renders at >=16 kHz. For a lower-rate route
            // still keep its reference clock (sample-and-hold), not underflow.
            while self.phase >= rate {
                self.phase -= rate;
                emit(value);
            }
        }
    }
}

/// A capture tick has elapsed even if the speaker has only a partial frame
/// left. Send the available prefix once; pad the missing portion with silence.
/// Never prepend stale reference samples to audio from a later playback gap.
pub(crate) fn take_render_frame<const N: usize>(
    queue: &mut VecDeque<i16>,
) -> Option<([f32; N], f32)> {
    if queue.is_empty() {
        return None;
    }
    let count = queue.len().min(N);
    let mut frame = [0.0; N];
    let mut power = 0.0;
    for (dst, sample) in frame.iter_mut().zip(queue.drain(..count)) {
        *dst = f32::from(sample);
        power += *dst * *dst;
    }
    Some((frame, (power / N as f32).sqrt()))
}

pub(crate) fn capture_saturated(raw: f32, high_passed: f32) -> bool {
    // The high-pass filter can remove a near-clipped plateau, but cannot undo
    // microphone/gain distortion. AEC must know that the original saturated.
    raw.abs() >= 32700.0 || high_passed.abs() >= 32700.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|x| x.to_le_bytes()).collect()
    }
    fn tone(rate: usize, hz: f64, amp: f64) -> Vec<i16> {
        (0..rate)
            .map(|i| {
                (amp * (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin()).round() as i16
            })
            .collect()
    }
    fn convert(samples: &[i16], rate: usize) -> Vec<i16> {
        let mut r = RenderResampler::default();
        let mut out = vec![];
        r.append(&pcm(samples), rate, |x| out.push(x));
        out
    }
    fn rms(samples: &[i16]) -> f64 {
        (samples.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
    }
    #[test]
    fn rejects_folded_out_of_band_render_while_preserving_voice_band() {
        for hz in [9000., 10000., 11000.] {
            let src = tone(48000, hz, 12000.);
            let baseline: Vec<i16> = src.iter().skip(2).step_by(3).copied().collect();
            let filtered = convert(&src, 48000);
            let db = 20.0
                * (rms(&filtered[320..]) / rms(&baseline[320..]))
                    .max(1e-8)
                    .log10();
            eprintln!("{hz}Hz alias reduction {db:.2} dB");
            assert!(db <= -30., "{hz}Hz alias reduction {db:.2} dB");
        }
        for hz in [135., 1000., 3000., 5000., 6000.] {
            let src = tone(48000, hz, 12000.);
            let filtered = convert(&src, 48000);
            let db = 20.0 * (rms(&filtered[320..]) / rms(&src[960..])).log10();
            eprintln!("{hz}Hz passband {db:.2} dB");
            assert!((-1.5..=0.25).contains(&db), "{hz}Hz passband {db:.2} dB");
        }
    }

    #[test]
    fn exact_rate_ratio_packet_independence_and_bounded_group_delay() {
        let src = tone(48000, 3000., 5000.);
        let complete = convert(&src, 48000);
        let mut r = RenderResampler::default();
        let mut out = vec![];
        for part in src.chunks(113) {
            r.append(&pcm(part), 48000, |x| out.push(x));
        }
        assert_eq!(out.len(), RATE);
        assert_eq!(out, complete);
        let mut stamp = [0; 480];
        stamp[0] = 10000;
        let impulse = convert(&stamp, 48000);
        let idx = impulse
            .iter()
            .enumerate()
            .max_by_key(|(_, x)| x.unsigned_abs())
            .unwrap()
            .0;
        eprintln!("FIR impulse-peak latency = {:.3}ms", idx as f64 / 16.);
        assert!(idx <= 16, "added reference delay must be <= 1 ms at 48k");
        assert_eq!(convert(&src[..480], 16000), src[..480]);
        assert_eq!(convert(&src[..480], 24000).len(), 320);
        assert_eq!(convert(&src[..480], 8000).len(), 960);
    }

    #[test]
    fn partial_render_tail_is_consumed_once_and_next_frame_starts_at_its_own_sample() {
        let mut queue = VecDeque::from(vec![1200; 80]);
        let (one, level) = take_render_frame::<160>(&mut queue).unwrap();
        assert_eq!(&one[..80], &[1200.; 80]);
        assert_eq!(&one[80..], &[0.; 80]);
        assert!((level - 1200.0 / 2f32.sqrt()).abs() < 0.1);
        assert!(take_render_frame::<160>(&mut queue).is_none());
        queue.extend([640; 160]);
        assert_eq!(take_render_frame::<160>(&mut queue).unwrap().0, [640.; 160]);
        assert!(queue.is_empty());
    }

    #[test]
    fn no_old_fir_tail_or_phase_after_reset() {
        let mut r = RenderResampler::default();
        let mut out = vec![];
        r.append(&pcm(&[12000; 481]), 48000, |x| out.push(x));
        r.reset();
        out.clear();
        r.append(&pcm(&[0; 480]), 48000, |x| out.push(x));
        assert_eq!(out, vec![0; 160]);
    }

    #[test]
    fn preserves_mono_mix_of_stereo_channels_without_aliasing() {
        // Stereo music/room render sent to VQE remains a mono mix at 48 kHz;
        // the additional lowpass applies to PlaybackReference's mono copy.
        let left = tone(48000, 3000., 12000.);
        let right = tone(48000, 10000., 12000.);
        let mono: Vec<i16> = left
            .iter()
            .zip(&right)
            .map(|(l, r)| ((i32::from(*l) + i32::from(*r)) / 2) as i16)
            .collect();
        let wanted = convert(&left, 48000);
        let converted = convert(&mono, 48000);
        let error: Vec<i16> = converted
            .iter()
            .zip(wanted)
            .map(|(got, w)| *got - w / 2)
            .collect();
        assert!(rms(&error[320..]) < 40.0);
    }

    #[test]
    fn raw_saturation_must_not_be_hidden_by_high_pass() {
        let raw = 32745.0f32;
        // First frame of a flat saturated signal: even the first HPF sample
        // drops below the threshold (0.975 * raw), then decays further.
        let high_passed = 0.975 * raw;
        assert!(high_passed < 32700.0);
        assert!(capture_saturated(raw, high_passed));
        assert!(capture_saturated(-32768., -12.));
        assert!(capture_saturated(30000., -32705.));
        assert!(!capture_saturated(26000., -200.));
    }
}
