use crate::ambilight::engine::{Settings, Spectrum, encode_fb0, render, rgb};
use serde_json::json;
#[test]
fn ambient_scenes_are_original_deterministic_bounded_and_moving() {
    for scene in ["palette", "candle", "breathe", "flow", "night"] {
        let s = Settings::parse(&json!({"enabled":true,"scene":scene})).unwrap();
        let a = render(&s, 0., &Spectrum::default());
        assert_eq!(a, render(&s, 0., &Spectrum::default()));
        assert!(a.iter().flatten().all(|v| *v <= 64));
        assert!(a.iter().flatten().any(|v| *v > 0));
        if !["palette", "night"].contains(&scene) {
            assert_ne!(
                a,
                render(&s, 2.1, &Spectrum::default()),
                "{scene} doesn't move"
            );
        }
    }
    let s = Settings::parse(&json!({"enabled":true,"scene":"candle"})).unwrap();
    let mut b = s.clone();
    b.seed = 2;
    assert_ne!(
        render(&s, 1., &Spectrum::default()),
        render(&b, 1., &Spectrum::default())
    );
    let mut p = s.clone();
    p.scene = "palette".into();
    assert_ne!(
        render(&p, 0., &Spectrum::default())[0],
        render(&p, 0., &Spectrum::default())[6]
    );
    assert_eq!(render(&s, f64::NAN, &Spectrum::default()), [[0; 3]; 12]);
}
#[test]
fn ambient_time_stays_continuous_across_long_running_phase_boundaries() {
    for speed in [1., 4.] {
        let t = 10000. / speed;
        for scene in ["candle", "breathe", "flow"] {
            let settings = Settings::parse(
                &json!({"enabled":true,"scene":scene,"speed":speed,"brightness":1.,"gamma":1.}),
            )
            .unwrap();
            let before = render(&settings, t - 0.000001, &Spectrum::default());
            let after = render(&settings, t + 0.000001, &Spectrum::default());
            let largest_jump = before
                .iter()
                .flatten()
                .zip(after.iter().flatten())
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(
                largest_jump <= 1,
                "{scene} speed={speed}: jump={largest_jump}"
            );
        }
    }
}

#[test]
fn static_frame_and_bgr_le16() {
    let zones = vec!["#ff8000"; 12];
    let s = Settings::parse(
        &json!({"enabled":true,"scene":"static","color":"#000000","zones":zones,"brightness":1.,"gamma":1.}),
    )
    .unwrap();
    let f = render(&s, 0., &Spectrum::default());
    assert_eq!(f, [[255, 128, 0]; 12]);
    let b = encode_fb0(&f);
    assert_eq!(b.len(), 72);
    assert_eq!(&b[..6], &[0, 0, 0, 1, 254, 1]);
    let mut off = s.clone();
    off.enabled = false;
    assert_eq!(render(&off, 0., &Spectrum::default()), [[0; 3]; 12]);
}

#[test]
fn static_renders_per_zone_colors() {
    let zones = [
        "#010101", "#020202", "#030303", "#040404", "#050505", "#060606", "#070707", "#080808",
        "#090909", "#0a0a0a", "#0b0b0b", "#0c0c0c",
    ];
    let s = Settings::parse(
        &json!({"enabled":true,"scene":"static","color":"#ff0000","zones":zones,"brightness":1.,"gamma":1.}),
    )
    .unwrap();
    let f = render(&s, 0., &Spectrum::default());
    for (i, zone) in zones.iter().enumerate() {
        assert_eq!(f[i], rgb(zone).unwrap(), "zone {i}");
    }
    let mut palette_alias = s.clone();
    palette_alias.scene = "palette".into();
    assert_eq!(
        render(&palette_alias, 0., &Spectrum::default()),
        f,
        "legacy palette scene uses zones too"
    );
}

#[test]
fn flow_uses_zones_as_palette() {
    let red = vec!["#ff0000"; 12];
    let blue = vec!["#0000ff"; 12];
    let base = json!({"enabled":true,"scene":"flow","brightness":1.,"gamma":1.});
    let mut r = base.clone();
    r["zones"] = json!(red);
    let mut b = base;
    b["zones"] = json!(blue);
    let sr = Settings::parse(&r).unwrap();
    let sb = Settings::parse(&b).unwrap();
    assert_eq!(render(&sr, 0., &Spectrum::default()), [[255, 0, 0]; 12]);
    assert_eq!(render(&sb, 0., &Spectrum::default()), [[0, 0, 255]; 12]);
    let moving =
        Settings::parse(&json!({"enabled":true,"scene":"flow","brightness":1.,"gamma":1.}))
            .unwrap();
    assert_ne!(
        render(&moving, 0., &Spectrum::default()),
        render(&moving, 1., &Spectrum::default()),
        "flow moves over time"
    );
}
