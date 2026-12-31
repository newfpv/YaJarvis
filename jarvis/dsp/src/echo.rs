//! Полнодуплексная очистка голоса на базе WebRTC AEC3 и шумоподавления (`sonora-aec3` + `sonora-ns`).
//! Работает строго по кадрам 10 мс (160 отсчётов @ 16 кГц) при любой нарезке пакетов с микрофона.

use std::collections::VecDeque;

use sonora_aec3::{
    block::Block,
    block_framer::BlockFramer,
    block_processor::BlockProcessor,
    common::{BLOCK_SIZE, FRAME_SIZE, SUB_FRAME_LENGTH},
    config::EchoCanceller3Config,
    frame_blocker::FrameBlocker,
};
use sonora_ns::{
    config::{OVERLAP_SIZE, SuppressionLevel},
    noise_suppressor::NoiseSuppressor,
};

/// Число отсчётов в одном кадре обработки (10 мс при 16 кГц).
pub const FRAME_SAMPLES: usize = FRAME_SIZE;
const SUB_FRAME: usize = SUB_FRAME_LENGTH;
const SAMPLE_RATE_HZ: usize = 16_000;
const MAX_RENDER_QUEUE: usize = SAMPLE_RATE_HZ * 640 / 1000;
const ECHO_TAIL_FRAMES: u16 = 25;
// AEC3 delays the signal by one block in the framer and one in the synthesis filter.
const AEC_DELAY: usize = 2 * BLOCK_SIZE;
const HPF_ALPHA: f32 = 0.975;

/// Метрики и состояние эхо-/шумоподавления за обработанный пакет микрофона.
#[derive(Clone, Copy, Debug, Default)]
pub struct CaptureStats {
    pub in_rms: f32,
    pub out_rms: f32,
    pub render_rms: f32,
    pub erle_db: f32,
    pub delay_ms: i32,
    /// Эхо надо остерегаться: колонка звучит, и прошивка сама его не убрала.
    pub echo_active: bool,
    pub converged: bool,
    /// Прошивка убрала эхо сама, звук идёт мимо AEC3.
    pub firmware_clean: bool,
}

/// Positive local acoustic evidence that a confirmed onset is the speaker's echo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EchoEvidence {
    Waveform,
    SpectralTrajectory,
}

// When bypassing a filter keep both paths sample-aligned. Even a one-sample
// mismatch colours consonants when the paths are mixed.
fn delayed<const N: usize>(
    history: &mut [f32; N],
    frame: &[f32; FRAME_SAMPLES],
) -> [f32; FRAME_SAMPLES] {
    let mut out = [0.0; FRAME_SAMPLES];
    out[..N].copy_from_slice(history);
    out[N..].copy_from_slice(&frame[..FRAME_SAMPLES - N]);
    history.copy_from_slice(&frame[FRAME_SAMPLES - N..]);
    out
}

/// Микрофонный канал VQE уже очищен. Оцениваем устойчивый фон в паузах,
/// чтобы не принимать первое слово или ответ динамика за образец шума.
struct RoomNoise {
    ns: NoiseSuppressor,
    history: [f32; OVERLAP_SIZE],
    minima: [f32; 3],
    frames: usize,
    mix: f32,
}

impl RoomNoise {
    fn new() -> Self {
        Self {
            ns: NoiseSuppressor::with_level(SuppressionLevel::K12dB),
            history: [0.0; OVERLAP_SIZE],
            minima: [0.0; 3],
            frames: 0,
            mix: 0.0,
        }
    }

    fn process(&mut self, frame: &mut [f32; FRAME_SAMPLES]) {
        let dry = delayed(&mut self.history, frame);
        // Minimum of the post-AEC signal over the last 0.5–0.75 s.
        let slot = (self.frames / 25) % self.minima.len();
        if self.frames % 25 == 0 {
            self.minima[slot] = f32::INFINITY;
        }
        let rms = (frame.iter().map(|x| x * x).sum::<f32>() / FRAME_SAMPLES as f32).sqrt();
        self.minima[slot] = self.minima[slot].min(rms);
        self.frames += 1;
        let floor = self.minima.iter().copied().fold(f32::INFINITY, f32::min);
        let target = ((floor - 16.0) / 64.0).clamp(0.0, 1.0);
        // Analyse exactly the signal being filtered, after AEC3, including its delay.
        self.ns.analyze(frame);
        self.ns.process(frame);
        let step = (target - self.mix).clamp(-0.15, 0.04) / FRAME_SAMPLES as f32;
        for (x, direct) in frame.iter_mut().zip(dry) {
            self.mix = (self.mix + step).clamp(0.0, 1.0);
            *x = direct + self.mix * (*x - direct);
        }
    }
}

