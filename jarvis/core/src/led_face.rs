//! Лицо Джарвиса на Миди: глазки на дисплее, живые состояния на кольце и кнопке Алисы и настроения,
//! которые Джарвис может показать посреди разговора (злой, добрый, похуист…).
//!
//! Всё рисуется процедурно, кадр за кадром: глаза моргают в случайные моменты, взгляд перескакивает,
//! пока Джарвис думает — смотрит вверх и водит глазами, пока говорит — «рот» в середине дисплея
//! открывается в такт голосу. На кольце между огоньками всегда есть честная темнота.

use crate::led::Mode;
use crate::led_midi::{Frame, LOGO, RING, Rgb, SEGMENTS, ring_gap};
use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Angry,
    Kind,
    Meh,
    Happy,
    Sad,
    Surprised,
    Love,
    Laugh,
    Sleepy,
}

impl Mood {
    pub const ALL: [Mood; 9] = [
        Mood::Angry, Mood::Kind, Mood::Meh, Mood::Happy, Mood::Sad,
        Mood::Surprised, Mood::Love, Mood::Laugh, Mood::Sleepy,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Mood::Angry => "angry",
            Mood::Kind => "kind",
            Mood::Meh => "meh",
            Mood::Happy => "happy",
            Mood::Sad => "sad",
            Mood::Surprised => "surprised",
            Mood::Love => "love",
            Mood::Laugh => "laugh",
            Mood::Sleepy => "sleepy",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Mood::Angry => "Злой",
            Mood::Kind => "Добрый",
            Mood::Meh => "Похуист",
            Mood::Happy => "Радость",
            Mood::Sad => "Грусть",
            Mood::Surprised => "Удивление",
            Mood::Love => "Любовь",
            Mood::Laugh => "Смех",
            Mood::Sleepy => "Сонный",
        }
    }

    /// Настроение по id или по-русски («злой», «пофиг», «влюблён»…).
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().to_lowercase();
        if let Some(mood) = Self::ALL.into_iter().find(|m| m.id() == raw) {
            return Some(mood);
        }
        const WORDS: &[(&str, Mood)] = &[
            ("зл", Mood::Angry), ("бес", Mood::Angry), ("ярост", Mood::Angry), ("сердит", Mood::Angry),
            ("добр", Mood::Kind), ("ласк", Mood::Kind), ("мил", Mood::Kind),
            ("похуи", Mood::Meh), ("пофиг", Mood::Meh), ("безразл", Mood::Meh), ("равнодуш", Mood::Meh), ("скуч", Mood::Meh),
            ("рад", Mood::Happy), ("весел", Mood::Happy), ("счаст", Mood::Happy),
            ("груст", Mood::Sad), ("печал", Mood::Sad), ("тоск", Mood::Sad),
            ("удив", Mood::Surprised), ("шок", Mood::Surprised),
            ("влюб", Mood::Love), ("любо", Mood::Love), ("люб", Mood::Love),
            ("смех", Mood::Laugh), ("смеш", Mood::Laugh), ("ржу", Mood::Laugh), ("хаха", Mood::Laugh),
            ("сон", Mood::Sleepy), ("спат", Mood::Sleepy), ("устал", Mood::Sleepy),
        ];
        WORDS.iter().find(|(stem, _)| raw.starts_with(stem)).map(|&(_, mood)| mood)
    }

    /// Основной оттенок настроения, градусы.
    pub fn hue(self) -> f64 {
        match self {
            Mood::Angry => 0.0,
            Mood::Kind => 32.0,
            Mood::Meh => 195.0,
            Mood::Happy => 70.0,
            Mood::Sad => 228.0,
            Mood::Surprised => 180.0,
            Mood::Love => 330.0,
            Mood::Laugh => 50.0,
            Mood::Sleepy => 265.0,
        }
    }
}

/// Что сейчас выражает лицо.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Expression {
    Mode(Mode),
    Mood(Mood),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Look {
    Open,
    Wide,
    Half,
    Closed,
    Smile,
    Angry,
    Sad,
}

const LETTERS: &str = "abcdefg";
const DEGREE: usize = 44;
/// Черта посередине (на Мини 2 — между точками двоеточия).
const DASH: usize = 28;

/// Есть ли сегмент на часах Мини 2: 28 сегментов цифр, черта, две точки двоеточия и градус.
pub fn mini2_has(i: usize) -> bool {
    i < 28 || matches!(i, DASH | 36 | 41 | DEGREE)
}

fn seg(digit: usize, letter: char) -> usize {
    digit * 7 + LETTERS.find(letter).unwrap_or(0)
}

