//! Шёпот: голосовые связки молчат, поэтому в речи почти нет звонких отрезков с высотой тона.
//! Громкость ни о чём не говорит: обычный голос из дальней комнаты бывает тише шёпота рядом.
use crate::audio::MIC_RATE;
use std::{collections::VecDeque, time::{Duration, Instant}};

/// Тон ищем на 8 кГц: выше 400 Гц голос не бывает, а считать вчетверо меньше.
const RATE: usize = MIC_RATE as usize / 2;
const HOP: usize = RATE / 50;
const FRAME: usize = HOP * 2;
/// 75–400 Гц.
const LAGS: std::ops::Range<usize> = RATE / 400..RATE / 75;
/// Помним последние 5 с речи.
const KEEP: usize = 250;
/// Короче 0,25 с речи не судим.
const ENOUGH: usize = 12;
/// Звонких отрезков в короткой фразе у голоса больше 36%, обычно за 85%, у шёпота около 10%, редко до 35%.
const VOICED: f32 = 0.5;
const WHISPER_SHARE: f32 = 0.35;
/// Разговор уже идёт шёпотом: шорох или гул в комнате его не прерывает.
const STILL_WHISPER_SHARE: f32 = 0.45;
/// Столько после своего звука не слушаем: хвост отклика в комнате громче шёпота и весь из чистого тона.
const ECHO: usize = MIC_RATE as usize * 2 / 5;

/// Насколько кадр похож сам на себя через период голоса: 0 — шум, 1 — чистый тон.
fn pitch(frame: &[f32]) -> f32 {
    LAGS.map(|lag| {
        let (mut ab, mut aa, mut bb) = (0f32, 0f32, 0f32);
        for (a, b) in frame.iter().zip(&frame[lag..]) {
            ab += a * b;
            aa += a * a;
            bb += b * b;
        }
        ab / (aa * bb).sqrt().max(1.0)
    })
    .fold(0.0, f32::max)
}

/// Слушает речь человека по кускам с микрофона.
#[derive(Default)]
pub struct Meter {
    rest: Vec<f32>,
    odd: Option<i16>,
    /// Срез гула ниже 65 Гц: прошлый вход и выход.
    hum: (f32, f32),
    /// Громкость и звонкость кадров.
    frames: VecDeque<(f32, f32)>,
    /// Сколько ещё отсчётов занято хвостом своего звука.
    echo: usize,
}

impl Meter {
    /// Играет сама колонка: дальше — новая реплика человека, но сначала стихнет эхо.
    pub fn playing(&mut self) {
        *self = Self { echo: ECHO, ..Self::default() };
    }

    pub fn feed(&mut self, pcm: &[i16]) {
        let echo = self.echo.min(pcm.len());
        self.echo -= echo;
        for &v in &pcm[echo..] {
            let Some(a) = self.odd.take() else { self.odd = Some(v); continue };
            let x = (f32::from(a) + f32::from(v)) / 2.0;
            let y = x - self.hum.0 + 0.95 * self.hum.1;
            self.hum = (x, y);
            self.rest.push(y);
            if self.rest.len() == FRAME {
                let level = (self.rest.iter().map(|v| v * v).sum::<f32>() / FRAME as f32).sqrt();
                if self.frames.len() == KEEP {
                    self.frames.pop_front();
                }
                self.frames.push_back((level, pitch(&self.rest)));
                self.rest.drain(..HOP);
            }
        }
    }

    /// Шепчет ли человек, если до этого разговор шёл шёпотом (`already`) или голосом; `None` — речи пока мало.
    pub fn whispering(&self, already: bool) -> Option<bool> {
        let limit = if already { STILL_WHISPER_SHARE } else { WHISPER_SHARE };
        self.voiced().map(|share| share < limit)
    }

    /// Доля звонких отрезков в речи.
    pub fn voiced(&self) -> Option<f32> {
        let mut levels: Vec<f32> = self.frames.iter().map(|f| f.0).collect();
        levels.sort_by(f32::total_cmp);
        let (floor, loud) = (levels.get(levels.len() / 10)?, levels.get(levels.len() * 9 / 10)?);
        let speech = (floor * 2.2).max(loud * 0.25).max(12.0);
        let (said, voiced) = self.frames.iter().filter(|f| f.0 >= speech)
            .fold((0usize, 0usize), |(n, v), f| (n + 1, v + usize::from(f.1 > VOICED)));
        (said >= ENOUGH).then(|| voiced as f32 / said as f32)
    }
}

/// Доля звонких отрезков для журнала.
pub fn percent(share: Option<f32>) -> String {
    share.map_or("— речи мало".into(), |share| format!("{:.0}%", share * 100.0))
}

/// Как сказали имя в конце записи.
pub fn name(clip: &[i16]) -> Meter {
    let mut meter = Meter::default();
    meter.feed(&clip[clip.len().saturating_sub(MIC_RATE as usize * 3 / 2)..]);
    meter
}

/// Имя в конце записи сказали шёпотом.
pub fn whispered(clip: &[i16]) -> bool {
    name(clip).whispering(false) == Some(true)
}

/// Имя шёпотом: модель слова училась на голосе и уверена в нём меньше. Порог для шёпота свой, но
/// только если в записи действительно шёпот.
#[derive(Default)]
pub struct Name {
    checked: Option<Instant>,
    /// Лучшая уверенность попытки, которая до порога не дошла.
    miss: Option<(Instant, f32)>,
}

impl Name {
    /// Живой шёпот даёт 0,26–0,52. Другие слова шёпотом («барбарис», «кипарис»), шум воды и шипение
    /// выше 0,16 не поднимаются.
    const ENOUGH: f32 = 0.2;
    const WORTH: f32 = 0.12;

