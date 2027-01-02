//! Автономная настройка Wi-Fi без Алисы: SoftAP («YaJarvis-Setup») через nl80211,
//! встроенный DHCPv4, DNS, Captive Portal, 2-минутный watchdog при старте и откат конфига при ошибке.
//! Никогда не логирует пароли Wi-Fi (PSK) и не вызывает `/etc/init.d/S40wifi stop` (чтобы не выгружать драйвер).

use crate::{
    engine::Engine,
    led::Mode,
    mdns::MdnsResponder,
    sounds::WifiPrompt,
    wifi::{self, ScanEntry},
};
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{any, get, post},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
#[cfg(target_os = "linux")]
use std::net::SocketAddrV4;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::Command;
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};

pub const AP_SSID: &str = "YaJarvis-Setup";
pub const AP_IP: [u8; 4] = [192, 168, 4, 1];
pub const AP_IP_STR: &str = "192.168.4.1";
#[cfg(target_os = "linux")]
pub const AP_CIDR: &str = "192.168.4.1/24";
pub const AP_CHANNEL: u8 = 6;
#[cfg(target_os = "linux")]
pub const AP_FREQ_MHZ: u32 = 2437;
#[cfg(target_os = "linux")]
pub const AP_TIMEOUT: Duration = Duration::from_secs(600);
pub const BOOT_NO_WIFI_DELAY: Duration = Duration::from_secs(120);
const WIFI_WATCHDOG_POLL: Duration = Duration::from_secs(10);
const CONNECT_WAIT_TIMEOUT: Duration = Duration::from_secs(25);
#[cfg(target_os = "linux")]
const STA_WPA_PID: &str = "/var/run/wpa_supplicant.pid";
#[cfg(target_os = "linux")]
const STA_WPA_CTRL: &str = "/var/run/wpa_supplicant/wlan0";

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupPhase {
    Idle,
    Starting,
    ApActive,
    Connecting,
}

#[derive(Clone, Debug, Serialize)]
pub struct WifiSetupState {
    pub active: bool,
    pub phase: SetupPhase,
    pub ssid: String,
    pub error: Option<String>,
    pub networks_count: usize,
}

struct Inner {
    phase: SetupPhase,
    cached_scan: Vec<ScanEntry>,
    prev_wpa_conf: Option<String>,
    wpa_conf_path: Option<PathBuf>,
    last_error: Option<String>,
    cancel_tx: Option<watch::Sender<bool>>,
    tasks: Vec<JoinHandle<()>>,
    #[cfg(target_os = "linux")]
    generation: u64,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            phase: SetupPhase::Idle,
            cached_scan: Vec::new(),
            prev_wpa_conf: None,
            wpa_conf_path: None,
            last_error: None,
            cancel_tx: None,
            tasks: Vec::new(),
            #[cfg(target_os = "linux")]
            generation: 0,
        }
    }
}

// Only the internal AP timeout may wait for the interface operation lock.
#[cfg(target_os = "linux")]
async fn reserve_expired_ap<'a>(
    op_lock: &'a tokio::sync::Mutex<()>,
    inner: &Mutex<Inner>,
    generation: u64,
) -> Option<tokio::sync::MutexGuard<'a, ()>> {
    let guard = op_lock.lock().await;
    let still_same = {
        let st = inner.lock().unwrap();
        st.phase == SetupPhase::ApActive && st.generation == generation
    };
    still_same.then_some(guard)
}

fn resolve_wpa_path(inner: &Mutex<Inner>) -> PathBuf {
    if let Some(p) = inner.lock().unwrap().wpa_conf_path.clone() {
        return p;
    }
    let detected = wifi::detect_wpa_conf_path();
    let mut st = inner.lock().unwrap();
    st.wpa_conf_path.get_or_insert(detected).clone()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoWifiAction {
    Started,
    Waiting,
    ShouldAnnounce,
    AlreadyAnnounced,
}

#[derive(Default)]
struct NoWifiTracker {
    offline_since: Option<std::time::Instant>,
    announced: bool,
}

impl NoWifiTracker {
    fn reset(&mut self) {
        self.offline_since = None;
        self.announced = false;
    }

    fn was_offline(&self) -> bool {
        self.offline_since.is_some()
    }

    fn on_offline(&mut self, now: std::time::Instant, delay: Duration) -> NoWifiAction {
        let Some(since) = self.offline_since else {
            self.offline_since = Some(now);
            return NoWifiAction::Started;
        };
        if self.announced {
            return NoWifiAction::AlreadyAnnounced;
        }
        if now.saturating_duration_since(since) >= delay {
            NoWifiAction::ShouldAnnounce
        } else {
            NoWifiAction::Waiting
        }
    }

    fn mark_announced(&mut self) {
        self.announced = true;
    }
}

fn reserve_ap_active(op_lock:&Arc<tokio::sync::Mutex<()>>, phase:impl FnOnce()->SetupPhase)->Result<tokio::sync::OwnedMutexGuard<()>,String>{
    let guard=op_lock.clone().try_lock_owned().map_err(|_|"Уже выполняется операция Wi-Fi")?;
    if phase()!=SetupPhase::ApActive{return Err("Точка доступа уже не активна".into());}
    Ok(guard)
}

pub struct WifiSetupManager {
    engine: Arc<Engine>,
    mdns: Arc<MdnsResponder>,
    maintenance: crate::web::sale_prep::MaintenanceCtx,
    inner: Mutex<Inner>,
    op_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) wifi_manager: crate::wifi_manager::Manager,
}

impl WifiSetupManager {
    pub(crate) fn new(
        engine: Arc<Engine>,
        mdns: Arc<MdnsResponder>,
        maintenance: crate::web::sale_prep::MaintenanceCtx,
    ) -> Arc<Self> {
        Arc::new(Self {
            engine,
            mdns,
            maintenance,
            inner: Mutex::default(),
            op_lock: Arc::new(tokio::sync::Mutex::new(())),
            wifi_manager: crate::wifi_manager::Manager::default(),
        })
    }

    fn effective_panel_port(&self) -> u16 {
        match self.mdns.panel_port() {
            0 => 8080,
            p => p,
        }
    }

    pub fn is_active(&self) -> bool {
        self.inner.lock().unwrap().phase != SetupPhase::Idle
    }

    pub fn state(&self) -> WifiSetupState {
        let st = self.inner.lock().unwrap();
        WifiSetupState {
            active: st.phase != SetupPhase::Idle,
            phase: st.phase,
            ssid: AP_SSID.to_string(),
            error: st.last_error.clone(),
            networks_count: st.cached_scan.len(),
        }
    }

    pub fn portal_status(&self) -> Value {
        let password_required = self.maintenance.store.with(|s| !s.password_hash.is_empty());
        let st = self.inner.lock().unwrap();
        json!({
            "phase": st.phase,
            "networks": st.cached_scan,
            "error": st.last_error,
            "password_required": password_required,
            "panel_port": self.effective_panel_port(),
            "mdns_domain": self.mdns.active_domain(),
        })
    }

    /// Следит за подключением к Wi-Fi; если сети нет непрерывно 2 минуты — мигает жёлтым и подсказывает настройку.
    pub fn spawn_boot_watchdog(self: &Arc<Self>) {
        if !cfg!(target_os = "linux") {
            return;
        }
        let mgr = self.clone();
        self.engine.rt.spawn(async move {
            log::info!("wifi_ap: запущен контроль подключения Wi-Fi (подсказка через 2 минуты без сети)");
            let mut tracker = NoWifiTracker::default();
            tokio::time::sleep(Duration::from_secs(2)).await;
            loop {
                if mgr.is_active() {
                    tracker.reset();
                    tokio::time::sleep(WIFI_WATCHDOG_POLL).await;
                    continue;
                }
                let (ip, diag) = tokio::task::spawn_blocking(wifi::connected_sta_ipv4)
                    .await
                    .unwrap_or((None, "check-error".into()));
                if let Some(ip) = ip {
                    if tracker.was_offline() {
                        log::info!("wifi_ap: подключение к Wi-Fi восстановлено ({ip})");
                    }
                    tracker.reset();
                } else {
                    match tracker.on_offline(std::time::Instant::now(), BOOT_NO_WIFI_DELAY) {
                        NoWifiAction::Started => {
                            log::info!(
                                "wifi_ap: нет подключения к Wi-Fi ({diag}) — жду {} с перед голосовой подсказкой",
                                BOOT_NO_WIFI_DELAY.as_secs()
                            );
                        }
                        NoWifiAction::ShouldAnnounce => {
                            if mgr.is_active() {
                                tracker.reset();
                            } else if !mgr.engine.talking() && !mgr.engine.timers.is_ringing() {
                                tracker.mark_announced();
                                log::warn!(
                                    "wifi_ap: нет подключения к Wi-Fi уже 2 минуты ({diag}) — озвучиваю подсказку"
                                );
                                let eng = mgr.engine.clone();
                                eng.leds.show(Mode::Bluetooth, "#f59e0b", 65, Duration::from_secs(8));
                                let _ = tokio::task::spawn_blocking(move || {
                                    eng.play_wifi_prompt(WifiPrompt::NoConn);
                                })
                                .await;
                            }
                        }
                        NoWifiAction::Waiting | NoWifiAction::AlreadyAnnounced => {}
                    }
                }
                tokio::time::sleep(WIFI_WATCHDOG_POLL).await;
            }
        });
    }

    #[cfg(unix)]
    pub async fn toggle_from_button(self: &Arc<Self>) {
        let phase = self.inner.lock().unwrap().phase;
        match phase {
            SetupPhase::Idle => {
                if let Err(e) = self.start_ap(true).await {
                    log::warn!("wifi_ap: не удалось включить точку доступа по кнопке: {e}");
                    self.engine.leds.flash_error();
                }
            }
            SetupPhase::ApActive => {
                if let Err(e) = self.stop_ap().await {
                    log::warn!("wifi_ap: не удалось выключить точку доступа по кнопке: {e}");
                }
            }
            SetupPhase::Starting | SetupPhase::Connecting => {}
        }
    }

