use crate::ambilight::engine::{Settings, Spectrum, default_zones, render, rgb};
use serde_json::json;
#[test]
fn native_defaults_round_trip() {
    let base = Settings::parse(&json!({})).unwrap();
    let values = serde_json::to_value(&base).unwrap();
    assert_eq!(Settings::parse(&values).unwrap().zones, default_zones());
    assert_eq!(values["music_sync"], "beat");
    assert!(Settings::parse(&json!({"music_sync":"other"})).is_err());
}
#[test]
fn defaults_and_validation() {
    let s = Settings::parse(&json!({})).unwrap();
    assert_eq!(s.scene, "candle");
    assert!(!s.enabled);
    assert_eq!(s.color, "#ff9b40");
    assert_eq!(s.zones.len(), 12);
    assert_eq!(s.zones, default_zones());
    let eleven: Vec<String> = default_zones()[..11].to_vec();
    let mut bad_color = default_zones();
    bad_color[5] = "red".into();
    let thirteen: Vec<String> = std::iter::repeat_n("#000000".to_string(), 13).collect();
    for bad in [
        json!({"brightness":1.1}),
        json!({"speed":0}),
        json!({"gamma":0.5}),
        json!({"fps":99}),
        json!({"zones":[]}),
        json!({"zones":eleven}),
        json!({"zones":thirteen}),
        json!({"zones":bad_color}),
        json!({"zones":"not json"}),
        json!({"zones":123}),
        json!({"palette":[]}),
        json!({"palette":["red"]}),
        json!({"color":"red"}),
        json!({"scene":"oops"}),
        json!({"enabled":"yes"}),
        json!({"hardware":true}),
        json!({"unknown":1}),
    ] {
        assert!(Settings::parse(&bad).is_err(), "accepted {bad}");
    }
    let custom = vec!["#000000"; 12];
    assert!(
        Settings::parse(&json!({"enabled":true,"scene":"static","color":"#ff8000","zones":custom,"brightness":0.3,"fps":25}))
            .is_ok()
    );
}
#[test]
fn default_zones_are_twelve_step_gradient() {
    let expected = [
        "#ff7030", "#e2614a", "#c55364", "#a8447f", "#8b3699", "#6e27b3", "#5726ba", "#4631af",
        "#343da3", "#234997", "#11548c", "#006080",
    ];
    let zones = default_zones();
    assert_eq!(zones.len(), 12);
    assert_eq!(zones.as_slice(), expected);
    assert_eq!(Settings::default().zones, zones);
    assert!(zones.iter().all(|c| rgb(c).is_ok()));
    assert_ne!(zones[0], zones[11]);
}
#[test]
fn legacy_flip_and_palette_are_accepted_and_ignored() {
    let plain = Settings::parse(&json!({"enabled":true,"scene":"palette"})).unwrap();
    let flipped = Settings::parse(&json!({"enabled":true,"scene":"palette","flip":true})).unwrap();
    assert!(flipped.legacy_flip);
    let serialized = serde_json::to_value(&flipped).unwrap();
    assert!(serialized.get("flip").is_none());
    assert!(serialized.get("palette").is_none());
    let a = render(&plain, 0.5, &Spectrum::default());
    let b = render(&flipped, 0.5, &Spectrum::default());
    assert_eq!(a, b, "legacy flip must not reverse zones");
    let legacy_array = Settings::parse(
        &json!({"enabled":true,"flip":false,"palette":["#ff7030","#6020c0","#006080"]}),
    )
    .unwrap();
    assert_eq!(legacy_array.zones, default_zones());
    let legacy_text =
        Settings::parse(&json!({"palette":"[\"#ff7030\",\"#6020c0\",\"#006080\"]","flip":true}))
            .unwrap();
    assert_eq!(legacy_text.zones, default_zones());
    let two = Settings::parse(&json!({"palette":["#ff0000","#0000ff"]})).unwrap();
    assert_eq!(two.zones.len(), 12);
    assert_eq!(two.zones[0], "#ff0000");
    assert_eq!(two.zones[11], "#0000ff");
    let twelve = vec![
        "#000000", "#010101", "#020202", "#030303", "#040404", "#050505", "#060606", "#070707",
        "#080808", "#090909", "#0a0a0a", "#0b0b0b",
    ];
    let exact = Settings::parse(&json!({"palette":twelve})).unwrap();
    assert_eq!(exact.zones, twelve);
    assert!(Settings::parse(&json!({"palette":["#ff0000"],"zones":"bad"})).is_err());
    let zones_present =
        Settings::parse(&json!({"zones":default_zones(),"palette":"not json"})).unwrap();
    assert_eq!(zones_present.zones, default_zones());
}
