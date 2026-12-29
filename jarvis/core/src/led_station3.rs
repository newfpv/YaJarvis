//! Экран часов Станции 3 (Orion): матрица 21×12, по три байта на точку (#199).
//! Рисуем, только когда часы принадлежат Джарвису, то есть в режиме без Алисы.
//! Поверх часов — шкала громкости с кольца и штатные анимации (пауза/плей, mute).

#[path = "led_station3_face.rs"]
mod face;
#[path = "led_station3_eq.rs"]
mod eq;
use crate::led_face::Expression;
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const W: usize = 21;
const H: usize = 12;
const DIGIT_H: usize = 9;
const TOP: usize = 1;
/// Левый край каждой цифры: четыре точки, пробел, четыре точки, двоеточие с пробелами по бокам.
const DIGITS: [usize; 4] = [0, 5, 12, 17];
const COLON: usize = 10;
type Mask = [[bool; W]; H];
type Pixels = [u8; W * H * 3];

/// Штатные анимации экрана (`ledpatterns/screen/*.led`).
const SCREEN_DIR: &str = "/system/vendor/quasar/ledpatterns/screen";
/// Сколько держать шкалу громкости после последнего изменения или отпускания кольца.
const VOLUME_LINGER: Duration = Duration::from_millis(1000);
/// Последний кадр `volume.led` (500 кадров: 0→100%).
const VOLUME_MAX_FRAME: f32 = 499.0;
/// Скорость прокрутки `volume.led`: 500 кадров на 0→100%, родные 20 мс на кадр.
const VOLUME_SPEED: f32 = 50.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Separator {
    Colon,
    Slash,
    None,
}

/// Точки экрана для времени или номера главы. `alarm` — точка справа вверху, если включён будильник.
fn picture(digits: &[[bool; 7]; 4], sep: Separator, alarm: bool) -> Mask {
    let mut out = [[false; W]; H];
    let mid = DIGIT_H / 2;
    for (left, seg) in DIGITS.into_iter().zip(digits) {
        // порядок отрезков: a сверху, дальше по часовой стрелке b c d e f, g посередине
        for (on, row) in [(seg[0], 0), (seg[6], mid), (seg[3], DIGIT_H - 1)] {
            if on {
                out[TOP + row][left..left + 4].fill(true);
            }
        }
        for (on, x, rows) in [
            (seg[1], left + 3, 0..=mid),
            (seg[2], left + 3, mid..=DIGIT_H - 1),
            (seg[4], left, mid..=DIGIT_H - 1),
            (seg[5], left, 0..=mid),
        ] {
            if on {
                rows.for_each(|y| out[TOP + y][x] = true);
            }
        }
    }
    match sep {
        Separator::Colon => {
            out[TOP + 2][COLON] = true;
            out[TOP + 6][COLON] = true;
        }
        Separator::Slash => {
            for (row, col) in [(1, 11), (2, 11), (3, 10), (4, 10), (5, 10), (6, 9), (7, 9)] {
                out[TOP + row][col] = true;
            }
        }
        Separator::None => {}
    }
    out[0][W - 1] = alarm;
    out
}

/// Имя штатной анимации → файл в `ledpatterns/screen`.
fn clip_path(name: &str) -> Option<String> {
    if let Some(n) = name.strip_prefix("volume_up_") {
        return n.parse::<u8>().ok().filter(|n| *n <= 10).map(|n| format!("rcu_volume/volume_pulse/up/{n}.led"));
    }
    if let Some(n) = name.strip_prefix("volume_down_") {
        return n.parse::<u8>().ok().filter(|n| *n <= 10).map(|n| format!("rcu_volume/volume_pulse/down/{n}.led"));
    }
    let rel = match name {
        "pause" | "stop" => "media/Pause.led",
        "resume" => "media/Resume.led",
        "next" => "media/Next.led",
        "prev" | "previous" => "media/Previous.led",
        "like" => "media/Like.led",
        "dislike" => "media/Dislike.led",
        "mute" => "mute.led",
        "unmute" => "unmute.led",
        _ => return None,
    };
    Some(rel.to_string())
}