    pub(crate) fn reserve_wifi(&self) -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
        let guard = self.op_lock.clone().try_lock_owned().map_err(|_| "Уже выполняется операция Wi-Fi")?;
        if self.is_active() { return Err("Сначала завершите настройку Wi-Fi".into()); }
        Ok(guard)
    }

    pub(crate) async fn select_saved(self: &Arc<Self>, id:u32, revision:String) -> Result<crate::wifi_manager::Operation,String> {
        let guard=self.reserve_wifi()?;
        let original=tokio::task::spawn_blocking(crate::wifi_manager::snapshot).await.map_err(|_|"Не удалось прочитать Wi-Fi")??;
        let op=self.wifi_manager.begin(&original,&revision,id)?;
        if op.phase==crate::wifi_manager::Phase::Connecting {
            let mgr=self.clone();
            tokio::task::spawn_blocking(move || {
                let _guard=guard;
                mgr.wifi_manager.run(original,id,|_ip| mgr.mdns.notify_network_change());
            });
        }
        Ok(op)
    }

    pub(crate) async fn add_saved(self:&Arc<Self>, request:crate::wifi_manager::AddRequest)->Result<crate::wifi_manager::Operation,String>{
        let guard=self.reserve_wifi()?;
        let original = tokio::task::spawn_blocking(|| -> Result<_, String> {
            let original = crate::wifi_manager::snapshot()?;
            if !crate::wifi_manager::add_supported(&original) {
                return Err("Добавление через панель недоступно; используйте YaJarvis-Setup".into());
            }
            Ok(original)
        })
        .await
        .map_err(|_| "Не удалось прочитать Wi-Fi")??;
        let op=self.wifi_manager.begin_add(&original,&request)?;
        let mgr=self.clone();
        tokio::task::spawn_blocking(move || {let _guard=guard;mgr.wifi_manager.run_add(original,request,|_ip|mgr.mdns.notify_network_change());});
        Ok(op)
    }

    pub(crate) fn start_ap_from_panel(self:&Arc<Self>)->Result<(),String> {
        let guard=self.reserve_wifi()?;
        let mgr=self.clone();
        tokio::spawn(async move {
            let _guard=guard;
            tokio::time::sleep(Duration::from_millis(350)).await;
            if let Err(e)=mgr.start_ap_locked(true).await {
                log::warn!("wifi_ap: не удалось запустить точку доступа из панели: {e}");
                mgr.engine.leds.flash_error();
            }
        });
        Ok(())
    }

    pub async fn start_ap(self: &Arc<Self>, play_prompt: bool) -> Result<(), String> {
        let _guard = self.reserve_wifi()?;
        self.start_ap_locked(play_prompt).await
    }

    async fn start_ap_locked(self: &Arc<Self>, play_prompt: bool) -> Result<(), String> {
        crate::led::station_event("configure");
        #[cfg(not(target_os = "linux"))]
        {
            let _ = play_prompt;
            Err("Точка доступа Wi-Fi доступна только на колонке".into())
        }
        #[cfg(target_os = "linux")]
        {
            self.teardown_servers().await;
            let wpa_path = resolve_wpa_path(&self.inner);
            let generation = {
                let mut st = self.inner.lock().unwrap();
                st.phase = SetupPhase::Starting;
                st.generation = st.generation.wrapping_add(1);
                if st.prev_wpa_conf.is_none() {
                    st.prev_wpa_conf = std::fs::read_to_string(&wpa_path).ok();
                }
                if play_prompt {
                    st.last_error = None;
                }
                st.generation
            };

            // Предварительное сканирование в режиме STA (в AP-режиме sprdwl_ng может не отдавать скан).
            let mut scan = match tokio::task::spawn_blocking(wifi::scan).await {
                Ok(Ok(list)) => {
                    log::info!("wifi_ap: предскан wpa_cli нашёл сетей: {}", list.len());
                    list
                }
                Ok(Err(e)) => {
                    log::warn!("wifi_ap: предскан wpa_cli не удался: {e}");
                    Vec::new()
                }
                Err(e) => {
                    log::warn!("wifi_ap: ошибка задачи предскана wpa_cli: {e}");
                    Vec::new()
                }
            };
            if scan.is_empty() {
                match tokio::task::spawn_blocking(nl80211::scan_sta_fallback).await {
                    Ok(Ok(list)) => {
                        log::info!("wifi_ap: nl80211 предскан нашёл сетей: {}", list.len());
                        scan = list;
                    }
                    Ok(Err(e)) => log::warn!("wifi_ap: nl80211 предскан не удался: {e}"),
                    Err(e) => log::warn!("wifi_ap: ошибка задачи nl80211 предскана: {e}"),
                }
            }
            let cached_len = {
                let mut st = self.inner.lock().unwrap();
                if !scan.is_empty() {
                    st.cached_scan = scan;
                }
                st.cached_scan.len()
            };

            self.mdns.set_ap_active(true);
            if let Err(e) = tokio::task::spawn_blocking(|| {
                stop_sta_daemons();
                bring_up_ap()
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r)
            {
                log::warn!("wifi_ap: ошибка запуска SoftAP: {e}; возвращаю STA");
                let err_wpa = wpa_path.clone();
                let _ = tokio::task::spawn_blocking(move || restore_sta(&err_wpa)).await;
                self.mdns.set_ap_active(false);
                self.inner.lock().unwrap().phase = SetupPhase::Idle;
                return Err(e);
            }

            let (cancel_tx, cancel_rx) = watch::channel(false);
            match self.spawn_ap_servers(cancel_rx).await {
                Ok(handles) => {
                    let mut st = self.inner.lock().unwrap();
                    st.phase = SetupPhase::ApActive;
                    st.cancel_tx = Some(cancel_tx);
                    st.tasks = handles;
                }
                Err(e) => {
                    let _ = cancel_tx.send(true);
                    let err_wpa = wpa_path;
                    let _ = tokio::task::spawn_blocking(move || restore_sta(&err_wpa)).await;
                    self.mdns.set_ap_active(false);
                    self.inner.lock().unwrap().phase = SetupPhase::Idle;
                    return Err(e);
                }
            }

            log::info!("wifi_ap: точка доступа «{AP_SSID}» поднята на {AP_IP_STR} (сетей в списке: {cached_len})");
            self.engine.leds.show(Mode::Bluetooth, "#f59e0b", 65, AP_TIMEOUT);

            if play_prompt {
                let eng = self.engine.clone();
                let _ = tokio::task::spawn_blocking(move || eng.play_wifi_prompt(WifiPrompt::ApReady)).await;
            }

            let mgr = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(AP_TIMEOUT).await;
                let Some(_guard) = reserve_expired_ap(&mgr.op_lock, &mgr.inner, generation).await else {
                    return;
                };
                log::info!("wifi_ap: таймаут 10 минут — возвращаюсь в обычный Wi-Fi");
                if let Err(e) = mgr.stop_ap_locked().await {
                    log::warn!("wifi_ap: не удалось отключить точку доступа по таймауту: {e}");
                }
            });

            Ok(())
        }
    }

    pub async fn stop_ap(self: &Arc<Self>) -> Result<(), String> {
        let _guard = self.op_lock.try_lock().map_err(|_| "Уже выполняется операция Wi-Fi")?;
        if !self.is_active() { return Ok(()); }
        self.stop_ap_locked().await
    }

    async fn stop_ap_locked(self:&Arc<Self>)->Result<(),String>{
        self.teardown_servers().await;
        #[cfg(target_os = "linux")]
        {
            let wpa_path = resolve_wpa_path(&self.inner);
            tokio::task::spawn_blocking(move || restore_sta(&wpa_path))
                .await
                .map_err(|e| e.to_string())?;
        }
        {
            let mut st = self.inner.lock().unwrap();
            st.phase = SetupPhase::Idle;
            st.prev_wpa_conf = None;
            st.last_error = None;
        }
        self.mdns.set_ap_active(false);
        self.mdns.notify_network_change();
        self.engine.leds.set(Mode::Off);
        log::info!("wifi_ap: точка доступа отключена, восстановлен обычный Wi-Fi");
        Ok(())
    }

    pub async fn stop_servers_for_reboot(&self) {
        let _guard = self.op_lock.lock().await;
        self.teardown_servers().await;
        {
            let mut st = self.inner.lock().unwrap();
            st.phase = SetupPhase::Idle;
            st.prev_wpa_conf = None;
            st.last_error = None;
        }
        self.mdns.set_ap_active(false);
    }

    async fn teardown_servers(&self) {
        let (tx, tasks) = {
            let mut st = self.inner.lock().unwrap();
            (st.cancel_tx.take(), std::mem::take(&mut st.tasks))
        };
        if let Some(tx) = tx {
            let _ = tx.send(true);
        }
        for mut h in tasks {
            let _ = tokio::time::timeout(Duration::from_millis(800), &mut h).await;
            h.abort();
        }
    }

    #[cfg(target_os = "linux")]
    async fn spawn_ap_servers(self: &Arc<Self>, cancel: watch::Receiver<bool>) -> Result<Vec<JoinHandle<()>>, String> {
        let dhcp_sock = bind_dhcp_socket().await?;
        let dns_sock = bind_dns_socket().await?;
        let http_listener = TcpListener::bind(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(AP_IP), 80)))
            .await
            .map_err(|e| format!("HTTP порт 80: {e}"))?;

        let h_dhcp = tokio::spawn(run_dhcp_server(dhcp_sock, cancel.clone()));
        let h_dns = tokio::spawn(run_dns_server(dns_sock, cancel.clone()));
        let router = portal_router(self.clone(), false);
        let mut h_http_cancel = cancel;
        let h_http = tokio::spawn(async move {
            let svc = router.into_make_service_with_connect_info::<SocketAddr>();
            if let Err(e) = axum::serve(http_listener, svc)
                .with_graceful_shutdown(async move {
                    while !*h_http_cancel.borrow() {
                        if h_http_cancel.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await
            {
                log::warn!("wifi_ap: HTTP сервер завершился: {e}");
            }
        });
        Ok(vec![h_dhcp, h_dns, h_http])
    }

    async fn apply_credentials(self: &Arc<Self>, ssid: String, psk: String, forget_old: bool, _guard:tokio::sync::OwnedMutexGuard<()>) {
        // Небольшая пауза, чтобы HTTP-ответ успел дойти до телефона до смены режима wlan0
        tokio::time::sleep(Duration::from_millis(600)).await;

        let backup = {
            let mut st = self.inner.lock().unwrap();
            st.phase = SetupPhase::Connecting;
            st.last_error = None;
            st.prev_wpa_conf.clone().unwrap_or_default()
        };

        self.engine.leds.show(Mode::Thinking, "#f59e0b", 65, CONNECT_WAIT_TIMEOUT + Duration::from_secs(5));
        {
            let eng = self.engine.clone();
            let _ = tokio::task::spawn_blocking(move || eng.play_wifi_prompt(WifiPrompt::Connecting)).await;
        }

        let merged = match wifi::merge_wpa_supplicant_conf(&backup, &ssid, &psk, forget_old) {
            Ok(c) => c,
            Err(e) => {
                self.inner.lock().unwrap().last_error = Some(e);
                self.engine.leds.flash_error();
                let _ = self.start_ap_locked(false).await;
                let eng = self.engine.clone();
                let _ = tokio::task::spawn_blocking(move || eng.play_wifi_prompt(WifiPrompt::Fail)).await;
                return;
            }
        };

        self.teardown_servers().await;
        self.mdns.set_ap_active(false);

        let wpa_path = resolve_wpa_path(&self.inner);
        log::info!("wifi_ap: применяю новую сеть «{ssid}» (forget_old={forget_old})");
        let write_path = wpa_path.clone();
        let switch_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
            wifi::write_wpa_supplicant_conf(&write_path, &merged)?;
            #[cfg(target_os = "linux")]
            restore_sta(&write_path);
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);

        let mut connected_ip: Option<Ipv4Addr> = None;
        let mut connected = false;
        let mut associated = false;
        let mut other_network = false;
        if switch_res.is_ok() {
            let deadline = tokio::time::Instant::now() + CONNECT_WAIT_TIMEOUT;
            while tokio::time::Instant::now() < deadline {
                let target = ssid.clone();
                let (matched, other, maybe_ip) = tokio::task::spawn_blocking(move || {
                    let st = wifi::status();
                    let other = st.connected && !st.ssid.is_empty() && st.ssid != target;
                    if !st.connected || other { return (false, other, None); }
                    let addr = wifi::has_ipv4_on_wlan0().as_deref().and_then(parse_usable_sta_ipv4)
                        .or_else(|| parse_usable_sta_ipv4(st.ip.trim()));
                    (true, false, addr)
                }).await.unwrap_or_default();
                associated |= matched;
                other_network |= other;
                if let Some(ip) = maybe_ip {
                    connected_ip = Some(ip);
                    connected = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }

        if connected {
            let panel_port = self.effective_panel_port();
            if let Some(ip) = connected_ip {
                log::info!("wifi_ap: успешно подключено к «{ssid}», IP {ip}:{panel_port}");
            } else {
                log::info!("wifi_ap: успешно подключено к «{ssid}»");
            }
            {
                let mut st = self.inner.lock().unwrap();
                st.phase = SetupPhase::Idle;
                st.prev_wpa_conf = None;
                st.last_error = None;
            }
            self.mdns.notify_network_change();
            self.engine.leds.show(Mode::Bluetooth, "#22c55e", 70, Duration::from_secs(4));
            let eng = self.engine.clone();
            let _ = tokio::task::spawn_blocking(move || eng.play_wifi_connected(connected_ip, panel_port)).await;
        } else {
            log::warn!("wifi_ap: не удалось подключиться к «{ssid}», откатываю wpa_supplicant.conf и возвращаю точку настройки");
            let restore_conf = backup;
            let rollback_path = wpa_path;
            let restored = tokio::task::spawn_blocking(move || {
                restore_conf.is_empty() ||
                    wifi::write_wpa_supplicant_conf(&rollback_path, &restore_conf).is_ok()
            }).await.unwrap_or(false);
            self.inner.lock().unwrap().last_error = Some(connection_failure(
                switch_res.is_ok(), associated, other_network, restored).into());
            self.engine.leds.flash_error();
            let _ = self.start_ap_locked(false).await;
            let eng = self.engine.clone();
            let _ = tokio::task::spawn_blocking(move || eng.play_wifi_prompt(WifiPrompt::Fail)).await;
        }
    }
}

// ============================================================================
// Pure-Rust IEEE 802.11 Beacon & Linux nl80211 SoftAP control
// ============================================================================

pub fn build_beacon(mac: [u8; 6], ssid: &str, channel: u8) -> (Vec<u8>, Vec<u8>) {
    let ssid_bytes = ssid.as_bytes();
    let ssid_len = ssid_bytes.len().min(32);

    let mut head = Vec::with_capacity(64 + ssid_len);
    head.extend_from_slice(&[0x80, 0x00]); // Frame Control: Beacon
    head.extend_from_slice(&[0x00, 0x00]); // Duration
    head.extend_from_slice(&[0xff; 6]); // DA: broadcast
    head.extend_from_slice(&mac); // SA
    head.extend_from_slice(&mac); // BSSID
    head.extend_from_slice(&[0x00, 0x00]); // Sequence control
    head.extend_from_slice(&[0x00; 8]); // Timestamp
    head.extend_from_slice(&100u16.to_le_bytes()); // Beacon interval (TU)
    head.extend_from_slice(&0x0401u16.to_le_bytes()); // Capability: ESS + short slot, Open
    head.push(0x00); // IE 0: SSID
    head.push(ssid_len as u8);
    head.extend_from_slice(&ssid_bytes[..ssid_len]);
    // IE 1: Supported Rates (1, 2, 5.5, 11 basic; 6, 9, 12, 18)
    head.extend_from_slice(&[0x01, 0x08, 0x82, 0x84, 0x8b, 0x96, 0x0c, 0x12, 0x18, 0x24]);
    // IE 3: DS Parameter Set (channel)
    head.extend_from_slice(&[0x03, 0x01, channel]);

    // Tail (placed after kernel-inserted TIM IE 5)
    let tail = vec![
        0x2a, 0x01, 0x00, // IE 42: ERP Information
        0x32, 0x04, 0x30, 0x48, 0x60, 0x6c, // IE 50: Extended Supported Rates (24, 36, 48, 54)
    ];
    (head, tail)
}

const NL80211_ATTR_BSS: u16 = 47;
const NLA_TYPE_MASK: u16 = 0x3fff;
const BSS_FREQUENCY: u16 = 2;
const BSS_CAPABILITY: u16 = 5;
const BSS_INFORMATION_ELEMENTS: u16 = 6;
const BSS_SIGNAL_MBM: u16 = 7;
const BSS_BEACON_IES: u16 = 11;
const CAPABILITY_PRIVACY: u16 = 0x0010;

fn iter_nlas(buf: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut off = 0usize;
    std::iter::from_fn(move || {
        if off + 4 > buf.len() {
            return None;
        }
        let alen = u16::from_ne_bytes([buf[off], buf[off + 1]]) as usize;
        let atype = u16::from_ne_bytes([buf[off + 2], buf[off + 3]]) & NLA_TYPE_MASK;
        if alen < 4 || off + alen > buf.len() {
            off = buf.len();
            return None;
        }
        let payload = &buf[off + 4..off + alen];
        let step = (alen + 3) & !3;
        off += step.max(4);
        Some((atype, payload))
    })
}

fn parse_bss_ies(ies: &[u8]) -> (Option<String>, bool) {
    let mut pos = 0usize;
    let mut ssid: Option<String> = None;
    let mut secured = false;
    while pos + 2 <= ies.len() {
        let id = ies[pos];
        let len = ies[pos + 1] as usize;
        pos += 2;
        let Some(data) = ies.get(pos..pos + len) else {
            break;
        };
        pos += len;
        match id {
            0 => {
                if !data.is_empty() && !data.iter().all(|&b| b == 0) {
                    let raw = String::from_utf8_lossy(data);
                    let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        ssid = Some(clean);
                    }
                }
            }
            48 => secured = true,
            221 if data.starts_with(&[0x00, 0x50, 0xf2, 0x01]) => secured = true,
            _ => {}
        }
    }
    (ssid, secured)
}

pub fn parse_nl80211_bss(attrs: &[u8]) -> Option<ScanEntry> {
    let bss_buf = iter_nlas(attrs).find_map(|(t, p)| (t == NL80211_ATTR_BSS).then_some(p))?;
    let mut freq = 0u32;
    let mut signal = -100i32;
    let mut cap_privacy = false;
    let mut ie_secured = false;
    let mut ssid: Option<String> = None;
    let mut beacon_ssid: Option<String> = None;

    for (t, p) in iter_nlas(bss_buf) {
        match t {
            BSS_FREQUENCY if p.len() >= 4 => {
                freq = u32::from_ne_bytes([p[0], p[1], p[2], p[3]]);
            }
            BSS_CAPABILITY if p.len() >= 2 => {
                let cap = u16::from_ne_bytes([p[0], p[1]]);
                cap_privacy = (cap & CAPABILITY_PRIVACY) != 0;
            }
            BSS_SIGNAL_MBM if p.len() >= 4 => {
                let mbm = i32::from_ne_bytes([p[0], p[1], p[2], p[3]]);
                signal = mbm / 100;
            }
            BSS_INFORMATION_ELEMENTS => {
                let (s, sec) = parse_bss_ies(p);
                if s.is_some() && ssid.is_none() {
                    ssid = s;
                }
                ie_secured |= sec;
            }
            BSS_BEACON_IES => {
                let (s, sec) = parse_bss_ies(p);
                if s.is_some() && beacon_ssid.is_none() {
                    beacon_ssid = s;
                }
                ie_secured |= sec;
            }
            _ => {}
        }
    }

    let ssid = ssid.or(beacon_ssid)?;
    Some(ScanEntry {
        ssid,
        signal,
        secured: ie_secured || cap_privacy,
        freq,
    })
}

pub fn merge_scan_entries(entries: Vec<ScanEntry>) -> Vec<ScanEntry> {
    let mut by_ssid: std::collections::BTreeMap<String, ScanEntry> = std::collections::BTreeMap::new();
    for entry in entries {
        if entry.ssid.is_empty() {
            continue;
        }
        by_ssid
            .entry(entry.ssid.clone())
            .and_modify(|cur| {
                if entry.signal > cur.signal {
                    cur.signal = entry.signal;
                    cur.secured = entry.secured;
                    cur.freq = entry.freq;
                }
            })
            .or_insert(entry);
    }
    let mut out: Vec<ScanEntry> = by_ssid.into_values().collect();
    out.sort_by(|a, b| b.signal.cmp(&a.signal));
    out
}

#[cfg(target_os = "linux")]
mod nl80211 {
    use super::*;
    use std::ffi::CString;

    const NETLINK_GENERIC: libc::c_int = 16;
    const NLM_F_REQUEST: u16 = 1;
    const NLM_F_ACK: u16 = 4;
    const NLM_F_DUMP: u16 = 0x300;
    const NLMSG_ERROR: u16 = 2;
    const NLMSG_DONE: u16 = 3;

    const GENL_ID_CTRL: u16 = 16;
    const CTRL_CMD_GETFAMILY: u8 = 3;
    const CTRL_ATTR_FAMILY_ID: u16 = 1;
    const CTRL_ATTR_FAMILY_NAME: u16 = 2;

    const NL80211_CMD_SET_INTERFACE: u8 = 6;
    const NL80211_CMD_START_AP: u8 = 15;
    const NL80211_CMD_STOP_AP: u8 = 16;
    const NL80211_CMD_GET_SCAN: u8 = 32;
    const NL80211_CMD_TRIGGER_SCAN: u8 = 33;

    const ATTR_IFINDEX: u16 = 3;
    const ATTR_IFTYPE: u16 = 5;
    const ATTR_BEACON_INTERVAL: u16 = 12;
    const ATTR_DTIM_PERIOD: u16 = 13;
    const ATTR_BEACON_HEAD: u16 = 14;
    const ATTR_BEACON_TAIL: u16 = 15;
    const ATTR_WIPHY_FREQ: u16 = 38;
    const ATTR_SSID: u16 = 52;
    const ATTR_AUTH_TYPE: u16 = 53;
    const ATTR_HIDDEN_SSID: u16 = 126;
    const ATTR_SCAN_FLAGS: u16 = 158;
    const ATTR_CHANNEL_WIDTH: u16 = 159;
    const ATTR_CENTER_FREQ1: u16 = 160;
    const NL80211_SCAN_FLAG_AP: u32 = 1 << 2;

    pub const IFTYPE_STATION: u32 = 2;
    pub const IFTYPE_AP: u32 = 3;
    const CHAN_WIDTH_20_NOHT: u32 = 0;
    const HIDDEN_NOT_IN_USE: u32 = 0;
    const AUTHTYPE_OPEN: u32 = 0;

    struct NlSock(libc::c_int);

    impl NlSock {
        fn open() -> Result<Self, String> {
            let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, NETLINK_GENERIC) };
            if fd < 0 {
                return Err(format!("socket(AF_NETLINK): {}", std::io::Error::last_os_error()));
            }
            let tv = libc::timeval { tv_sec: 3, tv_usec: 0 };
            unsafe {
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_RCVTIMEO,
                    (&tv as *const libc::timeval).cast(),
                    std::mem::size_of::<libc::timeval>() as libc::socklen_t,
                );
            }
            let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
            addr.nl_family = libc::AF_NETLINK as _;
            let rc = unsafe {
                libc::bind(
                    fd,
                    (&addr as *const libc::sockaddr_nl).cast(),
                    std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
                )
            };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                unsafe { libc::close(fd) };
                return Err(format!("bind(AF_NETLINK): {err}"));
            }
            Ok(Self(fd))
        }

        fn request(&self, msg_type: u16, flags: u16, cmd: u8, attrs: &[u8]) -> Result<Vec<u8>, String> {
            let total_len = 16 + 4 + attrs.len();
            let mut pkt = Vec::with_capacity(total_len);
            pkt.extend_from_slice(&(total_len as u32).to_ne_bytes());
            pkt.extend_from_slice(&msg_type.to_ne_bytes());
            pkt.extend_from_slice(&flags.to_ne_bytes());
            pkt.extend_from_slice(&1u32.to_ne_bytes()); // seq
            pkt.extend_from_slice(&0u32.to_ne_bytes()); // pid
            pkt.push(cmd);
            pkt.push(0); // version
            pkt.extend_from_slice(&0u16.to_ne_bytes());
            pkt.extend_from_slice(attrs);

            let rc = unsafe { libc::send(self.0, pkt.as_ptr().cast(), pkt.len(), 0) };
            if rc < 0 {
                return Err(format!("netlink send: {}", std::io::Error::last_os_error()));
            }
            let mut buf = vec![0u8; 4096];
            let n = unsafe { libc::recv(self.0, buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 20 {
                return Err(format!("netlink recv ({n}): {}", std::io::Error::last_os_error()));
            }
            buf.truncate(n as usize);
            let rtype = u16::from_ne_bytes([buf[4], buf[5]]);
            if rtype == NLMSG_ERROR {
                let code = i32::from_ne_bytes([buf[16], buf[17], buf[18], buf[19]]);
                if code != 0 {
                    return Err(format!("netlink errno {}: {}", -code, std::io::Error::from_raw_os_error(-code)));
                }
            }
            Ok(buf)
        }

        fn dump(&self, msg_type: u16, cmd: u8, attrs: &[u8]) -> Result<Vec<Vec<u8>>, String> {
            let total_len = 16 + 4 + attrs.len();
            let mut pkt = Vec::with_capacity(total_len);
            pkt.extend_from_slice(&(total_len as u32).to_ne_bytes());
            pkt.extend_from_slice(&msg_type.to_ne_bytes());
            pkt.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
            pkt.extend_from_slice(&2u32.to_ne_bytes());
            pkt.extend_from_slice(&0u32.to_ne_bytes());
            pkt.push(cmd);
            pkt.push(0);
            pkt.extend_from_slice(&0u16.to_ne_bytes());
            pkt.extend_from_slice(attrs);

            let rc = unsafe { libc::send(self.0, pkt.as_ptr().cast(), pkt.len(), 0) };
            if rc < 0 {
                return Err(format!("netlink dump send: {}", std::io::Error::last_os_error()));
            }
            let mut out = Vec::new();
            let mut buf = vec![0u8; 16384];
            for _ in 0..256 {
                let n = unsafe { libc::recv(self.0, buf.as_mut_ptr().cast(), buf.len(), 0) };
                if n <= 0 {
                    return Err(format!("netlink dump recv ({n}): {}", std::io::Error::last_os_error()));
                }
                let n = n as usize;
                let mut off = 0usize;
                while off + 16 <= n {
                    let nl_len = u32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]) as usize;
                    let nl_type = u16::from_ne_bytes([buf[off + 4], buf[off + 5]]);
                    if nl_len < 16 || off + nl_len > n {
                        break;
                    }
                    if nl_type == NLMSG_DONE {
                        return Ok(out);
                    }
                    if nl_type == NLMSG_ERROR {
                        if nl_len >= 20 {
                            let code = i32::from_ne_bytes([buf[off + 16], buf[off + 17], buf[off + 18], buf[off + 19]]);
                            if code != 0 {
                                return Err(format!("netlink errno {}: {}", -code, std::io::Error::from_raw_os_error(-code)));
                            }
                        }
                        return Ok(out);
                    }
                    if nl_len >= 20 {
                        out.push(buf[off + 20..off + nl_len].to_vec());
                        if out.len() >= 256 {
                            return Ok(out);
                        }
                    }
                    let step = (nl_len + 3) & !3;
                    off += step.max(16);
                }
            }
            Ok(out)
        }
    }

    impl Drop for NlSock {
        fn drop(&mut self) {
            unsafe { libc::close(self.0) };
        }
    }

    fn push_nla(out: &mut Vec<u8>, nla_type: u16, payload: &[u8]) {
        let len = 4 + payload.len();
        out.extend_from_slice(&(len as u16).to_ne_bytes());
        out.extend_from_slice(&nla_type.to_ne_bytes());
        out.extend_from_slice(payload);
        let pad = (4 - (len % 4)) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    }

    fn push_u32(out: &mut Vec<u8>, nla_type: u16, v: u32) {
        push_nla(out, nla_type, &v.to_ne_bytes());
    }

    fn resolve_family_id(sock: &NlSock) -> Result<u16, String> {
        let mut attrs = Vec::new();
        push_nla(&mut attrs, CTRL_ATTR_FAMILY_NAME, b"nl80211\0");
        let resp = sock.request(GENL_ID_CTRL, NLM_F_REQUEST, CTRL_CMD_GETFAMILY, &attrs)?;
        let mut off = 20usize;
        while off + 4 <= resp.len() {
            let alen = u16::from_ne_bytes([resp[off], resp[off + 1]]) as usize;
            let atype = u16::from_ne_bytes([resp[off + 2], resp[off + 3]]);
            if alen < 4 || off + alen > resp.len() {
                break;
            }
            if atype == CTRL_ATTR_FAMILY_ID && alen >= 6 {
                return Ok(u16::from_ne_bytes([resp[off + 4], resp[off + 5]]));
            }
            let step = (alen + 3) & !3;
            off += step.max(4);
        }
        Err("семейство nl80211 не найдено".into())
    }

    pub fn wlan0_ifindex() -> Result<u32, String> {
        let name = CString::new("wlan0").unwrap();
        let idx = unsafe { libc::if_nametoindex(name.as_ptr()) };
        if idx == 0 {
            return Err("интерфейс wlan0 не найден".into());
        }
        Ok(idx)
    }

    pub fn wlan0_mac() -> Result<[u8; 6], String> {
        let raw = std::fs::read_to_string("/sys/class/net/wlan0/address")
            .map_err(|e| format!("чтение MAC wlan0: {e}"))?;
        let mut mac = [0u8; 6];
        let parts: Vec<&str> = raw.trim().split(':').collect();
        if parts.len() != 6 {
            return Err(format!("некорректный MAC wlan0: {}", raw.trim()));
        }
        for (i, p) in parts.iter().enumerate() {
            mac[i] = u8::from_str_radix(p, 16).map_err(|_| format!("некорректный MAC wlan0: {}", raw.trim()))?;
        }
        Ok(mac)
    }

    pub fn set_iftype(ifindex: u32, iftype: u32) -> Result<(), String> {
        let sock = NlSock::open()?;
        let fam = resolve_family_id(&sock)?;
        let mut attrs = Vec::new();
        push_u32(&mut attrs, ATTR_IFINDEX, ifindex);
        push_u32(&mut attrs, ATTR_IFTYPE, iftype);
        sock.request(fam, NLM_F_REQUEST | NLM_F_ACK, NL80211_CMD_SET_INTERFACE, &attrs)?;
        Ok(())
    }

    pub fn start_ap(ifindex: u32, mac: [u8; 6], ssid: &str, channel: u8, freq_mhz: u32) -> Result<(), String> {
        let sock = NlSock::open()?;
        let fam = resolve_family_id(&sock)?;
        let (head, tail) = build_beacon(mac, ssid, channel);
        let mut attrs = Vec::new();
        push_u32(&mut attrs, ATTR_IFINDEX, ifindex);
        push_u32(&mut attrs, ATTR_BEACON_INTERVAL, 100);
        push_u32(&mut attrs, ATTR_DTIM_PERIOD, 2);
        push_nla(&mut attrs, ATTR_BEACON_HEAD, &head);
        push_nla(&mut attrs, ATTR_BEACON_TAIL, &tail);
        push_nla(&mut attrs, ATTR_SSID, ssid.as_bytes());
        push_u32(&mut attrs, ATTR_HIDDEN_SSID, HIDDEN_NOT_IN_USE);
        push_u32(&mut attrs, ATTR_AUTH_TYPE, AUTHTYPE_OPEN);
        push_u32(&mut attrs, ATTR_WIPHY_FREQ, freq_mhz);
        push_u32(&mut attrs, ATTR_CHANNEL_WIDTH, CHAN_WIDTH_20_NOHT);
        push_u32(&mut attrs, ATTR_CENTER_FREQ1, freq_mhz);
        sock.request(fam, NLM_F_REQUEST | NLM_F_ACK, NL80211_CMD_START_AP, &attrs)?;
        Ok(())
    }

    pub fn stop_ap(ifindex: u32) -> Result<(), String> {
        let sock = NlSock::open()?;
        let fam = resolve_family_id(&sock)?;
        let mut attrs = Vec::new();
        push_u32(&mut attrs, ATTR_IFINDEX, ifindex);
        sock.request(fam, NLM_F_REQUEST | NLM_F_ACK, NL80211_CMD_STOP_AP, &attrs)?;
        Ok(())
    }

    pub fn dump_scan(ifindex: u32) -> Result<Vec<ScanEntry>, String> {
        let sock = NlSock::open()?;
        let fam = resolve_family_id(&sock)?;
        let mut attrs = Vec::new();
        push_u32(&mut attrs, ATTR_IFINDEX, ifindex);
        let msgs = sock.dump(fam, NL80211_CMD_GET_SCAN, &attrs)?;
        let entries: Vec<ScanEntry> = msgs.iter().filter_map(|m| parse_nl80211_bss(m)).collect();
        Ok(merge_scan_entries(entries))
    }

    pub fn trigger_scan(ifindex: u32, ap_mode: bool) -> Result<(), String> {
        let sock = NlSock::open()?;
        let fam = resolve_family_id(&sock)?;
        let mut attrs = Vec::new();
        push_u32(&mut attrs, ATTR_IFINDEX, ifindex);
        if ap_mode {
            push_u32(&mut attrs, ATTR_SCAN_FLAGS, NL80211_SCAN_FLAG_AP);
        }
        sock.request(fam, NLM_F_REQUEST | NLM_F_ACK, NL80211_CMD_TRIGGER_SCAN, &attrs)?;
        Ok(())
    }

    pub fn scan_sta_fallback() -> Result<Vec<ScanEntry>, String> {
        let ifindex = wlan0_ifindex()?;
        let _ = Command::new("/sbin/ip").args(["link", "set", "wlan0", "up"]).status();
        match trigger_scan(ifindex, false) {
            Ok(()) => {}
            Err(e) if e.contains("errno 16") || e.contains("errno 114") => {}
            Err(e) => return Err(e),
        }
        std::thread::sleep(Duration::from_millis(3800));
        dump_scan(ifindex)
    }

    pub fn rescan_in_ap() -> Result<(Vec<ScanEntry>, bool), String> {
        let ifindex = wlan0_ifindex()?;
        let triggered = match trigger_scan(ifindex, true) {
            Ok(()) => true,
            Err(e) if e.contains("errno 16") || e.contains("errno 114") => true,
            Err(_) => false,
        };
        if triggered {
            std::thread::sleep(Duration::from_millis(3200));
        }
        let list = dump_scan(ifindex)?;
        Ok((list, triggered))
    }
}

