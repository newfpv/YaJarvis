//! Ответ шёпотом. Живые голосовые модели шептать не умеют, зато умеет синтез речи Gemini:
//! голос модели не играет, а её слова по предложениям шепчет синтез. Не ответил — с этого места
//! играет сам голос модели, только совсем тихо.
use std::{collections::VecDeque, future::Future, pin::Pin, sync::{Arc, mpsc}, time::{Duration, Instant}};
use tokio::sync::mpsc::UnboundedSender;

/// Озвучить текст: звук уходит кусками, пока фраза ещё готовится.
pub type Synth = Arc<dyn Fn(String, UnboundedSender<Vec<i16>>) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

enum Piece {
    Sound(Vec<i16>),
    /// Озвучено столько отданных кусков текста.
    End(usize, Result<(), String>),
}

/// Дольше начала шёпота не ждём: человек решит, что его не услышали.
const FIRST: Duration = Duration::from_secs(7);
/// А если замолчал посреди ответа — и того меньше: договорит сам голос модели.
const NEXT: Duration = Duration::from_secs(6);
/// Столько текст не растёт — эта часть реплики закончена, даже если модель молчит об этом.
const SETTLED: Duration = Duration::from_millis(700);
const SILENT: Duration = Duration::from_millis(2500);
/// Средняя громкость шёпота рядом до усиления плеера: на слух тише обычного ответа примерно на 15 дБ.
const LEVEL: f64 = 280.0;
/// Во столько раз тише играет сам голос модели.
const QUIET: f64 = 0.08;
/// Короче не отдаём отдельно: каждый кусок — запрос с лимитом, а обрывки звучат рублено.
const PHRASE: usize = 24;
/// Но ответ начинаем с первого же предложения: модель отдаёт слова со скоростью речи, и тишина тянется.
const OPENING: usize = 8;
const PIECE: usize = 400;
/// Начало ответа отдаём уже по запятой, если набралось столько: иначе тишина тянется на всё предложение.
const CLAUSE: usize = 36;

/// Сколько байт в начале `text` — законченные предложения, всего не короче `least` букв.
fn sentences(text: &str, least: usize) -> usize {
    let mut end = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let stop = matches!(c, '.' | '!' | '?' | '…' | '\n') && chars.peek().is_none_or(|(_, next)| next.is_whitespace());
        // Точка в самом конце — ещё не точно конец: дальше может прийти «5» из «2.5».
        if stop && chars.peek().is_some() && text[..i].chars().count() >= least {
            end = i + c.len_utf8();
        }
    }
    end
}

/// Сколько байт в начале `text` можно озвучить, не дожидаясь конца предложения.
fn clause(text: &str) -> usize {
    text.char_indices().enumerate()
        .find(|&(n, (i, c))| n >= CLAUSE && matches!(c, ',' | ';' | ':' | '—') && text[i + c.len_utf8()..].starts_with(' '))
        .map_or(0, |(_, (i, c))| i + c.len_utf8())
}

/// Ровная громкость для любого голоса: синтез шепчет то громче, то тише. Звук приходит кусками, поэтому
/// меряем по всему, что уже слышали, а начало чуть придерживаем.
#[derive(Default)]
struct Even {
    held: Vec<i16>,
    frames: Vec<f64>,
    gain: Option<f64>,
    /// Начало ответа уже отдано.
    begun: bool,
}

impl Even {
    /// Тише этого в записи ещё не речь.
    const SILENCE: f64 = 40.0 * 40.0;

    fn target(&self, level: f64) -> Option<f64> {
        let loudest = self.frames.iter().copied().fold(0.0, f64::max);
        let said: Vec<f64> = self.frames.iter().copied().filter(|&p| p > Self::SILENCE && p > loudest * 0.01).collect();
        // Четверть секунды речи: по одному звуку «с» громкость не понять.
        (said.len() >= 12).then(|| level / (said.iter().sum::<f64>() / said.len() as f64).sqrt())
    }

    fn feed(&mut self, pcm: Vec<i16>, level: f64) -> Option<Vec<i16>> {
        self.frames.extend(pcm.chunks(480).map(|f| f.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / f.len() as f64));
        self.held.extend(pcm);
        let target = self.target(level)?;
        let gain = self.gain.map_or(target, |gain| gain + (target - gain) * 0.2);
        self.gain = Some(gain);
        self.flush()
    }