/// Кадр `.led`: 252 hex-RGB по строкам 21×12, затем длительность кадра в миллисекундах.
fn load_frames(path: &Path) -> Option<Vec<(Pixels, Duration)>> {
    let text = fs::read_to_string(path).ok()?;
    let mut frames = Vec::new();
    let mut px = [0u8; W * H];
    let mut idx = 0usize;
    for tok in text.split_whitespace() {
        if matches!(tok, "loop" | "no_size_optimization") {
            continue;
        }
        if idx < px.len() {
            if tok.len() != 6 || !tok.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            px[idx] = u8::from_str_radix(&tok[0..2], 16).ok()?;
            idx += 1;
        } else {
            let ms = tok.parse::<u64>().ok()?.clamp(1, 1000);
            let mut frame = [0u8; W * H * 3];
            for (i, &v) in px.iter().enumerate() {
                frame[i * 3..i * 3 + 3].fill(v);
            }
            frames.push((frame, Duration::from_millis(ms)));
            idx = 0;
        }
    }
    (!frames.is_empty()).then_some(frames)
}

/// Кадр `volume.led` для процента 0..100. Чёткие числа без дымки стоят на 10 %:
/// 0 → кадр 0, 10 % → 49, 20 % → 99, … 90 % → 449, 100 % → 499. Между ними идёт
/// прокрутка (кадр = 5 × процент), поэтому для числа берём кадр на единицу раньше —
/// он попадает ровно на чёткую позицию.
fn volume_frame(pct: f32) -> f32 {
    if pct <= 0.0 {
        0.0
    } else if pct >= 100.0 {
        VOLUME_MAX_FRAME
    } else {
        (pct * 5.0 - 1.0).clamp(0.0, VOLUME_MAX_FRAME)
    }
}

/// Шкала громкости поверх часов. Уровень — процент 0..100; кадр `volume.led` = 5 × процент.
/// Показанная позиция плавно догоняет цель по кадрам анимации, поэтому между цифрами
/// видны промежуточные кадры прокрутки, а не прыжок.
struct Volume {
    target: f32,
    pos: f32,
    changed_at: Instant,
    last: Instant,
    /// Палец на кольце: пока он там, шкала не гаснет.
    touching: bool,
}

struct Clip {
    frames: Arc<Vec<(Pixels, Duration)>>,
    started: Instant,
    total: Duration,
}

struct Portrait {
    expression: Option<Expression>,
    start: Instant,
    from: Pixels,
    mix: f64,
}

const FADE: f64 = 0.240;

pub(super) struct Screen {
    portrait: Option<Box<Portrait>>,
    playing_since: Option<(crate::settings::MusicDisplayStyle, Instant)>,
    eq_visible: bool,
    file: File,
    dev: PathBuf,
    screen_dir: PathBuf,
    shown: Option<Pixels>,
    writes: u32,
    pub(super) errors: u64,
    volume: Option<Volume>,
    volume_frames: Option<Arc<Vec<Pixels>>>,
    clip: Option<Clip>,
    clips: HashMap<String, Arc<Vec<(Pixels, Duration)>>>,
    /// Анимация только что закончилась: после итогового кадра надо пнуть драйвер.
    kick_pending: bool,
}

impl Screen {
    pub(super) fn discover() -> Option<Self> {
        Self::open(crate::hardware::station_model().id, Path::new("/sys/class/graphics/fb1"), Path::new("/dev/fb1"))
    }

    pub(super) fn open(model: &str, sys: &Path, dev: &Path) -> Option<Self> {
        if model != "station3" {
            return None;
        }
        for (attr, expected) in [("name", "YNDX LED screen"), ("virtual_size", "21,12"), ("stride", "63")] {
            if fs::read_to_string(sys.join(attr)).ok()?.trim() != expected {
                return None;
            }
        }
        let file = OpenOptions::new().write(true).open(dev).ok()?;
        Some(Self {
            portrait: None,
            playing_since: None,
            eq_visible: false,
            file,
            dev: dev.to_path_buf(),
            screen_dir: PathBuf::from(SCREEN_DIR),
            shown: None,
            writes: 0,
            errors: 0,
            volume: None,
            volume_frames: None,
            clip: None,
            clips: HashMap::new(),
            kick_pending: false,
        })
    }

