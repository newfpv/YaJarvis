//! Запас звука GPT-Live перед воспроизведением. Пакеты по Wi-Fi приходят неровно: пока опоздавший
//! в пути, играет запас. Мал запас — речь заикается, велик — ответ начинается позже.
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

pub const MIN: Duration = Duration::from_millis(60);
pub const MAX: Duration = Duration::from_millis(180);
const STEP: Duration = Duration::from_millis(30);
const DECAY: Duration = Duration::from_millis(20);
/// Пакетов по 20 мс без опозданий, после которых запас немного уменьшаем: 10 секунд.
const CLEAN: u32 = 500;
/// А ниже уровня, на котором звук уже кончался, — только после минуты без опозданий.
const CALM: u32 = 3000;
/// Меньшее опоздание запас и так покрывает.
const LATE: Duration = Duration::from_millis(20);

/// Запас, до которого дошёл прошлый разговор: следующий начинает с него, а не заикается заново.
static LEARNED: AtomicU64 = AtomicU64::new(0);

pub struct Playout {
    target: Duration,
    floor: Duration,
    start: Duration,
    clean: u32,
    calm: u32,
    /// Метка времени и приход последнего пакета.
    last: Option<(u32, Instant)>,
    /// Запас кончился, следующий пакет скажет почему.
    dry: bool,
    pub underruns: u32,
    pub pauses: u32,
}

impl Playout {
    pub fn learned() -> Self {
        Self::from(Duration::from_millis(LEARNED.load(Ordering::Relaxed)))
    }

    /// Начать с уровня `level`. Уменьшиться на шаг можно сразу: короткие разговоры иначе держали бы его вечно.
    fn from(level: Duration) -> Self {
        let level = level.clamp(MIN, MAX);
        Self { target: level, floor: level.saturating_sub(DECAY).max(MIN), start: level, clean: 0, calm: 0, last: None, dry: false, underruns: 0, pauses: 0 }
    }

    pub fn remember(&self) {
        LEARNED.store(self.lesson().as_millis() as u64, Ordering::Relaxed);
    }

    /// Уровень для следующего разговора: без опозданий — чуть ниже, чтобы запас возвращался к обычному.
    fn lesson(&self) -> Duration {
        if self.underruns > 0 { self.target } else { self.target.min(self.start.saturating_sub(DECAY / 2)).max(MIN) }
    }

    pub fn target(&self) -> Duration {
        self.target
    }

    pub fn start(&self) -> Duration {
        self.start
    }

    pub fn frames(&self) -> usize {
        ((self.target.as_millis() as usize) / 20).max(2)
    }

    /// Играть больше нечего.
    pub fn ran_dry(&mut self) {
        self.dry = true;
        self.clean = 0;
    }

    /// Поток начался заново: сравнивать со старыми пакетами нечего.
    pub fn reset(&mut self) {
        self.last = None;
        self.dry = false;
    }

    /// Пришёл пакет. Если до него запас кончился, решаем почему: пакет опоздал — запас растим,
    /// а сама модель сделала паузу (метка времени ушла вперёд вместе с часами) — оставляем.
    pub fn arrived(&mut self, timestamp: u32, now: Instant) {
        let late = self.last.map(|(was, at)| {
            // Метка Opus идёт с частотой 48 кГц. Пакет не по порядку даёт «назад»: паузы в нём нет.
            let step = timestamp.wrapping_sub(was);
            let media = if step < 1 << 31 { Duration::from_micros(u64::from(step) * 1000 / 48) } else { Duration::ZERO };
            now.saturating_duration_since(at).saturating_sub(media)
        });
        if self.last.is_none_or(|(was, _)| timestamp.wrapping_sub(was) < 1 << 31) {
            self.last = Some((timestamp, now));
        }
        if !std::mem::take(&mut self.dry) {
            return;
        }
        match late {
            Some(late) if late >= LATE => {
                self.underruns += 1;
                self.calm = 0;
                self.target = (self.target + STEP).max(late + DECAY).min(MAX);
                self.floor = self.target;
            }
            _ => self.pauses += 1,
        }
    }

