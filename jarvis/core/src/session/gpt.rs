//! Граница между полученным звуком и тем, что ещё можно отдать динамику.
//! Один потребитель. Чтение из канала и запись в плеер происходят в разных местах.
use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct GptPlayout {
    epoch: u64,
    sent: u64,
    read: u64,
    last_loud: u64,
    cut: Option<u64>,
    audible: bool,
    in_hand: bool,
    discarding: bool,
    last_voice: Option<Instant>,
    quiet: usize,
    input_seen: bool,
    response: Option<String>,
    cancelled: std::collections::VecDeque<String>,
}

impl GptPlayout {
    pub fn epoch(&self) -> u64 { self.epoch }

    pub fn cut_pending(&self) -> bool { self.cut.is_some() }

    pub fn playback(&mut self, event: &str) {
        match event {
            "active_est" if !self.discarding => {
                self.audible = true;
                self.in_hand = false;
            }
            "drained_est" => {
                self.audible = false;
                self.in_hand = false;
            }
            "cut" => self.audible = false,
            _ => {}
        }
    }

    pub fn interrupt(&mut self) {
        if !self.audible && !self.in_hand && self.last_loud <= self.read { return; }
        self.epoch = self.epoch.wrapping_add(1);
        self.cut = Some(self.sent);
        self.last_loud = self.read;
        self.audible = false;
        self.in_hand = false;
        self.discarding = true;
        if let Some(id) = self.response.take() {
            // Не принимать повторы и после нескольких перебиваний подряд.
            if self.cancelled.len() == 16 { self.cancelled.pop_front(); }
            self.cancelled.push_back(id);
        }
        // Пауза, уже лежавшая в плеере до перебивания, не разделяет ответы.
        self.last_voice = Some(Instant::now());
        self.quiet = 0;
        self.input_seen = false;
    }

    pub fn user_transcript(&mut self) {
        if self.discarding { self.input_seen = true; }
    }

    // Проверка epoch и try_send под одним мьютексом с interrupt. Полный канал
    // может задержать отправку уже декодированного фрагмента до следующего хода.
    pub fn send(
        &mut self, tx: &SyncSender<Vec<i16>>, epoch: u64, pcm: Vec<i16>,
        rate: usize, response: Option<&str>, now: Instant,
    ) -> Result<bool, TrySendError<Vec<i16>>> {
        if epoch != self.epoch || response.is_some_and(|id| self.cancelled.iter().any(|old| old == id)) {
            return Ok(false);
        }
        let onset = pcm.iter().position(|v| v.unsigned_abs() > 100);
        // У GPT-Live нет номера и события конца речевого ответа. Для непрерывного
        // потока ищем паузу в PCM, для редких блоков — паузу в их поступлении.
        // response.done делегированной задачи не является границей речи.
        if self.discarding && response.is_none() {
            // Без признака новой реплики не принимаем короткое затишье
            // внутри старой фразы за ответ. Расшифровка может не прийти вовсе.
            let pause_ms = if self.input_seen { 120 } else { 600 };
            let gap = self.last_voice.is_some_and(|at| {
                now.saturating_duration_since(at) >= Duration::from_millis(pause_ms.max(200))
            });
            let Some(start) = onset else {
                self.quiet = self.quiet.saturating_add(pcm.len());
                return Ok(false);
            };
            if !gap && self.quiet.saturating_add(start) < rate * pause_ms as usize / 1000 {
                self.last_voice = Some(now);
                self.quiet = 0;
                return Ok(false);
            }
        }
        let loud = crate::engine::loud(&pcm);
        tx.try_send(pcm)?;
        self.sent += 1;
        if loud { self.last_loud = self.sent; }
        if onset.is_some() {
            self.discarding = false;
            self.last_voice = Some(now);
            self.quiet = 0;
            if response != self.response.as_deref() {
                self.response = response.map(str::to_owned);
            }
        }
        Ok(true)
    }

