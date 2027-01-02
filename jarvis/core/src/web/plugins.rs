//! Плагины в панели: список, каталог, установка, включение, настройки и удаление.

use super::{App, bad, ok, reply};
use crate::plugins::{Manifest, PLUGIN_API, arch, catalog::{TOPIC, valid_repo}, categories_json, install::{INSTALL_DEFERRED, InstallRequest, Installation, boot_id, free_mb}, newer};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::Response,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use tokio::sync::{Mutex, MutexGuard};

static PACKAGE_CHANGE: Mutex<()> = Mutex::const_new(());

fn package_busy() -> Response {
    bad("Подождите завершения изменений плагинов на колонке")
}

pub async fn list(State(app): State<App>) -> Json<Value> {
    Json(json!({
        "installed": app.plugins.list(), "composition_pending": app.data_dir.join(jarvis_station::PENDING).exists(),
        "modules": crate::plugins::compiled_modules(), "arch": arch(), "api": PLUGIN_API,
        "free_mb": free_mb(&app.data_dir), "categories": categories_json(),
        "topic": TOPIC, "repo": crate::PLUGINS_REPO, "boot_id": boot_id(),
    }))
}

pub async fn catalog(State(app): State<App>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let fresh = q.get("fresh").is_some_and(|v| v == "1");
    let (items, err) = match q.get("scope").map(String::as_str) {
        Some("official") => app.plugins.official_catalog(fresh).await,
        Some("community") => app.plugins.community_catalog(fresh).await,
        _ => {
            let ((mut official, official_error), (community, community_error)) = tokio::join!(
                app.plugins.official_catalog(fresh),
                app.plugins.community_catalog(fresh),
            );
            official.extend(community);
            let error = [official_error, community_error].into_iter()
                .filter(|error| !error.is_empty()).collect::<Vec<_>>().join("; ");
            (official, error)
        }
    };
    Json(json!({"items": items, "error": err}))
}

fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.as_object()?.iter().find(|(key, _)| key.eq_ignore_ascii_case(k)).map(|(_, v)| v)
}

