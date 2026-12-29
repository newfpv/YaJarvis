use super::{App, bad, ok, reply};
use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::Response,
};
use serde::Deserialize;

pub async fn get(State(app): State<App>) -> Response {
    reply(StatusCode::OK, app.updater.snapshot())
}

#[derive(Deserialize)]
pub struct Settings {
    repo: Option<String>,
    check: Option<bool>,
    auto: Option<bool>,
    auto_official: Option<bool>,
    auto_community: Option<bool>,
    stats: Option<bool>,
}

pub async fn put(State(app): State<App>, Json(input): Json<Settings>) -> Response {
    let repo = input.repo.as_deref().map(str::trim);
    if repo.is_some_and(|r| !r.is_empty() && !crate::plugins::catalog::valid_repo(r)) {
        return bad("Репозиторий должен быть в формате владелец/имя");
    }
    match app.store.update(|settings| -> std::io::Result<()> {
        if let Some(repo) = repo {
            settings.update_repo = repo.into();
        }
        if let Some(check) = input.check {
            settings.update_check = check;
        }
        // Старая настройка «автообновление» не трогает выбор для плагинов, если он уже сделан отдельно.
        if let Some(auto) = input.auto {
            if input.auto_official.is_none() && settings.update_auto_official.is_none() {
                settings.update_auto_official = Some(settings.update_auto);
            }
            if input.auto_community.is_none() && settings.update_auto_community.is_none() {
                settings.update_auto_community = Some(settings.update_auto);
            }
            settings.update_auto = auto;
        }
        if let Some(on) = input.auto_official {
            settings.update_auto_official = Some(on);
        }
        if let Some(on) = input.auto_community {
            settings.update_auto_community = Some(on);
        }
        if let Some(stats) = input.stats {
            settings.no_stats = !stats;
        }
        Ok(())
    }) {
        Ok(()) => ok(),
        Err(error) => bad(error.to_string()),
    }
}

pub async fn check(State(app): State<App>) -> Response {
    match app.updater.check().await {
        Ok(()) => get(State(app)).await,
        Err(error) => bad(error),
    }
}

pub async fn install(State(app): State<App>) -> Response {
    if app.engine.talking() || app.engine.music.playing() {
        return bad("Остановите разговор и музыку перед обновлением");
    }
    crate::led::station_event("update_downloading");
    match app.updater.install_build(None).await {
        Ok(()) => ok(),
        Err(error) => bad(error),
    }
}

#[derive(Deserialize)]
pub struct Upload {
    module: Option<String>,
}

pub async fn upload(State(app): State<App>, Query(input): Query<Upload>, data: Bytes) -> Response {
    if app.engine.talking() || app.engine.music.playing() {
        return bad("Остановите разговор и музыку перед обновлением");
    }
    if input
        .module
        .as_deref()
        .is_some_and(|id| !crate::plugins::valid_id(id))
    {
        return bad("Неверный идентификатор нового модуля");
    }
    crate::led::station_event("update_applying");
    match app.updater.upload(data, input.module.as_deref()).await {
        Ok(()) => ok(),
        Err(error) => bad(error),
    }
}

pub fn automatic(app: App) {
    if !app.updater.can_self_update()
        || std::env::var_os("JARVIS_NO_AUTOUPDATE").is_some()
    {
        return;
    }
    let data = app.data_dir.clone();
    // The supervisor keeps the old image until startup is confirmed. Afterwards,
    // its copy could still contain the machine code of a removed module.
    if std::env::var_os("JARVIS_READY_PATH").is_some() {
        let (store, plugins) = (app.store.clone(), app.plugins.clone());
        tokio::spawn(async move {
            // Сборка может упасть и позже запуска: на первом слове или на плагине. Прежнюю держим
            // до конца испытания, чтобы jarvis-supervisor мог к ней вернуться.
            tokio::time::sleep(jarvis_station::PROBATION).await;
            if !data.join(jarvis_station::PENDING).exists() {
                let _ = tokio::fs::remove_file(data.join(jarvis_station::PREVIOUS)).await;
                // Возвращаться больше некуда, ключи на диске можно спрятать.
                let _ = tokio::task::spawn_blocking(move || {
                    store.resave();
                    plugins.resave();
                })
                .await;
            }
        });
    }
    tokio::spawn(async move {
        use std::time::Duration;
        tokio::time::sleep(Duration::from_secs(120)).await;
        if app.data_dir.join(jarvis_station::PREVIOUS).exists() {
            // Прежняя сборка ещё занимает место, и обновлению плагинов его может не хватить.
            tokio::time::sleep(jarvis_station::PROBATION).await;
        }
        let mut plugins_checked = None;
        loop {
            let (enabled, core, plugins, now) = app
                .store
                .with(|s| (s.update_check, s.update_auto, s.auto_official_plugins() || s.auto_community_plugins(), s.now()));
            if enabled {
                if app.updater.check_due() {
                    let _ = app.updater.check().await;
                }
                if (core || plugins) && (3..6).contains(&now.hour()) && super::plugins::idle(&app) {
                    let installing_core = core && app.updater.available() && app.updater.install_build(None).await.is_ok();
                    if !installing_core && plugins && plugins_checked != Some(now.date()) && super::plugins::automatic(&app).await {
                        plugins_checked = Some(now.date());
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(20 * 60)).await;
        }
    });
}
