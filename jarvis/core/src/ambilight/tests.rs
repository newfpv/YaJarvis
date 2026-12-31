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
fn clean_install_is_disabled_and_does_not_seed_presets() {
    let t = Temp::new();
    let (store, saved) = store::Store::open(&t.0).unwrap();
    assert!(!saved.enabled);
    assert_eq!(saved.scene, "candle");
    assert_eq!(store.presets().unwrap(), json!({}));
    assert!(!t.0.join("ambilight/presets.json").exists());
}
#[test]
fn temporary_silent_preview_renders_without_music_and_restores() {
    let t = Temp::new();
    let app = Runtime::open(&t.0).unwrap();
    let before = app
        .update(
            &json!({"enabled":true,"scene":"static","auto_music":false,"gamma":1.,"brightness":1.}),
        )
        .unwrap();
    assert!(before["values"]["zones"].is_string());
    let disk = fs::read(t.0.join("ambilight/settings.json")).unwrap();
    let data = request(
        json!({"id":"test-session","mode":"silent","settings":{"music_shape":"alternating","music_motion":"static","music_anim_colors":["#ff0000","#0000ff"],"music_speed":1,"music_sensitivity":1,"music_react":1,"music_smooth":0}}),
    );
    app.action("preview-start", &data).unwrap();
    let (trial, silent) = app.snapshot().current();
    assert!(silent);
    let frame = engine::Engine::default().frame24(&trial, 0.15, &engine::Spectrum::default());
    assert!(frame.contains(&[255, 0, 0]) && frame.contains(&[0, 0, 255]));
    assert_eq!(app.values()["values"], before["values"]);
    app.action("preview-stop", &request(json!({"id":"test-session"})))
        .unwrap();
    let (restored, silent) = app.snapshot().current();
    assert!(!silent);
    assert_eq!(json!(*restored), before["values"]);
    assert_eq!(fs::read(t.0.join("ambilight/settings.json")).unwrap(), disk);
}
#[test]
fn preview_lease_excludes_other_editors_and_never_overrides_off() {
    let t = Temp::new();
    let app = Runtime::open(&t.0).unwrap();
    let trial = |id: &str| request(json!({"id":id,"mode":"music","settings":{}}));
    assert!(app.action("preview-start", &trial("a")).is_err());
    app.update(&json!({"enabled":true})).unwrap();
    app.action("preview-start", &trial("a")).unwrap();
    for action in ["preview-start", "preview-stop", "preview-heartbeat"] {
        assert!(app.action(action, &trial("b")).is_err());
    }
    app.action("preview-start", &trial("a")).unwrap();
    app.action("preview-heartbeat", &trial("a")).unwrap();
    let mut s = (*app.snapshot()).clone();
    assert!(s.active().unwrap().deadline > Instant::now() + Duration::from_secs(29));
    s.preview.as_mut().unwrap().deadline = Instant::now();
    app.publish(s);
    assert_eq!(app.snapshot().current().0.scene, "candle");
    assert!(app.action("preview-heartbeat", &trial("a")).is_err());
    app.action("preview-start", &trial("b")).unwrap();
    app.update(&json!({"scene":"off"})).unwrap();
    assert!(app.action("preview-start", &trial("a")).is_err());
    assert!(app.snapshot().active().is_none());
}
#[test]
fn presets_page_load_and_edit_without_overwrite_or_paths() {
    let t = Temp::new();
    let app = Runtime::open(&t.0).unwrap();
    let call = |action: &str, d: Value| app.action(action, &request(d));
    let save = |name: &str| {
        call(
            "preset-save",
            json!({"name":name,"settings":{"music_speed":2}}),
        )
    };
    for name in ["1", "2", "3", "4", "5"] {
        save(name).unwrap();
    }
    assert!(save("1").is_err());
    assert!(save("../test").is_err());
    assert!(
        call(
            "preset-save",
            json!({"name":"x","settings":{"enabled":true}})
        )
        .is_err()
    );
    let list = |d: Value| {
        serde_json::from_str::<Value>(call("preset-list", d).unwrap()["message"].as_str().unwrap())
            .unwrap()
    };
    assert_eq!(
        list(json!({})),
        json!({"names":["1","2","3","4"],"next_offset":4,"status":"more"})
    );
    assert_eq!(list(json!({"offset":4}))["names"], json!(["5"]));
    assert!(call("preset-rename", json!({"name":"1","new_name":"2"})).is_err());
    call("preset-rename", json!({"name":"1","new_name":"ночь"})).unwrap();
    assert_eq!(list(json!({"name":"ночь"})), json!({"music_speed":2}));
    call("preset-delete", json!({"name":"ночь"})).unwrap();
    assert!(call("preset-list", json!({"name":"ночь"})).is_err());
}
#[test]
fn meter_and_status_require_fresh_output_and_do_not_invent_beats() {
    let t = Temp::new();
    let app = Runtime::open(&t.0).unwrap();
    app.update(&json!({"enabled":true})).unwrap();
    let audio = Spectrum {
        available: true,
        playing: true,
        kick: 0.6,
        level: 0.5,
        missing_beat_count: true,
        ..Default::default()
    };
    let meter = || {
        serde_json::from_str::<Value>(
            app.action("music-meter", &request(json!({}))).unwrap()["message"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    };
    let status = || {
        app.action("status", &request(json!({}))).unwrap()["message"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let settings = app.snapshot().saved.clone();
    app.report(&settings, false, &audio, true, None);
    assert_eq!(
        meter(),
        json!({"playing":true,"available":true,"kick":0.6,"level":0.5})
    );
    assert!(status().contains("светомузыка"));
    app.sample.lock().unwrap().as_mut().unwrap().at -= Duration::from_secs(1);
    assert_eq!(meter()["available"], false);
    assert!(status().contains("не подтверждает"));
    app.report(&settings, false, &audio, false, Some("hardware error"));
    assert!(status().contains("hardware error"));
    app.update(&json!({"brightness":0.4})).unwrap();
    app.report(&settings, false, &audio, true, None);
    assert!(status().contains("не подтверждает"));
}
#[test]
fn native_storage_rejects_linked_settings_and_presets() {
    let t = Temp::new();
    let root = &t.0;
    let (store, _) = store::Store::open(root).unwrap();
    let outside = root.join("outside");
    fs::write(&outside, r#"{"enabled":true}"#).unwrap();
    let settings = root.join("ambilight/settings.json");
    let presets = root.join("ambilight/presets.json");
    for path in [&settings, &presets] {
        for hard in [false, true] {
            if hard {
                fs::hard_link(&outside, path).unwrap();
            } else {
                std::os::unix::fs::symlink(&outside, path).unwrap();
            }
            if path == &settings {
                assert!(store::Store::open(root).is_err());
            } else {
                assert!(store.presets().is_err());
            }
            fs::remove_file(path).unwrap();
        }
    }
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

#[test]
fn stage_one_settings_load_with_music_defaults() {
    let t = Temp::new();
    let dir = t.0.join("ambilight");
    fs::create_dir(&dir).unwrap();
    let zones: Vec<_> = (0..12).map(|i| format!("#{i:02x}4080")).collect();
    let old =
        json!({"enabled":true,"scene":"static","brightness":0.6,"zones":json!(zones).to_string()});
    fs::write(dir.join("settings.json"), old.to_string()).unwrap();
    let app = Runtime::open(&t.0).unwrap();
    let values = &app.values()["values"];
    for (key, value) in old.as_object().unwrap() {
        assert_eq!(&values[key], value);
    }
    assert_eq!(values["music_colors"], "palette");
    assert_eq!(values["music_shape"], "legacy");
    assert_eq!(values["auto_music"], true);
}
