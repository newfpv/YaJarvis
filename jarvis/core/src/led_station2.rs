//! Подсветка Станции 2 (station-midi). Панель и логотип делят один кадр RGBW.

use super::{Mode, Rgbw, rgb_pwm};
use crate::led_midi::{MusicLook, Rgb};
use crate::music_meter::{BANDS, Sound};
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
    music_since: Option<Instant>,
    music_stop_until: Option<Instant>,
    black_retries: Option<(Instant, u8)>,
    pub(super) black_refreshes: u64,
}

struct Exit {
    mode: Mode,
    color: Rgbw,
    dim: f64,
    started: Instant,
}

/// Цвета обложки плавно переходят друг в друга по всей панели.
fn cover_color(look: MusicLook, pos: f64, t: f64) -> Rgb {
    let count = look.count.clamp(1, 3);
    if count == 1 {
        return look.colors[0];
    }
    match look.mode {
        crate::settings::MusicLedMode::CoverTwo if count >= 2 => {
            // На обратном ходе меняем направление без скачка цвета.
            let cycle = (pos * 1.15 + t * 0.075).rem_euclid(2.0);
            let u = if cycle <= 1.0 { cycle } else { 2.0 - cycle };
            let smooth = u * u * (3.0 - 2.0 * u);
            crate::led_midi::blend(look.colors[0], look.colors[1], smooth)
        }
        crate::settings::MusicLedMode::CoverThree if count >= 3 => {
            let x = (pos * 1.35 + t * 0.045).rem_euclid(3.0);
            let (a, b, u) = if x < 1.0 {
                (look.colors[0], look.colors[1], x)
            } else if x < 2.0 {
                (look.colors[1], look.colors[2], x - 1.0)
            } else {
                (look.colors[2], look.colors[0], x - 2.0)
            };
            let smooth = u * u * (3.0 - 2.0 * u);
            crate::led_midi::blend(a, b, smooth)
        }
        _ => look.colors[((pos * count as f64) as usize).min(count - 1)],
    }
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
            music_since: None,
            music_stop_until: None,
            black_retries: None,
            black_refreshes: 0,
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
        self.music_since = None;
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
        self.music_since = None;
        self.exit = None;
        let mut frame = BLACK;
        let [r, g, b] = color;
        frame[PANEL..].fill([r, g, b, 0]);
        self.present(frame, now);
    }

    /// Панель и логотип делят один кадр. Когда спектр недоступен, цвет движется волной.
    pub(super) fn paint_music(&mut self, sound: &Sound, look: MusicLook, dim: f64, now: Instant) {
        // Пока провайдер обрабатывает паузу, прежнее playing ещё может быть true.
        if self.music_stop_until.is_some_and(|until| now < until) {
            return;
        }
        self.music_stop_until = None;
        let since = *self.music_since.get_or_insert(now);
        self.exit = None;
        let t = now.saturating_duration_since(since).as_secs_f64();
        let brightness = (look.brightness.clamp(5, 100) as f64 / 100.0) * dim;
        let count = look.count.clamp(1, 3);
        let base_color = |pos: f64| -> Rgb {
            match look.mode {
                crate::settings::MusicLedMode::Rgb => crate::led_midi::vivid((pos + t * 0.06) * 360.0),
                crate::settings::MusicLedMode::Gradient => {
                    crate::led_midi::gradient(look.colors[0], t * 0.06, pos, pos)
                }
                crate::settings::MusicLedMode::CoverTwo | crate::settings::MusicLedMode::CoverThree => {
                    cover_color(look, pos, t)
                }
                _ => look.colors[((pos * count as f64) as usize).min(count - 1)],
            }
        };
        let mut frame = BLACK;
        for i in 0..PANEL {
            let pos = i as f64 / (PANEL.saturating_sub(1)) as f64;
            let band = ((pos * BANDS as f64) as usize).min(BANDS - 1);
            let bar = sound.bands[band];
            let wave = 0.5 + 0.5 * (t * 2.2 - pos * 5.0).sin();
            // На удар баса откликается вся панель, на полосу спектра — её участок.
            let pulse = (0.10 + 0.42 * bar + 0.18 * sound.loud + 0.20 * wave
                + if sound.beat { 0.36 * sound.kick } else { 0.0 }).clamp(0.0, 1.0);
            let c = base_color(pos).map(|v| (v * pulse * brightness).clamp(0.0, 1.0));
            let [r, g, b] = rgb_pwm(c);
            frame[i] = [r, g, b, 0];
        }
        let logo_level = (brightness * (0.12 + 0.75 * sound.kick.max(sound.loud * 0.35))).clamp(0.0, 1.0);
        let [r, g, b] = rgb_pwm(base_color(0.0).map(|v| v * logo_level));
        frame[PANEL..].fill([r, g, b, 0]);
        self.present(frame, now);
    }

    fn present(&mut self, next: Frame, now: Instant) {
        self.black_retries = None;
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
        self.music_since = None;
        // Алиса могла обновить только одну зону. В другой мог остаться наш кадр.
        let ours = match std::mem::replace(&mut self.state, State::Idle) {
            State::Idle => return,
            State::Showing(ours) | State::Yielded { ours, .. } => ours,
        };
        if let Some(current) = self.read() {
            let was_ours = current == ours;
            let cleared = self.clear_ours(&ours, current);
            if was_ours && cleared == BLACK {
                // Очередь контроллера отделена от памяти fb0. Подтверждаем
                // последний кадр ещё дважды, только пока панель свободна.
                self.black_retries = Some((Instant::now() + Duration::from_millis(65), 2));
            }
        }
    }

    pub(super) fn stop_music(&mut self, now: Instant) {
        // Не блокируем новые треки навсегда, если сервис не принял паузу.
        self.music_stop_until = Some(now + Duration::from_secs(3));
        if self.music_active() || self.exiting() {
            self.release();
        }
    }

    pub(super) fn music_stopped(&mut self) {
        self.music_stop_until = None;
        self.release_music();
    }

    pub(super) fn pending_refresh(&self) -> bool {
        self.black_retries.is_some()
    }

    pub(super) fn refresh_black(&mut self, now: Instant) {
        let Some((at, left)) = self.black_retries else { return };
        if now < at { return; }
        self.black_retries = None;
        if self.active() || self.read() != Some(BLACK) { return; }
        if self.write(&BLACK) {
            self.black_refreshes += 1;
        }
        if left > 1 {
            self.black_retries = Some((now + Duration::from_millis(130), left - 1));
        }
    }

    pub(super) fn music_active(&self) -> bool {
        self.music_since.is_some()
    }

    pub(super) fn release_music(&mut self) {
        if self.music_active() {
            self.release();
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

    fn music_look() -> MusicLook {
        MusicLook {
            colors: [[1., 0., 0.], [0., 0., 1.], [0.; 3]],
            count: 2,
            brightness: 100,
            ring_enabled: true,
            mode: crate::settings::MusicLedMode::CoverTwo,
            display: crate::music::PluginDisplayMode::Off,
            alice_preset: Default::default(),
            sensitivity: 100,
            smoothness: 0,
        }
    }

    #[test]
    fn voice_stop_ignores_late_playing_until_pause_or_timeout() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        let now = Instant::now();
        let paint = |p: &mut Panel, at| p.paint_music(&Sound::default(), music_look(), 1., at);
        paint(&mut panel, now);
        panel.stop_music(now);
        assert_eq!(panel.read(), Some(BLACK));
        paint(&mut panel, now + Duration::from_millis(40));
        assert!(!panel.music_active());
        let first = panel.black_retries.unwrap().0;
        panel.refresh_black(first - Duration::from_millis(1));
        assert_eq!(panel.black_refreshes, 0);
        panel.refresh_black(first);
        panel.refresh_black(first + Duration::from_millis(130));
        assert_eq!(panel.black_refreshes, 2);
        assert!(!panel.pending_refresh());
        panel.music_stopped();
        paint(&mut panel, now + Duration::from_millis(300));
        assert_ne!(panel.read(), Some(BLACK));
        panel.stop_music(now + Duration::from_secs(1));
        paint(&mut panel, now + Duration::from_secs(4));
        assert!(panel.music_active());
        assert!(!panel.pending_refresh());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn black_refresh_yields_to_firmware_and_new_dialogue() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        let now = Instant::now();
        let green = [0., 1., 0., 0.];
        panel.paint_music(&Sound::default(), music_look(), 1., now);
        panel.paint(Mode::Listening, green, Duration::ZERO, 1.);
        panel.begin_exit(Mode::Listening, green, 1.);
        panel.stop_music(now);
        assert!(!panel.exiting());
        assert_eq!(panel.read(), Some(BLACK));
        let next = panel.black_retries.unwrap().0;
        let mut foreign = BLACK;
        foreign[PANEL] = [1, 2, 3, 0];
        fs::write(&fb, foreign.as_flattened()).unwrap();
        panel.refresh_black(next);
        assert_eq!(panel.read(), Some(foreign));
        assert!(!panel.pending_refresh());

        panel.music_stopped();
        panel.paint_music(&Sound::default(), music_look(), 1., now);
        panel.stop_music(now);
        assert!(panel.pending_refresh());
        panel.paint(Mode::Listening, green, Duration::ZERO, 1.);
        assert!(!panel.pending_refresh());
        assert_eq!(panel.black_refreshes, 0);
        assert_ne!(panel.read(), Some(BLACK));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cover_two_is_a_moving_blend_instead_of_two_static_halves() {
        let look = MusicLook {
            colors: [[1., 0., 0.], [0., 0., 1.], [0.; 3]],
            count: 2,
            brightness: 100,
            ring_enabled: true,
            mode: crate::settings::MusicLedMode::CoverTwo,
            display: crate::music::PluginDisplayMode::Off,
            alice_preset: Default::default(),
            sensitivity: 100,
            smoothness: 0,
        };
        let a = cover_color(look, 0.20, 0.0);
        let b = cover_color(look, 0.20, 1.0);
        assert!(a[0] > 0.0 && a[2] > 0.0);
        assert!(b[0] > 0.0 && b[2] > 0.0);
        assert_ne!(a, b);
        assert!(cover_color(look, 0.02, 0.0)[2] > 0.0);
        assert!(cover_color(look, 0.98, 0.0)[0] > 0.0);
    }

    #[test]
    fn cover_three_cycles_through_adjacent_colors() {
        let look = MusicLook {
            colors: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            count: 3,
            brightness: 100,
            ring_enabled: true,
            mode: crate::settings::MusicLedMode::CoverThree,
            display: crate::music::PluginDisplayMode::Off,
            alice_preset: Default::default(),
            sensitivity: 100,
            smoothness: 0,
        };
        let a = cover_color(look, 0.10, 0.0);
        let b = cover_color(look, 0.35, 25.0);
        let c = cover_color(look, 0.35, 48.0);
        assert!(a[0] > 0.0 && a[1] > 0.0);
        assert!(b[1] > 0.0 && b[2] > 0.0);
        assert!(c[0] > 0.0 && c[2] > 0.0);
    }

    #[test]
    fn cover_gradient_lights_the_whole_panel_and_pulses_on_beats() {
        use crate::settings::MusicLedMode::{CoverTwo, CoverThree};
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        let sound = Sound { bands: [0.35; BANDS], loud: 0.35, kick: 0.9, ..Default::default() };
        let beat = Sound { beat: true, ..sound };
        let level = |pixel: &[u8; 4]| pixel.iter().copied().map(u16::from).sum::<u16>();
        for (mode, count) in [(CoverTwo, 2), (CoverThree, 3)] {
            let look = MusicLook {
                mode, count, brightness: 70,
                colors: [[1., 0., 0.], [0., 0., 1.], [0., 1., 0.]],
                ..music_look()
            };
            let start = Instant::now();
            for step in 0..120 {
                // Сравниваем одну и ту же фазу движения с ударом и без него.
                let at = start + Duration::from_millis(570 * step);
                panel.paint_music(&sound, look, 1., at);
                let normal = panel.read().unwrap();
                panel.paint_music(&beat, look, 1., at);
                let pulse = panel.read().unwrap();
                for i in 0..PANEL {
                    assert!(level(&normal[i]) > 0);
                    assert!(level(&pulse[i]) > level(&normal[i]), "{mode:?} step={step} pixel={i}");
                }
            }
            panel.music_stopped();
            assert_eq!(panel.read(), Some(BLACK));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn music_releases_both_zones_without_erasing_speech_or_firmware() {
        let (dir, fb) = super::super::tests::station2_fixture();
        let mut panel = Panel::open("station2", &dir, &fb).unwrap();
        let look = music_look();
        let now = Instant::now();
        let sound = Sound::default();
        panel.paint_music(&sound, look, 1., now);
        let first = panel.read().unwrap();
        assert!(first[0][0] > 0 && first[PANEL - 1][2] > 0 && first[PANEL][0] > 0);
        panel.paint_music(&sound, look, 1., now + Duration::from_millis(500));
        assert_ne!(first, panel.read().unwrap());
        panel.release_music();
        assert!(!panel.music_active());
        assert_eq!(panel.read(), Some(BLACK));

        panel.paint_music(&sound, look, 1., now);
        panel.paint(Mode::Listening, [0., 1., 0., 0.], Duration::ZERO, 1.);
        let voice = panel.read().unwrap();
        assert_ne!(voice, BLACK);
        panel.release_music();
        assert_eq!(panel.read(), Some(voice));

        panel.paint_music(&sound, look, 1., now);
        let mut current = panel.read().unwrap();
        current[..PANEL].fill([0, 53, 0, 0]);
        fs::write(&fb, current.as_flattened()).unwrap();
        panel.release_music();
        current[PANEL..].fill([0; 4]);
        assert_eq!(panel.read(), Some(current));
        assert_eq!(panel.errors, 0);
        fs::remove_dir_all(dir).unwrap();
    }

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
