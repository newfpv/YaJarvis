//! Сброс пароля веб-настроек кнопками колонки — если пароль забыли.
//! Последовательность: «громче», «тише» поочерёдно 8 раз подряд (+ − + − + − + −), между нажатиями
//! не дольше 1,5 с. Случайно так не нажать, а громкость в итоге остаётся прежней.
//! Во время вызова кнопка паузы принадлежит звонку. Переключатель микрофона остаётся общим.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[cfg(not(target_os = "linux"))]
use std::{
    io::Read,
    sync::mpsc::{SyncSender, sync_channel},
};

const KEY_MUTE: u16 = 113;
const KEY_VOLUME_DOWN: u16 = 114;
const KEY_VOLUME_UP: u16 = 115;
const KEY_PLAYPAUSE: u16 = 164;
const KEY_NEXTSONG: u16 = 163;
const KEY_PREVIOUSSONG: u16 = 165;
const KEY_PLAYCD: u16 = 200;
const KEY_PAUSECD: u16 = 201;
const KEY_MICMUTE: u16 = 248;
const KEY_ACTION: u16 = 582;
/// Кнопка «подсветка» Станции 3 (Orion): канал 9 сенсорной панели.
const KEY_SCREENSAVER: u16 = 581;
const RESET_PRESSES: usize = 8;
const WIFI_SETUP_PRESSES: usize = 5;
const WIFI_SETUP_WINDOW: Duration = Duration::from_secs(3);
/// Смах пальцем по сенсорным кнопкам сверху (как у Алисы): «−» → (Алиса) → «+» — следующий трек,
/// обратно — предыдущий. Следующую кнопку палец задевает, пока держит прошлую или сразу после.
/// Длинное окно оставляем для многократного тапа и окончания смаха.
const VOLUME_GAP: Duration = Duration::from_millis(105);
const SWIPE_GAP: Duration = Duration::from_millis(300);
/// Весь смах укладывается в это время.
const SWIPE_MAX: Duration = Duration::from_millis(1200);
/// Кнопку громкости держат дольше — это не смах, а обычное нажатие.
const HOLD_FIRE: Duration = Duration::from_millis(225);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ButtonAction {
    VolumeUp,
    VolumeDown,
    MuteToggle,
    /// Absolute state from EV_SW. A key press may be emitted for the same gesture.
    MicSwitch(bool),
    PlayPause,
    BluetoothPair,
    PasswordReset,
    WifiSetup,
    NextTrack,
    PrevTrack,
    /// Двойное касание «Алисы» — Джарвис слушает без слова активации.
    Listen,
    /// Шкала громкости Orion: палец ведёт — шкала идёт за ним (без догоняющего сглаживания).
    RingScrub { offset: f64, fresh: bool, apply: bool },
    /// Палец отпустил кольцо: шкала громкости гаснет через секунду.
    RingScrubEnd,
    /// Кнопка подсветки Станции 3 (Orion): задняя подсветка вкл/выкл.
    Backlight,
}

/// Палец идёт по кнопкам: что задел и что ещё держит.
struct Slide {
    keys: Vec<u16>,
    down: Vec<u16>,
    start: Instant,
    last_change: Instant,
    /// Действие первой кнопки уже отдали (долгое нажатие) — дальше это не смах.
    fired: bool,
    /// Смах распознан — дальше только ждём, пока палец отпустит кнопки.
    done: bool,
    /// Площадки, задетые одновременно (один опрос датчика): откуда идёт палец — их середина.
    group: (i32, i32),
    last_press: Instant,
    /// Сколько раз подряд коснулись одной площадки «Алиса» (двойное, тройное касание).
    taps: u8,
    /// Действие первой площадки отдано сразу при касании; окажется смахом или двойным
    /// касанием — откатываем его обратным действием.
    tapped: bool,
}

/// Отложить касание «Алисы» до ясности (звонит будильник: одно касание — выключить,
/// двойное — отложить, их нельзя путать). Обычно же действие отдаём сразу при касании.
static DEFER_ACTION_TAP: std::sync::OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = std::sync::OnceLock::new();

pub fn set_defer_action_tap(f: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = DEFER_ACTION_TAP.set(Box::new(f));
}

fn defer_action_tap() -> bool {
    DEFER_ACTION_TAP.get().is_some_and(|f| f())
}

/// Обратное действие: им откатываем уже отданное касание, когда это оказался смах.
fn undo_of(code: u16) -> ButtonAction {
    match code {
        KEY_VOLUME_UP => ButtonAction::VolumeDown,
        KEY_VOLUME_DOWN => ButtonAction::VolumeUp,
        _ => ButtonAction::PlayPause,
    }
}

/// Касания в пределах одного опроса сенсора (~50 мс шаг) считаем одновременными.
const SAME_SAMPLE: Duration = Duration::from_millis(25);

#[derive(Default)]
pub struct ButtonResolver {
    seq: Seq,
    hold_down: Option<(u16, Instant)>,
    pair_fired: bool,
    mute_taps: VecDeque<Instant>,
    slide: Option<Slide>,
}

/// Место сенсорной площадки сверху слева направо: «−», «Алиса», «+».
fn pad_index(code: u16) -> Option<i32> {
    match code {
        KEY_VOLUME_DOWN => Some(0),
        KEY_ACTION => Some(1),
        KEY_VOLUME_UP => Some(2),
        _ => None,
    }
}

/// Действие короткого касания одной площадки.
fn tap_of(code: u16) -> ButtonAction {
    match code {
        KEY_VOLUME_UP => ButtonAction::VolumeUp,
        KEY_VOLUME_DOWN => ButtonAction::VolumeDown,
        _ => ButtonAction::PlayPause,
    }
}

/// Короткое касание с учётом повторов: «Алиса» один раз — пауза, два и больше — слушать
/// (mute микрофона — своя кнопка на колонке).
fn taps_of(code: u16, taps: u8) -> ButtonAction {
    match (code, taps) {
        (KEY_ACTION, t) if t >= 2 => ButtonAction::Listen,
        _ => tap_of(code),
    }
}

/// Кнопку «Алиса» держат 2 с — Bluetooth-пейринг.
const PAIR_HOLD: Duration = Duration::from_secs(2);

impl Slide {
    fn tap_gap(&self) -> Duration {
        if self.keys[0] == KEY_ACTION || self.keys.len() > 1 { SWIPE_GAP } else { VOLUME_GAP }
    }
}

impl ButtonResolver {
    /// Когда разбору нужно проснуться без новых событий (дождаться, смах это или нажатие).
    pub fn next_deadline(&self) -> Option<Instant> {
        let slide = self.slide.as_ref()?;
        if slide.fired && slide.keys[0] != KEY_ACTION && !slide.down.is_empty() {
            return Some(slide.last_press + Duration::from_millis(350));
        }
        if slide.done && slide.down.is_empty() {
            return Some(slide.last_change + SWIPE_GAP);
        }
        if slide.done || slide.fired {
            return Some(slide.start + Duration::from_secs(3));
        }
        if !slide.down.is_empty() {
            let hold = if slide.keys[0] == KEY_ACTION { PAIR_HOLD } else { HOLD_FIRE };
            return Some(slide.start + hold);
        }
        Some(slide.last_change + slide.tap_gap())
    }

    /// Время прошло: касание без продолжения — это громкость или пауза, долгое — сразу.
    pub fn tick(&mut self, now: Instant) -> Vec<ButtonAction> {
        let mut out = vec![];
        let Some(slide) = &mut self.slide else { return out };
        if slide.fired && slide.keys[0] != KEY_ACTION && !slide.down.is_empty() {
            if now.saturating_duration_since(slide.start) >= Duration::from_secs(8) {
                self.slide = None;
            } else if now.saturating_duration_since(slide.last_press) >= Duration::from_millis(350) {
                slide.last_press = now;
                out.push(tap_of(slide.keys[0]));
            }
            return out;
        }
        if slide.done || slide.fired {
            // после смаха палец ещё задевает площадки — их касания не громкость
            let settled = slide.down.is_empty()
                && (!slide.done || now.saturating_duration_since(slide.last_change) >= SWIPE_GAP);
            if settled || now.saturating_duration_since(slide.start) >= Duration::from_secs(3) {
                self.slide = None;
            }
            return out;
        }
        let first = slide.keys[0];
        if !slide.down.is_empty() {
            let held = now.saturating_duration_since(slide.start);
            if first == KEY_ACTION && held >= PAIR_HOLD {
                slide.fired = true;
                if std::mem::take(&mut slide.tapped) { out.push(undo_of(first)); }
                out.push(ButtonAction::BluetoothPair);
            } else if first != KEY_ACTION && held >= HOLD_FIRE {
                slide.fired = true;
                if std::mem::take(&mut slide.tapped) {
                    // первый шаг уже был при касании — повтор через 350 мс от него
                    slide.last_press = slide.start;
                } else {
                    slide.last_press = now;
                    out.push(tap_of(first));
                }
            }
            return out;
        }
        if now.saturating_duration_since(slide.last_change) >= slide.tap_gap() {
            if !slide.tapped { out.push(taps_of(first, slide.taps)); }
            self.slide = None;
        }
        out
    }