    /// Пакет сыгран вовремя.
    pub fn played(&mut self) {
        self.clean += 1;
        self.calm += 1;
        if self.calm >= CALM {
            self.calm = 0;
            self.floor = self.floor.saturating_sub(DECAY).max(MIN);
        }
        if self.clean >= CLEAN {
            self.clean = 0;
            self.target = self.target.saturating_sub(DECAY).max(self.floor);
        }
    }

    /// Пакет потерян.
    pub fn lost(&mut self) {
        self.clean = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Проиграть `packets` пакетов подряд; каждый `every`-й опаздывает так, что запас успевает кончиться.
    fn talk(p: &mut Playout, packets: u32, every: u32, late: Duration) -> u32 {
        let (before, base) = (p.underruns, Instant::now());
        for i in 0..packets {
            let delay = if i > 0 && i % every == 0 { late } else { ms(0) };
            if delay > p.target() {
                p.ran_dry();
            }
            p.arrived(i * 960, base + ms(20) * i + delay);
            p.played();
        }
        p.underruns - before
    }

    #[test]
    fn late_packets_do_not_stutter_again_and_again() {
        // Мини 1 из #620: пакеты опаздывают до 100 мс, за разговор звук кончался пять раз.
        let mut p = Playout::from(ms(0));
        assert_eq!(p.target(), MIN);
        assert_eq!(talk(&mut p, 3000, 400, ms(100)), 1, "после первого опоздания запаса хватает");
        assert!(p.target() >= ms(120), "{:?}", p.target());
        // Следующий разговор начинает с выученного запаса.
        let mut next = Playout::from(p.target());
        assert_eq!(talk(&mut next, 3000, 400, ms(100)), 0);
    }

    #[test]
    fn pauses_of_the_model_do_not_delay_answers() {
        let mut p = Playout::from(ms(0));
        let (mut at, mut stamp) = (Instant::now(), 0u32);
        for _ in 0..20 {
            p.arrived(stamp, at);
            p.played();
            // Модель молчала 300 мс: и часы, и метка ушли вперёд одинаково.
            p.ran_dry();
            at += ms(320);
            stamp += 320 * 48;
        }
        p.arrived(stamp, at);
        assert_eq!((p.underruns, p.pauses, p.target()), (0, 20, MIN));
    }

    #[test]
    fn quiet_network_brings_the_reserve_back() {
        let mut p = Playout::from(MAX);
        talk(&mut p, 30_000, 30_001, ms(0));
        assert_eq!(p.target(), MIN, "десять минут без опозданий");
        assert!((MIN..=MAX).contains(&Playout::from(ms(900)).target()));
    }

    #[test]
    fn short_talks_bring_the_reserve_back_too() {
        let (mut level, mut talks) = (MAX, 0);
        while level > MIN {
            let mut p = Playout::from(level);
            talk(&mut p, 250, 251, ms(0));
            (level, talks) = (p.lesson(), talks + 1);
        }
        assert!((6..=12).contains(&talks), "ответов по пять секунд: {talks}");
    }

    #[test]
    fn timestamp_may_wrap_and_packets_may_swap() {
        let (mut p, at) = (Playout::from(ms(0)), Instant::now());
        p.arrived(u32::MAX - 479, at);
        p.ran_dry();
        p.arrived(480, at + ms(20));
        assert_eq!((p.underruns, p.pauses), (0, 1));
        // Пакет из прошлого не сбивает отсчёт.
        p.arrived(u32::MAX - 100, at + ms(25));
        p.ran_dry();
        p.arrived(1440, at + ms(140));
        assert_eq!(p.underruns, 1);
        p.reset();
        p.ran_dry();
        p.arrived(5, at + ms(9000));
        assert_eq!(p.underruns, 1, "после перерыва сравнивать не с чем");
    }
}
