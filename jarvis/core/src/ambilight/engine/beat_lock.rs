//! Every music animation must glow smoothly and accent strong/weak beats,
//! never strobe or go dark between hits.
use crate::ambilight::engine::{Engine, Settings, Spectrum, collapse24, render24};
use serde_json::json;

fn settings(motion: &str, sync: &str) -> Settings {
    Settings::parse(&json!({
        "enabled": true, "scene": "music", "auto_music": false,
        "music_shape": "solid", "music_motion": motion,
        "music_anim_colors": ["#ffffff", "#ffffff"],
        "music_sync": sync, "music_react": 1., "music_sensitivity": 1.,
        "music_smooth": 0.12, "brightness": 1., "gamma": 1., "fps": 30,
        "idle_scene": "off"
    }))
    .unwrap()
}

fn steady(level: f64) -> Spectrum {
    Spectrum {
        available: true,
        playing: true,
        bands: [level; 12],
        peaks: [level; 12],
        bass: level,
        kick: 0.,
        level,
        ..Default::default()
    }
}

fn white(frame: [[u8; 3]; 24]) -> u8 {
    collapse24(&frame)[0][0]
}

#[test]
fn animation_glows_between_beats_and_accentuates_hits() {
    for sync in ["beat", "energy"] {
        for motion in ["static", "wave", "breathe", "flash", "flow", "spectrum"] {
            let s = settings(motion, sync);
            let mut engine = Engine::default();
            let mut a = steady(0.5);
            // Warm up past the first-frame snap, then read the base glow.
            engine.frame24(&s, 0., &a);
            let base = white(engine.frame24(&s, 0.2, &a));
            assert!(
                base > 40,
                "{sync} {motion}: base glow {base} must not be dark"
            );

            let mut hit = a.clone();
            hit.kick = 1.;
            let peak = white(engine.frame24(&s, 0.3, &hit));
            assert!(
                peak > base + 10,
                "{sync} {motion}: hit {peak} must be brighter than base {base}"
            );
            // Decay back to the same continuous base, not to black.
            a.kick = 0.;
            engine.frame24(&s, 0.45, &a);
            let after = white(engine.frame24(&s, 0.8, &a));
            assert!(
                after >= base.saturating_sub(8) && after > 40,
                "{sync} {motion}: after hit {after} must return to glow {base}"
            );
        }
    }
}

#[test]
fn no_motion_has_a_hard_strobe_step() {
    // With steady loud music and constant beat counter, frames over two seconds
    // must stay within a narrow band and never drop to a strobe floor.
    for motion in ["static", "wave", "breathe", "flash", "flow", "spectrum"] {
        let s = settings(motion, "energy");
        let mut engine = Engine::default();
        let a = steady(0.8);
        engine.frame24(&s, 0., &a);
        let mut values = Vec::new();
        for i in 1..=60 {
            values.push(white(engine.frame24(&s, i as f64 / 30., &a)));
        }
        let max = *values.iter().max().unwrap();
        let min = *values.iter().min().unwrap();
        assert!(max > 80, "{motion}: too dark {max}");
        assert!(
            u32::from(min) * 2 >= u32::from(max),
            "{motion}: strobe-like drop min={min} max={max}"
        );
        let largest_step = values
            .windows(2)
            .map(|p| p[0].abs_diff(p[1]))
            .max()
            .unwrap();
        assert!(
            largest_step <= 12,
            "{motion}: abrupt frame step {largest_step}"
        );
    }
}

#[test]
fn counter_edges_add_a_pulse_without_inventing_hits() {
    let s = settings("static", "energy");
    let mut engine = Engine::default();
    let mut a = steady(0.5);
    a.beat_count = 7;
    let base = white(engine.frame24(&s, 0., &a));
    // Duplicate counter must not create a new accent.
    let duplicate = white(engine.frame24(&s, 0.03, &a));
    assert!(duplicate.abs_diff(base) <= 2, "{duplicate} vs {base}");
    // A real edge brightens the next frame.
    a.beat_count = 8;
    let hit = white(engine.frame24(&s, 0.06, &a));
    assert!(hit > duplicate + 8, "edge {hit} vs {duplicate}");
    // Losing the counter or pausing resets the baseline: recovery is not a hit.
    a.beat_count = 9;
    a.available = false;
    engine.frame24(&s, 0.1, &a);
    a.available = true;
    a.beat_count = 30;
    let recovered = white(engine.frame24(&s, 0.5, &a));
    let later = white(engine.frame24(&s, 0.6, &a));
    assert!(
        recovered.abs_diff(later) <= 4,
        "recovery must not create a hit: {recovered} vs {later}"
    );
}

#[test]
fn smoothing_slider_controls_glide_speed() {
    let mut fast = settings("static", "energy");
    fast.music_smooth = 0.06;
    let mut slow = settings("static", "energy");
    slow.music_smooth = 0.6;
    let mut ef = Engine::default();
    let mut es = Engine::default();
    let dark = steady(0.);
    let bright = steady(1.);
    ef.frame24(&fast, 0., &dark);
    es.frame24(&slow, 0., &dark);
    let step_fast = white(ef.frame24(&fast, 0.05, &bright));
    let step_slow = white(es.frame24(&slow, 0.05, &bright));
    assert!(step_fast > step_slow, "{step_fast} vs {step_slow}");
    let direct = white(render24(&fast, 0.05, &bright));
    assert!(step_fast < direct && step_slow < direct);
}

#[test]
fn energy_and_beat_modes_are_smooth_and_differ_in_accent() {
    let a = steady(0.5);
    let mut beat = a.clone();
    beat.kick = 1.;
    for motion in ["static", "wave", "flash"] {
        let b = settings(motion, "beat");
        let e = settings(motion, "energy");
        // No hit: both modes give the same base glow.
        assert_eq!(render24(&b, 0.2, &a), render24(&e, 0.2, &a), "{motion}");
        // Hit: beat mode accents the kick slightly more.
        let wb = render24(&b, 0.2, &beat);
        let we = render24(&e, 0.2, &beat);
        assert!(
            white(wb) >= white(we),
            "{motion}: beat accent {} < energy {}",
            white(wb),
            white(we)
        );
    }
}