    /// Пора проверить запись: уверенности для шёпота хватает. Не чаще раза в 100 мс.
    pub fn heard(&mut self, now: Instant, prob: f32) -> bool {
        if prob < Self::ENOUGH || self.checked.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(100)) {
            return false;
        }
        self.checked = Some(now);
        true
    }

    /// Попытка кончилась, а слово не сработало: сколько уверенности набралось.
    pub fn missed(&mut self, now: Instant, prob: f32, woke: bool) -> Option<f32> {
        if woke {
            self.miss = None;
            return None;
        }
        if prob >= Self::WORTH && self.miss.is_none_or(|(_, best)| prob > best) {
            self.miss = Some((self.miss.map_or(now, |(at, _)| at), prob));
        }
        let (at, best) = self.miss?;
        (now.saturating_duration_since(at) >= Duration::from_millis(600) && prob < Self::WORTH).then(|| {
            self.miss = None;
            best
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: usize = MIC_RATE as usize;

    fn hiss(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        ((*seed >> 16) as i32 % 2001 - 1000) as f32 / 1000.0
    }

    /// Слоги по 0,2 с через 0,1 с: `voice` — гласные с тоном 130 Гц, иначе шипение той же громкости.
    fn speech(voice: bool, level: f32, room: f32) -> Vec<i16> {
        let mut seed = 5;
        (0..SECOND * 3 / 2).map(|i| {
            let on = i > SECOND / 2 && i % (SECOND * 3 / 10) < SECOND / 5;
            let t = i as f32 / SECOND as f32 * std::f32::consts::TAU * 130.0;
            let tone = (1..12).map(|k| (t * k as f32).sin() / k as f32).sum::<f32>();
            let sound = if voice { tone } else { hiss(&mut seed) };
            (if on { sound * level } else { 0.0 } + hiss(&mut seed) * room) as i16
        }).collect()
    }

    #[test]
    fn whisper_is_told_by_the_missing_tone_not_by_loudness() {
        assert!(whispered(&speech(false, 1200.0, 20.0)));
        assert!(whispered(&speech(false, 300.0, 20.0)));
        assert!(!whispered(&speech(true, 1200.0, 20.0)));
        assert!(!whispered(&speech(true, 150.0, 20.0)), "тихий голос — не шёпот");
    }

    #[test]
    fn silence_and_a_click_are_not_whisper() {
        assert!(!whispered(&[]));
        assert!(!whispered(&vec![0; SECOND * 3]));
        assert!(!whispered(&speech(false, 0.0, 5.0)));
        let mut click = speech(false, 0.0, 5.0);
        click[SECOND..SECOND + 800].fill(9000);
        assert_eq!({ let mut m = Meter::default(); m.feed(&click); m.whispering(false) }, None);
    }

    /// Сразу после имени звучит отклик, и его хвост в комнате слышен вместе с вопросом.
    #[test]
    fn echo_of_the_wake_sound_is_not_a_voice() {
        let question = speech(false, 60.0, 6.0);
        let heard: Vec<i16> = question.iter().enumerate().map(|(i, &v)| {
            let t = i as f32 / SECOND as f32;
            let cue = (t * std::f32::consts::TAU * 220.0).sin() * 6000.0 * (-6.9 * t / 0.35).exp();
            v.saturating_add(cue as i16)
        }).collect();
        let mut meter = Meter::default();
        meter.feed(&heard);
        assert_ne!(meter.whispering(false), Some(true), "без паузы на эхо шёпот не узнать");
        for chunk in [320, 7000] {
            meter.playing();
            heard.chunks(chunk).for_each(|c| meter.feed(c));
            assert_eq!(meter.whispering(false), Some(true));
        }
        meter.playing();
        meter.feed(&speech(true, 800.0, 6.0));
        assert_eq!(meter.whispering(true), Some(false), "ответили голосом — это голос");
    }

    #[test]
    fn chunk_size_does_not_matter() {
        let clip = speech(true, 800.0, 20.0);
        let (mut whole, mut parts) = (Meter::default(), Meter::default());
        whole.feed(&clip);
        clip.chunks(333).for_each(|c| parts.feed(c));
        assert_eq!(whole.frames, parts.frames);
        assert_eq!(whole.whispering(false), Some(false));
        assert_eq!(whole.whispering(true), Some(false), "заговорили в голос — отвечаем в голос");
        for _ in 0..10 { whole.feed(&clip); }
        assert_eq!(whole.frames.len(), KEEP);
    }

    #[test]
    fn whispered_name_has_its_own_threshold() {
        let (t, ms) = (Instant::now(), Duration::from_millis);
        let mut name = Name::default();
        assert!(!name.heard(t, 0.17));
        assert!(name.heard(t, 0.26));
        assert!(!name.heard(t + ms(50), 0.6), "запись проверяем не на каждом кадре");
        assert!(name.heard(t + ms(100), 0.6));
    }

    #[test]
    fn a_missed_name_is_reported_once_after_it_ends() {
        let (t, ms) = (Instant::now(), Duration::from_millis);
        let mut name = Name::default();
        assert_eq!(name.missed(t, 0.1, false), None);
        assert_eq!(name.missed(t + ms(20), 0.25, false), None);
        assert_eq!(name.missed(t + ms(100), 0.35, false), None);
        assert_eq!(name.missed(t + ms(700), 0.05, false), Some(0.35));
        assert_eq!(name.missed(t + ms(800), 0.05, false), None);
        name.missed(t + ms(900), 0.3, false);
        assert_eq!(name.missed(t + ms(1000), 0.9, true), None);
        assert_eq!(name.missed(t + ms(1700), 0.0, false), None);
    }
}
