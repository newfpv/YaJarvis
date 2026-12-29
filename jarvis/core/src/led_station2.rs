//! Подсветка Станции 2 (station-midi). Панель и логотип делят один кадр RGBW.

use super::{Mode, Rgbw, rgb_pwm};
use crate::led_pattern::LedPattern;
use std::{collections::HashMap, sync::Arc};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    path::Path,
    time::{Duration, Instant},
};

const PANEL: usize = 84;
const LOGO: usize = 5; // Все пять позиций oknix присутствуют в файлах и буфере прошивки.
const PIXELS: usize = PANEL + LOGO;
type Frame = [[u8; 4]; PIXELS];
const BLACK: Frame = [[0; 4]; PIXELS];
const QUIET: Duration = Duration::from_millis(400);

// Последний кадр нужен только для сравнения. Восстанавливать снимок при выходе
// нельзя: там может быть незавершённая анимация или кадр прошлого разговора.
enum State {
    Idle,
    Showing(Frame),
    Yielded {
        observed: Frame,
        changed: Instant,
        // По последнему кадру Джарвиса определяем, какие зоны ещё можно погасить.
        ours: Frame,
    },
}

struct Clip {
    panel: Arc<LedPattern>,
    logo: Option<Arc<LedPattern>>,
}

impl Clip {
    fn load(name: &str, load: &impl Fn(&str) -> Option<Arc<LedPattern>>) -> Option<Self> {
        let zone = |dir: &str, width| {
            load(&format!("{dir}/{name}.led")).filter(|p| p.frames.iter().all(|f| f.leds.len() == width))
        };
        Some(Self {
            panel: zone("panel", PANEL)?,
            logo: zone("oknix", LOGO),
        })
    }

    fn frame(&self, ms: u64, color: Rgbw, dim: f64) -> Option<Frame> {
        let panel = self.panel.frame_at(ms)?;
        let logo = self.logo.as_ref().and_then(|p| p.frame_at(ms));
        // Общая шкала сохраняет разницу яркости панели и логотипа.
        let peak = self.panel.max_luma.max(self.logo.as_ref().map_or(0.0, |p| p.max_luma));
        let [r, g, b, _] = color;
        let [r, g, b] = rgb_pwm([r * dim, g * dim, b * dim]);
        let w = r.min(g).min(b);
        let tint = [r - w, g - w, b - w, w];
        let mut out = BLACK;
        for (dst, src) in out
            .iter_mut()
            .zip(panel.leds.iter().chain(logo.into_iter().flat_map(|f| &f.leds)))
        {
            // В штатных файлах уже записаны уровни ШИМ. Не применяем гамму второй раз.
            let intensity = src.iter().copied().fold(0.0, f64::max) / peak;
            *dst = tint.map(|v| (f64::from(v) * intensity).round() as u8);
        }
        Some(out)
    }
}

pub(super) struct Panel {
    file: File,
    clips: HashMap<Mode, Clip>,
    // После прослушивания и ответа прошивка использует разные анимации затухания.
    exit_clips: HashMap<Mode, Clip>,
    exit: Option<Exit>,
    pub(super) frames: u64,
    state: State,
    pub(super) handoffs: u64,
    pub(super) errors: u64,
}

struct Exit {
    mode: Mode,
    color: Rgbw,
    dim: f64,
    started: Instant,
}

impl Panel {
    pub(super) fn active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    pub(super) fn yielded(&self) -> bool {
        matches!(self.state, State::Yielded { .. })
    }

    pub(super) fn lit_pixels(&mut self) -> Option<usize> {
        self.read()
            .map(|pixels| pixels.iter().filter(|p| **p != [0; 4]).count())
    }

    pub(super) fn discover() -> Option<Self> {
        Self::open_with(
            crate::hardware::station_model().id,
            Path::new("/sys/class/graphics/fb0"),
            Path::new("/dev/fb0"),
            crate::led_scene::system_pattern,
        )
    }

