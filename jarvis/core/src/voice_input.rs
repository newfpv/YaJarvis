//! Полнодуплексная диагностика речи и детекция перебивания поверх WebRTC AEC3 + NS.
//! Модели активации остаются на своих исходных каналах.

use std::collections::VecDeque;

use jarvis_dsp::echo::CaptureStats;

use super::RATE;

#[derive(Clone, Copy, Debug)]
pub(super) struct EchoSummary {
    pub avg_erle_db: f64,
    pub avg_in_rms: f64,
    pub avg_out_rms: f64,
    /// Самый громкий кадр после очистки до первого перебивания: запас детектора над остатком эха.
    pub peak_out_rms: f64,
    pub delay_ms: i32,
    pub triggers: u32,
    pub echo_vetos: u32,
    pub spectral_vetos: u32,
}

pub(super) fn rms(pcm: &[i16]) -> f64 {
    (pcm.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / pcm.len().max(1) as f64).sqrt()
}

// Второй признак тихой речи: повторяющиеся голосовые импульсы (основной тон) в окне 20 мс.
// Отсекает гул, постоянную составляющую, глухой шум и одиночные щелчки.
pub(super) fn voiced(pcm: &[i16]) -> bool {
    if pcm.len() < RATE / 100 {
        return false;
    }
    let level = rms(pcm);
    let peak = super::peak(pcm);
    if level < 40. || peak < 1.62 * level || peak > 7. * level {
        return false;
    }
    let crossings = pcm.windows(2).filter(|p| (p[0] < 0) != (p[1] < 0)).count();
    if crossings < 2 || crossings > pcm.len() / 4 {
        return false;
    }
    for lag in (RATE / 380..=(RATE / 75).min(pcm.len() * 2 / 3)).step_by(2) {
        let (mut ab, mut aa, mut bb) = (0i64, 0i64, 0i64);
        for (&a, &b) in pcm[lag..].iter().zip(pcm).step_by(3) {
            let (a, b) = (i64::from(a), i64::from(b));
            ab += a * b;
            aa += a * a;
            bb += b * b;
        }
        if ab > 0 && (ab as f64).powi(2) > 0.38 * aa as f64 * bb as f64 {
            return true;
        }
    }
    false
}

/// Усиление звука для детектора поверх «Усиления микрофона для ИИ» (`mic_gain` — во сколько раз голос хозяина тише нужного).
pub(super) fn detector_gain(mic_gain: Option<f32>) -> f32 {
    mic_gain.map_or(1.0, |gain| gain.clamp(1.0, crate::cloud_voice::GEMINI_GAIN_OVER_REPLY))
}

/// Детектор встречной речи (double-talk) на очищенном после AEC3+NS сигнале.
/// Не режет поток во время пауз и работает только для мгновенного сброса хвоста ответа при перебивании.
pub(super) struct DoubleTalkDetector {
    recent: Vec<i16>,
    frames: VecDeque<(usize, bool, bool)>,
    samples: usize,
    floor: f64,
    triggered: bool,
    frames_seen: u32,
    triggers: u32,
    echo_vetos: u32,
    spectral_vetos: u32,
    in_rms_sum: f64,
    out_rms_sum: f64,
    out_rms_peak: f64,
    warm_out_peak: f64,
    erle_sum: f64,
    last_delay_ms: i32,
}

impl Default for DoubleTalkDetector {
    fn default() -> Self {
        Self {
            recent: Vec::new(),
            frames: VecDeque::new(),
            samples: 0,
            floor: 35.0,
            triggered: false,
            frames_seen: 0,
            triggers: 0,
            echo_vetos: 0,
            spectral_vetos: 0,
            in_rms_sum: 0.0,
            out_rms_sum: 0.0,
            out_rms_peak: 0.0,
            warm_out_peak: 0.0,
            erle_sum: 0.0,
            last_delay_ms: 0,
        }
    }
}

impl DoubleTalkDetector {
    pub(super) const KEEP: usize = RATE * 240 / 1000;

    #[cfg(test)]
    pub(super) fn is_triggered(&self) -> bool {
        self.triggered
    }

    #[cfg(test)]
    pub(super) fn floor(&self) -> f64 {
        self.floor
    }

