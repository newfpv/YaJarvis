//! Разрешение плагину первым начать разговор. Хранится отдельно от настроек самого плагина.
use super::{Host, Manifest, Runtime};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Максимальное время одного захвата голосовых команд плагином.
pub(crate) const MAX_CAPTURE_SECS: u64 = 300;
const CAPTURE_REPLY_TIMEOUT: Duration = Duration::from_secs(4);

/// Временный приоритет голосовых команд для активного сценария плагина.
#[derive(Clone, Debug)]
pub(crate) struct CaptureLease {
    pub plugin: String,
    runtime: u64,
    pub id: String,
    pub expires: Instant,
}

/// Дополнительные возможности одного разговора с инструкциями плагина.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PromptOptions {
    pub memory: bool,
    pub tools: bool,
}

impl PromptOptions {
    /// Отсутствие или nil сохраняет прежний изолированный режим.
    pub fn parse(value: Option<&Value>) -> Result<Self, ()> {
        match value {
            None | Some(Value::Null) => Ok(Self::default()),
            Some(value @ Value::Object(_)) => serde_json::from_value(value.clone()).map_err(|_| ()),
            _ => Err(()),
        }
    }
}

/// Голосовая сессия может подключаться дольше, чем обновляется плагин.
/// Разрешения проверяем и перед отправкой уже накопленного звука.
#[derive(Clone)]
pub(crate) struct PromptAccess {
    host: Weak<Host>,
    plugin: String,
    options: PromptOptions,
    closed: Arc<AtomicBool>,
}

impl PromptAccess {
    pub(crate) fn new(host: &Arc<Host>, plugin: &str, options: PromptOptions) -> Self {
        Self { host: Arc::downgrade(host), plugin: plugin.into(), options, closed: Arc::default() }
    }

    pub(crate) fn options(&self) -> PromptOptions { self.options }
    pub(crate) fn plugin(&self) -> &str { &self.plugin }

    /// Запрос инструмента может пережить голосовую сессию.
    pub(crate) fn close(&self) { self.closed.store(true, Ordering::SeqCst); }

    pub(crate) fn revoked(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
            || !self.host.upgrade().is_some_and(|host| host.dialog_prompt_options_allowed(&self.plugin, self.options))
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

/// Плагин может временно перехватывать голосовые команды во время своего сценария.
fn capture_declared(m: &Manifest) -> bool {
    (m.kind == "lua" || (m.kind == "rust" && m.api == 2))
        && has(m, "dialog.capture")
        && has(m, "commands")
}

enum Recipient {
    Rpc(jarvis_plugin_sdk::process::rpc::Peer),
    #[cfg(feature = "lua")]
    Lua(Arc<super::lua::Script>),
}

// Pin the connection before dispatch. A Process may reconnect between any two calls.
fn recipient(g: &super::Inner, plugin: &str) -> Option<(u64, Recipient)> {
    let p = g.plugins.get(plugin)?;
    let st = g.state.get(plugin)?;
    if !st.enabled || st.removed || !st.dialog_capture_allowed || !capture_declared(&p.manifest) {
        return None;
    }
    match p.rt.as_ref().filter(|rt| rt.running())? {
        Runtime::Process(rt) => {
            let (peer, session) = rt.peer()?;
            peer.running().then(|| (session.runtime_id(), Recipient::Rpc(peer)))
        }
        Runtime::Official(rt) if rt.is_api2() && st.official => Some((rt.runtime_id, Recipient::Rpc(rt.peer()))),
        #[cfg(feature = "lua")]
        Runtime::Lua(rt) => Some((rt.ring.runtime_id(), Recipient::Lua(rt.clone()))),
        _ => None,
    }
}

fn current(g: &super::Inner, lease: &CaptureLease) -> Option<Recipient> {
    if Instant::now() >= lease.expires { return None; }
    let (runtime, target) = recipient(g, &lease.plugin)?;
    (runtime == lease.runtime).then_some(target)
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
        if !allowed {
            state.dialog_memory_allowed = false;
            state.dialog_tools_allowed = false;
        }
        self.save_voice_access(&mut g, id, state)
    }

    /// Отдельное согласие на инструкции для голосового разговора.
    #[cfg(test)]
    pub fn dialog_prompt_allowed(&self, id: &str) -> bool {
        self.dialog_prompt_options_allowed(id, PromptOptions::default())
    }

    /// Проверяем все запрошенные возможности вместе с родительскими правами.
    pub fn dialog_prompt_options_allowed(&self, id: &str, options: PromptOptions) -> bool {
        let g = self.inner.lock().unwrap();
        let Some(plugin) = g.plugins.get(id) else { return false };
        let Some(state) = g.state.get(id) else { return false };
        prompt_declared(&plugin.manifest) && state.enabled && !state.removed
            && state.dialog_start_allowed && state.dialog_prompt_allowed
            && (!options.memory || (has(&plugin.manifest, "dialog.memory") && state.dialog_memory_allowed))
            && (!options.tools || (has(&plugin.manifest, "dialog.tools") && state.dialog_tools_allowed))
    }

    pub fn set_dialog_memory_allowed(&self, id: &str, allowed: bool) -> Result<(), String> {
        self.set_dialog_extra_allowed(id, allowed, true)
    }

    pub fn set_dialog_tools_allowed(&self, id: &str, allowed: bool) -> Result<(), String> {
        self.set_dialog_extra_allowed(id, allowed, false)
    }

    fn set_dialog_extra_allowed(&self, id: &str, allowed: bool, memory: bool) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let plugin = g.plugins.get(id).ok_or("Плагин удалён")?;
        let mut state = g.state.get(id).cloned().ok_or("Нет состояния плагина")?;
        let right = if memory { "dialog.memory" } else { "dialog.tools" };
        if allowed && (!prompt_declared(&plugin.manifest) || !has(&plugin.manifest, right)
            || !state.enabled || state.removed || !state.dialog_start_allowed || !state.dialog_prompt_allowed)
        {
            return Err("Разрешите плагину начать разговор и задать его стиль".into());
        }
        if memory { state.dialog_memory_allowed = allowed; } else { state.dialog_tools_allowed = allowed; }
        self.save_voice_access(&mut g, id, state)
    }

