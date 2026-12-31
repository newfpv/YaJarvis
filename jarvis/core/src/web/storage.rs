//! Раздел «Хранилище»: что из данных Джарвиса занимает место на колонке и что можно освободить.
//! Считаем только свою папку данных: файлы прошивки не перечисляем и не трогаем.
//! Очищается лишь то, что ядро создаст заново само: кеш озвучки, журналы, старые ночные копии
//! и недописанные временные файлы. Настройки, ключи, память и голоса отсюда не удаляются.

use super::{App, bad, reply};
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::Metadata,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

/// Обход флеша не бесплатный: повторное открытие страницы за минуту его не повторяет.
const FRESH_FOR: Duration = Duration::from_secs(60);
/// Временный файл моложе этого может ещё дописываться.
const STALE: Duration = Duration::from_secs(600);
const GROUPS: &[(&str, &str)] = &[
    ("core", "no"), ("update", "no"), ("plugins", "no"), ("cache", "button"), ("phrases", "no"),
    ("leftovers", "button"), ("logs", "confirm"), ("backups", "confirm"), ("sounds", "no"),
    ("themes", "no"), ("personal", "no"),
];
/// Журналы, которые можно удалить на ходу: ядро открывает их заново на каждую запись.
const LOG_FILES: &[&str] = &["journal/jarvis.log", "journal/jarvis.log.1", "jarvisd.prev.log"];

static COUNTED: tokio::sync::Mutex<Option<(Instant, Value)>> = tokio::sync::Mutex::const_new(None);

/// Сколько файл занимает на флеше: блоки, а не длина (у разреженных и сжатых файлов они расходятся).
fn used(meta: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.blocks() * 512
    }
    #[cfg(not(unix))]
    {
        meta.len()
    }
}

fn device(meta: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

fn stale_tmp(name: &str, meta: &Metadata, now: SystemTime) -> bool {
    meta.is_file()
        && name.ends_with(".tmp")
        && meta.modified().ok().and_then(|at| now.duration_since(at).ok()).is_some_and(|age| age > STALE)
}

/// К какой группе относится файл или папка верхнего уровня.
fn group_of(name: &str) -> &'static str {
    if name.ends_with(".new") || name.ends_with(".part")
        || matches!(name, "jarvisd.prev-rust" | "jarvisd.next-rust" | "update-rust.json" | "update-rust.error")
    {
        return "update";
    }
    if super::sale_prep::PRESERVE_JARVIS_FILES.contains(&name) || matches!(name, "rnnt-midi" | "libtflite.so" | "bio_lingware") {
        return "core";
    }
    match name {
        "plugins" | "plugins-data" | "plugins.json" => "plugins",
        "say-cache" | "voice-samples" => "cache",
        "ha-phrases" | "wake-replies" => "phrases",
        "journal" | "jarvisd.prev.log" | "jarvisd.log" | "boot.log" => "logs",
        "backups" => "backups",
        "alarm-sound.bin" | "alarm-sound.json" | "alarm-sounds" | "sounds-custom" | "scenario-sounds" | "sounds" => "sounds",
        "panel" | "display-animations" | "ledpatterns" => "themes",
        _ => "personal",
    }
}

#[derive(Default)]
struct Sizes {
    bytes: u64,
    /// Из них — недописанные временные файлы, которые можно убрать.
    stale: u64,
}

/// Размер файла или папки. По ссылкам и на другие разделы не ходим: считаем только своё.
fn walk(path: &Path, root_dev: u64, now: SystemTime, out: &mut Sizes) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return };
    if !meta.is_dir() {
        let size = used(&meta);
        out.bytes += size;
        if stale_tmp(&path.file_name().unwrap_or_default().to_string_lossy(), &meta, now) {
            out.stale += size;
        }
        return;
    }
    if device(&meta) != root_dev {
        return;
    }
    // Саму папку не считаем: иначе у очищенной группы оставались бы «4 КБ» и кнопка «Очистить».
    let Ok(entries) = std::fs::read_dir(path) else { return };
    for entry in entries.flatten() {
        walk(&entry.path(), root_dev, now, out);
    }
}

fn nightly(name: &str) -> bool {
    name.starts_with("nightly-") && name.ends_with(".zip")
}

fn is_local_dir(path: &Path, root_dev: u64) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && device(&m) == root_dev)
}

fn is_local_file(path: &Path, root_dev: u64) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && device(&m) == root_dev)
}

