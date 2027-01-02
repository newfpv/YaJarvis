//! Резервное копирование и восстановление настроек, памяти и данных плагинов.

mod transaction;
pub(crate) use transaction::recover;

use super::{App, bad, reply};
use crate::{hardware, plugins::install::free_mb};
use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{StatusCode, header},
    response::Response,
};
use jarvis_station::{
    backup::{
        BackupFile, BackupManifest, BackupPlugin, DATA_PREFIX, FORMAT, MANIFEST_NAME, MAX_FILES,
        MAX_SINGLE_FILE, MAX_UNPACKED, MAX_ZIP, RESTORE_PLUGINS_FILE, SCHEMA_VERSION,
        allowed_backup_path, is_embedded_voice_id, is_valid_plugin_id,
        pending_rust_plugins, sha256_bytes, validate_manifest, verify_and_prepare_file,
    },
    sync_dir,
};
#[cfg(unix)]
use jarvis_station::backup::is_secret_path;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Cursor, Read, Write},
    path::Path,
};

#[derive(Debug, Serialize)]
pub(crate) struct RestoreReport {
    pub schema_version: u32,
    pub app_version: String,
    pub files: usize,
    pub pending_plugins: Vec<String>,
}

fn collect_root_files(data_dir: &Path, out: &mut BTreeSet<String>) {
    for name in [
        "settings.json",
        "plugins.json",
        "chatgpt-chat.json",
        "chatgpt-chat-archive.jsonl",
    ] {
        let path = data_dir.join(name);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
            out.insert(name.to_string());
        }
    }
    walk_dir(&data_dir.join("profile-memory"), "profile-memory", out);
    walk_dir(&data_dir.join("panel"), "panel", out);
    let pd = data_dir.join("plugins-data");
    if let Ok(entries) = fs::read_dir(pd) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let rel = format!("plugins-data/{}", entry.file_name().to_string_lossy());
            if allowed_backup_path(&rel) {
                out.insert(rel);
            }
        }
    }
}

fn walk_dir(dir: &Path, prefix: &str, out: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".tmp") || name.ends_with(".old") || name.ends_with(".write") {
            continue;
        }
        let rel = format!("{prefix}/{name}");
        if ft.is_dir() {
            walk_dir(&entry.path(), &rel, out);
        } else if ft.is_file() && allowed_backup_path(&rel) {
            out.insert(rel);
        }
    }
}

fn collect_plugin_files(data_dir: &Path, out: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(data_dir.join("plugins")) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().to_string();
        if !is_valid_plugin_id(&id) || is_embedded_voice_id(&id) {
            continue;
        }
        let plugin_dir = entry.path();
        let is_lua = fs::read(plugin_dir.join("plugin.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .is_some_and(|v| v["kind"] == "lua");
        let base = format!("plugins/{id}");
        if is_lua {
            walk_dir(&plugin_dir, &base, out);
        } else {
            let data_json = plugin_dir.join("data.json");
            if fs::symlink_metadata(&data_json).is_ok_and(|m| m.file_type().is_file()) {
                out.insert(format!("{base}/data.json"));
            }
            let data_sub = plugin_dir.join("data");
            if fs::symlink_metadata(&data_sub).is_ok_and(|m| m.file_type().is_dir()) {
                walk_dir(&data_sub, &format!("{base}/data"), out);
            }
        }
    }
}

// Внутренний формат приватных данных определяет плагин. Даже в JSON
// чувствительные поля могут называться иначе, чем ожидает ядро.
fn private_plugin_file(rel: &str) -> bool {
    rel.strip_prefix("plugins/").and_then(|path| path.split_once('/'))
        .is_some_and(|(_, path)| path == "data/private" || path.starts_with("data/private/"))
}

/// Данные плагина, где лежат входы и ключи, но это не JSON: вычистить их нельзя, поэтому копия без ключей их пропускает.
fn is_plugin_payload(rel: &str) -> bool {
    rel.starts_with("plugins/") && !rel.ends_with(".json") && !rel.ends_with(".lua") && crate::secrets::is_secret_payload(rel)
}

/// Описание плагина: поле `key` в нём называет настройку, секретов там не бывает.
fn is_manifest(rel: &str) -> bool {
    rel.starts_with("plugins/") && rel.split('/').count() == 3 && rel.ends_with("/plugin.json")
}

/// JSON, которым владеет ядро и который на диске хранится зашифрованным.
fn is_core_secret_file(rel: &str) -> bool {
    matches!(rel, "settings.json" | "plugins.json")
        || (rel.starts_with("plugins-data/") && rel.ends_with(".json"))
}

fn is_sensitive_json(rel: &str) -> bool {
    is_core_secret_file(rel)
        || (rel.starts_with("plugins/") && rel.ends_with(".json"))
        || rel == "chatgpt-chat.json"
}

/// Подготовить файл для архива: плагинные не-JSON данные и нечитаемые чувствительные JSON
/// пропускаются, из остальных JSON вычищаются секреты.
fn redact_for_backup(rel: &str, bytes: Vec<u8>) -> Option<Vec<u8>> {
    if is_plugin_payload(rel) {
        log::info!("бэкап: {rel} пропущен: в нём ключи плагина");
        return None;
    }
    if !rel.ends_with(".json") || is_manifest(rel) {
        return Some(bytes);
    }
    let mut value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            if is_sensitive_json(rel) {
                log::warn!("бэкап: {rel} пропущен: не JSON ({error})");
                return None;
            }
            return Some(bytes);
        }
    };
    crate::secrets::redact_json(&mut value);
    serde_json::to_vec(&value).ok()
}

