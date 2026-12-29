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
/// Тон, который держится 0,14 с подряд, — это голос, сколько бы шороха ни было вокруг.
const STEADY: usize = 7;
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

/// Срез низких частот: прошлый вход и выход.
#[derive(Clone, Copy, Default)]
struct Cut(f32, f32);

impl Cut {
    fn pass(&mut self, x: f32, keep: f32) -> f32 {
        self.1 = x - self.0 + keep * self.1;
        self.0 = x;
        self.1
    }
}

/// Кадр речи: громкость согласных (выше 1,5 кГц) и голоса (ниже 4 кГц без гула комнаты), звонкость.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    hiss: f32,
    voice: f32,
    pitch: f32,
}

/// Слушает речь человека по кускам с микрофона.
#[derive(Default)]
pub struct Meter {
    rest: Vec<f32>,
    /// Энергия согласных: мощность верхних частот по отсчётам `rest`.
    hiss: Vec<f32>,
    odd: Option<(f32, f32)>,
    low: [Cut; 2],
    high: [Cut; 2],
    last: f32,
    frames: VecDeque<Frame>,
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
            let v = f32::from(v);
            let mut hiss = v;
            self.high.iter_mut().for_each(|cut| hiss = cut.pass(hiss, 0.555));
            let Some((a, power)) = self.odd.take() else { self.odd = Some((v, hiss * hiss)); continue };
            let mut x = (a + v) / 2.0;
            self.low.iter_mut().for_each(|cut| x = cut.pass(x, 0.889));
            self.rest.push((x + self.last) / 2.0);
            self.last = x;
            self.hiss.push((power + hiss * hiss) / 2.0);
            if self.rest.len() == FRAME {
                if self.frames.len() == KEEP {
                    self.frames.pop_front();
                }
                let level = |power: f32| (power / FRAME as f32).sqrt();
                self.frames.push_back(Frame {
                    hiss: level(self.hiss.iter().sum()),
                    voice: level(self.rest.iter().map(|v| v * v).sum()),
                    pitch: pitch(&self.rest),
                });
                self.rest.drain(..HOP);
                self.hiss.drain(..HOP);
            }
        }
    }

    /// Шепчет ли человек, если до этого разговор шёл шёпотом (`already`) или голосом; `None` — речи пока мало.
    pub fn whispering(&self, already: bool) -> Option<bool> {
        let (limit, steady) = if already { (STILL_WHISPER_SHARE, STEADY + 3) } else { (WHISPER_SHARE, STEADY) };
        self.voiced().map(|share| share < limit && self.steady() < steady)
    }

    /// С какой громкости кадр — речь: по согласным и по голосу.
    fn speech(&self) -> Option<(f32, f32)> {
        let limit = |level: fn(&Frame) -> f32| {
            let mut levels: Vec<f32> = self.frames.iter().map(level).collect();
            levels.sort_by(f32::total_cmp);
            let (floor, loud) = (levels.get(levels.len() / 10)?, levels.get(levels.len() * 9 / 10)?);
            Some((floor * 2.2).max(loud * 0.25).max(2.0))
        };
        Some((limit(|f| f.hiss)?, limit(|f| f.voice)?))
    }

    /// Доля звонких отрезков в речи. Ровный гул с тоном сам по себе звонким отрезком не считается.
    pub fn voiced(&self) -> Option<f32> {
        let (hiss, voice) = self.speech()?;
        let (said, voiced) = self.frames.iter().filter(|f| f.hiss >= hiss || f.voice >= voice)
            .fold((0usize, 0usize), |(n, v), f| (n + 1, v + usize::from(f.pitch > VOICED && f.voice >= voice)));
        (said >= ENOUGH).then(|| voiced as f32 / said as f32)
    }

    /// Самый длинный отрезок голоса без перерыва, кадров.
    fn steady(&self) -> usize {
        let Some((_, voice)) = self.speech() else { return 0 };
        self.frames.iter().scan(0, |run, f| {
            *run = if f.pitch > VOICED && f.voice >= voice { *run + 1 } else { 0 };
            Some(*run)
        }).max().unwrap_or(0)
    }

    /// Насколько громко слышно речь.
    pub fn level(&self) -> Option<f32> {
        let (hiss, voice) = self.speech()?;
        let mut levels: Vec<f32> = self.frames.iter().filter(|f| f.hiss >= hiss || f.voice >= voice)
            .map(|f| f.hiss.hypot(f.voice)).collect();
        levels.sort_by(f32::total_cmp);
        levels.get(levels.len() * 3 / 4).copied()
    }

    /// Для журнала.
    pub fn describe(&self) -> String {
        match (self.voiced(), self.level()) {
            (Some(share), Some(level)) => format!("звонких отрезков {:.0}%, громкость {level:.0}", share * 100.0),
            _ => "речи мало".into(),
        }
    }

    /// Говорят прямо сейчас.
    pub fn speaking(&self) -> bool {
        self.speech().is_some_and(|(hiss, voice)| {
            self.frames.iter().rev().take(5).filter(|f| f.hiss >= hiss || f.voice >= voice).count() >= 3
        })
    }
}