/// Справляется ли прошивка с эхом сама. Её обработка видит звук динамика с карты и обычно
/// убирает его целиком. AEC3 после неё искать нечего: он ждёт эхо в полную силу и вместо него
/// стирает негромкий голос хозяина. Смотрим на остаток в микрофоне, пока колонка говорит.
#[derive(Default)]
struct FirmwareEcho {
    render: VecDeque<f32>,
    left: VecDeque<f32>,
    room: VecDeque<f32>,
    since: usize,
    clean: bool,
}

impl FirmwareEcho {
    /// Эхо приходит с задержкой до 0,2 с и ещё звучит в комнате.
    const TAIL: usize = 35;
    const KEEP: usize = 200;
    const LEARN: usize = 50;
    const CLEAN_RMS: f32 = 14.0;
    const LEAK_RMS: f32 = 24.0;

    fn percentile(levels: &VecDeque<f32>, share: usize) -> f32 {
        let n = levels.len().min(Self::KEEP);
        if n == 0 {
            return 0.0;
        }
        let mut sorted = [0.0f32; Self::KEEP];
        for (dst, &src) in sorted[..n].iter_mut().zip(levels.iter().skip(levels.len() - n)) {
            *dst = src;
        }
        let at = (n * share / 100).min(n - 1);
        *sorted[..n].select_nth_unstable_by(at, f32::total_cmp).1
    }

    fn keep(levels: &mut VecDeque<f32>, level: f32, limit: usize) {
        if levels.len() >= limit {
            levels.pop_front();
        }
        levels.push_back(level);
    }

    /// Кадр 10 мс: громкость ответа и микрофона.
    fn observe(&mut self, render_rms: f32, mic_rms: f32) -> bool {
        Self::keep(&mut self.render, render_rms, Self::TAIL);
        if mic_rms < 0.5 {
            return self.clean; // микрофон закрыт
        }
        let loud = self.render.iter().filter(|r| **r > 300.0).count();
        if loud == 0 {
            Self::keep(&mut self.room, mic_rms, Self::KEEP);
        } else if loud >= Self::TAIL / 2 {
            Self::keep(&mut self.left, mic_rms, Self::KEEP);
            self.since += 1;
            if self.left.len() >= Self::LEARN && self.since >= 10 {
                self.since = 0;
                // Короткая команда поверх ответа занимает меньше трети окна и оценку не портит.
                let left = Self::percentile(&self.left, 70);
                let room = Self::percentile(&self.room, 50);
                self.clean = left < if self.clean {
                    Self::LEAK_RMS.max(room * 2.5)
                } else {
                    Self::CLEAN_RMS.max(room * 1.6)
                };
            }
        }
        self.clean
    }

    fn distrust(&mut self) {
        self.clean = false;
        self.left.clear();
        self.since = 0;
    }
}

/// Потоковый процессор речи для Станции. При молчащем динамике AEC3 спит.
pub struct VoiceProcessor {
    aec3: BlockProcessor,
    render_blocker: FrameBlocker,
    capture_blocker: FrameBlocker,
    capture_framer: BlockFramer,
    noise: RoomNoise,
    dry_history: [f32; AEC_DELAY],
    render_block: Block,
    capture_block: Block,
    out_sub: Vec<Vec<Vec<f32>>>,
    hp_last: f32,
    hp_y: f32,
    render_q: VecDeque<i16>,
    cap_in: VecDeque<i16>,
    aec_running: bool,
    echo_tail_frames: u16,
    echo_frames: u32,
    echo_probe: Option<crate::echo_coherence::RenderCoherence>,
    firmware: FirmwareEcho,
    /// Доля звука мимо AEC3: переключаемся плавно, за один кадр.
    direct: f32,
}

