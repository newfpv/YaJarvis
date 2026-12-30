//! Тихая и далёкая речь. Прошивка принимает шёпот за шум и глушит его в основном канале, поэтому
//! рядом слушаем необработанный микрофон: срезаем гул комнаты и усиливаем.
use crate::{audio::MIC_RATE, whisper::{Meter, name}};
use std::collections::VecDeque;

const RATE: usize = MIC_RATE as usize;
/// Срез гула ниже 150 Гц.
const HUM: f32 = 0.94;
/// До такого пика тянем тихую речь для детектора имени, но не больше чем на 24 дБ.
const PEAK: f32 = 3300.0;
const MOST: f32 = 16.0;
/// До такой громкости усиливаем шёпот для модели.
const SPEECH: f32 = 1000.0;
/// Шёпот рядом со Станцией. Кого слышно тише, тот дальше, и ему отвечаем громче, но не больше чем на 10 дБ.
const NEAR: f32 = 40.0;
const LOUDER: f64 = 3.2;
/// Тише этого в комнате ничего не играет и не шумит.
const QUIET_ROOM: f32 = 30.0;
/// С такой долей звонких отрезков это точно голос: у шёпота больше 35% не бывает.
const ALOUD: f32 = 0.5;

/// Во сколько раз громче обычного шёпота отвечать тому, чей шёпот слышен с громкостью `level`.
pub fn loudness(level: Option<f32>) -> f64 {
    level.map_or(LOUDER, |level| f64::from(NEAR / level.max(1.0)).clamp(1.0, LOUDER))
}

#[derive(Default)]
struct Hum {
    prev: f32,
    high: f32,
}

impl Hum {
    fn cut(&mut self, x: i16) -> f32 {
        let x = f32::from(x);
        self.high = x - self.prev + HUM * self.high;
        self.prev = x;
        self.high
    }
}

/// Звук для второго детектора имени: тихое громче, отпускает за полсекунды.
#[derive(Default)]
pub struct Lift {
    hum: Hum,
    peak: f32,
}

impl Lift {
    pub fn feed(&mut self, pcm: impl Iterator<Item = i16>) -> Vec<i16> {
        pcm.map(|x| {
            let x = self.hum.cut(x);
            self.peak = x.abs().max(self.peak * 0.999875);
            (x * (PEAK / self.peak.max(PEAK / MOST)).max(1.0)) as i16
        }).collect()
    }
}

/// Что услышали в очередном куске.
#[derive(Default)]
pub struct Heard {
    /// Усиленный шёпот для модели вместо очищенного канала.
    pub whisper: Option<Vec<i16>>,
    pub speaking: bool,
}

/// Необработанный микрофон рядом с основным каналом.
#[derive(Default)]
pub struct Ear {
    /// Ответ шёпотом выключен в настройках: ничего не слушаем и не копим.
    off: bool,
    /// Последние 3 с; они же до срабатывания имени; всё, что сказали, пока открывался разговор.
    recent: VecDeque<i16>,
    before: Vec<i16>,
    held: Vec<i16>,
    /// Последняя реплика человека.
    pub meter: Meter,
    /// Говорят шёпотом, и слышно его с такой громкостью.
    level: Option<f32>,
    /// Эту реплику точно сказали в голос. Пока колонка думает, шорох в комнате её шёпотом не делает.
    aloud: bool,
    hum: Hum,
    /// Громкость комнаты за 3 с.
    room: VecDeque<f32>,
    quiet_room: bool,
}

impl Ear {
    pub fn turn(&mut self, on: bool) {
        if self.off == on {
            *self = Self { off: !on, ..Self::default() };
        }
    }

    /// `own` — в микрофоне звук самой колонки или микрофон выключен, `music` — колонка играет музыку.
    pub fn hear(&mut self, pcm: &[i16], own: bool, music: bool, holding: bool, live: bool) -> Heard {
        if self.off {
            return Heard::default();
        }
        self.recent.extend(pcm);
        let extra = self.recent.len().saturating_sub(RATE * 3);
        self.recent.drain(..extra);
        let high: Vec<f32> = pcm.iter().map(|&x| self.hum.cut(x)).collect();
        self.room.push_back((high.iter().map(|v| v * v).sum::<f32>() / high.len().max(1) as f32).sqrt());
        if self.room.len() > 150 {
            self.room.pop_front();
        }
        if holding && self.held.len() < RATE * 20 {
            if own { self.held.resize(self.held.len() + pcm.len(), 0) } else { self.held.extend(pcm) }
        }
        if !holding && !live {
            return Heard::default();
        }
        if own {
            self.meter.playing();
            self.aloud = false;
            return Heard::default();
        }
        self.meter.feed(pcm);
        match self.meter.whispering(self.level.is_some()) {
            // Среди шороха, воды и остатков своей музыки шёпот не отличить: посреди разговора верим ему
            // только в тихой комнате.
            Some(true) if self.level.is_none() && (self.aloud || music || !self.quiet_room()) => {}
            Some(true) => self.level = self.meter.level(),
            Some(false) => {
                self.level = None;
                self.aloud = self.aloud || self.meter.voiced().is_some_and(|share| share > ALOUD);
            }
            None => {}
        }
        let gain = self.level.map(gain);
        Heard {
            whisper: gain.filter(|_| live).map(|gain| high.iter().map(|v| (v * gain) as i16).collect()),
            speaking: gain.is_some() && self.meter.speaking(),
        }
    }