fn smooth(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Глаз — одна крайняя цифра (левый глаз — первая, правый — четвёртая), как в редакторе:
/// открыт — «0», моргает «0» → верхний квадрат → «—» и обратно, улыбка — «∩».
/// `inner` — сторона цифры, обращённая к середине лица (для бровей злости и грусти).
fn eye(out: &mut [f64; SEGMENTS.len()], digit: usize, dot: usize, inner: char, look: Look, gaze: (f64, f64), open: f64) {
    let open = open.clamp(0.0, 1.0);
    let outer = if inner == 'b' { 'f' } else { 'b' };
    let mut set = |l: char, v: f64| {
        let i = seg(digit, l);
        out[i] = out[i].max(v.clamp(0.0, 1.0));
    };
    match look {
        Look::Open => {
            if open > 0.66 {
                // взгляд: стенка в сторону взгляда ярче, противоположная чуть тусклее
                let right = (0.82 + (gaze.0 - 0.5) * 0.5).clamp(0.55, 1.0);
                let left = (0.82 - (gaze.0 - 0.5) * 0.5).clamp(0.55, 1.0);
                let up = (0.85 + 0.15 * gaze.1).clamp(0.6, 1.0);
                let down = (0.85 - 0.15 * gaze.1).clamp(0.6, 1.0);
                set('a', up);
                set('b', right);
                set('c', right);
                set('d', down);
                set('e', left);
                set('f', left);
            } else if open > 0.33 {
                for l in ['a', 'b', 'f', 'g'] {
                    set(l, 0.9);
                }
            } else {
                set('g', 0.9);
            }
        }
        Look::Wide => {
            for l in ['a', 'b', 'c', 'd', 'e', 'f'] {
                set(l, open.max(0.5));
            }
            out[dot] = out[dot].max(0.8 * open);
        }
        Look::Half => {
            if open > 0.5 {
                set('g', 0.8);
            }
            set('d', 0.8);
        }
        Look::Closed => set('d', 0.6),
        Look::Smile => {
            for l in ['a', 'b', 'f'] {
                set(l, open.max(0.4));
            }
        }
        Look::Angry => {
            // яркий прищур, брови подняты к вискам (бывший «грустный» рисунок — так читается злее)
            for l in ['g', 'c', 'd', 'e'] {
                set(l, open.max(0.5));
            }
            set(outer, 1.0);
        }
        Look::Sad => {
            // тусклый опущенный взгляд, брови сведены к переносице (бывший «злой» рисунок)
            for l in ['g', 'c', 'd', 'e'] {
                set(l, 0.6 * open.max(0.4));
            }
            set(inner, 0.45);
        }
    }
}

/// Глазки на дисплее: моргают, переводят взгляд, говорят «ртом» в середине.
pub struct Face {
    shown: [f64; SEGMENTS.len()],
    gaze: (f64, f64),
    target: (f64, f64),
    glance_at: f64,
    blink_at: f64,
    blink: Option<f64>,
    clock: f64,
    seed: u32,
    /// Маленький человечек: глазки в средних цифрах, ручки в крайних.
    pub small: bool,
    /// Рисуем на часах Мини 2: только её сегменты, свой прищур и черта-голос.
    pub mini2: bool,
}

impl Default for Face {
    fn default() -> Self {
        Self {
            shown: [0.0; SEGMENTS.len()],
            gaze: (0.5, 0.0),
            target: (0.5, 0.0),
            glance_at: 0.0,
            blink_at: 2.0,
            blink: None,
            clock: 0.0,
            seed: 0x2545_f491,
            small: false,
            mini2: false,
        }
    }
}

impl Face {
    fn random(&mut self) -> f64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        f64::from(self.seed) / f64::from(u32::MAX)
    }

    /// Сбросить лицо перед новым показом: глаза «открываются» с нуля.
    pub fn reset(&mut self) {
        self.shown = [0.0; SEGMENTS.len()];
        self.blink = None;
        self.blink_at = self.clock + 1.5;
    }

    /// Кадр лица 0..100. `since` — секунд с начала выражения, `voice` — громкость голоса Джарвиса
    /// (None — сейчас не говорит), `hear` — громкость в микрофоне, `brightness` — 0..1.
    pub fn frame(&mut self, expr: Expression, since: f64, dt: f64, voice: Option<f64>, hear: f64, brightness: f64) -> Frame {
        let dt = dt.clamp(0.001, 0.1);
        self.clock += dt;
        let now = self.clock;
        let (look, blink_every, blink_len) = match expr {
            Expression::Mode(Mode::Listening | Mode::Speaking | Mode::Bluetooth | Mode::Off) => (Look::Open, 3.2, 0.16),
            Expression::Mode(Mode::Thinking) => (Look::Open, 4.5, 0.16),
            Expression::Mode(Mode::Alarm) => (Look::Wide, 0.0, 0.0),
            Expression::Mode(Mode::Error) => (Look::Sad, 0.0, 0.0),
            Expression::Mood(Mood::Angry) => (Look::Angry, 0.0, 0.0),
            Expression::Mood(Mood::Kind) => (Look::Smile, 3.5, 0.22),
            Expression::Mood(Mood::Meh) => (Look::Half, 2.6, 0.45),
            Expression::Mood(Mood::Happy | Mood::Love | Mood::Laugh) => (Look::Smile, 0.0, 0.0),
            Expression::Mood(Mood::Sad) => (Look::Sad, 3.0, 0.4),
            Expression::Mood(Mood::Surprised) => (Look::Wide, 0.0, 0.0),
            Expression::Mood(Mood::Sleepy) => (Look::Closed, 0.0, 0.0),
        };

        // Взгляд: случайные перескоки, у состояний — свой характер.
        match expr {
            Expression::Mode(Mode::Thinking) => {
                self.target = (0.5 + 0.42 * (since * 1.6).sin(), 1.0);
            }
            Expression::Mood(Mood::Meh) => {
                // смотрит в сторону, иногда закатывает глаза
                let roll = (since % 3.2) > 2.4;
                self.target = (0.9, if roll { 1.0 } else { -0.4 });
            }
            Expression::Mood(Mood::Angry) => {
                let tremble = 0.04 * (since * 37.0).sin();
                self.target = (0.5 + tremble, -0.6);
            }
            Expression::Mood(Mood::Sad) | Expression::Mode(Mode::Error) => self.target = (0.5, -1.0),
            Expression::Mode(Mode::Bluetooth) => self.target = (0.5 + 0.45 * (since * 1.2).sin(), 0.0),
            _ => {
                if now >= self.glance_at {
                    let x = 0.5 + (self.random() - 0.5) * if matches!(expr, Expression::Mode(Mode::Speaking)) { 0.45 } else { 0.7 };
                    let up = (self.random() - 0.5) * 0.6;
                    self.target = (x, up);
                    self.glance_at = now + 1.8 + self.random() * 3.0;
                }
            }
        }
        let follow = 1.0 - (-dt / 0.045).exp();
        self.gaze.0 += (self.target.0 - self.gaze.0) * follow;
        self.gaze.1 += (self.target.1 - self.gaze.1) * follow;

        // Моргание: веки быстро сходятся к средней полоске и расходятся.
        if blink_every > 0.0 && self.blink.is_none() && now >= self.blink_at {
            self.blink = Some(now);
            self.blink_at = now + blink_every * (0.6 + 0.8 * self.random());
            // иногда моргает дважды подряд
            if self.random() < 0.18 {
                self.blink_at = now + blink_len * 2.4;
            }
        }
        let mut open = match self.blink {
            Some(start) if now - start < blink_len => 1.0 - (PI * (now - start) / blink_len).sin(),
            Some(_) => {
                self.blink = None;
                1.0
            }
            None => 1.0,
        };
        // глаза открываются при появлении
        open *= smooth(since / 0.3);
        if let Expression::Mood(Mood::Sleepy) = expr {
            // спит, но иногда приоткрывает один глаз — тут оба: медленно и ненадолго
            open = smooth(((since % 4.0) - 2.6) / 0.5) * smooth((3.8 - (since % 4.0)) / 0.4);
        }
        if self.mini2 && expr == Expression::Mode(Mode::Thinking) && since % 2.2 > 1.4 {
            // Мини 2 думает с прищуром: глаза на время сужаются до верхней половинки (у человечка — до чёрточки)
            open = open.min(0.45);
        }

        if self.small {
            let mut target = self.little(expr, look, since, now, open, hear);
            self.mini2_voice(&mut target, expr, voice);
            return self.show(target, dt, brightness);
        }

        let mut target = [0.0; SEGMENTS.len()];
        let look = if matches!(expr, Expression::Mood(Mood::Sleepy)) && open > 0.3 { Look::Half } else { look };
        let laughing = matches!(expr, Expression::Mood(Mood::Laugh));
        let bounce = if laughing { 0.65 + 0.35 * (since * 2.0 * PI * 4.0).sin().abs() } else { 1.0 };
        // глаза — в крайних цифрах, внутренние стороны — к середине лица
        eye(&mut target, 0, 39, 'b', look, self.gaze, open * bounce);
        eye(&mut target, 3, 43, 'f', look, self.gaze, open * bounce);

        // Рта нет: думает — точки двоеточия по очереди, любовь — сердечко в уголке.
        match expr {
            Expression::Mode(Mode::Thinking) => {
                let k = (since / 0.35) as usize % 3;
                target[36] = if k == 0 { 0.8 } else { 0.0 };
                target[41] = if k == 1 { 0.8 } else { 0.0 };
                target[DEGREE] = if k == 2 { 0.8 } else { 0.0 };
            }
            Expression::Mood(Mood::Love) => {
                let p = since % 1.0;
                target[DEGREE] = (-((p / 0.07).powi(2))).exp().max(0.7 * (-(((p - 0.22) / 0.07).powi(2))).exp());
            }
            _ => {}
        }
        if let Expression::Mode(Mode::Listening) = expr {
            // точка справа вверху — слышу голос
            target[DEGREE] = ((hear - 0.08) / 0.4).clamp(0.0, 1.0);
        }
        if let Expression::Mode(Mode::Alarm) = expr {
            let flash = (since * 2.0 * PI * 2.5).sin().abs();
            for v in &mut target {
                *v *= 0.25 + 0.75 * flash;
            }
        }

        self.mini2_voice(&mut target, expr, voice);
        self.show(target, dt, brightness)
    }

    /// На Мини 2, пока Джарвис говорит, черта между точками двоеточия дышит в такт голосу.
    /// На Миди рта нет по задумке: там черта не трогается.
    fn mini2_voice(&self, target: &mut [f64; SEGMENTS.len()], expr: Expression, voice: Option<f64>) {
        if self.mini2 && expr == Expression::Mode(Mode::Speaking) {
            target[DASH] = voice.map_or(0.0, |v| ((v - 0.05) / 0.45).clamp(0.0, 1.0));
        }
    }

    pub fn music_frame(&mut self, since: f64, dt: f64, beat: f64, brightness: f64) -> Frame {
        let level = brightness * (0.65 + 0.35 * beat.clamp(0.0, 1.0));
        let mut frame = self.frame(Expression::Mode(Mode::Off), since, dt, None, 0.0, level);
        if self.small {
            let hand = if beat > 0.65 { 'a' } else if beat > 0.25 { 'g' } else { 'd' };
            for digit in [0, 3] {
                frame[seg(digit, 'd')] = 0;
                frame[seg(digit, hand)] = (90.0 * level).round() as u8;
            }
        }
        frame
    }

    /// Плавно, но быстро: моргание за ~3 кадра, без рывков.
    fn show(&mut self, mut target: [f64; SEGMENTS.len()], dt: f64, brightness: f64) -> Frame {
        if self.mini2 {
            // точек q1/q5 и прочих значков Миди на Мини 2 нет: не зажигаем то, чего нет
            for (i, v) in target.iter_mut().enumerate() {
                if !mini2_has(i) {
                    *v = 0.0;
                }
            }
        }
        let ease = 1.0 - (-dt / 0.03).exp();
        for (shown, &want) in self.shown.iter_mut().zip(&target) {
            *shown += (want - *shown) * ease;
        }
        let k = brightness.clamp(0.0, 1.0) * 100.0;
        self.shown.map(|v| if v < 0.02 { 0 } else { (v * k).round().clamp(0.0, 100.0) as u8 })
    }
}