/// Подготовить файл для архива с включённой галкой: секреты остаются открытым текстом
/// (как в старых копиях), а зашифрованные данные ядра расшифровываются.
fn include_for_backup(data_dir: &Path, rel: &str, bytes: Vec<u8>) -> Result<Option<Vec<u8>>, String> {
    if is_manifest(rel) || !rel.ends_with(".json") {
        return Ok(Some(bytes));
    }
    let mut value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            if is_sensitive_json(rel) {
                log::warn!("бэкап: {rel} пропущен: не JSON ({error})");
                return Ok(None);
            }
            return Ok(Some(bytes));
        }
    };
    match crate::secrets::SecretBox::open_existing(data_dir).map_err(|e| e.to_string())? {
        Some(secrets) => {
            let failed = secrets.decrypt_json(&mut value);
            if failed > 0 {
                return Err(format!("Бэкап с ключами не создан: {failed} секретов в {rel} не расшифровано"));
            }
        }
        None if crate::secrets::has_encrypted(&value) => {
            return Err(format!("Бэкап с ключами не создан: нет secrets.key для {rel}"));
        }
        None => {}
    }
    serde_json::to_vec(&value).map(Some).map_err(|e| e.to_string())
}

/// Подготовить файл из архива к записи: если ключи в архив не включали, секреты из него
/// не импортируются, вместо них остаются значения с этой колонки; данные ядра снова шифруются.
fn prepare_restore_file(
    data_dir: &Path,
    rel: &str,
    bytes: &[u8],
    import_secrets: bool,
) -> Result<Option<Vec<u8>>, String> {
    if private_plugin_file(rel) || is_plugin_payload(rel) {
        return Ok(if import_secrets { Some(bytes.to_vec()) } else { None });
    }
    if !rel.ends_with(".json") || is_manifest(rel) {
        return Ok(Some(bytes.to_vec()));
    }
    let mut incoming: Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(_) if is_sensitive_json(rel) => {
            log::warn!("восстановление: {rel} пропущен: не JSON");
            return Ok(None);
        }
        Err(error) => return Err(format!("{rel}: {error}")),
    };
    let local = crate::secrets::read_decrypted(data_dir, &data_dir.join(rel)).unwrap_or(Value::Null);
    if import_secrets {
        crate::secrets::keep_local_when_secrets_empty(&local, &mut incoming);
    } else {
        crate::secrets::preserve_secrets(&local, &mut incoming);
    }
    if rel == "settings.json" {
        crate::secrets::keep_local_backup_setting(&local, &mut incoming);
        // Архив не даёт разрешения отправлять звук комнаты в облако.
        if let Some(settings) = incoming.as_object_mut() {
            settings.remove("wake_cloud_check");
        }
    }
    if is_core_secret_file(rel) {
        let secrets = crate::secrets::SecretBox::open(data_dir).map_err(|e| e.to_string())?;
        if import_secrets {
            let failed = secrets.decrypt_json(&mut incoming);
            if failed > 0 {
                log::warn!("восстановление: {failed} чужих шифров в {rel} отброшено");
            }
        }
        secrets.encrypt_json(&mut incoming);
        return serde_json::to_vec_pretty(&incoming).map(Some).map_err(|e| e.to_string());
    }
    serde_json::to_vec_pretty(&incoming).map(Some).map_err(|e| e.to_string())
}

