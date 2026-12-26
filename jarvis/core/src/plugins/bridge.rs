//! Plugin-to-Plugin API: один плагин вызывает инструменты другого через ядро.
//! Ядро ведёт граф ожиданий (кто кого ждёт), чтобы синхронные вызовы не сцепились в кольцо.
use super::{Host, Manifest, Runtime, clip};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
pub const MIN_TIMEOUT: Duration = Duration::from_secs(1);
pub const MAX_TIMEOUT: Duration = Duration::from_secs(60);
/// Сколько вызовов плагин может держать одновременно (синхронных и асинхронных вместе).
pub const MAX_IN_FLIGHT: usize = 8;
/// Ответ больше этого не передаём: межплагинный канал не для файлов.
pub const MAX_RESULT: usize = 1024 * 1024;

/// Почему вызов не удался. Строковые коды уходят плагину как `code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    NotFound(String),
    Denied(String),
    Timeout,
    Busy,
    Invalid(String),
    Failed(String),
}

impl CallError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::Denied(_) => "denied",
            Self::Timeout => "timeout",
            Self::Busy => "busy",
            Self::Invalid(_) => "invalid",
            Self::Failed(_) => "error",
        }
    }
    pub fn message(&self) -> String {
        match self {
            Self::NotFound(s) | Self::Denied(s) | Self::Invalid(s) | Self::Failed(s) => s.clone(),
            Self::Timeout => "Плагин не ответил вовремя".into(),
            Self::Busy => "Плагин занят, повторите позже".into(),
        }
    }
    /// Ошибка исполнителя в виде строки → понятный код (у процессов ошибки приходят текстом).
    pub fn from_runtime(error: String) -> Self {
        let low = error.to_lowercase();
        if low.contains("вовремя") || low.contains("время ожидания") {
            Self::Timeout
        } else if low.contains("занят") || low.contains("no available capacity") || low.contains("channel full") {
            Self::Busy
        } else if low.contains("остановлен") || low.contains("отключён") || low.contains("завершился") {
            Self::NotFound(error)
        } else {
            Self::Failed(error)
        }
    }
}

/// Кто кого сейчас синхронно ждёт: (caller, target), с повторами.
static WAITS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Сколько вызовов держит каждый плагин.
static IN_FLIGHT: Mutex<Vec<String>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn reaches(edges: &[(String, String)], from: &str, to: &str) -> bool {
    let mut stack = vec![from.to_string()];
    let mut seen = std::collections::HashSet::new();
    while let Some(node) = stack.pop() {
        if node == to {
            return true;
        }
        if !seen.insert(node.clone()) {
            continue;
        }
        stack.extend(edges.iter().filter(|(a, _)| *a == node).map(|(_, b)| b.clone()));
    }
    false
}

/// Ребро «caller ждёт target». Снимается при выходе из области видимости.
pub struct Wait {
    edge: Option<(String, String)>,
    slot: String,
}

impl Drop for Wait {
    fn drop(&mut self) {
        if let Some(edge) = self.edge.take() {
            let mut g = WAITS.lock().unwrap();
            if let Some(i) = g.iter().position(|e| *e == edge) {
                g.swap_remove(i);
            }
        }
        let mut g = IN_FLIGHT.lock().unwrap();
        if let Some(i) = g.iter().position(|id| *id == self.slot) {
            g.swap_remove(i);
        }
    }
}

/// Занять слот вызова; при `blocking` ещё и проверить, что ожидание не замкнёт кольцо.
pub fn enter(caller: &str, target: &str, blocking: bool) -> Result<Wait, CallError> {
    if caller == target {
        return Err(CallError::Denied("Плагин не может вызвать сам себя".into()));
    }
    {
        let mut g = IN_FLIGHT.lock().unwrap();
        if g.iter().filter(|id| *id == caller).count() >= MAX_IN_FLIGHT {
            return Err(CallError::Busy);
        }
        g.push(caller.to_string());
    }
    let mut wait = Wait { edge: None, slot: caller.to_string() };
    if blocking {
        let mut g = WAITS.lock().unwrap();
        if reaches(&g, target, caller) {
            return Err(CallError::Denied(format!(
                "Взаимная блокировка: «{target}» сам ждёт ответа от «{caller}»"
            )));
        }
        g.push((caller.to_string(), target.to_string()));
        wait.edge = Some((caller.to_string(), target.to_string()));
    }
    Ok(wait)
}