impl Default for VoiceProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceProcessor {
    /// Создаёт процессор с настройками для 16 кГц моно (Миди ARM64 и Лайт ARMv7).
    pub fn new() -> Self {
        let mut cfg = EchoCanceller3Config::default();
        cfg.delay.delay_headroom_samples = 32;
        // React to the start of a local syllable in 16 ms. Only relax the
        // high-band mask when AEC3 has identified near-end speech.
        cfg.suppressor.dominant_nearend_detection.trigger_threshold = 4;
        cfg.suppressor.dominant_nearend_detection.enr_threshold = 0.6;
        cfg.suppressor.nearend_tuning.mask_hf.enr_transparent = 0.3;
        cfg.suppressor.nearend_tuning.mask_hf.enr_suppress = 0.7;
        Self {
            aec3: BlockProcessor::new(&cfg, SAMPLE_RATE_HZ, 1, 1),
            render_blocker: FrameBlocker::new(1, 1),
            capture_blocker: FrameBlocker::new(1, 1),
            capture_framer: BlockFramer::new(1, 1),
            noise: RoomNoise::new(),
            dry_history: [0.0; AEC_DELAY],
            render_block: Block::new(1, 1),
            capture_block: Block::new(1, 1),
            out_sub: vec![vec![vec![0.0f32; SUB_FRAME]]],
            hp_last: 0.0,
            hp_y: 0.0,
            render_q: VecDeque::with_capacity(MAX_RENDER_QUEUE),
            cap_in: VecDeque::with_capacity(FRAME_SAMPLES * 4),
            aec_running: false,
            echo_tail_frames: 0,
            echo_frames: 0,
            echo_probe: None,
            firmware: FirmwareEcho::default(),
            direct: 0.0,
        }
    }

    /// Справлялась ли прошивка с эхом сама в прошлом разговоре: не учимся заново с каждого ответа.
    pub fn trust_firmware(&mut self, clean: bool) {
        self.firmware.clean = clean;
    }

    pub fn firmware_clean(&self) -> bool {
        self.firmware.clean
    }

    /// В микрофоне нашёлся голос самой колонки: снова чистим через AEC3.
    pub fn distrust_firmware(&mut self) {
        self.firmware.distrust();
    }

    /// Подаёт референс воспроизведённого звука динамика (моно 16 кГц).
    pub fn feed_render(&mut self, pcm_16k: &[i16]) {
        if pcm_16k.is_empty() {
            return;
        }
        let overflow = (self.render_q.len() + pcm_16k.len()).saturating_sub(MAX_RENDER_QUEUE);
        if overflow > 0 {
            let drop_n = overflow.min(self.render_q.len());
            self.render_q.drain(..drop_n);
        }
        if pcm_16k.len() > MAX_RENDER_QUEUE {
            self.render_q
                .extend(&pcm_16k[pcm_16k.len() - MAX_RENDER_QUEUE..]);
        } else {
            self.render_q.extend(pcm_16k);
        }
    }

    /// Сбрасывает очередь референса при новом потоке ответа, сохраняя сходимость AEC3.
    pub fn reset_playback(&mut self) {
        self.render_q.clear();
        // Do not discard acoustic reference history on player generation
        // changes: prior reply samples can still be in the room/ALSA/VQE
        // delay line. The bounded probe advances every capture tick and old
        // samples expire naturally; the next voice session owns a fresh VP.
        // The AEC queue itself remains reset to prevent stale writes.
    }

    /// Only the foreground voice session awaiting local barge-in confirmation
    /// needs residual-echo evidence. Other DSP consumers stay unchanged.
    pub fn set_echo_probe(&mut self, enabled: bool) {
        if enabled {
            self.echo_probe.get_or_insert_with(Default::default);
        } else {
            self.echo_probe = None;
        }
    }

    /// Called only on an otherwise-confirmed local interruption candidate.
    /// No audio delay, no raw capture logging and no change to AEC/NS gains.
    pub fn residual_echo_evidence(&mut self, delay_ms: i32, weak_cancellation: bool) -> Option<EchoEvidence> {
        let dsp_delay_ms = (AEC_DELAY + OVERLAP_SIZE) as f32 * 1000.0 / SAMPLE_RATE_HZ as f32;
        let probe = self.echo_probe.as_mut()?;
        if probe.likely_echo(delay_ms, dsp_delay_ms) {
            Some(EchoEvidence::Waveform)
        } else if weak_cancellation && probe.likely_distorted_echo(delay_ms, dsp_delay_ms) {
            Some(EchoEvidence::SpectralTrajectory)
        } else {
            None
        }
    }

    /// Передаёт внешнюю оценку задержки тракта в AEC3 (в миллисекундах).
    pub fn set_stream_delay_ms(&mut self, delay_ms: i32) {
        self.aec3.set_audio_buffer_delay(delay_ms);
    }

    fn feed_render_frame_to_aec3(&mut self, frame: &[f32; FRAME_SAMPLES]) {
        for sub in frame.chunks_exact(SUB_FRAME) {
            self.render_blocker
                .insert_sub_frame_and_extract_block(&[vec![sub]], &mut self.render_block);
            self.aec3.buffer_render(&self.render_block);
            if self.render_blocker.is_block_available() {
                self.render_blocker.extract_block(&mut self.render_block);
                self.aec3.buffer_render(&self.render_block);
            }
        }
    }