/// Как сказали имя в конце записи.
pub fn name(clip: &[i16]) -> Meter {
    let mut meter = Meter::default();
    meter.feed(&clip[clip.len().saturating_sub(MIC_RATE as usize * 3 / 2)..]);
    meter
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
    /// В основном канале живой шёпот даёт 0,26–0,52. Другие слова шёпотом («барбарис», «кипарис»),
    /// шум воды и шипение выше 0,17 не поднимаются, а чужой разговор в комнате доходил до 0,22.
    pub const ENOUGH: f32 = 0.26;
    /// С такой уверенности шёпот после тишины проверяет модель: на Мини 2 живое имя давало и 0,20.
    pub const FAINT: f32 = 0.195;
    const WORTH: f32 = 0.12;
    /// В усиленном канале уверенность выше у всех слов.
    const LIFTED: f32 = 0.6;
    /// Ниже этого имя могло и послышаться.
    pub const SURE: f32 = 0.5;

    /// На сколько шагов чувствительность ниже обычной (5): от 0 до 4.
    fn stricter(sensitivity: i64) -> f32 {
        (5 - sensitivity.clamp(1, 5)) as f32
    }

    /// Порог имени шёпотом при этой чувствительности. Хозяин, который убавил чувствительность,
    /// просит срабатывать реже: раньше имя шёпотом её не замечало и будило колонку с 0,26 при любой настройке.
    pub fn enough(sensitivity: i64) -> f32 {
        Self::ENOUGH + 0.06 * Self::stricter(sensitivity)
    }

    /// То же для усиленного канала: от 0,6 до 0,9, чтобы и при низкой чувствительности он мог сработать.
    fn lifted_enough(sensitivity: i64) -> f32 {
        Self::LIFTED + 0.075 * Self::stricter(sensitivity)
    }

    /// Уверенность по двум каналам, приведённая к основному: её сравнивают с `enough`.
    pub fn sure(main: f32, lifted: f32, sensitivity: i64) -> f32 {
        main.max(lifted * Self::enough(sensitivity) / Self::lifted_enough(sensitivity))
    }

    /// Пора проверить запись: уверенности для шёпота хватает (`enough`). Не чаще раза в 100 мс.
    pub fn heard(&mut self, now: Instant, prob: f32, enough: f32) -> bool {
        if prob < enough || self.checked.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(100)) {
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
        if now.saturating_duration_since(at) > Duration::from_secs(2) {
            self.miss = None; // осталось от слова до разговора
            return None;
        }
        (now.saturating_duration_since(at) >= Duration::from_millis(600) && prob < Self::WORTH).then(|| {
            self.miss = None;
            best
        })
    }
}

/// Доверие к имени шёпотом. Шёпот по звуку плохо отличим от далёкой речи, телевизора и шороха,
/// особенно на тихом микрофоне. Поэтому смотрим на итог: если имя шёпотом дважды подряд разбудило колонку
/// впустую (никто ничего не спросил, имя послышалось, модель промолчала), это не шёпот, а комната.
/// Тогда имя шёпотом на время не слушаем; обычным голосом колонка зовётся как всегда.
/// Выполненная команда, ответ плагина и сбой сети пустыми не считаются; ответ колонки возвращает доверие.
#[derive(Default)]
pub struct Trust {
    fruitless: u32,
    /// Когда кончился последний пустой разговор.
    last: Option<Instant>,
    until: Option<Instant>,
    noted: Option<Instant>,
    /// Имя шёпотом только что разбудило колонку: разговор ещё не начался.
    woke: Option<Instant>,
}

