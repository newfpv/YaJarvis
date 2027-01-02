//! Веб-настройки на самой колонке (http://<ip колонки>:8080). Та же панель и тот же API, что у Go-версии.
//! Защита:
//!   - пароль (bcrypt), сессия — подписанная cookie (HttpOnly, SameSite=Strict), 30 дней с последнего
//!     использования панели;
//!   - перебор пароля: после 5 ошибок с адреса — пауза, растущая до 15 минут;
//!   - только домашняя сеть (по умолчанию): запросы не из локальных адресов отклоняются;
//!   - изменения только с заголовком X-Jarvis (форма с чужого сайта так не сможет);
//!   - ключи и ссылка VLESS обратно в браузер не отдаются — только «задан, …1234»;
//!   - строгий CSP, запрет встраивания во фреймы.

mod ambilight;
pub(crate) mod auth;
pub(crate) mod backup;
pub(crate) mod sale_prep;
mod chatgpt;
mod config;
mod console;
mod events;
pub(crate) mod diagnostics;
pub(crate) mod firmware_info;
mod device;
mod wake_check;
mod wake_profiles;
mod yandex_login;
mod training;
mod ha_bridge;
mod ha_categories;
mod homeassistant;
mod home;
mod home_provider;
mod home_vendor;
mod keys;
mod mcp;
mod memory;
mod music;
mod people;
mod fonts;
mod icon_packs;
mod panel;
mod panel_volume;
mod theme_catalog;
mod theme_style;
mod plugins;
mod remote_access;
mod standalone;
mod storage;
mod mic_test;
mod system_sounds;
pub(crate) use standalone::set_no_alice;
pub mod state;
mod talk;
pub(crate) mod tls;
mod ui;
mod update;
mod virtual_outputs;
mod vpn;

use crate::{plugins::Host, settings::Store, vpn::Proxy};
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, delete, get, post, put},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

pub struct Web {
    pub store: Store,
    pub plugins: Arc<Host>,
    pub proxy: Arc<Proxy>,
    pub engine: Arc<crate::engine::Engine>,
    pub mcp: Arc<crate::mcp::Mcp>,
    pub timers: Arc<crate::timers::Timers>,
    pub bio: Arc<crate::bio::BioStore>,
    pub data_dir: PathBuf,
    pub started: Instant,
    pub telemetry: Arc<crate::telemetry::Telemetry>,
    pub updater: crate::updates::Updater,
    pub wifi_setup: Arc<crate::wifi_ap::WifiSetupManager>,
    pub mdns: Arc<crate::mdns::MdnsResponder>,
    pub tls: Arc<tls::TlsState>,
    pub(crate) ha_announce_slots: Arc<tokio::sync::Semaphore>,
    pub(crate) ha_announce_lock: Arc<tokio::sync::Mutex<()>>,
    wake_update:Arc<tokio::sync::Mutex<()>>,
    pub(crate) sale_prep_lock: Arc<tokio::sync::Mutex<()>>,
    sessions: auth::Sessions,
    fails: Mutex<HashMap<IpAddr, auth::Fail>>,
    reset_at: Mutex<Option<Instant>>,
}

pub type App = Arc<Web>;

impl Web {
    pub fn new(
        store: Store,
        plugins: Arc<Host>,
        proxy: Arc<Proxy>,
        data_dir: PathBuf,
        engine: Arc<crate::engine::Engine>,
        timers: Arc<crate::timers::Timers>,
        bio: Arc<crate::bio::BioStore>,
    ) -> App {
        let telemetry = crate::telemetry::Telemetry::start(data_dir.clone());
        let updater = crate::updates::Updater::new(data_dir.clone(), store.clone(), plugins.clone());
        let mdns = plugins.hooks.mdns.clone().unwrap_or_else(|| crate::mdns::MdnsResponder::new(store.clone()));
        let tls = Arc::new(tls::TlsState::load_or_create(&data_dir, &mdns.active_domain()));
        let sale_prep_lock = Arc::new(tokio::sync::Mutex::new(()));
        let maintenance = sale_prep::MaintenanceCtx {
            store: store.clone(),
            plugins: plugins.clone(),
            data_dir: data_dir.clone(),
            sale_prep_lock: sale_prep_lock.clone(),
        };
        let wifi_setup = crate::wifi_ap::WifiSetupManager::new(engine.clone(), mdns.clone(), maintenance);
        let sessions = auth::Sessions::open(&data_dir);
        let mcp = engine.tools.mcp.clone().unwrap_or_else(|| crate::mcp::Mcp::new(store.clone(), proxy.clone(), &data_dir));
        Arc::new(Web {
            store, plugins, proxy, mcp, engine, timers, bio, data_dir, telemetry, updater, wifi_setup, mdns, tls,
            ha_announce_slots: Arc::new(tokio::sync::Semaphore::new(4)),
            ha_announce_lock: Arc::default(),
            wake_update: Arc::default(),
            sale_prep_lock,
            sessions,
            started: Instant::now(), fails: Mutex::default(), reset_at: Mutex::default(),
        })
    }
}

/// Пароль снят кнопками колонки: все входы недействительны, новый можно задать в течение 30 минут.
pub fn buttons_reset(app: &App) {
    auth::reset_password(app);
    log::info!("веб-настройки: пароль сброшен кнопками колонки");
    let e = app.engine.clone();
    std::thread::spawn(move || {
        e.leds.show(crate::led::Mode::Thinking, "#00b4ff", 70, std::time::Duration::from_secs(3));
        e.system_notice(
            &crate::buttons::reset_chime(),
            "Пароль веб-настроек сброшен. Откройте настройки и задайте новый в течение получаса.",
            "Повтори за мной: пароль Джарвиса сброшен, задайте новый в настройках",
        );
    });
}

/// Громкость колонки для панели (-1 — неизвестна).
pub fn vol() -> i64 {
    crate::speakervol::speaker_volume().unwrap_or(-1)
}

/// Громкость колонки для панели: уровень 0..10 и проценты 0..100 (-1 — неизвестна).
pub fn vol_pair() -> (i64, i64) {
    match crate::speakervol::panel_percent() {
        Some(pct) => ((pct + 5) / 10, pct),
        None => (-1, -1),
    }
}

/// Ответ JSON с кодом.
/// Тело запроса через общее дерево JSON, см. `settings::read_tree`.
pub(crate) struct Tree<T>(pub T);

async fn body_tree(req: axum::extract::Request) -> Result<Value, Response> {
    use axum::{extract::FromRequest, response::IntoResponse};
    axum::Json::<Value>::from_request(req, &()).await.map(|v| v.0).map_err(IntoResponse::into_response)
}

impl<S: Send + Sync, T: serde::de::DeserializeOwned> axum::extract::FromRequest<S> for Tree<T> {
    type Rejection = Response;
    async fn from_request(req: axum::extract::Request, _: &S) -> Result<Self, Response> {
        serde_json::from_value(body_tree(req).await?).map(Tree).map_err(|e| bad(e.to_string()))
    }
}

pub fn reply(code: StatusCode, v: Value) -> Response {
    (code, Json(v)).into_response()
}

pub fn bad(msg: impl Into<String>) -> Response {
    reply(StatusCode::BAD_REQUEST, json!({"error": msg.into()}))
}

pub fn ok() -> Response {
    reply(StatusCode::OK, json!({"ok": true}))
}

