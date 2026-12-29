//! Temporary, exclusive plugin frames for the physical three-zone Lite 2 ring.
//! All state (including handoff) lives under the LED renderer's existing mutex.
use super::{GLOBAL, Leds, Mode, St};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const MAX_FPS: u64 = 20;
pub(crate) const MIN_TTL_MS: u64 = 1000 / MAX_FPS;
pub(crate) const MAX_TTL_MS: u64 = 2_000;

#[derive(Clone, Copy)]
pub(super) struct Lease {
    owner: u64, // Issued by the host for one runtime, never taken from plugin input.
    until: Instant,
}

#[derive(Default)]
pub(super) struct Ring {
    pub(super) lease: Option<Lease>,
    next_frame: Option<Instant>, // Ring-wide, including after release/expiry/reload.
    pub(super) alice_music: bool,
    pub(super) initialized: bool,
    pub(super) volume_until: Option<Instant>,
    timer_checked: Option<(Instant, bool)>,
}

// Real sysfs renders the selected trigger as `[none]`; simple driver shims
// can expose just `none`. An unreadable or newly reattached trigger is never ours.
pub(super) fn detached(c: &super::Chan) -> bool {
    std::fs::read_to_string(c.path.with_file_name("trigger"))
        .is_ok_and(|s| s.trim() == "none" || super::current_trigger(&s) == "none")
}

fn capabilities(ready: bool, supported: bool) -> Value {
    json!({"ready": ready, "supported": supported, "zones": if supported {3} else {0}, "max_fps": MAX_FPS,
           "min_ttl_ms": MIN_TTL_MS, "max_ttl_ms": MAX_TTL_MS})
}

pub(crate) fn plugin_ring_capabilities() -> Value {
    let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) else {
        return capabilities(false, false);
    };
    let st = inner.st.lock().unwrap();
    let supported = st.plum_ring();
    capabilities(!supported || st.midi.plugin_ring.initialized, supported)
}

impl St {
    pub(super) fn plugin_ring_wait(&self, now: Instant, usual: Duration) -> Duration {
        self.midi
            .plugin_ring
            .lease
            .map_or(usual, |l| usual.min(l.until.saturating_duration_since(now)))
    }

    fn plugin_timer_busy(&mut self, now: Instant) -> bool {
        // Clock/countdown callbacks may copy the timer list. Don't poll on
        // unrelated frames or repeatedly on every plugin request.
        if let Some((at, busy)) = self.midi.plugin_ring.timer_checked
            && now.saturating_duration_since(at) < Duration::from_millis(100)
        {
            return busy;
        }
        let busy = self
            .clock_fn
            .as_ref()
            .and_then(|f| f())
            .is_some_and(|r| r.timer || r.timer_elapsed.is_some())
            || self.countdown_fn.as_ref().and_then(|f| f()).is_some();
        self.midi.plugin_ring.timer_checked = Some((now, busy));
        busy
    }

    fn plugin_ring_allowed(&mut self, now: Instant) -> bool {
        !self.off
            && !self.stopped
            && self.mode == Mode::Off
            && self.phase == Mode::Off
            && !self.muted
            && !self.alice_owns_ring(now)
            && !self.firmware_music
            && !self.midi.plugin_ring.alice_music
            && !self.midi.alice_timer
            && !self.midi.timer_signal
            && self.vol_flash.is_none()
            && self.midi.plugin_ring.volume_until.is_none_or(|t| t <= now)
            && self.lamp.is_none()
            && self.ring_clip.is_none()
            && self.stopwatch.is_none()
            && !self.plugin_timer_busy(now)
    }

    pub(super) fn drop_plugin_ring(&mut self) {
        if self.midi.plugin_ring.lease.is_some() {
            self.finish_idle_overlay();
        }
    }

    pub(super) fn expire_plugin_ring(&mut self, now: Instant) {
        if let Some(lease) = self.midi.plugin_ring.lease
            && (now >= lease.until || !self.plugin_ring_allowed(now))
        {
            self.drop_plugin_ring();
        }
    }

