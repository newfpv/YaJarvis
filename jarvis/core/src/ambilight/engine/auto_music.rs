use crate::ambilight::engine::{Engine, Settings, Spectrum, render};
use serde_json::json;
#[test]
fn spectrum_requires_explicit_playback_and_availability_flags() {
    assert!(Spectrum::parse(&json!({})).is_err());
    assert!(Spectrum::parse(&json!({"available":true})).is_err());
    assert!(Spectrum::parse(&json!({"available":false,"playing":false})).is_ok());
}
#[test]
fn ambient_automatically_tracks_playback_then_resumes_selected_scene() {
    let s = Settings::parse(&json!({"enabled":true,"scene":"night","idle_scene":"off"})).unwrap();
    let quiet = Spectrum::parse(&json!({"available":true,"playing":true})).unwrap();
    assert_eq!(
        render(&s, 1., &quiet),
        [[0; 3]; 12],
        "quiet playing remains music, not ambient"
    );
    assert_ne!(
        render(&s, 1., &Spectrum::default()),
        [[0; 3]; 12],
        "pause returns selected night, not idle off"
    );
    let mut engine = Engine::default();
    assert_eq!(engine.frame(&s, 0., &quiet), [[0; 3]; 12]);
    assert_ne!(engine.frame(&s, 1., &Spectrum::default()), [[0; 3]; 12]);
}