pub fn router(app: App) -> Router {
    let training = Router::new()
        .merge(training::routes())
        .route("/api/train/wake/refine", post(wake_profiles::refine))
        .route("/api/train/wake/capture", post(wake_profiles::capture))
        .route("/api/train/wake/train", post(wake_profiles::train).layer(DefaultBodyLimit::max(crate::training_io::BODY_BYTES)))
        .route("/api/train/wake/test/{id}", post(wake_profiles::test))
        .route("/api/train/wake/profiles", get(wake_profiles::list).put(wake_profiles::upload).layer(DefaultBodyLimit::max(crate::wake_profiles::MAX_MODEL)))
        .route("/api/train/wake/active", put(wake_profiles::select))
        .route("/api/train/wake/profiles/{id}", delete(wake_profiles::remove))
        .route("/api/train/model", put(device::model).layer(DefaultBodyLimit::max(4<<20)))
        .route("/api/train/model/restore", post(device::restore))
        .route_layer(middleware::from_fn_with_state(app.clone(), wake_profiles::require_plugin));
    let api = Router::new().merge(training)
        .merge(wake_check::routes())
        .merge(ambilight::routes())
        .route("/api/state", get(state::state))
        .route("/api/hw/battery", post(device::battery))
        .route("/api/sounds", get(system_sounds::list))
        .route("/api/sounds/{id}", put(system_sounds::replace).delete(system_sounds::reset)
            .layer(DefaultBodyLimit::max(crate::sounds::system::MAX_BYTES)))
        .route("/api/sounds/{id}/play", post(system_sounds::play))
        .route("/api/security/access/{id}", put(remote_access::change))
        .route("/api/security/https", put(tls::set_mode))
        .route("/api/security/https/rotate", post(tls::rotate))
        .route("/api/security/https/cert", get(tls::cert))
        .route("/api/security/prepare-for-sale", post(sale_prep::prepare_for_sale))
        .route("/api/security/rebind-alice", post(sale_prep::rebind_alice))
        .route("/api/update", get(update::get).put(update::put))
        .route("/api/update/check", post(update::check))
        .route("/api/update/install", post(update::install))
        .route("/api/update/upload", put(update::upload).layer(DefaultBodyLimit::max(jarvis_station::MAX_BINARY as usize)))
        .route("/api/stats", get(diagnostics::stats))
        .route("/api/storage", get(storage::get))
        .route("/api/storage/clear", post(storage::clear))
        .route("/api/health", get(diagnostics::health))
        .route("/api/voice/flow", get(crate::flow::recent))
        .route("/api/logs", get(diagnostics::logs))
        .route("/api/logs/hardware", get(diagnostics::hardware))
        .route("/api/logs/report", get(diagnostics::report))
        .route("/api/console/session", post(console::create))
        .route("/api/console/stream", get(console::stream))
        .route("/api/console/input", post(console::input))
        .route("/api/console/resize", post(console::resize))
        .route("/api/console/close", post(console::close))
        .route("/api/leds/preview", post(device::leds))
        .route("/api/leds/mood", post(device::leds_mood))
        .route("/api/leds/lamp", get(device::leds_lamp_get).post(device::leds_lamp))
        .route("/api/leds/display/events", get(device::display_events))
        .route("/api/leds/display/events/{id}", get(device::display_event_get).put(device::display_event_put).delete(device::display_event_delete))
        .route("/api/leds/display/events/{id}/play", post(device::display_event_play))
        .route("/api/preview", post(talk::preview))
        .route("/api/preview/status", get(talk::preview_status))
        .route("/api/preview/cancel", post(talk::preview_cancel))
        .route("/api/wake-replies", get(talk::wake_replies).delete(talk::wake_replies_clear))
        .route("/api/wake-replies/generate", post(talk::wake_replies_generate))
        .route("/api/wake-replies/cancel", post(talk::wake_replies_cancel))
        .route("/api/password", put(auth::change_password))
        .route("/api/settings", put(config::settings))
        .route("/api/keys", put(keys::put))
        .route("/api/gemini-keys", put(keys::gemini_pool))
        .route("/api/eleven-keys", put(keys::eleven_pool))
        .route("/api/elevenlabs/voices", get(keys::eleven_voices))
        .route("/api/gemini/voices", get(keys::gemini_voices))
        .route("/api/gemini/agents", get(keys::gemini_agents))
        .route("/api/tts/voices", get(keys::tts_voices))
        .route("/api/voices", post(keys::create_voice).delete(keys::delete_voice))
        .route("/api/profile", put(config::profile).delete(config::delete_profile))
        .route("/api/profile/wake-word", put(config::bind_wake_word))
        .route("/api/active", post(config::active))
        .route("/api/profiles/order", post(config::order))
        .route("/api/prompt", put(config::prompt).delete(config::delete_prompt))
        .route("/api/home", get(home::get))
        .route("/api/home/providers", get(home_provider::providers))
        .route("/api/home/providers/{provider}/devices/{id}/control", post(home_provider::control).layer(DefaultBodyLimit::max(4096)))
        .route("/api/home/providers/{provider}/devices/{id}/telemetry", post(home_provider::telemetry).layer(DefaultBodyLimit::max(256)))
        .route("/api/home/zigbee/permit", post(home::permit))
        .route("/api/home/zigbee/debug", get(home::debug))
        .route("/api/home/devices/{id}", put(home::update_device).delete(home::delete_device))
        .route("/api/home/devices/{id}/control", post(home::control))
        .route("/api/home/devices/{id}/forget", post(home::forget_device))
        .route("/api/home/scenarios", post(home::save_scenario))
        .route("/api/home/scenarios/try", post(home::try_action))
        .route("/api/home/scenarios/{id}", delete(home::delete_scenario))
        .route("/api/home/scenarios/{id}/run", post(home::run_scenario))
        .route("/api/home-assistant", get(homeassistant::get).put(homeassistant::put).delete(homeassistant::delete))
        .route("/api/home-assistant/scenes", post(homeassistant::create_scene))
        .route("/api/home-assistant/automations", get(homeassistant::automations).post(homeassistant::save_automation))
        .route("/api/home-assistant/automations/{id}", delete(homeassistant::delete_automation))
        .route("/api/home-assistant/sounds", get(homeassistant::sounds).post(homeassistant::upload_sound)
            .layer(DefaultBodyLimit::max(crate::sounds::UPLOAD_MAX)))
        .route("/api/home-assistant/sounds/play", post(homeassistant::play_sound))
        .route("/api/home-assistant/sounds/{id}", delete(homeassistant::delete_sound))
        .route("/api/home-assistant/panel", get(homeassistant::panel))
        .route("/api/home-assistant/categories", post(ha_categories::update))
        .route("/api/home-assistant/control", post(homeassistant::control))
        .route("/api/home-assistant/phrases", get(homeassistant::phrases))
        .route("/api/home-assistant/vosk", get(homeassistant::vosk_status))
        .route("/api/home-assistant/vosk/discover", post(homeassistant::vosk_discover))
        .route("/api/home-assistant/device", post(homeassistant::device))
        .route("/api/home-assistant/assist/visibility", post(homeassistant::assist_visibility))
        .route("/api/home-assistant/info", get(homeassistant::info))
        .route("/api/home-assistant/bridge-token", post(homeassistant::rotate_bridge_token).delete(homeassistant::clear_bridge_token))
        .route("/api/home-assistant/rooms/discover", post(homeassistant::rooms))
        .route("/api/xiaomi/login", post(home_vendor::xiaomi_login))
        .route("/api/xiaomi/qr", get(home_vendor::xiaomi_qr))
        .route("/api/xiaomi/refresh", post(home_vendor::xiaomi_refresh))
        .route("/api/xiaomi", axum::routing::delete(home_vendor::xiaomi_logout))
        .route("/api/smartlife/login", post(home_vendor::smartlife_login))
        .route("/api/smartlife/qr", get(home_vendor::smartlife_qr))
        .route("/api/smartlife/refresh", post(home_vendor::smartlife_refresh))
        .route("/api/smartlife", axum::routing::delete(home_vendor::smartlife_logout))
        .route("/api/mcp", get(mcp::list).post(mcp::add))
        .route("/api/mcp/{id}", put(mcp::change).delete(mcp::remove))
        .route("/api/mcp/{id}/refresh", post(mcp::refresh))
        .route("/api/plugins", get(plugins::list))
        .route("/api/plugins/catalog", get(plugins::catalog))
        .route("/api/plugins/install", post(plugins::install))
        .route("/api/plugins/update-all", post(plugins::update_all))
        .route("/api/plugins/upload", post(plugins::upload).layer(DefaultBodyLimit::max(crate::plugins::install::ZIP_MAX + 1)))
        .route("/api/plugins/{id}/access", get(plugins::access))
        .route("/api/plugins/{id}/auto-update", post(plugins::auto_update))
        .route("/api/plugins/{id}/voice-prefixes", post(plugins::voice_prefixes))
        .route("/api/plugins/{id}/wake-access", post(plugins::wake_access))
        .route("/api/plugins/{id}/page", post(plugins::page).layer(DefaultBodyLimit::max(crate::plugins::page::REQUEST_MAX)))
        .route("/api/plugins/{id}/dialog-start-access", post(plugins::dialog_start_access))
        .route("/api/plugins/{id}/dialog-prompt-access", post(plugins::dialog_prompt_access))
        .route("/api/plugins/{id}/dialog-memory-access", post(plugins::dialog_memory_access))
        .route("/api/plugins/{id}/dialog-tools-access", post(plugins::dialog_tools_access))
        .route("/api/plugins/{id}/dialog-capture-access", post(plugins::dialog_capture_access))
        .route("/api/plugins/{id}/enable", post(plugins::enable))
        .route("/api/plugins/{id}/actions/{action}", post(plugins::card_action).layer(DefaultBodyLimit::max(8192)))
        .route("/api/plugins/{id}/settings", post(plugins::settings))
        .route("/api/plugins/{id}/icon", get(plugins::icon))
        .route("/api/plugins/{id}/release-notes", get(plugins::release_notes))
        .route("/api/plugins/{id}", delete(plugins::remove))
        .route("/api/onboarded", post(plugins::onboarded))
        .route("/api/talk", post(talk::talk))
        .route("/api/say", post(talk::say))
        .route("/api/chatgpt/login", post(chatgpt::login))
        .route("/api/chatgpt/accounts", post(chatgpt::accounts))
        .route("/api/chatgpt/usage", post(chatgpt::usage))
        .route("/api/chatgpt/live-stats", get(chatgpt::live_stats))
        .route("/api/chatgpt", delete(chatgpt::logout))
        .route("/api/backup", get(backup::download))
        .route("/api/backup/restore", post(backup::restore).layer(DefaultBodyLimit::max(jarvis_station::backup::MAX_ZIP + 1)))
        .route("/api/stop", post(talk::stop))
        .route("/api/journal", get(talk::journal))
        .route("/api/journal/{id}/heard", get(talk::heard))
        .route("/api/speaker/volume", post(talk::volume))
        .route("/api/speaker/room", post(crate::acoustics::measure))
        .route("/api/speaker/house",get(crate::multiroom::house::status).post(crate::multiroom::house::action))
        .route("/api/speaker/group", get(crate::multiroom::status).post(crate::multiroom::configure))
        .route("/api/events", get(events::stream))
        .route("/api/music", get(music::get).post(music::post))
        .route("/api/audio-bridge/outputs", get(audio_bridge_outputs))
        .route("/api/audio-bridge/output", post(audio_bridge_set_output))
        .route("/api/music/search", get(music::music_search))
        .route("/api/music/suggest", get(music::music_suggest))
        .route("/api/youtube", put(music::set_cookies).delete(music::clear_cookies))
        .route("/api/youtube/login", post(music::youtube_login).delete(music::youtube_logout))
        .route("/api/youtube/library", get(music::youtube_library))
        .route("/api/yandex-music/login", post(yandex_login::start).delete(yandex_login::cancel))
        .route("/api/music/library", get(music::library))
        .route("/api/yandex-music/accounts", get(music::yandex_music_accounts_get).post(music::yandex_music_accounts_post))
        .route("/api/music/playlist/{id}", get(music::playlist))
        .route("/api/youtube/playlist/{id}", get(music::youtube_playlist))
        .route("/api/youtube/like", post(music::youtube_like))
        .route("/api/youtube/replacements", get(music::youtube_replacements).post(music::save_youtube_replacement))
        .route("/api/youtube/search", get(music::youtube_search))
        .route("/api/vless", put(vpn::put))
        .route("/api/vpn/subscriptions", post(vpn::add_subscription))
        .route("/api/vpn/subscriptions/{id}", delete(vpn::delete_subscription))
        .route("/api/vpn/subscriptions/{id}/refresh", post(vpn::refresh_subscription))
        .route("/api/vpn/subscriptions/{id}/select", post(vpn::select_subscription_node))
        .route("/api/vpn/subscriptions/{id}/fingerprint", post(vpn::subscription_fingerprint))
        .route("/api/vpn/subscriptions/{id}/ping", post(vpn::ping_subscription))
        .route("/api/test/net", post(vpn::test_net))
        .route("/api/memory", get(memory::get).put(memory::put))
        .route("/api/memory/context-preview", get(memory::context_preview))
        .route("/api/memory/month", put(memory::month))
        .route("/api/memory/archive", get(memory::archive))
        .route("/api/memory/forget", post(memory::forget))
        .route("/api/memory/compact", post(memory::compact))
        .route("/api/panel/themes", get(panel::themes_list).post(panel::theme_save))
        .route("/api/panel/themes/catalog", get(theme_catalog::catalog_get))
        .route("/api/panel/themes/install", post(theme_catalog::catalog_install))
        .route("/api/panel/themes/active", put(panel::theme_activate))
        .route("/api/panel/themes/preview", post(panel::theme_preview))
        .route("/api/panel/themes/import", post(panel::theme_import).layer(DefaultBodyLimit::max(panel::THEME_ZIP_MAX + 1)))
        .route("/api/panel/themes/{id}/export", get(panel::theme_export))
        .route(
            "/api/panel/themes/{id}/wallpaper",
            post(panel::theme_wallpaper_upload)
                .delete(panel::theme_wallpaper_delete)
                .layer(DefaultBodyLimit::max(panel::THEME_BG_MAX + 1)),
        )
        .route("/api/panel/themes/{id}/css", delete(panel::theme_css_off))
        .route("/api/panel/themes/{id}", delete(panel::theme_delete))
        .route("/api/panel/themes/{id}/delete", post(panel::theme_delete))
        .route(
            "/api/panel/icons",
            get(icon_packs::packs_list).post(icon_packs::pack_import).layer(DefaultBodyLimit::max(icon_packs::PACK_MAX)),
        )
        .route("/api/panel/icons/active", put(icon_packs::pack_activate))
        .route("/api/panel/icons/current", get(icon_packs::pack_current))
        .route("/api/panel/icons/{id}", get(icon_packs::pack_get).delete(icon_packs::pack_delete))
        .route("/api/panel/fonts", get(fonts::fonts_list).post(fonts::font_add).layer(DefaultBodyLimit::max(fonts::UPLOAD_MAX)))
        .route("/api/panel/fonts/active", put(fonts::font_choose))
        .route("/api/panel/fonts/{id}", delete(fonts::font_delete))
        .route("/api/panel/menu", put(icon_packs::menu_put))
        .route("/api/panel/home", get(panel::home_get).put(panel::home_put))
        .route("/api/panel/widgets", get(panel::widgets_list))
        .route("/api/panel/widgets/plugin/{plugin_id}/{widget_id}", get(panel::widget_render))
        .route("/api/panel/widgets/plugin/{plugin_id}/{widget_id}/action", post(panel::widget_action))
        .route("/api/panel/volume", get(panel_volume::get).post(panel_volume::set))
        .route("/api/panel/notes", get(panel::notes_list).post(panel::notes_create))
        .route("/api/panel/notes/{id}", put(panel::notes_update).delete(panel::notes_delete))
        .route("/api/panel/weather", get(panel::weather_get))
        .route("/api/chatgpt/newchat", post(memory::new_chat))
        .route("/api/timers", get(standalone::timers_list).post(standalone::timers_add))
        .route(
            "/api/timers/alarm-sound",
            get(standalone::alarm_sound_get)
                .put(standalone::alarm_sound_set_stream)
                .post(standalone::alarm_sound_upload)
                .delete(standalone::alarm_sound_delete)
                .layer(DefaultBodyLimit::max(crate::sounds::ALARM_SOUND_MAX)),
        )
        .route("/api/timers/alarm-sound/test", post(standalone::alarm_sound_test))
        .route(
            "/api/timers/{id}",
            put(standalone::timers_update).delete(standalone::timers_delete),
        )
        .route(
            "/api/timers/{id}/sound",
            post(standalone::alarm_item_sound_upload)
                .delete(standalone::alarm_item_sound_delete)
                .layer(DefaultBodyLimit::max(crate::sounds::ALARM_SOUND_MAX)),
        )
        .route("/api/timers/{id}/sound/test", post(standalone::alarm_item_sound_test))
        .route("/api/timers/stopwatch", post(standalone::stopwatch))
        .route("/api/timers/snooze", post(standalone::timers_snooze))
        .route("/api/timers/dismiss", post(standalone::timers_dismiss))
        .route("/api/bluetooth", get(standalone::bt_get).post(standalone::bt_post))
        .route("/api/wifi", get(standalone::wifi_get))
        .route("/api/wifi/scan", post(standalone::wifi_scan))
        .route("/api/wifi/connect", post(standalone::wifi_connect))
        .route("/api/wifi/select", post(standalone::wifi_select))
        .route("/api/wifi/policy/reconcile", post(standalone::wifi_policy_reconcile))
        .route("/api/wifi/operation/{id}/confirm", post(standalone::wifi_confirm))
        .route("/api/wifi/operation/{id}/cancel", post(standalone::wifi_cancel))
        .route("/api/wifi/setup", get(standalone::wifi_setup_get))
        .route("/api/wifi/setup/start", post(standalone::wifi_setup_start))
        .route("/api/wifi/setup/stop", post(standalone::wifi_setup_stop))
        .route("/api/wifi/{id}", delete(standalone::wifi_delete))
        .route("/api/bio", get(standalone::bio_list).post(standalone::bio_enroll))
        .route("/api/bio/check", post(standalone::bio_check))
        .route("/api/bio/{id}/profile", post(standalone::bio_set_profile))
        .route("/api/bio/{id}/name", post(standalone::bio_rename))
        .route("/api/bio/{id}", delete(standalone::bio_delete))
        .route("/api/bio/{id}/samples/{sample}", delete(standalone::bio_sample_delete))
        .route("/api/people", get(people::list))
        .route("/api/people/import-shared", post(people::import_shared))
        .route("/api/people/{id}/memory", get(people::memory_get).put(people::memory_put))
        .route("/api/people/{id}/memory/clear", post(people::memory_clear))
        .route("/api/people/{id}/settings", post(people::settings))
        .route("/api/hw/room-eq", post(standalone::room_eq))
        .route("/api/hw/mic-test", post(mic_test::start))
        .route("/api/hw/vqe", get(standalone::vqe_get))
        .route("/api/hw/loopback", post(standalone::hw_loopback))
        .route("/api/standalone/no-alice", post(standalone::no_alice))
        .route("/api/standalone/reboot", post(standalone::reboot))
        .route_layer(middleware::from_fn_with_state(app.clone(), auth::require));
    let ha_bridge = Router::new()
        .route("/api/ha/status", get(ha_bridge::status))
        .route("/api/ha/announce", post(ha_bridge::announce))
        .route("/api/ha/ask", post(ha_bridge::ask))
        .route("/api/ha/action", post(ha_bridge::action))
        .route("/api/ha/phrases", get(ha_bridge::phrases_list).post(ha_bridge::phrases_upsert))
        .route("/api/ha/phrases/{id}", delete(ha_bridge::phrases_delete))
        .route("/api/ha/phrases/{id}/generate", post(ha_bridge::phrases_generate))
        .route("/api/ha/phrases/{id}/play", post(ha_bridge::phrases_play))
        .route_layer(middleware::from_fn_with_state(app.clone(), auth::require_ha_bridge));
    Router::new()
        .route("/healthz", get(|State(app): State<App>| async move {
            Json(json!({
                "ready": true,
                "version": crate::version(),
                "mic": app.engine.mic.online(),
                "modules": crate::plugins::compiled_modules(),
                "boot_id": crate::plugins::install::boot_id(),
            }))
        }))
        .route("/api/login", post(auth::login))
        .route("/api/logout", post(auth::logout))
        .route("/api/setup", post(auth::setup))
        .route("/api/panel/theme.css", get(panel::theme_css))
        .route("/api/panel/themes/{id}/bg", get(panel::theme_bg))
        .route("/api/panel/fonts/{id}/{file}", get(fonts::font_file))
        .merge(ha_bridge)
        .merge(api)
        .route("/api/{*rest}", any(not_ported))
        .fallback(get(ui::serve))
        .layer(DefaultBodyLimit::max(256 << 10))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

async fn not_ported(req: Request) -> Response {
    log::debug!("веб: неизвестный маршрут {} {}", req.method(), req.uri().path());
    reply(StatusCode::NOT_FOUND, json!({"error": "Неизвестный API"}))
}

pub(crate) fn local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local(),
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return local_ip(IpAddr::V4(v4));
            }
            v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00 || (v.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Общие правила для всех запросов.
async fn guard(State(app): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request, next: Next) -> Response {
    let (lan_only, https_only) = app.store.with(|s| (s.lan_only, s.https_only));
    if lan_only && !local_ip(peer.ip()) {
        return (StatusCode::FORBIDDEN, "Доступ только из домашней сети").into_response();
    }
    let https = tls::is_https(&req);
    if https_only && !https && !(req.method() == Method::GET && req.uri().path() == "/healthz") {
        if req.method() == Method::GET && !req.uri().path().starts_with("/api/") {
            let pq = req.uri().path_and_query().map(|v| v.as_str()).unwrap_or("/");
            if let Some(loc) = tls::safe_https_location(req.headers(), pq) {
                return (StatusCode::PERMANENT_REDIRECT, [(header::LOCATION, loc)], Body::empty()).into_response();
            }
        }
        return reply(StatusCode::UPGRADE_REQUIRED, json!({"error": "Включён режим только HTTPS. Откройте панель по https://"}));
    }
    let has_bearer = req.uri().path().starts_with("/api/ha/") && auth::valid_bearer(&app, req.headers());
    if req.method() != Method::GET && !has_bearer && req.headers().get("x-jarvis").is_none_or(|v| v != "1") {
        return (StatusCode::FORBIDDEN, "нужен заголовок X-Jarvis").into_response();
    }
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    let set = |h: &mut axum::http::HeaderMap, k: &'static str, v: &'static str| {
        h.insert(k, HeaderValue::from_static(v));
    };
    // Шрифты Google Fonts браузер берёт сам: колонка хранит только название.
    set(h, "content-security-policy", "default-src 'self'; img-src 'self' data: https:; media-src 'self' blob:; style-src 'self' https://fonts.googleapis.com; font-src 'self' https://fonts.gstatic.com; script-src 'self'; frame-src https://www.youtube-nocookie.com; frame-ancestors 'none'; base-uri 'none'; form-action 'self'");
    set(h, "x-frame-options", "DENY");
    set(h, "x-content-type-options", "nosniff");
    set(h, "referrer-policy", "no-referrer");
    if https && https_only {
        set(h, "strict-transport-security", "max-age=86400");
    }
    if !h.contains_key(header::CACHE_CONTROL) {
        set(h, "cache-control", "no-store");
    }
    resp
}

const FALLBACK_PORTS: &[u16] = &[8088, 8081, 8090];
/// Запасной порт, на который панель однажды ушла. После перезагрузки ядро стартует раньше прошивки
/// и застало бы 8080 свободным: адрес, показанный при установке, перестал бы открываться (#369).
const KEPT_PORT_FILE: &str = "panel-port";

fn kept_port(data_dir: &std::path::Path) -> Option<u16> {
    let raw = std::fs::read_to_string(data_dir.join(KEPT_PORT_FILE)).ok()?;
    raw.trim().parse().ok().filter(|port| FALLBACK_PORTS.contains(port))
}

/// Панель на запасном порту. Если 8080 вскоре свободен, его держало прежнее ядро
/// при обновлении, а не прошивка: порт забываем, и в следующий раз панель вернётся на 8080.
async fn settle_port(data_dir: std::path::PathBuf, host: String, waits: [std::time::Duration; 2]) {
    for wait in waits {
        tokio::time::sleep(wait).await;
        if tokio::net::TcpListener::bind(format!("{host}:8080")).await.is_err() {
            return;
        }
    }
    remember_port(&data_dir, 8080, false);
}

/// Записывает запасной порт или забывает его.
fn remember_port(data_dir: &std::path::Path, port: u16, fallback: bool) {
    let path = data_dir.join(KEPT_PORT_FILE);
    if fallback {
        if kept_port(data_dir) != Some(port) {
            let _ = jarvis_station::atomic(&path, port.to_string().as_bytes());
        }
    } else {
        let _ = std::fs::remove_file(path);
    }
}

fn normalize_bind(addr: &str) -> String {
    if addr.starts_with(':') { format!("0.0.0.0{addr}") } else { addr.to_string() }
}

/// Нужен ли порт 8080 самой прошивке. Ядро стартует раньше неё и заняло бы порт первым.
/// Станция Стрит держит его всегда (#37). Остальные только до привязки к «Дому с Алисой»: приложение
/// настраивает Wi-Fi через firstrund, а с чужим сервером на его порту привязка срывается (#210).
fn system_needs_8080(model_id: &str, no_alice: bool, root: &std::path::Path) -> bool {
    if model_id == "street" {
        return true;
    }
    let data = root.join("data/quasar/data");
    if no_alice || !data.is_dir() || data.join("user_config.dat").exists() {
        return false;
    }
    std::fs::read(root.join("system/vendor/quasar/quasar.cfg"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .is_some_and(|cfg| cfg["firstrund"]["httpPort"] == 8080)
}

/// Панель может быть привязана к адресу Wi-Fi, а после включения колонки сеть поднимается позже ядра (#205).
/// Выходить нельзя: вместе с панелью перезапускался бы и голос.
async fn bind_listener(addr: &str, explicit: bool, no_alice: bool, kept: Option<u16>) -> std::io::Result<(tokio::net::TcpListener, u16, bool)> {
    let reserved = system_needs_8080(crate::hardware::station_model().id, no_alice, std::path::Path::new("/"));
    if reserved && !explicit {
        log::info!("веб-настройки: порт 8080 нужен прошивке, панель откроется на запасном");
    }
    let mut waiting = false;
    loop {
        match bind_listener_for(addr, explicit, reserved, kept).await {
            Err(err) if err.kind() == std::io::ErrorKind::AddrNotAvailable => {
                if !waiting {
                    waiting = true;
                    log::info!("веб-настройки: адреса {addr} пока нет, жду сеть");
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            result => {
                if waiting && result.is_ok() {
                    log::info!("веб-настройки: сеть появилась, панель открыта на {addr}");
                }
                return result;
            }
        }
    }
}

async fn bind_listener_for(addr: &str, explicit: bool, reserved: bool, kept: Option<u16>) -> std::io::Result<(tokio::net::TcpListener, u16, bool)> {
    let primary = normalize_bind(addr);
    let host = primary.rsplit_once(':').map(|(h, _)| h).unwrap_or("0.0.0.0");
    if !explicit
        && primary.ends_with(":8080")
        && let Some(port) = kept
        && let Ok(listener) = tokio::net::TcpListener::bind(format!("{host}:{port}")).await
    {
        return Ok((listener, port, true));
    }
    if !explicit && reserved && primary.ends_with(":8080") {
        for &port in FALLBACK_PORTS {
            if let Ok(listener) = tokio::net::TcpListener::bind(format!("{host}:{port}")).await {
                return Ok((listener, port, true));
            }
        }
    }
    match tokio::net::TcpListener::bind(&primary).await {
        Ok(listener) => {
            let port = listener.local_addr()?.port();
            Ok((listener, port, false))
        }
        Err(err) if !explicit && err.kind() == std::io::ErrorKind::AddrInUse => {
            for &port in FALLBACK_PORTS {
                if let Ok(listener) = tokio::net::TcpListener::bind(format!("{host}:{port}")).await {
                    return Ok((listener, port, true));
                }
            }
            Err(err)
        }
        Err(err) => Err(err),
    }
}

fn sort_outputs_by_order(items: &mut [Value], order: &[String]) {
    if order.is_empty() {
        return;
    }
    let rank = |v: &Value| -> usize {
        let id = v["id"].as_str().unwrap_or("");
        order.iter().position(|x| x == id).unwrap_or(usize::MAX)
    };
    items.sort_by_key(rank);
}

fn merge_outputs_snapshot(
    house: &Value,
    virt: Option<&Value>,
    bt: Option<&crate::bluetooth::OutputPickerState>,
) -> Value {
    let local_name = house["local_name"].as_str().unwrap_or("Колонка").to_string();
    let local_model = house["model"].as_str().unwrap_or("unknown");
    let house_local_active = house["local_active"].as_bool().unwrap_or(true);
    let bt_target = bt.and_then(|s| s.active.as_ref());
    let bt_active = bt_target.is_some_and(|b| b.active);
    let bt_mode = bt.map(|s| s.mode.as_str()).unwrap_or("sink");
    let output_order: Vec<String> = house["output_order"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let peers = house["peers"].as_array().cloned().unwrap_or_default();
    let stereo_side = house["stereo_side"].as_str().unwrap_or("off");
    let stereo_partner_id = house["stereo_partner_id"].as_str();
    let is_follower = house["is_follower"].as_bool().unwrap_or(false);
    let lead_name = house.get("lead_name").cloned().unwrap_or(Value::Null);
    let sync_volume = house["sync_volume"].as_bool().unwrap_or(false);
    let can_stereo = house["can_stereo"]
        .as_bool()
        .unwrap_or_else(|| !is_follower && peers.iter().any(|p| p["online"].as_bool().unwrap_or(false)));
    let local_channel = match stereo_side {
        "left" => json!("L"),
        "right" => json!("R"),
        _ => Value::Null,
    };

    let virt_outputs = virt
        .and_then(|v| v["outputs"].as_array())
        .cloned()
        .unwrap_or_default();
    let virt_nodes: Vec<&Value> = virt_outputs
        .iter()
        .filter(|o| o["kind"] == "node" || o["group"] == "virtual")
        .collect();
    let virt_active_nodes: Vec<String> = virt
        .and_then(|v| v["active_node_ids"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let virt_local = virt
        .and_then(|v| v["active_local"].as_bool())
        .unwrap_or(true);
    let sync_buffer_ms = virt
        .and_then(|v| v["sync_buffer_ms"].as_u64())
        .unwrap_or(260);

    let local_active = if bt_active {
        false
    } else if !virt_active_nodes.is_empty() {
        virt_local && house_local_active
    } else {
        house_local_active
    };

    let mut physical = vec![json!({
        "id": "station",
        "kind": "station",
        "group": "physical",
        "label": local_name,
        "sub": "эта колонка",
        "model": local_model,
        "online": true,
        "active": local_active,
        "channel": local_channel,
    })];
    let mut virtual_items = Vec::new();
    let mut active_ids = Vec::new();
    let mut active_names = Vec::new();
    let mut all_online_ids = vec!["station".to_string()];
    if local_active {
        active_ids.push("station".to_string());
        active_names.push(local_name.clone());
    }
    for p in &peers {
        let id = p["id"].as_str().unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let name = p["name"].as_str().unwrap_or("Колонка").to_string();
        let online = p["online"].as_bool().unwrap_or(false);
        let active = online && p["active"].as_bool().unwrap_or(false);
        let wire_id = format!("house:{id}");
        if online {
            all_online_ids.push(wire_id.clone());
        }
        if active {
            active_ids.push(wire_id.clone());
            active_names.push(name.clone());
        }
        let partner_channel = match (stereo_side, stereo_partner_id == Some(id)) {
            ("left", true) => json!("R"),
            ("right", true) => json!("L"),
            _ => Value::Null,
        };
        physical.push(json!({
            "id": wire_id,
            "kind": "house",
            "house_id": id,
            "group": "physical",
            "label": name,
            "sub": "колонка в доме",
            "model": p.get("model").cloned().unwrap_or(Value::Null),
            "online": online,
            "active": active,
            "channel": partner_channel,
        }));
    }
    for n in &virt_nodes {
        let nid = n["id"].as_str().unwrap_or("");
        if nid.is_empty() {
            continue;
        }
        let label = n["label"].as_str().unwrap_or("Виртуальная колонка").to_string();
        let online = n["online"].as_bool().unwrap_or(false);
        if !online {
            continue;
        }
        let node_raw_id = n["node_id"].as_str().unwrap_or("");
        let active = virt_active_nodes.iter().any(|x| x == node_raw_id);
        all_online_ids.push(nid.to_string());
        if active {
            active_ids.push(nid.to_string());
            active_names.push(label.clone());
        }
        virtual_items.push((*n).clone());
        if let Some(last) = virtual_items.last_mut().and_then(Value::as_object_mut) {
            last.insert("active".into(), json!(active));
            last.insert("group".into(), json!("virtual"));
        }
    }

    let mut bluetooth_items = Vec::new();
    if let Some(b) = bt_target {
        let wire_id = format!("bt:{}", b.mac);
        let codec_label = if b.codec.is_empty() { "A2DP" } else { b.codec.as_str() };
        let sub = format!("через {local_name} · {codec_label}");
        if b.active {
            active_ids.push(wire_id.clone());
            active_names.push(b.name.clone());
        }
        bluetooth_items.push(json!({
            "id": wire_id,
            "kind": "bluetooth",
            "bt_mac": b.mac,
            "group": "bluetooth",
            "label": b.name,
            "host_name": local_name,
            "sub": sub,
            "icon": b.icon,
            "codec": b.codec,
            "online": true,
            "active": b.active,
        }));
    }
    if bt_mode == "source" {
        for d in bt.map(|s| s.saved.as_slice()).unwrap_or(&[]) {
            bluetooth_items.push(json!({
                "id": format!("bt:{}", d.mac),
                "kind": "bluetooth",
                "bt_mac": d.mac,
                "group": "bluetooth",
                "label": d.name,
                "host_name": local_name,
                "sub": format!("через {local_name} · не подключена"),
                "icon": "speaker",
                "codec": "",
                "online": false,
                "active": false,
                "auto_connect": d.auto_connect,
            }));
        }
    }

    sort_outputs_by_order(&mut physical, &output_order);
    sort_outputs_by_order(&mut virtual_items, &output_order);
    sort_outputs_by_order(&mut bluetooth_items, &output_order);
    let mut outputs = physical;
    outputs.extend(virtual_items);
    let has_bluetooth = !bluetooth_items.is_empty();
    outputs.extend(bluetooth_items);

    let online_count = all_online_ids.len();
    let all_active = !bt_active && online_count >= 2 && active_ids.len() == online_count;
    let mut active_label = if all_active {
        format!("Все колонки ({})", active_ids.len())
    } else if active_names.len() == 1 {
        active_names[0].clone()
    } else if active_names.len() == 2 {
        format!("{} + {}", active_names[0], active_names[1])
    } else if active_names.len() > 2 {
        format!("{} + ещё {}", active_names[0], active_names.len() - 1)
    } else {
        local_name.clone()
    };
    if matches!(stereo_side, "left" | "right") {
        active_label.push_str(" · L/R");
    }
    json!({
        "available": true,
        "has_virtual": outputs.iter().any(|o| o["group"] == "virtual"),
        "has_bluetooth": has_bluetooth,
        "bt_mode": bt_mode,
        "has_extra": online_count >= 2 || has_bluetooth || bt_mode == "source",
        "local_name": local_name,
        "active_ids": active_ids,
        "active_label": active_label,
        "all_active": all_active,
        "online_count": online_count,
        "sync_buffer_ms": sync_buffer_ms,
        "stereo_side": stereo_side,
        "stereo_partner_id": stereo_partner_id,
        "is_follower": is_follower,
        "lead_name": lead_name,
        "sync_volume": sync_volume,
        "output_order": output_order,
        "can_stereo": can_stereo,
        "outputs": outputs,
    })
}

fn plan_merged_selection(
    house: &Value,
    virt: Option<&Value>,
    bt: Option<&crate::bluetooth::OutputTarget>,
    v: &Value,
) -> Result<(bool, Vec<String>, Vec<String>, bool), String> {
    if house["is_follower"] == true {
        return Err("Сначала выйдите из группы на ведущей колонке.".into());
    }
    let bt_mac = bt.map(|b| b.mac.as_str());
    let bt_active = bt.is_some_and(|b| b.active);
    let peers = house["peers"].as_array().cloned().unwrap_or_default();
    let online_house: Vec<String> = peers
        .iter()
        .filter(|p| p["online"].as_bool().unwrap_or(false))
        .filter_map(|p| p["id"].as_str().map(str::to_string))
        .collect();
    let virt_outputs = virt
        .and_then(|x| x["outputs"].as_array())
        .cloned()
        .unwrap_or_default();
    let online_nodes: Vec<String> = virt_outputs
        .iter()
        .filter(|o| o["online"].as_bool().unwrap_or(false) && (o["kind"] == "node" || o["group"] == "virtual"))
        .filter_map(|o| o["node_id"].as_str().map(str::to_string))
        .collect();

    let cur_house_local = house["local_active"].as_bool().unwrap_or(true);
    let cur_house_ids: Vec<String> = house["active_peers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| online_house.iter().any(|x| x == id))
        .map(str::to_string)
        .collect();
    let cur_node_ids: Vec<String> = virt
        .and_then(|x| x["active_node_ids"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| online_nodes.iter().any(|x| x == id))
        .map(str::to_string)
        .collect();
    let cur_local = if bt_active {
        false
    } else if !cur_node_ids.is_empty() {
        virt.and_then(|x| x["active_local"].as_bool()).unwrap_or(true) && cur_house_local
    } else {
        cur_house_local
    };

    if let Some(arr) = v["targets"].as_array() {
        if arr.len() > 1 && arr.iter().any(|s| s.as_str().is_some_and(|id| id.starts_with("bt:"))) {
            return Err("Bluetooth-выход нельзя объединить с другими колонками.".into());
        }
        let mut local = false;
        let mut house_ids = Vec::new();
        let mut node_ids = Vec::new();
        for item in arr {
            let s = item.as_str().unwrap_or("");
            if let Some(mac) = s.strip_prefix("bt:") {
                if bt_mac == Some(mac) {
                    return Ok((false, Vec::new(), Vec::new(), true));
                }
                return Err("Bluetooth-колонка сейчас не подключена.".into());
            } else if s == "all" {
                local = true;
                house_ids = online_house.clone();
                node_ids = online_nodes.clone();
                break;
            } else if s == "station" {
                local = true;
            } else if let Some(hid) = s.strip_prefix("house:")
                && online_house.iter().any(|x| x == hid)
                && !house_ids.iter().any(|x| x == hid)
            {
                house_ids.push(hid.to_string());
            } else if let Some(nid) = s.strip_prefix("node:")
                && online_nodes.iter().any(|x| x == nid)
                && !node_ids.iter().any(|x| x == nid)
            {
                node_ids.push(nid.to_string());
            }
        }
        if !local && house_ids.is_empty() && node_ids.is_empty() {
            return Err("Выберите хотя бы одну колонку.".into());
        }
        return Ok((local, house_ids, node_ids, false));
    }

    if let Some(toggle) = v["toggle"].as_str() {
        if let Some(mac) = toggle.strip_prefix("bt:") {
            if bt_mac != Some(mac) {
                return Err("Bluetooth-колонка сейчас не подключена.".into());
            }
            return if bt_active {
                Ok((true, Vec::new(), Vec::new(), false))
            } else {
                Ok((false, Vec::new(), Vec::new(), true))
            };
        }
        let mut local = cur_local;
        let mut house_ids = cur_house_ids;
        let mut node_ids = cur_node_ids;
        if toggle == "station" {
            local = !local;
        } else if let Some(hid) = toggle.strip_prefix("house:") {
            if let Some(pos) = house_ids.iter().position(|x| x == hid) {
                house_ids.remove(pos);
            } else if online_house.iter().any(|x| x == hid) {
                house_ids.push(hid.to_string());
            } else {
                return Err("Эта колонка сейчас не в сети.".into());
            }
        } else if let Some(nid) = toggle.strip_prefix("node:") {
            if let Some(pos) = node_ids.iter().position(|x| x == nid) {
                node_ids.remove(pos);
            } else if online_nodes.iter().any(|x| x == nid) {
                node_ids.push(nid.to_string());
            } else {
                return Err("Эта виртуальная колонка сейчас не подключена.".into());
            }
        } else {
            return Err("Неизвестная колонка.".into());
        }
        if !local && house_ids.is_empty() && node_ids.is_empty() {
            return Err("Должна остаться хотя бы одна колонка.".into());
        }
        return Ok((local, house_ids, node_ids, false));
    }

    let target = v["target"].as_str().unwrap_or("station");
    if let Some(mac) = target.strip_prefix("bt:") {
        if bt_mac == Some(mac) {
            Ok((false, Vec::new(), Vec::new(), true))
        } else {
            Err("Bluetooth-колонка сейчас не подключена.".into())
        }
    } else if target == "all" {
        Ok((true, online_house, online_nodes, false))
    } else if target == "station" {
        Ok((true, Vec::new(), Vec::new(), false))
    } else if let Some(hid) = target.strip_prefix("house:") {
        if online_house.iter().any(|x| x == hid) {
            Ok((false, vec![hid.to_string()], Vec::new(), false))
        } else {
            Err("Эта колонка сейчас не в сети.".into())
        }
    } else if let Some(nid) = target.strip_prefix("node:") {
        if online_nodes.iter().any(|x| x == nid) {
            Ok((false, Vec::new(), vec![nid.to_string()], false))
        } else {
            Err("Эта виртуальная колонка сейчас не подключена.".into())
        }
    } else {
        Err("Неизвестная колонка.".into())
    }
}

fn set_bt_music_route(store: &crate::settings::Store, enabled: bool) -> Result<(), String> {
    if !store.with(|s| s.bt_mode == "source" && s.bt_route_music != enabled) {
        return Ok(());
    }
    store.update(|s| -> Result<(), std::io::Error> {
        if s.bt_mode != "source" {
            return Err(std::io::Error::other("Режим Bluetooth изменился"));
        }
        s.bt_route_music = enabled;
        Ok(())
    }).map_err(|e| format!("Не удалось обновить маршрут Bluetooth: {e}"))?;
    store.with(crate::bluetooth::sync_settings);
    Ok(())
}

async fn audio_bridge_outputs(State(app): State<App>) -> Response {
    let bridge = virtual_outputs::Outputs::load(app.plugins.audio_outputs_peer()).await.ok().flatten();
    let house = crate::multiroom::house::physical_snapshot();
    let bt = crate::bluetooth::output_picker_state();
    reply(StatusCode::OK, merge_outputs_snapshot(&house, bridge.as_ref().map(|b| &b.state), Some(&bt)))
}

pub(crate) async fn apply_bridge_output_command(
    store: &Store, plugins: &Host, v: &Value,
) -> Result<Value, String> {
    apply_output_command(store, Some(plugins), v).await
}

pub(crate) async fn apply_output_command(
    store: &Store, plugins: Option<&Host>, v: &Value,
) -> Result<Value, String> {
    use virtual_outputs::Outputs;
    // Обратный вызов из плагина не должен ждать, пока он сам подтвердит выход.
    static SELECT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _select = if plugins.is_some() {
        SELECT.lock().await
    } else {
        SELECT.try_lock().map_err(|_| "Уже идёт переключение выхода.")?
    };
    let bridge = Outputs::load(plugins.and_then(Host::audio_outputs_peer)).await?;
    let virt = bridge.as_ref().map(|b| &b.state);
    let snap = |house: &Value| {
        let bt = crate::bluetooth::output_picker_state();
        merge_outputs_snapshot(house, virt, Some(&bt))
    };
    if v["leave_follower"] == true {
        crate::multiroom::house::disconnect_current().await?;
        return Ok(snap(&crate::multiroom::house::physical_snapshot()));
    }
    if let Some(arr) = v["order"].as_array() {
        let ids: Vec<_> = arr.iter().filter_map(Value::as_str).map(str::to_string).collect();
        return Ok(snap(&crate::multiroom::house::set_output_order(&ids).await?));
    }
    if let Some(enabled) = v["sync_volume"].as_bool() {
        crate::multiroom::house::apply_sync_volume_current(enabled).await?;
        return Ok(snap(&crate::multiroom::house::physical_snapshot()));
    }
    let house = crate::multiroom::house::physical_snapshot();
    if let Some(stereo) = v["stereo"].as_object() {
        let partner_id = stereo.get("partner_id").and_then(Value::as_str).unwrap_or("");
        let side = stereo.get("side").and_then(Value::as_str).unwrap_or("");
        if side == "off" {
            return Ok(snap(&crate::multiroom::house::set_stereo_mode(partner_id, side).await?));
        }
        return Outputs::switch(bridge.as_ref(), &house, true, true, &[], async {
            let after = crate::multiroom::house::set_stereo_mode(partner_id, side).await?;
            set_bt_music_route(store, false)?;
            Ok(after)
        }).await;
    }
    if !v["target"].is_string() && !v["targets"].is_array() && !v["toggle"].is_string() {
        return Err("Не указан выход.".into());
    }
    let bt_state = crate::bluetooth::output_picker_state();
    let bt = bt_state.active.as_ref().filter(|_| plugins.is_some());
    let (want_local, want_house_ids, want_node_ids, want_bt) =
        plan_merged_selection(&house, virt, bt, v)?;
    let cur_house_local = house["local_active"].as_bool().unwrap_or(true);
    let cur_house_ids: Vec<String> = house["active_peers"]
        .as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let stereo_active = house["stereo_side"].as_str().is_some_and(|s| s != "off");

    if want_bt {
        let mac = bt.ok_or("Bluetooth-колонка сейчас не подключена.")?.mac.clone();
        let check = mac.clone();
        if !tokio::task::spawn_blocking(move || crate::bluetooth::music_output_ready(&check))
            .await.unwrap_or(false)
        {
            return Err("Bluetooth-колонка сейчас не подключена.".into());
        }
        return Outputs::switch(bridge.as_ref(), &house, true, false, &[], async {
            if !crate::bluetooth::output_picker_state().active.is_some_and(|target| target.mac == mac) {
                return Err("Bluetooth-выход изменился. Выберите устройство ещё раз.".into());
            }
            let after = if !cur_house_local || !cur_house_ids.is_empty() || stereo_active {
                crate::multiroom::house::set_physical_outputs(true, &[]).await?
            } else {
                house.clone()
            };
            if !crate::bluetooth::output_picker_state().active.is_some_and(|target| target.mac == mac) {
                return Err("Bluetooth-выход изменился. Выберите устройство ещё раз.".into());
            }
            set_bt_music_route(store, true)?;
            Ok(after)
        }).await;
    }
    let phys_changed = want_house_ids != cur_house_ids
        || (!want_house_ids.is_empty() && want_local != cur_house_local);
    Outputs::switch(bridge.as_ref(), &house, want_local, !want_house_ids.is_empty(), &want_node_ids, async {
        let after = if phys_changed {
            crate::multiroom::house::set_physical_outputs(want_local, &want_house_ids).await?
        } else {
            house.clone()
        };
        set_bt_music_route(store, false)?;
        Ok(after)
    }).await
}

async fn audio_bridge_set_output(State(app): State<App>, Json(v): Json<Value>) -> Response {
    match apply_bridge_output_command(&app.store, &app.plugins, &v).await {
        Ok(snap) => reply(StatusCode::OK, snap),
        Err(err) => bad(err),
    }
}

pub async fn serve(app: App, addr: &str, explicit: bool) -> std::io::Result<()> {
    let kept = if explicit { None } else { kept_port(&app.data_dir) };
    let no_alice = app.data_dir.join("no-alice").exists();
    let (listener, port, fallback) = bind_listener(addr, explicit, no_alice, kept).await?;
    if !explicit {
        remember_port(&app.data_dir, port, fallback);
        let reserved = system_needs_8080(crate::hardware::station_model().id, no_alice, std::path::Path::new("/"));
        // Проверяем при каждом запуске: в прошлый раз колонку могли перезагрузить раньше срока.
        let primary = normalize_bind(addr);
        if fallback && !reserved && primary.ends_with(":8080") {
            let host = primary.rsplit_once(':').map_or("0.0.0.0".into(), |(host, _)| host.to_string());
            tokio::spawn(settle_port(app.data_dir.clone(), host, [60, 240].map(std::time::Duration::from_secs)));
        }
    }
    remote_access::restore(&app.data_dir).await;
    crate::multiroom::restore(&app).await;
    crate::multiroom::house::start(&app);
    if let Some(ready) = std::env::var_os("JARVIS_READY_PATH") {
        let ready_path = std::path::Path::new(&ready);
        if let Some(dir) = ready_path.parent() {
            let _ = jarvis_station::atomic(&dir.join("port"), port.to_string().as_bytes());
        }
        if let Ok(module) = std::env::var("JARVIS_INSTALL_MODULE") {
            app.plugins.install_module(&module).await.map_err(std::io::Error::other)?;
        }
        jarvis_station::atomic(ready_path, format!("{} {}", std::process::id(), crate::version()).as_bytes())?;
    }
    update::automatic(app.clone());
    app.mdns.start(port, Arc::downgrade(&app.plugins));
    let domain = app.mdns.active_domain();
    if fallback && kept == Some(port) {
        log::info!("веб-настройки: панель на прежнем запасном порту, http(s)://<ip колонки>:{port} и http(s)://{domain}:{port}");
    } else if fallback {
        log::warn!("веб-настройки: порт 8080 занят другим процессом, панель открыта на http(s)://<ip колонки>:{port} и http(s)://{domain}:{port}");
    } else {
        log::info!("веб-настройки: http(s)://<ip колонки>:{port} и http(s)://{domain}");
    }
    tls::serve_dual(listener, router(app.clone()), app.tls.clone()).await
}

pub fn empty(code: StatusCode) -> Response {
    Response::builder().status(code).body(Body::empty()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bind_listener_waits_for_an_address_that_is_not_up_yet() {
        // 203.0.113.0/24 — адреса для примеров, на машине их нет: раньше ядро сразу выходило.
        let wait = tokio::time::timeout(std::time::Duration::from_millis(200), bind_listener("203.0.113.1:0", true, false, None));
        assert!(wait.await.is_err());
    }

    #[tokio::test]
    async fn bind_listener_falls_back_when_primary_port_is_busy() {
        let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let busy_port = busy.local_addr().unwrap().port();
        let addr = format!("127.0.0.1:{busy_port}");
        // Явно заданный порт не подменяется.
        assert!(bind_listener(&addr, true, false, None).await.is_err());
        // Автовыбор при занятом порте уходит на запасной свободный порт.
        let (listener, bound_port, fallback) = bind_listener(&addr, false, false, None).await.unwrap();
        assert!(fallback);
        assert!(FALLBACK_PORTS.contains(&bound_port));
        drop(listener);
        drop(busy);

        // Порт, который нужен прошивке, пропускаем заранее.
        let (street_listener, street_port, street_fallback) = bind_listener_for("127.0.0.1:8080", false, true, None).await.unwrap();
        assert!(street_fallback);
        assert!(FALLBACK_PORTS.contains(&street_port));
        drop(street_listener);
    }

    #[tokio::test]
    async fn panel_keeps_the_fallback_port_after_restart() {
        let root = std::env::temp_dir().join(format!("jarvis-kept-port-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(kept_port(&root), None);
        remember_port(&root, 8088, true);
        assert_eq!(kept_port(&root), Some(8088));
        std::fs::write(root.join(KEPT_PORT_FILE), "22").unwrap();
        assert_eq!(kept_port(&root), None, "берём только запасные порты");
        remember_port(&root, 8081, true);
        assert_eq!(kept_port(&root), Some(8081));
        remember_port(&root, 8080, false);
        assert_eq!(kept_port(&root), None, "панель на 8080 забывает запасной порт");

        // Порт остаётся, если 8080 держит кто-то ещё, и забывается, если заняли его лишь на время.
        let short = [std::time::Duration::from_millis(1); 2];
        if let Ok(firmware) = tokio::net::TcpListener::bind("127.0.0.1:8080").await {
            remember_port(&root, 8081, true);
            settle_port(root.clone(), "127.0.0.1".into(), short).await;
            assert_eq!(kept_port(&root), Some(8081));
            drop(firmware);
            settle_port(root.clone(), "127.0.0.1".into(), short).await;
            assert_eq!(kept_port(&root), None);
        }
        std::fs::remove_dir_all(root).unwrap();

        // Сохранённый порт занимаем первым, даже если 8080 свободен. С конца списка: соседний тест берёт 8088.
        let free = FALLBACK_PORTS.iter().rev().copied().find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok());
        if let Some(port) = free {
            let (listener, bound, fallback) = bind_listener_for("127.0.0.1:8080", false, false, Some(port)).await.unwrap();
            assert_eq!((bound, fallback), (port, true));
            drop(listener);
        }
        // Другой адрес панели сохранённый порт не трогает.
        let (listener, bound, fallback) = bind_listener_for("127.0.0.1:0", false, false, Some(8088)).await.unwrap();
        assert!(!fallback && bound != 8088);
        drop(listener);

        // AddrNotAvailable при проверке 8080 не должен стирать сохранённый запасной порт.
        let root2 = std::env::temp_dir().join(format!("jarvis-kept-port-na-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&root2).unwrap();
        remember_port(&root2, 8088, true);
        settle_port(root2.clone(), "203.0.113.1".into(), short).await;
        assert_eq!(kept_port(&root2), Some(8088));
        std::fs::remove_dir_all(root2).unwrap();
    }

    #[test]
    fn port_8080_is_left_to_the_firmware_until_the_speaker_is_linked() {
        let root = std::env::temp_dir().join(format!("jarvis-port-{}", crate::settings::rand_hex(4)));
        assert!(system_needs_8080("street", true, &root));
        assert!(!system_needs_8080("midi", false, &root), "не колонка: папок прошивки нет");
        let (data, cfg) = (root.join("data/quasar/data"), root.join("system/vendor/quasar"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("quasar.cfg"), r#"{"firstrund":{"httpPort":8080,"port":9884}}"#).unwrap();
        assert!(system_needs_8080("midi", false, &root));
        assert!(!system_needs_8080("midi", true, &root), "без Алисы порт никому не нужен");
        std::fs::write(data.join("user_config.dat"), "{}").unwrap();
        assert!(!system_needs_8080("midi", false, &root), "привязанная колонка остаётся на 8080");
        std::fs::remove_file(data.join("user_config.dat")).unwrap();
        std::fs::write(cfg.join("quasar.cfg"), r#"{"firstrund":{"httpPort":9090}}"#).unwrap();
        assert!(!system_needs_8080("midi", false, &root));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn merge_outputs_snapshot_exposes_stereo_channels_and_follower_state() {
        let house = json!({
            "local_name": "Зал",
            "local_active": true,
            "is_follower": false,
            "lead_name": null,
            "stereo_side": "left",
            "stereo_partner_id": "p1",
            "sync_volume": true,
            "can_stereo": true,
            "active_peers": ["p1"],
            "peers": [
                { "id": "p1", "name": "Кухня", "online": true, "active": true },
                { "id": "p2", "name": "Спальня", "online": true, "active": false }
            ]
        });
        let merged = merge_outputs_snapshot(&house, None, None);
        assert_eq!(merged["active_label"], "Зал + Кухня · L/R");
        assert_eq!(merged["stereo_side"], "left");
        assert_eq!(merged["stereo_partner_id"], "p1");
        assert_eq!(merged["sync_volume"], true);
        assert_eq!(merged["can_stereo"], true);
        assert_eq!(merged["is_follower"], false);
        let outputs = merged["outputs"].as_array().unwrap();
        assert_eq!(outputs[0]["channel"], "L");
        assert_eq!(outputs[1]["channel"], "R");
        assert!(outputs[2]["channel"].is_null());

        let follower = json!({
            "local_name": "Кухня",
            "local_active": true,
            "is_follower": true,
            "lead_name": "Зал",
            "stereo_side": "off",
            "stereo_partner_id": null,
            "sync_volume": false,
            "can_stereo": false,
            "active_peers": [],
            "peers": [
                { "id": "lead", "name": "Зал", "online": true, "active": false }
            ]
        });
        let merged_f = merge_outputs_snapshot(&follower, None, None);
        assert_eq!(merged_f["is_follower"], true);
        assert_eq!(merged_f["lead_name"], "Зал");
        assert_eq!(merged_f["can_stereo"], false);
    }

    #[test]
    fn merge_outputs_snapshot_hides_offline_virtual_nodes() {
        let house = json!({
            "local_name": "Зал",
            "local_active": true,
            "peers": []
        });
        let virt = json!({
            "active_local": true,
            "active_node_ids": ["off1"],
            "outputs": [
                { "id": "node:off1", "node_id": "off1", "kind": "node", "group": "virtual", "label": "ПК", "online": false },
                { "id": "node:on1", "node_id": "on1", "kind": "node", "group": "virtual", "label": "ESP32", "online": true }
            ]
        });
        let merged = merge_outputs_snapshot(&house, Some(&virt), None);
        assert_eq!(merged["has_virtual"], true);
        let outputs = merged["outputs"].as_array().unwrap();
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[1]["id"], "node:on1");

        let all_offline = json!({
            "active_local": true,
            "active_node_ids": [],
            "outputs": [
                { "id": "node:off1", "node_id": "off1", "kind": "node", "group": "virtual", "label": "ПК", "online": false }
            ]
        });
        let merged_none = merge_outputs_snapshot(&house, Some(&all_offline), None);
        assert_eq!(merged_none["has_virtual"], false);
        assert_eq!(merged_none["outputs"].as_array().unwrap().len(), 1);
    }
    #[test]
    fn merge_outputs_snapshot_sorts_groups_and_preserves_models_and_icons() {
        let house = json!({
            "local_name": "Зал",
            "model": "midi",
            "local_active": true,
            "output_order": ["house:p2", "station", "node:ph1"],
            "active_peers": [],
            "peers": [
                { "id": "p1", "name": "Кухня", "model": "lite2", "online": true, "active": false },
                { "id": "p2", "name": "Спальня", "model": "mini2", "online": true, "active": false }
            ]
        });
        let virt = json!({
            "active_local": true,
            "active_node_ids": [],
            "outputs": [
                { "id": "node:pc1", "node_id": "pc1", "kind": "node", "group": "virtual", "label": "ПК", "icon": "pc", "online": true },
                { "id": "node:ph1", "node_id": "ph1", "kind": "node", "group": "virtual", "label": "Телефон", "icon": "phone", "online": true }
            ]
        });
        let merged = merge_outputs_snapshot(&house, Some(&virt), None);
        let ids: Vec<&str> = merged["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap())
            .collect();
        // Unlisted p1 goes to the end of physical; unlisted pc1 goes to the end of virtual.
        assert_eq!(ids, vec!["house:p2", "station", "house:p1", "node:ph1", "node:pc1"]);
        assert_eq!(merged["outputs"][0]["model"], "mini2");
        assert_eq!(merged["outputs"][1]["model"], "midi");
        assert_eq!(merged["outputs"][2]["model"], "lite2");
        assert_eq!(merged["outputs"][3]["icon"], "phone");
        assert_eq!(merged["outputs"][4]["icon"], "pc");
    }

    #[test]
    fn merge_outputs_snapshot_and_selection_handle_bluetooth_target() {
        let bt_off = crate::bluetooth::OutputTarget {
            mac: "AA:BB:CC:DD:EE:FF".into(),
            name: "JBL Charge 5".into(),
            icon: "speaker".into(),
            codec: "SBC-XQ".into(),
            active: false,
        };
        let state_off = crate::bluetooth::OutputPickerState {
            mode: "source".into(),
            active: Some(bt_off.clone()),
            saved: vec![crate::bluetooth::SavedOutput {
                mac: "11:22:33:44:55:66".into(),
                name: "Marshall".into(),
                auto_connect: true,
            }],
        };
        let solo = json!({
            "local_name": "Зал",
            "model": "midi",
            "local_active": true,
            "peers": []
        });
        let snap_off = merge_outputs_snapshot(&solo, None, Some(&state_off));
        assert_eq!(snap_off["has_bluetooth"], true);
        assert_eq!(snap_off["bt_mode"], "source");
        assert_eq!(snap_off["has_extra"], true);
        assert_eq!(snap_off["online_count"], 1);
        assert_eq!(snap_off["all_active"], false);
        assert_eq!(snap_off["active_label"], "Зал");
        let outs = snap_off["outputs"].as_array().unwrap();
        assert_eq!(outs.len(), 3);
        assert_eq!(outs[0]["active"], true);
        assert_eq!(outs[1]["id"], "bt:AA:BB:CC:DD:EE:FF");
        assert_eq!(outs[1]["group"], "bluetooth");
        assert_eq!(outs[1]["label"], "JBL Charge 5");
        assert_eq!(outs[1]["host_name"], "Зал");
        assert_eq!(outs[1]["sub"], "через Зал · SBC-XQ");
        assert_eq!(outs[1]["online"], true);
        assert_eq!(outs[1]["active"], false);
        assert_eq!(outs[2]["id"], "bt:11:22:33:44:55:66");
        assert_eq!(outs[2]["group"], "bluetooth");
        assert_eq!(outs[2]["label"], "Marshall");
        assert_eq!(outs[2]["host_name"], "Зал");
        assert_eq!(outs[2]["sub"], "через Зал · не подключена");
        assert_eq!(outs[2]["online"], false);
        assert_eq!(outs[2]["active"], false);

        let bt_on = crate::bluetooth::OutputTarget { active: true, ..bt_off.clone() };
        let state_on = crate::bluetooth::OutputPickerState {
            mode: "source".into(),
            active: Some(bt_on.clone()),
            saved: vec![],
        };
        let house = json!({
            "local_name": "Зал",
            "model": "midi",
            "local_active": true,
            "active_peers": [],
            "peers": [{ "id": "p1", "name": "Кухня", "online": true, "active": false }]
        });
        let snap_on = merge_outputs_snapshot(&house, None, Some(&state_on));
        assert_eq!(snap_on["active_label"], "JBL Charge 5");
        assert_eq!(snap_on["all_active"], false);
        assert_eq!(snap_on["outputs"][0]["active"], false, "station must be unchecked when BT plays");
        assert_eq!(snap_on["outputs"][2]["active"], true);

        // Toggle BT on from idle station
        assert_eq!(
            plan_merged_selection(&house, None, Some(&bt_off), &json!({"toggle": "bt:AA:BB:CC:DD:EE:FF"})).unwrap(),
            (false, vec![], vec![], true)
        );
        // Toggle active BT off returns to station
        assert_eq!(
            plan_merged_selection(&house, None, Some(&bt_on), &json!({"toggle": "bt:AA:BB:CC:DD:EE:FF"})).unwrap(),
            (true, vec![], vec![], false)
        );
        // Toggle station while BT is active switches back to station and disables BT
        assert_eq!(
            plan_merged_selection(&house, None, Some(&bt_on), &json!({"toggle": "station"})).unwrap(),
            (true, vec![], vec![], false)
        );
        // Toggle house peer while BT is active switches to house peer and disables BT
        assert_eq!(
            plan_merged_selection(&house, None, Some(&bt_on), &json!({"toggle": "house:p1"})).unwrap(),
            (false, vec!["p1".to_string()], vec![], false)
        );
        // "all" excludes BT and disables bt_route_music
        assert_eq!(
            plan_merged_selection(&house, None, Some(&bt_on), &json!({"target": "all"})).unwrap(),
            (true, vec!["p1".to_string()], vec![], false)
        );
        // Unknown BT MAC returns an error
        assert!(plan_merged_selection(&house, None, Some(&bt_off), &json!({"toggle": "bt:11:22:33:44:55:66"})).is_err());
        assert!(plan_merged_selection(&house, None, None, &json!({"target": "bt:AA:BB:CC:DD:EE:FF"})).is_err());

        for targets in [
            json!(["all", "bt:AA:BB:CC:DD:EE:FF"]),
            json!(["bt:AA:BB:CC:DD:EE:FF", "station"]),
            json!(["house:p1", "bt:AA:BB:CC:DD:EE:FF"]),
        ] {
            assert!(plan_merged_selection(&house, None, Some(&bt_on), &json!({"targets": targets})).is_err());
        }
        assert!(plan_merged_selection(&json!({"is_follower":true}), None, Some(&bt_off),
            &json!({"target":"bt:AA:BB:CC:DD:EE:FF"})).is_err());

        // Bluetooth appears after virtual outputs in merged snapshot
        let virt = json!({
            "active_local": true,
            "active_node_ids": [],
            "outputs": [
                { "id": "node:esp1", "node_id": "esp1", "kind": "node", "group": "virtual", "label": "ESP32", "online": true }
            ]
        });
        let snap_with_virt = merge_outputs_snapshot(&house, Some(&virt), Some(&state_off));
        let ids: Vec<&str> = snap_with_virt["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec!["station", "house:p1", "node:esp1", "bt:AA:BB:CC:DD:EE:FF", "bt:11:22:33:44:55:66"]
        );

        // output_order reorders Bluetooth items inside the Bluetooth group
        let house_bt_ordered = json!({
            "local_name": "Зал",
            "model": "midi",
            "local_active": true,
            "output_order": ["bt:11:22:33:44:55:66", "bt:AA:BB:CC:DD:EE:FF"],
            "active_peers": [],
            "peers": [{ "id": "p1", "name": "Кухня", "online": true, "active": false }]
        });
        let snap_bt_ordered = merge_outputs_snapshot(&house_bt_ordered, Some(&virt), Some(&state_off));
        let ordered_ids: Vec<&str> = snap_bt_ordered["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ordered_ids,
            vec!["station", "house:p1", "node:esp1", "bt:11:22:33:44:55:66", "bt:AA:BB:CC:DD:EE:FF"]
        );
    }
}