    /// Фраза кончилась: играем и то, что придержали.
    fn flush(&mut self) -> Option<Vec<i16>> {
        let mut pcm = std::mem::take(&mut self.held);
        if !std::mem::replace(&mut self.begun, true) {
            // Синтез начинает запись с тишины, бывает до 0,8 с. Оставляем 40 мс перед речью.
            let speech = pcm.chunks(480).position(|f| f.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / f.len() as f64 > Self::SILENCE);
            pcm.drain(..speech.map_or(0, |n| n.saturating_sub(2) * 480));
        }
        scale(&mut pcm, self.gain.unwrap_or(1.0));
        (!pcm.is_empty()).then_some(pcm)
    }
}

fn scale(pcm: &mut [i16], gain: f64) {
    pcm.iter_mut().for_each(|v| *v = (f64::from(*v) * gain).round().clamp(-32768.0, 32767.0) as i16);
}

pub struct Reply {
    /// Реплика модели и сколько байт её текста уже отдано синтезу.
    turn: i64,
    given: usize,
    texts: tokio::sync::mpsc::UnboundedSender<String>,
    sounds: mpsc::Receiver<Piece>,
    even: Even,
    /// Отдано синтезу и ещё не озвучено, предложений.
    waiting: usize,
    queue: VecDeque<Vec<i16>>,
    /// Голос модели: договорит он, если синтез откажет.
    original: Vec<i16>,
    /// С какого байта текста он начинается, где кончаются отданные куски и докуда их уже озвучили.
    base: usize,
    ends: VecDeque<usize>,
    voiced: usize,
    started: Instant,
    /// Когда синтез последний раз что-то прислал или получил новую работу.
    moved: Instant,
    /// Признак «договорила» остался от прошлой части реплики (до инструмента): верим ему, только
    /// когда текст перестал расти.
    stale: bool,
    seen: usize,
    grown: Instant,
    asked: bool,
    pieces: usize,
    played: bool,
    quiet: bool,
    /// Во сколько раз громче, чем человеку рядом.
    loud: f64,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Reply {
    /// `turn` и `given` — реплика модели и сколько её текста уже прозвучало раньше, `stale` — она уже
    /// отмечена законченной, `loud` — во сколько раз громче отвечать тому, кто далеко.
    pub fn new(rt: &tokio::runtime::Handle, synth: Option<Synth>, turn: i64, given: usize, stale: bool, loud: f64) -> Self {
        let (texts, mut inbox) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (out, sounds) = mpsc::channel();
        let quiet = synth.is_none();
        let task = rt.spawn(async move {
            let Some(synth) = synth else { return };
            while let Some(mut text) = inbox.recv().await {
                let mut count = 1;
                // Пока озвучивался прошлый кусок, набралось ещё: просим одним запросом.
                while text.len() < PIECE && let Ok(more) = inbox.try_recv() {
                    text = text + " " + &more;
                    count += 1;
                }
                let (sound, mut pieces) = tokio::sync::mpsc::unbounded_channel();
                let work = async {
                    let result = synth(text, sound).await;
                    Piece::End(count, result)
                };
                let play = async {
                    while let Some(pcm) = pieces.recv().await {
                        let _ = out.send(Piece::Sound(pcm));
                    }
                };
                let (end, ()) = tokio::join!(work, play);
                if out.send(end).is_err() {
                    return;
                }
            }
        });
        Self {
            turn, given, texts, sounds, even: Even::default(), waiting: 0, queue: VecDeque::new(), original: vec![],
            base: given, ends: VecDeque::new(), voiced: given,
            started: Instant::now(), moved: Instant::now(), stale, seen: given, grown: Instant::now(), asked: false, pieces: 0, played: false, quiet, loud, task,
        }
    }

    pub fn turn(&self) -> i64 {
        self.turn
    }

    /// Весь текст реплики на сейчас; `complete` — модель сообщила, что договорила. Вернёт, ждать ли ещё текста.
    pub fn text(&mut self, all: &str, complete: bool) -> bool {
        if all.len() != self.seen {
            self.seen = all.len();
            self.grown = Instant::now();
        }
        let still = self.grown.elapsed();
        let done = complete && (!self.stale || still >= SETTLED) || still >= SILENT;
        self.give(all, done);
        if done && !self.asked && !self.original.is_empty() {
            log::warn!("шёпот: модель не прислала текст — отвечаю тихим голосом");
            self.fall_back();
        }
        !done
    }

    fn give(&mut self, all: &str, done: bool) {
        let Some(rest) = all.get(self.given..) else { return };
        let end = match sentences(rest, if self.asked { PHRASE } else { OPENING }) {
            _ if done => rest.len(),
            0 if self.pieces < 2 => clause(rest),
            end => end,
        };
        let piece = rest[..end].replace(['<', '>'], " ");
        self.given += end;
        if !self.quiet && piece.chars().any(char::is_alphanumeric) && self.texts.send(piece.trim().to_owned()).is_ok() {
            if !self.asked {
                log::info!("шёпот: первые слова ({}) через {:.2} с", piece.trim().chars().count(), self.started.elapsed().as_secs_f64());
            }
            if self.waiting == 0 {
                self.moved = Instant::now();
            }
            self.waiting += 1;
            self.ends.push_back(self.given);
            self.pieces += 1;
            self.asked = true;
        }
    }

    /// Очередной кусок голоса самой модели.
    pub fn keep(&mut self, mut pcm: Vec<i16>) {
        if self.quiet {
            scale(&mut pcm, QUIET * self.loud);
            self.queue.push_back(pcm);
        } else {
            self.original.extend(pcm);
        }
    }

    /// Что играть сейчас.
    pub fn next(&mut self) -> Option<Vec<i16>> {
        while let Ok(piece) = self.sounds.try_recv() {
            if self.quiet {
                continue;
            }
            self.moved = Instant::now();
            let (sound, end) = match piece {
                Piece::Sound(pcm) => (self.even.feed(pcm, LEVEL * self.loud), None),
                Piece::End(count, result) => (self.even.flush(), Some((count, result))),
            };
            if let Some(pcm) = sound {
                if !self.played {
                    log::info!("шёпот: первый звук через {:.2} с", self.started.elapsed().as_secs_f64());
                }
                self.played = true;
                self.queue.extend(pcm.chunks(960).map(<[i16]>::to_vec));
            }
            if let Some((count, result)) = end {
                self.waiting = self.waiting.saturating_sub(count);
                let end = self.ends.drain(..count.min(self.ends.len())).last();
                match result {
                    Ok(()) => self.voiced = end.unwrap_or(self.voiced),
                    Err(why) => {
                        log::warn!("шёпот: синтез не ответил ({why}) — {} тихим голосом", if self.played { "договариваю" } else { "отвечаю" });
                        self.fall_back();
                    }
                }
            }
        }
        let silent = if self.played { self.moved.elapsed() >= NEXT } else { self.started.elapsed() >= FIRST };
        if self.waiting > 0 && !self.quiet && silent {
            log::warn!("шёпот: синтез молчит — {} тихим голосом", if self.played { "договариваю" } else { "отвечаю" });
            self.fall_back();
        }
        self.queue.pop_front()
    }

    /// Дальше говорит сама модель, с того места, где кончился шёпот.
    fn fall_back(&mut self) {
        if !self.quiet {
            self.quiet = true;
            self.waiting = 0;
            let rest = self.original.split_off(self.unsaid());
            for pcm in rest.chunks(960) {
                self.keep(pcm.to_vec());
            }
        }
    }

    /// С какого отсчёта голоса модели начинается то, чего шёпотом ещё не сказали. Речь ровная, поэтому место
    /// ищем по доле текста, а точнее — по паузе рядом. Лучше повторить слово, чем проглотить.
    fn unsaid(&self) -> usize {
        const STEP: usize = 480;
        if self.voiced <= self.base || self.seen <= self.base {
            return 0;
        }
        let share = (self.voiced - self.base) as f64 / (self.seen - self.base) as f64;
        let near = (self.original.len() as f64 * share.min(1.0)) as usize / STEP;
        let loud: Vec<f64> = self.original.chunks(STEP).map(|f| f.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>()).collect();
        // От секунды до этого места до 0,3 с после; пауза — самые тихие 0,1 с.
        (near.saturating_sub(50)..(near + 15).min(loud.len().saturating_sub(5)))
            .min_by(|&a, &b| loud[a..a + 5].iter().sum::<f64>().total_cmp(&loud[b..b + 5].iter().sum()))
            .map_or(near * STEP, |n| n * STEP).min(self.original.len())
    }

    /// Ещё есть что сказать.
    pub fn busy(&self) -> bool {
        self.waiting > 0 || !self.queue.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn rms(pcm: &[i16]) -> f64 {
        (pcm.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / pcm.len().max(1) as f64).sqrt()
    }

    /// Синтез, который запоминает запросы и отвечает звуком длиной с текст; «сбой» не озвучивает.
    fn synth(asked: &Arc<Mutex<Vec<String>>>) -> Option<Synth> {
        let asked = asked.clone();
        Some(Arc::new(move |text: String, sound: UnboundedSender<Vec<i16>>| {
            asked.lock().unwrap().push(text.clone());
            Box::pin(async move {
                if text.contains("сбой") { return Err("лимит".into()); }
                for pcm in [3000i16, -3000].repeat(text.chars().count() * 200).chunks(1000) {
                    let _ = sound.send(pcm.to_vec());
                }
                Ok(())
            })
        }))
    }

    async fn drain(reply: &mut Reply) -> Vec<i16> {
        let (mut all, t) = (vec![], Instant::now());
        while (reply.busy() || all.is_empty()) && t.elapsed() < Duration::from_secs(3) {
            match reply.next() {
                Some(pcm) => all.extend(pcm),
                None => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
        all
    }

    #[test]
    fn only_finished_sentences_are_spoken() {
        assert_eq!(sentences("Завтра минус пять, к вечеру", PHRASE), 0);
        let text = "Завтра минус пять, к вечеру снег. Одевайся";
        assert_eq!(&text[..sentences(text, PHRASE)], "Завтра минус пять, к вечеру снег.");
        assert_eq!(sentences("Температура на улице сейчас 2.", PHRASE), 0, "может быть «2.5»");
        assert_eq!(sentences("Да. Сейчас", PHRASE), 0, "короткое ждёт продолжения");
    }

    #[tokio::test]
    async fn words_are_whispered_once_and_in_order() {
        let asked = Arc::default();
        let mut reply = Reply::new(&tokio::runtime::Handle::current(), synth(&asked), 7, "Секунду. ".len(), false, 1.0);
        reply.keep(vec![9000; 480]);
        reply.text("Секунду. Завтра минус пять, к вечеру снег. Одев", false);
        let first = drain(&mut reply).await;
        assert!((rms(&first) - LEVEL).abs() < 5.0, "{}", rms(&first));
        reply.keep(vec![9000; 480]);
        reply.text("Секунду. Завтра минус пять, к вечеру снег. Одевайся <тепло>.", true);
        assert!(reply.busy());
        assert!(!drain(&mut reply).await.is_empty());
        reply.text("Секунду. Завтра минус пять, к вечеру снег. Одевайся <тепло>.", true);
        assert!(!reply.busy(), "договорили и больше ничего не ждём");
        assert_eq!(*asked.lock().unwrap(), ["Завтра минус пять, к вечеру снег.", "Одевайся  тепло ."]);
    }

    #[test]
    fn the_first_words_do_not_wait_for_the_whole_sentence() {
        let text = "Завтра в Москве весь день облачно, около минус пяти градусов, к вечеру пойдёт снег";
        assert_eq!(&text[..clause(text)], "Завтра в Москве весь день облачно, около минус пяти градусов,");
        assert_eq!(clause("Да, конечно, сейчас"), 0, "обрывки звучат рублено");
        let text = "Завтра облачно. Около минус";
        assert_eq!(&text[..sentences(text, OPENING)], "Завтра облачно.");
        assert_eq!(sentences("Да. Сейчас", OPENING), 0);
        assert_eq!(clause("Температура воздуха на улице сейчас минус 2,5 градуса"), 0);
    }

    #[tokio::test]
    async fn sound_plays_while_the_phrase_is_still_being_made() {
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let wait = Arc::new(Mutex::new(Some(wait)));
        let synth: Synth = Arc::new(move |_, sound| {
            let wait = wait.lock().unwrap().take().unwrap();
            Box::pin(async move {
                let _ = sound.send([1000i16, -1000].repeat(6000));
                let _ = wait.await;
                let _ = sound.send([1000i16, -1000].repeat(6000));
                Ok(())
            })
        });
        let mut reply = Reply::new(&tokio::runtime::Handle::current(), Some(synth), 1, 0, false, 1.0);
        reply.text("Завтра минус пять.", true);
        let (mut early, t) = (0, Instant::now());
        while early < 12_000 && t.elapsed() < Duration::from_secs(2) {
            match reply.next() { Some(pcm) => early += pcm.len(), None => tokio::time::sleep(Duration::from_millis(5)).await }
        }
        assert_eq!(early, 12_000, "начало слышно до конца синтеза");
        assert!(reply.busy());
        go.send(()).unwrap();
        assert_eq!(drain(&mut reply).await.len(), 12_000);
    }

    #[test]
    fn loudness_is_even_from_the_first_piece() {
        for amp in [300i16, 6000] {
            let mut even = Even::default();
            assert!(even.feed(vec![2; 4800], LEVEL).is_none(), "тишину в начале не играем");
            let mut out = vec![];
            for pcm in [amp, -amp].repeat(12_000).chunks(700) {
                out.extend(even.feed(pcm.to_vec(), LEVEL).unwrap_or_default());
            }
            assert_eq!(out.len(), 960 + 24_000, "от тишины остаётся 40 мс");
            assert!((rms(&out[960..]) - LEVEL).abs() < 8.0, "{}", rms(&out[960..]));
        }
    }

    #[tokio::test]
    async fn silent_synthesis_gives_way_to_a_quiet_voice() {
        let asked = Arc::default();
        for synth in [synth(&asked), None] {
            let mut reply = Reply::new(&tokio::runtime::Handle::current(), synth, 1, 0, false, 1.0);
            reply.keep([10_000i16, -10_000].repeat(240));
            reply.text("Тут будет сбой.", true);
            let sound = drain(&mut reply).await;
            assert_eq!(sound.len(), 480);
            assert!((rms(&sound) - 800.0).abs() < 1.0, "{}", rms(&sound));
            reply.keep([10_000i16, -10_000].repeat(240));
            assert_eq!(drain(&mut reply).await.len(), 480, "остаток ответа звучит так же");
        }
    }

    /// Мини 2, 28.12: первое предложение прошептали, а на втором синтез завис, и ответ оборвался тишиной.
    #[tokio::test]
    async fn stalled_synthesis_is_finished_by_the_model() {
        let synth: Synth = Arc::new(|text, sound| Box::pin(async move {
            if !text.contains("Первое") { std::future::pending::<()>().await; }
            let _ = sound.send([3000i16, -3000].repeat(6000));
            Ok(())
        }));
        let mut reply = Reply::new(&tokio::runtime::Handle::current(), Some(synth), 1, 0, false, 1.0);
        reply.keep([10_000i16, -10_000].repeat(12_000));
        reply.text("Первое предложение. ", false);
        assert!(!drain(&mut reply).await.is_empty());
        reply.text("Первое предложение. Второе предложение, оно подлиннее.", true);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(reply.next().is_none() && reply.busy(), "ждём синтез");
        reply.moved = Instant::now().checked_sub(NEXT).unwrap();
        assert!(reply.next().is_some(), "договаривает сам голос модели");
        while reply.next().is_some() {}
        assert!(!reply.busy());
    }

    #[tokio::test]
    async fn words_after_a_tool_are_not_torn() {
        let asked = Arc::default();
        // Реплика уже отмечена законченной («Секунду.»), а модель продолжает её после инструмента.
        let mut reply = Reply::new(&tokio::runtime::Handle::current(), synth(&asked), 1, 0, true, 1.0);
        assert!(reply.text("Включ", true));
        assert!(reply.text("Включил", true));
        tokio::time::sleep(SETTLED).await;
        assert!(!reply.text("Включил", true));
        assert!(!drain(&mut reply).await.is_empty());
        assert_eq!(*asked.lock().unwrap(), ["Включил"]);
    }

    #[tokio::test]
    async fn answer_without_text_is_still_heard() {
        let asked = Arc::default();
        let mut reply = Reply::new(&tokio::runtime::Handle::current(), synth(&asked), 1, 0, false, 1.0);
        reply.keep([10_000i16, -10_000].repeat(240));
        assert!(!reply.text("", true));
        assert_eq!(drain(&mut reply).await.len(), 480);
    }

    #[tokio::test]
    async fn a_whisper_cut_short_is_finished_in_a_quiet_voice() {
        let asked = Arc::default();
        let mut reply = Reply::new(&tokio::runtime::Handle::current(), synth(&asked), 1, 0, false, 1.0);
        // Модель: предложение, пауза, второе предложение тише.
        reply.keep([[9000i16, -9000].repeat(21_600), vec![0; 7200]].concat());
        reply.text("Первое предложение прозвучало. ", false);
        assert!(!drain(&mut reply).await.is_empty());
        reply.keep([5000i16, -5000].repeat(9600));
        reply.text("Первое предложение прозвучало. А тут сбой.", true);
        let rest = drain(&mut reply).await;
        let said: Vec<i16> = rest.iter().copied().filter(|&v| v != 0).collect();
        assert_eq!(said.len(), 19_200, "второе предложение целиком и ничего из первого");
        assert!((rms(&said) - 400.0).abs() < 1.0, "{}", rms(&said));
        reply.keep([5000i16, -5000].repeat(480));
        assert!((rms(&drain(&mut reply).await) - 400.0).abs() < 1.0, "и дальше тем же голосом");
        assert!(!reply.busy());
    }
}