impl Face {
    /// Маленький человечек: глазки — верхние квадратики средних цифр (смотрит в сторону —
    /// один глазок косит в крайнюю цифру, сам человечек не уходит), ручки — полоски крайних цифр (внизу, посередине,
    /// вверху). Рта нет — середина остаётся тёмной.
    fn little(&mut self, expr: Expression, look: Look, since: f64, _now: f64, open: f64, hear: f64) -> [f64; SEGMENTS.len()] {
        let mut out = [0.0_f64; SEGMENTS.len()];
        // по сторонам смотрит в состояниях; в настроении глазки на месте (похуист — в сторону)
        let shift: isize = match expr {
            Expression::Mood(mood) if mood != Mood::Meh => 0,
            Expression::Mode(_) => 0,
            _ if self.gaze.0 < 0.3 => -1,
            _ if self.gaze.0 > 0.7 => 1,
            _ => 0,
        };
        // Человечек стоит на месте и только косится: влево — левый глазок переезжает в первую
        // цифру (глазки в 1-й и 3-й), вправо — правый в четвёртую (во 2-й и 4-й).
        let eyes = match shift {
            -1 => [0, 2],
            1 => [1, 3],
            _ => [1, 2],
        };
        let step = |period: f64| (since / period) as usize;
        // глазки
        for (side, &digit) in eyes.iter().enumerate() {
            let mut set = |l: char, v: f64| {
                let i = seg(digit, l);
                out[i] = out[i].max(v.clamp(0.0, 1.0));
            };
            let inner = if side == 0 { 'b' } else { 'f' };
            let outer = if side == 0 { 'f' } else { 'b' };
            match look {
                Look::Open if open > 0.5 => ['a', 'b', 'f', 'g'].iter().for_each(|&l| set(l, 0.95)),
                Look::Open => set('g', 0.9),
                Look::Wide => ['a', 'b', 'c', 'd', 'e', 'f'].iter().for_each(|&l| set(l, 1.0)),
                Look::Half => set('g', if open > 0.5 { 0.85 } else { 0.4 }),
                Look::Closed => set('g', 0.45),
                Look::Smile => ['a', 'b', 'f'].iter().for_each(|&l| set(l, open.max(0.5))),
                Look::Angry => {
                    set('g', 1.0);
                    set(outer, 1.0);
                }
                Look::Sad => {
                    set('g', 0.6);
                    set(inner, 0.6);
                }
            }
        }
        if matches!(expr, Expression::Mood(Mood::Sleepy)) && open > 0.3 {
            for &digit in &eyes {
                out[seg(digit, 'g')] = 0.85;
            }
        }

        // ручки: 0 — опущены, 1 — на уровне пояса, 2 — подняты
        let wave = |phase: usize| [1.0, 2.0][phase % 2];
        let (left, right): (f64, f64) = match expr {
            // Один короткий жест приветствия, затем спокойная поза.
            Expression::Mode(Mode::Listening) if since < 0.66 => (0.0, wave(step(0.33))),
            Expression::Mode(Mode::Listening) => (0.0, 0.0),
            Expression::Mode(Mode::Thinking) => (0.0, 1.0),
            Expression::Mode(Mode::Speaking) => (0.0, if since < 0.55 {1.0} else {0.0}),
            Expression::Mode(Mode::Alarm) => if step(0.2) % 2 == 0 { (2.0, 0.0) } else { (0.0, 2.0) },
            Expression::Mode(Mode::Bluetooth) => (1.0, 1.0),
            Expression::Mode(Mode::Error | Mode::Off) => (0.0, 0.0),
            // трясёт кулачками
            Expression::Mood(Mood::Angry) => if step(0.12) % 2 == 0 { (1.0, 2.0) } else { (2.0, 1.0) },
            // машет ладошкой
            Expression::Mood(Mood::Kind) => (0.0, wave(step(0.22))),
            // пожимает плечами раз в три секунды
            Expression::Mood(Mood::Meh) => if since % 3.0 > 2.1 { (1.0, 1.0) } else { (0.0, 0.0) },
            Expression::Mood(Mood::Happy) => (2.0, 2.0),
            Expression::Mood(Mood::Sad) => (0.0, 0.0),
            Expression::Mood(Mood::Surprised) => (2.0, 2.0),
            // обнимашки
            Expression::Mood(Mood::Love) => (1.0, 1.0),
            Expression::Mood(Mood::Laugh) => if step(0.14) % 2 == 0 { (0.0, 1.0) } else { (1.0, 0.0) },
            Expression::Mood(Mood::Sleepy) => (0.0, 0.0),
        };
        for (digit, pos) in [(0usize, left), (3usize, right)] {
            if eyes.contains(&digit) {
                continue;
            }
            let letter = match pos.round() as i64 {
                0 => 'd',
                1 => 'g',
                _ => 'a',
            };
            out[seg(digit, letter)] = 0.9;
        }

        // мелочи: думает — точки двоеточия по очереди, любовь — сердечко, сон — «z» в уголке
        match expr {
            Expression::Mode(Mode::Thinking) => {
                let k = step(0.35) % 3;
                out[36] = if k == 0 { 0.8 } else { 0.0 };
                out[41] = if k == 1 { 0.8 } else { 0.0 };
                out[DEGREE] = if k == 2 { 0.8 } else { 0.0 };
            }
            Expression::Mood(Mood::Love) => {
                let p = since % 1.0;
                out[DEGREE] = (-((p / 0.07).powi(2))).exp().max(0.7 * (-(((p - 0.22) / 0.07).powi(2))).exp());
            }
            Expression::Mood(Mood::Sleepy) => out[DEGREE] = 0.5 - 0.5 * (2.0 * PI * since / 2.5).cos(),
            Expression::Mode(Mode::Listening) => out[DEGREE] = ((hear - 0.08) / 0.4).clamp(0.0, 1.0),
            _ => {}
        }
        if let Expression::Mode(Mode::Alarm) = expr {
            let flash = (since * 2.0 * PI * 2.5).sin().abs();
            for v in &mut out {
                *v *= 0.25 + 0.75 * flash;
            }
        }
        out
    }
}