/// Снимок занятого места. `names` — подписи плагинов по id.
fn snapshot(data: &Path, names: &[(String, String)], now: SystemTime) -> Value {
    let root_dev = std::fs::symlink_metadata(data).map(|m| device(&m)).unwrap_or(0);
    let mut groups: HashMap<&str, u64> = HashMap::new();
    let mut plugins: Vec<(String, u64)> = Vec::new();
    for entry in std::fs::read_dir(data).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let group = group_of(&name);
        if name == "plugins" && is_local_dir(&entry.path(), root_dev) {
            // Свои строки у папок плагинов; недокачанное и запасные копии идут в общий счёт группы.
            for plugin in std::fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                let id = plugin.file_name().to_string_lossy().into_owned();
                let mut size = Sizes::default();
                walk(&plugin.path(), root_dev, now, &mut size);
                *groups.entry("plugins").or_default() += size.bytes;
                if crate::plugins::valid_id(&id) && is_local_dir(&plugin.path(), root_dev) {
                    plugins.push((id, size.bytes));
                }
            }
            continue;
        }
        let mut size = Sizes::default();
        walk(&entry.path(), root_dev, now, &mut size);
        // Недописанное внутри plugins-data не трогаем: это хранилища плагинов.
        let stale = if group == "plugins" { 0 } else { size.stale };
        *groups.entry(group).or_default() += size.bytes - stale;
        *groups.entry("leftovers").or_default() += stale;
    }
    // Хранилище Lua-плагина лежит отдельным файлом: прибавляем к его строке.
    if is_local_dir(&data.join("plugins-data"), root_dev) {
        for (id, bytes) in &mut plugins {
            let p = data.join("plugins-data").join(format!("{id}.json"));
            if let Ok(meta) = std::fs::symlink_metadata(&p) && meta.is_file() && device(&meta) == root_dev {
                *bytes += used(&meta);
            }
        }
    }
    plugins.retain(|(_, bytes)| *bytes > 0);
    plugins.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total: u64 = groups.values().sum();
    json!({
        "jarvis_bytes": total,
        "groups": GROUPS.iter().map(|(id, clear)| {
            let bytes = groups.get(id).copied().unwrap_or(0);
            // Сколько освободит кнопка: у журналов и копий это меньше, чем группа занимает.
            let clearable = match *id {
                "cache" | "leftovers" => bytes,
                "logs" => used_by(&old_logs(data, root_dev)),
                "backups" => used_by(&old_backups(data, root_dev)),
                _ => 0,
            };
            json!({"id": id, "bytes": bytes, "clear": clear, "clearable": clearable})
        }).collect::<Vec<_>>(),
        "plugins": plugins.iter().map(|(id, bytes)| {
            let name = names.iter().find(|(known, _)| known == id).map_or(id.as_str(), |(_, name)| name.as_str());
            json!({"id": id, "name": name, "bytes": bytes})
        }).collect::<Vec<_>>(),
    })
}

/// Журналы, которые уберёт очистка. Живой журнал старых установок и журнал запусков в их число не входят.
fn old_logs(data: &Path, root_dev: u64) -> Vec<PathBuf> {
    let journal_ok = is_local_dir(&data.join("journal"), root_dev);
    LOG_FILES
        .iter()
        .filter(|file| journal_ok || !file.starts_with("journal/"))
        .map(|file| data.join(file))
        .filter(|path| is_local_file(path, root_dev))
        .collect()
}

/// Ночные копии, которые уберёт очистка: все, кроме самой новой (в имени дата).
fn old_backups(data: &Path, root_dev: u64) -> Vec<PathBuf> {
    let dir = data.join("backups");
    if !is_local_dir(&dir, root_dev) {
        return Vec::new();
    }
    let mut copies: Vec<String> = std::fs::read_dir(&dir).into_iter().flatten().flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| nightly(name) && is_local_file(&dir.join(name), root_dev))
        .collect();
    copies.sort_by(|a, b| b.cmp(a));
    copies.iter().skip(1).map(|name| dir.join(name)).collect()
}

fn used_by(paths: &[PathBuf]) -> u64 {
    paths.iter().filter_map(|path| std::fs::symlink_metadata(path).ok()).map(|meta| used(&meta)).sum()
}

/// Удаляет файл или папку и возвращает, сколько освободилось. Ссылку удаляет саму, не то, на что она ведёт.
fn remove(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() {
        return if std::fs::remove_file(path).is_ok() { used(&meta) } else { 0 };
    }
    let mut freed = 0;
    for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
        freed += remove(&entry.path());
    }
    // Папку мог пополнить тот, кто пишет в неё прямо сейчас: тогда она остаётся.
    let _ = std::fs::remove_dir(path);
    freed
}