    /// Прогрев оценки эха в первые 550 мс ответа (без срабатывания перебивания).
    pub(super) fn warm(&mut self, clean: &[i16], stats: CaptureStats) {
        if clean.is_empty() {
            return;
        }
        let level = rms(clean);
        self.frames_seen += 1;
        self.in_rms_sum += f64::from(stats.in_rms);
        self.out_rms_sum += f64::from(stats.out_rms);
        self.erle_sum += f64::from(stats.erle_db);
        self.last_delay_ms = stats.delay_ms;
        self.out_rms_peak = self.out_rms_peak.max(f64::from(stats.out_rms));
        self.warm_out_peak = self.warm_out_peak.max(f64::from(stats.out_rms)).max(level);
        let target = level.min(180.0);
        if target > self.floor {
            self.floor += (target - self.floor) * 0.12;
        }
    }

    /// AEC3 почти не гасит эхо (ERLE < 6 дБ) и при этом после VQE в микрофон летит громкий остаток ответа.
    pub(super) fn echo_leaking(&self, stats: CaptureStats) -> bool {
        stats.echo_active
            && (!stats.erle_db.is_finite() || stats.erle_db < 6.0)
            && (self.warm_out_peak > 65.0 || f64::from(stats.in_rms) > 250.0)
    }

    /// Возвращает `true` один раз на фронте подтверждённой речи пользователя поверх ответа колонки.
    pub(super) fn observe(&mut self, clean: &[i16], human: bool, stats: CaptureStats) -> bool {
        if clean.is_empty() {
            return false;
        }
        self.frames_seen += 1;
        self.in_rms_sum += f64::from(stats.in_rms);
        self.out_rms_sum += f64::from(stats.out_rms);
        self.erle_sum += f64::from(stats.erle_db);
        self.last_delay_ms = stats.delay_ms;

        if self.triggered {
            return false;
        }
        self.out_rms_peak = self.out_rms_peak.max(f64::from(stats.out_rms));

        for chunk in clean.chunks(RATE / 100) {
            let n = chunk.len();
            let expired = (self.recent.len() + n).saturating_sub(RATE / 50);
            self.recent.drain(..expired);
            self.recent.extend_from_slice(chunk);

            let level = rms(chunk);
            let mut threshold = if human {
                (self.floor * 2.5).max(75.0)
            } else {
                (self.floor * 3.2).max(115.0)
            };
            if (stats.echo_active && !stats.converged) || self.echo_leaking(stats) {
                threshold = threshold.max(280.0);
            }
            let active = level > threshold;
            let pulse = active && voiced(&self.recent);

            // Пол поднимается только от ровного остаточного фона, но не от голоса пользователя.
            if !pulse && level < self.floor * 2.5 {
                let change = (level - self.floor).clamp(-self.floor, self.floor.max(12.0));
                self.floor += change * if change < 0.0 { 0.12 } else { 0.04 };
            }

            self.frames.push_back((n, active, pulse));
            self.samples += n;
            while self.samples > Self::KEEP {
                self.samples -= self.frames.pop_front().unwrap().0;
            }
        }

        let (mut sound, mut voice) = (0usize, 0usize);
        for &(n, active, pulse) in &self.frames {
            if active {
                sound += n;
            }
            if pulse {
                voice += n;
            }
        }
        let ms = RATE / 1000;
        let clean_rms = rms(clean);
        let strong_unvoiced = (!stats.echo_active || (stats.converged && stats.erle_db >= 10.0))
            && sound >= 100 * ms
            && clean_rms >= (self.floor * 7.0).max(450.0);
        let confirmed = if human {
            (voice >= 40 * ms && sound >= 60 * ms)
                || (voice >= 30 * ms && sound >= 80 * ms)
                || strong_unvoiced
        } else {
            (voice >= 60 * ms && sound >= 80 * ms)
                || (sound >= 100 * ms && clean_rms >= (self.floor * 4.5).max(260.0))
        };
        if confirmed {
            self.triggered = true;
            self.triggers += 1;
            return true;
        }
        false
    }