    /// Касание сенсорной площадки. Переход на соседнюю площадку — смах:
    /// вправо («−» → «Алиса» → «+») — следующий трек, влево — предыдущий.
    /// Палец часто задевает только две соседние площадки — этого достаточно (как у Алисы).
    fn slide_press(&mut self, code: u16, now: Instant, out: &mut Vec<ButtonAction>) {
        if let Some(slide) = &mut self.slide {
            let prev = *slide.keys.last().unwrap();
            let idx = pad_index(code).unwrap_or(0);
            if code == KEY_ACTION && slide.keys == [KEY_ACTION] && !slide.done && !slide.fired
                && slide.down.is_empty() && now.saturating_duration_since(slide.last_change) <= SWIPE_GAP
            {
                // ещё одно касание «Алисы» — двойное или тройное
                slide.taps = slide.taps.saturating_add(1);
                slide.down.push(code);
                slide.start = now;
                slide.last_change = now;
                slide.last_press = now;
                if std::mem::take(&mut slide.tapped) {
                    // пауза от первого касания уже сработала: вернуть и сразу слушать
                    out.push(ButtonAction::PlayPause);
                    out.push(ButtonAction::Listen);
                    slide.done = true;
                }
                return;
            }
            if !slide.done && !slide.fired && !slide.keys.contains(&code)
                && now.saturating_duration_since(slide.last_press) < SAME_SAMPLE
            {
                // палец лёг сразу на две площадки — направление решит следующая
                slide.keys.push(code);
                slide.down.push(code);
                slide.group = (slide.group.0 + idx, slide.group.1 + 1);
                slide.last_change = now;
                return;
            }
            let fresh = !slide.done && !slide.fired && prev != code
                && (!slide.down.is_empty() || now.saturating_duration_since(slide.last_change) <= slide.tap_gap())
                && now.saturating_duration_since(slide.start) <= SWIPE_MAX;
            if fresh {
                slide.keys.push(code);
                slide.down.push(code);
                slide.last_change = now;
                // сравниваем с серединой прошлой группы касаний (×2, чтобы остаться в целых)
                let (sum, n) = slide.group;
                let step = 2 * idx * n - 2 * sum;
                slide.group = (idx, 1);
                slide.last_press = now;
                if step == 0 {
                    return;
                }
                if std::mem::take(&mut slide.tapped) { out.push(undo_of(slide.keys[0])); }
                out.push(if step > 0 { ButtonAction::NextTrack } else { ButtonAction::PrevTrack });
                slide.done = true;
                log::info!(
                    "кнопки: смах {:?} за {} мс",
                    slide.keys,
                    now.saturating_duration_since(slide.start).as_millis()
                );
                return;
            }
            let tail = slide.done && now.saturating_duration_since(slide.last_change) <= SWIPE_GAP;
            if (slide.done || slide.fired) && (!slide.down.is_empty() || tail) {
                if !slide.down.contains(&code) {
                    slide.down.push(code);
                }
                slide.last_change = now;
                return;
            }
            // прошлое касание закончилось — отдать его действие и начать заново
            out.extend(self.tick(now + SWIPE_MAX + SWIPE_GAP));
            self.slide = None;
        }
        let idx = pad_index(code).unwrap_or(0);
        // Как в прошивке Яндекса: громкость — после отпускания, если палец не ушёл на соседнюю
        // площадку (смах), иначе громкость прыгает и откатывается. Пауза «Алисы» — сразу при
        // касании: смах с неё редок, двойное касание её откатит.
        let tapped = code == KEY_ACTION && !defer_action_tap();
        if tapped { out.push(tap_of(code)); }
        self.slide = Some(Slide {
            keys: vec![code],
            down: vec![code],
            start: now,
            last_change: now,
            fired: false,
            done: false,
            group: (idx, 1),
            last_press: now,
            taps: 1,
            tapped,
        });
    }

    /// Отпустили площадку. true — событие съел разбор касаний.
    fn slide_release(&mut self, code: u16, now: Instant) -> bool {
        let Some(slide) = &mut self.slide else { return false };
        let Some(i) = slide.down.iter().position(|&k| k == code) else { return false };
        slide.down.remove(i);
        slide.last_change = now;
        if slide.fired && slide.down.is_empty() {
            self.slide = None;
        }
        true
    }

    pub fn handle(&mut self, code: u16, val: i32, now: Instant) -> Vec<ButtonAction> {
        let mut out = vec![];
        match val {
            1 => {
                match code {
                    KEY_VOLUME_UP | KEY_VOLUME_DOWN | KEY_ACTION => {
                        self.mute_taps.clear();
                        // действие сразу; смах его откатит (см. slide_press)
                        self.slide_press(code, now, &mut out);
                        if self.seq.press(code, now) {
                            out.push(ButtonAction::PasswordReset);
                        }
                    }
                    KEY_PLAYPAUSE => {
                        self.mute_taps.clear();
                        out.push(ButtonAction::PlayPause);
                    }
                    // Кнопки Bluetooth-наушников и колонок (AVRCP): bluez отдаёт их
                    // отдельными кодами, и колонка-пульт шлёт PLAY/PAUSE парой нажатие.
                    KEY_NEXTSONG => {
                        self.mute_taps.clear();
                        out.push(ButtonAction::NextTrack);
                    }
                    KEY_PREVIOUSSONG => {
                        self.mute_taps.clear();
                        out.push(ButtonAction::PrevTrack);
                    }
                    KEY_PLAYCD | KEY_PAUSECD => {
                        self.mute_taps.clear();
                        out.push(ButtonAction::PlayPause);
                    }
                    KEY_SCREENSAVER => out.push(ButtonAction::Backlight),
                    KEY_MUTE | KEY_MICMUTE => {
                        self.hold_down = Some((code, now));
                        self.pair_fired = false;
                    }
                    _ => {}
                }
            }
            2 => {
                if !self.pair_fired
                    && let Some((held, t0)) = self.hold_down
                    && held == code
                    && now.duration_since(t0) >= PAIR_HOLD
                {
                    self.pair_fired = true;
                    self.mute_taps.clear();
                    out.push(ButtonAction::BluetoothPair);
                }
            }
            0 => {
                if self.slide_release(code, now) {
                    return out;
                }
                if matches!(code, KEY_MUTE | KEY_MICMUTE)
                    && let Some((held, t0)) = self.hold_down.take()
                    && held == code
                    && !self.pair_fired
                {
                    if now.duration_since(t0) >= PAIR_HOLD {
                        self.mute_taps.clear();
                        out.push(ButtonAction::BluetoothPair);
                    } else {
                        while let Some(&front) = self.mute_taps.front() {
                            if now.saturating_duration_since(front) > WIFI_SETUP_WINDOW {
                                self.mute_taps.pop_front();
                            } else {
                                break;
                            }
                        }
                        self.mute_taps.push_back(now);
                        if self.mute_taps.len() >= WIFI_SETUP_PRESSES {
                            self.mute_taps.clear();
                            out.push(ButtonAction::WifiSetup);
                        } else {
                            out.push(ButtonAction::MuteToggle);
                        }
                    }
                }
            }
            _ => {}
        }
        out
    }
}

