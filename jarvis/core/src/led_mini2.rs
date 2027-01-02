//! Мини 2 показывает то же, что и у Алисы. Её анимации часов и кольца лежат на самой колонке,
//! читаем их оттуда, в репозитории их нет.
use crate::{led::Mode, led_midi::{DIGIT_SHAPES, Frame, SEGMENTS}, led_pattern::{LedPattern, OVERRIDE_PATTERNS_DIR, VENDOR_PATTERNS_DIR}, led_scene::ClockAnim};
use std::{collections::BTreeMap, path::Path, sync::{Arc, Mutex}, time::{Duration, Instant}};

/// Зацикленную анимацию кольца показываем столько.
const LONGEST: Duration = Duration::from_secs(4);
const TEMPERATURE: Duration = Duration::from_secs(6);

/// Анимация часов из прошивки. Файлы не меняются: читаем один раз, помним и то, что файла нет.
pub fn clock(name: &'static str) -> Option<Arc<ClockAnim>> {
    static SEEN: Mutex<BTreeMap<&'static str, Option<Arc<ClockAnim>>>> = Mutex::new(BTreeMap::new());
    SEEN.lock().unwrap().entry(name).or_insert_with(|| {
        let packed = [OVERRIDE_PATTERNS_DIR, VENDOR_PATTERNS_DIR].iter()
            .find_map(|dir| std::fs::read(Path::new(dir).join(format!("clock/{name}.binscled.zst"))).ok())?;
        let anim = ClockAnim::mini2(&packed);
        if anim.is_none() {
            log::info!("часы: не разобрал анимацию «{name}» из прошивки");
        }
        anim.map(Arc::new)
    }).clone()
}

/// Что Алиса показывает на часах в этом состоянии.
pub fn mode_clock(mode: Mode) -> Option<Arc<ClockAnim>> {
    clock(match mode {
        Mode::Listening => "alice_listening",
        Mode::Thinking => "alice_thinking",
        Mode::Speaking => "alice_speaking",
        Mode::Alarm => "ringing",
        Mode::Off | Mode::Error | Mode::Bluetooth => return None,
    })
}

#[derive(Clone)]
pub enum Picture {
    Anim(Arc<ClockAnim>),
    Still(Frame),
    /// Лицо Джарвиса: кадры рисует `led_face::Face`, ему нужно своё состояние (моргание, взгляд).
    Face(crate::led_face::Expression),
    /// Короткий показ текста: до 4 знаков стоит, длиннее бежит строкой.
    Text(crate::led_midi::TrackTitle),
}

/// Разовый показ поверх часов и кольца.
#[derive(Clone)]
pub struct Show {
    pub clock: Option<Picture>,
    pub ring: Option<Arc<LedPattern>>,
    /// Когда показ начался, время вела Алиса: яркость берём у её цифр, а сами цифры потом возвращаем.
    pub over_alice: bool,
    start: Instant,
    lasts: Duration,
}

impl Show {
    pub fn new(clock: Option<Arc<ClockAnim>>, ring: Option<Arc<LedPattern>>) -> Option<Self> {
        let lasts = clock.as_ref().map(|c| c.lasts()).max(ring.as_ref().map(|r| Duration::from_millis(r.total_ms)))?;
        Some(Self { clock: clock.map(Picture::Anim), ring, over_alice: false, start: Instant::now(), lasts: lasts.min(LONGEST) })
    }

    /// Событие с таким же именем, как у анимации Алисы.
    pub fn event(name: &'static str) -> Option<Self> {
        Self::new(clock(name), crate::led_scene::system_pattern(&format!("oknix/{name}.led")))
    }

    /// Глазки Джарвиса на часах: настроение или проверка из панели.
    pub fn face(expression: crate::led_face::Expression, lasts: Duration) -> Self {
        Self { clock: Some(Picture::Face(expression)), ring: None, over_alice: false, start: Instant::now(), lasts }
    }

    /// Лицо, если показ — глазки.
    pub fn expression(&self) -> Option<crate::led_face::Expression> {
        match self.clock {
            Some(Picture::Face(expression)) => Some(expression),
            _ => None,
        }
    }

    pub fn started(&self) -> Instant {
        self.start
    }

    /// Короткий показ текста на часах (плагин, погода). Строка бежит с начала показа.
    pub fn text(mut text: crate::led_midi::TrackTitle, lasts: Duration) -> Self {
        let start = Instant::now();
        text.restart(start);
        Self { clock: Some(Picture::Text(text)), ring: None, over_alice: false, start, lasts }
    }

    /// Показ текста: он уступает часы таймеру, разговору и выключенному микрофону.
    pub fn note(&self) -> bool {
        matches!(self.clock, Some(Picture::Text(_)))
    }

    pub fn temperature(t: i32) -> Self {
        Self { clock: Some(Picture::Still(temperature_frame(t))), ring: None, over_alice: false, start: Instant::now(), lasts: TEMPERATURE }
    }

    /// Сколько уже идёт; `None` — закончился.
    pub fn elapsed(&self, now: Instant) -> Option<Duration> {
        Some(now.saturating_duration_since(self.start)).filter(|t| *t < self.lasts)
    }

    pub fn frame(&self, at: Duration) -> Option<Frame> {
        Some(match self.clock.as_ref()? {
            Picture::Anim(anim) => anim.frame_at(at.as_secs_f64()),
            Picture::Still(frame) => *frame,
            Picture::Text(text) => text.frame(self.start + at, 100),
            // кадр лица рисует подсветка сама
            Picture::Face(_) => return None,
        })
    }
}

/// Температура, как у Алисы: знак посередине, число справа и градус. «+» — это двоеточие с чертой.
fn temperature_frame(t: i32) -> Frame {
    const SIGN: usize = 28;
    let mut frame = [0u8; SEGMENTS.len()];
    let mut digit = |place: usize, value: usize| {
        for (n, l) in "abcdefg".chars().enumerate() {
            if DIGIT_SHAPES[value].contains(l) {
                frame[place * 7 + n] = 100;
            }
        }
    };
    let value = t.unsigned_abs().min(99) as usize;
    if value >= 10 {
        digit(2, value / 10);
    }
    digit(3, value % 10);
    frame[44] = 100;
    if t != 0 {
        frame[SIGN] = 100;
    }
    if t > 0 {
        frame[36] = 100;
        frame[41] = 100;
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temperature_looks_like_alices() {
        let lit = |t| SEGMENTS.iter().zip(temperature_frame(t)).filter(|(_, v)| *v > 0).map(|(s, _)| *s).collect::<Vec<_>>().join(" ");
        assert_eq!(lit(-1), "b4 c4 h1 deg");
        assert_eq!(lit(11), "b3 c3 b4 c4 h1 p3 q3 deg");
        assert_eq!(lit(0), "a4 b4 c4 d4 e4 f4 deg");
    }
}