impl Trust {
    /// Столько пустых разговоров подряд ещё не повод: человек мог позвать и передумать.
    const PATIENCE: u32 = 2;
    /// Первая пауза; каждая следующая вдвое дольше.
    const PAUSE: Duration = Duration::from_secs(10 * 60);
    const LONGEST: Duration = Duration::from_secs(2 * 3600);
    /// После такого спокойного времени прошлые пустые разговоры забываются.
    const FORGET: Duration = Duration::from_secs(4 * 3600);
    /// Разговор начинается сразу после срабатывания: метка старше — от слова, которое так и не дошло до разговора.
    const FRESH: Duration = Duration::from_secs(10);

    /// Слушаем ли сейчас имя шёпотом.
    pub fn listens(&self, now: Instant) -> bool {
        self.until.is_none_or(|until| now >= until)
    }

    /// Колонку разбудило именно имя шёпотом, а не обычный порог слова.
    pub fn woke(&mut self, now: Instant) {
        self.woke = Some(now);
    }

    /// Начинается разговор. Вернёт, разбудило ли его имя шёпотом; метка при этом снимается,
    /// поэтому запасной ассистент после сбоя основного второй раз тот же оклик не засчитает.
    pub fn began(&mut self, now: Instant) -> bool {
        self.woke.take().is_some_and(|at| now.saturating_duration_since(at) < Self::FRESH)
    }

    /// Разговор, начатый именем шёпотом, закончился: колонка ответила (`answered`) или сработала впустую.
    /// Вернёт паузу, если она началась.
    pub fn ended(&mut self, now: Instant, answered: bool) -> Option<Duration> {
        if answered {
            *self = Self::default();
            return None;
        }
        if self.last.is_some_and(|at| now.saturating_duration_since(at) > Self::FORGET) {
            self.fruitless = 0;
        }
        self.last = Some(now);
        self.fruitless += 1;
        let extra = self.fruitless.checked_sub(Self::PATIENCE)?;
        let pause = Self::PAUSE.saturating_mul(1 << extra.min(8)).min(Self::LONGEST);
        self.until = Some(now + pause);
        Some(pause)
    }

    /// Имя шёпотом пропущено из-за паузы: писать ли об этом в журнал (не чаще раза в пять минут).
    pub fn skipped(&mut self, now: Instant) -> bool {
        if self.noted.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(300)) {
            return false;
        }
        self.noted = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: usize = MIC_RATE as usize;