/// Сенсорное кольцо громкости Станции 3 (Orion, aw933xx) шлёт не клавиши, а
/// multitouch-события: ABS_MT_SLOT (47) — номер площадки 0..9, «ABS_MT_POSITION_X»
/// (53) — касание площадки 0/1, ABS_X (0) — положение пальца 0..999 по кольцу
/// (по часовой стрелке растёт, на 999→0 переходит через ноль).
/// Медленное скольжение — громкость: одна площадка кольца = 5 %, уровень ведётся
/// за пальцем; быстрый смах по трём и более площадкам подряд — следующий или
/// предыдущий трек, как у Алисы (свайп слева направо — следующий, справа налево — предыдущий).
#[derive(Default)]
pub struct RingTouch {
    slot: u16,
    pads: u16,
    start: Option<Instant>,
    done_at: Option<Instant>,
    pos: Option<i32>,
    total: i32,
    moved: i32,
    scrub: bool,
    /// Жест уже признан громкостью (не быстрым смахом): уровень можно вести за пальцем.
    confirmed: bool,
}

/// Кольцо громкости описанного вида есть только у Станции 3.
fn ring_model(id: &str) -> bool {
    id == "station3"
}

const RING_PADS: u16 = 10;
const RING_RANGE: i32 = 1000;
/// Быстрый смах на смену трека: не меньше трёх площадок и не дольше 0,7 с.
const RING_SWIPE_MIN: i32 = 300;
const RING_SWIPE_MAX: Duration = Duration::from_millis(700);
/// Драйвер присылает площадки быстрого смаха по одной с паузой ~0,15 с: не считаем
/// жест законченным сразу после отпускания первой площадки.
const RING_GAP: Duration = Duration::from_millis(250);
/// До этого времени шаги громкости копим: вдруг это быстрый смах на смену трека.
const RING_DECIDE: Duration = Duration::from_millis(500);

impl RingTouch {
    pub fn handle(&mut self, code: u16, val: i32, now: Instant) -> Vec<ButtonAction> {
        let mut out = vec![];
        match code {
            47 => {
                if (0..RING_PADS as i32).contains(&val) {
                    self.slot = val as u16;
                }
            }
            53 => {
                if self.slot >= RING_PADS {
                    return out;
                }
                let bit = 1u16 << self.slot;
                if val == 1 {
                    if self.pads == 0 {
                        let cont = self.start.is_some()
                            && self.done_at.is_some_and(|at| now.saturating_duration_since(at) <= RING_GAP);
                        if cont {
                            self.done_at = None;
                        } else {
                            let slot = self.slot;
                            *self = RingTouch { slot, start: Some(now), ..Default::default() };
                        }
                        // Палец на кольце: показать текущую отметку громкости.
                        out.push(ButtonAction::RingScrub { offset: 0.0, fresh: true, apply: false });
                    }
                    self.pads |= bit;
                } else if val == 0 {
                    if self.pads & bit == 0 {
                        return out;
                    }
                    self.pads &= !bit;
                    if self.pads == 0 {
                        self.done_at = Some(now);
                    }
                }
            }
            0 => {
                if self.start.is_none() && self.pads == 0 {
                    return out;
                }
                if self.start.is_none() {
                    self.start = Some(now);
                }
                let p = val.rem_euclid(RING_RANGE);
                let mut moved_now = false;
                if let Some(prev) = self.pos {
                    let d = ((p - prev + RING_RANGE / 2).rem_euclid(RING_RANGE)) - RING_RANGE / 2;
                    self.total += d;
                    self.moved += d.abs();
                    moved_now = d != 0;
                    let elapsed = now.saturating_duration_since(self.start.unwrap_or(now));
                    if !self.confirmed {
                        let ms = elapsed.as_millis() as i64;
                        // Медленное движение, смена направления или долгое касание —
                        // это громкость, а не быстрый смах на смену трека.
                        let slow = ms >= 80 && i64::from(self.moved) * 1000 < ms * 350;
                        let reversed = self.moved > self.total.abs() + 60;
                        if elapsed >= RING_DECIDE || slow || reversed {
                            self.confirmed = true;
                        }
                    }
                }
                if moved_now {
                    let fresh = !self.scrub;
                    self.scrub = true;
                    out.push(ButtonAction::RingScrub {
                        offset: self.total as f64 / 200.0,
                        fresh,
                        apply: self.confirmed,
                    });
                }
                self.pos = Some(p);
            }
            _ => {}
        }
        out
    }

    /// Ждём паузу между площадками: если она затянулась, жест завершён.
    pub fn tick(&mut self, now: Instant) -> Vec<ButtonAction> {
        let mut out = vec![];
        if self.start.is_none() || self.pads != 0 {
            return out;
        }
        let Some(done) = self.done_at else { return out };
        if now.saturating_duration_since(done) < RING_GAP {
            return out;
        }
        self.finish(done, &mut out);
        out
    }

    fn finish(&mut self, end: Instant, out: &mut Vec<ButtonAction>) {
        let start = self.start.unwrap_or(end);
        let dur = end.saturating_duration_since(start);
        let net = self.total;
        let swipe = dur <= RING_SWIPE_MAX && net.abs() >= RING_SWIPE_MIN && net.abs() * 10 >= self.moved * 8 && !self.confirmed;
        if swipe {
            log::info!("кнопки: смах net={net} moved={} dur={} мс", self.moved, dur.as_millis());
            if self.scrub {
                // Вернуть уровень, который был до смаха: громкость велась за пальцем.
                out.push(ButtonAction::RingScrub { offset: 0.0, fresh: false, apply: true });
            }
            out.push(if net > 0 { ButtonAction::PrevTrack } else { ButtonAction::NextTrack });
        } else if self.scrub {
            // Любое движение по кольцу — громкость: одна площадка = 5 % (оборот = 50 %).
            out.push(ButtonAction::RingScrub {
                offset: net as f64 / 200.0,
                fresh: false,
                apply: true,
            });
        }
        out.push(ButtonAction::RingScrubEnd);
        let slot = self.slot;
        *self = RingTouch { slot, ..Default::default() };
    }
}

/// Распознавание последовательности сброса по нажатиям.
#[derive(Default)]
pub struct Seq {
    keys: Vec<u16>,
    last: Option<Instant>,
}

impl Seq {
    /// Нажатие в момент now; true — набрана последовательность сброса.
    pub fn press(&mut self, k: u16, now: Instant) -> bool {
        if k != KEY_VOLUME_UP && k != KEY_VOLUME_DOWN {
            self.keys.clear();
            return false;
        }
        if self.last.is_none_or(|t| now.duration_since(t) > Duration::from_millis(1500)) || self.keys.last() == Some(&k) {
            self.keys.clear();
        }
        self.last = Some(now);
        if self.keys.is_empty() && k != KEY_VOLUME_UP {
            return false; // начинается с «громче»
        }
        self.keys.push(k);
        if self.keys.len() >= RESET_PRESSES {
            self.keys.clear();
            return true;
        }
        false
    }
}

/// Следить за кнопками устройств ввода в одном потоке; on_reset — набрана последовательность сброса.
pub fn watch(on_reset: impl Fn() + Send + 'static) {
    watch_actions(move |act| {
        if act == ButtonAction::PasswordReset {
            on_reset();
        }
    });
}

#[cfg(any(target_os = "linux", test))]
const SW_MUTE_DEVICE: u16 = 0x0e;

#[cfg(any(target_os = "linux", test))]
fn has_bit(bits: &[u8], code: u16) -> bool {
    bits.get((code / 8) as usize).is_some_and(|b| b & (1 << (code % 8)) != 0)
}

