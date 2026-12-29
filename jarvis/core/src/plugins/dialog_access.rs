//! Разрешение плагину первым начать разговор. Хранится отдельно от настроек самого плагина.
use super::{Host, Manifest};
use serde::Deserialize;
use std::sync::{Arc, Weak};

/// Голосовая сессия может подключаться дольше, чем обновляется плагин.
/// Разрешения проверяем и перед отправкой уже накопленного звука.
#[derive(Clone)]
pub(crate) struct PromptAccess {
    host: Weak<Host>,
    plugin: String,
}

impl PromptAccess {
    pub(crate) fn new(host: &Arc<Host>, plugin: &str) -> Self {
        Self { host: Arc::downgrade(host), plugin: plugin.into() }
    }

    pub(crate) fn revoked(&self) -> bool {
        !self.host.upgrade().is_some_and(|host| host.dialog_prompt_allowed(&self.plugin))
    }
}

/// Провайдер может вернуть в ошибке отклонённые инструкции. Для диагностики
/// оставляем тип ошибки и рекомендацию, но не текст ответа сервера.
pub(crate) fn provider_message(
    access: Option<&PromptAccess>, failure: &mut crate::voice_error::VoiceFailure, raw: &str,
) -> String {
    if access.is_none() { return raw.to_owned(); }
    failure.detail = format!("Голосовой движок вернул ошибку ({})", failure.code());
    failure.detail.clone()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub allowed: bool,
}

fn has(m: &Manifest, right: &str) -> bool { m.permissions.iter().any(|p| p == right) }

/// Плагин сам говорит первую фразу и слушает ответ (`dialog.start`).
fn declared(m: &Manifest) -> bool {
    (m.kind == "lua" || (m.kind == "rust" && m.api == 2)) && has(m, "dialog.start")
}

/// Плагин включает микрофон после своего объявления (`dialog.listen`).
fn listen_declared(m: &Manifest) -> bool {
    m.kind == "rust" && m.api == 2 && has(m, "dialog") && has(m, "dialog.listen")
}

fn prompt_declared(m: &Manifest) -> bool {
    declared(m) && m.permissions.iter().any(|p| p == "dialog.prompt")
}

impl Host {
    /// Проверяем и право в манифесте, и согласие владельца колонки.
    pub fn dialog_start_allowed(&self, id: &str) -> bool {
        let g = self.inner.lock().unwrap();
        g.plugins.get(id).is_some_and(|p| declared(&p.manifest))
            && g.state.get(id).is_some_and(|s| s.enabled && !s.removed && s.dialog_start_allowed)
    }

    /// То же согласие для `dialog.listen`: для хозяина колонки это одно и то же — плагин начинает разговор сам.
    pub fn dialog_listen_allowed(&self, id: &str) -> bool {
        let g = self.inner.lock().unwrap();
        g.plugins.get(id).is_some_and(|p| listen_declared(&p.manifest))
            && g.state.get(id).is_some_and(|s| s.enabled && !s.removed && s.dialog_start_allowed)
    }

    pub fn set_dialog_start_allowed(&self, id: &str, allowed: bool) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let plugin = g.plugins.get(id).ok_or("Плагин удалён")?;
        let mut state = g.state.get(id).cloned().ok_or("Нет состояния плагина")?;
        if allowed && (!(declared(&plugin.manifest) || listen_declared(&plugin.manifest)) || !state.enabled || state.removed) {
            return Err("Включите плагин с разрешением dialog.start или dialog.listen".into());
        }
        state.dialog_start_allowed = allowed;
        self.save_voice_access(&mut g, id, state)
    }

    /// Отдельное согласие на инструкции для голосового разговора.
    pub fn dialog_prompt_allowed(&self, id: &str) -> bool {
        let g = self.inner.lock().unwrap();
        g.plugins.get(id).is_some_and(|p| prompt_declared(&p.manifest))
            && g.state.get(id).is_some_and(|s| s.enabled && !s.removed && s.dialog_start_allowed && s.dialog_prompt_allowed)
    }

    pub fn set_dialog_prompt_allowed(&self, id: &str, allowed: bool) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let plugin = g.plugins.get(id).ok_or("Плагин удалён")?;
        let mut state = g.state.get(id).cloned().ok_or("Нет состояния плагина")?;
        if allowed && (!prompt_declared(&plugin.manifest) || !state.enabled || state.removed) {
            return Err("Включите плагин с разрешениями dialog.start и dialog.prompt".into());
        }
        state.dialog_prompt_allowed = allowed;
        self.save_voice_access(&mut g, id, state)
    }
}