pub(crate) fn build_backup_archive(
    data_dir: &Path,
    plugins: Vec<BackupPlugin>,
    app_version: &str,
    model: &str,
    arch: &str,
    created_at: &str,
    include_secrets: bool,
) -> Result<Vec<u8>, String> {
    let mut paths = BTreeSet::new();
    collect_root_files(data_dir, &mut paths);
    collect_plugin_files(data_dir, &mut paths);
    if !paths.contains("settings.json") {
        return Err("Файл settings.json не найден на колонке".into());
    }
    if paths.len() > MAX_FILES {
        return Err("Слишком много файлов для резервной копии".into());
    }

    let mut manifest_files = Vec::new();
    let mut contents = Vec::new();
    let mut total = 0u64;
    for rel in paths {
        if !include_secrets && private_plugin_file(&rel) {
            continue;
        }
        let full = data_dir.join(&rel);
        let meta = fs::symlink_metadata(&full).map_err(|e| format!("{rel}: {e}"))?;
        if meta.len() > MAX_SINGLE_FILE as u64 {
            return Err(format!("Файл {rel} слишком большой для бэкапа"));
        }
        let bytes = fs::read(&full).map_err(|e| format!("{rel}: {e}"))?;
        if bytes.len() > MAX_SINGLE_FILE {
            return Err(format!("Файл {rel} слишком большой для бэкапа"));
        }
        let prepared = if private_plugin_file(&rel) {
            Some(bytes)
        } else if include_secrets {
            include_for_backup(data_dir, &rel, bytes)?
        } else {
            redact_for_backup(&rel, bytes)
        };
        let Some(bytes) = prepared else { continue };
        total = total
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| "Превышен размер бэкапа".to_string())?;
        if total > MAX_UNPACKED as u64 {
            return Err("Данные превышают допустимый размер бэкапа".into());
        }
        manifest_files.push(BackupFile {
            path: rel.clone(),
            sha256: sha256_bytes(&bytes),
            size: bytes.len() as u64,
        });
        contents.push((rel, bytes));
    }

    let manifest = BackupManifest {
        format: FORMAT.into(),
        schema_version: SCHEMA_VERSION,
        app_version: app_version.into(),
        created_at: created_at.into(),
        model: model.into(),
        arch: arch.into(),
        files: manifest_files,
        plugins,
        secrets_included: include_secrets,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(MANIFEST_NAME, opts)
        .map_err(|e| e.to_string())?;
    zip.write_all(&manifest_bytes).map_err(|e| e.to_string())?;
    for (rel, bytes) in contents {
        zip.start_file(format!("{DATA_PREFIX}{rel}"), opts)
            .map_err(|e| e.to_string())?;
        zip.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    let archive = zip.finish().map_err(|e| e.to_string())?.into_inner();
    if archive.len() > MAX_ZIP {
        return Err("Архив бэкапа превышает допустимый размер".into());
    }
    Ok(archive)
}

pub(crate) fn parse_and_verify_backup(
    raw: &[u8],
) -> Result<(BackupManifest, Vec<(String, Vec<u8>)>), String> {
    if raw.len() > MAX_ZIP {
        return Err(format!("Архив бэкапа больше {} МБ", MAX_ZIP >> 20));
    }
    let mut zr =
        zip::ZipArchive::new(Cursor::new(raw)).map_err(|_| "Это не zip-архив бэкапа".to_string())?;

    let mut manifest_idx = None;
    let mut data_entries: BTreeMap<String, usize> = BTreeMap::new();
    for i in 0..zr.len() {
        let f = zr.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().replace('\\', "/");
        if f.is_dir() {
            continue;
        }
        if f.is_symlink() || !f.is_file() {
            return Err(format!("В бэкапе недопустимый файл: {name}"));
        }
        if name == MANIFEST_NAME {
            if manifest_idx.is_some() {
                return Err("В бэкапе несколько backup.json".into());
            }
            manifest_idx = Some(i);
            continue;
        }
        if let Some(rel) = name.strip_prefix(DATA_PREFIX)
            && data_entries.insert(rel.to_string(), i).is_some()
        {
            return Err(format!("Повторяющийся файл в архиве: {name}"));
        }
    }

    let manifest_idx = manifest_idx.ok_or_else(|| "В архиве отсутствует backup.json".to_string())?;
    let mut mf_bytes = Vec::new();
    {
        let mut mf = zr.by_index(manifest_idx).map_err(|e| e.to_string())?;
        mf.by_ref()
            .take((1 << 20) + 1)
            .read_to_end(&mut mf_bytes)
            .map_err(|e| e.to_string())?;
    }
    if mf_bytes.len() > (1 << 20) {
        return Err("Манифест бэкапа слишком большой".into());
    }
    let manifest: BackupManifest =
        serde_json::from_slice(&mf_bytes).map_err(|_| "Неверный формат backup.json".to_string())?;
    validate_manifest(&manifest)?;

    let mut total = 0usize;
    let mut verified = Vec::with_capacity(manifest.files.len());
    for entry in &manifest.files {
        let Some(&idx) = data_entries.get(&entry.path) else {
            return Err(format!("В архиве отсутствует файл {}", entry.path));
        };
        let mut raw_file = Vec::new();
        {
            let mut zf = zr.by_index(idx).map_err(|e| e.to_string())?;
            zf.by_ref()
                .take((MAX_SINGLE_FILE + 1) as u64)
                .read_to_end(&mut raw_file)
                .map_err(|e| e.to_string())?;
        }
        total = total
            .checked_add(raw_file.len())
            .ok_or_else(|| "Превышен размер распакованного бэкапа".to_string())?;
        if total > MAX_UNPACKED {
            return Err("Распакованный бэкап превышает допустимый размер".into());
        }
        let processed = verify_and_prepare_file(entry, &raw_file, &manifest)?;
        verified.push((entry.path.clone(), processed));
    }
    Ok((manifest, verified))
}

fn check_restore_space(data_dir: &Path, files: &[(String, Vec<u8>)]) -> Result<(), String> {
    let total_bytes: usize = files.iter().map(|(_, b)| b.len()).sum();
    let free = free_mb(data_dir);
    if free < ((total_bytes >> 20) + 2) as u64 {
        return Err(format!(
            "Мало места на колонке для восстановления: свободно {free} МБ"
        ));
    }
    Ok(())
}

pub(crate) fn apply_verified_backup(
    data_dir: &Path,
    manifest: &BackupManifest,
    files: &[(String, Vec<u8>)],
) -> Result<RestoreReport, String> {
    let pending: Vec<BackupPlugin> = pending_rust_plugins(manifest)
        .into_iter()
        .filter(|p| !data_dir.join("plugins").join(&p.id).join("plugin.json").is_file())
        .collect();
    let marker = if pending.is_empty() { None } else {
        Some(serde_json::to_vec_pretty(&pending).map_err(|e| e.to_string())?)
    };
    let mut prepared: Vec<(String, Option<Vec<u8>>)> = Vec::new();
    for (name, data) in files {
        if let Some(bytes) = prepare_restore_file(data_dir, name, data, manifest.secrets_included)? {
            prepared.push((name.clone(), Some(bytes)));
        }
    }
    prepared.push((RESTORE_PLUGINS_FILE.to_string(), marker));
    let changes: Vec<(&str, Option<&[u8]>)> = prepared
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_deref()))
        .collect();
    transaction::apply(data_dir, &changes).map_err(|e| e.to_string())?;

    Ok(RestoreReport {
        schema_version: manifest.schema_version,
        app_version: manifest.app_version.clone(),
        files: files.len(),
        pending_plugins: pending.into_iter().map(|p| p.id).collect(),
    })
}