#[cfg(target_os = "linux")]
fn run_cmd_ok(prog: &str, args: &[&str]) -> Result<(), String> {
    let out = Command::new(prog)
        .args(args)
        .output()
        .map_err(|e| format!("{prog}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{prog} {}: {}", args.join(" "), err.trim()));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn stop_sta_daemons() {
    let _ = Command::new("/etc/init.d/S41dhcpcd").arg("stop").status();
    let _ = Command::new("/sbin/start-stop-daemon")
        .args(["-K", "-x", "/usr/sbin/wpa_supplicant", "-p", STA_WPA_PID, "-o"])
        .status();
    std::thread::sleep(Duration::from_millis(250));
    let _ = Command::new("killall").args(["-9", "wpa_supplicant"]).status();
    let _ = std::fs::remove_file(STA_WPA_CTRL);
    let _ = std::fs::remove_file(STA_WPA_PID);
}

#[cfg(target_os = "linux")]
fn start_sta_daemons(wpa_conf: &Path) {
    let conf_arg = format!("-c{}", wpa_conf.display());
    let _ = Command::new("/sbin/start-stop-daemon")
        .args([
            "-S",
            "-x",
            "/usr/sbin/wpa_supplicant",
            "--",
            // Без -s и -d: на Мини 3 Про wpa_supplicant собран без вывода в syslog и с -s сразу выходит.
            "-B",
            "-Dnl80211",
            "-iwlan0",
            &conf_arg,
            "-P",
            STA_WPA_PID,
        ])
        .status();
    let _ = Command::new("/etc/init.d/S41dhcpcd").arg("start").status();
}

#[cfg(target_os = "linux")]
fn bring_up_ap() -> Result<(), String> {
    let ifindex = nl80211::wlan0_ifindex()?;
    let mac = nl80211::wlan0_mac()?;
    run_cmd_ok("/sbin/ip", &["link", "set", "wlan0", "down"])?;
    let _ = Command::new("/sbin/ip").args(["addr", "flush", "dev", "wlan0"]).status();
    nl80211::set_iftype(ifindex, nl80211::IFTYPE_AP)?;
    run_cmd_ok("/sbin/ip", &["link", "set", "wlan0", "up"])?;
    run_cmd_ok("/sbin/ip", &["addr", "add", AP_CIDR, "dev", "wlan0"])?;
    nl80211::start_ap(ifindex, mac, AP_SSID, AP_CHANNEL, AP_FREQ_MHZ)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn restore_sta(wpa_conf: &Path) {
    if let Ok(ifindex) = nl80211::wlan0_ifindex() {
        let _ = nl80211::stop_ap(ifindex);
        let _ = Command::new("/sbin/ip").args(["link", "set", "wlan0", "down"]).status();
        let _ = Command::new("/sbin/ip").args(["addr", "flush", "dev", "wlan0"]).status();
        let _ = nl80211::set_iftype(ifindex, nl80211::IFTYPE_STATION);
    }
    let _ = Command::new("/sbin/ip").args(["link", "set", "wlan0", "up"]).status();
    start_sta_daemons(wpa_conf);
}

// ============================================================================
// Pure-Rust Mini-DHCPv4 server (UDP 0.0.0.0:67 bound to wlan0)
// ============================================================================

pub fn handle_dhcp_packet(pkt: &[u8], leases: &mut HashMap<[u8; 6], u8>) -> Option<Vec<u8>> {
    if pkt.len() < 240 || pkt[0] != 1 || pkt[1] != 1 || pkt[2] != 6 || pkt[236..240] != [99, 130, 83, 99] {
        return None;
    }

    let mut msg_type: Option<u8> = None;
    let mut req_ip: Option<[u8; 4]> = None;
    let mut i = 240usize;
    while i < pkt.len() {
        let code = pkt[i];
        i += 1;
        if code == 0 {
            continue;
        }
        if code == 255 {
            break;
        }
        let len = *pkt.get(i)? as usize;
        i += 1;
        let data = pkt.get(i..i + len)?;
        i += len;
        match (code, data) {
            (53, [t]) => msg_type = Some(*t),
            (50, [a, b, c, d]) => req_ip = Some([*a, *b, *c, *d]),
            _ => {}
        }
    }

    let reply_type = match msg_type? {
        1 => 2u8, // DISCOVER -> OFFER
        3 => 5u8, // REQUEST -> ACK
        _ => return None,
    };

    let mut mac = [0u8; 6];
    mac.copy_from_slice(&pkt[28..34]);

    let octet = if let Some(&oct) = leases.get(&mac) {
        oct
    } else if reply_type == 5
        && let Some([192, 168, 4, oct]) = req_ip
        && (10..=50).contains(&oct)
        && !leases.values().any(|&v| v == oct)
    {
        leases.insert(mac, oct);
        oct
    } else {
        let seed = mac.iter().fold(0usize, |acc, &b| acc.wrapping_mul(31).wrapping_add(b as usize));
        let start = (seed % 41) + 10;
        // Свободных адресов нет — молчим: дубль сломал бы сеть тому, кто настраивает колонку.
        let oct = (0..41)
            .map(|off| ((start - 10 + off) % 41 + 10) as u8)
            .find(|o| !leases.values().any(|v| v == o))?;
        leases.insert(mac, oct);
        oct
    };

    let mut out = vec![0u8; 240];
    out[0] = 2; // BOOTREPLY
    out[1] = 1;
    out[2] = 6;
    out[4..8].copy_from_slice(&pkt[4..8]); // xid
    out[10..12].copy_from_slice(&0x8000u16.to_be_bytes()); // broadcast reply flag
    out[16..20].copy_from_slice(&[AP_IP[0], AP_IP[1], AP_IP[2], octet]); // yiaddr
    out[20..24].copy_from_slice(&AP_IP); // siaddr
    out[28..44].copy_from_slice(&pkt[28..44]); // chaddr
    out[236..240].copy_from_slice(&[99, 130, 83, 99]); // magic cookie

    // Options
    out.extend_from_slice(&[53, 1, reply_type]); // DHCP Message Type
    out.extend_from_slice(&[54, 4]);
    out.extend_from_slice(&AP_IP); // Server Identifier
    out.extend_from_slice(&[51, 4]);
    out.extend_from_slice(&3600u32.to_be_bytes()); // Lease Time 1h
    out.extend_from_slice(&[1, 4, 255, 255, 255, 0]); // Subnet Mask
    out.extend_from_slice(&[3, 4]);
    out.extend_from_slice(&AP_IP); // Router
    out.extend_from_slice(&[6, 4]);
    out.extend_from_slice(&AP_IP); // DNS Server
    let portal_uri = format!("http://{AP_IP_STR}/");
    let uri_bytes = portal_uri.as_bytes();
    out.push(114); // RFC 8910 Captive Portal URI
    out.push(uri_bytes.len() as u8);
    out.extend_from_slice(uri_bytes);
    out.push(255); // End
    if out.len() < 300 {
        out.resize(300, 0);
    }
    Some(out)
}

#[cfg(target_os = "linux")]
async fn bind_dhcp_socket() -> Result<tokio::net::UdpSocket, String> {
    #[cfg(unix)]
    {
        use std::os::unix::io::FromRawFd;
        let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err(format!("DHCP socket: {}", std::io::Error::last_os_error()));
        }
        let std_sock = unsafe { std::net::UdpSocket::from_raw_fd(fd) };
        let yes: libc::c_int = 1;
        unsafe {
            libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, (&yes as *const libc::c_int).cast(), 4);
            libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_BROADCAST, (&yes as *const libc::c_int).cast(), 4);
            #[cfg(target_os = "linux")]
            {
                let iface = b"wlan0\0";
                let _ = libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_BINDTODEVICE,
                    iface.as_ptr().cast(),
                    iface.len() as libc::socklen_t,
                );
            }
        }
        let addr = libc::sockaddr_in {
            sin_family: libc::AF_INET as _,
            sin_port: 67u16.to_be(),
            sin_addr: libc::in_addr { s_addr: 0 },
            sin_zero: [0; 8],
        };
        let rc = unsafe {
            libc::bind(
                fd,
                (&addr as *const libc::sockaddr_in).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(format!("DHCP порт 67: {}", std::io::Error::last_os_error()));
        }
        std_sock.set_nonblocking(true).map_err(|e| format!("DHCP nonblock: {e}"))?;
        tokio::net::UdpSocket::from_std(std_sock).map_err(|e| format!("DHCP tokio: {e}"))
    }
    #[cfg(not(unix))]
    {
        tokio::net::UdpSocket::bind("0.0.0.0:67")
            .await
            .map_err(|e| format!("DHCP порт 67: {e}"))
    }
}