    #[cfg(test)]
    pub(super) fn open(model: &str, sys: &Path, dev: &Path) -> Option<Self> {
        Self::open_with(model, sys, dev, |name| {
            let width = if name.starts_with("panel/") { PANEL } else { LOGO };
            let px = "000000ff ".repeat(width);
            let led = if name.contains("_out") {
                format!("{px}20\n{}20", "00000000 ".repeat(width))
            } else {
                format!("loop\n{px}20")
            };
            crate::led_pattern::parse_led(&led).map(Arc::new)
        })
    }

    fn open_with(
        model: &str,
        sys: &Path,
        dev: &Path,
        load: impl Fn(&str) -> Option<Arc<LedPattern>>,
    ) -> Option<Self> {
        if model != "station2" {
            return None;
        }
        for (attr, expected) in [
            ("name", "YNDX LED screen"),
            ("virtual_size", "89,1"),
            ("stride", "356"),
            ("bits_per_pixel", "32"),
        ] {
            if fs::read_to_string(sys.join(attr)).ok()?.trim() != expected {
                return None;
            }
        }
        let file = OpenOptions::new().read(true).write(true).open(dev).ok()?;
        let clips: HashMap<_, _> = [
            (Mode::Listening, "alice_listening"),
            (Mode::Thinking, "alice_thinking"),
            (Mode::Speaking, "alice_speaking"),
            (Mode::Error, "error"),
        ]
        .into_iter()
        .filter_map(|(mode, name)| Some((mode, Clip::load(name, &load)?)))
        .collect();
        if clips.is_empty() {
            return None;
        }
        let exit_clips: HashMap<_, _> = [
            (Mode::Listening, "alice_listening_out"),
            (Mode::Speaking, "alice_speaking_out"),
        ]
        .into_iter()
        .filter_map(|(mode, name)| Some((mode, Clip::load(name, &load)?)))
        .collect();
        Some(Self {
            file,
            clips,
            exit_clips,
            exit: None,
            state: State::Idle,
            frames: 0,
            handoffs: 0,
            errors: 0,
        })
    }

    fn read(&mut self) -> Option<Frame> {
        let mut pixels = BLACK;
        if self
            .file
            .rewind()
            .and_then(|_| self.file.read_exact(pixels.as_flattened_mut()))
            .is_err()
        {
            self.errors += 1;
            return None;
        }
        Some(pixels)
    }

    fn write(&mut self, pixels: &Frame) -> bool {
        if self
            .file
            .rewind()
            .and_then(|_| self.file.write_all(pixels.as_flattened()))
            .is_err()
        {
            self.errors += 1;
            return false;
        }
        true
    }

    // Прошивка обновляет основную панель и логотип по отдельности.
    // Гасим только зоны, где остался наш кадр, сохраняя новые цвета Алисы.
    fn clear_ours(&mut self, last: &Frame, mut current: Frame) -> Frame {
        let mut dirty = false;
        for (start, end) in [(0, PANEL), (PANEL, PIXELS)] {
            let zone = &mut current[start..end];
            if zone == &last[start..end] && zone != &BLACK[start..end] {
                zone.fill([0; 4]);
                dirty = true;
            }
        }
        if dirty {
            self.write(&current);
        }
        current
    }

    pub(super) fn paint(&mut self, mode: Mode, color: Rgbw, elapsed: Duration, dim: f64) {
        self.exit = None;
        if let Some(frame) = self
            .clips
            .get(&mode)
            .and_then(|c| c.frame(elapsed.as_millis() as u64, color, dim))
        {
            self.present(frame, Instant::now());
        } else {
            self.release();
        }
    }

    pub(super) fn stopwatch(&mut self, color: [u8; 3], now: Instant) {
        self.exit = None;
        let mut frame = BLACK;
        let [r, g, b] = color;
        frame[PANEL..].fill([r, g, b, 0]);
        self.present(frame, now);
    }