fn remove_stale_tmp(dir: &Path, root_dev: u64, now: SystemTime, top: bool) -> u64 {
    let mut freed = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
        if meta.is_dir() {
            // В папки плагинов и на другие разделы не заходим.
            if device(&meta) == root_dev && !(top && matches!(name.as_str(), "plugins" | "plugins-data")) {
                freed += remove_stale_tmp(&entry.path(), root_dev, now, false);
            }
        } else if stale_tmp(&name, &meta, now) && std::fs::remove_file(entry.path()).is_ok() {
            freed += used(&meta);
        }
    }
    freed
}

/// Очистка одной группы. None — такую группу здесь не чистят.
fn clear_group(data: &Path, id: &str, now: SystemTime) -> Option<u64> {
    let root_dev = std::fs::symlink_metadata(data).map(|m| device(&m)).unwrap_or(0);
    Some(match id {
        "cache" => ["say-cache", "voice-samples"].iter().map(|dir| {
            let dir = data.join(dir);
            // Папка-ссылка ведёт не к нам: в неё не заходим. Саму папку оставляем, ядро кладёт в неё новые фразы.
            if !is_local_dir(&dir, root_dev) {
                return 0;
            }
            std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| remove(&e.path())).sum::<u64>()
        }).sum(),
        "leftovers" => remove_stale_tmp(data, root_dev, now, true),
        "logs" => old_logs(data, root_dev).iter().map(|path| remove(path)).sum(),
        "backups" => old_backups(data, root_dev).iter().map(|path| remove(path)).sum(),
        _ => return None,
    })
}

async fn counted(app: &App, fresh: bool) -> Value {
    let (data, host) = (app.data_dir.clone(), app.plugins.clone());
    // Считаем в своей задаче: если страницу закрыли посреди обхода, второй рядом не начнётся.
    let mut view = tokio::spawn(async move {
        let mut last = COUNTED.lock().await;
        if !fresh && let Some((at, view)) = last.as_ref() && at.elapsed() < FRESH_FOR {
            return view.clone();
        }
        let names = host.plugin_names();
        let view = tokio::task::spawn_blocking(move || snapshot(&data, &names, SystemTime::now())).await.unwrap_or_else(|_| json!({}));
        *last = Some((Instant::now(), view.clone()));
        view
    })
    .await
    .unwrap_or_else(|_| json!({}));
    let sys = app.telemetry.live_system().await;
    let ours = view["jarvis_bytes"].as_u64().unwrap_or(0);
    view["total_mb"] = json!(sys.disk_total_mb);
    view["free_mb"] = json!(sys.disk_free_mb);
    // Всё остальное на разделе — прошивка и её данные: одно число, без перечня файлов.
    view["system_bytes"] = json!((sys.disk_total_mb.saturating_sub(sys.disk_free_mb) << 20).saturating_sub(ours));
    view
}

pub async fn get(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    reply(StatusCode::OK, counted(&app, query.contains_key("fresh")).await)
}

