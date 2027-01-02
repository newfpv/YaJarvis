//! Station 3 rear light. The LED mutex serializes sysfs handoff, fb0 and the button.
use crate::{
    ambilight::engine::{CoverColor, Engine, Frame, Settings, Spectrum, collapse24},
    music_meter::Sound,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Renderer {
    engine: Engine,
    audio: Spectrum,
}

impl Renderer {
    fn track(&mut self, playing: bool, cover: &[[f64; 3]]) {
        let byte = |v: f64| (v.clamp(0., 1.) * 255.).round() as u8;
        self.audio.playing = playing;
        self.audio.available = true;
        self.audio.cover = cover
            .iter()
            .take(3)
            .map(|rgb| {
                let [r, g, b] = rgb.map(byte);
                CoverColor { r, g, b }
            })
            .collect();
    }

    fn observe(&mut self, sound: &Sound) {
        let a = &mut self.audio;
        a.available = true;
        a.beat_count = a.beat_count.wrapping_add(u64::from(sound.beat));
        a.bands = sound.bands;
        a.peaks = sound.peaks;
        a.bass = sound.bands[..3].iter().sum::<f64>() / 3.;
        a.kick = sound.kick;
        a.hats = sound.hats;
        a.level = sound.loud;
    }

    fn render(&mut self, s: &Settings, silent: bool, t: f64) -> [[u8; 3]; 12] {
        if silent {
            // Preview settings already force music even when paused (ambilight::api).
            collapse24(&self.engine.frame24(s, t, &Spectrum::default()))
        } else {
            collapse24(&self.engine.frame24(s, t, &self.audio))
        }
    }

    fn settled(&self, s: &Settings, silent: bool) -> bool {
        // The custom music renderer does not use Engine::frame's settling flag.
        let audio = Spectrum::default();
        s.effective_scene(if silent { &audio } else { &self.audio }) != "music"
            && self.engine.settled
    }
}
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

struct Backend {
    fb: PathBuf,
    nodes: Vec<PathBuf>,
    saved: Option<(Vec<u8>, Vec<(PathBuf, String, String)>)>,
    last_frame: Option<Frame>,
}

const RETRY: Duration = Duration::from_millis(500);
const HEARTBEAT: Duration = Duration::from_millis(100);

fn io_error(e: std::io::Error) -> String {
    format!("Ambilight I/O: {e}")
}

impl Backend {
    #[cfg(target_os = "linux")]
    fn discover(model: &str, sys: &Path, graphics: &Path, dev: &Path) -> Option<Self> {
        if model != "station3" {
            return None;
        }
        for (attr, expected) in [
            ("name", "ambilight"),
            ("virtual_size", "12,1"),
            ("stride", "72"),
            ("bits_per_pixel", "48"),
        ] {
            if fs::read_to_string(graphics.join("fb0").join(attr))
                .ok()?
                .trim()
                != expected
            {
                return None;
            }
        }
        let mut nodes: Vec<_> = fs::read_dir(sys)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().contains("ambilight"))
            })
            .collect();
        nodes.sort();
        if nodes.is_empty() || !dev.join("fb0").exists() {
            return None;
        }
        Some(Self {
            fb: dev.join("fb0"),
            nodes,
            saved: None,
            last_frame: None,
        })
    }

    fn write_frame(&mut self, rgb: &Frame) -> Result<(), String> {
        if self.last_frame.as_ref() == Some(rgb) {
            return Ok(());
        }
        // On any I/O failure, even a partial write invalidates the cache.
        self.last_frame = None;
        let bytes = crate::ambilight::engine::encode_fb0(rgb);
        let mut fb = fs::OpenOptions::new()
            .write(true)
            .open(&self.fb)
            .map_err(io_error)?;
        fb.write_all(&bytes).map_err(io_error)?;
        self.last_frame = Some(*rgb);
        Ok(())
    }

    fn acquire(&mut self) -> Result<(), String> {
        let mut fb = fs::File::open(&self.fb).map_err(io_error)?;
        let mut bytes = vec![0; 72];
        fb.read_exact(&mut bytes).map_err(io_error)?;
        let mut saved = Vec::new();
        for node in &self.nodes {
            let raw = fs::read_to_string(node.join("trigger")).map_err(io_error)?;
            let trigger = raw
                .split_whitespace()
                .find_map(|s| s.strip_prefix('[').and_then(|s| s.strip_suffix(']')))
                .unwrap_or(raw.trim())
                .to_string();
            let brightness = fs::read_to_string(node.join("brightness")).map_err(io_error)?;
            saved.push((node.clone(), trigger, brightness));
        }
        self.saved = Some((bytes, saved));
        let result = (|| {
            self.write_frame(&[[0; 3]; 12])?;
            for node in &self.nodes {
                let name = node.file_name().unwrap().to_string_lossy();
                let trigger = if name.contains("sync") {
                    "ledfb-ambilight-sync"
                } else if name.contains("white") {
                    "none"
                } else {
                    "ledfb-ambilight"
                };
                fs::write(node.join("trigger"), trigger).map_err(io_error)?;
                if name.contains("white") {
                    fs::write(node.join("brightness"), "0").map_err(io_error)?;
                }
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = self.restore();
        }
        result
    }

    fn restore(&mut self) -> Result<(), String> {
        self.last_frame = None;
        let Some((bytes, saved)) = &self.saved else {
            return Ok(());
        };
        // Retry all restoration on failure; ownership remains fenced until it succeeds.
        let mut error = None;
        let mut attempt = |r: std::io::Result<()>| {
            if let Err(e) = r {
                error = Some(io_error(e));
            }
        };
        attempt(
            fs::OpenOptions::new()
                .write(true)
                .open(&self.fb)
                .and_then(|mut f| f.write_all(bytes)),
        );
        for (node, trigger, brightness) in saved {
            attempt(fs::write(node.join("trigger"), "none"));
            // With trigger "none" brightness is a static light level. Restoring a
            // stale non-zero snapshot would leave the strip dimly lit after Off.
            let value = if trigger == "none" { "0" } else { brightness };
            attempt(fs::write(node.join("brightness"), value));
            attempt(fs::write(node.join("trigger"), trigger));
        }
        if let Some(error) = error {
            return Err(error);
        }
        self.saved = None;
        Ok(())
    }
}
#[derive(Default)]
pub struct Output {
    backend: Option<Backend>,
    blocked: bool,
    restoring: bool,
    settings: Option<(Arc<Settings>, bool)>,
    renderer: Renderer,
    started: Option<Instant>,
    next: Option<Instant>,
    dirty: bool,
    report_at: Option<Instant>,
    result: Option<Result<(), String>>,
}

impl Output {
    fn new(backend: Option<Backend>) -> Self {
        Self {
            backend,
            ..Default::default()
        }
    }

    pub fn fenced(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| b.saved.is_some())
    }

    pub fn owns(&self, c: &super::Chan) -> bool {
        self.fenced() && super::is_ambilight(&c.path)
    }

    pub fn toggle(&mut self) -> bool {
        self.next = None;
        self.dirty = true;
        self.blocked = !self.blocked;
        !self.blocked
    }

    fn show(&mut self, frame: &[[u8; 3]; 12]) -> Result<(), String> {
        if self.restoring {
            self.release()?;
        }
        let dev = self.backend.as_mut().ok_or("Ambilight fb0 unavailable")?;
        if dev.saved.is_none() {
            if let Err(e) = dev.acquire() {
                self.restoring = dev.saved.is_some();
                return Err(e);
            }
        }
        dev.write_frame(if self.blocked { &[[0; 3]; 12] } else { frame })
    }

    pub fn release(&mut self) -> Result<(), String> {
        self.restoring = self.fenced();
        if let Some(dev) = &mut self.backend {
            dev.restore()?;
        }
        self.restoring = false;
        Ok(())
    }
    pub fn active(&self) -> bool {
        self.settings.is_some()
    }

    pub fn needs_audio(&self) -> bool {
        self.renderer.audio.playing && self.settings.as_ref().is_some_and(|(_, silent)| !silent)
    }

    pub fn wait(&self, now: Instant, usual: Duration) -> Duration {
        [self.next, self.report_at]
            .into_iter()
            .flatten()
            .fold(usual, |wait, next| {
                wait.min(
                    next.saturating_duration_since(now)
                        .max(Duration::from_millis(1)),
                )
            })
    }

    // Only the LED thread changes ownership. Every mutation is under Inner::st.
    fn configure(
        &mut self,
        current: Option<(Arc<Settings>, bool)>,
        now: Instant,
    ) -> Option<Result<(), String>> {
        let current = current.filter(|(s, _)| s.enabled && s.scene != "off");
        let changed = match (&self.settings, &current) {
            (None, None) => false,
            (Some((a, x)), Some((b, y))) => !Arc::ptr_eq(a, b) || x != y,
            _ => true,
        };
        if changed {
            self.settings = current;
            self.next = None;
            self.dirty = true;
            self.report_at = None;
            self.result = None;
            self.started = Some(now);
            self.renderer.engine = Engine::default();
        }
        if !self.active() && (changed || (self.restoring && self.next.is_none_or(|at| now >= at))) {
            let result = self.release();
            self.next = result.is_err().then(|| now + RETRY);
            return Some(result);
        }
        None
    }

    fn frame(&mut self, now: Instant, sound: Option<&Sound>) -> Option<Result<(), String>> {
        let (s, silent) = self.settings.as_ref()?;
        if let Some(sound) = sound.filter(|_| !*silent) {
            self.renderer.observe(sound);
        }
        if !self.dirty && self.next.is_none_or(|at| now < at) {
            return None;
        }
        self.dirty = false;
        let t = now
            .saturating_duration_since(*self.started.get_or_insert(now))
            .as_secs_f64();
        let pixels = if self.blocked {
            [[0; 3]; 12]
        } else {
            self.renderer.render(s, *silent, t)
        };
        let animated = !self.blocked && !self.renderer.settled(s, *silent);
        let interval = Duration::from_secs_f64(1. / f64::from(s.fps.clamp(20, 30)));
        let result = self.show(&pixels);
        self.next = if result.is_err() {
            Some(now + RETRY)
        } else {
            animated.then(|| now + interval)
        };
        Some(result)
    }
}