// Lite's gpio-keys-filter exposes the *level* of the hardware latch as EV_KEY.
// Only use a key as a latch if the device tree explicitly identifies it as such.
// A momentary KEY_MUTE must keep its short press and Bluetooth hold gestures.
#[cfg(any(target_os = "linux", test))]
fn latched_mute_key(node: &std::path::Path) -> Option<u16> {
    std::fs::read_dir(node).ok()?.flatten().find_map(|button| {
        let label = std::fs::read_to_string(button.path().join("label")).ok()?;
        if !matches!(label.trim_end_matches('\0'), "btn_mute_state" | "mic_mute_state" | "mute_state") {
            return None;
        }
        let cell = std::fs::read(button.path().join("linux,code")).ok()?;
        let code = u16::try_from(u32::from_be_bytes(cell.try_into().ok()?)).ok()?;
        matches!(code, KEY_MUTE | KEY_MICMUTE).then_some(code)
    })
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MicLatch {
    Switch,
    Key(u16),
}

#[cfg(any(target_os = "linux", test))]
impl MicLatch {
    fn matches_event(self, typ: u16, code: u16) -> bool {
        match self {
            Self::Switch => typ == 5 && code == SW_MUTE_DEVICE,
            Self::Key(key) => typ == 1 && code == key,
        }
    }

    #[cfg(target_os = "linux")]
    fn detect(fd: std::os::fd::RawFd, path: &std::path::Path) -> Option<Self> {
        // Midi also has a momentary KEY_MUTE. Its EV_SW is authoritative.
        if input_bit(fd, 0x25, SW_MUTE_DEVICE) == Some(true) {
            return Some(Self::Switch);
        }
        let node = std::path::Path::new("/sys/class/input").join(path.file_name()?).join("device/device/of_node");
        let code = latched_mute_key(&node)?;
        input_bit(fd, 0x21, code)?.then_some(Self::Key(code))
    }

    #[cfg(target_os = "linux")]
    fn read(self, fd: std::os::fd::RawFd) -> Option<bool> {
        match self {
            Self::Switch => input_bit(fd, 0x1b, SW_MUTE_DEVICE), // EVIOCGSW
            Self::Key(code) => input_bit(fd, 0x18, code), // EVIOCGKEY
        }
    }
}

#[cfg(target_os = "linux")]
fn input_bit(fd: std::os::fd::RawFd, nr: u32, code: u16) -> Option<bool> {
    let mut bits = [0u8; 32];
    let req = (2u32 << 30) | ((bits.len() as u32) << 16) | ((b'E' as u32) << 8) | nr;
    // SAFETY: fd stays open for this call and the ioctl size matches the output buffer.
    let rc = unsafe { libc::ioctl(fd, req as _, bits.as_mut_ptr()) };
    (rc >= 0).then(|| has_bit(&bits, code))
}

pub fn mic_switch() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        for dev in std::fs::read_dir("/dev/input").ok()?.flatten() {
            if dev.file_name().to_string_lossy().starts_with("event")
                && let Ok(f) = std::fs::File::open(dev.path())
                && let Some(latch) = MicLatch::detect(f.as_raw_fd(), &dev.path())
                && let Some(muted) = latch.read(f.as_raw_fd())
            {
                return Some(muted);
            }
        }
    }
    None
}

pub fn mute_after_press(hardware: Option<bool>, current: bool) -> bool {
    hardware.unwrap_or(!current)
}

/// On Midi the kernel can reset SW_MUTE_DEVICE to zero on a cold boot.
/// A saved denial wins until a real switch transition or explicit unmute.
pub fn boot_muted(model: &str, hardware: Option<bool>, saved: bool) -> bool {
    hardware.unwrap_or(saved) || (saved && matches!(model, "midi" | "mini1" | "mini2"))
}

pub fn persist_mic_muted(data_dir: &std::path::Path, hardware: Option<bool>, muted: bool) {
    let model = crate::hardware::station_model().id;
    if hardware.is_none() || matches!(model, "midi" | "mini1" | "mini2") {
        // An explicit switch or API command supersedes any automatic cut.
        let _ = std::fs::remove_file(data_dir.join("mic-adc-cut"));
        let value = if muted { b"1" } else { b"0" };
        if let Err(e) = crate::settings::write_atomic(&data_dir.join("mic-muted"), value, 0o600) {
            log::warn!("Не удалось сохранить состояние микрофона: {e}");
        }
    }
}

/// Сохранённый запрет микрофона при запуске. `mic-adc-cut` значит, что его поставила не команда,
/// а пропавший звук в режиме без Алисы. Рядом с Алисой за звуком никто не следит и снять запрет некому,
/// а сама кнопка на Мини и так отключает вход, поэтому такой запрет не переносим (#444, #377).
pub fn saved_mute(data_dir: &std::path::Path, hardware: Option<bool>) -> bool {
    let (flag, cut) = (data_dir.join("mic-muted"), data_dir.join("mic-adc-cut"));
    if cut.is_file() && hardware != Some(true) && !data_dir.join("no-alice").exists() {
        for file in [&flag, &cut] {
            let _ = std::fs::remove_file(file);
        }
        log::info!("Микрофон: запрет остался от режима без Алисы, снимаю");
        return false;
    }
    std::fs::read(flag).is_ok_and(|v| v == b"1")
}

#[test]
fn automatic_cut_does_not_outlive_the_mode_without_alice() {
    let dir = std::env::temp_dir().join(format!("jarvis-adc-cut-{}", crate::settings::rand_hex(6)));
    std::fs::create_dir_all(&dir).unwrap();
    let (flag, cut) = (dir.join("mic-muted"), dir.join("mic-adc-cut"));
    let set = |f: &std::path::Path| std::fs::write(f, b"1").unwrap();
    // Без Алисы запрет держится, пока звук не вернётся.
    set(&flag);
    set(&cut);
    std::fs::write(dir.join("no-alice"), b"").unwrap();
    assert!(saved_mute(&dir, None));
    assert!(flag.exists() && cut.exists());
    // Рядом с Алисой снять его некому: кнопка на Мини не шлёт событий.
    std::fs::remove_file(dir.join("no-alice")).unwrap();
    assert!(!saved_mute(&dir, None));
    assert!(!flag.exists() && !cut.exists());
    // Запрет командой или переключателем остаётся.
    set(&flag);
    assert!(saved_mute(&dir, None));
    set(&cut);
    assert!(saved_mute(&dir, Some(true)));
    assert!(flag.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reset_switch_does_not_override_privacy_on_boot() {
    for id in ["midi", "mini1", "mini2"] {
        assert!(boot_muted(id, Some(false), true));
        assert!(boot_muted(id, Some(true), false));
        assert!(!boot_muted(id, Some(false), false));
    }
    assert!(!boot_muted("lite", Some(false), true));
}

/// Some Mini boards cut ADC data electrically with no evdev transition.
/// Require a real loss of *all* raw channels, not a low volume or the VQE
/// output. A saved mute must never clear just because the board restarted.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub struct CaptureLatch {
    flat: bool,
    live: u8,
}

#[cfg(any(target_os = "linux", test))]
impl CaptureLatch {
    pub fn restore_cut(&mut self) { self.flat = true; }
    pub fn observe(&mut self, flat_ms: u64, muted: bool) -> Option<bool> {
        if flat_ms >= 250 {
            self.live = 0;
            if muted { return None; }
            self.flat = true;
            return Some(true);
        }
        if !self.flat || flat_ms != 0 { self.live = 0; return None; }
        self.live += 1;
        if self.live < 2 { return None; }
        self.flat = false;
        muted.then_some(false)
    }
}

#[test]
fn hardware_cut_needs_a_full_off_on_transition() {
    let mut latch = CaptureLatch::default();
    assert_eq!(latch.observe(0, true), None);
    assert_eq!(latch.observe(6000, true), None);
    assert_eq!(latch.observe(0, true), None);
    assert_eq!(latch.observe(0, true), None);
    assert_eq!(latch.observe(160, false), None);
    assert_eq!(latch.observe(272, false), Some(true));
    assert_eq!(latch.observe(5000, true), None);
    assert_eq!(latch.observe(0, true), None);
    assert_eq!(latch.observe(0, true), Some(false));
}

static MEDIA_GRABBED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn media_grabbed() -> bool {
    MEDIA_GRABBED.load(std::sync::atomic::Ordering::Acquire)
}

/// Следить за аппаратными кнопками (сброс пароля, громкость, mute, play/pause, Bluetooth-пейринг >= 2 с).
pub fn watch_actions(on_action: impl Fn(ButtonAction) + Send + 'static) {
    let devs: Vec<_> = std::fs::read_dir("/dev/input")
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("event"))).collect())
        .unwrap_or_default();
    // Пусто не выходим: Bluetooth-пульт появляется узлом позже, поток должен дождаться его.
    watch_inner(devs, Box::new(on_action));
}

