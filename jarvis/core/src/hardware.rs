//! Какая это колонка: по дереву устройств и настройкам Алисы.

use std::sync::OnceLock;

pub use jarvis_station::model::{Model, detect};

pub fn station_model() -> &'static Model {
    static M: OnceLock<Model> = OnceLock::new();
    M.get_or_init(|| {
        let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        // тип устройства Алисы (quasar.cfg: "deviceType") — запасной признак
        let cfg = read("/system/vendor/quasar/quasar.cfg");
        let product = cfg
            .find("\"deviceType\"")
            .and_then(|i| {
                let rest = &cfg[i + 12..];
                let rest = &rest[rest.find(':')? + 1..];
                let rest = &rest[rest.find('"')? + 1..];
                Some(rest[..rest.find('"')?].to_string())
            })
            .unwrap_or_default();
        detect(
            &read("/proc/device-tree/compatible"),
            &read("/proc/device-tree/amlogic-dt-id"),
            &product,
            &read("/proc/device-tree/model"),
        )
    })
}

pub fn max_assistant_script(data_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    data_dir.parent()
        .map(|dir| dir.join("assistant-mode.sh"))
        .filter(|script| script.is_file())
}