#[cfg(test)]
mod listen_tests {
    use super::*;

    #[test]
    fn only_rpc_plugins_with_both_rights_may_ask_to_listen() {
        let plugin = |kind: &str, api, rights: &[&str]| Manifest {
            kind: kind.into(), api, permissions: rights.iter().map(|r| r.to_string()).collect(), ..Default::default()
        };
        assert!(listen_declared(&plugin("rust", 2, &["dialog", "dialog.listen"])));
        assert!(!listen_declared(&plugin("rust", 2, &["dialog.listen"])));
        assert!(!listen_declared(&plugin("rust", 2, &["dialog", "say"])));
        assert!(!listen_declared(&plugin("rust", 1, &["dialog", "dialog.listen"])));
        assert!(!listen_declared(&plugin("lua", 0, &["dialog", "dialog.listen"])));
        // Право слушать не даёт права говорить от первого лица и наоборот.
        assert!(!declared(&plugin("rust", 2, &["dialog", "dialog.listen"])));
        assert!(!listen_declared(&plugin("rust", 2, &["dialog.start"])));
    }
}

#[cfg(all(test, feature = "lua"))]
mod tests {
    use super::*;
    use crate::plugins::Hooks;
    use serde_json::json;

    #[tokio::test]
    async fn consent_is_explicit_persisted_and_revocable() {
        let dir = std::env::temp_dir().join(format!("dialog-access-{}", crate::settings::rand_hex(8)));
        let path = dir.join("plugins").join("talker");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("plugin.json"), json!({
            "id": "talker", "name": "talker", "kind": "lua", "category": "fun",
            "main": "main.lua", "permissions": ["dialog.start", "dialog.prompt"]
        }).to_string()).unwrap();
        std::fs::write(path.join("main.lua"), "return {}").unwrap();
        let plain = dir.join("plugins").join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(plain.join("plugin.json"), json!({
            "id": "plain", "name": "plain", "kind": "lua", "category": "fun", "main": "main.lua"
        }).to_string()).unwrap();
        std::fs::write(plain.join("main.lua"), "return {}").unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let access = PromptAccess::new(&host, "talker");
        assert!(access.revoked());
        assert!(!host.dialog_start_allowed("talker"));
        assert!(!host.dialog_prompt_allowed("talker"));
        assert!(!host.dialog_start_allowed("missing"));
        assert!(!host.dialog_start_allowed("plain"));
        assert!(host.set_dialog_start_allowed("plain", true).is_err());
        assert!(host.set_dialog_prompt_allowed("plain", true).is_err());
        assert!(host.set_dialog_start_allowed("missing", true).is_err());
        host.set_dialog_start_allowed("talker", true).unwrap();
        host.set_dialog_prompt_allowed("talker", true).unwrap();
        assert!(!access.revoked());
        assert!(host.dialog_start_allowed("talker"));
        assert!(host.dialog_prompt_allowed("talker"));
        host.set_enabled("talker", false).await.unwrap();
        assert!(access.revoked());
        assert!(!host.dialog_start_allowed("talker"));
        assert!(!host.dialog_prompt_allowed("talker"));
        host.set_enabled("talker", true).await.unwrap();
        assert!(host.dialog_start_allowed("talker"));
        assert!(host.dialog_prompt_allowed("talker"));
        host.stop("talker").await;
        host.stop("plain").await;
        drop(host);

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        assert!(host.dialog_start_allowed("talker"));
        assert!(host.dialog_prompt_allowed("talker"));
        host.set_dialog_start_allowed("talker", false).unwrap();
        assert!(!host.dialog_prompt_allowed("talker"));
        host.set_dialog_prompt_allowed("talker", false).unwrap();
        assert!(!host.dialog_start_allowed("talker"));
        assert!(!host.dialog_prompt_allowed("talker"));
        host.stop("talker").await;
        host.stop("plain").await;
        drop(host);

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        assert!(!host.dialog_start_allowed("talker"));
        host.uninstall("talker").await.unwrap();
        host.uninstall("plain").await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