pub async fn clear(State(app): State<App>, body: Bytes) -> Response {
    #[derive(Deserialize)]
    struct Req {
        id: String,
    }
    let Ok(req) = serde_json::from_slice::<Req>(&body) else { return bad("Нужен id группы") };
    if !GROUPS.iter().any(|(id, clear)| *id == req.id && *clear != "no") {
        return bad("Это здесь не очищается");
    }
    // Сброс и подготовка к продаже стирают те же папки: вдвоём туда не ходим.
    let Ok(_guard) = app.sale_prep_lock.clone().try_lock_owned() else {
        return reply(StatusCode::CONFLICT, json!({"error": "Идёт другое обслуживание, попробуйте позже"}));
    };
    if req.id == "cache" && app.engine.talking() {
        return reply(StatusCode::CONFLICT, json!({"error": "Джарвис сейчас говорит, попробуйте через минуту"}));
    }
    let (data, id) = (app.data_dir.clone(), req.id.clone());
    let freed = tokio::task::spawn_blocking(move || clear_group(&data, &id, SystemTime::now())).await.ok().flatten().unwrap_or(0);
    log::info!("хранилище: очищено «{}», освобождено {} КБ", req.id, freed >> 10);
    let mut view = counted(&app, true).await;
    view["freed"] = json!(freed);
    reply(StatusCode::OK, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jarvis-storage-{tag}-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(path: &Path, bytes: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![7u8; bytes]).unwrap();
    }

    fn aged(path: &Path) {
        let old = SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
    }

    fn bytes(view: &Value, id: &str) -> u64 {
        view["groups"].as_array().unwrap().iter().find(|g| g["id"] == id).unwrap()["bytes"].as_u64().unwrap()
    }

    #[test]
    fn every_name_has_a_group_and_only_safe_groups_can_be_cleared() {
        for (name, group) in [
            ("jarvisd", "core"), ("wake.bin", "core"), ("bio_lingware", "core"),
            ("jarvisd.prev-rust", "update"), ("jarvis-vqe.new", "update"), ("jarvisd.next.part", "update"), ("update-rust.json", "update"),
            ("plugins", "plugins"), ("plugins-data", "plugins"), ("say-cache", "cache"), ("voice-samples", "cache"),
            ("wake-replies", "phrases"), ("ha-phrases", "phrases"), ("journal", "logs"), ("jarvisd.log", "logs"),
            ("backups", "backups"), ("alarm-sounds", "sounds"), ("panel", "themes"),
            ("settings.json", "personal"), ("secrets.key", "personal"), ("voiceprints.json", "personal"), ("что-то новое", "personal"),
        ] {
            assert_eq!(group_of(name), group, "{name}");
            assert!(GROUPS.iter().any(|(id, _)| *id == group), "{group}");
        }
        let dir = scratch("refuse");
        put(&dir.join("settings.json"), 100);
        for id in ["personal", "core", "plugins", "phrases", "update", "sounds", "themes", "../..", ""] {
            assert_eq!(clear_group(&dir, id, SystemTime::now()), None, "{id}");
        }
        assert!(dir.join("settings.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn snapshot_counts_groups_and_gives_every_plugin_its_own_line() {
        let dir = scratch("count");
        put(&dir.join("jarvisd"), 40_000);
        put(&dir.join("plugins/weather/main.lua"), 9_000);
        put(&dir.join("plugins/vosk/data/model.bin"), 90_000);
        put(&dir.join("plugins/vosk.dl.zip"), 5_000);
        put(&dir.join("plugins-data/weather.json"), 3_000);
        put(&dir.join("say-cache/a.pcm"), 20_000);
        put(&dir.join("backups/nightly-2026-12-27.zip"), 6_000);
        put(&dir.join("backups/nightly-2026-12-28.zip"), 6_000);
        put(&dir.join("settings.json"), 2_000);
        put(&dir.join("settings.json.tmp"), 8_000);
        aged(&dir.join("settings.json.tmp"));
        put(&dir.join("timers.json.tmp"), 1_000);
        let view = snapshot(&dir, &[("weather".into(), "Погода".into())], SystemTime::now());
        let plugins = view["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 2, "недокачанный архив — не плагин");
        assert_eq!((plugins[0]["id"].as_str(), plugins[0]["name"].as_str()), (Some("vosk"), Some("vosk")), "тяжёлый первым, без имени — id");
        assert_eq!(plugins[1]["name"], "Погода");
        assert!(plugins[1]["bytes"].as_u64().unwrap() >= 12_000, "папка плагина и его хранилище вместе");
        assert!(bytes(&view, "plugins") >= 107_000);
        assert!(bytes(&view, "core") >= 40_000 && bytes(&view, "cache") >= 20_000);
        // Старый недописанный файл можно убрать, свежий ещё пишется и считается у хозяина.
        assert!((8_000..12_000).contains(&bytes(&view, "leftovers")), "{}", bytes(&view, "leftovers"));
        assert!(bytes(&view, "personal") >= 3_000);
        // Кнопка обещает ровно то, что уберёт: новейшая копия остаётся, поэтому из двух копий освободится одна.
        let clearable = |id: &str| view["groups"].as_array().unwrap().iter().find(|g| g["id"] == id).unwrap()["clearable"].as_u64().unwrap();
        assert!(clearable("backups") >= 6_000 && clearable("backups") < bytes(&view, "backups"));
        assert_eq!(clearable("cache"), bytes(&view, "cache"));
        assert_eq!(clearable("leftovers"), bytes(&view, "leftovers"));
        assert_eq!((clearable("logs"), clearable("personal"), clearable("plugins")), (0, 0, 0));
        let sum: u64 = GROUPS.iter().map(|(id, _)| bytes(&view, id)).sum();
        assert_eq!(view["jarvis_bytes"].as_u64(), Some(sum));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clearing_removes_only_what_the_core_can_make_again() {
        let dir = scratch("clear");
        for file in ["say-cache/a.pcm", "say-cache/deep/b.pcm", "voice-samples/c.pcm", "journal/jarvis.log", "journal/jarvis.log.1",
            "jarvisd.prev.log", "jarvisd.log", "boot.log", "backups/nightly-2026-12-26.zip", "backups/nightly-2026-12-27.zip",
            "backups/nightly-2026-12-28.zip", "backups/manual.zip", "settings.json", "voiceprints.json", "wake-replies/r.pcm",
            "old.tmp", "panel/x.tmp", "plugins/vosk/data/z.tmp", "plugins-data/weather.json.tmp", "fresh.tmp"] {
            put(&dir.join(file), 4_000);
        }
        for file in ["old.tmp", "panel/x.tmp", "plugins/vosk/data/z.tmp", "plugins-data/weather.json.tmp"] {
            aged(&dir.join(file));
        }
        std::fs::create_dir_all(dir.join("dir.tmp")).unwrap();
        let now = SystemTime::now();
        let left = |file: &str| dir.join(file).exists();

        assert!(clear_group(&dir, "cache", now).unwrap() >= 12_000);
        assert!(!left("say-cache/a.pcm") && !left("say-cache/deep") && !left("voice-samples/c.pcm"));
        assert!(left("say-cache") && left("voice-samples"), "сами папки остаются");

        let promised = |id: &str| {
            let view = snapshot(&dir, &[], now);
            view["groups"].as_array().unwrap().iter().find(|g| g["id"] == id).unwrap()["clearable"].as_u64().unwrap()
        };
        let logs = promised("logs");
        assert_eq!(clear_group(&dir, "logs", now), Some(logs), "освобождается ровно обещанное");
        assert!(logs >= 12_000);
        assert!(!left("journal/jarvis.log") && !left("journal/jarvis.log.1") && !left("jarvisd.prev.log"));
        assert!(left("jarvisd.log") && left("boot.log"), "живой журнал старых установок и журнал запусков не трогаем");
        // Оставшиеся журналы занимают место, но чистить больше нечего: кнопка должна пропасть.
        assert_eq!(promised("logs"), 0);
        assert!(bytes(&snapshot(&dir, &[], now), "logs") >= 8_000);

        let copies = promised("backups");
        assert_eq!(clear_group(&dir, "backups", now), Some(copies));
        assert!(copies >= 8_000);
        assert_eq!(promised("backups"), 0);
        assert!(left("backups/nightly-2026-12-28.zip") && left("backups/manual.zip"));
        assert!(!left("backups/nightly-2026-12-27.zip") && !left("backups/nightly-2026-12-26.zip"));
        assert_eq!(clear_group(&dir, "backups", now), Some(0), "последнюю копию не удаляем");

        assert!(clear_group(&dir, "leftovers", now).unwrap() >= 8_000);
        assert!(!left("old.tmp") && !left("panel/x.tmp"));
        assert!(left("fresh.tmp") && left("dir.tmp") && left("plugins/vosk/data/z.tmp") && left("plugins-data/weather.json.tmp"));

        assert!(left("settings.json") && left("voiceprints.json") && left("wake-replies/r.pcm"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_neither_followed_nor_emptied() {
        let dir = scratch("links");
        let outside = scratch("outside");
        put(&outside.join("precious.bin"), 50_000);
        put(&outside.join("jarvis.log"), 12_000);
        put(&outside.join("nightly-2026-12-20.zip"), 12_000);
        std::os::unix::fs::symlink(&outside, dir.join("say-cache")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("journal")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("backups")).unwrap();
        std::fs::create_dir_all(dir.join("voice-samples")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("voice-samples/link")).unwrap();
        let view = snapshot(&dir, &[], SystemTime::now());
        assert!(bytes(&view, "cache") < 20_000, "чужая папка не наша");
        assert_eq!(clear_group(&dir, "cache", SystemTime::now()), Some(0));
        assert_eq!(clear_group(&dir, "logs", SystemTime::now()), Some(0));
        assert_eq!(clear_group(&dir, "backups", SystemTime::now()), Some(0));
        assert!(outside.join("precious.bin").exists());
        assert!(outside.join("jarvis.log").exists());
        assert!(outside.join("nightly-2026-12-20.zip").exists());
        assert!(!dir.join("voice-samples/link").exists(), "сама ссылка убрана");
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);

        let dir = scratch("backup-link");
        let outside = scratch("backup-outside");
        put(&outside.join("real.zip"), 12_000);
        put(&dir.join("backups/nightly-2026-12-28.zip"), 6_000);
        std::os::unix::fs::symlink(outside.join("real.zip"), dir.join("backups/nightly-2026-12-27.zip")).unwrap();
        assert_eq!(clear_group(&dir, "backups", SystemTime::now()), Some(0));
        assert!(outside.join("real.zip").exists());
        assert!(dir.join("backups/nightly-2026-12-27.zip").exists());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }
}