    fn pop_render_frame(&mut self) -> Option<([f32; FRAME_SAMPLES], f32)> {
        crate::render::take_render_frame(&mut self.render_q)
    }

    /// Обрабатывает очередной чанк с микрофона (любой длины), выдавая 0 или более 10 мс кадров в `out`.
    pub fn process_capture(
        &mut self,
        input: &[i16],
        out: &mut Vec<i16>,
        playback_active: bool,
    ) -> CaptureStats {
        out.clear();
        self.cap_in.extend(input);

        let mut frames_processed = 0usize;
        let mut in_pow_sum = 0.0f32;
        let mut out_pow_sum = 0.0f32;
        let mut render_pow_sum = 0.0f32;
        let mut render_count = 0usize;

        while self.cap_in.len() >= FRAME_SAMPLES {
            let mut hpf = [0.0f32; FRAME_SAMPLES];
            let mut in_pow = 0.0f32;
            let mut saturated = false;
            for (dst, s) in hpf.iter_mut().zip(self.cap_in.drain(..FRAME_SAMPLES)) {
                let x = f32::from(s);
                self.hp_y = HPF_ALPHA * (self.hp_y + x - self.hp_last);
                self.hp_last = x;
                in_pow += self.hp_y * self.hp_y;
                if crate::render::capture_saturated(x, self.hp_y) {
                    saturated = true;
                }
                *dst = self.hp_y;
            }
            in_pow_sum += in_pow / FRAME_SAMPLES as f32;
            let mic_rms = (in_pow / FRAME_SAMPLES as f32).sqrt();

            // One render frame per mic frame. Playing two frames to "catch up"
            // changes the measured delay and breaks cancellation on bursty writes.
            let render = self.pop_render_frame();
            let mut aec_out = delayed(&mut self.dry_history, &hpf);
            let dry = aec_out;
            let clean = self.firmware.observe(render.map_or(0.0, |(_, level)| level), mic_rms);
            if let Some((_, r_rms)) = render {
                render_pow_sum += r_rms * r_rms;
                render_count += 1;
            }
            if render.is_some_and(|(_, level)| level > 60.0) {
                self.echo_tail_frames = ECHO_TAIL_FRAMES;
                self.echo_frames = self.echo_frames.saturating_add(1);
            } else {
                self.echo_tail_frames = self.echo_tail_frames.saturating_sub(1);
            }
            let active = self.echo_tail_frames != 0 || (playback_active && render.is_some());
            if active || self.aec_running {
                let r_frame = render.map_or([0.0; FRAME_SAMPLES], |(f, _)| f);
                self.feed_render_frame_to_aec3(&r_frame);
                let filtered = self.cancel_echo(&hpf, saturated);
                if self.aec_running && active {
                    aec_out = filtered;
                } else {
                    // The first AEC frame contains samples from before the pause.
                    // Keep the delayed mic until fresh samples reach the output.
                    for (i, (x, wet)) in aec_out.iter_mut().zip(filtered).enumerate() {
                        let mix = if active {
                            i.saturating_sub(AEC_DELAY) as f32 / (FRAME_SAMPLES - AEC_DELAY) as f32
                        } else {
                            1.0 - i as f32 / FRAME_SAMPLES as f32
                        };
                        *x += mix * (wet - *x);
                    }
                }
            }
            let target = if clean { 1.0 } else { 0.0 };
            if self.direct > 0.0 || target > 0.0 {
                let step = (target - self.direct) / FRAME_SAMPLES as f32;
                for (x, direct) in aec_out.iter_mut().zip(dry) {
                    self.direct += step;
                    *x += self.direct * (direct - *x);
                }
                self.direct = target;
            }
            self.aec_running = active;
            self.noise.process(&mut aec_out);

            let mut out_pow = 0.0f32;
            for &v in &aec_out {
                let clamped = v.clamp(-32768.0, 32767.0).round() as i16;
                let s = f32::from(clamped);
                out_pow += s * s;
                out.push(clamped);
            }
            if let Some(probe) = self.echo_probe.as_mut() {
                if active || playback_active {
                    let mut capture = [0.; FRAME_SAMPLES];
                    for (dst, sample) in capture.iter_mut().zip(&out[out.len() - FRAME_SAMPLES..]) {
                        *dst = f32::from(*sample);
                    }
                    // Use the exact render tick consumed by AEC, not asynchronous
                    // player writes. A missing reference tick advances the clock
                    // with zeros so prior room echo stays searchable.
                    let reference = render.map_or([0.; FRAME_SAMPLES], |(f, _)| f);
                    probe.push(&reference, &capture);
                } else {
                    probe.clear();
                }
            }
            out_pow_sum += out_pow / FRAME_SAMPLES as f32;
            frames_processed += 1;
        }

        let metrics = self.aec3.get_metrics();
        let erle_db = metrics.echo_return_loss_enhancement as f32;
        CaptureStats {
            in_rms: if frames_processed > 0 {
                (in_pow_sum / frames_processed as f32).sqrt()
            } else {
                0.0
            },
            out_rms: if frames_processed > 0 {
                (out_pow_sum / frames_processed as f32).sqrt()
            } else {
                0.0
            },
            render_rms: if render_count > 0 {
                (render_pow_sum / render_count as f32).sqrt()
            } else {
                0.0
            },
            erle_db,
            delay_ms: metrics.delay_ms,
            echo_active: self.echo_tail_frames > 0 && !self.firmware.clean,
            converged: self.echo_frames >= 15 || erle_db >= 6.0,
            firmware_clean: self.firmware.clean,
        }
    }