    fn submit_plugin_ring(
        &mut self,
        owner: u64,
        zones: [[u8; 3]; 3],
        ttl_ms: u64,
        now: Instant,
    ) -> Result<(), &'static str> {
        if !(MIN_TTL_MS..=MAX_TTL_MS).contains(&ttl_ms) {
            return Err("invalid_ttl");
        }
        if !self.plum_ring() {
            return Err("unsupported");
        }
        if !self.midi.plugin_ring.initialized {
            return Err("not_ready");
        }
        self.expire_plugin_ring(now);
        if self
            .midi
            .plugin_ring
            .lease
            .is_some_and(|lease| lease.owner != owner)
        {
            return Err("busy");
        }
        if self.midi.plugin_ring.next_frame.is_some_and(|at| now < at) {
            return Err("rate_limited");
        }
        self.midi.plugin_ring.next_frame = Some(now + Duration::from_millis(MIN_TTL_MS));
        if self.midi.plugin_ring.lease.is_none() {
            // Recheck the timer on first acquisition, not from a previous lease.
            self.midi.plugin_ring.timer_checked = None;
        }
        if !self.plugin_ring_allowed(now) {
            return Err("system_busy");
        }
        let pixels = zones.map(|rgb| {
            let [r, g, b] = rgb.map(|c| f64::from(c) / 255.0);
            let (r, g, b) = self.matrix.apply(r, g, b);
            [r, g, b]
        });
        if !self.begin_plum_overlay() {
            return Err("unavailable");
        }
        self.midi.plugin_ring.lease = Some(Lease {
            owner,
            until: now + Duration::from_millis(ttl_ms),
        });
        if !self.chans.iter().all(detached) {
            self.finish_idle_overlay();
            // Avoid immediate reacquisition when firmware preempted the overlay.
            self.midi.plum_retry_at = Some(now + Duration::from_secs(2));
            return Err("system_busy");
        }
        if !self.write_plum_zones(pixels, self.bright_k.clamp(0.0, 1.0)) {
            return Err("unavailable");
        }
        Ok(())
    }

    fn release_plugin_owner(&mut self, owner: u64) -> bool {
        if !self
            .midi
            .plugin_ring
            .lease
            .is_some_and(|l| l.owner == owner)
        {
            return false;
        }
        self.drop_plugin_ring();
        true
    }
}

pub(crate) fn plugin_ring_frame(
    owner: u64,
    zones: [[u8; 3]; 3],
    ttl_ms: u64,
) -> Result<(), &'static str> {
    let inner = GLOBAL
        .get()
        .and_then(std::sync::Weak::upgrade)
        .ok_or("unsupported")?;
    let mut st = inner.st.lock().unwrap();
    let previous_deadline = st.midi.plugin_ring.lease.map(|l| l.until);
    let result = st.submit_plugin_ring(owner, zones, ttl_ms, Instant::now());
    let deadline = st.midi.plugin_ring.lease.map(|l| l.until);
    // The hardware already holds the submitted frame. Only wake the existing
    // renderer if it needs to release sooner, or resume its built-in effects.
    if previous_deadline.is_none() != deadline.is_none() || deadline < previous_deadline {
        inner.wake.notify_one();
    }
    result
}

pub(crate) fn plugin_ring_release(owner: u64) -> bool {
    let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) else {
        return false;
    };
    let released = inner.st.lock().unwrap().release_plugin_owner(owner);
    if released {
        inner.wake.notify_one();
    }
    released
}

pub(super) fn transport_stopped() {
    if let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) {
        inner.st.lock().unwrap().drop_plugin_ring();
        inner.wake.notify_one();
    }
}