    pub(super) fn set_playing(&mut self, style: Option<crate::settings::MusicDisplayStyle>) -> bool {
        if self.playing_since.map(|p| p.0) == style { return false; }
        self.playing_since = style.map(|s| (s, Instant::now()));
        true
    }

    pub(super) fn playing(&self) -> bool { self.playing_since.is_some() }

    pub(super) fn show_eq(&mut self,
        sound: &crate::music_meter::Sound, now: Instant, level: u8) -> bool {
        let Some((style, start)) = self.playing_since else { return false; };
        let t = now.saturating_duration_since(start).as_secs_f64();
        let frame = eq::render(style, sound, t, level);
        // Тишина внутри трека — пустой кадр. Часы вернёт остановка плеера.
        self.kick_pending = true;
        self.write(frame);
        self.eq_visible = true;
        true
    }

    #[cfg(test)]
    pub(super) fn test_volume_frames(&mut self) {
        self.volume_frames = Some(Arc::new(vec![[199; W * H * 3]; 500]));
    }

    pub(super) fn face_active(&self) -> bool {
        self.portrait.is_some()
    }

    pub(super) fn cancel_face(&mut self) {
        if self.portrait.take().is_some() {
            self.kick_pending = true;
        }
    }

    pub(super) fn show_face(&mut self, expression: Expression, now: Instant, level: u8) {
        if self.portrait.as_ref().and_then(|p| p.expression) != Some(expression) {
            self.portrait = Some(Box::new(Portrait {
                expression: Some(expression), start: now,
                from: self.shown.unwrap_or([0; W * H * 3]), mix: 0.0,
            }));
        }
        let p = self.portrait.as_mut().unwrap();
        let t = now.saturating_duration_since(p.start).as_secs_f64();
        p.mix = face::ease(t / FADE);
        let opening = if expression == Expression::Mode(super::Mode::Listening) { p.mix } else { 1.0 };
        self.write(face::render(expression, t, opening, level));
    }

    // Смешиваем с текущим кадром часов или прогресса, а не со снимком до диалога.
    pub(super) fn finish_face(&mut self, now: Instant) {
        let Some(p) = self.portrait.as_mut() else { return };
        if p.expression.take().is_some() {
            p.start = now;
            p.from = self.shown.unwrap_or([0; W * H * 3]);
        }
        p.mix = face::ease(now.saturating_duration_since(p.start).as_secs_f64() / FADE);
        if p.mix >= 1.0 { self.cancel_face(); }
    }

    fn write(&mut self, mut pixels: Pixels) {
        // После спектра дочитываем именно следующий кадр (часы, лицо или оверлей).
        self.kick_pending |= std::mem::take(&mut self.eq_visible);
        if let Some(p) = &self.portrait {
            self.kick_pending = true;
            if p.mix < 1.0 {
                for (to, &from) in pixels.iter_mut().zip(&p.from) {
                    *to = (f64::from(from) * (1.0 - p.mix) + f64::from(*to) * p.mix).round() as u8;
                }
            }
        }
        // Раз в минуту повторяем и тот же кадр: экран мог очистить кто-то ещё.
        self.writes = self.writes.wrapping_add(1);
        if self.shown == Some(pixels) && self.writes % 60 != 0 {
            self.after_frame();
            return;
        }
        match self.file.rewind().and_then(|_| self.file.write_all(&pixels)) {
            Ok(()) => self.shown = Some(pixels),
            Err(_) => {
                self.shown = None;
                self.errors += 1;
            }
        }
        self.after_frame();
    }

    /// Пинок драйверу матрицы (gowin_led_device): свежее открытие и чтение fb1 без записи.
    /// Драйвер показывает кадр с задержкой в один кадр и иногда не выводит последний кадр
    /// серии (шкала, Pause/Resume/Next), хотя в памяти fb1 кадр уже новый; чтение
    /// заставляет его переслать текущий буфер на панель.
    fn kick(&self) {
        if let Ok(mut f) = File::open(&self.dev) {
            let mut buf = [0u8; W * H * 3];
            let _ = f.read(&mut buf);
        }
    }