/// Свет кольца и кнопки Алисы для состояний Джарвиса и настроений.
#[derive(Default)]
pub struct Halo {
    voice: f64,
}

fn scale(c: Rgb, k: f64) -> Rgb {
    c.map(|v| (v * k).clamp(0.0, 1.0))
}

impl Halo {
    /// Голос: быстрый подъём, мягкий спад; без свежего уровня — спокойное «дыхание речи».
    fn voice(&mut self, voice: Option<f64>, t: f64, dt: f64) -> f64 {
        let target = voice.unwrap_or_else(|| 0.35 + 0.3 * (2.0 * PI * t * 1.7).sin().max(0.0).powi(2));
        let tau = if target > self.voice { 0.035 } else { 0.12 };
        self.voice += (target - self.voice) * (1.0 - (-dt / tau).exp());
        self.voice
    }

    /// Состояние Джарвиса. Минимализм: всё кольцо одним цветом из настроек, живёт только яркость —
    /// никаких бегущих огней и пятен. `doa` — откуда голос (градусы): там чуть ярче.
    #[allow(clippy::too_many_arguments)]
    pub fn mode(
        &mut self,
        mode: Mode,
        t: f64,
        dt: f64,
        voice: Option<f64>,
        hear: f64,
        doa: Option<f64>,
        color: Rgb,
    ) -> ([Rgb; RING], [Rgb; LOGO]) {
        let appear = smooth(t / 0.35);
        let light = match mode {
            // ровный свет, еле заметное дыхание, голос в микрофоне — чуть ярче
            Mode::Listening => appear * (0.82 + 0.08 * (2.0 * PI * t / 3.2).cos() + 0.1 * hear.min(1.0)),
            // спокойное медленное дыхание
            Mode::Thinking => appear * (0.45 + 0.4 * (0.5 - 0.5 * (2.0 * PI * t / 1.8).cos())),
            // яркость мягко идёт за голосом
            Mode::Speaking => appear * (0.4 + 0.6 * self.voice(voice, t, dt)),
            Mode::Alarm => 0.3 + 0.7 * (0.5 - 0.5 * (2.0 * PI * t / 1.2).cos()),
            // две мягкие вспышки, потом тихий ровный свет
            Mode::Error => {
                if t < 1.2 { (PI * t / 0.6).sin().abs() } else { 0.35 }
            }
            Mode::Bluetooth => 0.3 + 0.5 * (0.5 - 0.5 * (2.0 * PI * t / 2.4).cos()),
            Mode::Off => 0.0,
        };
        let toward = |i: usize| match (mode, doa) {
            (Mode::Listening, Some(deg)) => {
                let centre = deg.rem_euclid(360.0) / 360.0 * RING as f64;
                0.55 + 0.45 * (1.0 - ring_gap(i as f64, centre) / 12.0)
            }
            _ => 1.0,
        };
        let ring = std::array::from_fn(|i| scale(color, light * toward(i)));
        (ring, [scale(color, light); LOGO])
    }