    fn present(&mut self, next: Frame, now: Instant) {
        // Пока Алиса меняет кадры, только наблюдаем. Смена режима Джарвиса
        // не сбрасывает паузу, после неё показываем актуальный кадр.
        if self.active() {
            let current = self.read();
            match (&mut self.state, current) {
                (State::Showing(last), Some(current)) if current != *last => {
                    let last = *last;
                    let observed = self.clear_ours(&last, current);
                    self.state = State::Yielded { observed, changed: now, ours: last };
                    self.handoffs += 1;
                    return;
                }
                (State::Yielded { observed, changed, .. }, Some(current)) => {
                    if current != *observed {
                        *observed = current;
                        *changed = now;
                    }
                    if now.saturating_duration_since(*changed) < QUIET {
                        return;
                    }
                }
                (_, None) => return,
                _ => {}
            }
        }
        if self.write(&next) {
            self.frames += 1;
            self.state = State::Showing(next);
        }
    }

    pub(super) fn release(&mut self) {
        self.exit = None;
        // Алиса могла обновить только одну зону. В другой мог остаться наш кадр.
        let ours = match std::mem::replace(&mut self.state, State::Idle) {
            State::Idle => return,
            State::Showing(ours) | State::Yielded { ours, .. } => ours,
        };
        if let Some(current) = self.read() {
            self.clear_ours(&ours, current);
        }
    }

    /// Запускаем затухание, только пока на панели остаётся наш последний кадр.
    pub(super) fn begin_exit(&mut self, mode: Mode, color: Rgbw, dim: f64) {
        let last = match &self.state {
            State::Showing(last) => *last,
            _ => {
                self.release();
                return;
            }
        };
        if !self.exit_clips.contains_key(&mode) || self.read() != Some(last) {
            self.release();
            return;
        }
        self.exit = Some(Exit { mode, color, dim, started: Instant::now() });
    }

    pub(super) fn exiting(&self) -> bool {
        self.exit.is_some()
    }