    fn cancel_echo(&mut self, hpf: &[f32; FRAME_SAMPLES], saturated: bool) -> [f32; FRAME_SAMPLES] {
        let mut out = [0.0; FRAME_SAMPLES];
        for (sub, dst) in hpf
            .chunks_exact(SUB_FRAME)
            .zip(out.chunks_exact_mut(SUB_FRAME))
        {
            self.capture_blocker
                .insert_sub_frame_and_extract_block(&[vec![sub]], &mut self.capture_block);
            self.aec3
                .process_capture(false, saturated, None, &mut self.capture_block);
            self.capture_framer
                .insert_block_and_extract_sub_frame(&self.capture_block, &mut self.out_sub);
            dst.copy_from_slice(&self.out_sub[0][0]);
            if self.capture_blocker.is_block_available() {
                self.capture_blocker.extract_block(&mut self.capture_block);
                self.aec3
                    .process_capture(false, saturated, None, &mut self.capture_block);
                self.capture_framer.insert_block(&self.capture_block);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_probe_keeps_delayed_actual_render_but_not_stale_veto_after_generation() {
        let mut vp = VoiceProcessor::new();
        vp.set_echo_probe(true);
        let n = 8000;
        let mut render = vec![0.; n];
        let mut seed = 17u32;
        for r in &mut render {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *r = (seed >> 16) as i16 as f32 / 4.;
        }
        // 178ms modeled by actual 164ms AEC + 14ms DSP.
        let lag = 178 * 16;
        let mut capture = vec![0.; n];
        for i in lag..n {
            capture[i] = render[i - lag] * 0.22;
        }
        for (r, c) in render.chunks(160).zip(capture.chunks(160)) {
            vp.echo_probe.as_mut().unwrap().push(r, c);
        }
        assert_eq!(vp.residual_echo_evidence(164, true), Some(EchoEvidence::Waveform));
        vp.reset_playback(); // new generation, old physical echo still audible
        assert_eq!(vp.residual_echo_evidence(164, true), Some(EchoEvidence::Waveform));
        let zero = [0.; 160];
        // Next near-end speaker changes the evidence immediately; preserving
        // the bounded render history cannot inherit the prior veto.
        for i in 0..11 {
            let speech = (i * 160..(i + 1) * 160)
                .map(|k| synth_voice(k, 137., 7.1, 450., 5))
                .collect::<Vec<_>>();
            vp.echo_probe.as_mut().unwrap().push(&zero, &speech);
        }
        assert_eq!(vp.residual_echo_evidence(164, true), None);
        // A truly disabled probe/session releases both reference and PCM.
        vp.set_echo_probe(false);
        vp.set_echo_probe(true);
        assert_eq!(vp.residual_echo_evidence(164, true), None);
    }

    fn synth_voice(i: usize, base_hz: f32, env_hz: f32, amp: f32, seed: u32) -> f32 {
        let t = i as f32 / SAMPLE_RATE_HZ as f32;
        let env = (0.5 + 0.5 * (t * env_hz * std::f32::consts::TAU).sin()).powf(0.8);
        if env < 0.08 {
            return 0.0;
        }
        let pitch = base_hz * (1.0 + 0.14 * (t * 2.7 * std::f32::consts::TAU).sin());
        let mut s = 0.0f32;
        for h in 1..=8 {
            let ph = t * pitch * h as f32 * std::f32::consts::TAU;
            s += ph.sin() / (h as f32).powf(0.9);
        }
        let burst = if env < 0.35 {
            (((seed >> 16) as i16) as f32 / 32768.0) * 0.45
        } else {
            0.0
        };
        (s * 0.45 + burst) * env * amp
    }

    fn rms(s: &[i16]) -> f64 {
        (s.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / s.len().max(1) as f64).sqrt()
    }

    fn synth_room(
        total: usize,
        double_talk_range: std::ops::Range<usize>,
        noise_scale: f32,
    ) -> (Vec<i16>, Vec<i16>, Vec<i16>) {
        let mut render = Vec::with_capacity(total);
        let mut near_only = Vec::with_capacity(total);
        let mut capture = Vec::with_capacity(total);
        let mut rng = 0x1234_5678u32;
        let rir: &[(usize, f32)] = &[(640, 0.36), (800, -0.19), (1120, 0.12), (1760, -0.06)];
        for i in 0..total {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let spk = synth_voice(i, 195.0, 4.1, 6800.0, rng);
            render.push(spk.clamp(-32767.0, 32767.0) as i16);
        }
        for i in 0..total {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = (((rng >> 16) as i16) as f32) * noise_scale;
            let mut echo = 0.0f32;
            for &(lag, g) in rir {
                if i >= lag {
                    echo += render[i - lag] as f32 * g;
                }
            }
            let near = if double_talk_range.contains(&i) {
                synth_voice(
                    i - double_talk_range.start,
                    128.0,
                    3.3,
                    4200.0,
                    rng ^ 0xA5A5_5A5A,
                )
            } else {
                0.0
            };
            near_only.push(near.clamp(-32767.0, 32767.0) as i16);
            capture.push((echo + near + noise).clamp(-32767.0, 32767.0) as i16);
        }
        (render, capture, near_only)
    }

    #[test]
    fn cancels_multi_tap_room_echo_with_high_erle() {
        let total = 320 * 160;
        let (render, capture, _) = synth_room(total, 0..0, 0.015);
        let mut vp = VoiceProcessor::new();
        let mut out = Vec::with_capacity(total);
        let mut scratch = Vec::with_capacity(160);
        for (r, c) in render.chunks_exact(160).zip(capture.chunks_exact(160)) {
            vp.feed_render(r);
            vp.process_capture(c, &mut scratch, true);
            out.extend_from_slice(&scratch);
        }
        let echo_in = rms(&capture[20_000..]);
        let echo_out = rms(&out[20_000..]);
        let erle = 20.0 * (echo_in / echo_out.max(1.0)).log10();
        assert!(
            erle >= 18.0,
            "expected >= 18 dB ERLE, got {erle:.2} dB (in={echo_in:.1}, out={echo_out:.1})"
        );
    }

    #[test]
    fn preserves_near_end_speech_during_double_talk() {
        let total = 480 * 160;
        let (render, capture, near_only) = synth_room(total, 40_000..72_000, 0.015);
        let mut vp = VoiceProcessor::new();
        let mut out = Vec::with_capacity(total);
        let mut scratch = Vec::with_capacity(160);
        let mut last_stats = CaptureStats::default();
        for (r, c) in render.chunks_exact(160).zip(capture.chunks_exact(160)) {
            vp.feed_render(r);
            last_stats = vp.process_capture(c, &mut scratch, true);
            out.extend_from_slice(&scratch);
        }
        assert!(last_stats.converged);
        let echo_only_out = rms(&out[20_000..38_000]);
        let clean_near_rms = rms(&near_only[43_200..68_800]);
        let dt_out_rms = rms(&out[43_200..68_800]);
        assert!(
            dt_out_rms >= clean_near_rms * 0.55,
            "double-talk speech crushed: out={dt_out_rms:.1} vs clean={clean_near_rms:.1}"
        );
        assert!(
            dt_out_rms > echo_only_out * 6.0,
            "near speech did not stand out above residual echo: dt={dt_out_rms:.1}, echo={echo_only_out:.1}"
        );
    }

    /// Ответ колонки, остаток эха с такой громкостью и негромкий голос хозяина в этих местах.
    fn station(total: usize, echo: impl Fn(usize) -> f32, voice: std::ops::Range<usize>) -> (Vec<i16>, Vec<i16>, Vec<i16>) {
        let mut rng = 0x1234_5678u32;
        let mut noise = || {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            f32::from((rng >> 16) as i16) / 32768.0
        };
        let render: Vec<i16> = (0..total).map(|i| synth_voice(i, 195.0, 4.1, 6800.0, (i as u32).wrapping_mul(2654435761)) as i16).collect();
        let near: Vec<i16> = (0..total)
            .map(|i| if voice.contains(&i) { synth_voice(i - voice.start, 128.0, 3.3, 260.0, 7) as i16 } else { 0 })
            .collect();
        let mic = (0..total)
            .map(|i| {
                let heard = if i >= 2_400 { f32::from(render[i - 2_400]) * echo(i) } else { 0.0 };
                (heard + f32::from(near[i]) + noise() * 3.0) as i16
            })
            .collect();
        (render, mic, near)
    }

    fn run(vp: &mut VoiceProcessor, render: &[i16], mic: &[i16]) -> (Vec<i16>, Vec<bool>) {
        let (mut out, mut clean, mut scratch) = (Vec::new(), Vec::new(), Vec::new());
        for (r, m) in render.chunks_exact(160).zip(mic.chunks_exact(160)) {
            vp.feed_render(r);
            let stats = vp.process_capture(m, &mut scratch, true);
            assert_eq!(stats.firmware_clean, vp.firmware_clean());
            assert!(!(stats.firmware_clean && stats.echo_active));
            clean.push(stats.firmware_clean);
            out.extend_from_slice(&scratch);
        }
        (out, clean)
    }

    /// Прошивка убрала эхо сама: негромкое «стоп» поверх ответа доходит целиком.
    #[test]
    fn quiet_voice_over_the_reply_survives_when_firmware_removed_the_echo() {
        let voice = 40_000..48_000;
        let (render, mic, near) = station(400 * 160, |_| 0.0008, voice.clone());
        let mut vp = VoiceProcessor::new();
        let (out, clean) = run(&mut vp, &render, &mic);
        let learned = clean.iter().position(|&c| c).expect("прошивка справляется сама");
        assert!(learned <= 100, "долго решали: {learned} кадров");
        assert!(clean[learned..].iter().all(|&c| c), "голос хозяина приняли за эхо");
        let (said, heard) = (rms(&near[voice.clone()]), rms(&out[voice]));
        assert!(heard > said * 0.8, "голос стёрт: {said:.0} -> {heard:.0}");

        // Следующий разговор: учиться заново не нужно, слышно с первого слова.
        let (render, mic, near) = station(100 * 160, |_| 0.0008, 1_600..9_600);
        let mut vp = VoiceProcessor::new();
        vp.trust_firmware(true);
        let (out, _) = run(&mut vp, &render, &mic);
        assert!(rms(&out[1_600..9_600]) > rms(&near[1_600..9_600]) * 0.8);
    }

    /// Эхо просочилось (обработка перезапустилась, звук стал громче): снова чистим сами.
    #[test]
    fn echo_that_firmware_missed_goes_back_to_aec3() {
        let leak = 32_000;
        let (render, mic, _) = station(500 * 160, |i| if i < leak { 0.0008 } else { 0.05 }, 0..0);
        let mut vp = VoiceProcessor::new();
        let (out, clean) = run(&mut vp, &render, &mic);
        assert!(clean[leak / 160 - 1]);
        let back = clean[leak / 160..].iter().position(|&c| !c).expect("эхо не заметили");
        assert!(back <= 100, "заметили через {back} кадров");
        let tail = 64_000..80_000;
        assert!(rms(&out[tail.clone()]) < rms(&mic[tail]) * 0.3);

        let mut vp = VoiceProcessor::new();
        vp.trust_firmware(true);
        vp.distrust_firmware();
        assert!(!vp.firmware_clean());
        assert!(!run(&mut vp, &render[leak..], &mic[leak..]).1.contains(&true), "эхо приняли за чистый звук");
    }

    /// В шумной комнате тихого остатка не бывает: сравниваем с её обычным фоном.
    #[test]
    fn room_noise_is_not_an_echo_leak() {
        let mut echo = FirmwareEcho::default();
        for _ in 0..200 {
            assert!(!echo.observe(0.0, 40.0));
        }
        assert!((0..100).any(|_| echo.observe(3000.0, 45.0)));
        // Закрытый микрофон ничего не говорит об эхе.
        let mut echo = FirmwareEcho::default();
        assert!(!(0..300).any(|_| echo.observe(3000.0, 0.0)));
    }

    #[test]
    fn first_short_cue_after_the_wake_word_is_removed_without_training() {
        // Как после слова активации: 3 с комнаты одним куском, затем сигнал отклика 300 мс.
        let (cue_at, cue_len, delay) = (4_800usize, 4_800usize, 2_240usize);
        let mut rng = 0x1234_5678u32;
        let mut room = || {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            f32::from((rng >> 16) as i16) * 0.003
        };
        let tone = |i: usize| {
            let t = i as f32 / 16_000.0;
            9000.0 * (-t * 6.0).exp() * (t * 800.0 * std::f32::consts::TAU).sin()
        };
        let before: Vec<i16> = (0..48_000).map(|_| room() as i16).collect();
        let total = 512 * 32;
        let render: Vec<i16> = (0..total)
            .map(|i| if (cue_at..cue_at + cue_len).contains(&i) { tone(i - cue_at) as i16 } else { 0 })
            .collect();
        let mic: Vec<i16> = (0..total)
            .map(|i| (room() + if i >= delay { 0.35 * f32::from(render[i - delay]) } else { 0.0 }) as i16)
            .collect();
        let mut vp = VoiceProcessor::new();
        let (mut out, mut scratch) = (Vec::new(), Vec::new());
        vp.process_capture(&before, &mut scratch, false);
        assert!(scratch.len() > before.len() - FRAME_SAMPLES);
        for (r, m) in render.chunks_exact(512).zip(mic.chunks_exact(512)) {
            vp.feed_render(r);
            vp.process_capture(m, &mut scratch, true);
            out.extend_from_slice(&scratch);
        }
        let heard = cue_at + delay..cue_at + delay + cue_len;
        let (echo, left) = (rms(&mic[heard.clone()]), rms(&out[heard]));
        assert!(left < echo * 0.1, "cue is still audible: {echo:.0} -> {left:.0}");
    }

    #[test]
    fn handles_arbitrary_chunk_sizes_like_midi_160_and_32() {
        let total = 160 * 160;
        let (render, capture, _) = synth_room(total, 0..0, 0.01);
        let mut vp = VoiceProcessor::new();
        let mut total_out = 0usize;
        let mut scratch = Vec::new();
        let mut pos = 0usize;
        let mut r_pos = 0usize;
        let pattern = [160usize, 160, 160, 32];
        let mut step = 0usize;
        while pos < capture.len() {
            let take = pattern[step % pattern.len()].min(capture.len() - pos);
            let r_take = take.min(render.len() - r_pos);
            if r_take > 0 {
                vp.feed_render(&render[r_pos..r_pos + r_take]);
                r_pos += r_take;
            }
            vp.process_capture(&capture[pos..pos + take], &mut scratch, true);
            assert_eq!(scratch.len() % FRAME_SAMPLES, 0);
            total_out += scratch.len();
            pos += take;
            step += 1;
        }
        assert!(
            total - total_out < FRAME_SAMPLES,
            "lost samples: total={total}, out={total_out}"
        );
    }

    #[test]
    fn suppresses_stationary_fan_noise_and_keeps_quiet_speech() {
        let total = 320 * 160; // 3.2 s: first 2.0s stationary fan noise, then quiet speech
        let mut rng = 0xCAFE_BABEu32;
        let mut input = Vec::with_capacity(total);
        for i in 0..total {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = (((rng >> 16) as i16) as f32) * 0.02; // ~380 RMS noise
            let speech = if i >= 32_000 {
                synth_voice(i - 32_000, 140.0, 3.0, 1600.0, rng)
            } else {
                0.0
            };
            input.push((noise + speech).clamp(-32767.0, 32767.0) as i16);
        }
        let mut vp = VoiceProcessor::new();
        let mut out = Vec::with_capacity(total);
        let mut scratch = Vec::with_capacity(160);
        for c in input.chunks_exact(160) {
            vp.process_capture(c, &mut scratch, false);
            out.extend_from_slice(&scratch);
        }
        let noise_in = rms(&input[16_000..30_400]);
        let noise_out = rms(&out[16_000..30_400]);
        let speech_out = rms(&out[35_200..48_000]);
        assert!(
            noise_out < noise_in * 0.35,
            "fan noise not suppressed enough: in={noise_in:.1}, out={noise_out:.1}"
        );
        assert!(
            speech_out > noise_out * 3.0 && speech_out > 120.0,
            "quiet speech lost: speech_out={speech_out:.1}, noise_out={noise_out:.1}"
        );
    }

    #[test]
    fn firmware_echo_percentile_uses_newest_tail_when_exceeding_keep() {
        assert_eq!(FirmwareEcho::percentile(&VecDeque::new(), 50), 0.0);
        let small: VecDeque<f32> = [30.0, 10.0, 20.0, 40.0].into_iter().collect();
        assert_eq!(FirmwareEcho::percentile(&small, 50), 30.0);

        let mut many = VecDeque::new();
        for _ in 0..25 {
            many.push_back(1.0);
        }
        for i in 0..FirmwareEcho::KEEP {
            many.push_back(100.0 + i as f32);
        }
        assert_eq!(FirmwareEcho::percentile(&many, 0), 100.0);
        assert_eq!(FirmwareEcho::percentile(&many, 50), 200.0);
    }
}
