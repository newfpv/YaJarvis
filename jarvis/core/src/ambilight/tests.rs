use super::*;
use serde_json::json;
use std::fs;

pub(super) struct Temp(pub(super) std::path::PathBuf);
impl Temp {
    pub(super) fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "jarvis-ambilight-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(v: Value) -> Value {
    json!({"step":"data","value":v.to_string()})
}
#[test]
fn power_on_falls_back_only_when_scene_is_omitted() {
    let t = Temp::new();
    let app = Runtime::open(&t.0).unwrap();
    for data in [json!({}), request(json!({}))] {
        app.update(&json!({"enabled":true,"scene":"off"})).unwrap();
        assert_eq!(app.values()["values"]["scene"], "off");
        app.action("on", &data).unwrap();
        assert_eq!(app.values()["values"]["scene"], "candle");
    }
    app.update(&json!({"enabled":false,"scene":"off"})).unwrap();
    app.update(&json!({"brightness":0.4})).unwrap();
    assert_eq!(app.values()["values"]["scene"], "off");
    app.update(&json!({"enabled":true,"brightness":0.5}))
        .unwrap();
    assert_eq!(app.values()["values"]["scene"], "candle");
    app.update(&json!({"enabled":false,"scene":"night"}))
        .unwrap();
    app.action("on", &json!({})).unwrap();
    assert_eq!(app.values()["values"]["scene"], "night");
}

#[test]
fn native_storage_rejects_linked_settings() {
    let t = Temp::new();
    let root = &t.0;
    store::Store::open(root).unwrap();
    let outside = root.join("outside");
    fs::write(&outside, r#"{"enabled":true}"#).unwrap();
    let settings = root.join("ambilight/settings.json");
    for hard in [false, true] {
        if hard {
            fs::hard_link(&outside, &settings).unwrap();
        } else {
            std::os::unix::fs::symlink(&outside, &settings).unwrap();
        }
        assert!(store::Store::open(root).is_err());
        fs::remove_file(&settings).unwrap();
    }
}

#[test]
fn status_requires_fresh_output_for_current_settings() {
    let t = Temp::new();
    let app = Runtime::open(&t.0).unwrap();
    app.update(&json!({"enabled":true,"scene":"static"}))
        .unwrap();
    let current = app.snapshot();
    let status = || {
        app.action("status", &json!({})).unwrap()["message"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let report = || {
        *app.sample.lock().unwrap() = Some(Sample {
            at: Instant::now(),
            settings: current.clone(),
            output: true,
            error: None,
        });
    };
    report();
    assert!(status().contains("свой цвет"));
    app.sample.lock().unwrap().as_mut().unwrap().at -= Duration::from_secs(1);
    assert!(status().contains("не подтверждает"));
    app.update(&json!({"brightness":0.4})).unwrap();
    report();
    assert!(status().contains("не подтверждает"));
}
#[test]
fn panel_power_and_partial_settings_survive_restart() {
    let t = Temp::new();
    let app = Runtime::open(&t.0).unwrap();
    app.action("on", &request(json!({}))).unwrap();
    app.update(&json!({"brightness":0.6})).unwrap();
    assert!(
        app.update(&json!({"brightness":2,"enabled":false}))
            .is_err()
    );
    let v = Runtime::open(&t.0).unwrap().values();
    assert_eq!(v["values"]["enabled"], true);
    assert_eq!(v["values"]["brightness"], 0.6);
    app.action("off", &request(json!({}))).unwrap();
    assert_eq!(
        Runtime::open(&t.0).unwrap().values()["values"]["enabled"],
        false
    );
}