    pub(super) fn step_exit(&mut self, now: Instant) {
        let Some(exit) = &self.exit else { return };
        let ms = now.saturating_duration_since(exit.started).as_millis() as u64;
        // Даже если пользовательский файл содержит loop, затухание проигрываем один раз.
        let frame = self.exit_clips.get(&exit.mode)
            .filter(|clip| ms < clip.panel.total_ms)
            .and_then(|clip| clip.frame(ms, exit.color, exit.dim));
        if let Some(frame) = frame {
            self.present(frame, now);
        } else {
            self.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yields_until_firmware_stops_then_resumes_with_current_frame() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        let now = Instant::now();
        let green = [[0, 24, 0, 0]; 89];
        let blue = [[0, 0, 30, 0]; 89];
        let mut alice = [[80, 0, 120, 0]; 89];
        panel.present(green, now);
        fs::write(&fb, alice.as_flattened()).unwrap();
        panel.present(blue, now);
        assert!(panel.yielded());
        assert_eq!(panel.read(), Some(alice));
        alice[30][0] = 40;
        fs::write(&fb, alice.as_flattened()).unwrap();
        panel.present(green, now + QUIET);
        panel.present(blue, now + QUIET + Duration::from_millis(300));
        assert_eq!(panel.read(), Some(alice));
        panel.present(blue, now + 2 * QUIET);
        assert_eq!(panel.read(), Some(blue));
        assert_eq!(panel.handoffs, 1);
        panel.release();
        assert_eq!(panel.lit_pixels(), Some(0));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exit_clip_fades_then_hands_the_panel_back() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        let speaking = [[0, 0, 30, 0]; PIXELS];
        panel.present(speaking, Instant::now());
        panel.begin_exit(Mode::Speaking, [0.0, 0.0, 1.0, 0.0], 1.0);
        let now = panel.exit.as_ref().unwrap().started;
        panel.step_exit(now);
        assert_eq!(panel.lit_pixels(), Some(PIXELS));
        // После последнего кадра освобождаем обе зоны.
        panel.step_exit(now + Duration::from_millis(60));
        assert!(!panel.exiting());
        assert!(!panel.active());
        assert_eq!(panel.lit_pixels(), Some(0));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exit_loop_stops_after_one_pass() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open_with("station2", &dir, &fb, |name| {
            let width = if name.starts_with("panel/") { PANEL } else { LOGO };
            crate::led_pattern::parse_led(&format!("loop\n{}20", "000000ff ".repeat(width))).map(Arc::new)
        }).unwrap();
        panel.present([[0, 0, 30, 0]; PIXELS], Instant::now());
        panel.begin_exit(Mode::Speaking, [0.0, 0.0, 1.0, 0.0], 1.0);
        panel.step_exit(Instant::now() + Duration::from_millis(40));
        assert!(!panel.exiting());
        assert_eq!(panel.lit_pixels(), Some(0));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exit_cancelled_by_new_dialogue() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        panel.present([[0, 0, 30, 0]; PIXELS], Instant::now());
        panel.begin_exit(Mode::Speaking, [0.0, 0.0, 1.0, 0.0], 1.0);
        assert!(panel.exiting());
        panel.paint(Mode::Listening, [0.0, 1.0, 0.0, 0.0], Duration::ZERO, 1.0);
        assert!(!panel.exiting());
        assert!(panel.active());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exit_skipped_when_alice_holds_the_panel() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        let now = Instant::now();
        let ours = [[0, 0, 30, 0]; 89];
        panel.present(ours, now);
        // Если Алиса сменила кадр до завершения диалога, её анимация продолжается.
        let alice = [[80, 0, 120, 0]; 89];
        fs::write(&fb, alice.as_flattened()).unwrap();
        panel.begin_exit(Mode::Speaking, [0.0, 0.0, 1.0, 0.0], 1.0);
        assert!(!panel.exiting());
        assert_eq!(panel.read(), Some(alice));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn release_during_handoff_preserves_alice_and_clears_jarvis_logo() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        let now = Instant::now();
        let mut current = [[0, 20, 0, 0]; 89];
        panel.present(current, now);
        current[..84].fill([80, 0, 120, 0]);
        fs::write(&fb, current.as_flattened()).unwrap();
        panel.present(BLACK, now);
        assert!(panel.yielded());
        current[PANEL..].fill([0; 4]);
        assert_eq!(panel.read(), Some(current));
        panel.release();
        assert!(!panel.active());
        assert_eq!(panel.read(), Some(current));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn never_restores_a_stale_snapshot_and_clears_the_full_logo() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        let stale = [[0, 20, 0, 0]; 89];
        fs::write(&fb, stale.as_flattened()).unwrap();
        panel.present(stale, Instant::now());
        assert_eq!(panel.lit_pixels(), Some(PIXELS));
        panel.release();
        assert_eq!(panel.lit_pixels(), Some(0));
        assert_eq!(panel.errors, 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recolors_both_zones_on_the_same_timeline() {
        let clip = Clip::load("test", &|name| {
            let (n, pixel) = if name == "panel/test.led" {
                (PANEL, "000000ff ")
            } else {
                (LOGO, "80000000 ")
            };
            crate::led_pattern::parse_led(&format!("{}20\nloop\n{}20", pixel.repeat(n), "00000000 ".repeat(n)))
                .map(Arc::new)
        })
        .unwrap();
        let render = |t| clip.frame(t, [0.0, 1.0, 0.0, 0.0], 1.0).unwrap();
        assert_eq!(render(0)[PANEL - 1], [0, 255, 0, 0]);
        assert_eq!(render(19)[PIXELS - 1], [0, 128, 0, 0]);
        assert_eq!(render(20), BLACK);
        assert_eq!(render(40), BLACK);
        assert_eq!(clip.frame(0, [1.0; 4], 0.5).unwrap()[0], [0, 0, 0, 55]);
    }
}
