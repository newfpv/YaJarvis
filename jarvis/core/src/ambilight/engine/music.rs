use crate::ambilight::engine::{Engine, Settings, Spectrum, render};
use serde_json::json;
fn music() -> Settings {
    Settings::parse(
        &json!({"enabled":true,"auto_music":false,"scene":"music","idle_scene":"off","gamma":1.}),
    )
    .unwrap()
}
#[test]
fn real_features_only_and_pause_is_not_silence() {
    let s = music();
    let empty = Spectrum::parse(&json!({"available":true,"playing":true})).unwrap();
    assert_eq!(render(&s, 1., &empty), [[0; 3]; 12]);
    let bass=Spectrum::parse(&json!({"available":true,"playing":true,"bass":0.8,"bands":[1.,0.,0.,0.,0.,0.,0.,0.,0.,0.,0.,0.]})).unwrap();
    assert_ne!(render(&s, 1., &bass), render(&s, 1., &empty));
    let hats = Spectrum::parse(
        &json!({"available":true,"playing":true,"bands":[0.,0.,0.,0.,0.,0.,0.,0.,0.,0.,0.,1.]}),
    )
    .unwrap();
    assert_ne!(render(&s, 1., &bass), render(&s, 1., &hats));
    let mut fallback = s.clone();
    fallback.idle_scene = "candle".into();
    assert_eq!(render(&fallback, 1., &empty), [[0; 3]; 12]);
    assert_ne!(render(&fallback, 1., &Spectrum::default()), [[0; 3]; 12]);
    assert!(Spectrum::parse(&json!({"bands":[5.]})).is_err());
    assert!(Spectrum::parse(&json!({"bass":-1})).is_err());
    assert!(Spectrum::parse(&json!({"cover":[{"r":256,"g":0,"b":0}]})).is_err());
}
#[test]
fn engine_smooths_steps_but_off_is_immediate() {
    let s = music();
    let a = Spectrum::parse(&json!({"available":true,"playing":true})).unwrap();
    let mut e = Engine::default();
    e.frame(&s, 0., &a);
    let hot = Spectrum::parse(
        &json!({"available":true,"playing":true,"bands":[1.,1.,1.,1.,1.,1.,1.,1.,1.,1.,1.,1.]}),
    )
    .unwrap();
    let step = e.frame(&s, 0.04, &hot);
    let direct = render(&s, 0.04, &hot);
    assert!(step[0][0] > 0 && step[0][0] < direct[0][0]);
    let mut off = s.clone();
    off.enabled = false;
    assert_eq!(e.frame(&off, 0.08, &hot), [[0; 3]; 12]);
}
#[test]
fn invalid_engine_time_blacks_out_and_recovers() {
    let s = Settings::parse(&json!({"enabled":true,"scene":"static"})).unwrap();
    let mut e = Engine::default();
    assert_ne!(e.frame(&s, 0., &Spectrum::default()), [[0; 3]; 12]);
    assert_eq!(e.frame(&s, -1., &Spectrum::default()), [[0; 3]; 12]);
    assert_eq!(e.frame(&s, f64::NAN, &Spectrum::default()), [[0; 3]; 12]);
    assert_ne!(e.frame(&s, 1., &Spectrum::default()), [[0; 3]; 12]);
}
#[test]
fn recovered_music_stream_establishes_a_fresh_beat_baseline() {
    let settings = music();
    let mut counter =
        Spectrum::parse(&json!({"available":true,"playing":true,"beat_count":100})).unwrap();
    for interruption in ["unavailable", "paused", "disabled", "off", "other_scene"] {
        let mut engine = Engine::default();
        assert_eq!(engine.frame(&settings, 0., &counter), [[0; 3]; 12]);
        let mut inactive_settings = settings.clone();
        let mut inactive_audio = counter.clone();
        match interruption {
            "unavailable" => inactive_audio = Spectrum::default(),
            "paused" => inactive_audio.playing = false,
            "disabled" => inactive_settings.enabled = false,
            "off" => inactive_settings.scene = "off".into(),
            "other_scene" => {
                inactive_settings.scene = "static".into();
                inactive_settings.brightness = 0.;
            }
            _ => unreachable!(),
        }
        assert_eq!(
            engine.frame(&inactive_settings, 0.04, &inactive_audio),
            [[0; 3]; 12]
        );
        // Accumulated beats from before/outside this stream are not a new beat.
        counter.beat_count = 110;
        assert_eq!(
            engine.frame(&settings, 0.08, &counter),
            [[0; 3]; 12],
            "{interruption}"
        );
        counter.beat_count = 111;
        assert_ne!(engine.frame(&settings, 0.12, &counter), [[0; 3]; 12]);
        counter.beat_count = 100;
    }
}

