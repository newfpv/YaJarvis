//! Полнодуплексная диагностика речи и детекция перебивания поверх WebRTC AEC3 + NS.
//! Модели активации остаются на своих исходных каналах.

use std::{collections::VecDeque, time::{Duration, Instant}};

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
    /// Доля ответа, когда эхо убирала сама прошивка и AEC3 не требовался.
    pub firmware_clean: f64,
}

impl std::fmt::Display for EchoSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AEC3+NS, ERLE ~{:.1} дБ, задержка {} мс, эхо ~{:.0}→{:.0} (пик {:.0}), прошивка справилась сама {:.0}%, перебиваний {}, эхосовпадений {} (спектр {})",
            self.avg_erle_db, self.delay_ms, self.avg_in_rms, self.avg_out_rms, self.peak_out_rms,
            self.firmware_clean * 100.0, self.triggers, self.echo_vetos, self.spectral_vetos)
    }
}

pub(crate) fn rms(pcm: &[i16]) -> f64 {
    (pcm.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / pcm.len().max(1) as f64).sqrt()
}

// Второй признак тихой речи: повторяющиеся голосовые импульсы (основной тон) в окне 20 мс.
// Отсекает гул, постоянную составляющую, глухой шум и одиночные щелчки.
pub(crate) fn voiced(pcm: &[i16]) -> bool {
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

/// Сколько собственного голоса колонка слышит сквозь эхоподавление. Уровни здесь приведены к условиям замера:
/// громкость 75 %, усиление микрофона 12 дБ. На других колонках и настройках они растут и падают вместе со `scale`.
#[derive(Default)]
pub(super) struct OwnVoice {
    learned: f64,
    stopped: Option<(Instant, f64)>,
}

impl OwnVoice {
    /// Обрывки ответа на Миди доходят до 160, голос хозяина через комнату — 160–1300.
    const SURE: f64 = 220.0;
    const VOLUME: f64 = 7.5;
    const MIC_DB: i64 = 12;
    const TOP: f64 = 900.0;
    /// Тише этого обрывка не прерывает ответ и детектор речи: он мог услышать кашель или разговор в другой комнате.
    const FAINT: f64 = 60.0;
    /// Порог 0.11.8 до усиления: без детектора речи колонка не чувствительнее, чем была.
    const BEFORE: f64 = 115.0;
    /// Детектор речи находит человека не позже чем через 1,2 с, расшифровка приходит ещё позже.
    const VAD_WAIT: Duration = Duration::from_millis(1500);
    const WORDS_WAIT: Duration = Duration::from_millis(2500);

    /// Во сколько раз обрывки сильнее замеренных при этом усилении микрофона и громкости.
    /// Без детектора речи громкость порог не поднимает, иначе громкий ответ будет не перебить.
    pub(super) fn scale(mic_db: i64, volume: f64, vad: bool) -> f64 {
        let volume = if vad { volume } else { volume.min(Self::VOLUME) };
        let db = (mic_db - Self::MIC_DB) as f64 + crate::speakervol::voice_louder_db(volume, Self::VOLUME);
        10f64.powf(db / 20.0)
    }

    /// Порог, которому колонка научилась раньше (хранит `own_voice::Guard`).
    pub(super) fn remember(&mut self, learned: f64) { self.learned = learned; }

    /// С какого уровня до усиления звук прерывает ответ. `boosted`: детектор слушает усиленный звук, и обрывки усилены
    /// вместе с голосом; `human`: детектор речи слышит человека.
    pub(super) fn gate(&self, scale: f64, boosted: bool, human: bool) -> f64 {
        match (boosted, human) {
            (true, true) => Self::FAINT * scale,
            (true, false) => (self.learned.max(Self::SURE) * scale).max(Self::BEFORE),
            (false, true) => 0.0,
            (false, false) => self.learned * scale,
        }
    }

    /// Во сколько раз ослабить обрывок для модели, чтобы на любой колонке он был не громче, чем при замере.
    pub(super) fn hush(&self, scale: f64) -> f32 {
        (Self::SURE / (self.learned.max(Self::SURE) * scale)).min(1.0) as f32
    }

    /// Ответ прерван, а детектор речи молчит. Человек это был или мы сами, покажут следующие секунды.
    pub(super) fn stopped(&mut self, now: Instant, level: f64) { self.stopped = Some((now, level)); }

    pub(super) fn forget(&mut self) { self.stopped = None; }

    pub(super) fn waiting(&self) -> bool { self.stopped.is_some() }

    /// Детектор речи промолчал и слов не было — ответ прервал наш же голос. Запоминаем его уровень, и такой звук
    /// больше не прерывает. `words`: сколько прошло с последних слов человека. Возвращает новый порог.
    pub(super) fn learn(&mut self, now: Instant, human: bool, words: Duration) -> Option<f64> {
        let (at, level) = self.stopped?;
        let passed = now.saturating_duration_since(at);
        if (human && passed < Self::VAD_WAIT) || words <= passed {
            self.stopped = None;
        } else if passed >= Self::WORDS_WAIT {
            self.stopped = None;
            let level = (level * 1.5).min(Self::TOP);
            if level > self.learned {
                self.learned = level;
                return Some(level);
            }
        }
        None
    }
}

/// Детектор встречной речи (double-talk) на очищенном после AEC3+NS сигнале.
/// Не режет поток во время пауз и работает только для мгновенного сброса хвоста ответа при перебивании.
pub(super) struct DoubleTalkDetector {
    recent: Vec<i16>,
    frames: VecDeque<(usize, bool, bool)>,
    loudest: f64,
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
    erle_sum: f64,
    last_delay_ms: i32,
    recent_in_rms: f64,
    recent_out_rms: f64,
    firmware_clean: u32,
}

impl Default for DoubleTalkDetector {
    fn default() -> Self {
        Self {
            recent: Vec::new(),
            frames: VecDeque::new(),
            loudest: 0.0,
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
            erle_sum: 0.0,
            last_delay_ms: 0,
            recent_in_rms: 0.0,
            recent_out_rms: 0.0,
            firmware_clean: 0,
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

    fn track_in_rms(&mut self, stats: CaptureStats) {
        self.firmware_clean += u32::from(stats.firmware_clean);
        if stats.echo_active {
            let cur = f64::from(stats.in_rms);
            self.recent_in_rms = if cur >= self.recent_in_rms {
                cur
            } else {
                self.recent_in_rms * 0.90
            };
            let cur_out = f64::from(stats.out_rms);
            self.recent_out_rms = if cur_out >= self.recent_out_rms {
                cur_out
            } else {
                self.recent_out_rms * 0.85
            };
        } else {
            self.recent_in_rms *= 0.70;
            self.recent_out_rms *= 0.70;
        }
    }

    /// Прогрев оценки эха в первые 550 мс ответа (без срабатывания перебивания).
    pub(super) fn warm(&mut self, clean: &[i16], stats: CaptureStats) {
        if clean.is_empty() {
            return;
        }
        let level = rms(clean);
        self.track_in_rms(stats);
        self.frames_seen += 1;
        self.in_rms_sum += f64::from(stats.in_rms);
        self.out_rms_sum += f64::from(stats.out_rms);
        self.erle_sum += f64::from(stats.erle_db);
        self.last_delay_ms = stats.delay_ms;
        self.out_rms_peak = self.out_rms_peak.max(f64::from(stats.out_rms));
        let target = level.min(180.0);
        if target > self.floor {
            self.floor += (target - self.floor) * 0.12;
        }
    }

    /// AEC3 почти не гасит эхо (ERLE < 6 дБ) и при этом после VQE в микрофон летит громкий остаток ответа.
    pub(super) fn echo_leaking(&self, stats: CaptureStats) -> bool {
        stats.echo_active
            && (!stats.erle_db.is_finite() || stats.erle_db < 6.0)
            && ((self.recent_out_rms > 65.0 && self.recent_in_rms > 80.0)
                || f64::from(stats.in_rms) > 250.0
                || (f64::from(stats.out_rms) > 65.0 && f64::from(stats.in_rms) > 80.0))
    }

    /// Остаточный сигнал после AEC3 объясняется эхом громкого фрагмента ответа и хвостом комнаты.
    pub(super) fn residual_echo_frame(&self, stats: CaptureStats, human: bool) -> bool {
        if !stats.echo_active {
            return false;
        }
        let effective_in = f64::from(stats.in_rms).max(self.recent_in_rms * 0.65);
        if effective_in < 150.0 {
            return false;
        }
        let max_ratio = if human { 0.18 } else { 0.24 };
        f64::from(stats.out_rms) <= effective_in * max_ratio
    }

    pub(super) fn is_residual_echo(&self, stats: CaptureStats) -> bool {
        self.residual_echo_frame(stats, false)
    }

    /// Возвращает `true` один раз на фронте подтверждённой речи пользователя поверх ответа колонки.
    #[cfg(test)]
    pub(super) fn observe(&mut self, clean: &[i16], human: bool, stats: CaptureStats) -> bool {
        self.observe_over(clean, 0.0, human, stats)
    }

    /// Самый громкий звук фразы, которая прервала ответ.
    pub(super) fn loudest(&self) -> f64 { self.loudest }

    /// То же, но звук тише `gate` ответ не прерывает: это может быть наш же голос.
    pub(super) fn observe_over(&mut self, clean: &[i16], gate: f64, human: bool, stats: CaptureStats) -> bool {
        if clean.is_empty() {
            return false;
        }
        self.track_in_rms(stats);
        self.frames_seen += 1;
        self.in_rms_sum += f64::from(stats.in_rms);
        self.out_rms_sum += f64::from(stats.out_rms);
        self.erle_sum += f64::from(stats.erle_db);
        self.last_delay_ms = stats.delay_ms;

        if self.triggered {
            return false;
        }
        self.out_rms_peak = self.out_rms_peak.max(f64::from(stats.out_rms));
        let residual_echo = self.residual_echo_frame(stats, human);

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
            if stats.echo_active && !stats.converged {
                threshold = threshold.max(240.0);
            } else if self.echo_leaking(stats) {
                threshold = threshold.max(if human { 165.0 } else { 190.0 });
            }
            let active = !residual_echo && level > threshold.max(gate);
            let pulse = active && voiced(&self.recent);
            if active {
                self.loudest = level.max(self.loudest * 0.9);
            } else {
                self.loudest *= 0.9;
            }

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
        let confirmed = !residual_echo
            && if human {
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
                firmware_clean: f64::from(self.firmware_clean) / n,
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
        self.erle_sum = 0.0;
        self.last_delay_ms = 0;
        self.recent_in_rms = 0.0;
        self.recent_out_rms = 0.0;
        self.firmware_clean = 0;
        self.floor = self.floor.clamp(15.0, 90.0);
        summary
    }
}

/// Звук, вместо которого модель получила тишину: колонка ещё не решила, человек это или её эхо.
/// Голос подтвердился — отдаём его следом, чтобы у короткой команды не пропало начало.
#[derive(Default)]
pub(super) struct Withheld(VecDeque<i16>);

impl Withheld {
    pub(super) const KEEP: usize = RATE * 320 / 1000;

    pub(super) fn push(&mut self, pcm: &[i16]) {
        let pcm = &pcm[pcm.len().saturating_sub(Self::KEEP)..];
        let extra = (self.0.len() + pcm.len()).saturating_sub(Self::KEEP);
        self.0.drain(..extra);
        self.0.extend(pcm);
    }

    pub(super) fn clear(&mut self) { self.0.clear(); }

    pub(super) fn take(&mut self) -> Vec<i16> { std::mem::take(&mut self.0).into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn withheld_speech_keeps_the_latest_samples_once() {
        let mut held = Withheld::default();
        assert!(held.take().is_empty());
        held.push(&[1; 160]);
        held.push(&[2; 160]);
        assert_eq!(held.take(), [[1; 160], [2; 160]].concat());
        assert!(held.take().is_empty(), "второй раз тот же звук не отдаём");
        for level in 0..100 { held.push(&[level; 160]); }
        let pcm = held.take();
        assert_eq!(pcm.len(), Withheld::KEEP);
        assert_eq!((pcm[0], *pcm.last().unwrap()), (100 - (Withheld::KEEP / 160) as i16, 99));
        held.push(&vec![7; Withheld::KEEP * 2]);
        assert_eq!(held.take().len(), Withheld::KEEP);
        held.push(&[1; 160]);
        held.clear();
        assert!(held.take().is_empty());
    }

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
            firmware_clean: false,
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
    fn scraps_of_our_own_voice_do_not_stop_the_reply() {
        // Прошивка Миди убирает эхо, но пропускает обрывки. Усиление для ИИ 10 дБ и тихий микрофон — ещё вдвое.
        let gain = 10f64.powf(0.5) * 2.0;
        let stats = |level| CaptureStats { firmware_clean: true, echo_active: false, ..converged_stats(level, level) };
        // Обрывок 120 мс каждые 0,8 с; на каком кадре ответ оборвётся.
        let stopped_at = |level: f32, human: bool, scale: f64| {
            let gate = OwnVoice::default().gate(scale, true, human);
            let mut det = DoubleTalkDetector::default();
            (0..400).find(|i| {
                let amp = if i % 80 < 12 { level / 0.45 } else { 15.0 };
                let frame: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, amp)).collect();
                let raw = rms(&frame) as f32;
                det.observe_over(&crate::cloud_voice::louder(&frame, gain as f32), gate * gain, human, stats(raw))
            })
        };
        let stopped = |level, human| stopped_at(level, human, OwnVoice::scale(12, 7.5, true));
        for level in [62.0, 133.0, 160.0] {
            assert_eq!(stopped(level, false), None, "обрывок {level} оборвал ответ");
        }
        assert!(stopped(85.0, true).is_some_and(|i| i < 12), "тихий человек перебивает");
        assert_eq!(stopped(45.0, true), None, "детектор речи услышал шум, а это обрывок");
        assert!(stopped(400.0, false).is_some_and(|i| i < 12), "громкий голос перебивает и без детектора речи");

        // Полная громкость и микрофон +15 дБ: те же обрывки в три раза сильнее.
        let loud = OwnVoice::scale(15, 10.0, true);
        assert_eq!(stopped_at(160.0 * 3.1, false, loud), None);
        assert!(stopped_at(300.0, true, loud).is_some_and(|i| i < 12), "человека детектор речи слышит и на полной громкости");
    }

    #[test]
    fn own_voice_scale_follows_the_microphone_and_the_volume() {
        let scale = OwnVoice::scale;
        assert!((scale(12, 7.5, true) - 1.0).abs() < 0.001);
        assert!((scale(0, 7.5, true) - 0.251).abs() < 0.002, "без усиления микрофона тихий голос не теряем");
        assert!((scale(18, 7.5, true) - 1.995).abs() < 0.01);
        let by_volume: Vec<_> = (0..=10).map(|v| scale(12, f64::from(v), true)).collect();
        assert!(by_volume.windows(2).all(|p| p[0] < p[1]), "{by_volume:?}");
        assert!((2.0..2.5).contains(&by_volume[10]) && by_volume[4] < 0.36, "{by_volume:?}");
        assert_eq!(scale(12, 10.0, false), scale(12, 7.5, false), "без детектора речи выше не поднимаем");
        assert!(scale(12, 4.0, false) < 0.36);

        // Модель слышит обрывок не громче, чем при замере, на любой громкости и с любым микрофоном.
        let own = OwnVoice::default();
        for (mic, volume) in [(0, 3.0), (12, 7.5), (15, 10.0), (42, 10.0)] {
            let scale = scale(mic, volume, true);
            let heard = 160.0 * scale * f64::from(own.hush(scale));
            assert!(heard <= 160.5, "{mic} дБ, громкость {volume}: {heard}");
        }
        assert_eq!(own.hush(0.25), 1.0, "тихий звук не трогаем");
    }

    #[test]
    fn barge_in_is_never_more_sensitive_than_before_without_the_vad() {
        let mut own = OwnVoice::default();
        for learned in [0.0, 300.0] {
            own.remember(learned);
            for mic in [0, 6, 12, 24, 42] {
                for volume in 0..=10 {
                    for vad in [true, false] {
                        assert!(own.gate(OwnVoice::scale(mic, f64::from(volume), vad), true, false) >= 115.0, "{mic} дБ, {volume}");
                    }
                }
            }
        }
        // Человека слышит детектор речи: тихий голос прерывает, чем тише ответ, тем легче.
        assert!(own.gate(OwnVoice::scale(0, 5.0, true), true, true) < 10.0);
        assert_eq!(own.gate(OwnVoice::scale(12, 7.0, true), false, true), 0.0, "другие сервисы как раньше");
    }

    #[test]
    fn a_false_stop_teaches_the_speaker_its_own_voice() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let silent = Duration::MAX;
        // (через сколько мс детектор речи услышал человека, через сколько пришли слова)
        let after = |own: &mut OwnVoice, level: f64, human: Option<u64>, words: Option<u64>| {
            own.stopped(t0, level);
            (0..400u64).map(|i| i * 10).filter_map(|ms| {
                let said = words.filter(|w| ms >= *w).map_or(silent, |w| Duration::from_millis(ms - w));
                own.learn(at(ms), human.is_some_and(|h| ms >= h), said).map(|_| ms)
            }).next()
        };
        let mut own = OwnVoice::default();
        assert_eq!(own.gate(1.0, false, false), 0.0, "другим сервисам порог нужен, только если колонка ошиблась");
        assert_eq!(after(&mut own, 300.0, Some(1200), None), None, "человека услышал детектор речи");
        assert_eq!(after(&mut own, 300.0, None, Some(2000)), None, "пришли слова");
        assert_eq!(own.gate(1.0, false, false), 0.0);
        assert_eq!(after(&mut own, 300.0, Some(1900), None), Some(2500), "человек удивился уже после обрыва");
        assert_eq!((own.gate(1.0, false, false), own.gate(1.0, true, false)), (450.0, 450.0));
        assert_eq!(after(&mut own, 200.0, None, None), None, "тише известного");
        assert!(after(&mut own, 9000.0, None, None).is_some());
        assert_eq!(own.gate(1.0, false, false), OwnVoice::TOP, "человека всё равно можно услышать");

        let mut own = OwnVoice::default();
        own.stopped(t0, 300.0);
        own.forget();
        assert_eq!(own.learn(at(5000), false, silent), None, "разговор закончили раньше: вывода нет");

        // Тот же обрывок после урока ответ не прерывает, человек прерывает.
        let mut own = OwnVoice::default();
        let stats = |level| CaptureStats { firmware_clean: true, echo_active: false, ..converged_stats(level, level) };
        let run = |own: &OwnVoice, level: f64, human: bool| {
            let mut det = DoubleTalkDetector::default();
            (0..30).any(|i| {
                let frame: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, (level / 0.45) as f32)).collect();
                det.observe_over(&frame, own.gate(1.0, false, human), human, stats(level as f32))
            }).then(|| det.loudest())
        };
        let level = run(&own, 200.0, false).expect("первый раз ошиблась");
        assert!((120.0..320.0).contains(&level), "{level}");
        assert!(after(&mut own, level, None, None).is_some());
        assert_eq!(run(&own, 200.0, false), None);
        assert!(run(&own, 200.0, true).is_some());
        assert!(run(&own, 700.0, false).is_some());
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
            firmware_clean: false,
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
            firmware_clean: false,
        };
        let frame: Vec<_> = (0..160).map(|n| speech(n, 12.0)).collect();
        det.warm(&frame, stats);
        assert!(!det.echo_leaking(stats));
    }

    /// Прошивка убрала эхо сама: громкий голос хозяина — не просочившееся эхо, и «стоп» не ждёт.
    #[test]
    fn voice_is_not_an_echo_when_firmware_removed_it() {
        let mut det = DoubleTalkDetector::default();
        let quiet = CaptureStats {
            in_rms: 3.0,
            out_rms: 3.0,
            render_rms: 2500.0,
            erle_db: 0.2,
            delay_ms: 176,
            echo_active: false,
            converged: true,
            firmware_clean: true,
        };
        for _ in 0..100 {
            assert!(!det.observe(&[3, -3].repeat(80), false, quiet));
        }
        let loud = CaptureStats { in_rms: 600.0, out_rms: 600.0, ..quiet };
        let mut heard = false;
        for k in 0..12 {
            let frame: Vec<_> = (0..160).map(|n| speech(k * 160 + n, 600.0)).collect();
            assert!(!det.echo_leaking(loud) && !det.is_residual_echo(loud));
            heard |= det.observe(&frame, true, loud);
        }
        assert!(heard);
        let summary = det.reset().unwrap();
        assert_eq!(summary.firmware_clean, 1.0);
        assert!(summary.to_string().contains("прошивка справилась сама 100%"));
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
            firmware_clean: false,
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

    #[test]
    fn lite_loud_echo_burst_and_reverb_tail_do_not_trigger() {
        let mut det = DoubleTalkDetector::default();
        let boost = |frame: &[i16]| crate::cloud_voice::louder(&super::super::boost(frame, 5), 1.8);
        let burst_stats = CaptureStats {
            in_rms: 1769.0,
            out_rms: 157.0,
            render_rms: 1800.0,
            erle_db: 13.4,
            delay_ms: 144,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        for i in 0..12 {
            let raw: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 220.0)).collect();
            let detect = boost(&raw);
            assert!(det.is_residual_echo(burst_stats));
            assert!(!det.observe(&detect, false, burst_stats), "burst echo triggered at {i}");
        }
        let tail_stats = CaptureStats {
            in_rms: 200.0,
            out_rms: 150.0,
            render_rms: 300.0,
            erle_db: 11.3,
            delay_ms: 144,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        for i in 12..17 {
            let raw: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 210.0)).collect();
            let detect = boost(&raw);
            assert!(det.is_residual_echo(tail_stats));
            assert!(!det.observe(&detect, false, tail_stats), "reverb tail triggered at {i}");
        }
    }

    #[test]
    fn lite_first_reply_weak_erle_is_marked_leaking_and_residual() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 167.0,
            out_rms: 124.0,
            render_rms: 900.0,
            erle_db: 0.2,
            delay_ms: 144,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        let frame: Vec<i16> = (0..160).map(|n| speech(n, 180.0)).collect();
        det.warm(&frame, stats);
        assert!(det.echo_leaking(stats));
        for i in 0..16 {
            let f: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 180.0)).collect();
            assert!(!det.observe(&f, false, stats), "weak ERLE triggered at {i}");
        }
    }

    #[test]
    fn real_user_speech_over_lite_echo_still_triggers() {
        for human in [true, false] {
            let mut det = DoubleTalkDetector::default();
            let stats = CaptureStats {
                in_rms: 1769.0,
                out_rms: 620.0,
                render_rms: 1800.0,
                erle_db: 13.4,
                delay_ms: 144,
                echo_active: true,
                converged: true,
                firmware_clean: false,
            };
            let mut hit_ms = None;
            for i in 0..16 {
                let frame: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 850.0)).collect();
                if det.observe(&frame, human, stats) {
                    hit_ms = Some((i + 1) * 10);
                    break;
                }
            }
            let elapsed = hit_ms.expect("real speech over Lite echo must trigger");
            assert!(elapsed <= 120, "human={human} took {elapsed}ms");
        }
    }

    #[test]
    fn echo_leaking_clears_when_quiet_reply_echo_subsides() {
        let mut det = DoubleTalkDetector::default();
        let spike = CaptureStats {
            in_rms: 500.0,
            out_rms: 300.0,
            render_rms: 1200.0,
            erle_db: 0.2,
            delay_ms: 140,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        let f_spike: Vec<i16> = (0..160).map(|n| speech(n, 300.0)).collect();
        det.warm(&f_spike, spike);
        assert!(det.echo_leaking(spike));
        let quiet = CaptureStats {
            in_rms: 67.0,
            out_rms: 49.0,
            render_rms: 400.0,
            erle_db: 0.2,
            delay_ms: 140,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        for i in 0..20 {
            let f: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 49.0)).collect();
            let _ = det.observe(&f, false, quiet);
        }
        assert!(!det.echo_leaking(quiet), "leaking should decay once quiet echo subsides");
    }

    #[test]
    fn normal_user_speech_triggers_during_lite_weak_erle() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 320.0,
            out_rms: 240.0,
            render_rms: 900.0,
            erle_db: 0.2,
            delay_ms: 136,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        let mut hit_ms = None;
        for i in 0..16 {
            let frame: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 480.0)).collect();
            if det.observe(&frame, false, stats) {
                hit_ms = Some((i + 1) * 10);
                break;
            }
        }
        let elapsed = hit_ms.expect("normal user speech during weak ERLE must trigger");
        assert!(elapsed <= 120, "took {elapsed}ms");
    }
}