pub async fn install(State(app): State<App>, body: Bytes) -> Response {
    let Ok(operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    let Ok(mut req) = serde_json::from_slice::<InstallRequest>(&body) else { return bad("Не указан плагин") };
    req.automatic = false;
    let repo = if req.repo.is_empty() { crate::PLUGINS_REPO } else { &req.repo };
    if repo.eq_ignore_ascii_case(crate::PLUGINS_REPO) {
        if crate::plugins::compiled_modules().iter().any(|module| module == &req.id) && !req.update {
            return match app.plugins.install_module(&req.id).await {Ok(m)=>reply(StatusCode::OK,json!({"ok":true,"plugin":m})),Err(e)=>bad(e)};
        }
    }
    match app.plugins.install_repo(&req, || true).await {
        Ok(result) => installed(app, result, operation),
        Err(e) => bad(e),
    }
}

pub async fn upload(State(app): State<App>, Query(q): Query<HashMap<String, String>>, body: Bytes) -> Response {
    let Ok(operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    let approved = q.get("approved").map_or("", String::as_str);
    match app.plugins.upload(&body, approved).await {
        Ok(result) => installed(app, result, operation),
        Err(e) => bad(e),
    }
}

fn installed(app: App, result: Installation, operation: MutexGuard<'static, ()>) -> Response {
    if let Some(consent) = result.consent {
        return reply(StatusCode::OK, json!({"ok": true, "changed": false, "consent": consent}));
    }
    if result.changed {
        app.engine.cancel_revoked_plugin_dialog(&result.manifest.id);
    }
    if result.reboot_from.is_some() {
        schedule_reboot(app, vec![result.manifest.id.clone()], operation, false);
    }
    reply(StatusCode::OK, json!({"ok": true, "plugin": result.manifest, "changed": result.changed, "reboot_from": result.reboot_from}))
}

pub async fn update_all(State(app): State<App>, Json(mut requests): Json<Vec<InstallRequest>>) -> Response {
    let Ok(operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    if requests.len() > 64 {
        return bad("Слишком много плагинов в одном обновлении");
    }
    for req in &mut requests {
        req.automatic = false;
    }
    let batch = install_batch(&app, &mut requests, false).await;
    if !batch.reboot_ids.is_empty() {
        schedule_reboot(app, batch.reboot_ids, operation, false);
    }
    reply(StatusCode::OK, json!({"ok": true, "updated": batch.updated, "errors": batch.errors,
        "consent": batch.consent, "reboot_from": batch.reboot_from}))
}

#[derive(Default)]
struct Batch {
    updated: Vec<Manifest>,
    errors: Vec<Value>,
    /// Новые версии, которым нужно больше доступа: решает владелец.
    consent: Vec<String>,
    reboot_from: Option<String>,
    reboot_ids: Vec<String>,
    deferred: bool,
}

pub(super) fn idle(app: &App) -> bool {
    !app.engine.talking() && !app.engine.music.playing()
}

async fn install_batch(app: &App, requests: &mut [InstallRequest], automatic: bool) -> Batch {
    let can_apply = || !automatic || (idle(app) && app.store.with(|s| {
        s.update_check && (s.auto_official_plugins() || app.plugins.auto_updating()) && (3..6).contains(&s.now().hour())
    }));
    let mut batch = Batch::default();
    for request in requests {
        if !can_apply() {
            batch.deferred = true;
            break;
        }
        request.update = true;
        request.automatic = automatic;
        // Согласие даёт только человек в окне установки, а не общий запрос на обновление.
        request.approved.clear();
        match app.plugins.install_repo(request, can_apply).await {
            Ok(Installation { consent: Some(consent), .. }) => {
                if automatic {
                    app.plugins.note_wider(&consent);
                }
                batch.consent.push(request.id.clone());
            }
            Ok(result) if result.changed => {
                app.engine.cancel_revoked_plugin_dialog(&result.manifest.id);
                if let Some(boot_id) = result.reboot_from {
                    batch.reboot_from = Some(boot_id);
                    batch.reboot_ids.push(result.manifest.id.clone());
                }
                batch.updated.push(result.manifest);
            }
            Ok(_) => {},
            Err(error) if error == INSTALL_DEFERRED => {
                batch.deferred = true;
                break;
            }
            Err(error) => batch.errors.push(json!({"id": request.id, "error": error})),
        }
    }
    batch
}

/// Какие плагины обновить ночью: официальные — по общей настройке, плагины сообщества — только те,
/// для которых владелец включил это сам.
fn automatic_requests(installed: &[Value], catalog: &[Value], official: bool) -> Vec<InstallRequest> {
    installed.iter().filter_map(|plugin| {
        let id = plugin["id"].as_str()?;
        let is_official = plugin["official"] == true;
        if (is_official && !official) || (!is_official && plugin["auto_update"] != true) {
            return None;
        }
        let repo = if is_official {
            crate::PLUGINS_REPO
        } else {
            plugin["source"].as_str()?
        };
        if !valid_repo(repo) || !matches!(plugin["kind"].as_str(), Some("lua" | "rust")) {
            return None;
        }
        let expected_version = if is_official {
            let available = catalog.iter().find(|item| item["id"] == id)?["version"].as_str()?;
            if !newer(available, plugin["version"].as_str().unwrap_or("")) {
                return None;
            }
            available.to_owned()
        } else {
            String::new()
        };
        Some(InstallRequest { id: id.into(), repo: repo.into(), expected_version, update: true, ..Default::default() })
    }).collect()
}

pub(super) async fn automatic(app: &App) -> bool {
    let Ok(operation) = PACKAGE_CHANGE.try_lock() else { return false; };
    let official = app.store.with(|s| s.auto_official_plugins());
    let installed = app.plugins.list();
    let (catalog, error) = if official && installed.iter().any(|p| p["official"] == true) {
        app.plugins.official_catalog(false).await
    } else {
        (Vec::new(), String::new())
    };
    let mut requests = automatic_requests(&installed, &catalog, official);
    let batch = install_batch(app, &mut requests, true).await;
    for failure in &batch.errors {
        log::warn!("плагины: автообновление {}: {}", failure["id"], failure["error"]);
    }
    if !batch.reboot_ids.is_empty() {
        schedule_reboot(app.clone(), batch.reboot_ids, operation, true);
    }
    !batch.deferred && error.is_empty()
}

fn schedule_reboot(app: App, plugins: Vec<String>, operation: MutexGuard<'static, ()>, automatic: bool) {
    tokio::spawn(async move {
        let _operation = operation;
        // Дать панели получить ответ до отключения сети.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        while automatic && !idle(&app) {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
        log::info!("плагины: перезагрузка после обновления {}", plugins.join(", "));
        match tokio::process::Command::new("/sbin/reboot").status().await {
            Ok(status) if status.success() => {
                tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                log::error!("плагины: колонка не отключилась после команды перезагрузки");
            }
            result => log::error!("плагины: перезагрузка не запустилась: {result:?}"),
        }
        for id in plugins {
            app.plugins.start(&id).await;
        }
    });
}

/// Что плагин получил на колонке: раздел «Доступ» на его странице.
pub async fn access(State(app): State<App>, Path(id): Path<String>) -> Response {
    match app.plugins.access(&id) {
        Some(report) => reply(StatusCode::OK, json!(report)),
        None => bad("Плагин не установлен"),
    }
}

#[derive(serde::Deserialize)]
pub struct AutoUpdate {
    on: bool,
}

pub async fn auto_update(State(app): State<App>, Path(id): Path<String>, Json(req): Json<AutoUpdate>) -> Response {
    match app.plugins.set_auto_update(&id, req.on) {
        Ok(()) => ok(),
        Err(reason) => bad(reason),
    }
}

pub async fn voice_prefixes(State(app): State<App>, Path(id): Path<String>,
    Json(prefixes): Json<Vec<String>>) -> Response {
    let Ok(_operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    match app.plugins.set_voice_prefixes(&id, prefixes) {
        Ok(()) => ok(),
        Err(reason) => bad(reason),
    }
}

pub async fn wake_access(State(app): State<App>, Path(id): Path<String>,
    Json(req): Json<crate::plugins::wake_access::Request>) -> Response {
    let Ok(_operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    if req.grant.as_ref().is_some_and(|g| !app.engine.plugin_word_available(&g.phrase)) {
        return bad("Фраза недоступна на этой колонке или занята системной командой");
    }
    match app.plugins.set_wake_access(&id, req.grant) {
        Ok(()) => ok(),
        Err(reason) => bad(reason),
    }
}

pub async fn dialog_start_access(State(app): State<App>, Path(id): Path<String>,
    Json(req): Json<crate::plugins::dialog_access::Request>) -> Response {
    let Ok(_operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    match app.plugins.set_dialog_start_allowed(&id, req.allowed) {
        Ok(()) => {
            if !req.allowed { app.engine.cancel_revoked_plugin_dialog(&id); }
            ok()
        },
        Err(reason) => bad(reason),
    }
}

pub async fn dialog_prompt_access(State(app): State<App>, Path(id): Path<String>,
    Json(req): Json<crate::plugins::dialog_access::Request>) -> Response {
    let Ok(_operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    match app.plugins.set_dialog_prompt_allowed(&id, req.allowed) {
        Ok(()) => {
            if !req.allowed { app.engine.cancel_revoked_plugin_dialog(&id); }
            ok()
        },
        Err(reason) => bad(reason),
    }
}

pub async fn dialog_memory_access(State(app): State<App>, Path(id): Path<String>,
    Json(req): Json<crate::plugins::dialog_access::Request>) -> Response {
    let Ok(_operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    match app.plugins.set_dialog_memory_allowed(&id, req.allowed) {
        Ok(()) => {
            if !req.allowed { app.engine.cancel_revoked_plugin_dialog(&id); }
            ok()
        },
        Err(reason) => bad(reason),
    }
}

pub async fn dialog_tools_access(State(app): State<App>, Path(id): Path<String>,
    Json(req): Json<crate::plugins::dialog_access::Request>) -> Response {
    let Ok(_operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    match app.plugins.set_dialog_tools_allowed(&id, req.allowed) {
        Ok(()) => {
            if !req.allowed { app.engine.cancel_revoked_plugin_dialog(&id); }
            ok()
        },
        Err(reason) => bad(reason),
    }
}

pub async fn dialog_capture_access(State(app): State<App>, Path(id): Path<String>,
    Json(req): Json<crate::plugins::dialog_access::Request>) -> Response {
    let Ok(_operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    match app.plugins.set_dialog_capture_allowed(&id, req.allowed) {
        Ok(()) => {
            if app.plugins.running_ids().iter().any(|running| running == &id) {
                app.plugins.stop(&id).await;
                app.plugins.start(&id).await;
            }
            ok()
        }
        Err(reason) => bad(reason),
    }
}

pub async fn enable(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let Ok(_operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let on = field(&req, "on").and_then(Value::as_bool).unwrap_or(false);
    match app.plugins.set_enabled(&id, on).await {
        Ok(()) => {
            if !on { app.engine.cancel_plugin_dialog(&id); }
            if id == "training" && !on { app.engine.set_background_training(None); }
            ok()
        },
        Err(e) => bad(e),
    }
}

pub async fn card_action(
    State(app): State<App>, Path((id, action)): Path<(String, String)>,
    Json(input): Json<crate::plugins::card::Submission>,
) -> Response {
    match app.plugins.card_action(&id, &action, input).await {
        Ok(result) => reply(StatusCode::OK, result),
        Err(error) => bad(error),
    }
}

/// Живая страница плагина: что подставить в поля настроек.
pub async fn page(State(app): State<App>, Path(id): Path<String>, Json(request): Json<crate::plugins::page::Request>) -> Response {
    match app.plugins.plugin_page(&id, request).await {
        Ok(page) => reply(StatusCode::OK, page),
        Err(error) => bad(error),
    }
}

pub async fn settings(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let Ok(req) = serde_json::from_slice::<Map<String, Value>>(&body) else { return bad("настройки не JSON") };
    match app.plugins.set_settings(&id, &req) {
        Ok(()) => ok(),
        Err(e) => bad(e),
    }
}

/// «Что изменилось»: спрашиваем GitHub, только когда человек раскрыл описание.
pub async fn release_notes(State(app): State<App>, Path(id): Path<String>) -> Response {
    match app.plugins.release_notes(&id).await {
        Ok(notes) => reply(StatusCode::OK, notes),
        Err(e) => bad(e),
    }
}

/// Своя иконка плагина. Отдаётся как картинка в песочнице: даже открытая напрямую, она ничего не исполнит.
pub async fn icon(State(app): State<App>, Path(id): Path<String>) -> Response {
    use axum::{http::header, response::IntoResponse};
    match app.plugins.icon_svg(&id) {
        Some(svg) => (
            [
                (header::CONTENT_TYPE, "image/svg+xml"),
                (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; sandbox"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::CACHE_CONTROL, "private, max-age=300"),
            ],
            svg,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn remove(State(app): State<App>, Path(id): Path<String>) -> Response {
    let Ok(_operation) = PACKAGE_CHANGE.try_lock() else { return package_busy(); };
    let may_have_voice = app.plugins.inner.lock().unwrap().plugins.get(&id).is_some_and(|p| {
        p.manifest.provides("tts") || p.manifest.provides("voice")
    });
    match app.plugins.uninstall(&id).await {
        Ok(()) => {
            app.engine.forget_plugin_wake_replies(&id, may_have_voice);
            app.engine.cancel_plugin_dialog(&id);
            if id == "training" { app.engine.set_background_training(None); }
            if id == "vpn" { app.proxy.refresh(&app.plugins).await; }
            app.updater.invalidate();
            ok()
        },
        Err(e) => bad(e),
    }
}

/// Мастер знакомства пройден (или пропущен); ?again=1 — показать снова.
pub async fn onboarded(State(app): State<App>, Query(q): Query<HashMap<String, String>>) -> Response {
    let done = q.get("again").is_none_or(|v| v != "1");
    let _ = app.store.update(|s| {
        s.onboarded = done;
        Ok::<(), std::io::Error>(())
    });
    ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nightly_updates_select_only_installed_plugins_with_tracked_packages() {
        let repo = crate::PLUGINS_REPO;
        let installed = [
            json!({"id":"chatgpt","official":true,"source":repo,"kind":"rust","version":"0.2.4"}),
            json!({"id":"gemini","official":true,"source":repo,"kind":"rust","version":"1.1.0"}),
            json!({"id":"weather","official":true,"source":repo,"kind":"lua","version":"1.0.0"}),
            json!({"id":"installed-file","source":"file","kind":"lua","version":"1.0.0"}),
            json!({"id":"tracked","source":"author/extension","kind":"lua","version":"1.0.0","auto_update":true}),
            json!({"id":"asleep","source":"author/other","kind":"lua","version":"1.0.0","auto_update":false}),
            json!({"id":"old-core","source":"author/third","kind":"lua","version":"1.0.0"}),
        ];
        let catalog = [
            json!({"id":"chatgpt","version":"0.2.5"}),
            json!({"id":"gemini","version":"1.0.0"}),
            json!({"id":"weather","version":"1.0.0"}),
            json!({"id":"new-plugin","version":"1.0.0"}),
        ];
        let requests = automatic_requests(&installed, &catalog, true);
        let updates: Vec<_> = requests.iter().map(|request| (request.id.as_str(), request.expected_version.as_str())).collect();
        assert_eq!(updates, [("chatgpt", "0.2.5"), ("tracked", "")]);
        // Без общей настройки остаются только разрешённые по одному.
        let only = |official| automatic_requests(&installed, &catalog, official)
            .into_iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(only(true), ["chatgpt", "tracked"]);
        assert_eq!(only(false), ["tracked"]);
    }

    #[test]
    fn official_plugins_with_legacy_source_use_default_repo_for_auto_updates() {
        let installed = [
            json!({"id":"yandexhome","official":true,"source":"newfpv/YaJavis","kind":"rust","version":"0.2.2"}),
            json!({"id":"weather","official":true,"source":"newfpv/YaJarvisTest","kind":"lua","version":"1.0.0"}),
        ];
        let catalog = [
            json!({"id":"yandexhome","version":"0.2.3"}),
            json!({"id":"weather","version":"1.0.1"}),
        ];
        let requests = automatic_requests(&installed, &catalog, true);
        let mapped: Vec<_> = requests
            .iter()
            .map(|r| (r.id.as_str(), r.repo.as_str(), r.expected_version.as_str()))
            .collect();
        assert_eq!(
            mapped,
            [
                ("yandexhome", crate::PLUGINS_REPO, "0.2.3"),
                ("weather", crate::PLUGINS_REPO, "1.0.1"),
            ]
        );
    }
}