    fn noise(seed: &mut u32) -> f32 {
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
            let sound = if voice { tone } else { noise(&mut seed) };
            (if on { sound * level } else { 0.0 } + noise(&mut seed) * room) as i16
        }).collect()
    }

    fn whispered(clip: &[i16]) -> bool {
        name(clip).whispering(false) == Some(true)
    }

    #[test]
    fn whisper_is_told_by_the_missing_tone_not_by_loudness() {
        assert!(whispered(&speech(false, 1200.0, 20.0)));
        assert!(whispered(&speech(false, 300.0, 20.0)));
        assert!(!whispered(&speech(true, 1200.0, 20.0)));
        assert!(!whispered(&speech(true, 150.0, 20.0)), "тихий голос — не шёпот");
    }

    #[test]
    fn a_word_among_rustling_is_still_a_voice() {
        let rustle = [speech(false, 200.0, 5.0), speech(false, 200.0, 5.0)].concat();
        let word: Vec<i16> = speech(true, 500.0, 0.0)[SECOND / 2..SECOND * 9 / 10].to_vec();
        let mut meter = Meter::default();
        meter.feed(&[rustle.clone(), word, rustle].concat());
        assert!(meter.voiced() < Some(WHISPER_SHARE), "{}", meter.describe());
        assert_eq!(meter.whispering(false), Some(false));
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
        let heard: Vec<i16> = question[..SECOND * 11 / 10].iter().enumerate().map(|(i, &v)| {
            let t = i as f32 / SECOND as f32;
            let cue = (t * std::f32::consts::TAU * 220.0).sin() * 6000.0 * (-6.9 * t / 0.35).exp();
            v.saturating_add(cue as i16)
        }).collect();
        let mut meter = Meter::default();
        meter.feed(&heard);
        assert!(meter.voiced() > Some(0.2), "эхо похоже на голос: {}", meter.describe());
        for chunk in [320, 7000] {
            meter.playing();
            heard.chunks(chunk).for_each(|c| meter.feed(c));
            assert!(meter.voiced().is_some_and(|share| share < 0.1), "{}", meter.describe());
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
        let usual = Name::enough(5);
        assert!(!name.heard(t, 0.22, usual), "чужой разговор в комнате");
        assert!(name.heard(t, 0.26, usual));
        assert!(!name.heard(t + ms(50), 0.6, usual), "запись проверяем не на каждом кадре");
        assert!(!Name::default().heard(t, Name::sure(0.1, 0.55, 5), usual), "в усиленном канале порог выше");
        assert!(Name::default().heard(t, Name::sure(0.1, 0.65, 5), usual));
        assert!(name.heard(t + ms(100), 0.6, usual));
    }

    #[test]
    fn lower_sensitivity_raises_the_whispered_name_threshold() {
        // Обычная и повышенная чувствительность порог не трогают: шёпот ловится, как раньше.
        assert_eq!((Name::enough(5), Name::enough(6), Name::enough(10)), (Name::ENOUGH, Name::ENOUGH, Name::ENOUGH));
        // Отчёт с Миди (29.12): чувствительность 2, а колонку будило с 0,26–0,41 на обычную речь в комнате.
        let strict = Name::enough(2);
        assert!((strict - 0.44).abs() < 1e-6, "{strict}");
        let t = Instant::now();
        for prob in [0.26, 0.28, 0.32, 0.35, 0.41] {
            assert!(!Name::default().heard(t, prob, strict), "{prob}");
        }
        assert!(Name::default().heard(t, 0.48, strict));
        assert!(Name::enough(1) > strict && Name::enough(0) == Name::enough(1));
        assert!(Name::enough(4) > Name::ENOUGH && Name::enough(4) < Name::enough(3));
        // Усиленный канал при любой чувствительности остаётся достижимым: реже, но не выключен.
        for sensitivity in 1..=10 {
            let enough = Name::enough(sensitivity);
            assert!(Name::default().heard(t, Name::sure(0.1, 0.95, sensitivity), enough), "{sensitivity}");
            assert!(!Name::default().heard(t, Name::sure(0.1, 0.55, sensitivity), enough), "{sensitivity}");
        }
        assert!(!Name::default().heard(t, Name::sure(0.1, 0.8, 2), strict), "при чувствительности 2 нужно больше 0,82");
    }

    #[test]
    fn whispered_name_is_not_trusted_after_talks_with_no_answer() {
        let (t, min) = (Instant::now(), |m: u64| Duration::from_secs(m * 60));
        let mut trust = Trust::default();
        assert!(trust.listens(t));
        // Один раз позвали и передумали — бывает.
        assert_eq!(trust.ended(t, false), None);
        assert!(trust.listens(t));
        // Второй раз подряд впустую: это комната, а не шёпот.
        assert_eq!(trust.ended(t, false), Some(min(10)));
        assert!(!trust.listens(t + min(9)) && trust.listens(t + min(10)));
        // После паузы снова зря — пауза вдвое дольше, но не больше двух часов.
        assert_eq!(trust.ended(t + min(11), false), Some(min(20)));
        assert!(!trust.listens(t + min(30)) && trust.listens(t + min(31)));
        let mut last = Duration::ZERO;
        for _ in 0..12 {
            last = trust.ended(t + min(12), false).unwrap();
        }
        assert_eq!(last, min(120));
        // Колонка ответила на вопрос шёпотом — доверие возвращается сразу.
        assert_eq!(trust.ended(t, true), None);
        assert!(trust.listens(t));
        assert_eq!(trust.ended(t, false), None);
        // Старые промахи забываются: через полдня одно ложное срабатывание паузу не начинает.
        assert_eq!(trust.ended(t + min(1), false), Some(min(10)));
        assert_eq!(trust.ended(t + min(12 * 60), false), None);
        assert!(trust.listens(t + min(12 * 60)));
        // В журнал о пропуске пишем не чаще раза в пять минут.
        assert!(trust.skipped(t) && !trust.skipped(t + min(4)) && trust.skipped(t + min(5)));
    }

    #[test]
    fn only_a_talk_woken_by_the_whispered_name_counts() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let mut trust = Trust::default();
        // Обычное срабатывание слова: разговор к имени шёпотом отношения не имеет.
        assert!(!trust.began(t));
        trust.woke(t);
        assert!(trust.began(t + s(1)));
        // Основной ассистент не открылся, запасной начинает тот же разговор: второй раз не считаем.
        assert!(!trust.began(t + s(2)));
        // Слово сработало, а до разговора дело не дошло: старая метка к следующему разговору не относится.
        trust.woke(t);
        assert!(!trust.began(t + s(30)));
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