#[cfg(target_os = "linux")]
fn watch_inner(devs: Vec<std::path::PathBuf>, on_action: Box<dyn Fn(ButtonAction) + Send + 'static>) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

    const fn eviocgbit_key(len: usize) -> u32 {
        (2 << 30) | ((len as u32) << 16) | ((b'E' as u32) << 8) | 0x21
    }
    // Действия выполняет отдельный поток: разбор касаний не ждёт громкость, музыку и звук
    // щелчка, иначе следующие касания приходят с опозданием и смах путается с нажатиями
    // (у Алисы тоже: распознаватель кнопок отдельно от исполнения).
    let (act_tx, act_rx) = std::sync::mpsc::channel::<ButtonAction>();
    if std::thread::Builder::new()
        .name("button-actions".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            for act in act_rx {
                on_action(act);
            }
        })
        .is_err()
    {
        return;
    }
    let on_action = move |act: ButtonAction| {
        let _ = act_tx.send(act);
    };

    let mut fds: Vec<OwnedFd> = Vec::new();
    let mut latches = Vec::new();
    let mut media=Vec::new();
    // Пути открытых узлов: пульт колонки появляется после подключения, сверяемся по ним.
    let mut opened: Vec<std::path::PathBuf> = Vec::new();
    let req = eviocgbit_key(96);
    for d in devs {
        let Ok(cpath) = CString::new(d.as_os_str().as_bytes()) else { continue };
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            continue;
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut bits = [0u8; 96];
        let rc = unsafe { libc::ioctl(owned.as_raw_fd(), req as _, bits.as_mut_ptr()) };
        let switch = MicLatch::detect(fd, &d);
        if let Some(muted) = switch.and_then(|latch| latch.read(fd)) {
            // The initial zero on resettable boards is not a button press.
            if muted || !matches!(crate::hardware::station_model().id, "midi" | "mini1" | "mini2") {
                on_action(ButtonAction::MicSwitch(muted));
            }
        }
        if rc < 0 || switch.is_some()
            || has_bit(&bits, KEY_VOLUME_DOWN)
            || has_bit(&bits, KEY_VOLUME_UP)
            || has_bit(&bits, KEY_MUTE)
            || has_bit(&bits, KEY_MICMUTE)
            || has_bit(&bits, KEY_PLAYPAUSE)
            || has_bit(&bits, KEY_NEXTSONG)
            || has_bit(&bits, KEY_PREVIOUSSONG)
            || has_bit(&bits, KEY_PAUSECD)
            || has_bit(&bits, KEY_ACTION)
            || has_bit(&bits, KEY_SCREENSAVER)
        {
            // Only a dedicated media pad. Never take exclusive access to a mic switch.
            if rc>=0 && switch.is_none() && !has_bit(&bits,KEY_MUTE) && !has_bit(&bits,KEY_MICMUTE)
                && (has_bit(&bits,KEY_ACTION)||has_bit(&bits,KEY_PLAYPAUSE)){
                media.push(fd);
            }
            latches.push(switch);
            opened.push(d);
            fds.push(owned);
        }
    }
    std::thread::Builder::new()
        .name("buttons".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let size = 2 * std::mem::size_of::<std::ffi::c_long>() + 8;
            let mut buf = vec![0u8; size * 16];
            let mut pfds: Vec<libc::pollfd> = fds
                .iter()
                .map(|f| libc::pollfd {
                    fd: f.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            let mut resolver = ButtonResolver::default();
            // Другие сенсоры (Мини 1, Станция 2) шлют те же коды осей с другим смыслом.
            let has_ring = ring_model(crate::hardware::station_model().id);
            let mut ring = RingTouch::default();
            let mut exclusive=false;
            let mut grabbed=Vec::new();
            let mut last_call_tap=None::<Instant>;
            let mut next_scan = Instant::now();
            loop {
                if pfds.is_empty() {
                    // Нет ни одной панели (например, колонка отключилась): спать и ждать пульта.
                    std::thread::sleep(Duration::from_millis(500));
                }
                if Instant::now() >= next_scan {
                    next_scan = Instant::now() + Duration::from_secs(3);
                    if let Ok(rd) = std::fs::read_dir("/dev/input") {
                        for ent in rd.flatten() {
                            let p = ent.path();
                            if !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("event")) {
                                continue;
                            }
                            if opened.iter().any(|k| *k == p) {
                                continue;
                            }
                            let Ok(cpath) = CString::new(p.as_os_str().as_bytes()) else { continue };
                            let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
                            if fd < 0 {
                                continue;
                            }
                            let owned = unsafe { OwnedFd::from_raw_fd(fd) };
                            let mut bits = [0u8; 96];
                            let rc = unsafe { libc::ioctl(owned.as_raw_fd(), req as _, bits.as_mut_ptr()) };
                            // Только пульты: следующий/предыдущий, playpause или play/pause-CD.
                            let remote = rc >= 0 && (has_bit(&bits, KEY_NEXTSONG)
                                || has_bit(&bits, KEY_PREVIOUSSONG)
                                || has_bit(&bits, KEY_PLAYPAUSE)
                                || has_bit(&bits, KEY_PLAYCD)
                                || has_bit(&bits, KEY_PAUSECD));
                            if !remote {
                                continue;
                            }
                            if !has_bit(&bits, KEY_MUTE) && !has_bit(&bits, KEY_MICMUTE)
                                && (has_bit(&bits, KEY_ACTION) || has_bit(&bits, KEY_PLAYPAUSE)
                                    || has_bit(&bits, KEY_PLAYCD) || has_bit(&bits, KEY_PAUSECD))
                            {
                                media.push(fd);
                            }
                            log::info!("кнопки: добавлен пульт {:?}", p.file_name().unwrap_or_default());
                            latches.push(None);
                            opened.push(p);
                            fds.push(owned);
                            pfds.push(libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
                        }
                    }
                }
                let in_call=crate::multiroom::house::in_call();
                let want_grab=in_call || crate::multiroom::follower_active();
                if exclusive!=want_grab {
                    const EVIOCGRAB: u32=0x40044590;
                    if want_grab {
                        for &fd in &media {
                            if pfds.iter().any(|p|p.fd==fd) && unsafe{libc::ioctl(fd,EVIOCGRAB as _,1)}==0 {
                                grabbed.push(fd);
                            }
                        }
                        MEDIA_GRABBED.store(!grabbed.is_empty(), std::sync::atomic::Ordering::Release);
                        if in_call {
                            log::info!("Звонок: выделенных панелей управления {}",grabbed.len());
                        } else {
                            log::info!("Стереопара: перехват панели управления ведомой колонки ({})",grabbed.len());
                        }
                    } else {
                        for fd in grabbed.drain(..){unsafe{libc::ioctl(fd,EVIOCGRAB as _,0);}}
                        MEDIA_GRABBED.store(false, std::sync::atomic::Ordering::Release);
                    }
                    exclusive=want_grab;
                    resolver=ButtonResolver::default();
                }
                for p in &mut pfds {
                    p.revents = 0;
                }
                // ждём событие или момент, когда станет ясно: смах это или нажатие
                let timeout = resolver.next_deadline().map_or(-1, |at| {
                    at.saturating_duration_since(Instant::now()).as_millis().min(10_000) as i32 + 1
                });
                let timeout=if timeout<0 {120}else{timeout.min(120)};
                let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, timeout) };
                for act in resolver.tick(Instant::now()) {
                    on_action(act);
                }
                for act in ring.tick(Instant::now()) {
                    on_action(act);
                }
                if rc < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                let mut remove = Vec::new();
                for (i, p) in pfds.iter().enumerate() {
                    if p.revents == 0 {
                        continue;
                    }
                    if p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 && p.revents & libc::POLLIN == 0 {
                        remove.push(i);
                        continue;
                    }
                    loop {
                        let n = unsafe { libc::read(p.fd, buf.as_mut_ptr().cast(), buf.len()) };
                        if n < 0 {
                            let err = std::io::Error::last_os_error().kind();
                            if err == std::io::ErrorKind::WouldBlock || err == std::io::ErrorKind::Interrupted {
                                break;
                            }
                            remove.push(i);
                            break;
                        }
                        if n == 0 {
                            remove.push(i);
                            break;
                        }
                        let n = n as usize;
                        for ev in buf[..n - n % size].chunks_exact(size) {
                            let ev = &ev[size - 8..];
                            let (typ, code) = (u16::from_le_bytes([ev[0], ev[1]]), u16::from_le_bytes([ev[2], ev[3]]));
                            let val = i32::from_le_bytes([ev[4], ev[5], ev[6], ev[7]]);
                            if latches[i].is_some_and(|latch| latch.matches_event(typ, code)) {
                                if matches!(val, 0 | 1) {
                                    on_action(ButtonAction::MicSwitch(val == 1));
                                }
                            } else if typ == 0 && code == 3 {
                                // SYN_DROPPED: restore the latched state after an input overrun.
                                if let Some(muted) = latches[i].and_then(|latch| latch.read(p.fd)) {
                                    on_action(ButtonAction::MicSwitch(muted));
                                }
                            } else if has_ring && typ == 3 && matches!(code, 0 | 47 | 53) {
                                for act in ring.handle(code, val, Instant::now()) {
                                    on_action(act);
                                }
                            } else if typ == 1
                                && matches!(val, 0 | 1 | 2)
                                && matches!(code, KEY_MUTE | KEY_VOLUME_DOWN | KEY_VOLUME_UP | KEY_PLAYPAUSE | KEY_NEXTSONG | KEY_PREVIOUSSONG | KEY_PLAYCD | KEY_PAUSECD | KEY_MICMUTE | KEY_ACTION | KEY_SCREENSAVER)
                            {
                                let call_now = crate::multiroom::house::in_call();
                                if matches!(code,KEY_PLAYPAUSE|KEY_ACTION|KEY_PLAYCD|KEY_PAUSECD)
                                    && (call_now || last_call_tap.is_some_and(|at|at.elapsed()<Duration::from_millis(650))) {
                                    if val==1 && call_now && last_call_tap.is_none_or(|at|at.elapsed()>Duration::from_millis(400)){
                                        last_call_tap=Some(Instant::now());
                                        on_action(ButtonAction::PlayPause);
                                    }
                                    continue;
                                }
                                for act in resolver.handle(code, val, Instant::now()) {
                                    on_action(act);
                                }
                            }
                        }
                    }
                }
                for i in remove.into_iter().rev() {
                    grabbed.retain(|fd|*fd!=pfds[i].fd);
                    MEDIA_GRABBED.store(!grabbed.is_empty(), std::sync::atomic::Ordering::Release);
                    media.retain(|fd|*fd!=pfds[i].fd);
                    pfds.remove(i);
                    latches.remove(i);
                    opened.remove(i);
                    fds.remove(i);
                }
            }
        })
        .ok();
}