#[cfg(target_os = "linux")]
async fn run_dhcp_server(sock: tokio::net::UdpSocket, mut cancel: watch::Receiver<bool>) {
    let mut leases: HashMap<[u8; 6], u8> = HashMap::new();
    let mut buf = [0u8; 1500];
    let bcast = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, 68));
    loop {
        tokio::select! {
            _ = cancel.changed() => {
                if *cancel.borrow() { break; }
            }
            res = sock.recv_from(&mut buf) => {
                let Ok((n, _peer)) = res else { break };
                if let Some(reply) = handle_dhcp_packet(&buf[..n], &mut leases) {
                    let _ = sock.send_to(&reply, bcast).await;
                }
            }
        }
    }
}

// ============================================================================
// Pure-Rust Mini-DNS server (UDP 192.168.4.1:53; never touches 127.0.0.1)
// ============================================================================

pub fn handle_dns_query(pkt: &[u8]) -> Option<Vec<u8>> {
    if pkt.len() < 12 || (pkt[2] & 0x80) != 0 {
        return None;
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);
    if qdcount < 1 {
        return None;
    }

    let mut pos = 12usize;
    loop {
        let len = *pkt.get(pos)?;
        pos += 1;
        if len == 0 {
            break;
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        pos = pos.checked_add(len as usize)?;
        if pos > pkt.len() || pos > 268 {
            return None;
        }
    }
    let qtype = u16::from_be_bytes([*pkt.get(pos)?, *pkt.get(pos + 1)?]);
    let qclass = u16::from_be_bytes([*pkt.get(pos + 2)?, *pkt.get(pos + 3)?]);
    let q_end = pos + 4;

    let answer_a = qclass == 1 && (qtype == 1 || qtype == 255);
    let mut out = Vec::with_capacity(q_end + if answer_a { 16 } else { 0 });
    out.extend_from_slice(&pkt[..12]);
    out[2] = 0x84 | (pkt[2] & 0x01); // QR=1, AA=1, copy RD
    out[3] = 0x80; // RA=1, RCODE=0
    out[4..6].copy_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    out[6..8].copy_from_slice(&u16::from(answer_a).to_be_bytes()); // ANCOUNT
    out[8..12].copy_from_slice(&[0, 0, 0, 0]); // NSCOUNT=0, ARCOUNT=0
    out.extend_from_slice(&pkt[12..q_end]);

    if answer_a {
        out.extend_from_slice(&[0xC0, 0x0C]); // Name pointer to QNAME at offset 12
        out.extend_from_slice(&1u16.to_be_bytes()); // TYPE A
        out.extend_from_slice(&1u16.to_be_bytes()); // CLASS IN
        out.extend_from_slice(&30u32.to_be_bytes()); // TTL 30s
        out.extend_from_slice(&4u16.to_be_bytes()); // RDLEN 4
        out.extend_from_slice(&AP_IP);
    }
    Some(out)
}

#[cfg(target_os = "linux")]
async fn bind_dns_socket() -> Result<tokio::net::UdpSocket, String> {
    tokio::net::UdpSocket::bind(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(AP_IP), 53)))
        .await
        .map_err(|e| format!("DNS порт 53: {e}"))
}

#[cfg(target_os = "linux")]
async fn run_dns_server(sock: tokio::net::UdpSocket, mut cancel: watch::Receiver<bool>) {
    let mut buf = [0u8; 512];
    loop {
        tokio::select! {
            _ = cancel.changed() => {
                if *cancel.borrow() { break; }
            }
            res = sock.recv_from(&mut buf) => {
                let Ok((n, peer)) = res else { break };
                if let Some(reply) = handle_dns_query(&buf[..n]) {
                    let _ = sock.send_to(&reply, peer).await;
                }
            }
        }
    }
}

// ============================================================================
// Captive Portal HTTP server (Axum on 192.168.4.1:80, 192.168.4.0/24 only)
// ============================================================================

fn in_ap_subnet(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            if allow_loopback && v4.is_loopback() {
                return true;
            }
            let o = v4.octets();
            o[0] == AP_IP[0] && o[1] == AP_IP[1] && o[2] == AP_IP[2]
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return in_ap_subnet(IpAddr::V4(v4), allow_loopback);
            }
            allow_loopback && v6.is_loopback()
        }
    }
}