    pub fn set_dialog_prompt_allowed(&self, id: &str, allowed: bool) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let plugin = g.plugins.get(id).ok_or("Плагин удалён")?;
        let mut state = g.state.get(id).cloned().ok_or("Нет состояния плагина")?;
        if allowed && (!prompt_declared(&plugin.manifest) || !state.enabled || state.removed) {
            return Err("Включите плагин с разрешениями dialog.start и dialog.prompt".into());
        }
        state.dialog_prompt_allowed = allowed;
        if !allowed {
            state.dialog_memory_allowed = false;
            state.dialog_tools_allowed = false;
        }
        self.save_voice_access(&mut g, id, state)
    }

    /// Отдельное согласие владельца на временный приоритет голосовых команд (`dialog.capture`).
    pub fn dialog_capture_allowed(&self, id: &str) -> bool {
        let g = self.inner.lock().unwrap();
        g.plugins.get(id).is_some_and(|p| capture_declared(&p.manifest))
            && g.state.get(id).is_some_and(|s| s.enabled && !s.removed && s.dialog_capture_allowed)
    }

    pub fn set_dialog_capture_allowed(&self, id: &str, allowed: bool) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let plugin = g.plugins.get(id).ok_or("Плагин удалён")?;
        let mut state = g.state.get(id).cloned().ok_or("Нет состояния плагина")?;
        if allowed && (!capture_declared(&plugin.manifest) || !state.enabled || state.removed) {
            return Err("Включите плагин с разрешениями dialog.capture и commands".into());
        }
        state.dialog_capture_allowed = allowed;
        self.save_voice_access(&mut g, id, state)?;
        if !allowed && g.capture.as_ref().is_some_and(|c| c.plugin == id) {
            g.capture = None;
        }
        Ok(())
    }

    pub(super) fn clear_runtime_capture(&self, runtime: u64) {
        let mut g = self.inner.lock().unwrap();
        if g.capture.as_ref().is_some_and(|c| c.runtime == runtime) {
            g.capture = None;
        }
    }

    pub(super) fn dialog_capture(&self, plugin: &str, runtime: u64, id: &str, timeout_s: u64) -> Result<bool, String> {
        if id.trim().is_empty() || id.len() > 160 || id.chars().any(char::is_control) {
            return Err("Нужен идентификатор захвата до 160 байт".into());
        }
        if !(1..=MAX_CAPTURE_SECS).contains(&timeout_s) {
            return Err(format!("timeout_s должен быть от 1 до {MAX_CAPTURE_SECS} секунд"));
        }
        let mut g = self.inner.lock().unwrap();
        if recipient(&g, plugin).is_none_or(|(owner, _)| owner != runtime) {
            return Ok(false);
        }
        if g.capture.as_ref().is_some_and(|c| c.runtime != runtime && current(&g, c).is_some()) {
            return Ok(false);
        }
        g.capture = Some(Arc::new(CaptureLease {
            plugin: plugin.into(), runtime, id: id.into(),
            expires: Instant::now() + Duration::from_secs(timeout_s),
        }));
        Ok(true)
    }

    pub(super) fn dialog_release(&self, plugin: &str, runtime: u64, id: Option<&str>) -> bool {
        let mut g = self.inner.lock().unwrap();
        if g.capture.as_ref().is_some_and(|c| {
            c.plugin == plugin && c.runtime == runtime && id.is_none_or(|wanted| c.id == wanted)
        }) {
            g.capture = None;
        }
        true
    }

    pub async fn voice_captured_command(&self, text: &str, profile: &str) -> Option<(String, String)> {
        let (lease, target) = {
            let mut g = self.inner.lock().unwrap();
            let lease = g.capture.clone()?;
            let Some(target) = current(&g, &lease) else {
                g.capture = None;
                return None;
            };
            (lease, target)
        };
        let req = json!({
            "source": "assistant", "capture_id": lease.id,
            "text": crate::fastcmd::norm_text(text), "profile": profile,
        });
        let reply = match target {
            Recipient::Rpc(peer) => peer.call("voice.command", req, CAPTURE_REPLY_TIMEOUT).await,
            #[cfg(feature = "lua")]
            Recipient::Lua(vm) => vm.voice_command(req, CAPTURE_REPLY_TIMEOUT).await,
        }.ok()?;
        // A release/reacquire with the same scenario id also invalidates the old answer.
        let g = self.inner.lock().unwrap();
        if !g.capture.as_ref().is_some_and(|c| Arc::ptr_eq(c, &lease)) { return None; }
        current(&g, &lease)?;
        let fallback = match reply["status"].as_str()? {
            "handled" => "Выполнено",
            "failed" => "Команда не выполнена",
            _ => return None,
        };
        Some((lease.plugin.clone(), reply["answer"].as_str().unwrap_or(fallback).chars().take(250).collect()))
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
            "main": "main.lua", "permissions": ["dialog.start", "dialog.prompt", "dialog.memory", "dialog.tools"]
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
        let access = PromptAccess::new(&host, "talker", PromptOptions::default());
        assert!(access.revoked());
        assert!(!host.dialog_start_allowed("talker"));
        assert!(!host.dialog_prompt_allowed("talker"));
        assert!(!host.dialog_start_allowed("missing"));
        assert!(!host.dialog_start_allowed("plain"));
        assert!(host.set_dialog_start_allowed("plain", true).is_err());
        assert!(host.set_dialog_prompt_allowed("plain", true).is_err());
        assert!(host.set_dialog_memory_allowed("plain", true).is_err());
        assert!(host.set_dialog_tools_allowed("plain", true).is_err());
        assert!(host.set_dialog_memory_allowed("talker", true).is_err());
        assert!(host.set_dialog_tools_allowed("talker", true).is_err());
        assert!(host.set_dialog_start_allowed("missing", true).is_err());
        host.set_dialog_start_allowed("talker", true).unwrap();
        host.set_dialog_prompt_allowed("talker", true).unwrap();
        assert!(!access.revoked());
        assert!(host.dialog_start_allowed("talker"));
        assert!(host.dialog_prompt_allowed("talker"));
        let memory = PromptOptions { memory: true, tools: false };
        let tools = PromptOptions { memory: false, tools: true };
        let both = PromptOptions { memory: true, tools: true };
        let memory_access = PromptAccess::new(&host, "talker", memory);
        let tools_access = PromptAccess::new(&host, "talker", tools);
        assert!(memory_access.revoked() && tools_access.revoked());
        host.set_dialog_memory_allowed("talker", true).unwrap();
        assert!(!memory_access.revoked() && tools_access.revoked());
        assert!(!host.dialog_prompt_options_allowed("talker", both));
        host.set_dialog_tools_allowed("talker", true).unwrap();
        assert!(!tools_access.revoked() && host.dialog_prompt_options_allowed("talker", both));
        assert_eq!(memory_access.options(), memory);
        assert_eq!(memory_access.plugin(), "talker");
        let old_session = PromptAccess::new(&host, "talker", both);
        let pending = old_session.clone();
        old_session.close();
        assert!(pending.revoked() && !tools_access.revoked());
        host.set_dialog_memory_allowed("talker", false).unwrap();
        assert!(memory_access.revoked() && !tools_access.revoked());
        host.set_dialog_memory_allowed("talker", true).unwrap();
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
        assert!(host.dialog_prompt_options_allowed("talker", both));
        host.set_dialog_start_allowed("talker", false).unwrap();
        assert!(!host.dialog_prompt_allowed("talker"));
        host.set_dialog_start_allowed("talker", true).unwrap();
        assert!(host.dialog_prompt_allowed("talker")); // старое согласие на стиль сохраняется
        assert!(!host.dialog_prompt_options_allowed("talker", memory));
        assert!(!host.dialog_prompt_options_allowed("talker", tools));
        host.set_dialog_memory_allowed("talker", true).unwrap();
        host.set_dialog_tools_allowed("talker", true).unwrap();
        host.set_dialog_prompt_allowed("talker", false).unwrap();
        host.set_dialog_prompt_allowed("talker", true).unwrap();
        assert!(!host.dialog_prompt_options_allowed("talker", memory));
        assert!(!host.dialog_prompt_options_allowed("talker", tools));
        host.set_dialog_start_allowed("talker", false).unwrap();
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

    #[tokio::test]
    async fn capture_routes_handled_declined_and_cleans_up_on_revoke_or_stop() {
        let dir = std::env::temp_dir().join(format!("dialog-capture-{}", crate::settings::rand_hex(8)));
        for (id, body) in [
            ("game", r#"return {
                voice_command=function(req)
                    if req.text == "который час" then return {status="declined"} end
                    return {status="handled", answer=(req.capture_id or "") .. ":" .. (req.profile or "") .. ":" .. req.text}
                end
            }"#),
            ("rival", r#"return {
                voice_command=function(req) return {status="handled", answer="rival"} end
            }"#),
        ] {
            let path = dir.join("plugins").join(id);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("plugin.json"), json!({
                "id": id, "name": id, "kind": "lua", "category": "fun",
                "main": "main.lua", "permissions": ["commands", "dialog.capture"]
            }).to_string()).unwrap();
            std::fs::write(path.join("main.lua"), body).unwrap();
        }
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;

        let owner = |id: &str| {
            let g = host.inner.lock().unwrap();
            let Some(Runtime::Lua(vm)) = &g.plugins[id].rt else { panic!("missing runtime") };
            vm.ring.runtime_id()
        };
        // По умолчанию выключено.
        assert!(!host.dialog_capture_allowed("game"));
        assert_eq!(host.dialog_capture("game", owner("game"), "c1", 30), Ok(false));
        assert!(host.voice_captured_command("сделай ход", "p2").await.is_none());

        // Включаем согласие для обоих плагинов.
        host.set_dialog_capture_allowed("game", true).unwrap();
        host.set_dialog_capture_allowed("rival", true).unwrap();
        assert!(host.dialog_capture_allowed("game"));
        assert_eq!(host.dialog_capture("game", owner("game"), "c1", 30), Ok(true));
        // Другой плагин не может перехватить активный захват.
        assert_eq!(host.dialog_capture("rival", owner("rival"), "r1", 30), Ok(false));
        // Своя команда обрабатывается, посторонняя — declined (идёт дальше).
        assert_eq!(
            host.voice_captured_command("Сделай ход", "p2").await,
            Some(("game".into(), "c1:p2:сделай ход".into()))
        );
        assert!(host.voice_captured_command("который час", "p2").await.is_none());
        // Несовпадающий id не сбрасывает чужой/активный захват.
        host.dialog_release("game", owner("game"), Some("wrong"));
        assert!(host.voice_captured_command("ход два", "p1").await.is_some());
        // Совпадающий id снимает захват, после чего rival может взять свой.
        host.dialog_release("game", owner("game"), Some("c1"));
        assert!(host.voice_captured_command("ход три", "p1").await.is_none());
        assert_eq!(host.dialog_capture("rival", owner("rival"), "r1", 30), Ok(true));
        assert_eq!(host.voice_captured_command("привет", "p1").await, Some(("rival".into(), "rival".into())));

        // Отзыв разрешения немедленно сбрасывает захват.
        host.set_dialog_capture_allowed("rival", false).unwrap();
        assert!(host.voice_captured_command("привет", "p1").await.is_none());

        // Отключение плагина сбрасывает активный захват.
        assert_eq!(host.dialog_capture("game", owner("game"), "c2", 30), Ok(true));
        host.set_enabled("game", false).await.unwrap();
        assert!(host.voice_captured_command("ход четыре", "p1").await.is_none());

        // Валидация границ timeout_s и id.
        host.set_enabled("game", true).await.unwrap();
        assert!(host.dialog_capture("game", owner("game"), "", 30).is_err());
        assert!(host.dialog_capture("game", owner("game"), "c3", 0).is_err());
        assert!(host.dialog_capture("game", owner("game"), "c3", MAX_CAPTURE_SECS + 1).is_err());

        host.uninstall("game").await.unwrap();
        host.uninstall("rival").await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