    /// Настроение: один цвет на всё кольцо и простая волна яркости — у каждого настроения свой ритм.
    pub fn mood(&mut self, mood: Mood, t: f64, dt: f64, voice: Option<f64>, paint: &dyn Fn(f64) -> Rgb) -> ([Rgb; RING], [Rgb; LOGO]) {
        let breathe = |period: f64, low: f64, high: f64| low + (high - low) * (0.5 - 0.5 * (2.0 * PI * t / period).cos());
        let light = match mood {
            // резкий двойной толчок раз в секунду
            Mood::Angry => {
                let p = t % 1.0;
                0.35 + 0.65 * (-((p / 0.06).powi(2))).exp().max((-(((p - 0.18) / 0.06).powi(2))).exp())
            }
            Mood::Kind => breathe(3.0, 0.45, 0.85),
            Mood::Meh => 0.18,
            Mood::Happy => 0.55 + 0.45 * (PI * t * 1.6).sin().abs(),
            Mood::Sad => breathe(4.0, 0.12, 0.4),
            Mood::Surprised => 0.35 + 0.65 * (-(t % 2.0) / 0.4).exp(),
            Mood::Love => {
                let p = t % 1.0;
                0.25 + 0.75 * (-((p / 0.07).powi(2))).exp().max(0.7 * (-(((p - 0.22) / 0.07).powi(2))).exp())
            }
            Mood::Laugh => 0.45 + 0.55 * (PI * t * 4.0).sin().abs(),
            Mood::Sleepy => breathe(5.0, 0.04, 0.25),
        };
        let light = match voice {
            Some(_) => light * (0.6 + 0.4 * self.voice(voice, t, dt)),
            None => light,
        };
        let color = paint(mood.hue());
        ([scale(color, light); RING], [scale(color, light); LOGO])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn horizontal_or_vertical_only(frame: &Frame) -> bool {
        frame.iter().all(|&v| v <= 100)
    }

    #[test]
    fn moods_parse_by_id_and_russian_words() {
        for mood in Mood::ALL {
            assert_eq!(Mood::parse(mood.id()), Some(mood));
        }
        assert_eq!(Mood::parse("Злой"), Some(Mood::Angry));
        assert_eq!(Mood::parse("похуист"), Some(Mood::Meh));
        assert_eq!(Mood::parse("пофиг"), Some(Mood::Meh));
        assert_eq!(Mood::parse("добрый"), Some(Mood::Kind));
        assert_eq!(Mood::parse("влюблён"), Some(Mood::Love));
        assert_eq!(Mood::parse("xyz"), None);
    }

    #[test]
    fn music_face_moves_on_beats_for_both_styles() {
        for small in [false, true] {
            let mut face = Face::default();
            face.small = small;
            let soft = face.music_frame(0.7, 0.05, 0.0, 1.0);
            let kick = face.music_frame(0.8, 0.05, 1.0, 1.0);
            assert_ne!(soft, kick);
            assert!(kick.iter().any(|&v| v > 50));
            if small {
                assert!(soft[seg(0, 'd')] > 0 && soft[seg(0, 'a')] == 0);
                assert!(kick[seg(0, 'd')] == 0 && kick[seg(0, 'a')] > 0);
            }
        }
    }

    #[test]
    fn eyes_sit_in_the_outer_digits_blink_and_look_around() {
        let mut face = Face::default();
        let mut frames = vec![];
        for i in 0..600 {
            frames.push(face.frame(Expression::Mode(Mode::Listening), i as f64 / 60.0, 1.0 / 60.0, None, 0.0, 1.0));
        }
        let ring = |f: &Frame, d: usize| ['a', 'b', 'c', 'd', 'e', 'f'].iter().all(|&l| f[seg(d, l)] > 40) && f[seg(d, 'g')] < 10;
        // открытый глаз — «0» в первой и четвёртой цифре, середина тёмная
        assert!(ring(&frames[60], 0) && ring(&frames[60], 3), "{:?}", &frames[60][..7]);
        for f in &frames {
            assert!(f[7..21].iter().all(|&v| v == 0), "средние цифры должны быть тёмными");
        }
        // за 10 секунд хотя бы раз моргнул: глаз сжимался до средней чёрточки
        assert!(frames.iter().any(|f| f[seg(0, 'g')] > 50 && f[seg(0, 'd')] < 20 && f[seg(0, 'a')] < 20), "не моргает");
        let sides: std::collections::HashSet<(u8, u8)> = frames[60..].iter()
            .filter(|f| ring(f, 0))
            .map(|f| (f[seg(0, 'b')] / 10, f[seg(0, 'f')] / 10)).collect();
        assert!(sides.len() > 1, "взгляд стоит на месте");
    }

    #[test]
    fn happy_eyes_are_arches_and_angry_brows_go_up_to_the_temples() {
        let mut face = Face::default();
        let mut f = [0; SEGMENTS.len()];
        for i in 0..60 {
            f = face.frame(Expression::Mood(Mood::Happy), i as f64 / 60.0, 1.0 / 60.0, None, 0.0, 1.0);
        }
        assert!(['a', 'b', 'f'].iter().all(|&l| f[seg(0, l)] > 40 && f[seg(3, l)] > 40));
        assert!(['c', 'd', 'e', 'g'].iter().all(|&l| f[seg(0, l)] == 0));
        let mut face = Face::default();
        for i in 0..60 {
            f = face.frame(Expression::Mood(Mood::Angry), i as f64 / 60.0, 1.0 / 60.0, None, 0.0, 1.0);
        }
        assert!(f[seg(0, 'f')] > 80 && f[seg(0, 'b')] == 0, "левая бровь — к виску");
        assert!(f[seg(3, 'b')] > 80 && f[seg(3, 'f')] == 0, "правая бровь — к виску");
    }

    #[test]
    fn little_man_has_small_eyes_in_the_middle_and_waves_hello() {
        let mut face = Face { small: true, ..Face::default() };
        let mut frames = vec![];
        for i in 0..600 {
            frames.push(face.frame(Expression::Mode(Mode::Listening), i as f64 / 60.0, 1.0 / 60.0, None, 0.0, 1.0));
        }
        // в первую секунду машет правой ручкой: полоска четвёртой цифры прыгает между серединой и верхом
        let up = frames[..70].iter().any(|f| f[seg(3, 'a')] > 50);
        let mid = frames[..70].iter().any(|f| f[seg(3, 'g')] > 50);
        assert!(up && mid, "не машет");
        // потом ручки опущены, глазки — верхние квадратики, нижняя половина цифр тёмная
        let calm = &frames[200];
        let eyes_mid = ['a', 'b', 'f', 'g'].iter().all(|&l| calm[seg(1, l)] > 50 && calm[seg(2, l)] > 50);
        // смотрит влево — глазки в 1-й и 3-й цифре, вправо — во 2-й и 4-й; сам не уходит
        let left = |f: &Frame| f[seg(0, 'a')] > 50 && f[seg(2, 'a')] > 50 && f[seg(1, 'a')] < 20 && f[seg(3, 'a')] < 20;
        let right = |f: &Frame| f[seg(1, 'a')] > 50 && f[seg(3, 'a')] > 50 && f[seg(0, 'a')] < 20 && f[seg(2, 'a')] < 20;
        let shifted = frames[100..].iter().any(|f| left(f) || right(f));
        assert!(!frames[100..].iter().any(|f| f[seg(0, 'a')] > 50 && f[seg(1, 'a')] > 50 && f[seg(2, 'a')] < 20), "человечек уходит влево");
        assert!(!frames[100..].iter().any(|f| f[seg(2, 'a')] > 50 && f[seg(3, 'a')] > 50 && f[seg(1, 'a')] < 20), "человечек уходит вправо");
        assert!(eyes_mid, "{:?}", &calm[..28]);
        assert!(frames[100..].iter().all(|f| ['c', 'e'].iter().all(|&l| f[seg(1, l)] == 0 && f[seg(2, l)] == 0)));
        assert!(!shifted, "глазки должны оставаться по центру");
        assert!(frames.iter().any(|f| f[seg(1, 'g')] > 50 && f[seg(1, 'a')] < 20 && f[seg(2, 'a')] < 20), "не моргает");
    }

    #[test]
    fn little_man_moods_move_hands() {
        let run = |expr: Expression, voice: Option<f64>| {
            let mut face = Face { small: true, ..Face::default() };
            (0..90).map(|i| face.frame(expr, i as f64 / 60.0, 1.0 / 60.0, voice, 0.0, 1.0)).collect::<Vec<_>>()
        };
        let happy = run(Expression::Mood(Mood::Happy), None);
        // кадр, где глазки посередине (взгляд по сторонам их сдвигает)
        let f = happy[30..].iter().find(|f| f[seg(1, 'a')] > 50 && f[seg(2, 'a')] > 50 && f[seg(0, 'b')] == 0 && f[seg(3, 'f')] == 0)
            .expect("глазки посередине");
        assert!(f[seg(0, 'a')] > 50 && f[seg(3, 'a')] > 50, "радость — ручки вверх");
        assert!(['a', 'b', 'f'].iter().all(|&l| f[seg(1, l)] > 40) && f[seg(1, 'g')] < 10, "глазки «∩»");
        let angry = run(Expression::Mood(Mood::Angry), None);
        let shakes = angry.windows(2).filter(|w| (w[0][seg(0, 'a')] > 50) != (w[1][seg(0, 'a')] > 50)).count();
        assert!(shakes > 4, "злой трясёт кулачками");
        let talk = run(Expression::Mode(Mode::Speaking), Some(1.0));
        assert!(talk.iter().all(|f| f[28..34].iter().all(|&v| v == 0)), "рта нет");
    }

    #[test]
    fn there_is_no_mouth_even_while_speaking() {
        for mood in Mood::ALL.map(Expression::Mood).into_iter().chain([Expression::Mode(Mode::Speaking)]) {
            let mut face = Face::default();
            for i in 0..90 {
                let f = face.frame(mood, i as f64 / 60.0, 1.0 / 60.0, Some((i % 7) as f64 / 6.0), 0.0, 1.0);
                assert!(f[28..34].iter().all(|&v| v == 0), "{mood:?}: рот на дисплее");
            }
        }
    }

    #[test]
    fn mini2_face_lights_only_mini2_segments() {
        let mut all: Vec<Expression> = Mood::ALL.map(Expression::Mood).to_vec();
        all.extend([Mode::Listening, Mode::Thinking, Mode::Speaking, Mode::Alarm, Mode::Error, Mode::Bluetooth].map(Expression::Mode));
        for small in [false, true] {
            for &expr in &all {
                let mut face = Face { small, mini2: true, ..Face::default() };
                let mut lit = false;
                for i in 0..240 {
                    let f = face.frame(expr, i as f64 / 60.0, 1.0 / 60.0, Some((i % 7) as f64 / 6.0), 0.5, 1.0);
                    for (n, &v) in f.iter().enumerate() {
                        assert!(v == 0 || mini2_has(n), "{expr:?}: на Мини 2 нет сегмента {}", SEGMENTS[n]);
                    }
                    lit |= f.iter().any(|&v| v > 0);
                }
                assert!(lit, "{expr:?}: лицо не видно");
            }
        }
    }

    #[test]
    fn mini2_talks_with_the_dash_and_squints_while_thinking() {
        // говорит — черта между точками двоеточия горит в такт голосу
        let talk = |voice: f64| {
            let mut face = Face { mini2: true, ..Face::default() };
            (0..60).map(|i| face.frame(Expression::Mode(Mode::Speaking), i as f64 / 60.0, 1.0 / 60.0, Some(voice), 0.0, 1.0)).last().unwrap()
        };
        assert!(talk(1.0)[DASH] > 50);
        assert_eq!(talk(0.0)[DASH], 0);
        // думает — то и дело щурится: от глаза остаётся верхняя половинка
        let squints = |mini2: bool| {
            let mut face = Face { mini2, ..Face::default() };
            (0..240).map(|i| face.frame(Expression::Mode(Mode::Thinking), i as f64 / 60.0, 1.0 / 60.0, None, 0.0, 1.0))
                .filter(|f| f[seg(0, 'a')] > 50 && f[seg(0, 'g')] > 50 && f[seg(0, 'd')] < 10)
                .count()
        };
        assert!(squints(true) > 30, "Мини 2 не щурится: {}", squints(true));
        assert!(squints(false) < 15, "на Миди «думаю» как раньше");
    }

    #[test]
    fn every_mood_has_its_own_face_and_dark_gaps_on_the_ring() {
        let paint = |hue: f64| crate::led_midi::vivid(hue);
        let mut faces = std::collections::HashSet::new();
        for mood in Mood::ALL {
            let mut face = Face::default();
            let mut halo = Halo::default();
            let mut frame = [0; SEGMENTS.len()];
            let mut lit = 0;
            for i in 0..120 {
                let t = i as f64 / 60.0;
                frame = face.frame(Expression::Mood(mood), t, 1.0 / 60.0, None, 0.0, 1.0);
                let (ring, _) = halo.mood(mood, t, 1.0 / 60.0, None, &paint);
                // минимализм: всё кольцо одного цвета и одной яркости
                assert!(ring.iter().all(|px| *px == ring[0]), "{mood:?}: кольцо пёстрое");
                let px = ring[0];
                let high = px.iter().cloned().fold(0.0, f64::max);
                let low = px.iter().cloned().fold(1.0, f64::min);
                if high > 0.03 { lit += 1 }
                assert!(high < 0.06 || low < 0.5 * high, "{mood:?}: белый свет {px:?}");
            }
            assert!(lit > 60, "{mood:?}: кольцо не горит");
            faces.insert(frame.map(|v| v / 34).to_vec());
        }
        assert!(faces.len() >= 6, "лица настроений слишком похожи: {}", faces.len());
    }

    #[test]
    fn jarvis_states_are_calm_and_even() {
        let mut halo = Halo::default();
        for mode in [Mode::Listening, Mode::Thinking, Mode::Speaking, Mode::Alarm, Mode::Error, Mode::Bluetooth] {
            let mut previous: Option<f64> = None;
            for i in 0..90 {
                let (ring, _) = halo.mode(mode, i as f64 / 30.0, 1.0 / 30.0, Some(0.5), 0.0, None, [0.0, 0.5, 1.0]);
                assert!(ring.iter().all(|px| *px == ring[0]), "{mode:?}: кольцо должно быть ровным");
                // без резких скачков яркости от кадра к кадру (кроме вспышек ошибки)
                if let Some(prev) = previous.filter(|_| mode != Mode::Error) {
                    assert!((ring[0][2] - prev).abs() < 0.2, "{mode:?}: рывок яркости");
                }
                previous = Some(ring[0][2]);
            }
        }
    }
}