async fn ap_subnet_guard(
    State(allow_loopback): State<bool>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    if !in_ap_subnet(peer.ip(), allow_loopback) {
        return (StatusCode::FORBIDDEN, "Доступ только из сети настройки Я-Джарвис").into_response();
    }
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn portal_redirect() -> Response {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, format!("http://{AP_IP_STR}/"))
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::empty())
        .unwrap()
}

fn host_is_portal(headers: &axum::http::HeaderMap) -> bool {
    let Some(raw) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let host = raw.split(':').next().unwrap_or(raw).trim();
    host.is_empty() || host == AP_IP_STR
}

fn safe_inline_json(v: &Value) -> String {
    serde_json::to_string(v)
        .unwrap_or_else(|_| "{}".into())
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

async fn portal_root(State(mgr): State<Arc<WifiSetupManager>>, req: Request) -> Response {
    if !host_is_portal(req.headers()) {
        return portal_redirect();
    }
    let init = safe_inline_json(&mgr.portal_status());
    Html(PORTAL_HTML.replace("__INIT_JSON__", &init)).into_response()
}

async fn portal_probe() -> Response {
    portal_redirect()
}

async fn portal_status_handler(State(mgr): State<Arc<WifiSetupManager>>) -> Json<Value> {
    Json(mgr.portal_status())
}

async fn portal_rescan_handler(State(mgr): State<Arc<WifiSetupManager>>) -> Json<Value> {
    let _guard=match reserve_ap_active(&mgr.op_lock,||mgr.inner.lock().unwrap().phase){
        Ok(guard)=>guard,
        Err(e)=>{
            let st=mgr.inner.lock().unwrap();
            // Keep the existing cached list readable, but never start a late rescan.
            return Json(json!({"phase":st.phase,"networks":st.cached_scan,"error":e,"rescanned":false}));
        }
    };
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut rescanned = false;
    #[cfg(target_os = "linux")]
    {
        match tokio::task::spawn_blocking(nl80211::rescan_in_ap).await {
            Ok(Ok((fresh, triggered))) => {
                rescanned = triggered;
                if !fresh.is_empty() {
                    let count = fresh.len();
                    mgr.inner.lock().unwrap().cached_scan = fresh;
                    log::info!("wifi_ap: обновление списка сетей в AP дало {count} шт.");
                }
            }
            Ok(Err(e)) => {
                log::debug!("wifi_ap: rescan в AP-режиме не удался: {e}");
            }
            Err(e) => {
                log::debug!("wifi_ap: задача rescan завершилась: {e}");
            }
        }
    }
    let st = mgr.inner.lock().unwrap();
    Json(json!({
        "phase": st.phase,
        "networks": st.cached_scan,
        "error": st.last_error,
        "rescanned": rescanned,
    }))
}

async fn portal_connect_handler(State(mgr): State<Arc<WifiSetupManager>>, Json(v): Json<Value>) -> Response {
    let ssid_raw = v["ssid"].as_str().unwrap_or("");
    let psk = v["psk"].as_str().unwrap_or("").to_string();
    let forget_old = v["forget_old"].as_bool().unwrap_or(false);

    let ssid = match wifi::validate_ssid(ssid_raw) {
        Ok(s) => s,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    };
    if let Err(e) = wifi::validate_psk(&psk) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response();
    }

    let guard=match reserve_ap_active(&mgr.op_lock,||mgr.inner.lock().unwrap().phase){
        Ok(guard)=>guard,Err(e)=>return (StatusCode::CONFLICT,Json(json!({"error":e}))).into_response(),
    };
    mgr.inner.lock().unwrap().phase=SetupPhase::Connecting;
    let mgr_bg = mgr.clone();
    tokio::spawn(async move {
        mgr_bg.apply_credentials(ssid, psk, forget_old,guard).await;
    });

    (StatusCode::OK, Json(json!({"ok": true}))).into_response()
}

async fn portal_cancel_handler(State(mgr): State<Arc<WifiSetupManager>>) -> Response {
    let guard=match reserve_ap_active(&mgr.op_lock,||mgr.inner.lock().unwrap().phase){
        Ok(guard)=>guard,Err(e)=>return (StatusCode::CONFLICT,Json(json!({"error":e}))).into_response(),
    };
    let mgr_bg = mgr.clone();
    tokio::spawn(async move {
        let _guard=guard;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = mgr_bg.stop_ap_locked().await;
    });
    (StatusCode::OK, Json(json!({"ok": true}))).into_response()
}

async fn portal_rebind_alice_handler(
    State(mgr): State<Arc<WifiSetupManager>>,
    Json(req): Json<crate::web::sale_prep::RebindAliceReq>,
) -> Response {
    crate::web::sale_prep::execute_alice_rebind(mgr.maintenance.clone(), mgr.clone(), req, true).await
}

async fn portal_sale_prep_handler(
    State(mgr): State<Arc<WifiSetupManager>>,
    Json(req): Json<crate::web::sale_prep::PrepareForSaleReq>,
) -> Response {
    crate::web::sale_prep::execute_sale_prep(mgr.maintenance.clone(), mgr.clone(), req, true).await
}

pub fn portal_router(mgr: Arc<WifiSetupManager>, allow_loopback: bool) -> Router {
    Router::new()
        .route("/", get(portal_root))
        .route("/setup/wifi/status", get(portal_status_handler))
        .route("/setup/wifi/rescan", post(portal_rescan_handler))
        .route("/setup/wifi/connect", post(portal_connect_handler))
        .route("/setup/wifi/cancel", post(portal_cancel_handler))
        .route("/setup/alice/rebind", post(portal_rebind_alice_handler))
        .route("/setup/sale-prep", post(portal_sale_prep_handler))
        .route("/hotspot-detect.html", get(portal_probe))
        .route("/library/test/success.html", get(portal_probe))
        .route("/generate_204", get(portal_probe))
        .route("/gen_204", get(portal_probe))
        .route("/connecttest.txt", get(portal_probe))
        .route("/ncsi.txt", get(portal_probe))
        .route("/redirect", get(portal_probe))
        .route("/canonical.html", get(portal_probe))
        .route("/success.txt", get(portal_probe))
        .fallback(any(portal_probe))
        .layer(middleware::from_fn_with_state(allow_loopback, ap_subnet_guard))
        .with_state(mgr)
}