    // Включаем уже вынутый из канала кадр в отменённый префикс. Всё, что
    // успело прийти от следующего ответа, остаётся в очереди.
    pub fn consume(
        &mut self, out: &Receiver<Vec<i16>>, frame: &mut Result<Vec<i16>, RecvTimeoutError>,
    ) -> bool {
        // До active_est этот кадр ещё может ожидать открытия плеера. Если
        // запись не состоялась, следующий приём снимает признак.
        self.in_hand = frame.as_ref().is_ok_and(|pcm| crate::engine::loud(pcm));
        if frame.is_ok() { self.read += 1; }
        let Some(through) = self.cut.take() else { return false };
        if frame.is_ok() && self.read <= through {
            self.in_hand = false;
            *frame = Err(RecvTimeoutError::Timeout);
        }
        while self.read < through && out.try_recv().is_ok() {
            self.read += 1;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn cut_discards_in_hand_and_queued_frames_but_not_the_next_answer() {
        let (tx, rx) = sync_channel(2);
        let mut g = GptPlayout::default();
        let now = Instant::now();
        for _ in 0..2 { assert!(g.send(&tx, 0, vec![800], 16000, Some("old"), now).unwrap()); }
        let old = g.send(&tx, 0, vec![900], 16000, Some("old"), now).unwrap_err();
        let mut frame = Ok(rx.try_recv().unwrap());
        g.interrupt();
        g.interrupt();
        let TrySendError::Full(retry) = old else { panic!() };
        assert!(!g.send(&tx, 0, retry, 16000, None, now).unwrap());
        assert!(g.send(&tx, 1, vec![1000], 16000, Some("new"), now).unwrap());
        assert!(g.consume(&rx, &mut frame));
        assert_eq!(frame, Err(RecvTimeoutError::Timeout));
        assert!(!g.send(&tx, 1, vec![800], 16000, Some("old"), now).unwrap());
        frame = Ok(rx.try_recv().unwrap());
        assert!(!g.consume(&rx, &mut frame));
        assert_eq!(frame, Ok(vec![1000]));
        g.playback("active_est");
        g.interrupt();
        assert!(g.cut_pending());
        assert!(!g.send(&tx, 2, vec![800], 16000, Some("old"), now).unwrap());
        assert!(!g.send(&tx, 2, vec![1000], 16000, Some("new"), now).unwrap());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn first_frame_can_be_cancelled_while_the_audio_device_opens() {
        let (tx, rx) = sync_channel(1);
        let mut g = GptPlayout::default();
        g.send(&tx, 0, vec![800], 16000, None, Instant::now()).unwrap();
        let mut frame = Ok(rx.try_recv().unwrap());
        assert!(!g.consume(&rx, &mut frame));
        g.interrupt();
        assert!(g.cut_pending());
        assert!(g.consume(&rx, &mut Err(RecvTimeoutError::Timeout)));
        assert!(!g.cut_pending());
    }

    #[test]
    fn no_cut_before_playback_or_after_drain_and_no_pre_cut_silence_credit() {
        let (tx, rx) = sync_channel(3);
        let mut g = GptPlayout::default();
        let now = Instant::now();
        for level in [0, 210, 950] {
            g.send(&tx, 0, vec![level], 16000, None, now).unwrap();
            g.consume(&rx, &mut Ok(rx.try_recv().unwrap()));
            if level == 950 {
                g.playback("active_est");
                g.playback("drained_est");
            }
            g.interrupt();
            assert_eq!(g.epoch(), 0);
        }
        g.send(&tx, 0, vec![950], 16000, None, now).unwrap();
        g.send(&tx, 0, vec![0; 16000], 16000, None, now).unwrap();
        g.interrupt();
        assert!(!g.send(&tx, 1, vec![999], 16000, None, now).unwrap());
        // Расшифровки нет: короткая пауза не возвращает старый голос.
        assert!(!g.send(&tx, 1, vec![0; 3200], 16000, None, now).unwrap());
        assert!(!g.send(&tx, 1, vec![999], 16000, None, now).unwrap());
        assert!(!g.send(&tx, 1, vec![0; 9600], 16000, None, now).unwrap());
        assert!(g.send(&tx, 1, vec![1200], 16000, None, now).unwrap());
        let mut frame = Err(RecvTimeoutError::Timeout);
        assert!(g.consume(&rx, &mut frame));
        assert_eq!(rx.try_recv().unwrap(), [1200]);
    }

    #[test]
    fn late_live_pcm_extends_the_tail_until_an_actual_gap() {
        let (tx, rx) = sync_channel(3);
        let mut g = GptPlayout::default();
        let now = Instant::now();
        assert!(g.send(&tx, 0, vec![1000], 24000, None, now).unwrap());
        let mut frame = Ok(rx.try_recv().unwrap());
        assert!(!g.consume(&rx, &mut frame));
        g.playback("active_est");
        g.interrupt();
        for ms in [20, 120, 240, 470] {
            assert!(!g.send(&tx, 1, vec![800], 24000, None, now + Duration::from_millis(ms)).unwrap());
        }
        g.user_transcript();
        assert!(g.send(&tx, 1, vec![900], 24000, None, now + Duration::from_millis(700)).unwrap());
        frame = Ok(rx.try_recv().unwrap());
        assert!(g.consume(&rx, &mut frame));
        assert_eq!(frame, Ok(vec![900]));
        assert_eq!(g.read, g.sent);
    }
}