    fn after_frame(&mut self) {
        // Драйвер матрицы показывает кадр только после следующего обращения к fb1,
        // поэтому во время оверлея пинаем его после каждого кадра, а после конца —
        // после итогового кадра часов.
        if self.kick_pending || self.animating() {
            self.kick_pending = false;
            self.kick();
        }
    }

    pub(super) fn clock(&mut self, digits: &[[bool; 7]; 4], alarm: bool, level: u8) {
        self.render_mask(picture(digits, Separator::Colon, alarm), level);
    }

    pub(super) fn chapter(&mut self, current: u32, total: u32, alarm: bool, level: u8) {
        let (digits, has_sep) = crate::led_midi::chapter_digits_mask(current, total, true);
        let sep = if has_sep { Separator::Slash } else { Separator::None };
        self.render_mask(picture(&digits, sep, alarm), level);
    }

    pub(super) fn custom(&mut self, digits: &[[bool; 7]; 4], alarm: bool, level: u8) {
        self.render_mask(picture(digits, Separator::None, alarm), level);
    }

    fn render_mask(&mut self, mask: Mask, level: u8) {
        let mut pixels = [0; W * H * 3];
        for (rgb, on) in pixels.chunks_exact_mut(3).zip(mask.as_flattened()) {
            if *on {
                rgb.fill(level);
            }
        }
        self.write(pixels);
    }

    /// Показать кадр оверлея (шкала громкости или анимация) как есть.
    pub(super) fn show_pixels(&mut self, pixels: Pixels) {
        self.cancel_face();
        self.write(pixels);
    }

    /// Шкала громкости: `level` 0..10, `touching` — палец сейчас на кольце.
    /// Уровень квантуется в целые проценты (дрожание сенсора не качает шкалу),
    /// показ идёт прокруткой кадров; пока палец на кольце, срок показа не идёт.
    pub(super) fn show_volume(&mut self, level: f64, touching: bool) {
        let pct = (level.clamp(0.0, 10.0) * 10.0).round() as f32;
        let target = volume_frame(pct);
        let now = Instant::now();
        match &mut self.volume {
            Some(volume) => {
                // Тот же уровень (дрожание пальца, эхо-вызов) не продлевает показ шкалы:
                // иначе таймер возврата к часам никогда не доходит до конца.
                if (target - volume.target).abs() > 0.01 {
                    volume.changed_at = now;
                    volume.target = target;
                }
                volume.touching = touching;
            }
            None => {
                self.volume = Some(Volume { target, pos: target, changed_at: now, last: now, touching });
            }
        }
    }

    /// Палец отпустил кольцо: шкала гаснет через `VOLUME_LINGER`.
    pub(super) fn release_volume(&mut self) {
        if let Some(volume) = &mut self.volume {
            volume.touching = false;
            volume.changed_at = Instant::now();
        }
    }

    pub(super) fn hide_volume(&mut self) {
        self.volume = None;
    }

    /// Проиграть штатную анимацию поверх часов (пауза/плей, треки, mute).
    pub(super) fn play(&mut self, name: &str) -> bool {
        let Some(frames) = self.clip_frames(name) else { return false };
        let total = frames.iter().map(|(_, d)| *d).sum();
        self.volume = None;
        self.clip = Some(Clip { frames, started: Instant::now(), total });
        true
    }

    fn clip_frames(&mut self, name: &str) -> Option<Arc<Vec<(Pixels, Duration)>>> {
        if let Some(frames) = self.clips.get(name) {
            return Some(frames.clone());
        }
        let rel = clip_path(name)?;
        let frames = Arc::new(load_frames(&self.screen_dir.join(rel))?);
        self.clips.insert(name.to_string(), frames.clone());
        Some(frames)
    }