const PORTAL_HTML: &str = r#"<!doctype html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,viewport-fit=cover">
<title>Настройка Wi-Fi · Я-Джарвис</title>
<style>
:root{
  color-scheme:dark;
  --bg0:#0d0d11;--bg:#111116;--card:#1a1a21;--raise:#22222a;--raise2:#2c2c36;
  --line:#2a2a33;--line2:#34343f;--line3:#4a4a57;
  --fg:#ededf2;--fg2:#9c9cab;--fg3:#7c7c8b;
  --acc:#f47a2e;--acc-ink:#ffb98f;--acc-soft:#3a2619;
  --ok:#4ccf86;--ok-soft:#1c3326;--warn:#e2a336;--bad:#ff8a80;--bad-soft:#3a1f1f;
  --ease:cubic-bezier(.22,1,.36,1);
  --sans:system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;
  --mono:ui-monospace,"Cascadia Mono","SF Mono",Consolas,monospace;
}
*,::before,::after{box-sizing:border-box}
html{-webkit-text-size-adjust:100%}
body{
  margin:0;min-height:100vh;padding:20px 16px 36px;
  background:radial-gradient(ellipse 360px 180px at 50% -20px,rgb(244 122 46/.13),transparent 72%),var(--bg);
  color:var(--fg);font:500 14.5px/21px var(--sans);
  font-variant-numeric:tabular-nums;-webkit-font-smoothing:antialiased;
}
button,input{font:inherit;color:inherit}
:focus-visible{outline:2px solid var(--acc);outline-offset:2px}
.wrap{max-width:440px;margin:0 auto;display:grid;gap:14px}
.hero{display:flex;align-items:flex-start;gap:14px;padding:4px 2px 6px}
.ringbox{width:44px;height:44px;flex:none;display:grid;place-items:center}
.ring{width:44px;height:44px;display:block;overflow:visible}
.ring circle{fill:none;stroke-width:3}
.ring .track{stroke:rgb(237 237 242/.16)}
.ring .arc{stroke:transparent;stroke-linecap:round;transform-box:fill-box;transform-origin:center}
.ring.talk .arc{stroke:var(--acc);stroke-dasharray:44 81.66;animation:spin 1.4s linear infinite}
.ring.idle .arc{stroke:var(--ok);stroke-dasharray:126 0}
.ring.lg{width:64px;height:64px}
.ring.lg circle{stroke-width:2.5}
@keyframes spin{to{transform:rotate(360deg)}}
.hero-t{min-width:0;flex:1;display:grid;gap:4px}
.brand-row{display:flex;align-items:center;gap:8px;flex-wrap:wrap}
.brand-row h1{margin:0;font-size:21px;line-height:26px;font-weight:600;letter-spacing:-.01em}
.tag{font:500 11px/16px var(--mono);color:var(--fg3);background:var(--raise);border:1px solid var(--line);border-radius:6px;padding:2px 7px}
.st{display:inline-flex;align-items:center;gap:7px;font-size:12.5px;color:var(--fg2)}
.st::before{content:"";width:6px;height:6px;border-radius:50%;background:var(--fg3);flex:none}
.st.ok::before{background:var(--ok);box-shadow:0 0 8px rgb(76 207 134/.55)}
.sub{margin:2px 0 0;color:var(--fg2);font-size:13.5px;line-height:19px}
.err{
  background:var(--bad-soft);border:1px solid rgb(255 138 128/.45);color:var(--bad);
  border-radius:12px;padding:12px 14px;font-size:13.5px;line-height:19px;display:none;
}
.card{background:var(--card);border:1px solid var(--line);border-radius:14px;overflow:hidden}
.card-h{
  display:flex;align-items:center;justify-content:space-between;gap:10px;
  padding:12px 16px;border-bottom:1px solid var(--line);
}
.card-t{display:flex;align-items:center;gap:8px;font-size:13.5px;font-weight:600;color:var(--fg)}
.cnt{
  font:500 11.5px/16px var(--mono);color:var(--fg2);background:var(--raise);
  border:1px solid var(--line2);border-radius:999px;padding:1px 8px;
}
.nets{display:grid}
.net{
  width:100%;display:flex;align-items:center;gap:12px;padding:13px 16px;min-height:52px;
  background:none;border:0;border-top:1px solid var(--line);color:var(--fg);text-align:left;cursor:pointer;
  transition:background-color .14s var(--ease);
}
.nets > .net:first-child,.card > .net:first-child{border-top:0}
.net:hover{background:var(--raise)}
.net.on{background:var(--raise);border-top-color:var(--line2)}
.sig-ic{width:18px;height:18px;flex:none;color:var(--fg);transition:color .14s var(--ease)}
.net.on .sig-ic{color:var(--acc)}
.ssid{flex:1;min-width:0;font-size:15px;font-weight:500;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.rmeta{display:inline-flex;align-items:center;gap:8px;flex:none;color:var(--fg3)}
.band{
  font:500 11px/16px var(--mono);color:var(--fg2);background:var(--bg0);
  border:1px solid var(--line);border-radius:6px;padding:1px 6px;
}
.open-pill{
  font:500 11px/16px var(--sans);color:var(--ok);background:var(--ok-soft);
  border:1px solid rgb(76 207 134/.28);border-radius:6px;padding:1px 6px;
}
.ic{width:16px;height:16px;flex:none;fill:none;stroke:currentColor;stroke-width:1.65;stroke-linecap:round;stroke-linejoin:round}
.lock-ic{width:14px;height:14px;color:var(--fg3)}
.chev{width:16px;height:16px;color:var(--fg3);transition:transform .18s var(--ease),color .18s var(--ease)}
.net.on .chev{transform:rotate(90deg);color:var(--acc)}
.expand{
  padding:14px 16px 16px;background:var(--bg0);border-top:1px solid var(--line);
  display:grid;gap:10px;animation:drop .16s var(--ease);
}
@keyframes drop{from{opacity:0;transform:translateY(-4px)}to{opacity:1;transform:none}}
.pw-wrap{position:relative;display:flex;align-items:center}
input[type=text],input[type=password]{
  width:100%;height:44px;padding:0 14px;border-radius:10px;border:1px solid var(--line2);
  background:var(--bg);color:var(--fg);font-size:15.5px;outline:none;
  transition:border-color .14s var(--ease),box-shadow .14s var(--ease);
}
.pw-wrap input{padding-right:44px}
input[type=text]:hover,input[type=password]:hover{border-color:var(--line3)}
input[type=text]:focus,input[type=password]:focus{border-color:var(--fg2);box-shadow:0 0 0 3px rgb(237 237 242/.08)}
input::placeholder{color:var(--fg3);opacity:1}
.eye-btn{
  position:absolute;right:4px;top:50%;transform:translateY(-50%);
  width:36px;height:36px;border:0;border-radius:8px;background:transparent;color:var(--fg2);
  display:grid;place-items:center;cursor:pointer;padding:0;
  transition:color .14s var(--ease),background-color .14s var(--ease);
}
.eye-btn:hover{color:var(--fg);background:var(--raise)}
.btn{
  display:inline-flex;align-items:center;justify-content:center;gap:7px;
  height:40px;padding:0 14px;border-radius:10px;border:1px solid var(--line2);
  background:var(--raise);color:var(--fg);font-weight:500;cursor:pointer;
  transition:background-color .14s var(--ease),border-color .14s var(--ease),color .14s var(--ease),transform .1s var(--ease);
}
.btn:hover{background:var(--raise2);border-color:var(--line3)}
.btn:active{transform:scale(.98)}
.btn:disabled{opacity:.5;cursor:default;transform:none}
.btn.sm{height:30px;padding:0 10px;border-radius:8px;font-size:12.5px}
.btn.ghost{background:transparent;border-color:transparent;color:var(--fg2)}
.btn.ghost:hover{background:var(--raise);color:var(--fg)}
.btn.pri{background:var(--acc);border-color:var(--acc);color:#fff;font-weight:600;height:44px}
.btn.pri:hover{background:#ff883d;border-color:#ff883d}
.btn.full{width:100%}
.btn.muted-btn{color:var(--fg3);font-size:13.5px;height:38px}
.btn.muted-btn:hover{color:var(--bad);background:rgb(255 138 128/.08)}
.spinning{animation:spin .85s linear infinite}
.empty{padding:26px 18px;text-align:center;display:grid;gap:8px;justify-items:center;color:var(--fg2)}
.empty .ic{width:28px;height:28px;color:var(--fg3)}
.empty b{color:var(--fg);font-weight:600;font-size:14.5px}
.empty small{color:var(--fg3);font-size:12.5px;max-width:280px}
.opt-row{display:flex;align-items:center;gap:12px;padding:13px 16px;cursor:pointer;user-select:none}
.sw{position:relative;display:inline-flex;align-items:center;flex:none}
.sw input{position:absolute;opacity:0;pointer-events:none}
.sw .tr{
  width:36px;height:22px;border-radius:11px;background:var(--raise2);
  box-shadow:inset 0 0 0 1px var(--line2);position:relative;
  transition:background-color .16s var(--ease);
}
.sw .tr::after{
  content:"";position:absolute;width:16px;height:16px;border-radius:50%;
  background:var(--fg2);top:3px;left:3px;
  transition:transform .16s var(--ease),background-color .16s var(--ease);
}
.sw input:checked + .tr{background:var(--acc);box-shadow:none}
.sw input:checked + .tr::after{transform:translateX(14px);background:#fff}
.sw input:focus-visible + .tr{outline:2px solid var(--acc);outline-offset:2px}
.opt-txt{display:grid;gap:1px;min-width:0}
.opt-txt b{font-size:14px;font-weight:500;color:var(--fg)}
.opt-txt small{font-size:12.5px;line-height:17px;color:var(--fg3)}
.gate-card{
  background:var(--card);border:1px solid var(--line);border-radius:16px;
  padding:28px 22px;display:grid;gap:12px;justify-items:center;text-align:center;
  animation:drop .22s var(--ease);
}
.gate-card h2{margin:4px 0 0;font-size:18px;line-height:24px;font-weight:600}
.gate-card p{margin:0;color:var(--fg2);font-size:13.5px;line-height:20px;max-width:320px}
.tabs{display:grid;grid-template-columns:1fr 1fr;gap:6px;background:var(--bg);border:1px solid var(--line);border-radius:10px;padding:4px}
.tab{height:34px;border:0;border-radius:7px;background:transparent;color:var(--fg2);font-size:12.5px;font-weight:600;cursor:pointer;transition:background-color .14s var(--ease),color .14s var(--ease)}
.tab.on{background:var(--raise2);color:var(--fg)}
.note-box{padding:10px 12px;border-radius:10px;border:1px solid rgb(226 163 54/.35);background:rgb(226 163 54/.09);font-size:12.5px;line-height:18px;color:var(--fg2);display:grid;gap:3px}
.note-box b{color:var(--fg);font-weight:600}
.info-txt{margin:0;font-size:12.5px;line-height:18px;color:var(--fg2)}
.info-txt b{color:var(--fg)}
.sub-opts{display:grid;border:1px solid var(--line);border-radius:10px;background:var(--bg)}
.sub-opts .opt-row{padding:10px 12px;border-top:1px solid var(--line)}
.sub-opts .opt-row:first-child{border-top:0}
.chk-row{display:flex;align-items:flex-start;gap:9px;font-size:12.5px;line-height:18px;color:var(--fg);cursor:pointer;user-select:none}
.chk-row input{width:16px;height:16px;margin-top:2px;flex:none;accent-color:var(--acc)}
.btn.danger{background:var(--bad-soft);border-color:rgb(255 138 128/.45);color:var(--bad);font-weight:600;height:42px}
.btn.danger:hover:not(:disabled){background:rgb(255 138 128/.22);border-color:var(--bad);color:#ffb8b2}
#main{display:grid;gap:12px}
#statusCard{display:none}
</style>
</head>
<body>
<div class="wrap">
  <header class="hero">
    <div class="ringbox" aria-hidden="true">
      <svg class="ring talk" viewBox="0 0 48 48">
        <circle class="track" cx="24" cy="24" r="20"/>
        <circle class="arc" cx="24" cy="24" r="20"/>
      </svg>
    </div>
    <div class="hero-t">
      <div class="brand-row">
        <h1>Я-Джарвис</h1>
        <span class="tag">Wi-Fi Setup</span>
      </div>
      <span class="st ok">Точка доступа YaJarvis-Setup</span>
      <p class="sub">Выберите домашнюю сеть 2.4 или 5 ГГц и введите пароль</p>
    </div>
  </header>

  <div id="err" class="err" role="alert"></div>

  <div id="statusCard" class="gate-card">
    <svg id="stRing" class="ring lg talk" viewBox="0 0 48 48" aria-hidden="true">
      <circle class="track" cx="24" cy="24" r="20"/>
      <circle class="arc" cx="24" cy="24" r="20"/>
    </svg>
    <h2 id="stTitle"></h2>
    <p id="stSub"></p>
  </div>

  <main id="main">
    <section class="card">
      <div class="card-h">
        <div class="card-t">Доступные сети <span id="netCount" class="cnt">0</span></div>
        <button type="button" class="btn sm ghost" id="refBtn">
          <svg id="refIc" class="ic" viewBox="0 0 24 24" aria-hidden="true">
            <path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/>
            <path d="M21 3v5h-5"/>
            <path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/>
            <path d="M8 16H3v5"/>
          </svg>
          <span>Обновить</span>
        </button>
      </div>
      <div id="nets" class="nets"></div>
    </section>

    <section class="card">
      <button type="button" class="net" id="hidBtn" aria-expanded="false">
        <svg class="ic sig-ic" viewBox="0 0 24 24" aria-hidden="true">
          <path d="M12 5v14M5 12h14"/>
        </svg>
        <span class="ssid">Другая сеть</span>
        <span class="rmeta">
          <span class="band">Скрытая</span>
          <svg class="ic chev" viewBox="0 0 24 24" aria-hidden="true"><path d="m9 18 6-6-6-6"/></svg>
        </span>
      </button>
      <div id="hidForm" class="expand" style="display:none">
        <input id="hidSsid" type="text" maxlength="32" placeholder="Имя сети (SSID)" autocomplete="off">
        <div class="pw-wrap">
          <input id="hidPsk" type="password" maxlength="63" placeholder="Пароль (пусто если открытая)" autocomplete="off">
          <button type="button" class="eye-btn" id="hidEye" aria-label="Показать пароль"></button>
        </div>
        <button type="button" class="btn pri full" id="hidGo">Подключить</button>
      </div>
    </section>

    <section class="card">
      <label class="opt-row">
        <span class="sw">
          <input type="checkbox" id="forget">
          <span class="tr"></span>
        </span>
        <span class="opt-txt">
          <b>Забыть старые сети Wi-Fi</b>
          <small>Удалить прежние сети колонки перед подключением</small>
        </span>
      </label>
    </section>

    <section class="card">
      <button type="button" class="net" id="svcBtn" aria-expanded="false">
        <svg class="ic sig-ic" viewBox="0 0 24 24" aria-hidden="true">
          <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10Z"/>
        </svg>
        <span class="ssid">Аккаунт Алисы и продажа</span>
        <span class="rmeta">
          <span class="band">Сброс</span>
          <svg class="ic chev" viewBox="0 0 24 24" aria-hidden="true"><path d="m9 18 6-6-6-6"/></svg>
        </span>
      </button>
      <div id="svcForm" class="expand" style="display:none">
        <div class="tabs" role="tablist">
          <button type="button" class="tab on" id="tabRebind" role="tab" aria-selected="true">Перепривязка Алисы</button>
          <button type="button" class="tab" id="tabSale" role="tab" aria-selected="false">Подготовка к продаже</button>
        </div>

        <div class="note-box">
          <b>Сначала удалите Станцию из «Дома с Алисой» прежнего владельца</b>
          <span>Иначе облако Яндекса не разрешит привязать колонку к новому аккаунту.</span>
        </div>

        <div id="paneRebind" style="display:grid;gap:10px">
          <p class="info-txt">
            <b>Сохранит Джарвиса:</b> пароль панели, ключи ИИ, ассистенты, память, будильники, плагины, root и ADB останутся.<br>
            <b>Сбросит:</b> привязку аккаунта Яндекса, Bluetooth и Wi-Fi, перезапустит колонку в режим настройки через «Дом с Алисой».
          </p>
        </div>

        <div id="paneSale" style="display:none;gap:10px">
          <p class="info-txt">
            <b>Сотрёт личные данные:</b> пароль панели, ключи ИИ, чаты, память, таймеры, будильники и секреты плагинов.<br>
            <b>Сохранит:</b> root-доступ, активный ADB, защиту от обновлений и сам Джарвис.
          </p>
          <div class="sub-opts">
            <label class="opt-row">
              <span class="sw"><input type="checkbox" id="spAlice" checked><span class="tr"></span></span>
              <span class="opt-txt"><b>Сбросить Алису и Bluetooth</b><small>Отвяжет аккаунт Яндекса и сопряжения</small></span>
            </label>
            <label class="opt-row">
              <span class="sw"><input type="checkbox" id="spWifi" checked disabled><span class="tr"></span></span>
              <span class="opt-txt"><b>Стереть домашний Wi-Fi</b><small id="spWifiHint">При сбросе Алисы стирается автоматически</small></span>
            </label>
            <label class="opt-row">
              <span class="sw"><input type="checkbox" id="spPlugins"><span class="tr"></span></span>
              <span class="opt-txt"><b>Удалить все плагины</b><small>Если выключено — сотрутся только их токены и данные</small></span>
            </label>
          </div>
        </div>

        <div id="svcPwWrap" class="pw-wrap" style="display:none">
          <input id="svcPw" type="password" placeholder="Текущий пароль панели Джарвиса" autocomplete="current-password">
          <button type="button" class="eye-btn" id="svcEye" aria-label="Показать пароль"></button>
        </div>

        <label class="chk-row">
          <input type="checkbox" id="svcConfirm">
          <span id="svcConfirmLbl">Понимаю, что привязка к «Дому с Алисой», Bluetooth и сохранённые сети Wi-Fi будут сброшены, а колонка перезагрузится</span>
        </label>

        <div id="svcErr" class="err" role="alert"></div>
        <button type="button" class="btn danger full" id="svcGo" disabled>Сбросить привязку и перезагрузить</button>
      </div>
    </section>

    <button type="button" class="btn ghost full muted-btn" id="canBtn">Отменить и вернуть прежний Wi-Fi</button>
  </main>
</div>

<script id="init-data" type="application/json">__INIT_JSON__</script>
<script>
const SVG_NS = "http://www.w3.org/2000/svg";
const $ = (id) => document.getElementById(id);
let selected = null;
let nets = [];
let rescanning = false;
let passwordRequired = false;
let panelPort = 8080;
let mdnsDomain = "yajarvis.local";
let svcMode = "rebind";
let svcBusy = false;

function svgEl(tag, attrs, children) {
  const el = document.createElementNS(SVG_NS, tag);
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, String(v));
  }
  if (children) {
    for (const c of children) el.appendChild(c);
  }
  return el;
}

function makeWifiIcon(sig, cls) {
  const lvl = sig >= -55 ? 4 : sig >= -67 ? 3 : sig >= -78 ? 2 : 1;
  const arc = (d, on) => svgEl("path", { d, opacity: on ? "1" : "0.18" });
  return svgEl(
    "svg",
    { class: "ic " + (cls || "sig-ic"), viewBox: "0 0 24 24", "aria-hidden": "true" },
    [
      arc("M2 8.82a15 15 0 0 1 20 0", lvl >= 4),
      arc("M5 12.86a10 10 0 0 1 14 0", lvl >= 3),
      arc("M8.5 16.43a5 5 0 0 1 7 0", lvl >= 2),
      svgEl("circle", { cx: 12, cy: 20, r: 1.15, fill: "currentColor", stroke: "none" }),
    ]
  );
}

function makeLockIcon() {
  return svgEl(
    "svg",
    { class: "ic lock-ic", viewBox: "0 0 24 24", "aria-hidden": "true" },
    [
      svgEl("rect", { width: 14, height: 10, x: 5, y: 11, rx: 2 }),
      svgEl("path", { d: "M8 11V7a4 4 0 0 1 8 0v4" }),
    ]
  );
}

function makeChevronIcon() {
  return svgEl(
    "svg",
    { class: "ic chev", viewBox: "0 0 24 24", "aria-hidden": "true" },
    [svgEl("path", { d: "m9 18 6-6-6-6" })]
  );
}

function setEyeIcon(btn, visible) {
  btn.textContent = "";
  const nodes = visible
    ? [
        svgEl("path", { d: "M10.73 5.08A10.7 10.7 0 0 1 12 5c7 0 10 7 10 7a13.2 13.2 0 0 1-1.67 2.68" }),
        svgEl("path", { d: "M6.61 6.61A13.5 13.5 0 0 0 2 12s3 7 10 7a9.7 9.7 0 0 0 5.39-1.61" }),
        svgEl("line", { x1: 2, y1: 2, x2: 22, y2: 22 }),
      ]
    : [
        svgEl("path", { d: "M2.06 12.35a1 1 0 0 1 0-.7A10.75 10.75 0 0 1 12 5c4.52 0 8.33 2.9 9.94 6.65a1 1 0 0 1 0 .7A10.75 10.75 0 0 1 12 19c-4.52 0-8.33-2.9-9.94-6.65Z" }),
        svgEl("circle", { cx: 12, cy: 12, r: 3 }),
      ];
  btn.appendChild(svgEl("svg", { class: "ic", viewBox: "0 0 24 24", "aria-hidden": "true" }, nodes));
  btn.setAttribute("aria-label", visible ? "Скрыть пароль" : "Показать пароль");
}

function wireEye(btn, inp) {
  setEyeIcon(btn, false);
  btn.onclick = () => {
    const show = inp.type === "password";
    inp.type = show ? "text" : "password";
    setEyeIcon(btn, show);
    inp.focus();
  };
}

function showErr(msg) {
  const el = $("err");
  el.textContent = msg || "";
  el.style.display = msg ? "block" : "none";
}

function showStatus(title, sub, active) {
  $("main").style.display = "none";
  $("err").style.display = "none";
  const ring = $("stRing");
  ring.setAttribute("class", "ring lg " + (active ? "talk" : "idle"));
  $("stTitle").textContent = title;
  $("stSub").textContent = sub;
  $("statusCard").style.display = "grid";
}

async function connectTo(ssid, psk, btn) {
  showErr("");
  btn.disabled = true;
  try {
    const r = await fetch("/setup/wifi/connect", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ ssid, psk, forget_old: $("forget").checked }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      showErr(d.error || "Ошибка запуска подключения");
      btn.disabled = false;
      return;
    }
    showStatus(
      "Подключаюсь к «" + ssid + "»",
      "Колонка проверяет пароль, после подключения продиктует свой IP-адрес и порт " + panelPort + " и станет доступна на http://" + mdnsDomain + ".",
      true
    );
  } catch {
    showErr("Потеряна связь с колонкой");
    btn.disabled = false;
  }
}

function bandLabel(freq) {
  if (!freq || freq <= 0) return "";
  return freq >= 4900 ? "5 ГГц" : "2.4 ГГц";
}

function render(focusSelected) {
  const box = $("nets");
  box.textContent = "";
  $("netCount").textContent = String(nets.length);

  if (!nets.length) {
    const empty = document.createElement("div");
    empty.className = "empty";
    const ic = makeWifiIcon(-85, "");
    const title = document.createElement("b");
    title.textContent = rescanning ? "Ищу сети рядом…" : "Сети рядом не найдены";
    const hint = document.createElement("small");
    hint.textContent = "Нажмите «Обновить» или укажите имя сети вручную в разделе «Другая сеть» ниже";
    const retry = document.createElement("button");
    retry.type = "button";
    retry.className = "btn sm";
    retry.disabled = rescanning;
    retry.textContent = rescanning ? "Сканирую…" : "Повторить поиск";
    retry.onclick = rescan;
    empty.append(ic, title, hint, retry);
    box.appendChild(empty);
    return;
  }

  nets.forEach((n) => {
    const isOn = selected === n.ssid;
    const row = document.createElement("button");
    row.type = "button";
    row.className = "net" + (isOn ? " on" : "");
    row.setAttribute("aria-expanded", String(isOn));

    const name = document.createElement("span");
    name.className = "ssid";
    name.textContent = n.ssid;

    const rmeta = document.createElement("span");
    rmeta.className = "rmeta";
    const band = bandLabel(n.freq);
    if (band) {
      const b = document.createElement("span");
      b.className = "band";
      b.textContent = band;
      rmeta.appendChild(b);
    }
    if (n.secured) {
      rmeta.appendChild(makeLockIcon());
    } else {
      const op = document.createElement("span");
      op.className = "open-pill";
      op.textContent = "Открытая";
      rmeta.appendChild(op);
    }
    rmeta.appendChild(makeChevronIcon());

    row.append(makeWifiIcon(n.signal), name, rmeta);
    row.onclick = () => {
      selected = isOn ? null : n.ssid;
      render(true);
    };
    box.appendChild(row);

    if (isOn) {
      const form = document.createElement("div");
      form.className = "expand";
      let inp = null;
      const go = document.createElement("button");
      go.type = "button";
      go.className = "btn pri full";
      go.textContent = "Подключить";
      go.onclick = () => connectTo(n.ssid, inp ? inp.value : "", go);

      if (n.secured) {
        const pw = document.createElement("div");
        pw.className = "pw-wrap";
        inp = document.createElement("input");
        inp.type = "password";
        inp.maxLength = 63;
        inp.placeholder = "Пароль Wi-Fi (минимум 8 символов)";
        inp.autocomplete = "off";
        inp.onkeydown = (ev) => {
          if (ev.key === "Enter") {
            ev.preventDefault();
            connectTo(n.ssid, inp.value, go);
          }
        };
        const eye = document.createElement("button");
        eye.type = "button";
        eye.className = "eye-btn";
        wireEye(eye, inp);
        pw.append(inp, eye);
        form.appendChild(pw);
        if (focusSelected) requestAnimationFrame(() => inp.focus());
      }
      form.appendChild(go);
      box.appendChild(form);
    }
  });
}

function setBusyScan(busy) {
  rescanning = busy;
  $("refBtn").disabled = busy;
  $("refIc").setAttribute("class", "ic" + (busy ? " spinning" : ""));
}

function applyMeta(d) {
  if (!d) return;
  if (typeof d.password_required === "boolean") {
    passwordRequired = d.password_required;
    $("svcPwWrap").style.display = passwordRequired ? "flex" : "none";
  }
  if (typeof d.panel_port === "number" && d.panel_port > 0) panelPort = d.panel_port;
  if (typeof d.mdns_domain === "string" && d.mdns_domain) mdnsDomain = d.mdns_domain;
  updateSvcState();
}

function showSvcErr(msg) {
  const el = $("svcErr");
  el.textContent = msg || "";
  el.style.display = msg ? "block" : "none";
}

function updateSvcState() {
  const alice = $("spAlice").checked;
  $("spWifi").disabled = alice || svcBusy;
  if (alice) $("spWifi").checked = true;
  $("spWifiHint").textContent = alice ? "При сбросе Алисы стирается автоматически" : "Удалит пароль домашнего Wi-Fi с колонки";
  const needPw = !passwordRequired || $("svcPw").value.length > 0;
  $("svcGo").disabled = svcBusy || !$("svcConfirm").checked || !needPw;
  $("svcGo").textContent = svcBusy
    ? "Выполняю и перезагружаю…"
    : (svcMode === "rebind" ? "Сбросить привязку и перезагрузить" : "Стереть данные и перезагрузить");
}

function setSvcMode(mode) {
  if (svcBusy) return;
  svcMode = mode;
  $("tabRebind").classList.toggle("on", mode === "rebind");
  $("tabRebind").setAttribute("aria-selected", String(mode === "rebind"));
  $("tabSale").classList.toggle("on", mode === "sale");
  $("tabSale").setAttribute("aria-selected", String(mode === "sale"));
  $("paneRebind").style.display = mode === "rebind" ? "grid" : "none";
  $("paneSale").style.display = mode === "sale" ? "grid" : "none";
  $("svcConfirm").checked = false;
  $("svcConfirmLbl").textContent = mode === "rebind"
    ? "Понимаю, что привязка к «Дому с Алисой», Bluetooth и сохранённые сети Wi-Fi будут сброшены, а колонка перезагрузится"
    : "Понимаю, что все мои данные, ключи, Wi-Fi и привязка аккаунта будут безвозвратно удалены";
  showSvcErr("");
  updateSvcState();
}

async function runMaintenance() {
  if (svcBusy || !$("svcConfirm").checked) return;
  svcBusy = true;
  showSvcErr("");
  updateSvcState();
  const isRebind = svcMode === "rebind";
  const url = isRebind ? "/setup/alice/rebind" : "/setup/sale-prep";
  const body = isRebind
    ? { password: $("svcPw").value, confirm: true }
    : {
        password: $("svcPw").value,
        confirm: true,
        reset_alice: $("spAlice").checked,
        reset_wifi: $("spAlice").checked || $("spWifi").checked,
        remove_plugins: $("spPlugins").checked,
      };
  try {
    const r = await fetch(url, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      showSvcErr(d.error || "Не удалось выполнить сброс");
      svcBusy = false;
      updateSvcState();
      return;
    }
    showStatus(
      isRebind ? "Сбрасываю привязку Алисы…" : "Стираю данные и перезагружаю…",
      isRebind
        ? "Настройки Джарвиса сохранены. После перезагрузки настройте Wi-Fi и новый аккаунт через приложение «Дом с Алисой»."
        : "Личные данные стёрты, root и Джарвис сохранены. После перезагрузки новый владелец сможет привязать Станцию в «Доме с Алисой».",
      true
    );
  } catch {
    showSvcErr("Потеряна связь с колонкой");
    svcBusy = false;
    updateSvcState();
  }
}

async function load() {
  try {
    const r = await fetch("/setup/wifi/status");
    const d = await r.json();
    nets = d.networks || [];
    applyMeta(d);
    showErr(d.error || "");
    render(false);
  } catch {
    showErr("Не удалось загрузить состояние колонки");
  }
}

async function rescan() {
  if (rescanning) return;
  showErr("");
  setBusyScan(true);
  if (!nets.length) render(false);
  try {
    const r = await fetch("/setup/wifi/rescan", { method: "POST" });
    const d = await r.json().catch(() => null);
    if (d && Array.isArray(d.networks)) {
      nets = d.networks;
      showErr(d.error || "");
    } else {
      await load();
    }
  } catch {
    await load();
  } finally {
    setBusyScan(false);
    render(false);
  }
}

wireEye($("hidEye"), $("hidPsk"));
wireEye($("svcEye"), $("svcPw"));
$("svcBtn").onclick = () => {
  const f = $("svcForm");
  const open = f.style.display === "none";
  f.style.display = open ? "grid" : "none";
  $("svcBtn").classList.toggle("on", open);
  $("svcBtn").setAttribute("aria-expanded", String(open));
};
$("tabRebind").onclick = () => setSvcMode("rebind");
$("tabSale").onclick = () => setSvcMode("sale");
$("spAlice").onchange = updateSvcState;
$("spWifi").onchange = updateSvcState;
$("svcConfirm").onchange = updateSvcState;
$("svcPw").oninput = updateSvcState;
$("svcGo").onclick = runMaintenance;
$("hidBtn").onclick = () => {
  const f = $("hidForm");
  const open = f.style.display === "none";
  f.style.display = open ? "grid" : "none";
  $("hidBtn").classList.toggle("on", open);
  $("hidBtn").setAttribute("aria-expanded", String(open));
  if (open) requestAnimationFrame(() => $("hidSsid").focus());
};
$("hidSsid").onkeydown = (ev) => {
  if (ev.key === "Enter") {
    ev.preventDefault();
    $("hidPsk").focus();
  }
};
$("hidPsk").onkeydown = (ev) => {
  if (ev.key === "Enter") {
    ev.preventDefault();
    connectTo($("hidSsid").value, $("hidPsk").value, $("hidGo"));
  }
};
$("hidGo").onclick = () => connectTo($("hidSsid").value, $("hidPsk").value, $("hidGo"));
$("refBtn").onclick = rescan;
$("canBtn").onclick = async () => {
  $("canBtn").disabled = true;
  await fetch("/setup/wifi/cancel", { method: "POST" }).catch(() => {});
  showStatus("Настройка отменена", "Колонка отключает точку доступа и возвращается к прежней сети Wi-Fi.", false);
};

try {
  const initRaw = ($("init-data")?.textContent || "").trim();
  if (initRaw.startsWith("{")) {
    const d = JSON.parse(initRaw);
    if (Array.isArray(d.networks)) nets = d.networks;
    applyMeta(d);
    if (d.error) showErr(d.error);
  }
} catch {}
setSvcMode("rebind");
render(false);
if (!nets.length) load();
</script>
</body>
</html>
"#;

fn connection_failure(applied: bool, associated: bool, other: bool, restored: bool) -> &'static str {
    if !restored { "Не удалось восстановить прежние настройки Wi-Fi. Выберите сеть ещё раз." }
    else if !applied { "Не удалось сохранить настройки Wi-Fi. Проверьте свободное место на колонке." }
    else if associated { "Колонка подключилась к Wi-Fi, но не получила IP-адрес. Проверьте DHCP на роутере." }
    else if other { "Колонка вернулась в другую сохранённую сеть. Проверьте доступность выбранной сети." }
    else { "Не удалось подключиться к Wi-Fi. Проверьте сигнал, название сети и пароль." }
}

pub fn parse_usable_sta_ipv4(raw: &str) -> Option<Ipv4Addr> {
    wifi::parse_usable_sta_ipv4(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn setup_reports_the_failed_stage_without_blame_on_password() {
        assert!(connection_failure(true,true,false,true).contains("DHCP"));
        assert!(connection_failure(true,false,true,true).contains("другую"));
        assert!(connection_failure(false,false,false,true).contains("сохранить"));
        assert!(connection_failure(true,true,false,false).contains("восстановить"));
    }

    #[test]
    fn beacon_builder_has_valid_header_and_ssid() {
        let mac = [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc];
        let (head, tail) = build_beacon(mac, AP_SSID, AP_CHANNEL);
        assert_eq!(&head[0..2], &[0x80, 0x00]); // Beacon FC
        assert_eq!(&head[4..10], &[0xff; 6]); // Broadcast DA
        assert_eq!(&head[10..16], &mac);
        assert_eq!(&head[16..22], &mac);
        assert_eq!(u16::from_le_bytes([head[32], head[33]]), 100);
        assert_eq!(u16::from_le_bytes([head[34], head[35]]), 0x0401);
        assert_eq!(head[36], 0x00); // IE SSID
        let slen = head[37] as usize;
        assert_eq!(&head[38..38 + slen], AP_SSID.as_bytes());
        assert_eq!(&head[head.len() - 3..], &[0x03, 0x01, AP_CHANNEL]);
        assert!(tail.starts_with(&[0x2a, 0x01, 0x00]));
    }

    fn make_dhcp_req(msg_type: u8, mac: [u8; 6], xid: [u8; 4], req_ip: Option<[u8; 4]>) -> Vec<u8> {
        let mut p = vec![0u8; 240];
        p[0] = 1;
        p[1] = 1;
        p[2] = 6;
        p[4..8].copy_from_slice(&xid);
        p[28..34].copy_from_slice(&mac);
        p[236..240].copy_from_slice(&[99, 130, 83, 99]);
        p.extend_from_slice(&[53, 1, msg_type]);
        if let Some(ip) = req_ip {
            p.extend_from_slice(&[50, 4]);
            p.extend_from_slice(&ip);
        }
        p.push(255);
        p
    }

    #[test]
    fn dhcp_discover_and_request_assign_lease_and_option_114() {
        let mut leases = HashMap::new();
        let mac = [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01];
        let xid = [0x11, 0x22, 0x33, 0x44];

        let offer = handle_dhcp_packet(&make_dhcp_req(1, mac, xid, None), &mut leases).unwrap();
        assert_eq!(offer[0], 2);
        assert_eq!(&offer[4..8], &xid);
        assert_eq!(&offer[16..19], &[192, 168, 4]);
        let assigned = offer[19];
        assert!((10..=50).contains(&assigned));
        assert_eq!(&offer[20..24], &AP_IP);
        assert!(offer.windows(2).any(|w| w == [53, 1]));
        let portal = b"http://192.168.4.1/";
        assert!(offer.windows(portal.len()).any(|w| w == portal));

        let ack = handle_dhcp_packet(&make_dhcp_req(3, mac, xid, Some([192, 168, 4, assigned])), &mut leases).unwrap();
        assert_eq!(ack[19], assigned);
        let msg_type = ack[240..].windows(3).find(|w| w[0] == 53 && w[1] == 1).map(|w| w[2]);
        assert_eq!(msg_type, Some(5));

        // Игнорирует чужой/битый пакет
        assert!(handle_dhcp_packet(&[0u8; 100], &mut leases).is_none());
    }

    fn make_dns_query(qname_labels: &[&[u8]], qtype: u16) -> Vec<u8> {
        let mut p = vec![0u8; 12];
        p[0..2].copy_from_slice(&[0xab, 0xcd]); // TXID
        p[2..4].copy_from_slice(&[0x01, 0x00]); // RD=1
        p[4..6].copy_from_slice(&[0x00, 0x01]); // QDCOUNT=1
        for lbl in qname_labels {
            p.push(lbl.len() as u8);
            p.extend_from_slice(lbl);
        }
        p.push(0);
        p.extend_from_slice(&qtype.to_be_bytes());
        p.extend_from_slice(&1u16.to_be_bytes()); // CLASS IN
        p
    }

    #[test]
    fn dns_answers_a_with_ap_ip_and_aaaa_empty_noerror() {
        let q_a = make_dns_query(&[b"connectivitycheck", b"gstatic", b"com"], 1);
        let r_a = handle_dns_query(&q_a).unwrap();
        assert_eq!(&r_a[0..2], &[0xab, 0xcd]);
        assert_eq!(r_a[3] & 0x0F, 0); // RCODE=0
        assert_eq!(u16::from_be_bytes([r_a[6], r_a[7]]), 1); // ANCOUNT=1
        assert_eq!(&r_a[r_a.len() - 4..], &AP_IP);

        let q_aaaa = make_dns_query(&[b"captive", b"apple", b"com"], 28);
        let r_aaaa = handle_dns_query(&q_aaaa).unwrap();
        assert_eq!(r_aaaa[3] & 0x0F, 0); // NOERROR
        assert_eq!(u16::from_be_bytes([r_aaaa[6], r_aaaa[7]]), 0); // ANCOUNT=0
    }

    #[tokio::test]
    async fn captive_portal_redirects_probes_and_serves_wizard_root() {
        let dir = std::env::temp_dir().join(format!("jarvis-wifi-ap-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let pass_hash = bcrypt::hash("portal-secret", 4).unwrap();
        store
            .update(|s| -> std::io::Result<()> {
                s.password_hash = pass_hash;
                Ok(())
            })
            .unwrap();
        let host = crate::plugins::Host::new(dir.clone(), crate::plugins::Hooks::default());
        let proxy = crate::vpn::Proxy::new(store.clone());
        let mic = crate::audio::Mic::new(dir.join("mic.sock"), Box::new(|| 0));
        let player = crate::audio::Player::new(&dir, Box::new(|| 50), Box::new(|| 1.0));
        let leds = crate::led::Leds::new(Box::new({
            let st = store.clone();
            move || st.led_for()
        }));
        let journal = Arc::new(crate::journal::Journal::default());
        let tools = Arc::new(crate::tools::Tools::new(host.clone(), store.clone()));
        let (listener, _det) = crate::wake::Listener::new(&dir, &store, host.wake_training());
        let music = Arc::new(crate::music::Music::default());
        let timers = crate::timers::Timers::open(dir.join("timers.json"));
        let bio = Arc::new(crate::bio::BioStore::open(&dir));
        let raw_mic = crate::audio::spawn_raw_mic(dir.join("raw_mic.sock"));
        let mdns = MdnsResponder::new(store.clone());
        let maintenance = crate::web::sale_prep::MaintenanceCtx {
            store: store.clone(),
            plugins: host.clone(),
            data_dir: dir.clone(),
            sale_prep_lock: Arc::new(tokio::sync::Mutex::new(())),
        };
        let engine = Engine::new(
            tokio::runtime::Handle::current(),
            store,
            host,
            proxy,
            mic,
            player,
            leds,
            journal,
            tools,
            listener,
            dir.clone(),
            music,
            timers,
            bio,
            raw_mic,
        );
        let mgr = WifiSetupManager::new(engine, mdns, maintenance);
        mgr.inner.lock().unwrap().cached_scan = vec![
            ScanEntry {
                ssid: "HomeTest".into(),
                signal: -48,
                secured: true,
                freq: 5180,
            },
            ScanEntry {
                ssid: "Evil</script>WiFi".into(),
                signal: -62,
                secured: false,
                freq: 2437,
            },
        ];

        // allow_loopback=false должен резать 127.0.0.1 как чужую подсеть
        let denied_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let denied_addr = denied_listener.local_addr().unwrap();
        let denied_router = portal_router(mgr.clone(), false).into_make_service_with_connect_info::<SocketAddr>();
        let denied_srv = tokio::spawn(async move {
            let _ = axum::serve(denied_listener, denied_router).await;
        });
        let mut s = tokio::net::TcpStream::connect(denied_addr).await.unwrap();
        s.write_all(b"GET / HTTP/1.1\r\nHost: 192.168.4.1\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403"));
        denied_srv.abort();

        // allow_loopback=true имитирует клиента из подсети AP
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ok_router = portal_router(mgr, true).into_make_service_with_connect_info::<SocketAddr>();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, ok_router).await;
        });

        let send_http = |req: &str| {
            let req = req.to_string();
            async move {
                let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
                stream.write_all(req.as_bytes()).await.unwrap();
                let mut out = String::new();
                stream.read_to_string(&mut out).await.unwrap();
                out
            }
        };

        let probe = send_http("GET /generate_204 HTTP/1.1\r\nHost: connectivitycheck.gstatic.com\r\nConnection: close\r\n\r\n").await;
        assert!(probe.starts_with("HTTP/1.1 302"));
        assert!(probe.to_ascii_lowercase().contains("location: http://192.168.4.1/"));

        let root_foreign = send_http("GET / HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n").await;
        assert!(root_foreign.starts_with("HTTP/1.1 302"));

        let root = send_http("GET / HTTP/1.1\r\nHost: 192.168.4.1\r\nConnection: close\r\n\r\n").await;
        assert!(root.starts_with("HTTP/1.1 200"));
        assert!(root.contains("Настройка Wi-Fi · Я-Джарвис"));
        assert!(root.contains("Аккаунт Алисы и продажа"));
        assert!(root.contains("HomeTest"));
        assert!(!root.contains("Evil</script>WiFi"));
        assert!(root.contains("Evil\\u003c/script\\u003eWiFi"));

        let status = send_http("GET /setup/wifi/status HTTP/1.1\r\nHost: 192.168.4.1\r\nConnection: close\r\n\r\n").await;
        assert!(status.starts_with("HTTP/1.1 200"));
        assert!(status.contains("HomeTest"));
        assert!(status.contains("\"password_required\":true"));
        assert!(status.contains("\"panel_port\":8080"));

        let rescan = send_http("POST /setup/wifi/rescan HTTP/1.1\r\nHost: 192.168.4.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        assert!(rescan.starts_with("HTTP/1.1 200"));
        assert!(rescan.contains("HomeTest"));

        let rebind_no_confirm_body = r#"{"password":"portal-secret","confirm":false}"#;
        let rebind_no_confirm = send_http(&format!(
            "POST /setup/alice/rebind HTTP/1.1\r\nHost: 192.168.4.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            rebind_no_confirm_body.len(),
            rebind_no_confirm_body
        )).await;
        assert!(rebind_no_confirm.starts_with("HTTP/1.1 400"));

        let rebind_bad_pw_body = r#"{"password":"wrong","confirm":true}"#;
        let rebind_bad_pw = send_http(&format!(
            "POST /setup/alice/rebind HTTP/1.1\r\nHost: 192.168.4.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            rebind_bad_pw_body.len(),
            rebind_bad_pw_body
        )).await;
        assert!(rebind_bad_pw.starts_with("HTTP/1.1 403"));

        let sale_bad_pw_body = r#"{"password":"wrong","confirm":true}"#;
        let sale_bad_pw = send_http(&format!(
            "POST /setup/sale-prep HTTP/1.1\r\nHost: 192.168.4.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sale_bad_pw_body.len(),
            sale_bad_pw_body
        )).await;
        assert!(sale_bad_pw.starts_with("HTTP/1.1 403"));

        srv.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_wifi_tracker_handles_delay_busy_retry_and_reconnect() {
        let mut t = NoWifiTracker::default();
        let t0 = std::time::Instant::now();
        let delay = Duration::from_secs(120);

        assert_eq!(t.on_offline(t0, delay), NoWifiAction::Started);
        assert!(t.was_offline());
        assert_eq!(t.on_offline(t0 + Duration::from_secs(60), delay), NoWifiAction::Waiting);
        // По достижении 120 с, пока говорящий занят, не помечаем announced и повторяем
        assert_eq!(t.on_offline(t0 + Duration::from_secs(120), delay), NoWifiAction::ShouldAnnounce);
        assert_eq!(t.on_offline(t0 + Duration::from_secs(130), delay), NoWifiAction::ShouldAnnounce);
        t.mark_announced();
        assert_eq!(t.on_offline(t0 + Duration::from_secs(140), delay), NoWifiAction::AlreadyAnnounced);

        // Переподключение или AP сбрасывают таймер — следующее отключение снова предупредит через 120 с
        t.reset();
        assert!(!t.was_offline());
        let t1 = t0 + Duration::from_secs(200);
        assert_eq!(t.on_offline(t1, delay), NoWifiAction::Started);
        assert_eq!(t.on_offline(t1 + Duration::from_secs(120), delay), NoWifiAction::ShouldAnnounce);
    }

    fn test_push_nla(out: &mut Vec<u8>, nla_type: u16, payload: &[u8]) {
        let len = 4 + payload.len();
        out.extend_from_slice(&(len as u16).to_ne_bytes());
        out.extend_from_slice(&nla_type.to_ne_bytes());
        out.extend_from_slice(payload);
        let pad = (4 - (len % 4)) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    }

    fn make_bss_msg(ssid: &[u8], freq: u32, mbm: i32, cap: u16, rsn: bool) -> Vec<u8> {
        let mut ies = Vec::new();
        ies.push(0);
        ies.push(ssid.len() as u8);
        ies.extend_from_slice(ssid);
        if rsn {
            ies.extend_from_slice(&[48, 4, 1, 0, 0x00, 0x0f]);
        }
        let mut bss = Vec::new();
        test_push_nla(&mut bss, BSS_FREQUENCY, &freq.to_ne_bytes());
        test_push_nla(&mut bss, BSS_CAPABILITY, &cap.to_ne_bytes());
        test_push_nla(&mut bss, BSS_SIGNAL_MBM, &mbm.to_ne_bytes());
        test_push_nla(&mut bss, BSS_INFORMATION_ELEMENTS, &ies);
        let mut msg = Vec::new();
        test_push_nla(&mut msg, NL80211_ATTR_BSS | 0x8000, &bss);
        msg
    }

    #[test]
    fn parses_nl80211_bss_entries_and_deduplicates() {
        let m1 = make_bss_msg(b"HomeNet", 5180, -4600, 0x0411, true);
        let m2 = make_bss_msg(b"HomeNet", 2412, -6800, 0x0411, true);
        let m3 = make_bss_msg(b"GuestOpen", 2437, -6000, 0x0401, false);
        let m4 = make_bss_msg(b"", 2462, -5000, 0x0411, true);

        let entries: Vec<ScanEntry> = [&m1, &m2, &m3, &m4]
            .into_iter()
            .filter_map(|m| parse_nl80211_bss(m))
            .collect();
        assert_eq!(entries.len(), 3);
        let merged = merge_scan_entries(entries);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0], ScanEntry { ssid: "HomeNet".into(), signal: -46, secured: true, freq: 5180 });
        assert_eq!(merged[1], ScanEntry { ssid: "GuestOpen".into(), signal: -60, secured: false, freq: 2437 });
    }
}