#[cfg(not(target_os = "linux"))]
fn watch_inner(devs: Vec<std::path::PathBuf>, on_action: Box<dyn Fn(ButtonAction) + Send + 'static>) {
    let (tx, rx) = sync_channel::<(u16, i32)>(32);
    for d in devs {
        let tx = tx.clone();
        std::thread::Builder::new()
            .name("buttons-in".into())
            .stack_size(128 * 1024)
            .spawn(move || read_keys(&d, tx))
            .ok();
    }
    std::thread::Builder::new()
        .name("buttons".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut resolver = ButtonResolver::default();
            loop {
                let wait = resolver.next_deadline().map_or(Duration::from_secs(3600), |at| at.saturating_duration_since(Instant::now()));
                match rx.recv_timeout(wait) {
                    Ok((code, val)) => {
                        for act in resolver.handle(code, val, Instant::now()) {
                            on_action(act);
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => break,
                }
                for act in resolver.tick(Instant::now()) {
                    on_action(act);
                }
            }
        })
        .ok();
}

#[cfg(not(target_os = "linux"))]
static SEEN_KEYS: std::sync::Mutex<std::collections::BTreeSet<u16>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

#[cfg(not(target_os = "linux"))]
/// События EV_KEY (value 0/1/2) из одного /dev/input/eventN.
fn read_keys(path: &std::path::Path, out: SyncSender<(u16, i32)>) {
    let Ok(mut f) = std::fs::File::open(path) else { return };
    // struct input_event: timeval (2×long) + type u16 + code u16 + value s32
    let size = 2 * std::mem::size_of::<std::ffi::c_long>() + 8;
    let mut buf = vec![0u8; size * 16];
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => n,
            Err(e) => {
                log::info!("кнопки: {}: {e}", path.display());
                return;
            }
        };
        for ev in buf[..n - n % size].chunks_exact(size) {
            let ev = &ev[size - 8..];
            let (typ, code) = (u16::from_le_bytes([ev[0], ev[1]]), u16::from_le_bytes([ev[2], ev[3]]));
            let val = i32::from_le_bytes([ev[4], ev[5], ev[6], ev[7]]);
            if typ != 1 || !matches!(val, 0 | 1 | 2) {
                continue;
            }
            if matches!(code, KEY_MUTE | KEY_VOLUME_DOWN | KEY_VOLUME_UP | KEY_PLAYPAUSE | KEY_MICMUTE | KEY_ACTION) {
                let _ = out.try_send((code, val));
            } else if val == 1 && SEEN_KEYS.lock().unwrap().insert(code) {
                // чтобы по журналу было видно, какие ещё жесты отдаёт эта колонка
                log::info!("кнопки: {}: незнакомая клавиша {code}", path.display());
            }
        }
    }
}