    pub(super) fn reject_coherent_echo(&mut self, spectral: bool) -> u32 {
        self.triggered = false;
        self.triggers = self.triggers.saturating_sub(1);
        self.frames.clear();
        self.recent.clear();
        self.samples = 0;
        self.echo_vetos = self.echo_vetos.saturating_add(1);
        if spectral {
            self.spectral_vetos = self.spectral_vetos.saturating_add(1);
        }
        self.echo_vetos
    }

    pub(super) fn reset(&mut self) -> Option<EchoSummary> {
        let summary = (self.frames_seen >= 100).then(|| {
            let n = f64::from(self.frames_seen);
            EchoSummary {
                avg_erle_db: self.erle_sum / n,
                avg_in_rms: self.in_rms_sum / n,
                avg_out_rms: self.out_rms_sum / n,
                peak_out_rms: self.out_rms_peak,
                delay_ms: self.last_delay_ms,
                triggers: self.triggers,
                echo_vetos: self.echo_vetos,
                spectral_vetos: self.spectral_vetos,
            }
        });
        self.frames.clear();
        self.recent.clear();
        self.samples = 0;
        self.triggered = false;
        self.frames_seen = 0;
        self.triggers = 0;
        self.echo_vetos = 0;
        self.spectral_vetos = 0;
        self.in_rms_sum = 0.0;
        self.out_rms_sum = 0.0;
        self.out_rms_peak = 0.0;
        self.warm_out_peak = 0.0;
        self.erle_sum = 0.0;
        self.last_delay_ms = 0;
        self.floor = self.floor.clamp(15.0, 90.0);
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speech(i: usize, amp: f32) -> i16 {
        let t = i as f32 * std::f32::consts::TAU * 135. / RATE as f32;
        (amp * (0.50 * t.sin() + 0.34 * (2. * t).sin() + 0.23 * (3. * t).sin())) as i16
    }

    fn converged_stats(in_rms: f32, out_rms: f32) -> CaptureStats {
        CaptureStats {
            in_rms,
            out_rms,
            render_rms: 900.0,
            erle_db: 22.0,
            delay_ms: 40,
            echo_active: true,
            converged: true,
        }
    }

    #[test]
    fn quiet_human_speech_and_short_stop_trigger_double_talk_fast() {
        for (frame, human, amp) in [(160, true, 320.0), (160, false, 480.0)] {
            let mut det = DoubleTalkDetector::default();
            let mut triggered_ms = None;
            let frames = RATE / 4 / frame;
            for i in 0..frames {
                let pcm: Vec<i16> = (i * frame..(i + 1) * frame).map(|k| speech(k, amp)).collect();
                let stats = converged_stats(600.0, rms(&pcm) as f32);
                if det.observe(&pcm, human, stats) {
                    triggered_ms = Some((i + 1) * frame * 1000 / RATE);
                    assert!(!det.observe(&pcm, human, stats));
                    break;
                }
            }
            let elapsed = triggered_ms.expect("speech should trigger double-talk");
            assert!(elapsed <= 120, "frame={frame} human={human} took {elapsed}ms");
        }
    }

    #[test]
    fn quiet_near_end_speech_crosses_the_threshold_with_capped_mic_gain() {
        let mut raw = DoubleTalkDetector::default();
        let mut gained = DoubleTalkDetector::default();
        for i in 0..80 {
            let frame: Vec<_> = (i * 160..(i + 1) * 160)
                .map(|n| speech(n, if i < 60 { 18. } else { 105. }))
                .collect();
            let stats = converged_stats(90., rms(&frame) as f32);
            assert!(!raw.observe(&frame, true, stats));
            if gained.observe(&super::super::boost(&frame, 12), true, stats) {
                assert!(i >= 60, "low residual echo triggered a stop");
                return;
            }
        }
        panic!("missed quiet speech");
    }

    #[test]
    fn distant_speech_needs_the_measured_gain_and_residual_echo_still_does_not_trigger() {
        let extra = crate::cloud_voice::GEMINI_GAIN_OVER_REPLY;
        let mut capped = DoubleTalkDetector::default();
        let mut measured = DoubleTalkDetector::default();
        let mut found = None;
        for i in 0..100 {
            // 0,6 с остатка эха, дальше голос издалека (RMS около 15).
            let frame: Vec<_> = (i * 160..(i + 1) * 160).map(|n| speech(n, if i < 60 { 8. } else { 32. })).collect();
            let stats = converged_stats(90., rms(&frame) as f32);
            let near = super::super::boost(&frame, 12);
            assert!(!capped.observe(&near, true, stats));
            if found.is_none() && measured.observe(&crate::cloud_voice::louder(&near, extra), true, stats) {
                found = Some(i);
            }
        }
        let at = found.expect("distant speech must stop the reply");
        assert!((60..75).contains(&at), "{at}");
    }

    #[test]
    fn detector_gain_is_capped_and_absent_without_a_measure() {
        assert_eq!(detector_gain(None), 1.0);
        assert_eq!(detector_gain(Some(0.5)), 1.0);
        assert_eq!(detector_gain(Some(20.0)), crate::cloud_voice::GEMINI_GAIN_OVER_REPLY);
    }

    #[test]
    fn weak_aec_with_loud_residual_echo_is_marked_leaking() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 1200.0,
            out_rms: 220.0,
            render_rms: 1200.0,
            erle_db: 0.2,
            delay_ms: 156,
            echo_active: true,
            converged: true,
        };
        let frame: Vec<_> = (0..160).map(|n| speech(n, 220.0)).collect();
        det.warm(&frame, stats);
        assert!(det.echo_leaking(stats));
    }

    #[test]
    fn quiet_vqe_speaker_like_midi_is_not_marked_leaking() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 8.0,
            out_rms: 12.0,
            render_rms: 900.0,
            erle_db: 0.2,
            delay_ms: 148,
            echo_active: true,
            converged: true,
        };
        let frame: Vec<_> = (0..160).map(|n| speech(n, 12.0)).collect();
        det.warm(&frame, stats);
        assert!(!det.echo_leaking(stats));
    }

    #[test]
    fn converged_aec_is_not_marked_leaking() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 1200.0,
            out_rms: 120.0,
            render_rms: 1200.0,
            erle_db: 18.0,
            delay_ms: 40,
            echo_active: true,
            converged: true,
        };
        let frame: Vec<_> = (0..160).map(|n| speech(n, 120.0)).collect();
        det.warm(&frame, stats);
        assert!(!det.echo_leaking(stats));
    }

    #[test]
    fn short_syllables_across_unvoiced_gap_still_trigger() {
        let mut det = DoubleTalkDetector::default();
        for i in 0..16 {
            let part: Vec<i16> = (i * 160..(i + 1) * 160)
                .map(|n| {
                    if (4..8).contains(&i) {
                        (n % 9) as i16 - 4
                    } else {
                        speech(n, 360.0)
                    }
                })
                .collect();
            if det.observe(&part, true, converged_stats(500.0, 220.0)) {
                assert!(i >= 4);
                return;
            }
        }
        panic!("did not trigger across short unvoiced gap");
    }

    #[test]
    fn hum_noise_click_and_low_residual_echo_do_not_trigger() {
        let mut det = DoubleTalkDetector::default();
        let mut seed = 53u32;
        for i in 0..200 {
            let mut frame = [0i16; 160];
            for (j, x) in frame.iter_mut().enumerate() {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *x = if i < 80 {
                    (50. * (j as f32 * 0.03927).sin()) as i16
                } else {
                    ((seed >> 26) as i16 - 32).clamp(-45, 45)
                };
            }
            if i == 42 {
                frame[88] = 27000;
            }
            let stats = converged_stats(800.0, rms(&frame) as f32);
            assert!(!det.observe(&frame, true, stats), "false trigger on frame {i}");
        }
    }

    #[test]
    fn loud_user_speech_does_not_poison_noise_floor() {
        let mut det = DoubleTalkDetector::default();
        let baseline = det.floor();
        for i in 0..30 {
            let loud: Vec<i16> = (i * 160..(i + 1) * 160).map(|k| speech(k, 8000.0)).collect();
            let _ = det.observe(&loud, true, converged_stats(8000.0, 5000.0));
        }
        assert!(det.is_triggered());
        det.reset();
        assert!(
            det.floor() <= baseline + 5.0,
            "floor poisoned by voice: before={baseline}, after={}",
            det.floor()
        );
    }
}