    fn volume_frames(&mut self) -> Option<Arc<Vec<Pixels>>> {
        if self.volume_frames.is_none() {
            let frames: Vec<Pixels> = load_frames(&self.screen_dir.join("volume.led"))?
                .into_iter()
                .map(|(frame, _)| frame)
                .collect();
            self.volume_frames = Some(Arc::new(frames));
        }
        self.volume_frames.clone()
    }

    /// Активна ли анимация: пока да, поток подсветки рисует чаще 1 раза в секунду.
    pub(super) fn animating(&self) -> bool {
        self.volume.is_some() || self.clip.is_some()
    }

    /// Текущий кадр оверлея, если шкала или анимация активны. Когда оверлей
    /// заканчивается, взводит `kick_pending`, чтобы пнуть драйвер после итогового кадра.
    pub(super) fn overlay(&mut self, now: Instant) -> Option<Pixels> {
        if self.volume.is_some() {
            if let Some(frames) = self.volume_frames() {
                let volume = self.volume.as_mut().unwrap();
                let dt = now.saturating_duration_since(volume.last).as_secs_f32();
                volume.last = now;
                // Позиция идёт к цели по кадрам анимации: 1 % = 5 кадров, ~100 мс;
                // большой скачок прокручивается не дольше ~150 мс, чтобы не отставать от пальца.
                let diff = volume.target - volume.pos;
                let speed = VOLUME_SPEED.max(diff.abs() / 0.15);
                let step = speed * dt;
                if diff.abs() <= step {
                    volume.pos = volume.target;
                } else {
                    volume.pos += step * diff.signum();
                }
                let expire = !volume.touching
                    && now.saturating_duration_since(volume.changed_at) >= VOLUME_LINGER;
                if expire {
                    self.volume = None;
                    self.kick_pending = true;
                } else {
                    let len = frames.len();
                    if len > 0 {
                        let pos = volume.pos.clamp(0.0, (len - 1) as f32);
                        let idx = pos.floor() as usize;
                        let frac = pos - idx as f32;
                        let frame = if frac > 0.02 && idx + 1 < len {
                            // Дробный кадр: смешиваем соседние, чтобы прокрутка шла мельче.
                            let (a, b) = (&frames[idx], &frames[idx + 1]);
                            let mut out = [0u8; W * H * 3];
                            for (k, px) in out.iter_mut().enumerate() {
                                *px = (f32::from(a[k]) * (1.0 - frac) + f32::from(b[k]) * frac).round() as u8;
                            }
                            out
                        } else {
                            frames[idx]
                        };
                        return Some(frame);
                    }
                    self.volume = None;
                    self.kick_pending = true;
                }
            } else {
                self.volume = None;
                self.kick_pending = true;
            }
        }
        if let Some(clip) = &self.clip {
            let elapsed = now.saturating_duration_since(clip.started);
            if elapsed < clip.total {
                let mut t = elapsed;
                let mut frame = clip.frames.last().map_or([0u8; W * H * 3], |(f, _)| *f);
                for (f, d) in clip.frames.iter() {
                    if t < *d {
                        frame = *f;
                        break;
                    }
                    t -= *d;
                }
                return Some(frame);
            }
            self.clip = None;
            self.kick_pending = true;
        }
        None
    }

    /// Часы снова рисует Алиса: её кадр не трогаем.
    pub(super) fn forget(&mut self) {
        self.eq_visible = false;
        self.portrait = None;
        self.shown = None;
    }