/// Сигнал «пароль сброшен»: три восходящие ноты дважды, не похоже на короткие сигналы быстрых команд.
pub fn reset_chime() -> Vec<i16> {
    let rate = 16000.0;
    let mut out = vec![];
    for _ in 0..2 {
        for f in [660.0, 880.0, 1320.0] {
            let n = (0.11 * rate) as usize;
            for i in 0..n {
                let env = (i.min(n - i) as f64 / (0.008 * rate)).min(1.0);
                out.push((9000.0 * env * (2.0 * std::f64::consts::PI * f * i as f64 / rate).sin()) as i16);
            }
            out.extend(std::iter::repeat_n(0, 16000 / 40));
        }
        out.extend(std::iter::repeat_n(0, 16000 / 6));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Действия за вычетом откатов: громкость или пауза, отданные сразу и отменённые смахом.
    fn net(acts: Vec<ButtonAction>) -> Vec<ButtonAction> {
        use ButtonAction::*;
        let mut out: Vec<ButtonAction> = vec![];
        for a in acts {
            match (out.last(), a) {
                (Some(VolumeUp), VolumeDown) | (Some(VolumeDown), VolumeUp) | (Some(PlayPause), PlayPause) => { out.pop(); }
                _ => out.push(a),
            }
        }
        out
    }

    #[test]
    fn sequence() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = Seq::default();
        let mut hit = false;
        for i in 0..8 {
            hit = s.press(if i % 2 == 0 { KEY_VOLUME_UP } else { KEY_VOLUME_DOWN }, at(i * 500));
        }
        assert!(hit);
        // пауза больше 1,5 с — всё сначала
        let mut s = Seq::default();
        let mut n = 0;
        for i in 0..8u64 {
            n += usize::from(s.press(if i % 2 == 0 { KEY_VOLUME_UP } else { KEY_VOLUME_DOWN }, at(i * 500 + if i >= 4 { 2000 } else { 0 })));
        }
        assert_eq!(n, 0);
        // два «громче» подряд — сначала
        let mut s = Seq::default();
        assert!(!(0..8).any(|i| s.press(KEY_VOLUME_UP, at(i * 300))));
    }

    #[test]
    fn five_mute_taps_trigger_wifi_setup_and_preserve_mute_parity() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let tap = |r: &mut ButtonResolver, code: u16, start_ms: u64| -> Vec<ButtonAction> {
            let mut acts = r.handle(code, 1, at(start_ms));
            acts.extend(r.handle(code, 0, at(start_ms + 80)));
            acts
        };

        let mut r = ButtonResolver::default();
        let mut all = vec![];
        for i in 0..4 {
            all.extend(tap(&mut r, KEY_MICMUTE, i * 400));
        }
        assert_eq!(all, vec![ButtonAction::MuteToggle; 4]);
        // 5-е нажатие в пределах 3 с включает настройку Wi-Fi без 5-го переключения mute
        assert_eq!(tap(&mut r, KEY_MICMUTE, 1600), vec![ButtonAction::WifiSetup]);

        // 5 нажатий с большими паузами — только переключения mute
        let mut r = ButtonResolver::default();
        let mut spaced = vec![];
        for i in 0..5 {
            spaced.extend(tap(&mut r, KEY_MUTE, i * 1000));
        }
        assert_eq!(spaced, vec![ButtonAction::MuteToggle; 5]);

        // Прерывание другой кнопкой сбрасывает счётчик
        let mut r = ButtonResolver::default();
        for i in 0..3 {
            assert_eq!(tap(&mut r, KEY_MUTE, i * 300), vec![ButtonAction::MuteToggle]);
        }
        assert_eq!(r.handle(KEY_VOLUME_UP, 1, at(1000)), vec![]);
        assert_eq!(r.handle(KEY_VOLUME_UP, 0, at(1080)), vec![]);
        assert_eq!(r.tick(at(1080) + SWIPE_GAP), vec![ButtonAction::VolumeUp]);
        for i in 0..4 {
            assert_eq!(tap(&mut r, KEY_MUTE, 1200 + i * 300), vec![ButtonAction::MuteToggle]);
        }
        // Долгое удержание вызывает BluetoothPair и сбрасывает счётчик
        assert_eq!(r.handle(KEY_MUTE, 1, at(3000)), vec![]);
        assert_eq!(r.handle(KEY_MUTE, 2, at(5100)), vec![ButtonAction::BluetoothPair]);
        assert_eq!(r.handle(KEY_MUTE, 0, at(5200)), vec![]);
        assert_eq!(tap(&mut r, KEY_MUTE, 5400), vec![ButtonAction::MuteToggle]);
    }

    /// Запись касаний с Миди 13.12 (мс от начала): смахи, касания «Алисы» и одно «+».
    #[test]
    fn recorded_midi_touches_resolve_like_alice() {
        const M: u16 = KEY_VOLUME_DOWN;
        const A: u16 = KEY_ACTION;
        const P: u16 = KEY_VOLUME_UP;
        let events: &[(u64, u16, i32)] = &[
            (0, M, 1), (102, A, 1), (102, M, 0), (203, A, 0),
            (1524, A, 1), (1574, A, 0),
            (3099, M, 1), (3149, A, 1), (3200, M, 0), (3251, A, 0),
            (6553, M, 1), (6603, A, 1), (6603, M, 0), (6705, A, 0), (6705, P, 1), (6756, P, 0),
            (9194, M, 1), (9346, M, 0), (9397, A, 1), (9550, P, 1), (9651, A, 0), (9651, P, 0),
            (12547, P, 1), (12648, A, 1), (12699, P, 0), (12801, M, 1), (12851, A, 0), (12902, M, 0),
            (14680, P, 1), (14731, A, 1), (14782, P, 0), (14883, A, 0),
            (17462, P, 1), (17529, P, 0),
            (19921, A, 1), (19921, P, 1), (20073, P, 0), (20225, M, 1), (20327, A, 0), (20378, M, 0),
            (24899, A, 1), (25000, A, 0),
        ];
        let t0 = Instant::now();
        let mut r = ButtonResolver::default();
        let mut acts = vec![];
        for &(ms, code, val) in events {
            let now = t0 + Duration::from_millis(ms);
            acts.extend(r.tick(now));
            acts.extend(r.handle(code, val, now));
        }
        acts.extend(r.tick(t0 + Duration::from_secs(30)));
        use ButtonAction::*;
        assert_eq!(
            net(acts),
            vec![NextTrack, PlayPause, NextTrack, NextTrack, NextTrack, PrevTrack, PrevTrack, VolumeUp, PrevTrack, PlayPause]
        );
    }

    #[test]
    fn finger_swipe_over_pads_switches_tracks_and_taps_still_change_volume() {
        use ButtonAction::*;
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // «−» → «Алиса» → «+»: вперёд; громкость не трогаем вовсе (как у Яндекса)
        let mut r = ButtonResolver::default();
        let mut acts = vec![];
        acts.extend(r.handle(KEY_VOLUME_DOWN, 1, at(0)));
        assert!(acts.is_empty(), "громкость ждёт отпускания");
        acts.extend(r.handle(KEY_ACTION, 1, at(70)));
        acts.extend(r.handle(KEY_VOLUME_DOWN, 0, at(90)));
        acts.extend(r.handle(KEY_VOLUME_UP, 1, at(150)));
        acts.extend(r.handle(KEY_ACTION, 0, at(170)));
        acts.extend(r.handle(KEY_VOLUME_UP, 0, at(240)));
        acts.extend(r.tick(at(1000)));
        assert_eq!(acts, vec![NextTrack]);
        // смах с отрывом: между кнопками 0,1 с без касания — всё равно вперёд, без громкости
        let mut r = ButtonResolver::default();
        let mut acts = vec![];
        acts.extend(r.handle(KEY_VOLUME_DOWN, 1, at(0)));
        acts.extend(r.handle(KEY_VOLUME_DOWN, 0, at(100)));
        acts.extend(r.tick(at(200)));
        acts.extend(r.handle(KEY_VOLUME_UP, 1, at(200)));
        acts.extend(r.handle(KEY_VOLUME_UP, 0, at(450)));
        acts.extend(r.tick(at(1500)));
        assert_eq!(net(acts), vec![NextTrack]);
        // «+» → «−» без середины: назад
        let mut r = ButtonResolver::default();
        let mut acts = vec![];
        acts.extend(r.handle(KEY_VOLUME_UP, 1, at(0)));
        acts.extend(r.handle(KEY_VOLUME_UP, 0, at(60)));
        acts.extend(r.handle(KEY_VOLUME_DOWN, 1, at(150)));
        acts.extend(r.handle(KEY_VOLUME_DOWN, 0, at(200)));
        acts.extend(r.tick(at(900)));
        assert_eq!(net(acts), vec![PrevTrack]);
        // обычное нажатие: громкость вскоре после отпускания, ровно один шаг
        let mut r = ButtonResolver::default();
        assert!(r.handle(KEY_VOLUME_UP, 1, at(0)).is_empty());
        assert!(r.handle(KEY_VOLUME_UP, 0, at(90)).is_empty());
        assert!(r.tick(at(120)).is_empty());
        assert_eq!(r.next_deadline(), Some(at(195)));
        assert_eq!(r.tick(at(195)), vec![VolumeUp]);
        assert!(r.tick(at(400)).is_empty());
        // долгое нажатие — шаг при удержании, дальше повтор каждые 350 мс
        let mut r = ButtonResolver::default();
        assert!(r.handle(KEY_VOLUME_DOWN, 1, at(0)).is_empty());
        assert_eq!(r.tick(at(0) + HOLD_FIRE), vec![VolumeDown]);
        assert_eq!(r.tick(at(0) + HOLD_FIRE + Duration::from_millis(350)), vec![VolumeDown]);
        assert_eq!(r.tick(at(0) + HOLD_FIRE + Duration::from_millis(700)), vec![VolumeDown]);
        assert!(r.handle(KEY_VOLUME_DOWN, 0, at(1200)).is_empty());
        assert!(r.tick(at(2000)).is_empty());
        // два раздельных нажатия «+» и «−» — две громкости, не смах
        let mut r = ButtonResolver::default();
        let mut acts = vec![];
        acts.extend(r.handle(KEY_VOLUME_UP, 1, at(0)));
        acts.extend(r.handle(KEY_VOLUME_UP, 0, at(80)));
        acts.extend(r.tick(at(400)));
        acts.extend(r.handle(KEY_VOLUME_DOWN, 1, at(600)));
        acts.extend(r.handle(KEY_VOLUME_DOWN, 0, at(680)));
        acts.extend(r.tick(at(1000)));
        assert_eq!(acts, vec![VolumeUp, VolumeDown]);
        // быстрые нажатия одной кнопки — каждое засчитано (новое касание отдаёт прошлое сразу)
        let mut r = ButtonResolver::default();
        let mut acts = vec![];
        for i in 0..4 {
            acts.extend(r.handle(KEY_VOLUME_UP, 1, at(i * 120)));
            acts.extend(r.handle(KEY_VOLUME_UP, 0, at(i * 120 + 50)));
        }
        assert_eq!(acts, vec![VolumeUp; 3]);
        acts.extend(r.tick(at(600)));
        assert_eq!(acts, vec![VolumeUp; 4]);
        // «Алиса» одна — пауза сразу; держат 2 с — пауза откатывается, Bluetooth
        let mut r = ButtonResolver::default();
        assert_eq!(r.handle(KEY_ACTION, 1, at(0)), vec![PlayPause]);
        assert!(r.handle(KEY_ACTION, 0, at(100)).is_empty());
        assert!(r.tick(at(100) + SWIPE_GAP).is_empty());
        // двойное касание — пауза откатывается и сразу слушать; тройное — тоже, без лишнего
        let mut r = ButtonResolver::default();
        let mut acts = vec![];
        for (t, v) in [(1000, 1), (1080, 0), (1250, 1), (1330, 0)] {
            acts.extend(r.handle(KEY_ACTION, v, at(t)));
        }
        acts.extend(r.tick(at(1330) + SWIPE_GAP));
        assert_eq!(acts, vec![PlayPause, PlayPause, Listen]);
        let mut r = ButtonResolver::default();
        let mut acts = vec![];
        for (t, v) in [(0, 1), (80, 0), (250, 1), (330, 0), (500, 1), (580, 0)] {
            acts.extend(r.handle(KEY_ACTION, v, at(t)));
        }
        acts.extend(r.tick(at(580) + SWIPE_GAP));
        assert_eq!(net(acts), vec![Listen]);
        let mut r = ButtonResolver::default();
        assert_eq!(r.handle(KEY_ACTION, 1, at(0)), vec![PlayPause]);
        assert_eq!(r.tick(at(2000)), vec![PlayPause, BluetoothPair]);
        assert!(r.handle(KEY_ACTION, 0, at(2500)).is_empty());
        assert!(r.tick(at(4000)).is_empty());
    }
}

