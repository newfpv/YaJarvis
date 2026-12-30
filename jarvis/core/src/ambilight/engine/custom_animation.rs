use crate::ambilight::engine::{Engine, Settings, Spectrum, render24};
use serde_json::json;

fn settings(shape: &str, motion: &str) -> Settings {
    Settings::parse(&json!({"enabled":true,"scene":"music","auto_music":false,"brightness":1.,"gamma":1.,"music_shape":shape,"music_motion":motion,"music_anim_colors":["#ff0080","#0000ff"],"music_react":0.})).unwrap()
}
fn audio() -> Spectrum {
    Spectrum::parse(&json!({"available":true,"playing":true})).unwrap()
}
#[test]
fn custom_gradient_renders_independent_logical_pixels() {
    let f = render24(&settings("gradient", "static"), 0., &audio());
    assert_eq!(f[0], [255, 0, 128]);
    assert_eq!(f[23], [0, 0, 255]);
    assert_ne!(f[0], f[1]);
}
#[test]
fn shapes_and_motions_have_distinct_effects() {
    let a = audio();
    let gradient = render24(&settings("gradient", "static"), 0., &a);
    for shape in ["symmetry", "alternating", "rainbow", "solid"] {
        assert_ne!(
            render24(&settings(shape, "static"), 0., &a),
            gradient,
            "{shape}"
        );
    }
    for motion in ["wave", "breathe", "flow", "flash", "spectrum"] {
        let mut a = audio();
        a.level = 0.8;
        a.bands = [0.8; 12];
        let s = settings("gradient", motion);
        assert_ne!(render24(&s, 0., &a), render24(&s, 1., &a), "{motion}");
    }
}
#[test]
fn alternating_survives_12_zone_collapse() {
    let mut s = settings("alternating", "static");
    s.music_anim_colors = vec!["#ff0000".into(), "#0000ff".into()];
    let f = crate::ambilight::engine::collapse24(&render24(&s, 0., &audio()));
    for (i, pixel) in f.iter().enumerate() {
        assert_eq!(*pixel, if i % 2 == 0 { [255, 0, 0] } else { [0, 0, 255] });
    }
}
#[test]
fn alternating_flow_moves_on_both_outputs() {
    let mut s = settings("alternating", "flow");
    s.music_anim_colors = vec!["#ff0000".into(), "#0000ff".into()];
    s.music_speed = 1.;
    let a = render24(&s, 0., &audio());
    let b = render24(&s, 1., &audio());
    assert_ne!(a, b);
    assert_ne!(
        crate::ambilight::engine::collapse24(&a),
        crate::ambilight::engine::collapse24(&b)
    );
}
#[test]
fn alternating_flow_rotates_a_multi_color_palette_at_configured_speed() {
    let mut s = settings("alternating", "flow");
    s.music_anim_colors = vec!["#ff0000".into(), "#00ff00".into(), "#0000ff".into()];
    s.music_speed = 2.;
    let a = render24(&s, 0., &audio());
    let b = render24(&s, 0.5, &audio());
    assert_eq!(a[0], [255, 0, 0]);
    assert_eq!(a[1], a[0]);
    assert_eq!(a[2], [0, 255, 0]);
    assert_eq!(a[4], [0, 0, 255]);
    assert_eq!(b[0], a[2]);
    assert_eq!(b[2], a[4]);
    assert_eq!(b[4], a[0]);
}
#[test]
fn engine_outputs_same_custom_frame_for_preview_and_runtime() {
    let s = settings("gradient", "static");
    let mut engine = Engine::default();
    assert_eq!(engine.frame24(&s, 0., &audio()), render24(&s, 0., &audio()));
}
#[test]
fn energy_uses_level_without_rgb_lag_or_band_triggers() {
    let mut s = settings("gradient", "static");
    s.music_react = 1.;
    s.music_sync = "energy".into();
    s.music_smooth = 0.5;
    s.music_sensitivity = 1.;
    let mut hot = audio();
    hot.bands = [1.; 12];
    hot.kick = 1.;
    hot.missing_beat_count = false;
    let mut engine = Engine::default();
    assert_eq!(engine.frame24(&s, 0., &hot), [[0; 3]; 24]);
    hot.level = 1.;
    assert_eq!(engine.frame24(&s, 0.04, &hot)[0], [77, 0, 38]);
    hot.beat_count = 1;
    assert_eq!(engine.frame24(&s, 0.08, &hot)[0], [255, 0, 128]);
    s.music_smooth = 0.;
    hot.level = 0.;
    let tail = engine.frame24(&s, 0.58, &hot);
    assert_eq!(tail[0], [66, 0, 33]); // 0.70 / e: frozen hit level and decay, no background
    hot.beat_count = 2;
    assert_eq!(engine.frame24(&s, 0.59, &hot)[0], [51, 0, 26]);
    assert_eq!(engine.frame24(&s, 0.65, &hot)[0], [19, 0, 9]);
    s.music_sensitivity = 0.;
    hot.level = 1.;
    hot.beat_count = 3;
    assert_eq!(engine.frame24(&s, 0.66, &hot), [[0; 3]; 24]);
    s.music_sensitivity = 1.;
    s.enabled = false;
    assert_eq!(engine.frame24(&s, 0.68, &hot), [[0; 3]; 24]);
}
#[test]
fn unreactive_motion_keeps_rgb_smoothing() {
    let mut s = settings("gradient", "static");
    s.music_sync = "energy".into();
    s.music_smooth = 0.5;
    let mut engine = Engine::default();
    s.brightness = 0.;
    assert_eq!(engine.frame24(&s, 0., &audio()), [[0; 3]; 24]);
    s.brightness = 1.;
    let step = engine.frame24(&s, 0.04, &audio());
    let direct = render24(&s, 0.04, &audio());
    assert!(step[0][0] > 0 && step[0][0] < direct[0][0]);
}
#[test]
fn motions_react_to_kick_and_engine_beat_pulse() {
    let motions = ["wave", "breathe", "flow", "flash", "spectrum", "static"];
    for motion in motions {
        let mut s = settings("gradient", motion);
        s.music_react = 1.;
        s.music_smooth = 0.;
        s.music_speed = 1.;
        let mut quiet = audio();
        quiet.bands = [0.5; 12];
        quiet.peaks = [0.2; 12];
        quiet.bass = 0.3;
        quiet.level = 0.2;
        let mut hit = quiet.clone();
        hit.kick = 1.;
        for t in [0., 0.2, 0.7, 1.3] {
            assert_ne!(
                render24(&s, t, &quiet),
                render24(&s, t, &hit),
                "{motion} must respond to kick at t={t}"
            );
        }
        let mut base = Engine::default();
        let mut pulsed = Engine::default();
        let steady = Spectrum {
            beat_count: 10,
            missing_beat_count: false,
            ..quiet.clone()
        };
        let mut beat = steady.clone();
        let first_base = base.frame24(&s, 0., &steady);
        let first_pulsed = pulsed.frame24(&s, 0., &steady);
        assert_eq!(first_base, first_pulsed);
        beat.beat_count = 11;
        assert_ne!(
            base.frame24(&s, 0.2, &steady),
            pulsed.frame24(&s, 0.2, &beat),
            "{motion} must respond to engine beat pulse"
        );
    }
}
#[test]
fn zero_reaction_ignores_kick_for_every_motion() {
    for motion in ["wave", "breathe", "flow", "flash", "spectrum", "static"] {
        let s = settings("gradient", motion);
        assert_eq!(s.music_react, 0.);
        let quiet = audio();
        let mut hit = quiet.clone();
        hit.kick = 1.;
        for t in [0., 0.2, 0.7, 1.3] {
            assert_eq!(
                render24(&s, t, &quiet),
                render24(&s, t, &hit),
                "{motion} must stay independent of audio when react=0"
            );
        }
    }
}
#[test]
fn reactive_flash_is_driven_by_beats_not_clock() {
    let mut s = settings("gradient", "flash");
    s.music_react = 1.;
    s.music_smooth = 0.;
    let mut quiet = audio();
    quiet.bands = [0.5; 12];
    let mut hit = quiet.clone();
    hit.kick = 1.;
    assert_eq!(render24(&s, 0., &quiet), render24(&s, 0.9, &quiet));
    assert_ne!(render24(&s, 0.9, &quiet), render24(&s, 0.9, &hit));
}
#[test]
fn settings_reject_invalid_custom_values() {
    for v in [
        json!({"music_shape":"other"}),
        json!({"music_motion":"other"}),
        json!({"music_anim_colors":["#ffffff"]}),
        json!({"music_anim_colors":["#ffffff","red"]}),
        json!({"music_react":2.}),
        json!({"music_speed":0.}),
        json!({"music_sensitivity":-1.}),
        json!({"music_smooth":2.}),
    ] {
        assert!(Settings::parse(&v).is_err(), "{v}");
    }
}