    pub(super) fn clear(&mut self) {
        self.portrait = None;
        self.volume = None;
        self.clip = None;
        self.kick_pending = false;
        if self.shown.is_some() {
            self.writes = 0;
            self.write([0; W * H * 3]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_screen(dir: &Path) -> Screen {
        let fb = dir.join("fb1");
        fs::write(&fb, [9; W * H * 3]).unwrap();
        for (attr, value) in [("name", "YNDX LED screen\n"), ("virtual_size", "21,12\n"), ("stride", "63\n")] {
            fs::write(dir.join(attr), value).unwrap();
        }
        let mut screen = Screen::open("station3", dir, &fb).unwrap();
        screen.screen_dir = dir.join("patterns");
        screen
    }

    #[test]
    fn face_returns_to_the_current_clock() {
        use crate::led::Mode;
        let dir = std::env::temp_dir().join(format!("station3-{}", crate::settings::rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let mut screen = test_screen(&dir);
        let now = Instant::now();
        let digits = super::super::clock_digits_mask(12, 34);
        screen.clock(&digits, false, 80);
        let clock = screen.shown;
        let e = Expression::Mode(Mode::Listening);
        screen.show_face(e, now, 80);
        screen.show_face(e, now + Duration::from_secs(1), 80);
        assert_ne!(screen.shown, clock);
        assert!(screen.shown.unwrap().iter().all(|&v| v <= 80));
        screen.finish_face(now + Duration::from_secs(2));
        screen.clock(&digits, false, 80);
        assert!(screen.face_active());
        screen.finish_face(now + Duration::from_secs(3));
        screen.clock(&digits, false, 80);
        assert!(!screen.face_active());
        assert_eq!(screen.shown, clock);
        assert!(!screen.kick_pending);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_mood_is_distinct_and_moves() {
        let mut frames = std::collections::HashSet::new();
        for mood in crate::led_face::Mood::ALL {
            let e = Expression::Mood(mood);
            let first = face::render(e, 1.1, 1.0, 255);
            assert!(first.iter().any(|&v| v > 0));
            assert!(frames.insert(first));
            assert!((1..50).any(|n| face::render(e, n as f64 / 25.0, 1.0, 255) != first));
        }
    }

    #[test]
    fn volume_interrupts_face_without_blending() {
        let dir = std::env::temp_dir().join(format!("station3-{}", crate::settings::rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let mut screen = test_screen(&dir);
        screen.show_face(Expression::Mood(crate::led_face::Mood::Happy), Instant::now(), 100);
        screen.volume_frames = Some(Arc::new((0..500).map(|i| [i as u8; W * H * 3]).collect()));
        screen.show_volume(4.0, true);
        let frame = screen.overlay(Instant::now()).unwrap();
        screen.show_pixels(frame);
        assert_eq!(screen.shown, Some([199; W * H * 3]));
        assert!(!screen.face_active());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn draws_time_across_the_whole_screen() {
        let rows: Vec<String> = picture(&super::super::clock_digits_mask(12, 34), Separator::Colon, true)
            .iter()
            .map(|r| r.iter().map(|on| if *on { '#' } else { '.' }).collect())
            .collect();
        assert_eq!(
            rows,
            [
                "....................#",
                "...#.####...####.#..#",
                "...#....#......#.#..#",
                "...#....#.#....#.#..#",
                "...#....#......#.#..#",
                "...#.####...####.####",
                "...#.#.........#....#",
                "...#.#....#....#....#",
                "...#.#.........#....#",
                "...#.####...####....#",
                ".....................",
                ".....................",
            ]
        );
    }

    #[test]
    fn draws_chapter_with_diagonal_slash() {
        let (digits, has_sep) = crate::led_midi::chapter_digits_mask(2, 16, true);
        assert!(has_sep);
        let mask = picture(&digits, Separator::Slash, false);
        assert!(mask[TOP + 1][11]);
        assert!(mask[TOP + 4][10]);
        assert!(mask[TOP + 7][9]);
        // Первый разряд пустой, двоеточие не нарисовано.
        assert!(!mask[TOP][0]);
        assert!(!mask[TOP + 2][COLON]);
    }

    #[test]
    fn validates_the_screen_and_writes_whole_frames() {
        let dir = std::env::temp_dir().join(format!("station3-{}", crate::settings::rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let fb = dir.join("fb1");
        fs::write(&fb, [9; W * H * 3]).unwrap();
        for (attr, value) in [("name", "YNDX LED screen\n"), ("virtual_size", "21,12\n"), ("stride", "84\n")] {
            fs::write(dir.join(attr), value).unwrap();
        }
        assert!(Screen::open("station3", &dir, &fb).is_none());
        fs::write(dir.join("stride"), "63\n").unwrap();
        assert!(Screen::open("station2", &dir, &fb).is_none());
        let mut screen = Screen::open("station3", &dir, &fb).unwrap();
        screen.clock(&super::super::clock_digits_mask(0, 0), false, 40);
        let shown = fs::read(&fb).unwrap();
        assert_eq!(shown.len(), W * H * 3);
        assert_eq!(shown[..W * 3], [0; W * 3]);
        assert_eq!(shown[W * 3..W * 3 + 15], [40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 0, 0, 0]);
        // после Алисы её кадр остаётся на месте
        fs::write(&fb, [7; W * H * 3]).unwrap();
        screen.forget();
        screen.clear();
        assert_eq!(fs::read(&fb).unwrap(), [7; W * H * 3]);
        screen.clock(&super::super::clock_digits_mask(0, 0), false, 40);
        screen.clear();
        assert_eq!(fs::read(&fb).unwrap(), [0; W * H * 3]);
        assert_eq!(screen.errors, 0);
        drop(screen);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn volume_follows_level_and_lingers_while_touching() {
        let dir = std::env::temp_dir().join(format!("station3-{}", crate::settings::rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let mut screen = test_screen(&dir);
        screen.volume_frames = Some(Arc::new((0..500).map(|i| [i as u8; W * H * 3]).collect()));
        // палец ведёт шкалу: 40 % — чёткий кадр 199
        screen.show_volume(4.0, true);
        let t0 = Instant::now();
        assert_eq!(screen.overlay(t0), Some([199; W * H * 3]));
        // 46 % = кадр 229: прокрутка идёт через промежуточные кадры, а не прыжком
        screen.show_volume(4.62, true);
        let mid = screen.overlay(t0 + Duration::from_millis(50)).unwrap();
        let mid_level = mid[0];
        assert!((199..229).contains(&mid_level), "промежуточный кадр {mid_level}");
        assert_eq!(screen.overlay(t0 + Duration::from_secs(2)), Some([229; W * H * 3]));
        // пока палец на кольце, шкала не гаснет даже спустя срок
        let later = t0 + Duration::from_secs(4);
        assert!(screen.overlay(later).is_some());
        assert!(screen.animating());
        // отпустил — гаснет через VOLUME_LINGER и просит пинок драйверу
        screen.release_volume();
        let after = Instant::now() + VOLUME_LINGER + Duration::from_millis(50);
        assert_eq!(screen.overlay(after), None);
        assert!(screen.kick_pending);
        assert!(!screen.animating());
        drop(screen);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn volume_frame_lands_on_crisp_numbers() {
        assert_eq!(volume_frame(0.0), 0.0);
        for pct in (10..100).step_by(10) {
            assert_eq!(volume_frame(pct as f32), pct as f32 * 5.0 - 1.0);
        }
        assert_eq!(volume_frame(100.0), 499.0);
        assert_eq!(volume_frame(46.0), 229.0);
    }

    #[test]
    fn same_level_does_not_rearm_volume_and_clip_ends_with_kick() {
        let dir = std::env::temp_dir().join(format!("station3-{}", crate::settings::rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let mut screen = test_screen(&dir);
        screen.volume_frames = Some(Arc::new(vec![[5; W * H * 3]; 500]));
        screen.show_volume(3.0, false);
        let deadline = Instant::now() + VOLUME_LINGER;
        // тот же уровень не продлевает показ
        screen.show_volume(3.0, false);
        assert_eq!(screen.overlay(deadline + Duration::from_millis(10)), None);
        // анимация Pause.led из файла: два кадра по 30 мс
        fs::create_dir_all(dir.join("patterns/media")).unwrap();
        let mut led = String::new();
        for _ in 0..2 {
            led.push_str(&vec!["112233"; W * H].join(" "));
            led.push_str(" 30 ");
        }
        fs::write(dir.join("patterns/media/Pause.led"), led).unwrap();
        assert!(screen.play("pause"));
        assert!(screen.overlay(Instant::now()).is_some());
        assert_eq!(screen.overlay(Instant::now() + Duration::from_millis(100)), None);
        assert!(screen.kick_pending);
        drop(screen);
        fs::remove_dir_all(dir).unwrap();
    }
}
