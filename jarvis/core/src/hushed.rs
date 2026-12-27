//! Ответ шёпотом. Живые голосовые модели шептать не умеют, зато умеет синтез речи Gemini:
//! голос модели не играет, а её слова по предложениям шепчет синтез. Не ответил — играет сам
//! голос модели, только совсем тихо.
use std::{collections::VecDeque, future::Future, pin::Pin, sync::{Arc, mpsc}, time::{Duration, Instant}};

pub type Synth = Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<i16>, String>> + Send>> + Send + Sync>;

/// Дольше начала шёпота не ждём: человек решит, что его не услышали.
const FIRST: Duration = Duration::from_secs(7);
/// Столько текст не растёт — эта часть реплики закончена, даже если модель молчит об этом.
const SETTLED: Duration = Duration::from_millis(700);
const SILENT: Duration = Duration::from_millis(2500);
/// Средняя громкость шёпота рядом до усиления плеера: на слух тише обычного ответа примерно на 15 дБ.
const LEVEL: f64 = 280.0;
/// Во столько раз тише играет сам голос модели.
const QUIET: f64 = 0.08;
/// Короче не отдаём отдельно: каждый кусок — запрос с лимитом, а обрывки звучат рублено.
const PHRASE: usize = 24;
const PIECE: usize = 400;

/// Сколько байт в начале `text` — законченные предложения.
fn sentences(text: &str) -> usize {
    let mut end = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let stop = matches!(c, '.' | '!' | '?' | '…' | '\n') && chars.peek().is_none_or(|(_, next)| next.is_whitespace());
        // Точка в самом конце — ещё не точно конец: дальше может прийти «5» из «2.5».
        if stop && chars.peek().is_some() && text[..i].chars().count() >= PHRASE {
            end = i + c.len_utf8();
        }
    }
    end
}

/// Ровная громкость для любого голоса: синтез шепчет то громче, то тише.
fn even(pcm: &mut [i16], level: f64) {
    let frames: Vec<f64> = pcm.chunks(480).map(|f| f.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / f.len() as f64).collect();
    let loudest = frames.iter().copied().fold(0.0, f64::max);
    let said: Vec<f64> = frames.into_iter().filter(|&p| p > loudest * 0.01).collect();
    if loudest > 0.0 {
        scale(pcm, level / (said.iter().sum::<f64>() / said.len() as f64).sqrt());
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
    sounds: mpsc::Receiver<(usize, Result<Vec<i16>, String>)>,
    /// Отдано синтезу и ещё не озвучено, предложений.
    waiting: usize,
    queue: VecDeque<Vec<i16>>,
    /// Голос модели, пока шёпота ещё нет.
    original: Vec<Vec<i16>>,
    started: Instant,
    /// Признак «договорила» остался от прошлой части реплики (до инструмента): верим ему, только
    /// когда текст перестал расти.
    stale: bool,
    seen: usize,
    grown: Instant,
    asked: bool,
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
                if out.send((count, synth(text).await)).is_err() {
                    return;
                }
            }
        });
        Self {
            turn, given, texts, sounds, waiting: 0, queue: VecDeque::new(), original: vec![],
            started: Instant::now(), stale, seen: given, grown: Instant::now(), asked: false, played: false, quiet, loud, task,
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
        let end = if done { rest.len() } else { sentences(rest) };
        let piece = rest[..end].replace(['<', '>'], " ");
        self.given += end;
        if !self.quiet && piece.chars().any(char::is_alphanumeric) && self.texts.send(piece.trim().to_owned()).is_ok() {
            self.waiting += 1;
            self.asked = true;
        }
    }

    /// Очередной кусок голоса самой модели.
    pub fn keep(&mut self, mut pcm: Vec<i16>) {
        if self.quiet {
            scale(&mut pcm, QUIET * self.loud);
            self.queue.push_back(pcm);
        } else if !self.played {
            self.original.push(pcm);
        }
    }

    /// Что играть сейчас.
    pub fn next(&mut self) -> Option<Vec<i16>> {
        while let Ok((count, sound)) = self.sounds.try_recv() {
            self.waiting = self.waiting.saturating_sub(count);
            match sound {
                Ok(mut pcm) if !self.quiet => {
                    if !self.played {
                        log::info!("шёпот: первый звук синтеза через {:.2} с", self.started.elapsed().as_secs_f64());
                    }
                    self.played = true;
                    self.original = vec![];
                    even(&mut pcm, LEVEL * self.loud);
                    self.queue.extend(pcm.chunks(960).map(<[i16]>::to_vec));
                }
                Ok(_) => {}
                Err(why) => {
                    log::warn!("шёпот: синтез не ответил ({why}){}", if self.played { "" } else { " — отвечаю тихим голосом" });
                    self.fall_back();
                }
            }
        }
        if self.waiting > 0 && !self.played && !self.quiet && self.started.elapsed() >= FIRST {
            log::warn!("шёпот: синтез молчит дольше {} с — отвечаю тихим голосом", FIRST.as_secs());
            self.fall_back();
        }
        self.queue.pop_front()
    }

    /// Шёпот уже звучал — голосом его не продолжаем: где он остановился, по голосу модели не найти.
    fn fall_back(&mut self) {
        if !self.played && !self.quiet {
            self.quiet = true;
            self.waiting = 0;
            for pcm in std::mem::take(&mut self.original) {
                self.keep(pcm);
            }
        }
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
        Some(Arc::new(move |text: String| {
            asked.lock().unwrap().push(text.clone());
            Box::pin(async move {
                if text.contains("сбой") { Err("лимит".into()) } else { Ok([3000i16, -3000].repeat(text.chars().count() * 50)) }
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
        assert_eq!(sentences("Завтра минус пять, к вечеру"), 0);
        let text = "Завтра минус пять, к вечеру снег. Одевайся";
        assert_eq!(&text[..sentences(text)], "Завтра минус пять, к вечеру снег.");
        assert_eq!(sentences("Температура на улице сейчас 2."), 0, "может быть «2.5»");
        assert_eq!(sentences("Да. Сейчас"), 0, "короткое ждёт продолжения");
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
    async fn failure_in_the_middle_does_not_start_the_answer_again() {
        let asked = Arc::default();
        let mut reply = Reply::new(&tokio::runtime::Handle::current(), synth(&asked), 1, 0, false, 1.0);
        reply.keep(vec![9000; 480]);
        reply.text("Первое предложение прозвучало. ", false);
        assert!(!drain(&mut reply).await.is_empty());
        reply.text("Первое предложение прозвучало. А тут сбой.", true);
        let t = Instant::now();
        while reply.busy() && t.elapsed() < Duration::from_secs(2) {
            assert_eq!(reply.next(), None);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!reply.busy());
    }
}