#[cfg(test)]
mod saved_manager_portal_reservation_tests {
    use super::*;
    #[test]
    fn ap_requests_reserve_and_do_not_queue_behind_saved_switch(){
        let lock=Arc::new(tokio::sync::Mutex::new(()));
        let first=reserve_ap_active(&lock,||SetupPhase::ApActive).unwrap();
        assert!(reserve_ap_active(&lock,||SetupPhase::ApActive).is_err());
        assert!(lock.clone().try_lock_owned().is_err());
        drop(first);
        assert!(reserve_ap_active(&lock,||SetupPhase::Idle).is_err());
        assert!(reserve_ap_active(&lock,||SetupPhase::Connecting).is_err());
        let saved=lock.clone().try_lock_owned().unwrap();
        assert!(reserve_ap_active(&lock,||SetupPhase::ApActive).is_err());
        drop(saved);
        assert!(reserve_ap_active(&lock,||SetupPhase::ApActive).is_ok());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod ap_timeout_tests {
    use super::*;
    use std::{future::Future, task::{Context, Poll, Waker}};

    fn active(generation: u64) -> Mutex<Inner> {
        Mutex::new(Inner { phase: SetupPhase::ApActive, generation, ..Inner::default() })
    }

    #[tokio::test]
    async fn expired_ap_waits_for_scan_then_keeps_reservation() {
        let op_lock = tokio::sync::Mutex::new(());
        let inner = active(7);
        let scan = op_lock.lock().await;
        let wait = reserve_expired_ap(&op_lock, &inner, 7);
        tokio::pin!(wait);
        assert!(matches!(wait.as_mut().poll(&mut Context::from_waker(Waker::noop())), Poll::Pending));
        drop(scan);
        let expiration = tokio::time::timeout(Duration::from_secs(1), wait).await.unwrap().unwrap();
        assert!(op_lock.try_lock().is_err());
        drop(expiration);
        assert!(op_lock.try_lock().is_ok());
    }

    #[tokio::test]
    async fn expired_ap_rechecks_generation_and_phase_after_wait() {
        for (next_phase, next_generation) in [(SetupPhase::ApActive, 8), (SetupPhase::Idle, 7), (SetupPhase::Connecting, 7)] {
            let op_lock = tokio::sync::Mutex::new(());
            let inner = active(7);
            let operation = op_lock.lock().await;
            let wait = reserve_expired_ap(&op_lock, &inner, 7);
            tokio::pin!(wait);
            assert!(matches!(wait.as_mut().poll(&mut Context::from_waker(Waker::noop())), Poll::Pending));
            {
                let mut st = inner.lock().unwrap();
                st.phase = next_phase;
                st.generation = next_generation;
            }
            drop(operation);
            assert!(tokio::time::timeout(Duration::from_secs(1), wait).await.unwrap().is_none());
            assert!(op_lock.try_lock().is_ok());
        }
    }
}