#[test]
fn lite_mute_is_a_level_only_for_explicit_state_keys() {
    let node = std::env::temp_dir().join(format!("jarvis-keys-{}", crate::settings::rand_hex(6)));
    let button = node.join("button@0");
    std::fs::create_dir_all(&button).unwrap();
    for code in [KEY_MUTE, KEY_MICMUTE] {
        std::fs::write(button.join("linux,code"), u32::from(code).to_be_bytes()).unwrap();
        std::fs::write(button.join("label"), b"btn_mute\0").unwrap();
        assert_eq!(latched_mute_key(&node), None);
        std::fs::write(button.join("label"), b"btn_mute_state\0").unwrap();
        let latch = MicLatch::Key(latched_mute_key(&node).unwrap());
        assert!(latch.matches_event(1, code));
        assert!(!latch.matches_event(1, KEY_ACTION));
        assert!(!MicLatch::Switch.matches_event(1, code));
        let mut bits = [0u8; 32];
        bits[code as usize / 8] |= 1 << (code % 8);
        assert!(has_bit(&bits, code));
    }
    assert!(MicLatch::Switch.matches_event(5, SW_MUTE_DEVICE));
    std::fs::write(button.join("linux,code"), u32::from(KEY_ACTION).to_be_bytes()).unwrap();
    assert_eq!(latched_mute_key(&node), None);
    std::fs::remove_dir_all(&node).unwrap();
}

#[test]
fn muted_boot_and_first_press_follow_switch_in_either_event_order() {
    assert!(!has_bit(&[0xff, 0x20], SW_MUTE_DEVICE));
    assert!(has_bit(&[0, 0x40], SW_MUTE_DEVICE));
    for boot in [true, false] {
        let after = !boot;
        assert_eq!(mute_after_press(Some(after), boot), after);
        assert_eq!(mute_after_press(Some(after), after), after);
        assert_eq!(mute_after_press(None, boot), after);
    }
}

#[cfg(test)]
#[test]
fn persist_mic_muted_writes_only_without_hardware_switch() {
    let dir = std::env::temp_dir().join(format!("jarvis-mic-muted-{}", crate::settings::rand_hex(6)));
    std::fs::create_dir_all(&dir).unwrap();
    let flag = dir.join("mic-muted");
    persist_mic_muted(&dir, Some(true), true);
    assert!(!flag.exists());

    persist_mic_muted(&dir, None, true);
    assert_eq!(std::fs::read(&flag).unwrap(), b"1");

    persist_mic_muted(&dir, None, false);
    assert_eq!(std::fs::read(&flag).unwrap(), b"0");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn volume_ring_gestures_are_read_only_on_station3() {
    assert!(ring_model("station3"));
    for id in ["mini1", "mini2", "mini3", "mini3pro", "station2", "midi", "lite", "lite2", "street", ""] {
        assert!(!ring_model(id), "{id}");
    }
}

#[test]
fn button_key_581_toggles_backlight() {
    let mut r = ButtonResolver::default();
    assert_eq!(r.handle(KEY_SCREENSAVER, 1, Instant::now()), vec![ButtonAction::Backlight]);
    assert!(r.handle(KEY_SCREENSAVER, 0, Instant::now()).is_empty());
}

#[test]
fn orion_ring_slide_follows_finger_and_marks_volume() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut ring = RingTouch::default();
    let pos: Vec<(u64, i32)> = (0..5).map(|i| (i * 300, i as i32 * 100)).collect();
    let mut out = vec![];
    out.extend(ring.handle(47, 0, at(0)));
    out.extend(ring.handle(53, 1, at(0)));
    for (ms, p) in pos {
        out.extend(ring.handle(0, p, at(ms)));
    }
    out.extend(ring.handle(53, 0, at(1400)));
    out.extend(ring.tick(at(1700)));
    let scrubs: Vec<(f64, bool)> = out
        .iter()
        .filter_map(|a| match a {
            ButtonAction::RingScrub { offset, apply, .. } => Some((*offset, *apply)),
            _ => None,
        })
        .collect();
    // Медленное движение — это громкость: уровень ведётся за пальцем (apply), шагов нет.
    assert!(scrubs.iter().any(|(offset, apply)| *apply && *offset > 0.0));
    assert_eq!(out.iter().filter(|a| **a == ButtonAction::VolumeUp).count(), 0);
    assert!(!out.contains(&ButtonAction::NextTrack));
    assert!(!out.contains(&ButtonAction::VolumeDown));
    assert!(out.contains(&ButtonAction::RingScrubEnd));

    let mut ring = RingTouch::default();
    let mut back = vec![];
    back.extend(ring.handle(47, 9, at(0)));
    back.extend(ring.handle(53, 1, at(0)));
    for i in 0..4 {
        back.extend(ring.handle(0, 900 - i * 100, at(i as u64 * 300)));
    }
    back.extend(ring.handle(53, 0, at(1200)));
    back.extend(ring.tick(at(1500)));
    assert!(back.iter().any(|a| matches!(a, ButtonAction::RingScrub { offset, apply: true, .. } if *offset < 0.0)));
    assert!(!back.contains(&ButtonAction::VolumeUp));
    assert!(back.contains(&ButtonAction::RingScrubEnd));
}

#[test]
fn orion_ring_short_flick_also_changes_volume() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut ring = RingTouch::default();
    let mut out = vec![];
    out.extend(ring.handle(47, 0, at(0)));
    out.extend(ring.handle(53, 1, at(0)));
    out.extend(ring.handle(0, 0, at(0)));
    out.extend(ring.handle(0, 100, at(100)));
    out.extend(ring.handle(53, 0, at(120)));
    out.extend(ring.tick(at(400)));
    // Быстрый короткий щелчок по кольцу — одна площадка = +5 %, а не шаг кнопки.
    assert!(out.iter().any(|a| matches!(a, ButtonAction::RingScrub { offset, apply: true, .. } if (*offset - 0.5).abs() < 1e-6)));
    assert!(!out.iter().any(|a| matches!(a, ButtonAction::VolumeUp | ButtonAction::VolumeDown | ButtonAction::NextTrack)));
    assert!(out.contains(&ButtonAction::RingScrubEnd));
}

#[test]
fn orion_ring_swipe_with_pad_gap_changes_track() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut ring = RingTouch::default();
    let mut out = vec![];
    // Так драйвер присылает быстрый смах: площадки по одной с паузой ~0,15 с.
    out.extend(ring.handle(47, 8, at(0)));
    out.extend(ring.handle(53, 1, at(0)));
    out.extend(ring.handle(0, 800, at(180)));
    out.extend(ring.handle(53, 0, at(180)));
    out.extend(ring.tick(at(200)));
    out.extend(ring.handle(47, 3, at(330)));
    out.extend(ring.handle(53, 1, at(330)));
    out.extend(ring.handle(0, 300, at(380)));
    out.extend(ring.handle(53, 0, at(390)));
    out.extend(ring.tick(at(700)));
    assert!(out.contains(&ButtonAction::NextTrack));
    assert!(!out.iter().any(|a| matches!(a, ButtonAction::VolumeUp | ButtonAction::VolumeDown)));
}

#[test]
fn orion_ring_fast_slide_over_three_pads_is_swipe() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut ring = RingTouch::default();
    let mut out = vec![];
    out.extend(ring.handle(47, 1, at(0)));
    out.extend(ring.handle(53, 1, at(0)));
    for (ms, p) in [(100, 100), (200, 200), (300, 300), (400, 400)] {
        out.extend(ring.handle(0, p, at(ms)));
    }
    out.extend(ring.handle(53, 0, at(450)));
    out.extend(ring.tick(at(760)));
    assert!(out.contains(&ButtonAction::PrevTrack));
    assert!(!out.iter().any(|a| matches!(a, ButtonAction::VolumeUp | ButtonAction::VolumeDown)));
}