pub fn new_request_id(caller: &str) -> String {
    format!("{caller}:{}", NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

pub fn clamp_timeout(ms: Option<u64>) -> Duration {
    ms.map(Duration::from_millis)
        .unwrap_or(DEFAULT_TIMEOUT)
        .clamp(MIN_TIMEOUT, MAX_TIMEOUT)
}

/// Ответ плагину-вызывающему: `{ok, result | error+code, request_id, ms}`.
pub fn reply(request_id: &str, started: Instant, result: Result<Value, CallError>) -> Value {
    let ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(result) => json!({"ok": true, "result": result, "request_id": request_id, "ms": ms}),
        Err(e) => json!({"ok": false, "error": e.message(), "code": e.code(), "request_id": request_id, "ms": ms}),
    }
}

impl Host {
    /// Инструменты других запущенных плагинов: `[{id, name, version, tools:[{name, description, parameters}]}]`.
    pub fn plugin_directory(&self, caller: &str) -> Vec<Value> {
        let g = self.inner.lock().unwrap();
        g.plugins
            .iter()
            .filter(|(id, _)| id.as_str() != caller)
            .filter_map(|(id, p)| {
                let rt = p.rt.as_ref()?;
                let tools: Vec<Value> = rt
                    .tools()
                    .into_iter()
                    .map(|t| json!({"name": t["name"], "description": t["description"], "parameters": t["parameters"]}))
                    .collect();
                (!tools.is_empty()).then(|| {
                    json!({"id": id, "name": p.manifest.name, "version": p.manifest.version, "tools": tools})
                })
            })
            .collect()
    }

    fn tool_owner(&self, target: &str, tool: &str) -> Result<Runtime, CallError> {
        let g = self.inner.lock().unwrap();
        let p = g
            .plugins
            .get(target)
            .ok_or_else(|| CallError::NotFound(format!("Плагин «{target}» не установлен")))?;
        let rt = p
            .rt
            .clone()
            .filter(|rt| rt.running())
            .ok_or_else(|| CallError::NotFound(format!("Плагин «{target}» выключен")))?;
        if !rt.tools().iter().any(|t| t["name"] == tool) {
            return Err(CallError::NotFound(format!("У плагина «{target}» нет инструмента «{tool}»")));
        }
        Ok(rt)
    }

    /// Вызов инструмента `target.tool` от имени плагина `caller`. `blocking`: вызывающий стоит
    /// и ждёт (Lua `call`), тогда проверяется кольцо ожиданий.
    pub async fn call_plugin(
        &self,
        caller: &str,
        target: &str,
        tool: &str,
        args: Value,
        timeout: Duration,
        request_id: &str,
        blocking: bool,
    ) -> Result<Value, CallError> {
        if !(args.is_object() || args.is_null()) {
            return Err(CallError::Invalid("Аргументы инструмента: объект JSON".into()));
        }
        let args = if args.is_null() { json!({}) } else { args };
        if serde_json::to_vec(&args).map_or(0, |v| v.len()) > MAX_RESULT {
            return Err(CallError::Invalid("Аргументы больше 1 МБ".into()));
        }
        let rt = self.tool_owner(target, tool)?;
        let _wait = enter(caller, target, blocking)?;
        let ctx = json!({"caller": caller, "request_id": request_id});
        log::debug!("плагин {caller} → {target}.{tool} ({request_id})");
        let out = tokio::time::timeout(timeout, rt.call_tool_value(tool, args, ctx, timeout))
            .await
            .map_err(|_| CallError::Timeout)?;
        let value = out.ok_or_else(|| CallError::NotFound(format!("У плагина «{target}» нет инструмента «{tool}»")))??;
        if serde_json::to_vec(&value).map_or(0, |v| v.len()) > MAX_RESULT {
            return Err(CallError::Failed("Ответ плагина больше 1 МБ".into()));
        }
        Ok(value)
    }

    /// Полный цикл для обёрток: id запроса, таймаут, ответ в стандартном виде.
    pub async fn call_plugin_reply(
        &self,
        caller: &str,
        target: &str,
        tool: &str,
        args: Value,
        timeout_ms: Option<u64>,
        blocking: bool,
    ) -> Value {
        let request_id = new_request_id(caller);
        let started = Instant::now();
        let result = self
            .call_plugin(caller, target, tool, args, clamp_timeout(timeout_ms), &request_id, blocking)
            .await;
        if let Err(e) = &result {
            log::info!("плагин {caller} → {target}.{tool}: {}", clip(&e.message(), 200));
        }
        reply(&request_id, started, result)
    }
}

impl Host {
    /// Обратные вызовы Rust-плагина api 2. Доступно только то, что разрешено манифестом.
    pub async fn plugin_rpc(&self, m: &Manifest, method: &str, params: Value) -> Result<Value, String> {
        self.plugin_rpc_with_pcm(m, None, method, params).await
    }

    /// То же, что `plugin_rpc`, но с выделенным слотом `PluginOutput` для права `music.pcm`.
    /// Позволяет сторонним Rust-плагинам (`api: 2`, `provides: ["music"]`, `permissions: ["music.pcm"]`)
    /// выводить 48 кГц стерео PCM через мультирум, стереопару, Room EQ и Bluetooth A2DP.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn plugin_rpc_with_pcm(
        &self,
        m: &Manifest,
        output_stream: Option<&Arc<tokio::sync::Mutex<Option<crate::multiroom::PluginOutput>>>>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.plugin_rpc_with_streams(m, output_stream, None, method, params).await
    }

    /// То же, что `plugin_rpc_with_pcm`, плюс выделенная сессия `audio_bridge::Session`
    /// для права `audio.bridge`.
    pub(crate) async fn plugin_rpc_with_streams(
        &self,
        m: &Manifest,
        output_stream: Option<&Arc<tokio::sync::Mutex<Option<crate::multiroom::PluginOutput>>>>,
        bridge_session: Option<&Arc<tokio::sync::Mutex<Option<crate::audio_bridge::Session>>>>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let has = |p: &str| m.permissions.iter().any(|x| x == p);
        match method {
            "plugins.list" if has("plugins") => Ok(json!(self.plugin_directory(&m.id))),
            "plugins.call" if has("plugins") => {
                let target = params["id"].as_str().ok_or("Нужен id плагина")?;
                let tool = params["tool"].as_str().ok_or("Нужно имя инструмента")?;
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                Ok(self
                    .call_plugin_reply(&m.id, target, tool, args, params["timeout_ms"].as_u64(), true)
                    .await)
            }
            "music.spectrum" if has("spectrum") => Ok(crate::plugin_feed::snapshot()),
            "music.pcm" if m.provides("music") && has("music.pcm") => {
                let slot = output_stream.ok_or("Канал music.pcm не инициализирован")?;
                let mut stream = slot.lock().await;
                crate::multiroom::PluginOutput::route(&mut stream, params).await
            }
            "music.state" | "music.play" | "music.related_end"
                if m.provides("music") && has("music.pcm") =>
            {
                (self.hooks.event)(m, method, params);
                Ok(Value::Null)
            }
            "say" if has("say") => {
                (self.hooks.say)(clip(params["text"].as_str().unwrap_or(""), 600));
                Ok(Value::Null)
            }
            "dialog.close" if has("dialog") => {
                Ok(json!((self.hooks.dialog_close)(&m.id, params["now"].as_bool().unwrap_or(false))))
            }
            "dialog.active" if has("dialog") => Ok(json!((self.hooks.dialog_active)())),
            "network" if has("network") => Ok((self.hooks.network)(&m.id)),
            "realtime.event" if m.provides("realtime") => {
                crate::plugin_voice::on_event(&m.id, params);
                Ok(Value::Null)
            }
            "realtime.tool" if m.provides("realtime") => crate::plugin_voice::on_tool(&m.id, params).await,
            "audio.bridge.open" if m.provides("audio_bridge") && has("audio.bridge") => {
                let slot = bridge_session.ok_or("Канал audio.bridge не инициализирован")?;
                let mut session_guard = slot.lock().await;
                if let Some(prev) = session_guard.take() {
                    drop(prev);
                }
                let (session, socket) = crate::audio_bridge::open(
                    &m.id,
                    self.hooks.feed_mic.clone(),
                    self.hooks.bridge_action.clone(),
                )?;
                *session_guard = Some(session);
                Ok(json!({"socket": socket}))
            }
            "audio.bridge.close" if m.provides("audio_bridge") && has("audio.bridge") => {
                if let Some(slot) = bridge_session {
                    *slot.lock().await = None;
                }
                Ok(json!({"ok": true}))
            }
            _ => Err(format!("Метод «{}» недоступен плагину", clip(method, 60))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_graph_denies_self_and_cycles() {
        assert_eq!(enter("t-a", "t-a", true).err().map(|e| e.code()), Some("denied"));
        let ab = enter("t-a", "t-b", true).unwrap();
        let bc = enter("t-b", "t-c", true).unwrap();
        assert_eq!(enter("t-c", "t-a", true).err().map(|e| e.code()), Some("denied"));
        // асинхронный вызов не ждёт, кольца нет
        assert!(enter("t-c", "t-a", false).is_ok());
        drop(bc);
        assert!(enter("t-c", "t-a", true).is_ok());
        drop(ab);
        assert!(WAITS.lock().unwrap().iter().all(|(a, _)| !a.starts_with("t-")));
    }

    #[test]
    fn in_flight_is_limited_per_caller() {
        let held: Vec<_> = (0..MAX_IN_FLIGHT).map(|_| enter("t-busy", "t-x", false).unwrap()).collect();
        assert_eq!(enter("t-busy", "t-x", false).err(), Some(CallError::Busy));
        assert!(enter("t-other", "t-x", false).is_ok());
        drop(held);
        assert!(enter("t-busy", "t-x", false).is_ok());
    }

    #[test]
    fn runtime_errors_map_to_codes() {
        assert_eq!(CallError::from_runtime("Rust-плагин не ответил вовремя".into()).code(), "timeout");
        assert_eq!(CallError::from_runtime("Rust-плагин занят или остановлен".into()).code(), "busy");
        assert_eq!(CallError::from_runtime("Lua: время ожидания истекло".into()).code(), "timeout");
        assert_eq!(CallError::from_runtime("нет такого города".into()).code(), "error");
        assert_eq!(clamp_timeout(Some(10)), MIN_TIMEOUT);
        assert_eq!(clamp_timeout(Some(600_000)), MAX_TIMEOUT);
        assert_eq!(clamp_timeout(None), DEFAULT_TIMEOUT);
    }

    #[tokio::test]
    async fn dialog_close_needs_the_permission_and_passes_the_mode() {
        let dir = std::env::temp_dir().join(format!("jarvis-dialog-perm-{}", crate::settings::rand_hex(6)));
        let calls = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
        let log = calls.clone();
        let hooks = super::super::Hooks {
            dialog_close: Box::new(move |id, now| { log.lock().unwrap().push((id.into(), now)); true }),
            dialog_active: Box::new(|| true),
            ..Default::default()
        };
        let host = Host::new(dir.clone(), hooks);
        let book = |permissions: Vec<String>| Manifest { id: "book".into(), kind: "rust".into(), api: 2, permissions, ..Default::default() };
        assert!(host.plugin_rpc(&book(vec![]), "dialog.close", json!({})).await.is_err());
        assert!(host.plugin_rpc(&book(vec!["say".into()]), "dialog.active", json!({})).await.is_err());
        let allowed = book(vec!["dialog".into()]);
        assert_eq!(host.plugin_rpc(&allowed, "dialog.active", Value::Null).await, Ok(json!(true)));
        assert_eq!(host.plugin_rpc(&allowed, "dialog.close", Value::Null).await, Ok(json!(true)));
        assert_eq!(host.plugin_rpc(&allowed, "dialog.close", json!({"now": true})).await, Ok(json!(true)));
        assert_eq!(*calls.lock().unwrap(), vec![("book".to_string(), false), ("book".to_string(), true)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn music_pcm_requires_music_capability_and_permission() {
        let dir = std::env::temp_dir().join(format!("jarvis-pcm-perm-{}", crate::settings::rand_hex(6)));
        let events = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let ev_log = events.clone();
        let hooks = super::super::Hooks {
            event: Box::new(move |m: &Manifest, method: &str, _| {
                ev_log.lock().unwrap().push((m.id.clone(), method.to_string()));
            }),
            ..Default::default()
        };
        let host = Host::new(dir.clone(), hooks);
        let slot = Arc::new(tokio::sync::Mutex::new(None));

        let no_perm = Manifest {
            id: "radio-noperm".into(),
            api: 2,
            provides: vec!["music".into()],
            ..Default::default()
        };
        assert!(host.plugin_rpc_with_pcm(&no_perm, Some(&slot), "music.pcm", json!({"first": true, "pcm": ""})).await.is_err());
        assert!(host.plugin_rpc_with_pcm(&no_perm, Some(&slot), "music.state", json!({})).await.is_err());

        let no_provide = Manifest {
            id: "radio-noprov".into(),
            api: 2,
            permissions: vec!["music.pcm".into()],
            ..Default::default()
        };
        assert!(host.plugin_rpc_with_pcm(&no_provide, Some(&slot), "music.pcm", json!({"first": true, "pcm": ""})).await.is_err());

        let allowed = Manifest {
            id: "radio-ok".into(),
            api: 2,
            provides: vec!["music".into()],
            permissions: vec!["music.pcm".into()],
            ..Default::default()
        };
        let res = host
            .plugin_rpc_with_pcm(&allowed, Some(&slot), "music.pcm", json!({"first": true, "pcm": ""}))
            .await
            .unwrap();
        assert_eq!(res["active"], false);
        assert!(host.plugin_rpc_with_pcm(&allowed, Some(&slot), "music.state", json!({"playing": false})).await.is_ok());
        assert_eq!(
            *events.lock().unwrap(),
            vec![("radio-ok".to_string(), "music.state".to_string())]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn network_requires_permission_and_returns_plugins_route() {
        let dir = std::env::temp_dir().join(format!("jarvis-net-perm-{}", crate::settings::rand_hex(6)));
        let hooks = super::super::Hooks {
            network: Box::new(|id| json!({"plugin": id, "socks": "127.0.0.1:1080", "user": "u", "pass": "p"})),
            ..Default::default()
        };
        let host = Host::new(dir.clone(), hooks);

        let no_perm = Manifest {
            id: "rt-noperm".into(),
            api: 2,
            provides: vec!["realtime".into()],
            ..Default::default()
        };
        assert!(host.plugin_rpc(&no_perm, "network", json!({})).await.is_err());

        let allowed = Manifest {
            id: "rt-ok".into(),
            api: 2,
            provides: vec!["realtime".into()],
            permissions: vec!["network".into()],
            ..Default::default()
        };
        let route = host.plugin_rpc(&allowed, "network", json!({})).await.unwrap();
        assert_eq!(route["plugin"], "rt-ok");
        assert_eq!(route["socks"], "127.0.0.1:1080");
        assert_eq!(route["user"], "u");
        assert_eq!(route["pass"], "p");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn audio_bridge_requires_capability_and_permission() {
        let _ab_guard = crate::audio_bridge::TEST_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("jarvis-ab-perm-{}", crate::settings::rand_hex(6)));
        let host = Host::new(dir.clone(), super::super::Hooks::default());
        let slot = Arc::new(tokio::sync::Mutex::new(None));

        let no_perm = Manifest {
            id: "ab-noperm".into(),
            api: 2,
            provides: vec!["audio_bridge".into()],
            ..Default::default()
        };
        assert!(host.plugin_rpc_with_streams(&no_perm, None, Some(&slot), "audio.bridge.open", json!({})).await.is_err());

        let no_provide = Manifest {
            id: "ab-noprov".into(),
            api: 2,
            permissions: vec!["audio.bridge".into()],
            ..Default::default()
        };
        assert!(host.plugin_rpc_with_streams(&no_provide, None, Some(&slot), "audio.bridge.open", json!({})).await.is_err());

        let allowed = Manifest {
            id: "ab-ok".into(),
            api: 2,
            provides: vec!["audio_bridge".into()],
            permissions: vec!["audio.bridge".into()],
            ..Default::default()
        };
        let res = host
            .plugin_rpc_with_streams(&allowed, None, Some(&slot), "audio.bridge.open", json!({}))
            .await
            .unwrap();
        let sock = res["socket"].as_str().unwrap();
        assert!(std::path::Path::new(sock).exists());
        assert!(host.plugin_rpc_with_streams(&allowed, None, Some(&slot), "audio.bridge.close", json!({})).await.is_ok());
        assert!(!std::path::Path::new(sock).exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