impl Output {
    pub fn discover(_sys: &Path) -> Self {
        #[cfg(target_os = "linux")]
        return Self::new(Backend::discover(
            crate::hardware::station_model().id,
            _sys,
            Path::new("/sys/class/graphics"),
            Path::new("/dev"),
        ));
        #[cfg(not(target_os = "linux"))]
        Self::default()
    }

    // Count physical colour channels separately from the driver's sync controls.
    pub fn channels(&self) -> usize {
        self.backend.as_ref().map_or(0, |dev| {
            dev.nodes.iter().filter(|p| {
                p.file_name().is_some_and(|n| !n.to_string_lossy().contains("sync"))
            }).count()
        })
    }

    pub fn supported(&self) -> bool {
        self.backend.is_some()
    }

    pub fn update(&mut self, now: Instant) -> bool {
        if !self.supported() {
            return false;
        }
        let owned = self.fenced();
        let _ = self.configure(crate::ambilight::current(), now);
        owned && !self.fenced()
    }

    pub fn tick(&mut self, now: Instant, sound: Option<&Sound>) {
        if let Some(result) = self.frame(now, sound) {
            self.result = Some(result);
            self.report_at = None;
        }
        // Confirm cached output without re-rendering static frames or touching fb0.
        if let Some(result) = self
            .result
            .as_ref()
            .filter(|_| self.report_at.is_none_or(|at| now >= at))
        {
            self.report(result);
            self.report_at = Some(now + HEARTBEAT);
        }
    }