#[test]
fn count_edges_decay_without_repeated_or_invented_beats() {
    let s = music();
    let mut engine = Engine::default();
    let mut a = Spectrum::parse(&json!({"available":true,"playing":true,"beat_count":20})).unwrap();
    assert_eq!(engine.frame(&s, 0., &a), [[0; 3]; 12]); // baseline, not a new beat
    a.beat_count = 21;
    let hit = engine.frame(&s, 0.04, &a);
    assert_ne!(hit, [[0; 3]; 12]);
    let late = engine.frame(&s, 2., &a);
    assert_eq!(late, [[0; 3]; 12]);
    a.beat_count = 0;
    assert_eq!(engine.frame(&s, 3., &a), [[0; 3]; 12]);
    let mut silent = Engine::default();
    assert_eq!(silent.frame(&s, 99., &a), [[0; 3]; 12]);
}

#[test]
fn music_palette_uses_zones_as_palette() {
    let base = json!({
        "enabled":true,"auto_music":false,"scene":"music","idle_scene":"off",
        "music_colors":"palette","brightness":1.,"gamma":1.
    });
    let mut green = base.clone();
    green["zones"] = json!(vec!["#00ff00"; 12]);
    let mut red = base;
    red["zones"] = json!(vec!["#ff0000"; 12]);
    let sg = Settings::parse(&green).unwrap();
    let sr = Settings::parse(&red).unwrap();
    let audio = Spectrum::parse(
        &json!({"available":true,"playing":true,"bands":[1.,1.,1.,1.,1.,1.,1.,1.,1.,1.,1.,1.]}),
    )
    .unwrap();
    assert_eq!(render(&sg, 1., &audio), [[0, 153, 0]; 12]);
    assert_eq!(render(&sr, 1., &audio), [[153, 0, 0]; 12]);
}
#[test]
fn custom_music_palette_drives_music_colors() {
    let s = Settings::parse(&json!({
        "enabled": true, "scene": "music", "auto_music": false,
        "music_colors": "custom", "music_palette": ["#ff0000"],
        "gamma": 1., "brightness": 1.
    }))
    .unwrap();
    let playing = Spectrum::parse(&json!({
        "available": true, "playing": true,
        "bands": [1., 1., 1., 1., 1., 1., 1., 1., 1., 1., 1., 1.]
    }))
    .unwrap();
    let frame = render(&s, 0., &playing);
    assert!(
        frame.iter().all(|c| c[0] > 100 && c[1] == 0 && c[2] == 0),
        "custom palette must produce red: {frame:?}"
    );
    let mut zones = s.clone();
    zones.music_colors = "palette".into();
    assert_ne!(render(&zones, 0., &playing), frame);
    let two = Settings::parse(&json!({
        "music_colors": "custom", "music_palette": "[\"#00ff00\",\"#0000ff\"]"
    }))
    .unwrap();
    assert_eq!(two.music_palette.len(), 2);
    assert!(Settings::parse(&json!({"music_colors": "custom", "music_palette": []})).is_err());
    assert!(Settings::parse(&json!({"music_palette": ["red"]})).is_err());
    assert!(Settings::parse(&json!({"music_palette": ["#ff0000","#00ff00","#0000ff","#ffffff","#000000","#123456","#654321"]})).is_err());
}
