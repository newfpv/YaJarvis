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

/// Отсутствие поля сохраняет старое поведение. Ошибочный ID не означает основной профиль.
fn profile_id(params: &Value) -> Result<Option<&str>, String> {
    match params.get("profile") {
        None => Ok(None),
        Some(Value::String(id)) if !id.trim().is_empty() => Ok(Some(id)),
        _ => Err("Нужен непустой ID профиля".into()),
    }
}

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
    /// Общая для Lua и Rust проверка разрешения и первой реплики.
    pub(crate) fn dialog_start(&self, id: &str, text: Option<&str>, prompt: Option<&str>, options: Option<&Value>, quiet: Option<&Value>) -> Value {
        if !self.dialog_start_allowed(id) {
            return json!({"ok": false, "reason": "permission_denied"});
        }
        let Some(text) = text.map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= 600) else {
            return json!({"ok": false, "reason": "invalid_text"});
        };
        let parsed = match super::dialog_access::PromptOptions::parse(options) {
            Ok(parsed) if options.is_none_or(Value::is_null) || prompt.is_some() => parsed,
            _ => return json!({"ok": false, "reason": "invalid_options"}),
        };
        let prompt = match prompt {
            Some(prompt) => {
                let prompt = prompt.trim();
                if prompt.is_empty() || prompt.chars().count() > 2000 {
                    return json!({"ok": false, "reason": "invalid_prompt"});
                }
                if !self.dialog_prompt_options_allowed(id, parsed) {
                    return json!({"ok": false, "reason": "permission_denied"});
                }
                Some(prompt)
            }
            None => None,
        };
        let quiet = match quiet {
            None | Some(Value::Null) => None,
            Some(v) if v.is_object() => Some(v),
            Some(_) => return json!({"ok": false, "reason": "invalid_quiet_hours"}),
        };
        match (self.hooks.dialog_start)(id, text, prompt, parsed, quiet) {
            Ok(()) => json!({"ok": true}),
            Err(reason) => json!({"ok": false, "reason": reason}),
        }
    }

    /// Обратные вызовы Rust-плагина api 2. Доступно только то, что разрешено манифестом.
    pub async fn plugin_rpc(&self, m: &Manifest, method: &str, params: Value) -> Result<Value, String> {
        self.plugin_rpc_with_pcm(m, None, method, params).await
    }

    pub(super) async fn route_music_pcm(
        &self, manifest: &Manifest, stream: &mut Option<crate::multiroom::PluginOutput>, params: Value,
    ) -> Result<Value, String> {
        let first = params["first"] == true && params["pcm"].as_str().is_some_and(|s| !s.is_empty());
        let result = crate::multiroom::PluginOutput::route_for(&manifest.id, stream, params).await?;
        if first {
            (self.hooks.event)(manifest, "music.stream_changed", Value::Null);
        }
        Ok(result)
    }

    /// То же, что `plugin_rpc`, но с выделенным слотом `PluginOutput` для права `music.pcm`.
    /// Позволяет сторонним Rust-плагинам (`api: 2`, `provides: ["music"]`, `permissions: ["music.pcm"]`)
    /// выводить 48 кГц стерео PCM через мультирум, стереопару, Room EQ и Bluetooth A2DP.
    pub(crate) async fn plugin_rpc_with_pcm(
        &self,
        m: &Manifest,
        output_stream: Option<&Arc<tokio::sync::Mutex<Option<crate::multiroom::PluginOutput>>>>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.plugin_rpc_with_runtime(m, output_stream, None, None, method, params).await
    }

    pub(super) async fn plugin_rpc_with_runtime(
        &self,
        m: &Manifest,
        output_stream: Option<&Arc<tokio::sync::Mutex<Option<crate::multiroom::PluginOutput>>>>,
        ring: Option<&super::ring::Session>,
        tap_session: Option<&Arc<tokio::sync::Mutex<Option<crate::audio_tap::Session>>>>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let has = |p: &str| m.permissions.iter().any(|x| x == p);
        match method {
            "net.status" if m.kind == "rust" && m.api == 2 && (has("network") || has("system.mdns")) => {
                Ok(self.hooks.mdns.as_ref().ok_or("mDNS недоступен")?.net_status())
            }
            "system.volume.get" | "system.volume.set" | "system.volume.mute"
                if m.kind == "rust" && m.api == 2 && has("system.volume") =>
            {
                self.system_volume(&m.id, method, params).await
            }
            "plugins.list" if has("plugins") => Ok(json!(self.plugin_directory(&m.id))),
            "profiles.list" if has("profiles.read") => Ok(json!(self.profile_directory())),
            "plugins.call" if has("plugins") => {
                let target = params["id"].as_str().ok_or("Нужен id плагина")?;
                let tool = params["tool"].as_str().ok_or("Нужно имя инструмента")?;
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                Ok(self
                    .call_plugin_reply(&m.id, target, tool, args, params["timeout_ms"].as_u64(), true)
                    .await)
            }
            "music.spectrum" if has("spectrum") => Ok(crate::plugin_feed::snapshot()),
            "led.rgb.capabilities" | "led.rgb.set" | "led.rgb.release"
                if has(super::ring::PERMISSION) =>
            {
                ring.ok_or("led.rgb requires a live plugin runtime")?.call(method, params)
            }
            "music.route" if m.provides("music") && has("music.pcm") => {
                Ok(crate::multiroom::PluginOutput::route_info())
            }
            "music.pcm" if m.provides("music") && has("music.pcm") => {
                let slot = output_stream.ok_or("Канал music.pcm не инициализирован")?;
                let mut stream = slot.lock().await;
                self.route_music_pcm(m, &mut stream, params).await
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
            // Имя плагина для «что нового» берём из манифеста, не из запроса.
            "notify.add" if has("notify") => {
                let key = match params.get("id") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.as_str()),
                    _ => return Err("id уведомления должен быть строкой".into()),
                };
                let ttl_s = match params.get("ttl_s") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_i64().ok_or("ttl_s должен быть целым числом")?),
                };
                let note = super::Note::Add {
                    text: params["text"].as_str().unwrap_or_default(),
                    key,
                    ttl_s,
                };
                Ok(match (self.hooks.notify)(&m.id, &m.name, note) {
                    Ok(_) => json!({"ok": true}),
                    Err(reason) => json!({"ok": false, "reason": reason}),
                })
            }
            "notify.cancel" if has("notify") => {
                let id = params["id"].as_str().ok_or("Нужен id уведомления")?;
                Ok(json!((self.hooks.notify)(&m.id, &m.name, super::Note::Cancel(id)).unwrap_or(false)))
            }
            "dialog.close" if has("dialog") => {
                Ok(json!((self.hooks.dialog_close)(&m.id, params["now"].as_bool().unwrap_or(false))))
            }
            "dialog.active" if has("dialog") => Ok(json!((self.hooks.dialog_active)())),
            "dialog.start" if has("dialog.start") => {
                if !params["prompt"].is_null() && !params["prompt"].is_string() {
                    return Ok(json!({"ok": false, "reason": "invalid_prompt"}));
                }
                Ok(self.dialog_start(&m.id, params["text"].as_str(), params["prompt"].as_str(), params.get("options"), params.get("quiet_hours")))
            },
            "dialog.rephrase" if has("dialog.rephrase") => {
                let prompt = params["prompt"].as_str().unwrap_or_default().trim();
                let text = params["text"].as_str().unwrap_or_default().trim();
                if prompt.is_empty() || text.is_empty() || prompt.len() > 8192 || text.len() > 8192 {
                    return Err("Нужны инструкция и текст до 8 КБ каждый".into());
                }
                let use_persona = match params.get("use_persona") {
                    None => false,
                    Some(v) => v.as_bool().ok_or("use_persona должен быть true или false")?,
                };
                if use_persona && !has("dialog.persona") {
                    return Err("Для характера ассистента нужно разрешение dialog.persona".into());
                }
                (self.hooks.rephrase)(super::Rephrase {
                    prompt: prompt.into(), text: text.into(),
                    profile: profile_id(&params)?.map(str::to_owned), use_persona,
                }).await.map(Value::String)
            }
            "dialog.announce" | "dialog.cancel_announcement" if has("say") && has("dialog") => {
                let cancel = method == "dialog.cancel_announcement";
                let text = params["text"].as_str().unwrap_or_default().trim();
                if !cancel && (text.is_empty() || text.chars().count() > 600) {
                    return Err("Нужна фраза длиной до 600 символов".into());
                }
                if (cancel || params.get("id").is_some()) && !params["id"].as_str().is_some_and(|s| !s.is_empty() && s.len() <= 160) {
                    return Err("Нужен идентификатор объявления".into());
                }
                let mut params = params;
                params["owner"] = json!(m.id);
                params["cancel"] = json!(cancel);
                (self.hooks.announce)(params).await
            }
            "dialog.listen" if has("dialog") && has("dialog.listen") => {
                (self.hooks.listen)(&m.id, profile_id(&params)?).map(Value::Bool)
            }
            "journal.append" if has("journal.write") => {
                let text = params["text"].as_str().ok_or("Нужен текст записи")?;
                let label = match params.get("label") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_str().ok_or("Метка должна быть строкой")?),
                };
                self.append_journal(m, text, label).map(|id| json!({"ok": true, "id": id}))
            }
            "dialog.capture" if has("dialog.capture") && has("commands") => {
                let id = params["id"].as_str().ok_or("Нужен строковый id захвата")?;
                let timeout_s = params["timeout_s"].as_u64().ok_or("Нужен целый timeout_s")?;
                self.dialog_capture(&m.id, ring.map_or(0, |r| r.runtime_id()), id, timeout_s).map(Value::Bool)
            }
            "dialog.release" if has("dialog.capture") && has("commands") => {
                let id = match params.get("id") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_str().ok_or("id должен быть строкой")?),
                };
                Ok(Value::Bool(self.dialog_release(&m.id, ring.map_or(0, |r| r.runtime_id()), id)))
            }
            "network" if has("network") => Ok((self.hooks.network)(&m.id)),
            "realtime.event" if m.provides("realtime") => {
                crate::plugin_voice::on_event(&m.id, params);
                Ok(Value::Null)
            }
            "realtime.tool" if m.provides("realtime") => crate::plugin_voice::on_tool(&m.id, params).await,
            "audio.tap.open" if m.provides(crate::audio_tap::CAPABILITY_TAP) && has(crate::audio_tap::PERMISSION) => {
                let slot = tap_session.ok_or("Канал audio.tap не инициализирован")?;
                let mut g = slot.lock().await;
                let _ = g.take();
                let host = self.self_weak.get().cloned().ok_or("Ядро не инициализировано")?;
                let plugin = m.id.clone();
                let input = has("dialog") && has("dialog.listen");
                // Разрешение можно отозвать, не закрывая сокет воспроизведения.
                let feed = Arc::new(move |pcm| {
                    if input && let Some(host) = host.upgrade() && host.dialog_listen_allowed(&plugin) {
                        (host.hooks.feed_mic)(pcm);
                    }
                });
                let (session, socket) = crate::audio_tap::open(&m.id, feed)?;
                *g = Some(session);
                Ok(json!({"socket": socket, "in_dialog": (self.hooks.dialog_active)(),
                    "mic_allowed": input && self.dialog_listen_allowed(&m.id)}))
            }
            "audio.tap.status" if m.provides(crate::audio_tap::CAPABILITY_TAP) && has(crate::audio_tap::PERMISSION) => {
                Ok(json!({"in_dialog": (self.hooks.dialog_active)(),
                    "mic_allowed": has("dialog") && has("dialog.listen") && self.dialog_listen_allowed(&m.id)}))
            }
            "audio.tap.route" if m.provides(crate::audio_tap::CAPABILITY_TAP) && has(crate::audio_tap::PERMISSION) => {
                let slot = tap_session.ok_or("Канал audio.tap не инициализирован")?;
                let g = slot.lock().await;
                let id = g.as_ref().ok_or("Сессия audio.tap не открыта")?.id();
                crate::audio_tap::set_routes(id, &params)
            }
            "audio.tap.close" if m.provides(crate::audio_tap::CAPABILITY_TAP) && has(crate::audio_tap::PERMISSION) => {
                if let Some(slot) = tap_session {
                    *slot.lock().await = None;
                }
                Ok(json!({"ok": true}))
            }
            "audio.tap.trigger" | "audio.tap.cancel" | "music.control"
                if m.provides(crate::audio_tap::CAPABILITY_TAP) && has(crate::audio_tap::PERMISSION) =>
            {
                let slot = tap_session.ok_or("Канал audio.tap не инициализирован")?;
                let g = slot.lock().await;
                let session = g.as_ref().ok_or("Сессия audio.tap не открыта")?;
                if !session.connected() { return Err("Канал audio.tap не подключён".into()); }
                match method {
                    "audio.tap.trigger" if has("dialog") && has("dialog.listen") && self.dialog_listen_allowed(&m.id) => {
                        (self.hooks.listen)(&m.id, None).map(|ok| json!({"ok":ok}))
                    }
                    "audio.tap.cancel" if has("dialog") => {
                        Ok(json!({"ok":(self.hooks.dialog_close)(&m.id, true)}))
                    }
                    "music.control" => {
                        let op = params["action"].as_str().unwrap_or_default();
                        if !matches!(op, "play_pause" | "pause" | "resume" | "next" | "prev" | "stop") {
                            return Err("Неизвестная команда управления воспроизведением".into());
                        }
                        (self.hooks.tap_media)(op);
                        Ok(json!({"ok": true}))
                    }
                    _ => Err("Нет разрешения на управление диалогом".into()),
                }
            }
            "outputs.list" if m.provides(crate::audio_tap::CAPABILITY_OUTPUTS) && has(crate::audio_tap::PERMISSION) => {
                Ok(crate::multiroom::house::physical_snapshot())
            }
            "outputs.set" if m.provides(crate::audio_tap::CAPABILITY_OUTPUTS) && has(crate::audio_tap::PERMISSION) => {
                crate::multiroom::house::set_plugin_outputs(&params).await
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
    async fn rgb_ring_rpc_rejects_an_unbound_caller_even_with_permission() {
        let dir = std::env::temp_dir().join(format!("jarvis-rgb-perm-{}", crate::settings::rand_hex(6)));
        let host = Host::new(dir.clone(), super::super::Hooks::default());
        let ring = super::super::ring::Lifetime::new(true);
        let mut m = Manifest { id:"rgb-probe".into(),kind:"rust".into(),api:2,..Default::default() };
        assert!(host.plugin_rpc_with_runtime(&m,None,Some(&ring.0),None,"led.rgb.capabilities",Value::Null).await.is_err());
        m.permissions.push("led.rgb".into());
        assert!(host.plugin_rpc(&m,"led.rgb.capabilities",Value::Null).await.is_err());
        assert!(host.plugin_rpc_with_runtime(&m,None,Some(&ring.0),None,"led.rgb.capabilities",Value::Null).await.is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn dialog_start_validates_text_and_owner_grant() {
        let dir = std::env::temp_dir().join(format!("jarvis-dialog-start-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let calls = Arc::new(Mutex::new(Vec::<(String, String, Option<String>, super::super::dialog_access::PromptOptions)>::new()));
        let log = calls.clone();
        let hooks = super::super::Hooks {
            dialog_start: Box::new(move |id, text, prompt, options, _quiet| {
                log.lock().unwrap().push((id.into(), text.into(), prompt.map(str::to_owned), options));
                if text == "busy" { Err("busy") } else { Ok(()) }
            }),
            ..Default::default()
        };
        let host = Host::new(dir.clone(), hooks);
        let manifest = Manifest {
            id: "test".into(), kind: "rust".into(), api: 2,
            permissions: vec!["dialog.start".into(), "dialog.prompt".into(), "dialog.memory".into(), "dialog.tools".into()], ..Default::default()
        };
        assert!(host.plugin_rpc(&Manifest::default(), "dialog.start", json!({"text":"hello"})).await.is_err());
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello"})).await.unwrap(),
            json!({"ok":false, "reason":"permission_denied"}));
        {
            let mut state = host.inner.lock().unwrap();
            state.plugins.insert(manifest.id.clone(), super::super::Plugin {
                manifest: manifest.clone(), dir: dir.clone(), rt: None, err: String::new(),
            });
            state.state.insert(manifest.id.clone(), super::super::PluginState::default());
        }
        host.set_dialog_start_allowed("test", true).unwrap();
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello","prompt":"style"})).await.unwrap(),
            json!({"ok":false, "reason":"permission_denied"}));
        host.set_dialog_prompt_allowed("test", true).unwrap();
        for options in [json!(true), json!([]), json!({"memory":null}), json!({"tools":"true"}), json!({"unknown":false})] {
            assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello","prompt":"style","options":options})).await.unwrap(),
                json!({"ok":false, "reason":"invalid_options"}));
        }
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello","options":{}})).await.unwrap(),
            json!({"ok":false, "reason":"invalid_options"}));
        let extended = json!({"text":"hello","prompt":"style","options":{"memory":true,"tools":true}});
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", extended.clone()).await.unwrap(),
            json!({"ok":false, "reason":"permission_denied"}));
        host.set_dialog_memory_allowed("test", true).unwrap();
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", extended.clone()).await.unwrap(),
            json!({"ok":false, "reason":"permission_denied"}));
        host.set_dialog_tools_allowed("test", true).unwrap();
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", extended).await.unwrap(), json!({"ok":true}));
        for prompt in [json!(42), json!("  "), json!("я".repeat(2001))] {
            assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello","prompt":prompt})).await.unwrap(),
                json!({"ok":false, "reason":"invalid_prompt"}));
        }
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello","prompt":" style "})).await.unwrap(),
            json!({"ok":true}));
        host.set_dialog_prompt_allowed("test", false).unwrap();
        for text in [json!(null), json!(42), json!("  "), json!("я".repeat(601))] {
            assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":text})).await.unwrap(),
                json!({"ok":false, "reason":"invalid_text"}));
        }
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello","quiet_hours":42})).await.unwrap(),
            json!({"ok":false, "reason":"invalid_quiet_hours"}));
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello","quiet_hours":null})).await.unwrap(),
            json!({"ok":true}));
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello","quiet_hours":{"mode":"brightness","threshold":10}})).await.unwrap(),
            json!({"ok":true}));
        let max = "я".repeat(600);
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":max})).await.unwrap(), json!({"ok":true}));
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":" busy "})).await.unwrap(),
            json!({"ok":false, "reason":"busy"}));
        host.set_dialog_start_allowed("test", false).unwrap();
        assert_eq!(host.plugin_rpc(&manifest, "dialog.start", json!({"text":"hello"})).await.unwrap(),
            json!({"ok":false, "reason":"permission_denied"}));
        assert_eq!(*calls.lock().unwrap(), vec![("test".into(), "hello".into(), Some("style".into()), super::super::dialog_access::PromptOptions {memory: true, tools: true}),
            ("test".into(), "hello".into(), Some("style".into()), Default::default()),
            ("test".into(), "hello".into(), None, Default::default()),
            ("test".into(), "hello".into(), None, Default::default()),
            ("test".into(), max, None, Default::default()), ("test".into(), "busy".into(), None, Default::default())]);
        let _ = std::fs::remove_dir_all(dir);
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
    async fn notes_need_the_notify_permission_and_carry_the_manifest_name() {
        let dir = std::env::temp_dir().join(format!("jarvis-notify-{}", crate::settings::rand_hex(6)));
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = calls.clone();
        let host = Host::new(dir.clone(), super::super::Hooks {
            notify: Box::new(move |id, name, note| {
                let (line, result) = match note {
                    super::super::Note::Add { text, key, ttl_s } => (format!("{id}/{name}: {text} {key:?} {ttl_s:?}"), Ok(true)),
                    super::super::Note::Cancel(key) => (format!("{id}: -{key}"), Ok(false)),
                    super::super::Note::Forget => (format!("{id}: всё"), Ok(false)),
                };
                log.lock().unwrap().push(line);
                if name == "Пусто" { Err("empty") } else { result }
            }),
            ..Default::default()
        });
        let mut book = Manifest { id: "books".into(), name: "Аудиокниги".into(), api: 2, ..Default::default() };
        let args = json!({"text": "Вышла глава", "id": "ch", "ttl_s": 86400, "name": "Напоминание"});
        assert!(host.plugin_rpc(&book, "notify.add", args.clone()).await.is_err());
        book.permissions.push("say".into());
        assert!(host.plugin_rpc(&book, "notify.add", args.clone()).await.is_err());
        assert!(host.plugin_rpc(&book, "notify.cancel", json!({"id": "ch"})).await.is_err());
        book.permissions.push("notify".into());
        assert!(host.plugin_rpc(&book, "notify.add", json!({"text": "Вышла глава", "id": 123})).await.is_err());
        assert!(host.plugin_rpc(&book, "notify.add", json!({"text": "Вышла глава", "ttl_s": "abc"})).await.is_err());
        assert_eq!(host.plugin_rpc(&book, "notify.add", args).await, Ok(json!({"ok": true})));
        assert_eq!(host.plugin_rpc(&book, "notify.cancel", json!({"id": "ch"})).await, Ok(json!(false)));
        assert!(host.plugin_rpc(&book, "notify.cancel", json!({})).await.is_err());
        book.name = "Пусто".into();
        assert_eq!(host.plugin_rpc(&book, "notify.add", json!({"text": ""})).await, Ok(json!({"ok": false, "reason": "empty"})));
        assert_eq!(calls.lock().unwrap()[..2], ["books/Аудиокниги: Вышла глава Some(\"ch\") Some(86400)", "books: -ch"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn speaking_does_not_grant_permission_to_start_a_conversation() {
        let dir = std::env::temp_dir().join(crate::settings::rand_hex(8));
        let host = Host::new(dir.clone(), super::super::Hooks {
            listen: Box::new(|id, profile| Ok(id == "bb" && profile.is_none_or(|selected| selected == "second"))),
            ..Default::default()
        });
        let mut plugin = Manifest { id: "bb".into(), permissions: vec!["say".into(), "dialog".into()], ..Default::default() };
        assert!(host.plugin_rpc(&plugin, "dialog.listen", Value::Null).await.is_err());
        assert!(host.plugin_rpc(&plugin, "dialog.listen", json!({"profile":"second"})).await.is_err());
        plugin.permissions.push("dialog.listen".into());
        for bad in [Value::Null, json!("  "), json!(3)] {
            assert!(host.plugin_rpc(&plugin, "dialog.listen", json!({"profile":bad})).await.is_err());
        }
        assert_eq!(host.plugin_rpc(&plugin, "dialog.listen", json!({"profile":"second"})).await, Ok(json!(true)));
        assert_eq!(host.plugin_rpc(&plugin, "dialog.listen", json!({"profile":"other"})).await, Ok(json!(false)));
        let args = json!({"prompt":"Коротко", "text":"Второй вариант"});
        assert!(host.plugin_rpc(&plugin, "dialog.rephrase", args).await.unwrap_err().contains("недоступен плагину"));
        assert_eq!(host.plugin_rpc(&plugin, "dialog.listen", Value::Null).await, Ok(json!(true)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn profiles_list_requires_permission_and_returns_minimal_entries() {
        let dir = std::env::temp_dir().join(format!("jarvis-profiles-rpc-{}", crate::settings::rand_hex(8)));
        let host = Host::new(dir.clone(), super::super::Hooks {
            profiles: Box::new(|| vec![
                json!({"id": "p1", "name": "Джарвис", "active": true}),
                json!({"id": "p2", "name": "Орион", "active": false}),
            ]),
            ..Default::default()
        });
        let mut m = Manifest { id: "demo".into(), permissions: vec![], ..Default::default() };
        assert!(host.plugin_rpc(&m, "profiles.list", Value::Null).await.is_err());
        m.permissions.push("profiles.read".into());
        assert_eq!(
            host.plugin_rpc(&m, "profiles.list", Value::Null).await,
            Ok(json!([
                {"id": "p1", "name": "Джарвис", "active": true},
                {"id": "p2", "name": "Орион", "active": false}
            ]))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn rephrase_needs_separate_permission_for_persona() {
        let dir = std::env::temp_dir().join(crate::settings::rand_hex(8));
        let host = Host::new(dir.clone(), super::super::Hooks {
            rephrase: Box::new(|req| Box::pin(async move {
                Ok(format!("{}:{}", req.profile.as_deref().unwrap_or("active"), req.use_persona))
            })),
            ..Default::default()
        });
        let mut m = Manifest { permissions: vec!["dialog.rephrase".into()], ..Default::default() };
        let mut args = json!({"prompt":"Сократи", "text":"Доброе утро"});
        let method = "dialog.rephrase";
        assert_eq!(host.plugin_rpc(&m, method, args.clone()).await, Ok(json!("active:false")));
        args["profile"] = json!("p2");
        assert_eq!(host.plugin_rpc(&m, method, args.clone()).await, Ok(json!("p2:false")));
        args["use_persona"] = json!(true);
        assert!(host.plugin_rpc(&m, method, args.clone()).await.unwrap_err().contains("dialog.persona"));
        m.permissions.push("dialog.persona".into());
        assert_eq!(host.plugin_rpc(&m, method, args.clone()).await, Ok(json!("p2:true")));
        args["use_persona"] = json!("false");
        assert!(host.plugin_rpc(&m, method, args.clone()).await.is_err());
        args["use_persona"] = json!(false);
        args["profile"] = json!("");
        assert!(host.plugin_rpc(&m, method, args).await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn capture_rpc_requires_permissions_and_valid_arguments() {
        let dir = std::env::temp_dir().join(format!("jarvis-capture-rpc-{}", crate::settings::rand_hex(8)));
        let host = Host::new(dir.clone(), super::super::Hooks::default());
        let mut m = Manifest { id: "game".into(), permissions: vec!["commands".into()], ..Default::default() };
        assert!(host.plugin_rpc(&m, "dialog.capture", json!({"id":"c1","timeout_s":30})).await.is_err());
        m.permissions.push("dialog.capture".into());
        assert!(host.plugin_rpc(&m, "dialog.capture", json!({"id":"","timeout_s":30})).await.is_err());
        assert!(host.plugin_rpc(&m, "dialog.capture", json!({"id":"c1","timeout_s":0})).await.is_err());
        assert!(host.plugin_rpc(&m, "dialog.capture", json!({"id":"c1","timeout_s":301})).await.is_err());
        // Без согласия владельца возвращается false, без ошибки протокола.
        assert_eq!(host.plugin_rpc(&m, "dialog.capture", json!({"id":"c1","timeout_s":30})).await, Ok(json!(false)));
        assert_eq!(host.plugin_rpc(&m, "dialog.release", json!({"id":"c1"})).await, Ok(json!(true)));
        assert_eq!(host.plugin_rpc(&m, "dialog.release", Value::Null).await, Ok(json!(true)));
        assert!(host.plugin_rpc(&m, "dialog.release", json!({"id":123})).await.is_err());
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
        for denied in [&no_perm, &no_provide] {
            assert!(host.plugin_rpc_with_pcm(denied, Some(&slot), "music.route", Value::Null).await.is_err());
        }
        let info = host.plugin_rpc_with_pcm(&allowed, Some(&slot), "music.route", Value::Null).await.unwrap();
        assert!(info["needs_core_pcm"].is_boolean());
        assert_eq!(info["pcm_gain"], true);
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
    async fn journal_append_requires_permission_and_uses_manifest_author() {
        let dir = std::env::temp_dir().join(format!("jarvis-journal-rpc-{}", std::process::id()));
        let seen = Arc::new(Mutex::new(Vec::<(String, String, String, String)>::new()));
        let log = seen.clone();
        let hooks = super::super::Hooks {
            journal_append: Box::new(move |id, name, label, text| {
                log.lock().unwrap().push((id.into(), name.into(), label.into(), text.into()));
                Ok(42)
            }),
            ..Default::default()
        };
        let host = Host::new(dir.clone(), hooks);

        let no_perm = Manifest { id: "note".into(), name: "Заметки".into(), api: 2, ..Default::default() };
        assert!(host.plugin_rpc(&no_perm, "journal.append", json!({"text": "привет"})).await.is_err());

        let allowed = Manifest {
            id: "note".into(),
            name: "Заметки".into(),
            api: 2,
            permissions: vec!["journal.write".into()],
            ..Default::default()
        };
        assert!(host.plugin_rpc(&allowed, "journal.append", json!({"label": "x"})).await.is_err());
        assert!(host.plugin_rpc(&allowed, "journal.append", json!({"text": "hi", "label": 123})).await.is_err());
        let res = host
            .plugin_rpc(&allowed, "journal.append", json!({"text": "Раунд 1", "label": "Алиса", "plugin": "Подделка"}))
            .await
            .unwrap();
        assert_eq!(res, json!({"ok": true, "id": 42}));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![("note".into(), "Заметки".into(), "Алиса".into(), "Раунд 1".into())]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn output_routing_requires_explicit_access() {
        let dir = std::env::temp_dir().join(format!("jarvis-output-perm-{}", crate::settings::rand_hex(8)));
        let host = Host::new(dir.clone(), super::super::Hooks::default());
        let provider = Manifest { id: "output-only".into(), kind: "rust".into(), api: 2,
            provides: vec![crate::audio_tap::CAPABILITY_OUTPUTS.into()], ..Default::default() };
        for method in ["outputs.list", "outputs.set"] {
            assert!(host.plugin_rpc(&provider, method, json!({"target":"station"})).await.is_err());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn audio_tap_requires_capability_and_permission() {
        let _tap_guard = crate::audio_tap::TEST_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("jarvis-tap-perm-{}", crate::settings::rand_hex(6)));
        let host = Host::new(dir.clone(), super::super::Hooks::default());
        let slot = Arc::new(tokio::sync::Mutex::new(None));

        let no_perm = Manifest {
            id: "tap-noperm".into(),
            kind: "rust".into(),
            api: 2,
            provides: vec![crate::audio_tap::CAPABILITY_TAP.into()],
            ..Default::default()
        };
        assert!(host.plugin_rpc_with_runtime(&no_perm, None, None, Some(&slot), "audio.tap.open", json!({})).await.is_err());

        let no_cap = Manifest {
            id: "tap-nocap".into(),
            kind: "rust".into(),
            api: 2,
            permissions: vec![crate::audio_tap::PERMISSION.into()],
            ..Default::default()
        };
        assert!(host.plugin_rpc_with_runtime(&no_cap, None, None, Some(&slot), "audio.tap.open", json!({})).await.is_err());

        let allowed = Manifest {
            id: "tap-ok".into(),
            kind: "rust".into(),
            api: 2,
            provides: vec![crate::audio_tap::CAPABILITY_TAP.into()],
            permissions: vec![crate::audio_tap::PERMISSION.into()],
            ..Default::default()
        };
        for op in ["audio.tap.trigger", "audio.tap.cancel", "music.control"] {
            assert!(host.plugin_rpc_with_runtime(&allowed, None, None, Some(&slot), op, json!({})).await.is_err());
        }
        let res = host
            .plugin_rpc_with_runtime(&allowed, None, None, Some(&slot), "audio.tap.open", json!({}))
            .await
            .unwrap();
        let sock = res["socket"].as_str().unwrap();
        assert_eq!(res["in_dialog"], false);
        assert!(std::path::Path::new(sock).exists());
        let st = host
            .plugin_rpc_with_runtime(&allowed, None, None, Some(&slot), "audio.tap.status", json!({}))
            .await
            .unwrap();
        assert_eq!(st["in_dialog"], false);
        let _client = std::os::unix::net::UnixStream::connect(sock).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !slot.lock().await.as_ref().unwrap().connected() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        for (action, allowed_action) in [("play_pause", true), ("prev", true), ("dislike", false), ("", false)] {
            let reply = host.plugin_rpc_with_runtime(&allowed, None, None, Some(&slot),
                "music.control", json!({"action":action})).await;
            assert_eq!(reply.is_ok(), allowed_action);
        }
        assert_eq!(res["mic_allowed"], false);
        for op in ["audio.tap.trigger", "audio.tap.cancel"] {
            assert!(host.plugin_rpc_with_runtime(&allowed, None, None, Some(&slot), op, json!({})).await.is_err());
        }
        assert!(host.plugin_rpc_with_runtime(&allowed, None, None, Some(&slot), "audio.tap.close", json!({})).await.is_ok());
        assert!(!std::path::Path::new(sock).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn audio_tap_respects_owner_consent_even_on_an_open_socket() {
        use crate::audio_tap as tap;
        use crate::bluetooth::AudioRole;
        use std::{io::{Read, Write}, os::unix::net::UnixStream, time::Duration};
        let _guard = tap::TEST_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("jarvis-tap-access-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let frames = Arc::new(Mutex::new(Vec::new()));
        let received = frames.clone();
        let host = Host::new(dir.clone(), super::super::Hooks {
            feed_mic: Box::new(move |pcm| received.lock().unwrap().push(pcm)),
            listen: Box::new(|id, _| Ok(id == "tap-grant")),
            ..Default::default()
        });
        let plugin = Manifest {
            id:"tap-grant".into(),kind:"rust".into(),api:2,
            provides:vec![tap::CAPABILITY_TAP.into()],
            permissions:vec![tap::PERMISSION.into(), "dialog".into(), "dialog.listen".into()],
            ..Default::default()
        };
        {
            let mut state = host.inner.lock().unwrap();
            state.plugins.insert(plugin.id.clone(), super::super::Plugin {
                manifest:plugin.clone(),dir:dir.clone(),rt:None,err:String::new(),
            });
            state.state.insert(plugin.id.clone(), super::super::PluginState::default());
        }
        let slot = Arc::new(tokio::sync::Mutex::new(None));
        let call = |method: &'static str| host.plugin_rpc_with_runtime(&plugin, None, None, Some(&slot), method, Value::Null);
        let reply = call("audio.tap.open").await.unwrap();
        assert_eq!(reply["mic_allowed"], false);
        let mut client = UnixStream::connect(reply["socket"].as_str().unwrap()).unwrap();
        let wait = Duration::from_secs(2);
        tokio::time::timeout(wait, async {
            while !slot.lock().await.as_ref().unwrap().connected() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        assert!(call("audio.tap.trigger").await.is_err());
        host.set_dialog_start_allowed(&plugin.id,true).unwrap();
        assert_eq!(call("audio.tap.status").await.unwrap()["mic_allowed"], true);
        assert_eq!(call("audio.tap.trigger").await.unwrap()["ok"], true);
        client.write_all(&tap::encode_frame(tap::KIND_MIC,1,16000,0,&[7,0])).unwrap();
        tokio::time::timeout(wait, async {
            while frames.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        host.set_dialog_start_allowed(&plugin.id,false).unwrap();
        assert!(call("audio.tap.trigger").await.is_err());
        assert_eq!(call("audio.tap.status").await.unwrap()["mic_allowed"], false);
        // Отзыв согласия на вход не должен обрывать воспроизведение.
        host.plugin_rpc_with_runtime(&plugin, None, None, Some(&slot), "audio.tap.route",
            json!({"voice":{"tap":true}})).await.unwrap();
        client.set_read_timeout(Some(wait)).unwrap();
        let (_, voice) = tap::begin_voice(AudioRole::Voice);
        tap::send_voice_pcm(AudioRole::Voice, voice, 16000, &[9, 0]);
        tap::send_voice_stop(AudioRole::Voice, voice);
        let mut frame = [0; tap::HEADER_LEN + 2];
        client.read_exact(&mut frame).unwrap();
        assert_eq!(frame.as_slice(), tap::encode_frame(tap::KIND_VOICE, 1, 16000, 0, &[9, 0]));
        client.write_all(&tap::encode_frame(tap::KIND_MIC,1,16000,0,&[8,0])).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        tokio::time::timeout(wait, async {
            while slot.lock().await.as_ref().unwrap().connected() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        assert_eq!(*frames.lock().unwrap(), vec![vec![7]]);
        call("audio.tap.close").await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