    fn report(&self, result: &Result<(), String>) {
        let enabled = result.is_ok() && !self.blocked && self.active();
        if let Some((settings, silent)) = &self.settings {
            crate::ambilight::report(
                settings,
                *silent,
                &self.renderer.audio,
                enabled,
                result.as_ref().err().map(String::as_str),
            );
        }
    }
}

impl super::Leds {
    pub(crate) fn ambilight_available(&self) -> bool {
        self.inner.st.lock().unwrap().rear.supported()
    }

    /// Supplied by music_art::follow even when the clock, not the EQ, is selected.
    pub(crate) fn set_ambilight_track(&self, playing: bool, cover: &[crate::led_midi::Rgb]) {
        let mut st = self.inner.st.lock().unwrap();
        if !st.rear.supported() {
            return;
        }
        if st.rear.renderer.audio.playing != playing {
            st.rear.next = None;
            st.rear.dirty = true;
            if !playing {
                st.rear.renderer.observe(&Sound::default());
            }
            self.inner.wake.notify_one();
        }
        st.rear.renderer.track(playing, cover);
    }
}
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    fn fixture() -> (std::path::PathBuf, Backend) {
        let root = std::env::temp_dir().join(format!(
            "ambilight-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let sys = root.join("leds");
        let graphics = root.join("graphics/fb0");
        let dev = root.join("dev");
        std::fs::create_dir_all(&graphics).unwrap();
        std::fs::create_dir_all(&dev).unwrap();
        for (attr, value) in [
            ("name", "ambilight"),
            ("virtual_size", "12,1"),
            ("stride", "72"),
            ("bits_per_pixel", "48"),
        ] {
            std::fs::write(graphics.join(attr), value).unwrap();
        }
        std::fs::write(dev.join("fb0"), [7u8; 72]).unwrap();
        for name in [
            "orion:ambilight0:red",
            "orion:ambilight0:green",
            "orion:ambilight0:blue",
            "orion:ambilight0:white",
            "orion:ambilight:sync",
        ] {
            let p = sys.join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("brightness"), "17").unwrap();
            std::fs::write(p.join("max_brightness"), "255").unwrap();
            std::fs::write(p.join("trigger"), "none [original]").unwrap();
        }
        let backend = Backend::discover("station3", &sys, &root.join("graphics"), &dev).unwrap();
        (root, backend)
    }

    #[test]
    fn ambilight_native_off_does_not_restore_legacy_backlight() {
        use super::super::{Chan, Inner, Leds, tests::state_with_clock};
        let (root, dev) = fixture();
        let red = root.join("leds/orion:ambilight0:red");
        let path = red.join("brightness");
        fs::write(red.join("trigger"), "[none]").unwrap();
        let mut st = state_with_clock(vec![]);
        st.rear = Output::new(Some(dev));
        st.chans.push(Chan {
            path: path.clone(),
            color: "red".into(),
            color_idx: 0,
            group: 0,
            max: 255,
            last: -1,
            trig: String::new(),
        });
        st.groups = 1;
        let leds = Leds {
            inner: Arc::new(Inner {
                events: Default::default(),
                st: std::sync::Mutex::new(st),
                wake: std::sync::Condvar::new(),
                source: Box::new(crate::settings::default_led),
            }),
        };
        let status = leds.hardware_status();
        assert_eq!(status["ambilight_available"], true);
        assert_eq!(status["ambilight_chans"], 4);
        assert!(leds.toggle_backlight());
        assert_ne!(fs::read_to_string(&path).unwrap(), "0");
        let mut st = leds.inner.st.lock().unwrap();
        st.begin_idle_overlay();

        let s = Settings::parse(&serde_json::json!({"enabled":true})).unwrap();
        let now = Instant::now();
        st.rear.configure(Some((Arc::new(s), false)), now);
        st.frame();
        assert!(st.rear.fenced());
        assert!(!st.backlight);
        st.rear.configure(None, now).unwrap().unwrap();
        st.finish_idle_overlay();
        st.paint_backlight();
        assert_eq!(fs::read_to_string(&path).unwrap(), "0");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambilight_frame_is_bgr16_and_release_restores_exact_snapshot() {
        let (root, mut dev) = fixture();
        dev.acquire().unwrap();
        let white = root.join("leds/orion:ambilight0:white/brightness");
        let trigger = root.join("leds/orion:ambilight0:red/trigger");
        assert_eq!(fs::read_to_string(&white).unwrap(), "0");
        assert_eq!(fs::read_to_string(&trigger).unwrap(), "ledfb-ambilight");
        dev.write_frame(&[[255, 128, 1]; 12]).unwrap();
        assert_eq!(fs::read(&dev.fb).unwrap(), [2, 0, 0, 1, 254, 1].repeat(12));
        dev.restore().unwrap();
        assert_eq!(fs::read(&dev.fb).unwrap(), [7; 72]);
        assert_eq!(fs::read_to_string(&white).unwrap(), "17");
        assert_eq!(fs::read_to_string(&trigger).unwrap(), "original");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn ambilight_physical_gate_survives_disable_and_failed_restore_keeps_fence() {
        let (root, dev) = fixture();
        let fb = dev.fb.clone();
        let mut output = Output::new(Some(dev));
        let pixel = [[255; 3]; 12];
        output.show(&pixel).unwrap();
        assert!(output.fenced());
        assert!(!output.toggle());
        output.show(&pixel).unwrap();
        assert_eq!(fs::read(&fb).unwrap(), [0; 72]);
        fs::remove_file(&fb).unwrap();
        assert!(output.release().is_err());
        assert!(output.fenced());
        fs::write(&fb, [1; 72]).unwrap();
        output.release().unwrap();
        assert!(!output.fenced());
        assert_eq!(fs::read(&fb).unwrap(), [7; 72]);
        output.show(&pixel).unwrap();
        assert_eq!(fs::read(&fb).unwrap(), [0; 72]);
        assert!(output.toggle());
        output.show(&pixel).unwrap();
        assert_ne!(fs::read(&fb).unwrap(), [0; 72]);
        output.release().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn ambilight_ownership_fences_mode_overlay_and_trigger_writes() {
        use super::super::{Chan, Mode, tests::state_with_clock};
        let (root, dev) = fixture();
        let mut st = state_with_clock(vec![]);
        st.rear = Output::new(Some(dev));
        let red = root.join("leds/orion:ambilight0:red");
        st.chans.push(Chan {
            path: red.join("brightness"),
            color: "red".into(),
            color_idx: 0,
            group: 0,
            max: 255,
            last: -1,
            trig: String::new(),
        });
        st.groups = 1;
        st.begin_idle_overlay();
        st.rear.show(&[[70; 3]; 12]).unwrap();
        st.take_triggers();
        st.backlight = true;
        st.paint_backlight();
        st.clear_backlight();
        st.mode = Mode::Listening;
        st.frame();
        let inner = super::super::Inner {
            events: Default::default(),
            st: std::sync::Mutex::new(st),
            wake: std::sync::Condvar::new(),
            source: Box::new(crate::settings::default_led),
        };
        inner.set_inner(Mode::Off, true);
        let mut st = inner.st.lock().unwrap();
        st.finish_idle_overlay();
        assert_eq!(
            super::super::clear_sysfs_boot_leds(&root.join("leds"), true),
            0
        );
        fs::write(root.join("graphics/fb0/name"), "led ambilight").unwrap();
        assert_eq!(
            super::super::clear_led_framebuffers(&root.join("graphics"), &root.join("dev"), true),
            0
        );
        assert_eq!(fs::read(root.join("dev/fb0")).unwrap(), [140, 0].repeat(36));
        assert_eq!(
            fs::read_to_string(red.join("trigger")).unwrap(),
            "ledfb-ambilight"
        );
        assert_eq!(fs::read_to_string(red.join("brightness")).unwrap(), "17");
        st.rear.release().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambilight_release_with_original_trigger_none_leaves_strip_dark() {
        let (root, mut dev) = fixture();
        let fb = dev.fb.clone();
        // No firmware trigger was driving the strip before we took it.
        for node in &dev.nodes {
            fs::write(node.join("trigger"), "none").unwrap();
            fs::write(node.join("brightness"), "14").unwrap();
        }
        dev.acquire().unwrap();
        dev.write_frame(&[[255; 3]; 12]).unwrap();
        dev.restore().unwrap();
        for node in &dev.nodes {
            assert_eq!(fs::read_to_string(node.join("trigger")).unwrap(), "none");
            assert_eq!(fs::read_to_string(node.join("brightness")).unwrap(), "0");
        }
        assert_eq!(fs::read(&fb).unwrap(), [7; 72]);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn ambilight_static_sleeps_and_does_not_rewrite_identical_frames() {
        let (root, dev) = fixture();
        let fb = dev.fb.clone();
        let mut output = Output::new(Some(dev));
        let now = Instant::now();
        let s = Arc::new(Settings {
            enabled: true,
            scene: "static".into(),
            ..Default::default()
        });
        output.configure(Some((s.clone(), false)), now);
        output.tick(now, None);
        assert_eq!(output.wait(now, Duration::from_secs(1)), HEARTBEAT);
        assert!(output.next.is_none());
        fs::write(&fb, [11; 72]).unwrap();
        output.tick(now + HEARTBEAT, None);
        assert_eq!(output.report_at, Some(now + HEARTBEAT * 2));
        assert_eq!(fs::read(&fb).unwrap(), [11; 72]);
        // A new settings snapshot with the same pixels must not write fb0.
        let later = now + Duration::from_secs(1);
        output.configure(Some((Arc::new((*s).clone()), false)), later);
        output.frame(later, None).unwrap().unwrap();
        assert_eq!(fs::read(&fb).unwrap(), [11; 72]);
        output.release().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambilight_retries_failed_static_acquire_and_release() {
        let (root, dev) = fixture();
        let fb = dev.fb.clone();
        let mut output = Output::new(Some(dev));
        let now = Instant::now();
        let s = Arc::new(Settings {
            enabled: true,
            scene: "static".into(),
            ..Default::default()
        });
        fs::remove_file(&fb).unwrap();
        output.configure(Some((s, false)), now);
        assert!(output.frame(now, None).unwrap().is_err());
        fs::write(&fb, [7; 72]).unwrap();
        assert!(output.frame(now + RETRY / 2, None).is_none());
        output.frame(now + RETRY, None).unwrap().unwrap();
        assert!(output.fenced());
        fs::remove_file(&fb).unwrap();
        assert!(output.configure(None, now + RETRY).unwrap().is_err());
        assert!(output.fenced());
        fs::write(&fb, [11; 72]).unwrap();
        assert!(output.configure(None, now + RETRY + RETRY / 2).is_none());
        output.configure(None, now + RETRY * 2).unwrap().unwrap();
        assert!(!output.fenced());
        assert_eq!(fs::read(&fb).unwrap(), [7; 72]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambilight_music_wakes_a_settled_static_scene_and_settles_again() {
        use super::super::{Inner, Leds, tests::state_with_clock};
        let (root, dev) = fixture();
        let mut st = state_with_clock(vec![]);
        st.rear = Output::new(Some(dev));
        let now = Instant::now();
        let s = Arc::new(Settings {
            enabled: true,
            scene: "static".into(),
            ..Default::default()
        });
        st.rear.configure(Some((s, false)), now);
        st.rear.tick(now, None);
        assert!(st.rear.next.is_none());
        let leds = Leds {
            inner: Arc::new(Inner {
                events: Default::default(),
                st: std::sync::Mutex::new(st),
                wake: std::sync::Condvar::new(),
                source: Box::new(crate::settings::default_led),
            }),
        };
        leds.set_ambilight_track(true, &[]);
        {
            let mut st = leds.inner.st.lock().unwrap();
            assert!(st.rear.needs_audio() && st.rear.dirty);
            st.rear.tick(now + HEARTBEAT, Some(&Sound::default()));
            assert!(st.rear.next.is_some());
        }
        leds.set_ambilight_track(false, &[]);
        let mut st = leds.inner.st.lock().unwrap();
        for i in 2..20 {
            st.rear.tick(now + HEARTBEAT * i, None);
        }
        assert!(st.rear.next.is_none());
        st.rear.release().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambilight_obeys_fps_and_releases_when_disabled() {
        let (root, dev) = fixture();
        let fb = dev.fb.clone();
        let mut output = Output::new(Some(dev));
        let now = Instant::now();
        let s = Arc::new(Settings {
            enabled: true,
            fps: 25,
            ..Default::default()
        });
        assert!(output.configure(Some((s.clone(), false)), now).is_none());
        output.frame(now, None).unwrap().unwrap();
        assert!(output.fenced());
        assert_eq!(
            output.wait(now, Duration::from_secs(1)),
            Duration::from_millis(40)
        );
        fs::write(&fb, [11; 72]).unwrap();
        assert!(output.configure(Some((s, false)), now).is_none());
        assert!(
            output
                .frame(now + Duration::from_millis(10), None)
                .is_none()
        );
        assert_eq!(fs::read(&fb).unwrap(), [11; 72]);
        output
            .configure(None, now + Duration::from_millis(11))
            .unwrap()
            .unwrap();
        assert!(!output.fenced());
        assert_eq!(fs::read(&fb).unwrap(), [7; 72]);
        fs::remove_dir_all(root).unwrap();
    }
}
#[cfg(test)]
mod audio_tests {
    use super::*;
    #[test]
    fn ambilight_counts_beats_between_frames_and_silent_trial_ignores_playback() {
        let mut r = Renderer::default();
        r.track(true, &[[1., 0.5, 0.]]);
        r.observe(&Sound {
            beat: true,
            ..Default::default()
        });
        r.observe(&Sound {
            loud: 0.6,
            bands: [0.3; 12],
            ..Default::default()
        });
        assert_eq!(r.audio.beat_count, 1);
        assert_eq!(r.audio.level, 0.6);
        assert_eq!(r.audio.cover[0].g, 128);
        assert!(r.audio.playing);
        let s = Settings {
            enabled: true,
            ..Default::default()
        };
        let expected = Settings {
            scene: "music".into(),
            idle_scene: "music".into(),
            music_shape: "gradient".into(),
            music_react: 0.,
            auto_music: false,
            ..s.clone()
        };
        let trial = r.render(&expected, true, 0.);
        assert_ne!(trial, [[0; 3]; 12]);
        assert_eq!(
            trial,
            collapse24(&Engine::default().frame24(&expected, 0., &Spectrum::default()))
        );
        assert_eq!(s.scene, "candle");
        assert_eq!(r.audio.beat_count, 1);
    }
}
