//! VPN по подключениям: туннель держит плагин «VPN» (локальный SOCKS5 с паролем), ядро только знает,
//! куда ходить. Подключение с галочкой «через VPN» при недоступном туннеле НИКОГДА не идёт напрямую.

use crate::{plugins::Host, settings::Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

pub const VPN_MISSING: &str = "VPN теперь отдельный плагин: поставьте «VPN» на странице «Плагины»";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Tunnel {
    pub socks: String,
    pub user: String,
    pub pass: String,
    pub udp: bool,
    pub info: Option<Value>,
}

impl Tunnel {
    fn valid(&self) -> bool {
        self.socks
            .parse::<SocketAddr>()
            .is_ok_and(|a| a.ip().is_loopback() && a.port() > 0)
            && (1..=255).contains(&self.user.len())
            && (1..=255).contains(&self.pass.len())
    }
}

#[derive(Default)]
struct St {
    link: String,
    tun: Option<Tunnel>,
    err: String,
    cleared: bool,
    removed: bool,
}

pub struct Proxy {
    st: RwLock<St>,
    store: Store,
    refresh_lock: tokio::sync::Mutex<()>,
    notify: tokio::sync::Notify,
}

/// Куда ходить подключению: напрямую, через туннель или никуда (с причиной).
pub enum Route {
    Direct,
    Tunnel(Tunnel),
    Blocked(String),
}

impl Proxy {
    pub fn new(store: Store) -> Arc<Proxy> {
        Arc::new(Proxy {
            st: RwLock::default(),
            store,
            refresh_lock: tokio::sync::Mutex::new(()),
            notify: tokio::sync::Notify::new(),
        })
    }

    pub fn route(&self, svc: &str) -> Route {
        let (use_vpn, link) = self.store.with(|s| {
            (
                svc.is_empty() || crate::web::state::use_vpn(s, svc),
                s.vless.trim().to_string(),
            )
        });
        let st = self.st.read().unwrap();
        if !use_vpn || link.is_empty() {
            return Route::Direct;
        }
        if st.link != link {
            return Route::Blocked("VPN применяет настройки".into());
        }
        if st.removed {
            return Route::Direct;
        }
        match &st.tun {
            Some(t) => Route::Tunnel(t.clone()),
            None => Route::Blocked(if st.err.is_empty() {
                "плагин VPN запускается".into()
            } else {
                st.err.clone()
            }),
        }
    }

    /// Ответ сервиса ядра «network» для плагина: {} — напрямую, {socks,user,pass} — через туннель, {error}.
    pub fn network_reply(&self, svc: &str) -> Value {
        match self.route(svc) {
            Route::Direct => json!({}),
            Route::Tunnel(t) => json!({"socks": t.socks, "user": t.user, "pass": t.pass, "udp":t.udp}),
            Route::Blocked(why) => json!({"error": why}),
        }
    }

    /// Плагин VPN удалён, сервисы ходят напрямую.
    pub fn removed(&self) -> bool {
        self.st.read().unwrap().removed
    }

    pub fn status(&self) -> (Option<Value>, String) {
        let st = self.st.read().unwrap();
        (st.tun.as_ref().and_then(|t| t.info.clone()), st.err.clone())
    }

    /// Свериться со ссылкой из настроек и плагином VPN.
    pub async fn refresh(&self, host: &Host) {
        let _lock = self.refresh_lock.lock().await;
        self.refresh_inner(host).await;
    }

    /// Проверка принадлежит провайдеру; неподдержанная ссылка не заменяет рабочую.
    pub async fn set_link(&self, host: &Host, link: &str) -> Result<(), String> {
        let _lock = self.refresh_lock.lock().await;
        let link = link.trim();
        if !link.is_empty() {
            vpn_provider(host)?
                .request("vpn.validate", json!({"link":link}), Duration::from_secs(5))
                .await?;
        }
        self.store
            .update(|s| -> Result<(), std::io::Error> {
                s.vless = link.to_string();
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        if link.is_empty() {
            self.st.write().unwrap().cleared = false;
        }
        self.refresh_inner(host).await;
        self.notify.notify_one();
        Ok(())
    }

    async fn refresh_inner(&self, host: &Host) {
        let link = self.store.with(|s| s.vless.trim().to_string());
        if link.is_empty()
            && self.st.read().unwrap().cleared
        {
            return;
        }
        // Плагин VPN удалил сам пользователь: сохранённая ссылка не должна блокировать сеть.
        // Ссылку и переключатели не трогаем — пригодятся, если плагин вернут.
        let removed = !link.is_empty() && provider_removed(host);
        let (tun, err, cleared) = if removed {
            (None, String::new(), false)
        } else if link.is_empty() {
            // Clearing the link also closes the module's listener and active streams.
            if let Ok(provider) = vpn_provider(host) {
                let _ = provider
                    .request("vpn", json!({"link":""}), Duration::from_secs(5))
                    .await;
            }
            (None, String::new(), true)
        } else {
            match vpn_provider(host) {
                Err(why) => (None, why, false),
                Ok(n) => match n
                    .request("vpn", json!({"link": link}), Duration::from_secs(5))
                    .await
                {
                    Ok(v) => match serde_json::from_value::<Tunnel>(v) {
                        Ok(t) if t.valid() => (Some(t), String::new(), false),
                        _ => (
                            None,
                            "плагин VPN вернул неправильный локальный SOCKS".into(),
                            false,
                        ),
                    },
                    Err(e) => (None, e, false),
                },
            }
        };
        let mut st = self.st.write().unwrap();
        st.link = link;
        st.tun = tun;
        st.err = err;
        st.cleared = cleared;
        st.removed = removed;
    }

    pub async fn run(self: Arc<Self>, host: Arc<Host>) {
        let mut next_failover_check = Instant::now();
        let mut offset = 0;
        loop {
            self.refresh(&host).await;
            let should_check = Instant::now() >= next_failover_check
                && self.st.read().unwrap().tun.as_ref().and_then(|t| t.info.as_ref())
                    .and_then(|info| info.get("tcp_tunnel_health")).is_some_and(tunnel_setup_failed);
            if should_check {
                next_failover_check = Instant::now() + Duration::from_secs(60);
                self.check_failover(&host, &mut offset).await;
            }
            let delay = {
                let st = self.st.read().unwrap();
                if st.link.is_empty() {
                    Duration::from_secs(60)
                } else if st.tun.is_some() {
                    Duration::from_secs(30)
                } else {
                    Duration::from_secs(3)
                }
            };
            tokio::select! {
                _ = self.notify.notified() => {}
                _ = host.vpn_changed.notified() => {}
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }

    async fn check_failover(&self, host: &Host, offset: &mut usize) {
        let (active, candidates) = self.store.with(|s| (s.vless.clone(), failover_candidates(s)));
        if candidates.is_empty() {
            return;
        }
        let Ok(provider) = vpn_provider(host) else { return };
        // A service-specific failure is insufficient to switch networks.
        for _ in 0..2 {
            if probe_node(&provider, &active).await != Some(false) {
                return;
            }
        }

        let count = candidates.len().min(4);
        let start = *offset % candidates.len();
        *offset = start + count;
        for link in candidates.iter().cycle().skip(start).take(count) {
            if probe_node(&provider, link).await != Some(true) {
                continue;
            }
            let _lock = self.refresh_lock.lock().await;
            // A user could have changed the selection, TLS profile or list during the probes.
            let result = self.store.update(|s| -> std::io::Result<()> {
                if s.vless != active || !failover_candidates(s).contains(link) {
                    return Err(std::io::Error::other("VPN settings changed"));
                }
                s.vless.clone_from(link);
                Ok(())
            });
            if result.is_err() {
                return;
            }
            self.refresh_inner(host).await;
            if self.st.read().unwrap().tun.is_some() {
                log::info!("VPN: выбран доступный резервный сервер");
            } else {
                let restored = self.store.update(|s| -> std::io::Result<()> {
                    if s.vless != *link {
                        return Err(std::io::Error::other("VPN settings changed"));
                    }
                    s.vless.clone_from(&active);
                    Ok(())
                });
                if restored.is_ok() {
                    self.refresh_inner(host).await;
                }
                log::warn!("VPN: не удалось применить резервный сервер");
            }
            return;
        }
    }
}

fn tunnel_setup_failed(health: &Value) -> bool {
    matches!(health["status"].as_str(), Some("setup_failed" | "setup_timeout"))
        && health["age_ms"].as_u64().is_some_and(|age| age < 90_000)
}

fn failover_candidates(s: &crate::settings::Settings) -> Vec<String> {
    if !s.vpn_auto_switch || s.vless.trim().is_empty() {
        return Vec::new();
    }
    let active = s.vless.trim();
    let Some(sub) = s.vpn_subscriptions.iter().find(|sub| sub.nodes.iter().any(|node| {
        crate::vpn_sub::effective_link(&node.link, sub.fingerprint) == active
    })) else { return Vec::new() };
    sub.nodes.iter().filter(|node| node.supported)
        .map(|node| crate::vpn_sub::effective_link(&node.link, sub.fingerprint))
        .filter(|link| link != active)
        .map(std::borrow::Cow::into_owned)
        .collect()
}

async fn probe_node(provider: &crate::plugins::Runtime, link: &str) -> Option<bool> {
    let value = provider.request("vpn.probe", json!({"link": link, "timeout_ms": 4500}), Duration::from_secs(6)).await.ok()?;
    if !matches!(value["mode"].as_str(), Some("vless" | "hysteria2" | "balancer")) {
        return None;
    }
    Some(value["ok"].as_bool()? && value["code"] == 204)
}

/// Официальный плагин VPN удалён руками, и другого провайдера нет. Сломанный, выключенный или ещё не
/// восстановленный из копии плагин сюда не попадает: тогда мимо туннеля не ходим.
fn provider_removed(host: &Host) -> bool {
    let g = host.inner.lock().unwrap();
    !g.plugins.contains_key("vpn") && g.state.get("vpn").is_some_and(|s| s.removed)
}

/// Включённый плагин с provides "vpn"; официальный «vpn» побеждает.
pub(crate) fn vpn_provider(host: &Host) -> Result<crate::plugins::Runtime, String> {
    let g = host.inner.lock().unwrap();
    let dedicated = g.plugins.contains_key("vpn") || g.state.get("vpn").is_some_and(|s| s.removed);
    let mut chosen: Option<&crate::plugins::Plugin> = None;
    let mut disabled = false;
    for p in g.plugins.values().filter(|p| p.manifest.provides("vpn")) {
        if dedicated && p.manifest.id != "vpn" {
            continue;
        }
        let st = g.state.get(&p.manifest.id);
        let on = st.is_some_and(|s| s.enabled && !s.removed);
        if !on {
            disabled |= st.is_some_and(|s| !s.removed);
            continue;
        }
        if chosen.is_none_or(|c| {
            p.manifest.id == "vpn" || (c.manifest.id != "vpn" && p.manifest.id < c.manifest.id)
        }) {
            chosen = Some(p);
        }
    }
    let Some(p) = chosen else {
        return Err(if disabled {
            "Плагин VPN выключен — включите его на странице «Плагины»".into()
        } else {
            VPN_MISSING.into()
        });
    };
    p.rt.as_ref()
        .filter(|runtime| runtime.is_service())
        .cloned()
        .ok_or_else(|| "плагин VPN запускается".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failover_is_opt_in_and_stays_within_the_selected_group() {
        use crate::settings::{Settings, VpnSubNode, VpnSubscription};
        let preferred = "vless://preferred.example.org";
        let reserve = "vless://reserve.example.org";
        let node = |link: &str, supported| VpnSubNode { link: link.into(), supported, ..Default::default() };
        let mut settings = Settings {
            vless: preferred.into(),
            vpn_subscriptions: vec![
                VpnSubscription { nodes: vec![node(preferred, true), node(reserve, true), node("vless://unsupported.example.org", false)], ..Default::default() },
                VpnSubscription { nodes: vec![node("vless://unrelated.example.org", true)], ..Default::default() },
            ],
            ..Default::default()
        };
        assert!(failover_candidates(&settings).is_empty());
        settings.vpn_auto_switch = true;
        assert_eq!(failover_candidates(&settings), [reserve]);
        settings.vless = "vless://custom.example.org".into();
        assert!(failover_candidates(&settings).is_empty());
        assert!(tunnel_setup_failed(&json!({"status":"setup_timeout","age_ms":120})));
        assert!(!tunnel_setup_failed(&json!({"status":"setup_failed","age_ms":90_000})));
        assert!(!tunnel_setup_failed(&json!({"status":"traffic_ok","age_ms":120})));
    }

    #[cfg(feature = "vpn")]
    #[tokio::test]
    async fn rust_module_route_settings_and_plugin_shutdown() {
        use tokio::io::AsyncReadExt;
        tokio::time::timeout(Duration::from_secs(5), async {
            let dir =
                std::env::temp_dir().join(format!("jarvis-vpn-{}", crate::settings::rand_hex(6)));
            std::fs::create_dir_all(&dir).unwrap();
            let store = Store::open(dir.join("settings.json")).unwrap();
            let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
            host.install_module("vpn").await.unwrap();
            let proxy = Proxy::new(store.clone());
            let link = "vless://00112233-4455-6677-8899-aabbccddeeff@127.0.0.1:443";
            proxy.set_link(&host, link).await.unwrap();
            let Route::Tunnel(tunnel) = proxy.route("openai") else {
                panic!("Rust tunnel must be selected");
            };
            let mut pending = tokio::net::TcpStream::connect(&tunnel.socks).await.unwrap();
            assert!(
                proxy
                    .set_link(&host, &format!("{link}?security=reality"))
                    .await
                    .unwrap_err()
                    .contains("REALITY")
            );
            assert_eq!(store.with(|s| s.vless.clone()), link);
            let Route::Tunnel(same) = proxy.route("openai") else {
                panic!()
            };
            assert_eq!(same, tunnel);
            proxy.set_link(&host, "").await.unwrap();
            assert!(matches!(proxy.route("openai"), Route::Direct));
            assert!(matches!(pending.read_u8().await, Err(_)));
            assert!(tokio::net::TcpStream::connect(&tunnel.socks).await.is_err());
            proxy.set_link(&host, link).await.unwrap();
            let Route::Tunnel(tunnel) = proxy.route("openai") else {
                panic!()
            };
            let mut pending = tokio::net::TcpStream::connect(&tunnel.socks).await.unwrap();
            host.set_enabled("vpn", false).await.unwrap();
            assert!(pending.read_u8().await.is_err());
            assert!(tokio::net::TcpStream::connect(&tunnel.socks).await.is_err());
            proxy.refresh(&host).await;
            assert!(matches!(proxy.route("openai"), Route::Blocked(_)));
            assert!(proxy.set_link(&host, link).await.is_err());
            host.uninstall("vpn").await.unwrap();
            assert!(vpn_provider(&host).is_err());
            assert_eq!(store.with(|s| s.vless.clone()), link);
            proxy.refresh(&host).await;
            // Обычный (не официальный) плагин не оставляет отметки «удалён» — остаёмся закрытыми.
            assert!(matches!(proxy.route("openai"), Route::Blocked(_)));
            host.inner.lock().unwrap().state.insert("vpn".into(), crate::plugins::PluginState { removed: true, official: true, ..Default::default() });
            proxy.refresh(&host).await;
            assert!(matches!(proxy.route("openai"), Route::Direct));
            assert!(proxy.removed() && proxy.status().1.is_empty());
            proxy.set_link(&host, "").await.unwrap();
            assert_eq!(dir.parent(), Some(std::env::temp_dir().as_path()));
            assert!(
                dir.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("jarvis-vpn-")
            );
            std::fs::remove_dir_all(dir).unwrap();
        })
        .await
        .unwrap();
    }
    /// Плагин перезапустили или обновили: адрес туннеля уже другой, старый нельзя держать до сверки по таймеру.
    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn restarted_plugin_drops_the_old_address_at_once() {
        let dir = std::env::temp_dir().join(format!("jarvis-vpn-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins").join("my-vpn");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.json"), json!({"id":"my-vpn","name":"VPN","version":"1","kind":"lua","main":"main.lua"}).to_string()).unwrap();
        std::fs::write(plugin.join("main.lua"), "return {}").unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        store.update(|s| -> Result<(), std::io::Error> {
            s.vless = "vless://first".into();
            s.vpn.insert("openai".into(), true);
            Ok(())
        }).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        // Манифест с "vpn" принимается только от официального плагина, здесь важен сам перезапуск.
        host.inner.lock().unwrap().plugins.get_mut("my-vpn").unwrap().manifest.provides = vec!["vpn".into()];
        host.set_enabled("my-vpn", true).await.unwrap();
        let proxy = Proxy::new(store);
        let run = tokio::spawn(proxy.clone().run(host.clone()));
        // Первая сверка прошла, следующая по таймеру через 3 секунды.
        tokio::time::sleep(Duration::from_millis(200)).await;
        for on in [false, true] {
            proxy.st.write().unwrap().tun = Some(Tunnel { socks: "127.0.0.1:1080".into(), user: "u".into(), pass: "p".into(), ..Default::default() });
            host.set_enabled("my-vpn", on).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(matches!(proxy.route("openai"), Route::Blocked(_)), "ядро держит старый адрес туннеля, плагин включён: {on}");
        }
        run.abort();
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn changed_or_starting_vpn_never_uses_direct_or_old_route() {
        let dir = std::env::temp_dir().join(format!("jarvis-vpn-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        store
            .update(|s| -> Result<(), std::io::Error> {
                s.vless = "vless://first".into();
                s.vpn.insert("yandex".into(), true);
                Ok(())
            })
            .unwrap();
        let proxy = Proxy::new(store.clone());
        assert!(matches!(proxy.route("yandex"), Route::Blocked(_)));
        {
            let mut st = proxy.st.write().unwrap();
            st.link = "vless://first".into();
            st.tun = Some(Tunnel {
                socks: "127.0.0.1:1080".into(),
                user: "u".into(),
                pass: "p".into(),
                udp: true,
                info: None,
            });
        }
        assert!(matches!(proxy.route("yandex"), Route::Tunnel(_)));
        store
            .update(|s| -> Result<(), std::io::Error> {
                s.vless = "vless://second".into();
                Ok(())
            })
            .unwrap();
        assert!(matches!(proxy.route("yandex"), Route::Blocked(_)));
        store
            .update(|s| -> Result<(), std::io::Error> {
                s.vpn.insert("yandex".into(), false);
                Ok(())
            })
            .unwrap();
        assert!(matches!(proxy.route("yandex"), Route::Direct));
        store
            .update(|s| -> Result<(), std::io::Error> {
                s.vpn.insert("yandex".into(), true);
                s.vless.clear();
                Ok(())
            })
            .unwrap();
        assert!(matches!(proxy.route("yandex"), Route::Direct));
        assert_eq!(dir.parent(), Some(std::env::temp_dir().as_path()));
        assert!(
            dir.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("jarvis-vpn-")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