    /// В комнате тихо: в паузах речи почти ничего не слышно.
    pub fn quiet_room(&mut self) -> bool {
        let mut levels: Vec<f32> = self.room.iter().copied().collect();
        levels.sort_by(f32::total_cmp);
        let limit = if self.quiet_room { QUIET_ROOM * 1.5 } else { QUIET_ROOM };
        self.quiet_room = levels.len() >= 50 && levels[levels.len() / 4] < limit;
        self.quiet_room
    }

    /// Последним сказали имя, и сказали его шёпотом.
    pub fn whispered(&mut self) -> bool {
        name(self.recent.make_contiguous()).whispering(false) == Some(true)
    }

    /// Перед последним словом была тишина.
    pub fn after_silence(&mut self) -> bool {
        crate::addressed::after_silence(self.recent.make_contiguous())
    }

    /// Последним сказали что-то в голос: не шорох, не стук и не шёпот.
    pub fn voiced(&mut self) -> bool {
        name(self.recent.make_contiguous()).whispering(false) == Some(false)
    }

    /// Начинается разговор. Вернёт, как сказали имя; `by_word` — его действительно сказали.
    pub fn wake(&mut self, by_word: bool) -> Option<Meter> {
        if self.off {
            return None;
        }
        self.held.clear();
        self.before = self.recent.iter().copied().collect();
        self.meter = Meter::default();
        self.level = None;
        self.aloud = false;
        let name = by_word.then(|| name(self.recent.make_contiguous()))?;
        if name.whispering(false) == Some(true) {
            self.level = name.level();
        }
        Some(name)
    }

    /// Начало разговора шёпотом: `before` отсчётов до срабатывания имени и всё, что после.
    pub fn first(&mut self, before: usize) -> Option<Vec<i16>> {
        let (held, all) = (std::mem::take(&mut self.held), std::mem::take(&mut self.before));
        let gain = gain(self.level?);
        let mut hum = Hum::default();
        Some(all[all.len().saturating_sub(before)..].iter().chain(&held).map(|&x| (hum.cut(x) * gain) as i16).collect())
    }

    pub fn level(&self) -> Option<f32> {
        self.level
    }

    /// Последнюю реплику сказали в голос.
    pub fn voice(&self) -> bool {
        self.level.is_none() && self.meter.whispering(false) == Some(false)
    }
}

/// Как сказали последнюю реплику. Смотрим, пока приходят её слова: к началу ответа в памяти может
/// остаться один шорох комнаты, а он похож на шёпот.
#[derive(Default)]
pub struct Question {
    /// Реплика и длина её расшифровки.
    seen: (i64, usize),
    voice: bool,
    level: Option<f32>,
    how: String,
}

impl Question {
    /// `hushed` — разговор уже идёт шёпотом.
    pub fn hear(&mut self, turn: (i64, usize), ear: &Ear, hushed: bool) {
        // Начали в голос — конец той же фразы шёпотом уже не станет, а расшифровка может и опоздать.
        if turn.1 == 0 || turn == self.seen || turn.0 == self.seen.0 && self.voice {
            return;
        }
        self.seen = turn;
        self.voice = ear.meter.whispering(hushed) == Some(false);
        self.level = ear.level().filter(|_| !self.voice);
        self.how = ear.meter.describe();
    }

    /// Громкость шёпота (`None` — голос) и описание для журнала. Слов этой реплики не было — судим по микрофону.
    pub fn whisper(&self, turn: i64, ear: &Ear) -> (Option<f32>, String) {
        if turn != 0 && turn == self.seen.0 { (self.level, self.how.clone()) } else { (ear.level(), ear.meter.describe()) }
    }
}

