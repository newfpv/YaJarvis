use crate::ambilight::engine::{Engine, Settings, Spectrum, collapse24};
use serde_json::json;

#[test]
fn neon_peak_is_immediate_and_independent_of_background() {
    let s = Settings::parse(&json!({"enabled":true,"scene":"music","music_shape":"alternating","music_motion":"flash","music_anim_colors":["#00d9ff","#ff25a8"],"music_react":1.,"music_smooth":0.12,"brightness":0.63,"gamma":2.4})).unwrap();
    let curves = [0., 1.].map(|level| {
        let mut engine = Engine::default();
        let mut a = Spectrum {
            available: true,
            playing: true,
            bands: [level; 12],
            level,
            beat_count: 4,
            ..Default::default()
        };
        engine.frame24(&s, 0., &a);
        a.beat_count += 1;
        (1..=10)
            .map(|i| {
                let f = collapse24(&engine.frame24(&s, i as f64 / 30., &a));
                f.iter().flatten().copied().max().unwrap()
            })
            .collect::<Vec<_>>()
    });
    println!("Neon peak channels: {curves:?}");
    assert_eq!(curves[0], curves[1]);
    assert_eq!(curves[0][0], (255.0 * s.brightness).round() as u8);
    assert!(curves[0].windows(2).all(|pair| pair[0] >= pair[1]));
    assert!(curves[0][9] < curves[0][0] / 3);
}
fn white(motion: &str) -> Settings {
    Settings::parse(&json!({"enabled":true,"scene":"music","music_shape":"solid","music_motion":motion,"music_anim_colors":["#ffffff","#ffffff"],"brightness":1.,"gamma":1.,"idle_scene":"off"})).unwrap()
}
fn loud() -> Spectrum {
    Spectrum {
        available: true,
        playing: true,
        bands: [1.; 12],
        peaks: [1.; 12],
        bass: 1.,
        kick: 1.,
        level: 1.,
        ..Default::default()
    }
}
#[test]
fn normalized_beat_blends_with_unreactive_motion_only() {
    for motion in ["static", "wave", "breathe", "flash", "flow", "spectrum"] {
        let mut s = white(motion);
        s.music_sensitivity = 4.;
        let mut a = loud();
        for (kick, react) in [(0., 1.), (1., 1.), (0.5, 1.), (0.5, 0.3)] {
            a.kick = kick;
            s.music_react = react;
            let base = if matches!(motion, "wave" | "breathe") {
                0.5
            } else {
                1.
            };
            let tail = 1. - 0.35 * (1. - kick) * (1. - base);
            let expected = (255. * ((1. - react) * base + react * kick * tail)).round() as u8;
            assert_eq!(
                crate::ambilight::engine::render24(&s, 0., &a)[0],
                [expected; 3],
                "{motion} {kick} {react}"
            );
        }
    }
}
#[test]
fn loud_duplicates_reset_and_recovery_cannot_create_hits() {
    let mut engine = Engine::default();
    let s = white("flash");
    let mut a = loud();
    for (i, (count, available, playing, hit)) in [
        (0, true, true, false),
        (0, true, true, false),
        (5, true, true, true),
        (0, true, true, false),
        (1, true, true, true),
        (1, false, true, false),
        (9, true, true, false),
        (10, true, true, true),
        (10, true, false, false),
        (12, true, true, false),
        (13, true, true, true),
    ]
    .into_iter()
    .enumerate()
    {
        a.beat_count = count;
        a.available = available;
        a.playing = playing;
        assert_eq!(
            engine.frame24(&s, i as f64 / 30., &a)[0],
            [if hit { 255 } else { 0 }; 3],
            "sample {i}"
        );
    }
}
#[test]
fn missing_counter_is_not_a_zero_baseline() {
    let mut engine = Engine::default();
    let s = white("static");
    for (i, (count, peak)) in [
        (Some(8), 0),
        (None, 0),
        (Some(8), 0),
        (Some(9), 255),
        (None, 0),
        (Some(12), 0),
        (Some(0), 0),
        (Some(1), 255),
    ]
    .into_iter()
    .enumerate()
    {
        let mut sample = json!({"available":true,"playing":true,"kick":1.});
        if let Some(n) = count {
            sample["beat_count"] = json!(n);
        }
        let audio = Spectrum::parse(&sample).unwrap();
        let frame = engine.frame24(&s, i as f64 / 30., &audio);
        assert_eq!(collapse24(&frame)[0], [peak; 3], "sample {i}");
    }
}
#[test]
fn smoothing_changes_only_apply_to_future_hits() {
    let mut engine = Engine::default();
    let mut s = white("static");
    s.music_smooth = 0.06;
    let mut a = loud();
    a.beat_count = 7;
    engine.frame24(&s, 0., &a);
    a.beat_count = 8;
    assert_eq!(engine.frame24(&s, 0.03, &a)[0], [255; 3]);
    assert_eq!(engine.frame24(&s, 0.49, &a)[0], [0; 3]);
    s.music_smooth = 1.;
    assert_eq!(engine.frame24(&s, 0.50, &a)[0], [0; 3]);
    a.beat_count = 9;
    assert_eq!(engine.frame24(&s, 0.53, &a)[0], [255; 3]);
    s.music_smooth = 0.;
    assert_eq!(engine.frame24(&s, 1.0, &a)[0], [159; 3]);
}
#[test]
fn counter_hits_peak_immediately_then_decay_in_seconds() {
    for fps in [20, 25, 30] {
        for smooth in [0., 0.12, 0.5] {
            let mut s = white("static");
            s.fps = fps;
            s.music_smooth = smooth;
            let mut engine = Engine::default();
            let mut a = loud();
            a.kick = 0.;
            engine.frame24(&s, 0., &a);
            let mut hit = 0;
            for i in 1..=fps {
                if i == 1 || i == fps / 2 {
                    a.beat_count += 1;
                    hit = i;
                }
                let age = (i - hit) as f64 / fps as f64;
                let expected = (255. * (-age / smooth.max(0.06)).exp()).round() as u8;
                assert_eq!(
                    engine.frame24(&s, i as f64 / fps as f64, &a)[0],
                    [expected; 3],
                    "{fps} fps frame {i}"
                );
            }
        }
    }
}