#[cfg(test)]
pub(crate) fn apply_backup_archive(data_dir: &Path, raw: &[u8]) -> Result<RestoreReport, String> {
    let (manifest, files) = parse_and_verify_backup(raw)?;
    apply_verified_backup(data_dir, &manifest, &files)
}

pub async fn download(State(app): State<App>) -> Response {
    let data_dir = app.data_dir.clone();
    let plugins = app.plugins.backup_plugins();
    let model = hardware::station_model().id.to_string();
    let arch = jarvis_station::arch().to_string();
    let created_at = jiff::Timestamp::now().to_string();
    let date = app.store.now().strftime("%Y-%m-%d").to_string();
    let include_secrets = app.store.get().backup_include_sensitive;

    let result = tokio::task::spawn_blocking(move || {
        build_backup_archive(&data_dir, plugins, crate::version(), &model, &arch, &created_at, include_secrets)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);

    let bytes = match result {
        Ok(b) => b,
        Err(error) => return bad(error),
    };
    let len = bytes.len();
    let disp = format!("attachment; filename=yajarvis-backup-{date}.zip");
    Response::builder()
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::CONTENT_DISPOSITION, disp)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_LENGTH, len)
        .body(Body::from(bytes))
        .unwrap()
}

pub async fn restore(State(app): State<App>, body: Bytes) -> Response {
    if app.engine.talking() || app.engine.music.playing() {
        return bad("Остановите разговор и музыку перед восстановлением бэкапа");
    }
    static RESTORING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Ok(guard) = RESTORING.try_lock() else {
        return bad("Восстановление уже выполняется");
    };
    let parsed = tokio::task::spawn_blocking(move || parse_and_verify_backup(&body))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
    let (manifest, files) = match parsed {
        Ok(v) => v,
        Err(error) => return bad(error),
    };

    if let Err(error) = check_restore_space(&app.data_dir, &files) { return bad(error); }
    if app.engine.talking() || app.engine.music.playing() {
        return bad("Остановите разговор и музыку перед восстановлением бэкапа");
    }
    // Complete the transaction even if the uploading client disconnects.
    tokio::spawn(async move {
        let running = app.plugins.running_ids();
        app.plugins.stop_all().await;

        let data_dir = app.data_dir.clone();
        let report = tokio::task::spawn_blocking(move || {
            apply_verified_backup(&data_dir, &manifest, &files)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);

        match report {
            Ok(report) => {
                log::info!(
                    "бэкап: восстановлено {} файлов (от версии {}, отложено плагинов: {})",
                    report.files,
                    report.app_version,
                    report.pending_plugins.len()
                );
                let will_restart = app.updater.can_self_update();
                if will_restart {
                    tokio::spawn(async move {
                        let _guard = guard;
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        crate::led::release_for_exit();
                        std::process::exit(0);
                    });
                } else {
                    for id in running { app.plugins.start(&id).await; }
                }
                reply(StatusCode::OK, json!({
                    "ok": true,
                    "restarting": will_restart,
                    "schema_version": report.schema_version,
                    "app_version": report.app_version,
                    "files": report.files,
                    "pending_plugins": report.pending_plugins,
                }))
            }
            Err(error) => {
                for id in running { app.plugins.start(&id).await; }
                bad(error)
            }
        }
    }).await.unwrap_or_else(|e| bad(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::rand_hex;
    use jarvis_station::backup::BackupPlugin;

    #[test]
    fn backup_cannot_grant_cloud_name_consent() {
        let root = std::env::temp_dir().join(format!("jarvis-bk-name-{}", rand_hex(6)));
        fs::create_dir_all(&root).unwrap();
        let data = br#"{"wake_cloud_check":true,"wake_check":true}"#;
        for import in [false, true] {
            let bytes = prepare_restore_file(&root, "settings.json", data, import).unwrap().unwrap();
            let s: crate::settings::Settings = serde_json::from_slice(&bytes).unwrap();
            assert!(s.wake_check && !s.wake_cloud_check);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn backup_without_secrets_omits_private_tree_and_preserves_local_files_from_old_archives() {
        let root = std::env::temp_dir().join(format!("jarvis-bk-privacy-{}", rand_hex(6)));
        let private = "plugins/demo/data/private";
        fs::create_dir_all(root.join(private).join("nested")).unwrap();
        fs::write(root.join("settings.json"), b"{}").unwrap();
        let paths = ["state.enc", "nested/blob.dat", "auth.json", "custom.lua"];
        for path in paths {
            fs::write(root.join(private).join(path), b"local-only").unwrap();
        }
        let archive = build_backup_archive(&root, vec![], "1", "lite", "arm64", "2026-12-29T00:00:00Z", false).unwrap();
        let (manifest, mut files) = parse_and_verify_backup(&archive).unwrap();
        assert!(!files.iter().any(|(path, _)| private_plugin_file(path)));
        assert!(!private_plugin_file("plugins/demo/data/private2/state.enc"));
        for path in paths {
            files.push((format!("{private}/{path}"), b"old-backup".to_vec()));
        }
        apply_verified_backup(&root, &manifest, &files).unwrap();
        for path in paths {
            assert_eq!(fs::read(root.join(private).join(path)).unwrap(), b"local-only");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn backup_restore_keeps_private_plugin_subtree_owner_only_and_rejects_invalid_paths() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = std::env::temp_dir().join(format!("jarvis-bk-private-{}", rand_hex(6)));
        let src=root.join("src");
        let dst=root.join("dst");
        let data="plugins/fixture-local/data";
        fs::create_dir_all(src.join(data).join("private/nested")).unwrap();
        fs::create_dir_all(src.join(data).join("private2")).unwrap();
        fs::write(src.join("settings.json"),r#"{"active":"default"}"#).unwrap();
        fs::write(src.join("plugins/fixture-local/plugin.json"),r#"{"kind":"rust"}"#).unwrap();
        fs::write(src.join(data).join("private/state.enc"),b"synthetic-ciphertext").unwrap();
        fs::write(src.join(data).join("private/nested/state.bin"),b"synthetic-nested").unwrap();
        fs::write(src.join(data).join("private2/cache.bin"),b"ordinary-data").unwrap();
        fs::create_dir_all(src.join(data).join("private/local-only.write")).unwrap();
        fs::write(src.join(data).join("private/local-only.write/key"), b"not-portable").unwrap();
        fs::create_dir_all(&dst).unwrap();
        for include_secrets in [false, true] {
            let archive = build_backup_archive(&src, vec![], "0.11.9", "lite", "arm64", "2026-12-29T00:00:00Z", include_secrets).unwrap();
            let (manifest, files) = parse_and_verify_backup(&archive).unwrap();
            assert_eq!(manifest.secrets_included, include_secrets);
            assert!(!files.iter().any(|(path, _)| path.contains("local-only.write")));
            assert_eq!(files.iter().any(|(path, bytes)| path.ends_with("/private/state.enc")
                && bytes == b"synthetic-ciphertext"), include_secrets);
            assert!(files.iter().any(|(path, _)| path.ends_with("/private2/cache.bin")));
            apply_backup_archive(&dst, &archive).unwrap();
            assert!(!dst.join(data).join("private/local-only.write").exists());
        }
        let archive=build_backup_archive(&src,vec![],"0.11.9","lite","arm64","2026-12-29T00:00:00Z",true).unwrap();
        let mode=|p:&Path|fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        fs::create_dir_all(&dst).unwrap();
        fs::create_dir(root.join("ordinary-mode")).unwrap();
        apply_backup_archive(&dst,&archive).unwrap();
        assert_eq!(mode(&dst.join(data).join("private")),0o700);
        assert_eq!(mode(&dst.join(data).join("private/nested")),0o700);
        assert_eq!(mode(&dst.join(data).join("private/state.enc")),0o600);
        assert_eq!(mode(&dst.join(data).join("private/nested/state.bin")),0o600);
        assert_eq!(mode(&dst.join(data).join("private2")),mode(&root.join("ordinary-mode")));
        assert_eq!(fs::read(dst.join(data).join("private/state.enc")).unwrap(),b"synthetic-ciphertext");
        // Repeat restore keeps an existing valid private boundary; an existing nested
        // directory's mode is not rewritten just because it is inside that boundary.
        fs::set_permissions(dst.join(data).join("private/nested"),fs::Permissions::from_mode(0o755)).unwrap();
        apply_backup_archive(&dst,&archive).unwrap();
        assert_eq!(mode(&dst.join(data).join("private")),0o700);
        assert_eq!(mode(&dst.join(data).join("private/nested")),0o755);
        let invalid=root.join("invalid");
        fs::create_dir_all(invalid.join(data).join("private")).unwrap();
        fs::set_permissions(invalid.join(data).join("private"),fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(invalid.join(data).join("private/state.enc"),b"existing").unwrap();
        let err=apply_backup_archive(&invalid,&archive).unwrap_err();
        assert!(err.contains("private") && err.contains("0700"),"{err}");
        assert_eq!(mode(&invalid.join(data).join("private")),0o755);
        assert_eq!(fs::read(invalid.join(data).join("private/state.enc")).unwrap(),b"existing");
        let outside=root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("state.enc"),b"outside").unwrap();
        let linked=root.join("linked");
        fs::create_dir_all(linked.join(data)).unwrap();
        symlink(&outside,linked.join(data).join("private")).unwrap();
        assert!(apply_backup_archive(&linked,&archive).is_err());
        assert_eq!(fs::read(outside.join("state.enc")).unwrap(),b"outside");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn backup_and_restore_roundtrip_filters_wav_and_tracks_pending_rust_plugins() {
        let src = std::env::temp_dir().join(format!("jarvis-bk-src-{}", rand_hex(6)));
        let dst = std::env::temp_dir().join(format!("jarvis-bk-dst-{}", rand_hex(6)));
        fs::create_dir_all(src.join("plugins-data")).unwrap();
        fs::create_dir_all(src.join("plugins/weather")).unwrap();
        fs::create_dir_all(src.join("plugins/youtube/data")).unwrap();
        fs::create_dir_all(src.join("plugins/training/data/wake-profiles")).unwrap();

        fs::write(
            src.join("settings.json"),
            r#"{"active":"default","city":"Москва","vol_scale":2,"place_moved":true,"openai_key":"sk-backup-secret"}"#,
        )
        .unwrap();
        fs::write(
            src.join("plugins.json"),
            r#"{"weather":{"enabled":true,"settings":{"token":"plugin-backup-secret"}},"youtube":{"enabled":true},"chatgpt":{"enabled":true}}"#,
        )
        .unwrap();
        fs::write(src.join(super::super::auth::SESSIONS_FILE), b"local session records").unwrap();
        fs::write(src.join("chatgpt-chat.json"), r#"{"profile":"Имя"}"#).unwrap();
        fs::write(src.join("chatgpt-chat-archive.jsonl"), "{\"user\":\"hi\",\"bot\":\"ok\"}\n").unwrap();
        fs::write(src.join("plugins-data/weather.json"), r#"{"last":"sunny","token":"lua-backup-secret"}"#).unwrap();
        fs::write(
            src.join("plugins/weather/plugin.json"),
            r#"{"id":"weather","name":"Погода","version":"1.1.0","kind":"lua","main":"main.lua","category":"info","settings":[{"key":"token","type":"secret"}]}"#,
        )
        .unwrap();
        fs::write(src.join("plugins/weather/main.lua"), "return {}").unwrap();
        fs::write(
            src.join("plugins/youtube/plugin.json"),
            r#"{"id":"youtube","name":"YouTube","version":"1.0.0","kind":"rust","main":"youtube","category":"media"}"#,
        )
        .unwrap();
        fs::write(src.join("plugins/youtube/youtube"), b"ELF-BINARY").unwrap();
        fs::write(src.join("plugins/youtube/data/cookies.txt"), "cookie=abc").unwrap();
        fs::write(
            src.join("plugins/youtube/data/account.json"),
            r#"{"name":"me","access_token":"yt-backup-secret"}"#,
        )
        .unwrap();
        fs::write(src.join("plugins/training/data/wake-profiles/abc.bin"), b"MODEL").unwrap();
        fs::write(src.join("plugins/training/data/pos_001.wav"), b"RIFF-AUDIO").unwrap();

        let archive = build_backup_archive(
            &src,
            vec![
                BackupPlugin {
                    id: "weather".into(),
                    kind: "lua".into(),
                    source: "newfpv/YaJarvis".into(),
                    official: true,
                    version: "1.1.0".into(),
                    enabled: true,
                    access: None,
                },
                BackupPlugin {
                    id: "youtube".into(),
                    kind: "rust".into(),
                    source: "newfpv/YaJarvis".into(),
                    official: true,
                    version: "1.0.0".into(),
                    enabled: true,
                    access: None,
                },
            ],
            "0.10.15",
            "lite",
            "arm64",
            "2026-11-22T12:00:00Z",
            false,
        )
        .unwrap();

        // В архиве нет открытых секретов ни из настроек, ни из плагинов.
        let (manifest, verified) = parse_and_verify_backup(&archive).unwrap();
        assert!(!manifest.secrets_included);
        assert!(verified.iter().all(|(path, _)| path != super::super::auth::SESSIONS_FILE));
        let unpacked: String = verified
            .iter()
            .map(|(name, bytes)| format!("{name}:{}", String::from_utf8_lossy(bytes)))
            .collect();
        for secret in [
            "sk-backup-secret",
            "plugin-backup-secret",
            "lua-backup-secret",
            "yt-backup-secret",
            "cookie=abc",
        ] {
            assert!(!unpacked.contains(secret), "секрет попал в архив: {secret}");
        }

        // На колонке уже есть свои секреты: после восстановления остаются они.
        fs::create_dir_all(dst.join("plugins-data")).unwrap();
        fs::create_dir_all(dst.join("plugins/youtube/data")).unwrap();
        fs::write(dst.join("plugins/youtube/data/cookies.txt"), "local-cookie=1").unwrap();
        fs::write(
            dst.join("settings.json"),
            r#"{"city":"Старый","openai_key":"local-key","session_key":"local-session","backup_include_sensitive":true}"#,
        )
        .unwrap();
        fs::write(
            dst.join("plugins.json"),
            r#"{"weather":{"enabled":true,"settings":{"token":"local-plugin-secret"}}}"#,
        )
        .unwrap();
        fs::write(dst.join("plugins-data/weather.json"), r#"{"token":"local-lua-secret"}"#).unwrap();
        let report = apply_backup_archive(&dst, &archive).unwrap();
        assert_eq!(report.app_version, "0.10.15");
        assert_eq!(report.pending_plugins, vec!["youtube".to_string()]);
        assert!(dst.join("settings.json").is_file());
        assert!(dst.join("chatgpt-chat.json").is_file());
        assert!(dst.join("plugins/weather/main.lua").is_file());
        assert!(dst.join("plugins-data/weather.json").is_file());
        assert!(dst.join("plugins/youtube/data/account.json").is_file());
        // ELF, аудио и cookies в бэкап не попали, а локальные cookies остались.
        assert_eq!(fs::read_to_string(dst.join("plugins/youtube/data/cookies.txt")).unwrap(), "local-cookie=1");
        // Обученные слова в копии есть всегда, а описание плагина не портится.
        assert!(unpacked.contains("MODEL"));
        assert!(dst.join("plugins/training/data/wake-profiles/abc.bin").is_file());
        let weather_manifest = fs::read_to_string(dst.join("plugins/weather/plugin.json")).unwrap();
        assert!(weather_manifest.contains(r#""key":"token""#), "{weather_manifest}");
        assert!(!dst.join("plugins/youtube/youtube").exists());
        assert!(!dst.join("plugins/training/data/pos_001.wav").exists());
        // Настройки на диске зашифрованы, секреты — локальные, остальное — из бэкапа.
        let settings = crate::secrets::read_decrypted(&dst, &dst.join("settings.json")).unwrap();
        assert_eq!(settings["city"], "Москва");
        assert_eq!(settings["openai_key"], "local-key");
        assert_eq!(settings["session_key"], "local-session");
        assert_eq!(settings["backup_include_sensitive"], true);
        let raw_settings = fs::read_to_string(dst.join("settings.json")).unwrap();
        assert!(!raw_settings.contains("local-key") && !raw_settings.contains("local-session"));
        let pjson = crate::secrets::read_decrypted(&dst, &dst.join("plugins.json")).unwrap();
        // Embedded chatgpt state stripped from plugins.json.
        assert!(pjson.get("chatgpt").is_none());
        assert_eq!(pjson["youtube"]["enabled"], true);
        assert_eq!(pjson["weather"]["settings"]["token"], "local-plugin-secret");
        let raw_plugins = fs::read_to_string(dst.join("plugins.json")).unwrap();
        assert!(!raw_plugins.contains("local-plugin-secret"));
        let weather = crate::secrets::read_decrypted(&dst, &dst.join("plugins-data/weather.json")).unwrap();
        assert_eq!(weather["last"], "sunny");
        assert_eq!(weather["token"], "local-lua-secret");
        let raw_weather = fs::read_to_string(dst.join("plugins-data/weather.json")).unwrap();
        assert!(!raw_weather.contains("local-lua-secret"));
        let account: Value = serde_json::from_slice(&fs::read(dst.join("plugins/youtube/data/account.json")).unwrap()).unwrap();
        assert_eq!(account["name"], "me");
        assert_eq!(account["access_token"], "");

        let _ = fs::remove_dir_all(src);
        let _ = fs::remove_dir_all(dst);
    }

    #[test]
    fn backup_with_secrets_includes_keys_and_restores_them_encrypted() {
        let src = std::env::temp_dir().join(format!("jarvis-bk-sec-src-{}", rand_hex(6)));
        let dst = std::env::temp_dir().join(format!("jarvis-bk-sec-dst-{}", rand_hex(6)));
        fs::create_dir_all(src.join("plugins-data")).unwrap();
        fs::create_dir_all(src.join("plugins/youtube/data")).unwrap();
        // Исходные данные лежат на диске зашифрованными, как в рабочей колонке.
        crate::secrets::write_encrypted(
            &src,
            &src.join("settings.json"),
            &serde_json::json!({"active":"default","city":"Москва","openai_key":"sk-include-secret","backup_include_sensitive":false}),
            false,
        )
        .unwrap();
        crate::secrets::write_encrypted(
            &src,
            &src.join("plugins.json"),
            &serde_json::json!({"youtube":{"enabled":true,"settings":{"token":"plugin-include-secret"}}}),
            false,
        )
        .unwrap();
        crate::secrets::write_encrypted(
            &src,
            &src.join("plugins-data/weather.json"),
            &serde_json::json!({"last":"sunny","token":"lua-include-secret"}),
            true,
        )
        .unwrap();
        fs::write(
            src.join("plugins/youtube/plugin.json"),
            r#"{"id":"youtube","name":"YouTube","version":"1.0.0","kind":"rust","main":"youtube","category":"media"}"#,
        )
        .unwrap();
        fs::write(
            src.join("plugins/youtube/data/account.json"),
            r#"{"name":"me","access_token":"yt-include-secret"}"#,
        )
        .unwrap();
        fs::write(src.join("plugins/youtube/data/cookies.txt"), "cookie=abc").unwrap();

        let archive = build_backup_archive(
            &src,
            vec![],
            "0.10.15",
            "lite",
            "arm64",
            "2026-11-22T12:00:00Z",
            true,
        )
        .unwrap();
        let (manifest, verified) = parse_and_verify_backup(&archive).unwrap();
        assert!(manifest.secrets_included);
        let unpacked: String = verified
            .iter()
            .map(|(name, bytes)| format!("{name}:{}", String::from_utf8_lossy(bytes)))
            .collect();
        for secret in [
            "sk-include-secret",
            "plugin-include-secret",
            "lua-include-secret",
            "yt-include-secret",
            "cookie=abc",
        ] {
            assert!(unpacked.contains(secret), "секрета нет в архиве с включённой опцией: {secret}");
        }

        // Восстанавливаем на колонку с другим secrets.key и своими секретами:
        // ключи приходят из архива и шифруются ключом этой колонки.
        fs::create_dir_all(dst.join("plugins-data")).unwrap();
        crate::secrets::write_encrypted(
            &dst,
            &dst.join("settings.json"),
            &serde_json::json!({"city":"Старый","openai_key":"local-key","backup_include_sensitive":true}),
            false,
        )
        .unwrap();
        crate::secrets::write_encrypted(
            &dst,
            &dst.join("plugins.json"),
            &serde_json::json!({"youtube":{"settings":{"token":"local-plugin-secret"}}}),
            false,
        )
        .unwrap();
        crate::secrets::write_encrypted(
            &dst,
            &dst.join("plugins-data/weather.json"),
            &serde_json::json!({"token":"local-lua-secret"}),
            true,
        )
        .unwrap();
        apply_backup_archive(&dst, &archive).unwrap();
        let settings = crate::secrets::read_decrypted(&dst, &dst.join("settings.json")).unwrap();
        assert_eq!(settings["city"], "Москва");
        assert_eq!(settings["openai_key"], "sk-include-secret");
        assert_eq!(settings["backup_include_sensitive"], true);
        let raw_settings = fs::read_to_string(dst.join("settings.json")).unwrap();
        assert!(!raw_settings.contains("sk-include-secret"));
        let pjson = crate::secrets::read_decrypted(&dst, &dst.join("plugins.json")).unwrap();
        assert_eq!(pjson["youtube"]["settings"]["token"], "plugin-include-secret");
        let raw_plugins = fs::read_to_string(dst.join("plugins.json")).unwrap();
        assert!(!raw_plugins.contains("plugin-include-secret"));
        let weather = crate::secrets::read_decrypted(&dst, &dst.join("plugins-data/weather.json")).unwrap();
        assert_eq!(weather["token"], "lua-include-secret");
        let raw_weather = fs::read_to_string(dst.join("plugins-data/weather.json")).unwrap();
        assert!(!raw_weather.contains("lua-include-secret"));
        let account: Value = serde_json::from_slice(&fs::read(dst.join("plugins/youtube/data/account.json")).unwrap()).unwrap();
        assert_eq!(account["access_token"], "yt-include-secret");
        assert_eq!(fs::read_to_string(dst.join("plugins/youtube/data/cookies.txt")).unwrap(), "cookie=abc");

        let _ = fs::remove_dir_all(src);
        let _ = fs::remove_dir_all(dst);
    }

    #[test]
    fn backup_with_secrets_aborts_when_ciphertext_cannot_be_decrypted() {
        let src = std::env::temp_dir().join(format!("jarvis-bk-badkey-{}", rand_hex(6)));
        fs::create_dir_all(&src).unwrap();
        crate::secrets::write_encrypted(
            &src,
            &src.join("settings.json"),
            &serde_json::json!({"openai_key":"sk-secret"}),
            false,
        )
        .unwrap();
        // Подменяем ключ на другой валидный: шифр в settings.json больше не читается.
        fs::write(src.join("secrets.key"), "11".repeat(32)).unwrap();
        let error = build_backup_archive(
            &src,
            vec![],
            "0.10.15",
            "lite",
            "arm64",
            "2026-11-22T12:00:00Z",
            true,
        )
        .unwrap_err();
        assert!(error.contains("не расшифровано"), "неожиданная ошибка: {error}");
        let _ = fs::remove_dir_all(src);
    }

    #[test]
    fn restore_rejects_corrupt_checksum_and_traversal() {
        let src = std::env::temp_dir().join(format!("jarvis-bk-bad-{}", rand_hex(6)));
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("settings.json"), r#"{"active":"default"}"#).unwrap();
        let mut archive = build_backup_archive(
            &src,
            vec![],
            "0.10.15",
            "lite",
            "arm64",
            "2026-11-22T12:00:00Z",
            false,
        )
        .unwrap();
        // Flip one byte inside compressed zip stream -> parse/crc/sha must fail cleanly.
        let mid = archive.len() / 2;
        archive[mid] ^= 0xff;
        assert!(parse_and_verify_backup(&archive).is_err());

        // Reject manifest pointing outside allowlist.
        let mut bad_zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        let payload = b"evil";
        let manifest = BackupManifest {
            format: FORMAT.into(),
            schema_version: 1,
            app_version: "0.10.15".into(),
            created_at: "2026-11-22T12:00:00Z".into(),
            model: "lite".into(),
            arch: "arm64".into(),
            files: vec![BackupFile {
                path: "../evil".into(),
                sha256: sha256_bytes(payload),
                size: payload.len() as u64,
            }],
            plugins: vec![],
            secrets_included: false,
        };
        bad_zip.start_file(MANIFEST_NAME, opts).unwrap();
        bad_zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        bad_zip.start_file("data/../evil", opts).unwrap();
        bad_zip.write_all(payload).unwrap();
        let raw = bad_zip.finish().unwrap().into_inner();
        assert!(parse_and_verify_backup(&raw).is_err());

        let _ = fs::remove_dir_all(src);
    }
}