fn gain(level: f32) -> f32 {
    (SPEECH / level.max(1.0)).clamp(1.0, MOST)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        ((*seed >> 16) as i32 % 2001 - 1000) as f32 / 1000.0
    }

    /// Секунда тишины и секунда шёпота громкостью `level`; гул 50 Гц громче самого шёпота.
    fn whisper(level: f32) -> Vec<i16> {
        let mut seed = 5;
        (0..RATE * 2).map(|i| {
            let hum = (i as f32 / RATE as f32 * std::f32::consts::TAU * 50.0).sin() * 25.0;
            let on = i > RATE && i % (RATE * 3 / 10) < RATE / 5;
            (hum + noise(&mut seed) * 3.0 + if on { noise(&mut seed) * level } else { 0.0 }) as i16
        }).collect()
    }

    fn rms(pcm: &[i16]) -> f32 {
        (pcm.iter().map(|&v| f32::from(v).powi(2)).sum::<f32>() / pcm.len().max(1) as f32).sqrt()
    }

    fn hear(ear: &mut Ear, pcm: &[i16], holding: bool, live: bool) -> Vec<i16> {
        pcm.chunks(320).filter_map(|c| ear.hear(c, false, false, holding, live).whisper).flatten().collect()
    }

    #[test]
    fn switched_off_ear_treats_whisper_as_usual_speech() {
        let clip = whisper(60.0);
        let mut ear = Ear::default();
        hear(&mut ear, &clip, false, false);
        assert!(ear.wake(true).is_some());
        assert!(ear.level().is_some());
        ear.turn(false);
        assert!(ear.level().is_none() && !ear.whispered(), "прошлый шёпот забыт");
        assert!(hear(&mut ear, &clip, true, true).is_empty());
        assert!(ear.wake(true).is_none() && ear.first(RATE).is_none() && !ear.voice() && !ear.quiet_room());
        ear.turn(false);
        ear.turn(true);
        hear(&mut ear, &clip, false, false);
        assert!(ear.wake(true).is_some_and(|name| name.whispering(false) == Some(true)), "включили снова");
        ear.turn(true);
        assert!(ear.level().is_some(), "повторное «включено» разговор не сбивает");
    }

    #[test]
    fn far_whisper_reaches_the_model_loud_and_whole() {
        let clip = whisper(60.0);
        let mut ear = Ear::default();
        hear(&mut ear, &clip, false, false);
        let name = ear.wake(true).unwrap();
        assert_eq!(name.whispering(false), Some(true), "{}", name.describe());
        hear(&mut ear, &clip, true, false);
        let first = ear.first(RATE).unwrap();
        assert_eq!(first.len(), RATE + clip.len(), "имя и всё, что сказали, пока открывался разговор");
        assert!(rms(&first[RATE * 2..]) > rms(&clip[RATE..]) * 6.0, "{} {}", rms(&first[RATE * 2..]), rms(&clip[RATE..]));
        assert!(rms(&hear(&mut ear, &clip, false, true)[RATE..]) > 300.0);
    }

    #[test]
    fn own_sound_is_not_sent_or_taken_for_a_whisper() {
        let mut ear = Ear::default();
        hear(&mut ear, &whisper(60.0), false, false);
        ear.wake(true);
        for c in vec![9000i16; RATE].chunks(320) {
            assert!(ear.hear(c, true, false, true, false).whisper.is_none());
        }
        assert_eq!(rms(&ear.first(0).unwrap()), 0.0, "отклик колонки модель не слышит");
        assert!(ear.hear(&[9000; 320], true, false, false, true).whisper.is_none());
    }

    fn voice() -> Vec<i16> {
        (0..RATE * 2).map(|i| {
            let t = i as f32 / RATE as f32 * std::f32::consts::TAU * 130.0;
            if i > RATE && i % (RATE * 3 / 10) < RATE / 5 { ((1..12).map(|k| (t * k as f32).sin() / k as f32).sum::<f32>() * 300.0) as i16 } else { 0 }
        }).collect()
    }

    /// Спросили в голос, модель думает 8 с, а в комнате шуршат.
    #[test]
    fn rustle_while_thinking_does_not_make_the_answer_a_whisper() {
        let mut ear = Ear::default();
        hear(&mut ear, &whisper(0.0), false, false);
        ear.wake(false);
        hear(&mut ear, &voice(), false, true);
        for _ in 0..4 {
            hear(&mut ear, &whisper(60.0), false, true);
        }
        assert_eq!(ear.meter.whispering(false), Some(true), "вопрос уже забыт, слышен только шорох");
        assert_eq!(ear.level(), None, "спросили в голос");
        // Колонка ответила, дальше человек шепчет сам.
        ear.hear(&[9000; 320], true, false, false, true);
        hear(&mut ear, &whisper(60.0), false, true);
        assert!(ear.level().is_some(), "новую реплику сказали шёпотом");
    }

    #[test]
    fn a_voice_goes_the_usual_way() {
        let voice = voice();
        let mut ear = Ear::default();
        hear(&mut ear, &whisper(60.0), false, false);
        ear.wake(true);
        assert!(ear.level().is_some());
        hear(&mut ear, &voice, false, true);
        assert_eq!(ear.level(), None, "заговорили в голос");
        assert!(ear.first(0).is_none());
        assert!(ear.wake(false).is_none(), "разговор начали кнопкой");
    }

    /// Мини 2, 28.12: спросили в голос, поиск занял 8 с, и вместо вопроса остался шорох комнаты.
    #[test]
    fn a_long_search_does_not_turn_a_voice_into_a_whisper() {
        let voice: Vec<i16> = (0..RATE * 2).map(|i| {
            let t = i as f32 / RATE as f32 * std::f32::consts::TAU * 130.0;
            if i % (RATE * 3 / 10) < RATE / 5 { ((1..12).map(|k| (t * k as f32).sin() / k as f32).sum::<f32>() * 300.0) as i16 } else { 0 }
        }).collect();
        let (mut ear, mut question) = (Ear::default(), Question::default());
        hear(&mut ear, &voice, false, true);
        question.hear((1, 20), &ear, false);
        for _ in 0..4 { hear(&mut ear, &whisper(60.0), false, true); }
        assert_eq!(ear.meter.whispering(false), Some(true), "шорох неотличим от шёпота");
        question.hear((1, 21), &ear, false);
        assert_eq!(question.whisper(1, &ear).0, None, "точка в расшифровке пришла позже");
        // Колонка ответила, следующий вопрос — новая реплика.
        ear.hear(&[9000; 320], true, false, false, true);
        hear(&mut ear, &whisper(60.0), false, true);
        question.hear((2, 5), &ear, false);
        assert!(question.whisper(2, &ear).0.is_some(), "следующий вопрос правда шёпотом");
        hear(&mut ear, &voice, false, true);
        question.hear((2, 15), &ear, true);
        assert_eq!(question.whisper(2, &ear).0, None, "заговорили в голос");
    }

    #[test]
    fn a_noisy_kitchen_does_not_start_a_whisper() {
        let mut ear = Ear::default();
        let water: Vec<i16> = (0..RATE * 4).map({ let mut seed = 5; move |_| (noise(&mut seed) * 300.0) as i16 }).collect();
        hear(&mut ear, &water, false, false);
        ear.wake(false);
        let splash: Vec<i16> = whisper(900.0).iter().zip(&water).map(|(a, b)| a + b).collect();
        hear(&mut ear, &splash, false, true);
        assert_eq!(ear.meter.whispering(false), Some(true), "сам по себе плеск неотличим от шёпота");
        assert_eq!(ear.level(), None);
    }

    /// Музыка колонки очищена не до конца, и её остаток шуршит, как шёпот.
    #[test]
    fn leftovers_of_music_do_not_start_a_whisper() {
        for (music, name, expected) in [(true, false, false), (false, false, true), (true, true, true)] {
            let mut ear = Ear::default();
            hear(&mut ear, &whisper(60.0), false, false);
            ear.wake(name);
            for c in whisper(60.0).chunks(320) {
                ear.hear(c, false, music, false, true);
            }
            assert_eq!(ear.level().is_some(), expected, "музыка {music}, имя шёпотом {name}");
        }
    }

    #[test]
    fn farther_people_are_answered_louder() {
        assert_eq!(loudness(Some(NEAR * 2.0)), 1.0);
        assert!((loudness(Some(NEAR / 2.0)) - 2.0).abs() < 1e-6);
        assert_eq!(loudness(Some(1.0)), LOUDER);
        assert_eq!(loudness(None), LOUDER, "шёпот едва слышен");
    }

    #[test]
    fn music_keeps_the_noise_reduced_channel() {
        let mut ear = Ear::default();
        assert!(!ear.quiet_room(), "комнату ещё не слышали");
        hear(&mut ear, &whisper(60.0), false, false);
        assert!(ear.quiet_room(), "слово в тишине комнату шумной не делает");
        hear(&mut ear, &whisper(0.0).iter().zip([600, -600].iter().cycle()).map(|(a, b)| a + b).cycle().take(RATE * 3).collect::<Vec<_>>(), false, false);
        assert!(!ear.quiet_room());
    }

    #[test]
    fn lift_raises_a_whisper_and_leaves_a_voice() {
        let quiet = whisper(60.0);
        assert!(rms(&Lift::default().feed(quiet.iter().copied())[RATE..]) > rms(&quiet[RATE..]) * 5.0);
        let loud = [12000i16, -12000].repeat(RATE / 2);
        let out = Lift::default().feed(loud.iter().copied());
        assert!(out.iter().all(|v| v.unsigned_abs() < 25000));
    }
}