impl Leds {
    pub(crate) fn release_plugin_on_playback_stop(&self) {
        self.inner.st.lock().unwrap().drop_plugin_ring();
        self.inner.wake.notify_one();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::led::{
        ClockReading,
        tests::{cleanup_plum_fixture, plum_fixture},
    };
    use std::{
        fs,
        path::Path,
        sync::{Arc, Barrier},
        thread,
    };

    const COLORS: [[u8; 3]; 3] = [[255, 0, 0], [0, 255, 0], [0, 0, 255]];
    fn original_values(dir: &Path) {
        for g in 1..=3 {
            for color in ["red", "green", "blue"] {
                let node = dir.join(format!("plum:{color}:ring{g}"));
                assert_eq!(
                    super::super::read_int(&node.join("brightness")),
                    if color == "red" { 23 } else { 0 }
                );
                assert_eq!(
                    fs::read_to_string(node.join("trigger")).unwrap(),
                    if color == "red" {
                        "[none] led_ring_fb"
                    } else {
                        "led_ring_fb"
                    }
                );
            }
        }
        for node in ["plum:red:mute", "plum:white:clock-a1", "plum:sync:clock-0"] {
            assert_eq!(
                super::super::read_int(&dir.join(node).join("brightness")),
                77
            );
        }
    }

    #[test]
    fn plugin_ring_exact_zones_bounds_rate_and_physical_handoff() {
        let (dir, leds) = plum_fixture();
        let mut st = leds.inner.st.lock().unwrap();
        let t = Instant::now();
        assert_eq!(st.submit_plugin_ring(1, COLORS, 49, t), Err("invalid_ttl"));
        assert_eq!(
            st.submit_plugin_ring(1, COLORS, 2_001, t),
            Err("invalid_ttl")
        );
        assert_eq!(st.submit_plugin_ring(1, COLORS, 2_000, t), Ok(()));
        for c in &st.chans {
            let val = super::super::read_int(&c.path);
            assert_eq!(val > 0, c.group == c.color_idx, "{}", c.path.display());
        }
        // A conflicting writer and an early renewal cannot replace/extend the lease.
        assert_eq!(st.submit_plugin_ring(2, COLORS, 2_000, t), Err("busy"));
        assert_eq!(
            st.submit_plugin_ring(1, COLORS, 2_000, t + Duration::from_millis(49)),
            Err("rate_limited")
        );
        assert!(!st.release_plugin_owner(2));
        assert!(st.release_plugin_owner(1));
        assert!(!st.release_plugin_owner(1));
        assert_eq!(
            st.submit_plugin_ring(2, COLORS, 50, t + Duration::from_millis(49)),
            Err("rate_limited")
        );
        original_values(&dir);
        drop(st);
        cleanup_plum_fixture(dir, leds);
    }

    #[test]
    fn plugin_ring_actual_led_loop_expires_without_any_more_plugin_calls() {
        let (dir, leds) = plum_fixture();
        leds.inner
            .st
            .lock()
            .unwrap()
            .submit_plugin_ring(7, COLORS, 50, Instant::now())
            .unwrap();
        leds.inner.wake.notify_one();
        let limit = Instant::now() + Duration::from_secs(2);
        while leds
            .inner
            .st
            .lock()
            .unwrap()
            .midi
            .plugin_ring
            .lease
            .is_some()
        {
            assert!(
                Instant::now() < limit,
                "idle LED thread failed to release lease"
            );
            thread::sleep(Duration::from_millis(5));
        }
        original_values(&dir);
        cleanup_plum_fixture(dir, leds);
    }

    #[test]
    fn plugin_ring_fresh_requests_cannot_preempt_system_owners() {
        for state in [
            "listening",
            "thinking",
            "speaking",
            "alarm",
            "error",
            "off",
            "mute",
            "alice",
            "stock",
            "timer",
            "alice_timer",
            "countdown",
            "volume",
        ] {
            let (dir, leds) = plum_fixture();
            let mut st = leds.inner.st.lock().unwrap();
            let t = Instant::now();
            st.submit_plugin_ring(13, COLORS, 1_000, t).unwrap();
            match state {
                "listening" => st.phase = Mode::Listening,
                "thinking" => st.mode = Mode::Thinking,
                "speaking" => st.mode = Mode::Speaking,
                "alarm" => st.mode = Mode::Alarm,
                "error" => st.mode = Mode::Error,
                "off" => st.off = true,
                "mute" => st.muted = true,
                "alice" => st.alice_active_until = Some(t + Duration::from_secs(5)),
                "stock" => st.midi.plugin_ring.alice_music = true,
                "timer" => {
                    st.clock_fn = Some(Box::new(|| {
                        Some(ClockReading {
                            hh: 0,
                            mm: 1,
                            brightness: 50,
                            dot: None,
                            timer: true,
                            preview: false,
                            auto_ceiling: 100,
                            timer_elapsed: None,
                        })
                    }))
                }
                "alice_timer" => st.midi.alice_timer = true,
                "countdown" => st.countdown_fn = Some(Box::new(|| Some(Duration::from_secs(2)))),
                "volume" => st.midi.plugin_ring.volume_until = Some(t + Duration::from_secs(1)),
                _ => unreachable!(),
            }
            let after = t + Duration::from_millis(120);
            st.expire_plugin_ring(after);
            assert!(st.midi.plugin_ring.lease.is_none(), "{state}");
            assert_eq!(
                st.submit_plugin_ring(13, COLORS, 1_000, after),
                Err("system_busy"),
                "{state}"
            );
            original_values(&dir);
            drop(st);
            cleanup_plum_fixture(dir, leds);
        }
    }

    #[test]
    fn plugin_ring_system_entry_points_revoke_the_actual_lease() {
        for action in ["mute", "activate", "timer", "alarm", "stock", "plugin-stop"] {
            let (dir, leds) = plum_fixture();
            leds.inner
                .st
                .lock()
                .unwrap()
                .submit_plugin_ring(4, COLORS, 2_000, Instant::now())
                .unwrap();
            match action {
                "mute" => leds.set_muted(true),
                "activate" => leds.set(Mode::Listening),
                "timer" => leds.set_alice_timer(true),
                "alarm" => leds.set(Mode::Alarm),
                // Stock music wins even if stock visualizations are off.
                "stock" => leds.set_firmware(false, true),
                "plugin-stop" => leds.release_plugin_on_playback_stop(),
                _ => unreachable!(),
            }
            assert!(
                leds.inner
                    .st
                    .lock()
                    .unwrap()
                    .midi
                    .plugin_ring
                    .lease
                    .is_none(),
                "{action}"
            );
            if matches!(action, "timer" | "stock" | "plugin-stop") {
                original_values(&dir);
            }
            cleanup_plum_fixture(dir, leds);
        }
    }

    #[test]
    fn plugin_ring_two_concurrent_runtimes_one_winner_and_stop_restores() {
        let (dir, leds) = plum_fixture();
        let barrier = Arc::new(Barrier::new(2));
        let run = |owner| {
            let leds = leds.clone();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                leds.inner.st.lock().unwrap().submit_plugin_ring(
                    owner,
                    COLORS,
                    2_000,
                    Instant::now(),
                )
            })
        };
        let (a, b) = (run(10), run(20));
        let outcomes = [a.join().unwrap(), b.join().unwrap()];
        assert!(outcomes.contains(&Ok(())) && outcomes.contains(&Err("busy")));
        leds.release_plugin_on_playback_stop();
        original_values(&dir);
        cleanup_plum_fixture(dir, leds);
    }

    #[test]
    fn plugin_ring_fails_closed_for_wrong_layout_and_rejected_driver() {
        let (dir, leds) = plum_fixture();
        let mut st = leds.inner.st.lock().unwrap();
        let t = Instant::now();
        st.midi.plugin_ring.initialized = false;
        assert_eq!(st.submit_plugin_ring(1, COLORS, 100, t), Err("not_ready"));
        st.midi.plugin_ring.initialized = true;
        let ch = st.chans.pop().unwrap();
        assert_eq!(st.submit_plugin_ring(1, COLORS, 100, t), Err("unsupported"));
        assert_eq!(capabilities(true, st.plum_ring())["zones"], 0);
        st.chans.push(ch);
        let bad = dir.join("plum:blue:ring2/trigger");
        fs::write(&bad, "none [unknown]").unwrap();
        assert_eq!(st.submit_plugin_ring(1, COLORS, 100, t), Err("unavailable"));
        assert_eq!(fs::read_to_string(bad).unwrap(), "none [unknown]");
        assert!(st.midi.plugin_ring.lease.is_none() && st.idle_overlay.is_none());
        drop(st);
        cleanup_plum_fixture(dir, leds);
    }

    #[test]
    fn plugin_ring_external_retake_preserves_new_trigger_and_brightness() {
        for renew in [false, true] {
            let (dir, leds) = plum_fixture();
            let mut st = leds.inner.st.lock().unwrap();
            let t = Instant::now();
            st.submit_plugin_ring(1, COLORS, 1000, t).unwrap();
            let foreign = dir.join("plum:green:ring2");
            fs::write(foreign.join("trigger"), "none [led_ring_fb]").unwrap();
            fs::write(foreign.join("brightness"), "57").unwrap();
            if renew {
                assert_eq!(
                    st.submit_plugin_ring(1, COLORS, 1000, t + Duration::from_millis(50)),
                    Err("system_busy")
                );
            } else {
                assert!(st.release_plugin_owner(1));
            }
            assert!(st.midi.plugin_ring.lease.is_none());
            assert_eq!(
                fs::read_to_string(foreign.join("trigger")).unwrap(),
                "none [led_ring_fb]"
            );
            assert_eq!(
                fs::read_to_string(foreign.join("brightness")).unwrap(),
                "57"
            );
            assert_eq!(
                fs::read_to_string(dir.join("plum:blue:ring2/trigger")).unwrap(),
                "led_ring_fb"
            );
            drop(st);
            cleanup_plum_fixture(dir, leds);
        }
    }

    #[test]
    fn plugin_ring_write_failure_drops_the_lease_and_restores_triggers() {
        let (dir, leds) = plum_fixture();
        let mut st = leds.inner.st.lock().unwrap();
        let t = Instant::now();
        st.submit_plugin_ring(1, COLORS, 1000, t).unwrap();
        // A directory in place of brightness reliably fails writes, including as root.
        let bad = dir.join("plum:blue:ring3/brightness");
        fs::remove_file(&bad).unwrap();
        fs::create_dir(&bad).unwrap();
        assert_eq!(
            st.submit_plugin_ring(1, [[0; 3]; 3], 1000, t + Duration::from_millis(50)),
            Err("unavailable")
        );
        assert!(st.midi.plugin_ring.lease.is_none() && st.idle_overlay.is_none());
        assert_eq!(
            fs::read_to_string(bad.with_file_name("trigger")).unwrap(),
            "led_ring_fb"
        );
        drop(st);
        cleanup_plum_fixture(dir, leds);
    }
}
