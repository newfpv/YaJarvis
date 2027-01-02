//! Lua 5.4 внутри процесса. У каждого плагина своя VM и ограниченная очередь вызовов.
use super::{Host, Manifest, UNINSTALL_WAIT, valid_tool_name};
use mlua::{Function, HookTriggers, Lua, LuaOptions, LuaSerdeExt, StdLib, Table, VmState};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};
#[path = "lua_api.rs"]
mod api;
#[path = "lua_extra.rs"]
mod extra;

type Reply = oneshot::Sender<Result<Value, String>>;
enum Request {
    /// (имя, аргументы, контекст межплагинного вызова или Null, ответ)
    Call(String, Value, Value, Reply),
    /// Ответ на `jarvis.plugins.call_async`: (номер колбэка, результат).
    Deliver(u64, Value),
    Socket(u64, api::ws::Event, oneshot::Sender<()>),
    Configure(Map<String, Value>),
    Event(Value),
    Stop,
}
pub struct Script {
    tx: mpsc::Sender<Request>,
    tools: Vec<Value>,
    commands: bool,
    chat: bool,
    stt: bool,
    tts: bool,
    tts_voices: bool,
    music: bool,
    volume: bool,
    service: bool,
    events: bool,
    status: Arc<Mutex<String>>,
    stopped: Arc<AtomicBool>,
    pub(super) ring: Arc<super::ring::Session>,
    audio: Option<Arc<crate::mp3_stream::Mp3StreamPlayer>>,
    /// Закрывается, когда поток плагина завершился: после stop() таймеры уже ничего не пишут.
    exited: Mutex<Option<oneshot::Receiver<()>>>,
}

struct Capabilities {
    tools: Vec<Value>,
    commands: bool,
    chat: bool,
    stt: bool,
    tts: bool,
    tts_voices: bool,
    music: bool,
    volume: bool,
    service: bool,
    events: bool,
    audio: Option<Arc<crate::mp3_stream::Mp3StreamPlayer>>,
}

struct Vm {
    lua: Lua,
    exports: Table,
    handlers: BTreeMap<String, Function>,
    deadline: Arc<Mutex<Instant>>,
    wall: Arc<Mutex<Instant>>,
    timers: api::Timers,
    callbacks: api::Callbacks,
    sockets: api::ws::Sockets,
    ring: Arc<super::ring::Session>,
    audio: Option<Arc<crate::mp3_stream::Mp3StreamPlayer>>,
}

impl Vm {
    fn open(
        host: Weak<Host>,
        m: &Manifest,
        dir: PathBuf,
        settings: Map<String, Value>,
        status: Arc<Mutex<String>>,
        stopped: Arc<AtomicBool>,
        runtime: tokio::runtime::Handle,
        mailbox: mpsc::WeakSender<Request>,
        ring: Arc<super::ring::Session>,
    ) -> mlua::Result<(Self, Capabilities)> {
        let root = dir.canonicalize().map_err(mlua::Error::external)?;
        let main = dir
            .join(&m.main)
            .canonicalize()
            .map_err(mlua::Error::external)?;
        if !main.starts_with(&root) {
            return Err(mlua::Error::external("main вне папки плагина"));
        }
        let source = std::fs::read(&main).map_err(mlua::Error::external)?;
        if source.len() > 512 * 1024 {
            return Err(mlua::Error::external("скрипт больше 512 КБ"));
        }
        let lua = Lua::new_with(
            StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8,
            LuaOptions::default(),
        )?;
        lua.set_memory_limit(12 * 1024 * 1024)?;
        // Нет загрузки файлов/байткода, package, os, io, debug и корутин, обходящих hook.
        for name in ["dofile", "loadfile", "load", "collectgarbage"] {
            lua.globals().set(name, mlua::Value::Nil)?;
        }
        let deadline = Arc::new(Mutex::new(Instant::now() + Duration::from_secs(2)));
        let until = deadline.clone();
        let wall = Arc::new(Mutex::new(Instant::now() + Duration::from_secs(20)));
        let wall_hook = wall.clone();
        let stop_hook = stopped.clone();
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(1000),
            move |_, _| {
                if stop_hook.load(Ordering::Relaxed)
                    || Instant::now() > *until.lock().unwrap()
                    || Instant::now() > *wall_hook.lock().unwrap()
                {
                    return Err(mlua::Error::external(
                        "Lua: вызов прерван или превышено время выполнения",
                    ));
                }
                Ok(VmState::Continue)
            },
        )?;
        let api = lua.create_table()?;
        let callbacks = api::Callbacks::default();
        let sockets = api::ws::Sockets::default();
        let (timers, audio) = api::install(
            &lua,
            &api,
            &m,
            &root,
            host.clone(),
            stopped.clone(),
            runtime,
            deadline.clone(),
            wall.clone(),
            mailbox,
            callbacks.clone(),
            &sockets,
            ring.clone(),
        )?;
        extra::install(&lua, &api, &host, root.clone(), source.len())?;
        api.set("settings", lua.to_value(&settings)?)?;
        api.set(
            "info",
            lua.to_value(
                &host
                    .upgrade()
                    .map(|h| (h.hooks.info)())
                    .unwrap_or(json!({})),
            )?,
        )?;
        let id = m.id.clone();
        api.set(
            "log",
            lua.create_function(move |_, text: String| {
                log::info!("плагин {id}: {}", super::clip(&text, 600));
                Ok(())
            })?,
        )?;
        api.set(
            "status",
            lua.create_function(move |_, text: String| {
                *status.lock().unwrap() = super::clip(&text, 200);
                Ok(())
            })?,
        )?;
        if m.permissions.iter().any(|p| p == "say") {
            let host = host.clone();
            let stopped = stopped.clone();
            api.set(
                "say",
                lua.create_function(move |_, text: String| {
                    if stopped.load(Ordering::Relaxed) {
                        return Err(mlua::Error::external("плагин остановлен"));
                    }
                    if let Some(h) = host.upgrade() {
                        (h.hooks.say)(super::clip(&text, 600));
                    }
                    Ok(())
                })?,
            )?;
        }
        // Отложенное уведомление (с 0.11.10): колонка молчит и ждёт «что нового». Имя плагина — из манифеста.
        if m.permissions.iter().any(|p| p == "notify") {
            let cancel = (host.clone(), stopped.clone(), m.id.clone(), m.name.clone());
            let (host, stopped, id, name) = (host.clone(), stopped.clone(), m.id.clone(), m.name.clone());
            api.set(
                "notify",
                lua.create_function(move |_, (text, opts): (String, Option<Table>)| {
                    if stopped.load(Ordering::Relaxed) {
                        return Ok((false, Some("stopped".to_string())));
                    }
                    let key = opts.as_ref().map(|o| o.get::<Option<String>>("id")).transpose()?.flatten();
                    let days = opts.as_ref().map(|o| o.get::<Option<f64>>("ttl_days")).transpose()?.flatten();
                    let ttl_s = match days {
                        Some(d) if !d.is_finite() => return Ok((false, Some("invalid_ttl".to_string()))),
                        Some(d) => Some((d * 86400.0) as i64),
                        None => None,
                    };
                    let note = super::Note::Add { text: &text, key: key.as_deref(), ttl_s };
                    let result = host.upgrade().map_or(Err("unavailable"), |h| (h.hooks.notify)(&id, &name, note));
                    Ok(match result {
                        Ok(_) => (true, None),
                        Err(reason) => (false, Some(reason.to_string())),
                    })
                })?,
            )?;
            let (host, stopped, id, name) = cancel;
            api.set(
                "notify_cancel",
                lua.create_function(move |_, key: String| {
                    if stopped.load(Ordering::Relaxed) {
                        return Ok(false);
                    }
                    Ok(host.upgrade().is_some_and(|h| (h.hooks.notify)(&id, &name, super::Note::Cancel(&key)).unwrap_or(false)))
                })?,
            )?;
        }
        let json_api = lua.create_table()?;
        json_api.set(
            "encode",
            lua.create_function(|lua, v: mlua::Value| {
                let v: Value = lua.from_value(v)?;
                serde_json::to_string(&v).map_err(mlua::Error::external)
            })?,
        )?;
        json_api.set(
            "decode",
            lua.create_function(|lua, s: String| {
                let v: Value = serde_json::from_str(&s).map_err(mlua::Error::external)?;
                lua.to_value(&v)
            })?,
        )?;
        let dir = root.clone();
        json_api.set("read", lua.create_function(move |lua, name: String| {
            let Some(bytes) = extra::read(&dir, &name, extra::FILE_MAX)? else { return Ok(mlua::Value::Nil) };
            // Блокнот Windows сохраняет UTF-8 с меткой в начале.
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            let value: Value = serde_json::from_slice(bytes).map_err(|e| mlua::Error::external(format!("{name}: {e}")))?;
            lua.to_value(&value)
        })?)?;
        api.set("json", json_api)?;
        #[cfg(test)]
        api.set("test_sleep", lua.create_function(|_, ms: u64| { std::thread::sleep(Duration::from_millis(ms)); Ok(()) })?)?;
        lua.globals().set("jarvis", api)?;
        let exports: Table = lua
            .load(&source)
            .set_name(&m.main)
            .set_mode(mlua::ChunkMode::Text)
            .eval()?;
        let mut defs = vec![];
        let mut handlers = BTreeMap::new();
        if let Some(ts) = exports.get::<Option<Table>>("tools")? {
            if !m.permissions.iter().any(|p| p == "tools") {
                return Err(mlua::Error::external("нужно право tools"));
            }
            for t in ts.sequence_values::<Table>() {
                let t = t?;
                let name: String = t.get("name")?;
                if !valid_tool_name(&name) || handlers.contains_key(&name) {
                    return Err(mlua::Error::external(
                        "недопустимое или повторное имя инструмента",
                    ));
                }
                let description: String = t.get("description")?;
                let parameters: Value = lua.from_value(t.get("parameters")?)?;
                if !parameters.is_object() {
                    return Err(mlua::Error::external(
                        "parameters должен быть объектом JSON Schema",
                    ));
                }
                handlers.insert(name.clone(), t.get::<Function>("handler")?);
                defs.push(json!({"type":"function","name":name,"description":description,"parameters":parameters}));
                if defs.len() > 64 {
                    return Err(mlua::Error::external("слишком много инструментов"));
                }
            }
        }
        if !m.actions.is_empty() && exports.get::<Option<Function>>("panel_action")?.is_none() {
            return Err(mlua::Error::external("Для actions нужна функция panel_action"));
        }
        if m.live_page && exports.get::<Option<Function>>("page_render")?.is_none() {
            return Err(mlua::Error::external("Для live_page нужна функция page_render"));
        }
        if !m.widgets.is_empty() && exports.get::<Option<Function>>("widget_render")?.is_none() {
            return Err(mlua::Error::external("Для widgets нужна функция widget_render"));
        }
        let commands = exports.get::<Option<Function>>("command")?.is_some();
        let voice_command = exports.get::<Option<Function>>("voice_command")?.is_some();
        let wants_voice_route = !m.wake_phrase.is_empty()
            || !m.command_prefixes.is_empty()
            || m.permissions.iter().any(|p| p == "dialog.capture");
        if voice_command != wants_voice_route {
            return Err(mlua::Error::external("Для голосового маршрута нужна функция voice_command"));
        }
        if (commands || voice_command) && !m.permissions.iter().any(|p| p == "commands") {
            return Err(mlua::Error::external("нужно право commands"));
        }
        let events = exports.get::<Option<Function>>("on_event")?.is_some();
        if events && !m.permissions.iter().any(|p| p == "events") {
            return Err(mlua::Error::external("нужно право events"));
        }
        let chat = exports.get::<Option<Function>>("chat")?.is_some();
        if chat != m.provides("llm") {
            return Err(mlua::Error::external("Для текстового провайдера нужны provides: [\"llm\"] и функция chat"));
        }
        let stt = exports.get::<Option<Function>>("transcribe")?.is_some();
        if stt != m.provides("stt") {
            return Err(mlua::Error::external("Для провайдера распознавания нужны provides: [\"stt\"] и функция transcribe"));
        }
        let tts = exports.get::<Option<Function>>("speak")?.is_some();
        if tts != m.provides("tts") {
            return Err(mlua::Error::external("Для провайдера озвучки нужны provides: [\"tts\"] и функция speak"));
        }
        let tts_voices = tts && exports.get::<Option<Function>>("voices")?.is_some();
        let music = exports.get::<Option<Function>>("music")?.is_some();
        if music != m.provides("music") {
            return Err(mlua::Error::external("Для музыкального провайдера нужны provides: [\"music\"] и функция music"));
        }
        let volume = music && exports.get::<Option<Function>>("volume")?.is_some();
        let service = exports.get::<Option<Function>>("service")?.is_some();
        if service
            && !(super::modules::official_lua_service(&m.id)
                && m.provides == [m.id.clone()]
                && host.upgrade().is_some_and(|h| h.official(&m.id)))
        {
            return Err(mlua::Error::external("Недостаточно прав для сервисного провайдера"));
        }
        let vm = Self {
            lua,
            exports,
            handlers,
            deadline,
            wall,
            timers,
            callbacks,
            sockets,
            ring,
            audio: audio.clone(),
        };
        vm.lifecycle("init")?;
        Ok((
            vm,
            Capabilities {
                tools: defs,
                commands,
                chat,
                stt,
                tts,
                tts_voices,
                music,
                volume,
                service,
                events,
                audio,
            },
        ))
    }
    fn budget_for(&self, wall_secs: u64) {
        *self.deadline.lock().unwrap() = Instant::now() + Duration::from_secs(2);
        *self.wall.lock().unwrap() = Instant::now() + Duration::from_secs(wall_secs);
    }
    fn budget(&self) {
        self.budget_for(20);
    }
    fn tick(&self) {
        for (id, function) in api::due(&self.timers) {
            self.budget();
            if let Err(e) = function.call::<()>(()) {
                self.ring.release();
                self.timers.lock().unwrap().remove(&id);
                log::info!("таймер Lua: {}", super::clip(&e.to_string(), 200));
            }
        }
    }
    fn lifecycle(&self, name: &str) -> mlua::Result<()> {
        self.budget();
        if let Some(f) = self.exports.get::<Option<Function>>(name)? {
            f.call::<()>(())?;
        }
        Ok(())
    }
    fn deliver(&self, id: u64, value: Value) {
        let Some(f) = self.callbacks.lock().unwrap().remove(&id) else {
            return;
        };
        self.budget();
        let arg = match self.lua.to_value(&value) {
            Ok(v) => v,
            Err(e) => {
                self.ring.release();
                return log::info!("колбэк Lua: {}", super::clip(&e.to_string(), 200));
            },
        };
        if let Err(e) = f.call::<()>(arg) {
            self.ring.release();
            log::info!("колбэк Lua: {}", super::clip(&e.to_string(), 200));
        }
    }
    fn call(&self, name: &str, args: Value, ctx: Value) -> mlua::Result<Value> {
        let f = match name {
            "panel.action" => {
                self.budget_for(20);
                self.exports.get::<Function>("panel_action")?
            }
            "panel.page.render" => {
                self.budget_for(15);
                self.exports.get::<Function>("page_render")?
            }
            "panel.widget.render" => {
                self.budget_for(10);
                self.exports.get::<Function>("widget_render")?
            }
            "panel.widget.action" => {
                self.budget_for(15);
                self.exports.get::<Function>("widget_action")?
            }
            "voice.command" => {
                self.budget();
                self.exports.get::<Function>("voice_command")?
            }
            "stt.transcribe" => {
                self.budget_for(30);
                self.exports.get::<Function>("transcribe")?
            }
            "tts.speak" => {
                self.budget_for(30);
                self.exports.get::<Function>("speak")?
            }
            "tts.voices" => {
                self.budget_for(20);
                self.exports.get::<Function>("voices")?
            }
            "command" => {
                self.budget();
                self.exports.get::<Function>("command")?
            }
            "llm.chat" => {
                self.budget();
                self.exports.get::<Function>("chat")?
            }
            "music" => {
                self.budget_for(30);
                self.exports.get::<Function>("music")?
            }
            "music.volume" => {
                self.budget_for(5);
                self.exports.get::<Function>("volume")?
            }
            "uninstall" => {
                self.budget_for(5);
                match self.exports.get::<Option<Function>>("on_uninstall")? {
                    Some(f) => f,
                    None => return Ok(Value::Null),
                }
            }
            "service" => {
                self.budget_for(25);
                self.exports.get::<Function>("service")?
            }
            _ => {
                self.budget();
                self.handlers
                    .get(name)
                    .ok_or_else(|| mlua::Error::external("нет инструмента"))?
                    .clone()
            }
        };
        let ctx = if ctx.is_null() { mlua::Value::Nil } else { self.lua.to_value(&ctx)? };
        let result: mlua::Value = f.call((self.lua.to_value(&args)?, ctx))?;
        self.lua.from_value(result)
    }
    fn configure(&self, settings: Map<String, Value>) -> mlua::Result<()> {
        self.budget();
        let api: Table = self.lua.globals().get("jarvis")?;
        let value = self.lua.to_value(&settings)?;
        api.set("settings", value.clone())?;
        if let Some(f) = self.exports.get::<Option<Function>>("configure")? {
            f.call::<()>(value)?;
        }
        Ok(())
    }
    fn event(&self, payload: Value) -> mlua::Result<()> {
        let Some(f) = self.exports.get::<Option<Function>>("on_event")? else {
            return Ok(());
        };
        *self.deadline.lock().unwrap() = Instant::now() + Duration::from_millis(500);
        *self.wall.lock().unwrap() = Instant::now() + Duration::from_secs(3);
        f.call::<()>(self.lua.to_value(&payload)?)
    }
}

impl Script {
    pub async fn start(
        host: Arc<Host>,
        m: Manifest,
        dir: PathBuf,
        settings: Map<String, Value>,
    ) -> Result<Arc<Self>, String> {
        let (tx, mut rx) = mpsc::channel(16);
        let mailbox = tx.downgrade();
        let (ready, wait) = oneshot::channel();
        let (exit_tx, exited) = oneshot::channel::<()>();
        let status = Arc::new(Mutex::new(String::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        let lifetime = super::ring::Lifetime::new(m.permissions.iter().any(|p| p == super::ring::PERMISSION));
        let ring = lifetime.0.clone();
        let (st, stop) = (status.clone(), stopped.clone());
        let host = Arc::downgrade(&host);
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name(format!("lua-{}", m.id))
            .stack_size(512 * 1024)
            .spawn(move || {
                let _exit = exit_tx; // уходит последним, после vm и аренды кольца
                let lifetime = lifetime;
                let (vm, caps) = match Vm::open(
                    host,
                    &m,
                    dir,
                    settings,
                    st.clone(),
                    stop.clone(),
                    runtime.clone(),
                    mailbox,
                    lifetime.0.clone(),
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = ready.send(Err(e.to_string()));
                        return;
                    }
                };
                if ready.send(Ok(caps)).is_err() {
                    return;
                }
                while !stop.load(Ordering::Relaxed) {
                    vm.tick();
                    let next = api::next_at(&vm.timers);
                    let req = match runtime.block_on(async {
                        match next {
                            Some(at) => {
                                let wait = at.saturating_duration_since(Instant::now());
                                tokio::time::timeout(wait, rx.recv()).await.ok()
                            }
                            None => Some(rx.recv().await),
                        }
                    }) {
                        Some(Some(req)) => req,
                        Some(None) => break,
                        None => continue,
                    };
                    match req {
                        Request::Stop => {
                            break;
                        }
                        Request::Configure(s) => {
                            if let Err(e) = vm.configure(s) {
                                vm.ring.release();
                                *st.lock().unwrap() = super::clip(&user_error(&e.to_string()), 200);
                            }
                        }
                        Request::Event(ev) => {
                            if let Err(e) = vm.event(ev) {
                                vm.ring.release();
                                log::debug!("on_event Lua: {}", super::clip(&e.to_string(), 200));
                            }
                        }
                        Request::Deliver(id, value) => vm.deliver(id, value),
                        Request::Socket(id, event, done) => {
                            vm.budget();
                            if api::ws::deliver(&vm.lua, &vm.sockets, id, event).is_err() {
                                vm.ring.release();
                                log::info!("Ошибка обработчика WebSocket в Lua, соединение закрыто");
                            }
                            let _ = done.send(());
                        }
                        Request::Call(name, args, ctx, reply) => {
                            if !reply.is_closed() {
                                let _ = reply.send(vm.call(&name, args, ctx).map_err(|e| {
                                    vm.ring.release();
                                    let full = e.to_string();
                                    log::debug!("Lua {name}: {}", super::clip(&full, 600));
                                    user_error(&full)
                                }));
                            }
                        }
                    }
                }
                stop.store(true, Ordering::Relaxed);
                drop(vm); // таймеры и хранилище закрываются до сигнала о выходе
            })
            .map_err(|e| e.to_string())?;
        let caps = wait.await.map_err(|e| e.to_string())??;
        Ok(Arc::new(Self {
            tx,
            tools: caps.tools,
            commands: caps.commands,
            chat: caps.chat,
            stt: caps.stt,
            tts: caps.tts,
            tts_voices: caps.tts_voices,
            music: caps.music,
            volume: caps.volume,
            service: caps.service,
            events: caps.events,
            status,
            stopped,
            ring,
            audio: caps.audio,
            exited: Mutex::new(Some(exited)),
        }))
    }
    pub fn running(&self) -> bool {
        !self.stopped.load(Ordering::Relaxed)
    }
    pub fn supports_service(&self) -> bool {
        self.service && self.running()
    }
    pub async fn service(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if !self.supports_service() {
            return Err("Плагин отключён".into());
        }
        self.request_timeout("service", json!({"method": method, "params": params}), timeout).await
    }
    pub fn tools(&self) -> Vec<Value> {
        if self.stopped.load(Ordering::Relaxed) {
            vec![]
        } else {
            self.tools.clone()
        }
    }
    /// Плагин удаляют: он ещё работает и может отозвать токен или прибрать за собой (#232).
    pub(super) async fn uninstall(&self) -> Result<Value, String> {
        self.request_timeout("uninstall", Value::Null, UNINSTALL_WAIT).await
    }
    pub(super) async fn panel_action(&self, args: Value) -> Result<Value, String> {
        self.request("panel.action", args).await
    }
    pub(super) async fn page(&self, args: Value) -> Result<Value, String> {
        self.request_timeout("panel.page.render", args, Duration::from_secs(15)).await
    }
    pub(super) async fn widget_render(&self, args: Value) -> Result<Value, String> {
        self.request_timeout("panel.widget.render", args, Duration::from_secs(10)).await
    }
    pub(super) async fn widget_action(&self, args: Value) -> Result<Value, String> {
        self.request_timeout("panel.widget.action", args, Duration::from_secs(15)).await
    }
    async fn request(&self, name: &str, args: Value) -> Result<Value, String> {
        self.request_timeout(name, args, Duration::from_secs(21)).await
    }
    async fn request_timeout(&self, name: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        self.request_ctx(name, args, Value::Null, timeout).await
    }
    async fn request_ctx(&self, name: &str, args: Value, ctx: Value, timeout: Duration) -> Result<Value, String> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err("плагин остановлен".into());
        }
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Request::Call(name.into(), args, ctx, tx)).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => "Lua-плагин занят".to_string(),
            mpsc::error::TrySendError::Closed(_) => "плагин остановлен".to_string(),
        })?;
        tokio::time::timeout(timeout, rx)
            .await
            .map_err(|_| "Lua: время ожидания истекло".to_string())?
            .map_err(|e| e.to_string())?
    }

    pub fn supports_chat(&self) -> bool {
        self.chat && !self.stopped.load(Ordering::Relaxed)
    }

    pub fn supports_stt(&self) -> bool {
        self.stt && !self.stopped.load(Ordering::Relaxed)
    }

    pub fn supports_tts(&self) -> bool {
        self.tts && !self.stopped.load(Ordering::Relaxed)
    }

    pub fn supports_tts_voices(&self) -> bool {
        self.tts_voices && !self.stopped.load(Ordering::Relaxed)
    }

    pub fn supports_music(&self) -> bool {
        self.music && !self.stopped.load(Ordering::Relaxed)
    }

    pub async fn music(&self, params: Value, timeout: Duration) -> Result<Value, String> {
        if !self.supports_music() {
            return Err("Музыкальный плагин отключён".into());
        }
        self.request_timeout("music", params, timeout).await
    }

    pub async fn music_volume(&self, params: Value) -> Result<(), String> {
        if !self.supports_music() {
            return Err("Музыкальный плагин отключён".into());
        }
        if let Some(audio) = &self.audio
            && let Some(v) = params["v"].as_f64()
        {
            audio.set_gain(v as f32);
            if !self.volume {
                return Ok(());
            }
        }
        if !self.volume {
            return Ok(());
        }
        self.request_timeout("music.volume", params, Duration::from_secs(3))
            .await
            .map(|_| ())
    }

    pub async fn chat(&self, args: Value) -> Result<Value, String> {
        if !self.supports_chat() {
            return Err("Текстовый плагин отключён".into());
        }
        self.request("llm.chat", args).await
    }

    pub(super) async fn voice_command(&self, args: Value, timeout: Duration) -> Result<Value, String> {
        self.request_timeout("voice.command", args, timeout).await
    }

    pub async fn transcribe(&self, args: Value) -> Result<Value, String> {
        if !self.supports_stt() {
            return Err("Плагин распознавания отключён".into());
        }
        self.request_timeout("stt.transcribe", args, Duration::from_secs(32)).await
    }

    pub async fn speak(&self, args: Value) -> Result<Value, String> {
        if !self.supports_tts() {
            return Err("Плагин озвучки отключён".into());
        }
        self.request_timeout("tts.speak", args, Duration::from_secs(32)).await
    }

    pub async fn voices(&self) -> Result<Value, String> {
        if !self.supports_tts() {
            return Err("Плагин озвучки отключён".into());
        }
        if !self.supports_tts_voices() {
            return Ok(json!([]));
        }
        self.request("tts.voices", Value::Null).await
    }
    pub async fn call_tool(&self, name: &str, args: &str, speaker: Option<&crate::bio::SpeakerMatch>) -> Option<String> {
        if !self.tools.iter().any(|t| t["name"] == name) {
            return None;
        }
        let args = match serde_json::from_str(args) {
            Ok(v) => v,
            Err(e) => return Some(format!("Неверные аргументы: {e}")),
        };
        let ctx = speaker.map_or(Value::Null, |who| json!({ "speaker": who }));
        Some(match self.request_ctx(name, args, ctx, Duration::from_secs(21)).await {
            Ok(Value::String(s)) => s,
            Ok(v) => v.to_string(),
            Err(e) => format!("Ошибка Lua-плагина: {e}"),
        })
    }
    /// Вызов инструмента другим плагином: структурный ответ и контекст `{caller, request_id}`.
    pub async fn call_tool_ctx(&self, name: &str, args: Value, ctx: Value, timeout: Duration) -> Result<Value, String> {
        self.request_ctx(name, args, ctx, timeout).await
    }
    pub async fn command(&self, text: &str) -> Option<String> {
        self.command_outcome(text).await.into_option()
    }
    pub async fn command_outcome(&self, text: &str) -> super::CommandOutcome {
        self.command_outcome_with_speaker(text, None).await
    }
    pub async fn command_outcome_with_speaker(
        &self,
        text: &str,
        speaker: Option<&crate::bio::SpeakerMatch>,
    ) -> super::CommandOutcome {
        if !self.commands {
            return super::CommandOutcome::None;
        }
        let ctx = match speaker {
            Some(sp) => json!({ "speaker": sp }),
            None => Value::Null,
        };
        match self
            .request_ctx(
                "command",
                Value::String(super::command_text(text)),
                ctx,
                Duration::from_secs(21),
            )
            .await
        {
            Ok(Value::String(s)) => super::CommandOutcome::Handled(s),
            Ok(v) if v["handled"].as_bool() == Some(true) => {
                super::CommandOutcome::Handled(v["answer"].as_str().unwrap_or("").into())
            }
            Ok(v) if v["passthrough"].as_bool() == Some(true) => super::CommandOutcome::Passthrough,
            Err(e) => {
                log::info!("команда Lua: {e}");
                super::CommandOutcome::None
            }
            _ => super::CommandOutcome::None,
        }
    }
    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }
    pub fn configure(&self, s: Map<String, Value>) {
        if let Err(e) = self.tx.try_send(Request::Configure(s)) {
            *self.status.lock().unwrap() = format!("настройки не применены: {e}");
        }
    }
    pub(super) fn listens_for_events(&self) -> bool {
        self.events && self.running()
    }

    /// Отправить событие диалога в `on_event` без ожидания ответа.
    pub fn emit_event(&self, payload: Value) {
        if !self.events || self.stopped.load(Ordering::Relaxed) {
            return;
        }
        if let Err(e) = self.tx.try_send(Request::Event(payload)) {
            log::debug!("on_event Lua: пропущено: {e}");
        }
    }
    pub async fn stop(&self) {
        self.ring.close();
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(audio) = &self.audio {
            audio.stop();
        }
        let _ = self.tx.try_send(Request::Stop);
        // дождаться, пока поток доработает текущий вызов или таймер (их время и так ограничено)
        let exited = self.exited.lock().unwrap().take();
        if let Some(rx) = exited {
            let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
        }
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        self.timers.lock().unwrap().clear();
        self.callbacks.lock().unwrap().clear();
        if let Some(audio) = &self.audio {
            audio.stop();
        }
    }
}

/// Ошибка Lua для человека: текст из error() без «runtime error», места в скрипте и трассировки стека.
pub(crate) fn user_error(raw: &str) -> String {
    let mut s = raw.split("stack traceback:").next().unwrap_or(raw).trim();
    for prefix in ["runtime error:", "callback error:", "error:"] {
        s = s.strip_prefix(prefix).map_or(s, str::trim);
    }
    while let Some(rest) = s.strip_prefix("[string \"").and_then(|r| r.split_once("\"]:")).map(|(_, r)| r) {
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        s = rest.strip_prefix(':').unwrap_or(rest).trim();
    }
    if s.is_empty() { raw.trim().to_string() } else { s.to_string() }
}

#[cfg(test)]
#[path = "lua_ws_tests.rs"]
mod ws_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{Hooks, Host};

    #[test]
    fn user_error_hides_lua_location_and_traceback() {
        let raw = "runtime error: [string \"main.lua\"]:361: Укажите OAuth-токен Яндекс Музыки в разделе «Подключения»\nstack traceback:\n  [C]: in ?\n  [C]: in function 'error'";
        assert_eq!(user_error(raw), "Укажите OAuth-токен Яндекс Музыки в разделе «Подключения»");
        assert_eq!(user_error("плагин остановлен"), "плагин остановлен");
    }
    #[tokio::test]
    async fn installs_example_zip_and_runs_it() {
        use std::io::Write;
        let dir =
            std::env::temp_dir().join(format!("jarvis-lua-zip-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, source) in [
            (
                "plugin.json",
                include_str!("../../../../plugins/examples/lua-coin/plugin.json"),
            ),
            (
                "main.lua",
                include_str!("../../../../plugins/examples/lua-coin/main.lua"),
            ),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(source.as_bytes()).unwrap();
        }
        let raw = zip.finish().unwrap().into_inner();
        let host = Host::new(dir.clone(), Hooks::default());
        host.install(&raw, "file", false).await.unwrap();
        let answer = host.command("Джарвис, подбрось монетку!").await.unwrap();
        assert!(
            answer == "Выпало: орёл" || answer == "Выпало: решка",
            "{answer}"
        );
        assert!(host.call_tool("flip_coin", "{}").await.is_some());
        host.uninstall("lua-coin").await.unwrap();
        assert!(host.tools().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
    pub(super) async fn fixture(source: &str, permissions: Vec<&str>) -> (Arc<Host>, PathBuf) {
        fixture_hooks(source, permissions, Hooks::default()).await
    }
    async fn fixture_hooks(
        source: &str,
        permissions: Vec<&str>,
        hooks: Hooks,
    ) -> (Arc<Host>, PathBuf) {
        fixture_with(source, permissions, hooks, &["127.0.0.1"]).await
    }
    async fn fixture_with(
        source: &str,
        permissions: Vec<&str>,
        hooks: Hooks,
        network_allow: &[&str],
    ) -> (Arc<Host>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-lua-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins/demo");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("main.lua"), source).unwrap();
        std::fs::write(plugin.join("plugin.json"),json!({"id":"demo","name":"Lua demo","version":"1","kind":"lua","category":"fun","main":"main.lua","permissions":permissions,
            "network_allow":network_allow,"settings":[{"key":"answer","type":"text","default":"орел"}]}).to_string()).unwrap();
        let host = Host::new(dir.clone(), hooks);
        host.load().await;
        (host, dir)
    }
    /// Пример из docs/WIDGETS.md работает как написан.
    #[tokio::test]
    async fn documented_widget_counts_glasses() {
        let doc = include_str!("../../../../docs/WIDGETS.md");
        let code = |name: &str| {
            let block = &doc[doc.find(&format!("<!-- проверяется тестом: {name} -->")).unwrap()..];
            let start = block.find("```").unwrap();
            let body = start + block[start..].find('\n').unwrap() + 1;
            block[body..body + block[body..].find("\n```").unwrap()].to_string()
        };
        let dir = std::env::temp_dir().join(format!("jarvis-doc-widget-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins/water-log");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.json"), code("manifest")).unwrap();
        std::fs::write(plugin.join("main.lua"), code("lua")).unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        assert_eq!(host.list_widgets()[0]["id"], "plugin:water-log:today", "{:?}", host.list());
        let view = host.render_widget("water-log", "today", Value::Null, false).await.unwrap();
        assert_eq!(view["blocks"][0]["value"], "0 из 8");
        assert_eq!(view["blocks"].as_array().unwrap().len(), 3);
        let done = host.widget_action("water-log", "today", "add", Value::Null).await.unwrap();
        assert_eq!((done["message"].as_str(), done["view"]["blocks"][0]["value"].as_str()), (Some("Записал"), Some("1 из 8")));
        assert_eq!(done["view"]["blocks"][1]["value"], 1.0);
        host.widget_action("water-log", "today", "reset", Value::Null).await.unwrap();
        let view = host.render_widget("water-log", "today", Value::Null, false).await.unwrap();
        assert_eq!(view["blocks"][0]["value"], "0 из 8");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plugins_call_each_other_with_ids_timeouts_and_no_deadlocks() {
        let dir = std::env::temp_dir().join(format!("jarvis-p2p-{}", crate::settings::rand_hex(6)));
        for (id, perms, source) in [
            ("search", vec!["tools", "plugins"], r#"return {tools={
                {name='find',description='поиск',parameters={type='object'},handler=function(args, ctx)
                    return {query=args.q, caller=ctx and ctx.caller, request_id=ctx and ctx.request_id, hits={'a','b'}}
                end},
                {name='back',description='обратно',parameters={type='object'},handler=function(args, ctx)
                    return jarvis.plugins.call('agent', 'ask', {q='x'})
                end},
                {name='slow',description='долго',parameters={type='object'},handler=function()
                    local t = jarvis.now() while jarvis.now() - t < 1500 do end return 'late'
                end},
            }}"#),
            ("agent", vec!["tools", "plugins"], r#"
            local async_result = nil
            return {tools={
                {name='ask',description='спросить',parameters={type='object'},handler=function(args)
                    return jarvis.plugins.call('search', 'find', {q=args.q})
                end},
                {name='loop',description='кольцо',parameters={type='object'},handler=function()
                    return jarvis.plugins.call('search', 'back', {})
                end},
                {name='list',description='список',parameters={type='object'},handler=function()
                    return jarvis.plugins.list()
                end},
                {name='missing',description='нет',parameters={type='object'},handler=function()
                    return jarvis.plugins.call('search', 'nope', {})
                end},
                {name='slow',description='таймаут',parameters={type='object'},handler=function()
                    return jarvis.plugins.call('search', 'slow', {}, {timeout_ms=1000})
                end},
                {name='later',description='асинхронно',parameters={type='object'},handler=function()
                    return jarvis.plugins.call_async('search', 'find', {q='async'}, nil, function(r) async_result = r end)
                end},
                {name='result',description='результат',parameters={type='object'},handler=function()
                    return async_result or false
                end},
            }}"#),
        ] {
            let plugin = dir.join("plugins").join(id);
            std::fs::create_dir_all(&plugin).unwrap();
            std::fs::write(plugin.join("main.lua"), source).unwrap();
            std::fs::write(plugin.join("plugin.json"), json!({"id":id,"name":id,"version":"1","kind":"lua",
                "category":"fun","main":"main.lua","permissions":perms}).to_string()).unwrap();
        }
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let call = |tool: &'static str| {
            let host = host.clone();
            async move {
                let rt = host.inner.lock().unwrap().plugins["agent"].rt.clone().unwrap();
                rt.call_tool_value(tool, json!({"q": "погода"}), Value::Null, Duration::from_secs(10)).await.unwrap()
            }
        };
        let r = call("ask").await.unwrap();
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["query"], "погода");
        assert_eq!(r["result"]["caller"], "agent");
        assert_eq!(r["result"]["request_id"], r["request_id"]);
        assert_eq!(r["result"]["hits"][1], "b");
        let r = call("loop").await.unwrap();
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["ok"], false, "{r}");
        assert_eq!(r["result"]["code"], "denied", "{r}");
        let list = call("list").await.unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
        assert_eq!(list[0]["id"], "search");
        assert_eq!(call("missing").await.unwrap()["code"], "not_found");
        assert_eq!(call("slow").await.unwrap()["code"], "timeout");
        let id = call("later").await.unwrap();
        assert!(id.as_str().unwrap().starts_with("agent:"), "{id}");
        let delivered = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let r = call("result").await.unwrap();
                if r != false {
                    break r;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(delivered["ok"], true, "{delivered}");
        assert_eq!(delivered["request_id"], id);
        assert_eq!(delivered["result"]["query"], "async");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn station_diagnostics_requires_permission_and_returns_structured_data() {
        let source = r#"return {tools={{name='probe',description='x',parameters={type='object'},handler=function()
            if not jarvis.station_diagnostics then return {available = false} end
            return jarvis.station_diagnostics('logs', 'media', 5)
        end}}}"#;
        for allowed in [false, true] {
            let permissions = if allowed { vec!["tools", "station_diagnostics"] } else { vec!["tools"] };
            let hooks = Hooks {
                station_diagnostics: Box::new(|section, source, limit| {
                    Ok(json!({"section": section, "source": source, "limit": limit}))
                }),
                ..Hooks::default()
            };
            let (host, dir) = fixture_hooks(source, permissions, hooks).await;
            let response = host.call_tool("probe", "{}").await.unwrap();
            let expected = if allowed {
                json!({"section": "logs", "source": "media", "limit": 5})
            } else {
                json!({"available": false})
            };
            assert_eq!(serde_json::from_str::<Value>(&response).unwrap(), expected);
            host.stop_all().await;
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn rgb_ring_lua_actual_runtime_writes_and_restores_fake_sysfs() {
        // GLOBAL is a production OnceLock. Exercise the actual runtime in a
        // fresh test process, never replacing GLOBAL in concurrently run tests.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "plugins::lua::tests::rgb_ring_lua_fake_sysfs_child", "--ignored", "--nocapture"])
            .env("JARVIS_RGB_TEST_CHILD", "1")
            .output().unwrap();
        let out = String::from_utf8_lossy(&child.stdout);
        let err = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success() && out.contains("1 passed"), "{out}\n{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "Runs only in the isolated child of the fake-sysfs integration test"]
    async fn rgb_ring_lua_fake_sysfs_child() {
        if std::env::var("JARVIS_RGB_TEST_CHILD").as_deref() != Ok("1") { return; }
        let (led_dir, leds) = crate::led::plum_fixture();
        leds.make_global();

        let source = r#"local frame={{255,0,0},{0,255,0},{0,0,255}}
            return {tools={
                {name='rgb_start', description='x', parameters={type='object'},handler=function()
                    assert(jarvis.led.capabilities().supported)
                    return jarvis.led.set_rgb(frame,2000)
                end},
                {name='rgb_end', description='x', parameters={type='object'},handler=function()
                    return jarvis.led.release()
                end},
                {name='rgb_error', description='x', parameters={type='object'},handler=function()
                    assert(jarvis.led.set_rgb(frame,2000))
                    error('fixture error')
                end},
            }}"#;
        let (host, dir) = fixture(source, vec!["tools","led.rgb"]).await;
        let read = |name: &str, attribute: &str| {
            std::fs::read_to_string(led_dir.join(name).join(attribute)).unwrap()
        };
        let assert_active = || {
            for (g, active) in ["red","green","blue"].iter().enumerate() {
                for color in ["red","green","blue"] {
                    let name = format!("plum:{color}:ring{}", g+1);
                    assert_eq!(read(&name,"brightness").parse::<u32>().unwrap() > 0, color == *active);
                }
            }
        };
        let assert_restored = || {
            for group in 1..=3 {
                for color in ["red","green","blue"] {
                    let name = format!("plum:{color}:ring{group}");
                    assert_eq!(read(&name,"brightness").parse::<u32>().unwrap(), if color=="red" {23} else {0});
                    assert_eq!(read(&name,"trigger"), if color=="red" {"[none] led_ring_fb"} else {"led_ring_fb"});
                }
            }
            for name in ["plum:red:mute","plum:white:clock-a1","plum:sync:clock-0"] {
                assert_eq!(read(name,"brightness"),"77");
            }
        };
        let reset_fake_triggers = || {
            // Sysfs reports the active trigger in brackets. Plain fixture files
            // don't, so restore kernel-style text before another acquisition.
            for group in 1..=3 {
                for color in ["green","blue"] {
                    std::fs::write(led_dir.join(format!("plum:{color}:ring{group}/trigger")), "none [led_ring_fb]").unwrap();
                }
            }
        };
        assert_eq!(host.call_tool("rgb_start","{}").await.as_deref(), Some("true"));
        assert_active();
        assert_eq!(host.call_tool("rgb_end","{}").await.as_deref(), Some("true"));
        assert_restored();
        reset_fake_triggers();
        tokio::time::sleep(Duration::from_millis(60)).await;
        let err = host.call_tool("rgb_error","{}").await.unwrap();
        assert!(err.contains("fixture error"), "{err}");
        assert_restored();
        reset_fake_triggers();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(host.call_tool("rgb_start","{}").await.as_deref(), Some("true"));
        assert_active();
        host.stop_all().await;
        assert_restored();
        crate::led::cleanup_plum_fixture(led_dir, leds);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn rgb_ring_lua_requires_permission_and_validates_frames() {
        let source = r#"return {tools={{name='probe',description='x',parameters={type='object'},handler=function()
            if not jarvis.led then return {permitted=false} end
            local caps = jarvis.led.capabilities()
            local invalid = {
                {{0,0,0},{0,0,0}},
                {{0,0,0},{0,0,0},{0,0,256}},
                {{0,0,0},{0,0,0},{0,0,'2'}},
                {{0,0,0},{0,0,0},{0,0,0.5}},
                {{0,0,0},{0,0,0},{0,0,0,secret=1}},
                {{0,0,0},{0,0,0},{0,0,0},[5]={0,0,0}},
            }
            for _,frame in ipairs(invalid) do
                local ok, err=pcall(jarvis.led.set_rgb,frame,100)
                assert(not ok and tostring(err):find('invalid_rgb_frame'))
            end
            local ok, err=pcall(jarvis.led.set_rgb,{{0,0,0},{0,0,0},{0,0,0}},2001)
            assert(not ok and tostring(err):find('invalid_rgb_ttl'))
            assert(type(caps.supported)=='boolean')
            assert(jarvis.led.release()==false)
            return {permitted=true, validated=true}
        end}}}"#;
        for allowed in [false,true] {
            let permissions = if allowed {vec!["tools","led.rgb"]} else {vec!["tools","spectrum"]};
            let (host, dir) = fixture(source, permissions).await;
            let response = host.call_tool("probe","{}").await.unwrap();
            let expected = if allowed {json!({"permitted":true,"validated":true})} else {json!({"permitted":false})};
            assert_eq!(serde_json::from_str::<Value>(&response).unwrap(), expected);
            host.stop_all().await;
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn clock_display_needs_permission_and_is_rate_limited() {
        let source = r#"return {tools={{name='probe',description='x',parameters={type='object'},handler=function()
            if not jarvis.display then return {permitted=false} end
            local caps = jarvis.display.capabilities()
            assert(type(caps.supported)=='boolean' and (caps.digits==4) == caps.supported and (caps.kind~=nil) == caps.supported)
            local first = jarvis.display.show('привет мир', 99999)
            assert(type(first)=='boolean')
            -- второй вызов в ту же секунду отклоняется
            assert(jarvis.display.show('25:00')==false)
            return {permitted=true}
        end}}}"#;
        for allowed in [false, true] {
            let permissions = if allowed { vec!["tools", "display"] } else { vec!["tools", "led.rgb"] };
            let (host, dir) = fixture(source, permissions).await;
            let response: Value = serde_json::from_str(&host.call_tool("probe", "{}").await.unwrap()).unwrap();
            assert_eq!(response, json!({"permitted": allowed}));
            host.stop_all().await;
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn spectrum_and_udp_need_permissions() {
        let (host, dir) = fixture(r#"return {tools={{name='probe',description='x',parameters={type='object'},handler=function()
            return {music = jarvis.music ~= nil, udp = jarvis.udp ~= nil, plugins = jarvis.plugins ~= nil}
        end}}}"#, vec!["tools"]).await;
        let probe: Value = serde_json::from_str(&host.call_tool("probe", "{}").await.unwrap()).unwrap();
        assert_eq!(probe, json!({"music": false, "plugins": false, "udp": false}));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
        let (host, dir) = fixture(r#"return {tools={{name='probe',description='x',parameters={type='object'},handler=function()
            local s = jarvis.music.spectrum()
            local ok, err = pcall(jarvis.udp.send, '10.1.2.3', 7777, 'x')
            local fast = pcall(jarvis.timers.every, 33, function() end)
            return {bands = #s.bands, udp_denied = not ok and tostring(err):find('network_allow') ~= nil, fast = fast}
        end}}}"#, vec!["tools", "spectrum", "udp", "timers"]).await;
        let probe: Value = serde_json::from_str(&host.call_tool("probe", "{}").await.unwrap()).unwrap();
        assert_eq!(probe, json!({"bands": 12, "fast": true, "udp_denied": true}));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn panel_pairing_uses_only_declared_actions_and_ephemeral_input() {
        let dir = std::env::temp_dir().join(format!("jarvis-panel-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins/remote");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.json"), json!({"id":"remote","name":"Remote",
            "kind":"lua","category":"home","main":"main.lua","actions":[{"id":"pair","label":"Подключить"}]
        }).to_string()).unwrap();
        std::fs::write(plugin.join("main.lua"), r#"return { panel_action = function(req)
            if req.step == "" then return {prompt={step="device", type="select", label="Приставка",
                options={{value="tv",label="Гостиная"}}}} end
            if req.step == "device" and req.value == "tv" then
                return {prompt={step="pin",type="password",label="PIN"}} end
            if req.step == "pin" and req.value == "0123" then return {message="Готово"} end
            error("unexpected step")
        end }"#).unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let submit = |step, value| serde_json::from_value(json!({"step":step,"value":value})).unwrap();
        let start = host.card_action("remote", "pair", submit("", "")).await.unwrap();
        assert_eq!(start["prompt"]["options"][0]["value"], "tv");
        let pin = host.card_action("remote", "pair", submit("device", "tv")).await.unwrap();
        assert_eq!(pin["prompt"]["type"], "password");
        let done = host.card_action("remote", "pair", submit("pin", "0123")).await.unwrap();
        assert_eq!(done["message"], "Готово");
        assert!(host.card_action("remote", "other", submit("", "")).await.is_err());
        assert!(host.tools().is_empty());
        assert!(!host.list()[0].to_string().contains("0123"));
        host.set_enabled("remote", false).await.unwrap();
        assert!(host.card_action("remote", "pair", submit("", "")).await.is_err());
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn scenario_calls_only_the_selected_running_plugin() {
        let (host, dir) = fixture(r#"
            return { command = function(text)
                if text == "включи мою волну" then return "Включаю" end
            end }
        "#, vec!["commands"]).await;
        assert_eq!(host.scenario_targets(), [json!({"id":"demo", "name":"Lua demo"})]);
        assert!(host.scenario_command("demo", "Включи мою волну!").await.is_ok());
        assert!(host.scenario_command("other", "Включи мою волну!").await.is_err());
        assert!(host.scenario_command("demo", "Другое").await.is_err());
        host.set_enabled("demo", false).await.unwrap();
        assert!(host.scenario_targets().is_empty());
        assert!(host.scenario_command("demo", "Включи мою волну!").await.is_err());
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn lifecycle_tools_commands_and_settings() {
        let (host,dir)=fixture(r#"
            assert(os == nil and io == nil and package == nil and debug == nil and loadfile == nil and load == nil)
            return {
              init = function() jarvis.status('готов') end,
              tools = {{name='coin',description='монетка',parameters={type='object'},handler=function(args) return jarvis.settings.answer .. args.tail end}},
              command = function(text) if text == 'монетка' then return 'орел' end end,
              configure = function(s) jarvis.status(s.answer) end
            }
        "#,vec!["tools","commands"]).await;
        assert_eq!(host.list()[0]["running"], true, "{:?}", host.list());
        assert_eq!(host.tools()[0]["name"], "coin");
        assert_eq!(
            host.call_tool("coin", r#"{"tail":"!"}"#).await.as_deref(),
            Some("орел!")
        );
        assert_eq!(host.command("монетка").await.as_deref(), Some("орел"));
        assert_eq!(host.command("другое").await, None);
        host.set_settings(
            "demo",
            &json!({"answer":"решка"}).as_object().unwrap().clone(),
        )
        .unwrap();
        assert_eq!(
            host.call_tool("coin", r#"{"tail":"!"}"#).await.as_deref(),
            Some("решка!")
        );
        host.set_enabled("demo", false).await.unwrap();
        assert!(host.tools().is_empty());
        host.set_enabled("demo", true).await.unwrap();
        assert_eq!(
            host.call_tool("coin", r#"{"tail":"!"}"#).await.as_deref(),
            Some("решка!")
        );
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn rejects_missing_permissions_and_core_tool_names() {
        for (src, perms) in [
            ("return {command=function() return 'yes' end}", vec![]),
            ("return {on_event=function() end}", vec![]),
            (
                "return {tools={{name='smart_home',description='x',parameters={},handler=function() end}}}",
                vec!["tools"],
            ),
            ("jarvis.say('x');return {}", vec![]),
        ] {
            let (host, dir) = fixture(src, perms).await;
            assert_eq!(host.list()[0]["running"], false);
            assert!(!host.list()[0]["error"].as_str().unwrap().is_empty());
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    #[tokio::test]
    async fn limits_cpu_and_memory_and_recovers_after_error() {
        let (host,dir)=fixture(r#"return {tools={
            {name='spin',description='x',parameters={},handler=function() while true do end end},
            {name='alloc',description='x',parameters={},handler=function() return string.rep('x',32*1024*1024) end},
            {name='ok',description='x',parameters={},handler=function() return 'alive' end}
        }}"#,vec!["tools"]).await;
        assert!(
            host.call_tool("spin", "{}")
                .await
                .unwrap()
                .contains("превышено")
        );
        assert!(
            host.call_tool("alloc", "{}")
                .await
                .unwrap()
                .contains("memory")
        );
        assert_eq!(host.call_tool("ok", "{}").await.as_deref(), Some("alive"));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn storage_persists_and_timer_callbacks_stop_with_plugin() {
        let source = r#"
            local n = jarvis.store.get('n') or 0
            return {init=function()
                jarvis.store.set('n',n+1)
                local id=jarvis.timers.every(100,function() jarvis.store.set('tick',(jarvis.store.get('tick') or 0)+1) end)
                jarvis.timers.after(10,function() jarvis.status('timer fired') end)
                jarvis.store.set('cancelled',jarvis.timers.cancel(jarvis.timers.after(5000,function() error('must not run') end)))
            end,tools={{name='stored',description='x',parameters={},handler=function() return jarvis.store.get('n') end}}}
        "#;
        let (host, dir) = fixture(source, vec!["tools", "storage", "timers"]).await;
        assert_eq!(host.list()[0]["running"], true, "{:?}", host.list());
        assert_eq!(host.call_tool("stored", "{}").await.as_deref(), Some("1"));
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if host.list()[0]["status"] == "timer fired" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        host.set_enabled("demo", false).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let file = dir.join("plugins-data/demo.json");
        let before = std::fs::read(&file).unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(std::fs::read(&file).unwrap(), before);
        host.set_enabled("demo", true).await.unwrap();
        assert_eq!(host.call_tool("stored", "{}").await.as_deref(), Some("2"));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn http_checks_redirect_permissions_and_honors_blocked_vpn() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            for redirect in [false, true] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                let bytes = if redirect {
                    "HTTP/1.1 302 Found\r\nLocation: http://forbidden.invalid/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"value\":7}"
                };
                socket.write_all(bytes.as_bytes()).await.unwrap();
            }
        });
        let source = format!(
            r#"return {{tools={{{{name='http',description='x',parameters={{}},handler=function(a)
          if a.denied then return jarvis.fetch('http://forbidden.invalid/') end
          return jarvis.fetch('http://127.0.0.1:{port}/')
        end}}}}}}"#
        );
        let (host, dir) = fixture(&source, vec!["tools", "network"]).await;
        assert!(
            host.call_tool("http", r#"{"denied":true}"#)
                .await
                .unwrap()
                .contains("network_allow")
        );
        let response: Value =
            serde_json::from_str(&host.call_tool("http", "{}").await.unwrap()).unwrap();
        assert_eq!(response["status"], 200);
        assert_eq!(response["body"], r#"{"value":7}"#);
        assert!(
            host.call_tool("http", "{}")
                .await
                .unwrap()
                .contains("запрещённый")
        );
        server.await.unwrap();
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
        let hooks = Hooks {
            network: Box::new(|_| json!({"error":"VPN blocked"})),
            ..Default::default()
        };
        let (host, dir) = fixture_hooks(&source, vec!["tools", "network"], hooks).await;
        assert!(
            host.call_tool("http", "{}")
                .await
                .unwrap()
                .contains("VPN blocked")
        );
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn fetch_allows_ip_inside_cidr_and_rejects_outside() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let n = socket.read(&mut request).await.unwrap();
                let head = String::from_utf8_lossy(&request[..n]).into_owned();
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let bytes = match path.as_str() {
                    "/redirect-out" => {
                        "HTTP/1.1 302 Found\r\nLocation: http://8.8.8.8/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    }
                    "/redirect-in" => format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    _ => "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ninside".to_string(),
                };
                socket.write_all(bytes.as_bytes()).await.unwrap();
            }
        });
        let source = format!(
            r#"return {{tools={{{{name='http',description='x',parameters={{}},handler=function(a)
          if a.mode == 'denied' then return jarvis.fetch('http://8.8.8.8/') end
          if a.mode == 'redirect_out' then return jarvis.fetch('http://127.0.0.1:{port}/redirect-out') end
          if a.mode == 'redirect_in' then return jarvis.fetch('http://127.0.0.1:{port}/redirect-in') end
          if a.mode == 'ipv6' then return jarvis.fetch('http://[::1]:1/') end
          return jarvis.fetch('http://127.0.0.1:{port}/')
        end}}}}}}"#
        );
        let (host, dir) = fixture_with(
            &source,
            vec!["tools", "network"],
            Hooks::default(),
            &["127.0.0.0/8", "::1/128"],
        )
        .await;
        assert_eq!(host.list()[0]["running"], true, "{:?}", host.list());
        let inside: Value =
            serde_json::from_str(&host.call_tool("http", "{}").await.unwrap()).unwrap();
        assert_eq!(inside["status"], 200);
        assert_eq!(inside["body"], "inside");
        assert!(
            host.call_tool("http", r#"{"mode":"denied"}"#)
                .await
                .unwrap()
                .contains("network_allow")
        );
        let redirected: Value = serde_json::from_str(
            &host.call_tool("http", r#"{"mode":"redirect_in"}"#)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(redirected["status"], 200);
        assert!(
            host.call_tool("http", r#"{"mode":"redirect_out"}"#)
                .await
                .unwrap()
                .contains("запрещённый")
        );
        // AC-3: [::1] в URL проходит allowlist ::1/128; отказ уже на подключении, не в network_allow.
        let ipv6 = host.call_tool("http", r#"{"mode":"ipv6"}"#).await.unwrap();
        assert!(!ipv6.contains("network_allow"), "{ipv6}");
        server.await.unwrap();
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn weather_picks_town_by_region_and_accepts_coordinates() {
        let weather = concat!(
            r#"
          jarvis.fetch=function(url)
            local value
            if string.find(url,'geocoding',1,true) then
              assert(not string.find(url,'%2C',1,true),'в поиск ушла область: '..url)
              value={results={
                {name='Заречный',latitude=56.8,longitude=61.3,admin1='Свердловская область'},
                {name='Заречный',latitude=53.2,longitude=45.2,admin1='Пензенская область'}}}
            else
              -- температура в ответе = широта из запроса: так видно, какой город выбран
              local lat=tonumber(url:match('latitude=([%-%d%.]+)'))
              local lon=tonumber(url:match('longitude=([%-%d%.]+)'))
              value={current={temperature_2m=lat,apparent_temperature=lon,weather_code=3,wind_speed_10m=5},daily={weather_code={3,61,0},temperature_2m_max={6,8,10},temperature_2m_min={1,2,3},precipitation_probability_max={10,70,0}}}
            end
            return {ok=true,status=200,body=jarvis.json.encode(value)}
          end
        "#,
            include_str!("testdata/weather/main.lua")
        );
        let (host, dir) = fixture(weather, vec!["tools", "commands", "storage"]).await;
        let penza = host
            .call_tool("get_weather", r#"{"city":"Заречный, Пензенская область"}"#)
            .await
            .unwrap();
        assert!(penza.contains("Заречный") && penza.contains("+53 "), "{penza}");
        let first = host.call_tool("get_weather", r#"{"city":"Заречный"}"#).await.unwrap();
        assert!(first.contains("+57 "), "{first}");
        let missing = host
            .call_tool("get_weather", r#"{"city":"Заречный, Тверская область"}"#)
            .await;
        assert!(format!("{missing:?}").contains("Тверская"), "{missing:?}");
        let coords = host.call_tool("get_weather", r#"{"city":"55.75, 37.62"}"#).await.unwrap();
        assert!(coords.contains("+56 ") && coords.contains("+38 "), "{coords}");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn bundled_lua_plugins_preserve_commands_and_tool_results() {
        let weather = concat!(
            r#"
          jarvis.fetch=function(url)
            local value
            if string.find(url,'geocoding',1,true) then value={results={{name='Минск',latitude=53.9,longitude=27.5}}}
            else value={current={temperature_2m=4,apparent_temperature=2,weather_code=3,wind_speed_10m=5},daily={weather_code={3,61,0},temperature_2m_max={6,8,10},temperature_2m_min={1,2,3},precipitation_probability_max={10,70,0}}} end
            return {ok=true,status=200,body=jarvis.json.encode(value)}
          end
        "#,
            include_str!("testdata/weather/main.lua")
        );
        let (host, dir) = fixture(weather, vec!["tools", "commands", "storage"]).await;
        let answer = host
            .call_tool("get_weather", r#"{"city":"Минск","day":"tomorrow"}"#)
            .await
            .unwrap();
        assert!(
            answer.contains("Минск завтра") && answer.contains("70%"),
            "{answer}"
        );
        assert_eq!(host.command("переведи слово погода").await, None);
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
        let currency = concat!(
            r#"jarvis.fetch=function(url) return {ok=true,status=200,body=jarvis.json.encode({Valute={USD={Value=90,Nominal=1},EUR={Value=100,Nominal=1}}})} end
        "#,
            include_str!("testdata/currency/main.lua")
        );
        let (host, dir) = fixture(currency, vec!["tools", "commands", "storage"]).await;
        let answer = host.command("сколько 100 евро").await.unwrap();
        assert!(
            answer.contains("100 EUR") && answer.contains("10000"),
            "{answer}"
        );
        assert!(
            host.call_tool("exchange_rate", r#"{"currency":"USD"}"#)
                .await
                .unwrap()
                .contains("90")
        );
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
        let (host, dir) = fixture(
            include_str!("testdata/dice/main.lua"),
            vec!["tools", "commands"],
        )
        .await;
        assert_eq!(
            host.call_tool("random_number", r#"{"min":2,"max":2}"#)
                .await
                .as_deref(),
            Some("2")
        );
        assert!(
            host.command("брось кубик")
                .await
                .unwrap()
                .starts_with("Выпало ")
        );
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fetch_supports_multipart_and_base64_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = socket.read(&mut tmp).await.unwrap();
                if n == 0 { break; }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr = String::from_utf8_lossy(&buf[..hdr_end]).to_ascii_lowercase();
                    let cl = hdr.lines().find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
                    if buf.len() >= hdr_end + 4 + cl {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&buf);
            assert!(text.contains("multipart/form-data; boundary=jarvis-"));
            assert!(text.contains("name=\"model\""));
            assert!(text.contains("whisper-1"));
            assert!(text.contains("name=\"file\"; filename=\"a.wav\""));
            assert!(text.contains("Content-Type: audio/wav"));
            assert!(text.contains("RIFF"));
            let reply = b"\x01\x02\x03\x04";
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len());
            socket.write_all(resp.as_bytes()).await.unwrap();
            socket.write_all(reply).await.unwrap();
        });
        let source = format!(
            r#"return {{tools={{{{name='bin',description='x',parameters={{}},handler=function()
                return jarvis.fetch('http://127.0.0.1:{port}/upload', {{
                    method = 'POST',
                    multipart = {{
                        {{ name = 'model', value = 'whisper-1' }},
                        {{ name = 'file', filename = 'a.wav', content_type = 'audio/wav', data_base64 = 'UklGRg==' }}
                    }},
                    response_encoding = 'base64'
                }})
            end}}}}}}"#
        );
        let (host, dir) = fixture(&source, vec!["tools", "network"]).await;
        let out: Value = serde_json::from_str(&host.call_tool("bin", "{}").await.unwrap()).unwrap();
        assert_eq!(out["status"], 200);
        assert_eq!(out["ok"], true);
        assert_eq!(out["body_base64"], "AQIDBA==");
        server.await.unwrap();
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn stt_and_tts_lua_plugins_work_and_validate_provides() {
        let dir = std::env::temp_dir().join(format!("jarvis-lua-st-{}", crate::settings::rand_hex(6)));
        let bad = dir.join("plugins/bad-stt");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("plugin.json"), json!({
            "id":"bad-stt","name":"Bad","version":"1","kind":"lua","category":"assistant","main":"main.lua","provides":["stt"]
        }).to_string()).unwrap();
        std::fs::write(bad.join("main.lua"), "return {}").unwrap();

        let good = dir.join("plugins/custom-av");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("plugin.json"), json!({
            "id":"custom-av","name":"Custom AV","version":"1","kind":"lua","category":"assistant","main":"main.lua","provides":["stt","tts"]
        }).to_string()).unwrap();
        std::fs::write(good.join("main.lua"), r#"return {
            transcribe = function(req) return { text = 'привет ' .. (req.model or '') } end,
            speak = function(req) return { audio = req.voice .. ':' .. req.text, rate = 16000 } end,
            voices = function() return { { id = 'v1', name = 'Voice 1', note = 'test' } } end
        }"#).unwrap();

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let list = host.list();
        assert_eq!(list.iter().find(|p| p["id"] == "bad-stt").unwrap()["running"], false);
        assert_eq!(host.stt_plugins(), vec![json!({"id": "custom-av", "name": "Custom AV"})]);
        assert_eq!(host.tts_plugins(), vec![json!({"id": "custom-av", "name": "Custom AV"})]);
        let stt = host.plugin_stt("custom-av", json!({"model": "m1"})).await.unwrap();
        assert_eq!(stt["text"], "привет m1");
        let tts = host.plugin_tts("custom-av", json!({"voice": "v1", "text": "ок"})).await.unwrap();
        assert_eq!(tts["audio"], "v1:ок");
        assert_eq!(tts["rate"], 16000);
        let voices = host.plugin_tts_voices("custom-av").await.unwrap();
        assert_eq!(voices[0]["id"], "v1");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn yandexhome_lua_matches_rust_behavior() {
        use axum::{
            Json, Router,
            body::Bytes,
            extract::{Path, State as AxumState},
            http::{HeaderMap, StatusCode},
            response::{IntoResponse, Response},
            routing::get,
        };
        use std::sync::atomic::{AtomicU8, AtomicUsize};

        #[derive(Clone)]
        struct Fake {
            catalog: Arc<Mutex<Value>>,
            posts: Arc<Mutex<Vec<(String, Value)>>>,
            gets: Arc<AtomicUsize>,
            mode: Arc<AtomicU8>,
            device: Arc<Mutex<Value>>,
            device_gets: Arc<AtomicUsize>,
        }
        fn authorized(h: &HeaderMap) -> bool {
            h.get("authorization").is_some_and(|s| s == "Bearer test-token")
        }
        async fn info(AxumState(s): AxumState<Fake>, h: HeaderMap) -> Response {
            s.gets.fetch_add(1, Ordering::Relaxed);
            if !authorized(&h) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            Json(s.catalog.lock().unwrap().clone()).into_response()
        }
        async fn device_info(AxumState(s): AxumState<Fake>, Path(id): Path<String>, h: HeaderMap) -> Response {
            s.device_gets.fetch_add(1, Ordering::Relaxed);
            if !authorized(&h) { return StatusCode::UNAUTHORIZED.into_response(); }
            if id != "devices/test-climate" { return StatusCode::NOT_FOUND.into_response(); }
            if s.mode.load(Ordering::Relaxed) == 9 { return StatusCode::SERVICE_UNAVAILABLE.into_response(); }
            Json(s.device.lock().unwrap().clone()).into_response()
        }
        fn ack(id: &str, actions: &[Value]) -> Value {
            json!({"id": id, "capabilities": actions.iter().map(|a| json!({
                "type": a["type"], "state": {"instance": a["state"]["instance"], "action_result": {"status": "DONE"}}
            })).collect::<Vec<_>>()})
        }
        async fn action(AxumState(s): AxumState<Fake>, Path(path): Path<String>, h: HeaderMap, body: Bytes) -> Response {
            if !authorized(&h) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            let body: Value = if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap() };
            s.posts.lock().unwrap().push((path.clone(), body.clone()));
            let mode = s.mode.load(Ordering::Relaxed);
            if mode == 7 { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); }
            if mode == 8 { return "not-json".into_response(); }
            if path.starts_with("scenarios/") {
                return Json(json!({"status": if mode == 0 { "ok" } else { "error" }})).into_response();
            }
            let mut devices: Vec<Value> = if path == "devices/actions" {
                body["devices"].as_array().unwrap().iter()
                    .map(|d| ack(d["id"].as_str().unwrap(), d["actions"].as_array().unwrap()))
                    .collect()
            } else {
                let c = s.catalog.lock().unwrap();
                let group = c["groups"].as_array().unwrap().iter()
                    .find(|g| path == format!("groups/{}/actions", g["id"].as_str().unwrap())).unwrap();
                group["devices"].as_array().unwrap().iter()
                    .map(|id| ack(id.as_str().unwrap(), body["actions"].as_array().unwrap()))
                    .collect()
            };
            match mode {
                1 => { devices.pop(); }
                2 => { if let Some(d) = devices.first_mut() { d["capabilities"].as_array_mut().unwrap().remove(0); } }
                3 => { devices[0]["capabilities"][0]["state"]["action_result"]["status"] = "ERROR".into(); }
                4 => { devices[0]["id"] = "unknown-id".into(); }
                5 => { devices.push(devices[0].clone()); }
                _ => {}
            }
            Json(json!({"status": if mode == 6 { "error" } else { "ok" }, "devices": devices})).into_response()
        }

        let mut catalog_json: Value = serde_json::from_str(include_str!("../../../../jarvis/modules/yandexhome/src/catalog-test.json")).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let device = json!({"status":"ok","id":"test-climate","name":"ИК пульт с датчиком","room":"r1",
            "type":"devices.types.remote.ir","state":"online","properties":[
                {"type":"devices.properties.float","parameters":{"instance":"temperature","unit":"unit.temperature.celsius"},
                 "retrievable":false,"state":{"instance":"temperature","value":23.2},"last_updated":now-75},
                {"type":"devices.properties.float","parameters":{"instance":"humidity","unit":"unit.percent"},
                 "retrievable":false,"state":{"instance":"humidity","value":45},"last_updated":now-1900},
                {"type":"devices.properties.float","parameters":{"instance":"battery_level"},"state":null},
                {"type":"devices.properties.event","parameters":{"instance":"open"},"state":{"instance":"open","value":false}}
            ],"capabilities":[{"type":"devices.capabilities.range","parameters":{"instance":"temperature"},
                "state":{"instance":"temperature","value":22}}]});
        let mut catalog_device = device.clone();
        catalog_device["properties"][0]["state"]["value"] = 19.into();
        catalog_json["devices"].as_array_mut().unwrap().extend([
            catalog_device,
            json!({"id":"other-climate","name":"Датчик климата","room":"r1","type":"devices.types.sensor.climate",
                "properties":[{"type":"devices.properties.float","parameters":{"instance":"humidity","unit":"unit.percent"}}]})
        ]);
        let fake = Fake {
            catalog: Arc::new(Mutex::new(catalog_json)),
            posts: Arc::default(),
            gets: Arc::default(),
            mode: Arc::default(),
            device: Arc::new(Mutex::new(device)),
            device_gets: Arc::default(),
        };
        let app = Router::new()
            .route("/v1.0/user/info", get(info))
            .route("/v1.0/{*path}", get(device_info).post(action))
            .with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1.0/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

        // Reject unofficial upload claiming yandexhome.
        let dir = std::env::temp_dir().join(format!("jarvis-lua-yh-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let host_unoff = Host::new(dir.clone(), Hooks::default());
        let mut zip_bytes = Vec::new();
        {
            use std::io::Write;
            let mut z = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            z.start_file("plugin.json", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(include_bytes!("testdata/yandexhome/plugin.json")).unwrap();
            z.start_file("main.lua", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(include_bytes!("testdata/yandexhome/main.lua")).unwrap();
            z.finish().unwrap();
        }
        assert!(host_unoff.install(&zip_bytes, "file", false).await.is_err());

        // Start official Lua yandexhome with test server URL + configurable network policy.
        let net_route = Arc::new(Mutex::new(json!({})));
        let net_ref = net_route.clone();
        let hooks = Hooks {
            request: Box::new(move |_id, method, _params| {
                let route = net_ref.lock().unwrap().clone();
                Box::pin(async move {
                    if method == "network" { Ok(route) } else { Err("unknown".into()) }
                })
            }),
            ..Default::default()
        };
        let mut manifest: Value = serde_json::from_str(include_str!("testdata/yandexhome/plugin.json")).unwrap();
        manifest["network_allow"] = json!(["127.0.0.1"]);
        let src = format!(
            "jarvis.yandex_api = '{}'\n{}",
            url,
            include_str!("testdata/yandexhome/main.lua")
        );
        let pdir = dir.join("plugins/yandexhome");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(pdir.join("plugin.json"), manifest.to_string()).unwrap();
        std::fs::write(pdir.join("main.lua"), src).unwrap();
        let mut st_map = BTreeMap::new();
        st_map.insert("yandexhome", super::super::PluginState {
            official: true,
            source: crate::PLUGINS_REPO.into(),
            ..Default::default()
        });
        std::fs::write(dir.join("plugins.json"), serde_json::to_vec(&st_map).unwrap()).unwrap();

        let host = Host::new(dir.clone(), hooks);
        host.load().await;
        let rt = host.provider("yandexhome").unwrap();
        let call = |op: &str, args: Value, alice: bool| {
            let rt = rt.clone();
            let body = json!({"op": op, "args": args, "token": "test-token", "room": "Зал", "alice": alice});
            async move {
                rt.request("yandexhome", body, Duration::from_secs(10)).await
            }
        };

        assert_eq!(call("has-catalog", Value::Null, false).await.unwrap(), false);
        assert_eq!(call("fast", "Джарвис, выключи свет!".into(), false).await.unwrap()["answer"], "Готово.");
        assert_eq!(fake.posts.lock().unwrap()[0].0, "devices/actions");
        assert_eq!(fake.posts.lock().unwrap()[0].1["devices"][0]["id"], "l1");

        for (text, want) in [
            ("включи свет на кухне", "l3"),
            ("Выключи стол", "l2"),
            ("включи ленту в спальне", "l4"),
            ("выключи розетку", "s1"),
            ("запусти пылесос", "v1"),
            ("выключи кондей", "ac"),
            ("включи подсветку кровати", "l4"),
        ] {
            let ans = call("fast", text.into(), false).await.unwrap();
            assert_eq!(ans["answer"], "Готово.", "{text}");
            let posts = fake.posts.lock().unwrap();
            assert_eq!(posts.last().unwrap().1["devices"][0]["id"], want, "{text}");
        }

        let ans = call("fast", "Джарвис, выключи весь свет".into(), false).await.unwrap();
        assert_eq!(ans["answer"], "Готово.");
        assert_eq!(fake.posts.lock().unwrap().last().unwrap().1["devices"].as_array().unwrap().len(), 4);

        let ans = call("fast", "Я вернулся".into(), false).await.unwrap();
        assert_eq!(ans["answer"], "Готово.");
        assert_eq!(fake.posts.lock().unwrap().last().unwrap().0, "scenarios/sc1/actions");

        let ans = call("fast", "Джарвис, сделай ленту красной".into(), false).await.unwrap();
        assert_eq!(ans["answer"], "Готово.");
        {
            let posts = fake.posts.lock().unwrap();
            assert_eq!(posts.last().unwrap().1["devices"][0]["actions"][1]["state"]["value"], 0xFF0000);
        }

        let ctx = call("context", Value::Null, false).await.unwrap();
        let ctx_s = ctx.as_str().unwrap();
        assert!(ctx_s.contains("Колонка стоит в комнате «Зал»"), "{ctx_s}");
        assert!(!ctx_s.contains("Станция"), "{ctx_s}");
        assert_eq!(call("has-catalog", Value::Null, false).await.unwrap(), true);
        assert_eq!(call("scenario-match", "Не запускать".into(), false).await.unwrap(), false);
        assert_eq!(call("fast", "Расскажи как включить свет".into(), false).await.unwrap()["handled"], false);

        // Read tools use the same official account, include sensors, and never perform actions.
        let tool = |name: &str, args: Value| {
            let host = host.clone();
            let name = name.to_string();
            async move { host.call_tool(&name, &args.to_string()).await.unwrap() }
        };
        assert!(ctx_s.contains("Датчик климата"));
        assert!(ctx_s.contains("yandex_home_read_state"));
        assert!(!ctx_s.contains("test-token"));
        let reads_before = fake.posts.lock().unwrap().len();
        let found: Value = serde_json::from_str(&tool("yandex_home_find_devices", json!({"property":"humidity","room":"зале"})).await).unwrap();
        assert_eq!(found["total"], 2);
        assert!(found["devices"][0]["properties"][0].get("value").is_none());
        let none: Value = serde_json::from_str(&tool("yandex_home_find_devices", json!({"query":"несуществующий"})).await).unwrap();
        assert_eq!(none["devices"], json!([]));
        let page: Value = serde_json::from_str(&tool("yandex_home_find_devices", json!({"property":"humidity","limit":1})).await).unwrap();
        assert_eq!(page["next_offset"], 1);
        let page2: Value = serde_json::from_str(&tool("yandex_home_find_devices", json!({"property":"humidity","limit":1,"offset":1})).await).unwrap();
        assert_ne!(page["devices"][0]["id"], page2["devices"][0]["id"]);
        let reading: Value = serde_json::from_str(&tool("yandex_home_read_state", json!({"device_id":"test-climate"})).await).unwrap();
        assert_eq!(reading["properties"][0]["value"], 23.2); // not the cached catalog's 19
        assert_eq!(reading["properties"][0]["retrievable"], false); // last reported values remain readable
        assert!(reading["properties"][0]["age_seconds"].as_u64().unwrap() >= 75);
        assert_eq!(reading["properties"][1]["stale"], true);
        assert_eq!(reading["properties"][2]["state_known"], false);
        assert!(reading["properties"][2].get("value").is_none());
        assert_eq!(reading["properties"][3]["value"], false);
        assert_eq!(reading["capabilities"][0]["value"], 22); // setpoints and measurements stay separate
        assert!(!reading.to_string().contains("test-token"));
        {
            let mut d = fake.device.lock().unwrap();
            d["properties"][0]["state"]["value"] = 0.into();
            d["state"] = "offline".into();
        }
        let again: Value = serde_json::from_str(&tool("yandex_home_read_state", json!({"device_id":"test-climate"})).await).unwrap();
        assert_eq!(again["properties"][0]["value"], 0);
        assert_eq!(again["device_state"], "offline");
        assert_eq!(fake.device_gets.load(Ordering::Relaxed), 2);
        assert_eq!(fake.posts.lock().unwrap().len(), reads_before);
        assert!(tool("yandex_home_read_state", json!({"device_id":"../user/info"})).await.contains("Устройство не найдено"));
        assert_eq!(fake.device_gets.load(Ordering::Relaxed), 2);
        fake.mode.store(9, Ordering::Relaxed);
        assert!(tool("yandex_home_read_state", json!({"device_id":"test-climate"})).await.contains("503"));
        fake.mode.store(0, Ordering::Relaxed);

        // Confirmation failures + no POST retry.
        for mode in 1..=8u8 {
            fake.mode.store(mode, Ordering::Relaxed);
            let before = fake.posts.lock().unwrap().len();
            let res = call("control", json!({"device_ids":["l4"],"color":"#00ff00"}).to_string().into(), false).await.unwrap();
            assert_ne!(res, "Готово.", "mode {mode}");
            assert_eq!(fake.posts.lock().unwrap().len(), before + 1);
        }
        for mode in [0u8, 1, 3, 5] {
            fake.mode.store(mode, Ordering::Relaxed);
            let res = call("control", json!({"device_ids":["g1"],"on":true}).to_string().into(), false).await.unwrap();
            assert_eq!(res == "Готово.", mode == 0, "group mode {mode}: {res}");
        }
        fake.mode.store(0, Ordering::Relaxed);

        // Invalid & unknown inputs + partial result + null fields handling.
        for a in [
            json!({"scenario_id":"disabled"}),
            json!({"scenario_id":"../unknown"}),
            json!({"device_ids":["unknown"],"on":true}),
            json!({"device_ids":["ac"],"modes":{"thermostat":"bad"}}),
            json!({"device_ids":["l1"],"color":"invalid"}),
        ] {
            assert_ne!(call("control", a.to_string().into(), false).await.unwrap(), "Готово.");
        }
        let partial = call("control", json!({"device_ids":["l1","unknown"],"on":true}).to_string().into(), false).await.unwrap();
        assert!(partial.as_str().unwrap().contains("Часть действий"));

        // Blocked / invalid VPN route never falls back to direct.
        call("prewarm", Value::Null, false).await.unwrap();
        let gets_before = fake.gets.load(Ordering::Relaxed);
        for bad_route in [
            json!({"error":"VPN недоступен"}),
            json!({"socks":"192.0.2.1:1080","user":"x","pass":"x"}),
            json!({"socks":null}),
            Value::Null,
        ] {
            *net_route.lock().unwrap() = bad_route.clone();
            assert!(call("control", json!({"device_ids":["l1"],"on":true}).to_string().into(), false).await.is_err(), "{bad_route:?}");
            let read = tool("yandex_home_read_state", json!({"device_id":"test-climate"})).await;
            assert!(read.contains("Ошибка Lua-плагина"), "{read}");
        }
        assert_eq!(fake.gets.load(Ordering::Relaxed), gets_before);
        *net_route.lock().unwrap() = json!({"error":"blocked"});
        let fb = call("context", Value::Null, true).await.unwrap();
        assert!(fb.as_str().unwrap().contains("alice_command"));
        *net_route.lock().unwrap() = json!({});

        // Null fields in catalog are tolerated.
        *fake.catalog.lock().unwrap() = json!({"status":"ok","rooms":null,"groups":null,"devices":[{"id":"x","room":null,"capabilities":null}],"scenarios":null});
        call("invalidate", Value::Null, false).await.unwrap();
        assert!(call("context", Value::Null, false).await.unwrap().as_str().unwrap().contains("- x"));

        host.stop_all().await;
        server.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #512: самую длинную фразу classic (45 с) плагин распознавания должен суметь отправить
    /// строкой `body`, например внутри JSON.
    #[tokio::test]
    async fn stt_plugin_posts_the_longest_phrase() {
        use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
        let app = axum::Router::new()
            .route("/stt", axum::routing::post(|body: axum::body::Bytes| async move { body.len().to_string() }))
            .layer(axum::extract::DefaultBodyLimit::disable());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let source = format!(
            r#"local function post(body)
                return jarvis.fetch('http://{addr}/stt', {{ method = 'POST', body = body }}).body
            end
            return {{ transcribe = function(req)
                if req.oversize then return {{ text = post(string.rep('a', 3 * 1024 * 1024 + 1)) }} end
                return {{ text = post(jarvis.json.encode({{ audio = req.audio_b64 }})) }}
            end }}"#
        );
        let dir = std::env::temp_dir().join(format!("jarvis-lua-stt-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins/demo");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("main.lua"), source).unwrap();
        std::fs::write(plugin.join("plugin.json"), json!({"id":"demo","name":"Lua STT","version":"1","kind":"lua",
            "category":"assistant","main":"main.lua","provides":["stt"],"permissions":["network"],
            "network_allow":["127.0.0.1"]}).to_string()).unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let wav = vec![0u8; 44 + 45 * 16_000 * 2];
        let audio_b64 = B64.encode(&wav);
        let sent = audio_b64.len() + r#"{"audio":""}"#.len();
        let answer = host.plugin_stt("demo", json!({ "audio_b64": audio_b64 })).await.unwrap();
        assert_eq!(answer["text"], sent.to_string());

        let error = host.plugin_stt("demo", json!({ "oversize": true })).await.unwrap_err();
        assert!(error.contains("HTTP body больше 3 МБ"), "{error}");
        host.stop_all().await;
        server.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn ask_and_transcribe_respect_permissions() {
        let (host_none, dir_none) = fixture("jarvis.ask('x'); return {}", vec![]).await;
        assert_eq!(host_none.list()[0]["running"], false);
        let _ = std::fs::remove_dir_all(dir_none);

        let (host_tr_only, dir_tr_only) = fixture(
            r#"return { tools = {{
                name = 'probe', description = 'p', parameters = {type = 'object'},
                handler = function()
                    assert(jarvis.ask == nil)
                    local r = jarvis.transcribe('AAAA', {format='ogg'})
                    return tostring(r.ok) .. ':' .. tostring(r.error or r.text)
                end
            }} }"#,
            vec!["tools", "transcribe"],
        )
        .await;
        let out = host_tr_only.call_tool("probe", "{}").await.unwrap();
        assert!(out.starts_with("false:"), "{out}");
        host_tr_only.stop_all().await;
        let _ = std::fs::remove_dir_all(dir_tr_only);

        let hooks = Hooks {
            ask: Box::new(|id, text, speak| {
                Box::pin(async move {
                    if text == "fail" {
                        Err("нет ключа".into())
                    } else {
                        Ok(format!("{id}:{text}:{speak}"))
                    }
                })
            }),
            transcribe: Box::new(|b64, fmt, _lang| {
                Box::pin(async move { Ok(format!("{fmt}:{b64}")) })
            }),
            ..Default::default()
        };
        let (host_ask, dir_ask) = fixture_hooks(
            r#"return { tools = {{
                name = 'probe', description = 'p', parameters = {type = 'object'},
                handler = function(a)
                    local t = jarvis.transcribe('T0dH', {format='ogg'})
                    local q = jarvis.ask(a.q or 'hi', {speak=true})
                    local e = jarvis.ask('fail')
                    return t.text .. '|' .. q.answer .. '|' .. tostring(e.ok) .. ':' .. tostring(e.error)
                end
            }} }"#,
            vec!["tools", "ask"],
            hooks,
        )
        .await;
        let res = host_ask.call_tool("probe", r#"{"q":"привет"}"#).await.unwrap();
        assert_eq!(res, "ogg:T0dH|demo:привет:true|false:нет ключа");
        host_ask.stop_all().await;
        let _ = std::fs::remove_dir_all(dir_ask);
    }

    #[tokio::test]
    async fn telegram_lua_handles_text_voice_auth_and_send_tool() {
        use axum::{
            Json, Router,
            extract::State as AxumState,
            routing::{get, post},
        };
        use base64::{Engine as _, engine::general_purpose::STANDARD as B64};

        #[derive(Clone, Default)]
        struct TgState {
            updates: Arc<Mutex<Vec<Value>>>,
            sent: Arc<Mutex<Vec<(String, String)>>>,
        }

        let tg_state = TgState::default();
        let app = Router::new()
            .route(
                "/botTEST_TOKEN/getUpdates",
                get(|AxumState(st): AxumState<TgState>| async move {
                    let batch: Vec<Value> = st.updates.lock().unwrap().drain(..).collect();
                    Json(json!({"ok": true, "result": batch}))
                }),
            )
            .route(
                "/botTEST_TOKEN/getFile",
                get(|| async move {
                    Json(json!({"ok": true, "result": {"file_path": "voice/clip.ogg"}}))
                }),
            )
            .route(
                "/file/botTEST_TOKEN/voice/clip.ogg",
                get(|| async move { b"OggS-fake-opus".to_vec() }),
            )
            .route(
                "/botTEST_TOKEN/sendChatAction",
                post(|| async move { Json(json!({"ok": true, "result": true})) }),
            )
            .route(
                "/botTEST_TOKEN/sendMessage",
                post(|AxumState(st): AxumState<TgState>, Json(body): Json<Value>| async move {
                    let cid = body["chat_id"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| body["chat_id"].to_string());
                    let txt = body["text"].as_str().unwrap_or("").to_string();
                    st.sent.lock().unwrap().push((cid, txt));
                    Json(json!({"ok": true, "result": {"message_id": 1}}))
                }),
            )
            .with_state(tg_state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

        let asked: Arc<Mutex<Vec<(String, String, bool)>>> = Arc::default();
        let transcribed: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let asked_ref = asked.clone();
        let tr_ref = transcribed.clone();
        let hooks = Hooks {
            info: Box::new(|| json!({"assistant":"Джарвис","model":"Мини 2","city":"Москва"})),
            ask: Box::new(move |id, text, speak| {
                let asked_ref = asked_ref.clone();
                Box::pin(async move {
                    asked_ref.lock().unwrap().push((id, text.clone(), speak));
                    Ok(format!("Выполнено: {text}"))
                })
            }),
            transcribe: Box::new(move |b64, fmt, _lang| {
                let tr_ref = tr_ref.clone();
                Box::pin(async move {
                    tr_ref.lock().unwrap().push((b64, fmt));
                    Ok("включи свет".into())
                })
            }),
            ..Default::default()
        };

        let dir = std::env::temp_dir().join(format!("jarvis-lua-tg-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins/telegram");
        std::fs::create_dir_all(&pdir).unwrap();
        let mut manifest: Value =
            serde_json::from_str(include_str!("testdata/telegram/plugin.json")).unwrap();
        manifest["network_allow"] = json!(["127.0.0.1", "api.telegram.org"]);
        std::fs::write(pdir.join("plugin.json"), manifest.to_string()).unwrap();
        let source = format!(
            "jarvis.telegram_api_base = \"http://{addr}\"\njarvis.telegram_poll_timeout = 0\n{}",
            include_str!("testdata/telegram/main.lua")
        );
        std::fs::write(pdir.join("main.lua"), source).unwrap();

        let now_s = jiff::Timestamp::now().as_second();
        tg_state.updates.lock().unwrap().push(json!({
            "update_id": 1,
            "message": { "chat": {"id": 777}, "from": {"id": 777}, "date": now_s, "text": "/start" }
        }));

        let host = Host::new(dir.clone(), hooks);
        host.load().await;
        host.set_settings(
            "telegram",
            json!({"bot_token":"  TEST_TOKEN \n","allowed_users":"","speak_on_speaker":true,"poll_interval_s":1})
                .as_object()
                .unwrap(),
        )
        .unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if !tg_state.sent.lock().unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();

        {
            let sent = tg_state.sent.lock().unwrap();
            assert_eq!(sent[0].0, "777");
            assert!(sent[0].1.contains("777"), "{}", sent[0].1);
            assert!(asked.lock().unwrap().is_empty());
        }
        tg_state.sent.lock().unwrap().clear();

        // Enable allowlist 777 with blank/whitespace password (must keep stored TEST_TOKEN) and enqueue unauthorized + allowed messages.
        host.set_settings(
            "telegram",
            json!({"bot_token":"   ","allowed_users":"777","speak_on_speaker":true,"poll_interval_s":1})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        tg_state.updates.lock().unwrap().extend([
            json!({
                "update_id": 2,
                "message": { "chat": {"id": 999}, "from": {"id": 999}, "date": now_s, "text": "выключи всё" }
            }),
            json!({
                "update_id": 3,
                "message": { "chat": {"id": 777}, "from": {"id": 777}, "date": now_s, "text": "сколько времени" }
            }),
            json!({
                "update_id": 4,
                "message": {
                    "chat": {"id": 777}, "from": {"id": 777}, "date": now_s,
                    "voice": {"file_id": "v1", "file_size": 14}
                }
            }),
        ]);

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if tg_state.sent.lock().unwrap().len() >= 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();

        {
            let ask_calls = asked.lock().unwrap();
            assert_eq!(ask_calls.len(), 2, "{ask_calls:?}");
            assert_eq!(ask_calls[0], ("telegram".into(), "сколько времени".into(), true));
            assert_eq!(ask_calls[1], ("telegram".into(), "включи свет".into(), true));

            let tr_calls = transcribed.lock().unwrap();
            assert_eq!(tr_calls.len(), 1);
            assert_eq!(tr_calls[0].1, "ogg");
            assert_eq!(B64.decode(&tr_calls[0].0).unwrap(), b"OggS-fake-opus");

            let sent = tg_state.sent.lock().unwrap();
            assert_eq!(sent[0], ("777".into(), "Выполнено: сколько времени".into()));
            assert!(sent[1].1.contains("включи свет") && sent[1].1.contains("Выполнено: включи свет"), "{}", sent[1].1);
        }

        // Speaker-to-Telegram tool & self-exclusion when asking from Telegram.
        assert!(host.tools().iter().any(|t| t["name"] == "telegram_send"));
        assert!(!host.tools_except(Some("telegram")).iter().any(|t| t["name"] == "telegram_send"));
        let tool_res = host
            .call_tool("telegram_send", r#"{"text":"Привет с колонки"}"#)
            .await
            .unwrap();
        assert_eq!(tool_res, "Сообщение отправлено в Telegram.");
        assert_eq!(tg_state.sent.lock().unwrap().last().unwrap(), &("777".into(), "Привет с колонки".into()));

        host.stop_all().await;
        // Non-ASCII password > 8 bytes must mask safely by chars, not bytes.
        host.set_settings(
            "telegram",
            json!({"bot_token":"секрет_абвг"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        let listed = host.list();
        let tg_item = listed.iter().find(|p| p["id"] == "telegram").unwrap();
        assert_eq!(tg_item["values"]["bot_token"], json!("•••абвг"));

        server.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn telegram_lua_strips_traceback_and_recovers_after_drop() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            // 1. Immediately drop first connection so reqwest hits a transport error (mlua adds stack traceback).
            if let Ok((s1, _)) = listener.accept().await {
                drop(s1);
            }
            // 2. Subsequent connections succeed.
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let body = r#"{"ok":true,"result":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let dir = std::env::temp_dir().join(format!("jarvis-lua-tg-drop-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins/telegram");
        std::fs::create_dir_all(&pdir).unwrap();
        let mut manifest: Value =
            serde_json::from_str(include_str!("testdata/telegram/plugin.json")).unwrap();
        manifest["network_allow"] = json!(["127.0.0.1", "api.telegram.org"]);
        std::fs::write(pdir.join("plugin.json"), manifest.to_string()).unwrap();
        let source = format!(
            "jarvis.telegram_api_base = \"http://{addr}\"\njarvis.telegram_poll_timeout = 0\n{}",
            include_str!("testdata/telegram/main.lua")
        );
        std::fs::write(pdir.join("main.lua"), source).unwrap();

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        host.set_settings(
            "telegram",
            json!({"bot_token":"SECRET_TOKEN_XYZ","allowed_users":"","poll_interval_s":1})
                .as_object()
                .unwrap(),
        )
        .unwrap();

        let err_status = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(tg) = host.list().into_iter().find(|p| p["id"] == "telegram")
                    && let Some(st) = tg["status"].as_str()
                    && st.starts_with("Нет связи с Telegram:")
                {
                    return st.to_string();
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
        assert!(!err_status.contains("stack traceback"), "{err_status}");
        assert!(!err_status.contains("SECRET_TOKEN_XYZ"), "{err_status}");

        let ok_status = tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if let Some(tg) = host.list().into_iter().find(|p| p["id"] == "telegram")
                    && let Some(st) = tg["status"].as_str()
                    && st.starts_with("На связи")
                {
                    return st.to_string();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert!(ok_status.starts_with("На связи"), "{ok_status}");

        host.stop_all().await;
        server.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn passthrough_command_outcome_works() {
        let src = r#"return {
            command = function(text)
                if text == 'pass me' then return { passthrough = true } end
            end
        }"#;
        let (host, dir) = fixture(src, vec!["commands"]).await;
        assert_eq!(host.command_outcome("pass me", None).await, super::super::CommandOutcome::Passthrough);
        assert_eq!(host.command("pass me").await, None);
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn uninstall_lets_the_plugin_clean_up_and_never_gets_stuck_on_it() {
        let said = Arc::new(Mutex::new(Vec::<String>::new()));
        for (body, expected) in [
            ("jarvis.say('прибрал ' .. tostring(jarvis.store.get('token')))", vec!["прибрал t1"]),
            ("error('сломан')", vec![]),
            ("while true do end", vec![]),
        ] {
            said.lock().unwrap().clear();
            let log = said.clone();
            let hooks = Hooks { say: Box::new(move |text| log.lock().unwrap().push(text)), ..Default::default() };
            let src = format!("jarvis.store.set('token','t1'); return {{on_uninstall=function() {body} end}}");
            let (host, dir) = fixture_hooks(&src, vec!["storage", "say"], hooks).await;
            let started = std::time::Instant::now();
            host.uninstall("demo").await.unwrap();
            assert!(started.elapsed() < Duration::from_secs(9), "{body}");
            assert_eq!(*said.lock().unwrap(), expected, "{body}");
            assert!(!dir.join("plugins/demo").exists() && !dir.join("plugins-data/demo.json").exists(), "{body}");
            let _ = std::fs::remove_dir_all(dir);
        }
        // Обновление и выключение хук не вызывают: вход в аккаунт остаётся на месте
        let log = said.clone();
        said.lock().unwrap().clear();
        let hooks = Hooks { say: Box::new(move |text| log.lock().unwrap().push(text)), ..Default::default() };
        let (host, dir) = fixture_hooks("jarvis.store.set('token','t1'); return {on_uninstall=function() jarvis.say('зря') end}", vec!["storage", "say"], hooks).await;
        host.stop("demo").await;
        assert!(said.lock().unwrap().is_empty() && dir.join("plugins-data/demo.json").exists());
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn notify_leaves_a_note_only_with_the_notify_permission() {
        let src = r#"
            return {
                tools = {{
                    name = 'new_chapter', description = 'x', parameters = {type='object', properties={}},
                    handler = function()
                        if not jarvis.notify then return 'нет права' end
                        local ok = jarvis.notify('Вышла глава 7', {id = 'ch', ttl_days = 2})
                        local bad, why = jarvis.notify('')
                        return tostring(ok) .. tostring(bad) .. why .. tostring(jarvis.notify_cancel('ch'))
                    end,
                }}
            }
        "#;
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = calls.clone();
        let hooks = Hooks {
            notify: Box::new(move |id, name, note| match note {
                super::super::Note::Add { text: "", .. } => Err("empty"),
                super::super::Note::Add { text, key, ttl_s } => {
                    log.lock().unwrap().push(format!("{id}/{name}: {text} {key:?} {ttl_s:?}"));
                    Ok(true)
                }
                super::super::Note::Cancel(key) => Ok(key == "ch"),
                super::super::Note::Forget => {
                    log.lock().unwrap().push(format!("{id}: удалён"));
                    Ok(true)
                }
            }),
            ..Default::default()
        };
        let (host, dir) = fixture_hooks(src, vec!["tools", "notify"], hooks).await;
        assert_eq!(host.call_tool("new_chapter", "{}").await.unwrap(), "truefalseemptytrue");
        // Удалённый плагин забирает свои записи с собой.
        host.uninstall("demo").await.unwrap();
        assert_eq!(*calls.lock().unwrap(), ["demo/Lua demo: Вышла глава 7 Some(\"ch\") Some(172800)", "demo: удалён"]);
        let _ = std::fs::remove_dir_all(dir);
        let (host, dir) = fixture(src, vec!["tools", "say"]).await;
        assert_eq!(host.call_tool("new_chapter", "{}").await.unwrap(), "нет права");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plugin_ends_the_dialog_only_with_permission() {
        let src = r#"
            return {
                tools = {{
                    name = 'play_book', description = 'x', parameters = {type='object', properties={}},
                    handler = function()
                        if not jarvis.dialog then return 'нет права' end
                        local was = jarvis.dialog.active()
                        return tostring(was) .. tostring(jarvis.dialog.close()) .. tostring(jarvis.dialog.close({now = true}))
                    end,
                }}
            }
        "#;
        let calls = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
        let log = calls.clone();
        let hooks = super::super::Hooks {
            dialog_close: Box::new(move |id, now| { log.lock().unwrap().push((id.into(), now)); true }),
            dialog_active: Box::new(|| true),
            ..Default::default()
        };
        let (host, dir) = fixture_hooks(src, vec!["tools", "dialog"], hooks).await;
        assert_eq!(host.call_tool("play_book", "{}").await.unwrap(), "truetruetrue");
        assert_eq!(calls.lock().unwrap().iter().map(|c| c.1).collect::<Vec<_>>(), [false, true]);
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
        let (host, dir) = fixture(src, vec!["tools"]).await;
        assert_eq!(host.call_tool("play_book", "{}").await.unwrap(), "нет права");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Плагин отдаёт ядру звук из своей папки и узнаёт, почему его сейчас не сыграть.
    #[tokio::test]
    async fn sound_plays_a_file_of_the_plugin() {
        let played = Arc::new(Mutex::new(Vec::<(String, usize)>::new()));
        let log = played.clone();
        let hooks = Hooks {
            sound: Box::new(move |id, bytes| {
                let mut log = log.lock().unwrap();
                if !log.is_empty() { return Err("busy"); }
                log.push((id.into(), bytes.len()));
                Ok(())
            }),
            ..Default::default()
        };
        let src = r#"return { tools = {{ name = 'gong', description = 'x', parameters = {}, handler = function(a)
            if not jarvis.sound then return 'нет права' end
            local ok, why = jarvis.sound(a.name)
            return tostring(ok) .. ':' .. tostring(why)
        end }} }"#;
        let (host, dir) = fixture_hooks(src, vec!["tools", "say"], hooks).await;
        std::fs::write(dir.join("plugins/demo/gong.wav"), [7; 300]).unwrap();
        assert_eq!(host.call_tool("gong", r#"{"name":"gong.wav"}"#).await.unwrap(), "true:nil");
        assert_eq!(host.call_tool("gong", r#"{"name":"gong.wav"}"#).await.unwrap(), "false:busy");
        assert!(host.call_tool("gong", r#"{"name":"none.wav"}"#).await.unwrap().contains("нет файла none.wav"));
        assert!(host.call_tool("gong", r#"{"name":"../../plugins.json"}"#).await.unwrap().contains("неверное имя"));
        assert_eq!(*played.lock().unwrap(), [("demo".to_string(), 300)]);
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
        let (host, dir) = fixture(src, vec!["tools"]).await;
        assert_eq!(host.call_tool("gong", "{}").await.unwrap(), "нет права");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Всё, что ядро даёт плагину, описано в документации.
    #[tokio::test]
    async fn every_function_is_documented() {
        let src = r#"
            local names = {}
            for key, value in pairs(jarvis) do
                if type(value) == 'table' and key ~= 'settings' and key ~= 'info' then
                    for inner in pairs(value) do names[#names + 1] = 'jarvis.' .. key .. '.' .. inner end
                else names[#names + 1] = 'jarvis.' .. key end
            end
            return {
                tools = {{ name = 'names', description = 'x', parameters = {}, handler = function() return names end }} }"#;
        let all = ["tools", "say", "storage", "network", "timers", "ask", "transcribe", "station_diagnostics", "spectrum", "dialog", "udp", "plugins", "display"];
        let (host, dir) = fixture(src, all.to_vec()).await;
        let names: Vec<String> = serde_json::from_str(&host.call_tool("names", "{}").await.unwrap()).unwrap();
        let doc = include_str!("../../../../docs/PLUGIN-AGENT.md");
        let missing: Vec<_> = names.iter().filter(|n| !n.contains("test_sleep") && !doc.contains(n.as_str())).collect();
        assert!(names.len() > 40 && missing.is_empty(), "{missing:?}");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Данные лежат в JSON рядом с плагином, а списки на странице зависят от уже выбранного.
    #[tokio::test]
    async fn recipes_example_fills_its_page_from_json() {
        let dir = std::env::temp_dir().join(format!("jarvis-lua-recipes-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins/lua-recipes");
        std::fs::create_dir_all(&plugin).unwrap();
        for (name, text) in [
            ("plugin.json", include_str!("../../../../plugins/examples/lua-recipes/plugin.json")),
            ("main.lua", include_str!("../../../../plugins/examples/lua-recipes/main.lua")),
            ("recipes.json", include_str!("../../../../plugins/examples/lua-recipes/recipes.json")),
        ] { std::fs::write(plugin.join(name), text).unwrap(); }
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        assert_eq!(host.list()[0]["running"], true, "{:?}", host.list());
        let page = |values: Value| {
            let host = host.clone();
            async move { host.plugin_page("lua-recipes", serde_json::from_value(json!({"values": values})).unwrap()).await.unwrap() }
        };
        let first = page(json!({"kind": "", "dish": "", "people": 3})).await;
        assert_eq!(first["fields"]["kind"], json!({"options": [{"value": "Завтрак", "label": "Завтрак"}, {"value": "Ужин", "label": "Ужин"}], "value": "Завтрак"}));
        assert_eq!(first["fields"]["people"]["hint"], "Понадобится:\n• Яйца 6 шт.\n• Молоко 150 мл");
        assert_eq!(first["fields"]["dish"]["tone"], "ok");
        assert_eq!(host.list()[0]["settings"][1]["row"], "pick");
        // Сменили раздел: прежнего блюда в нём нет, плагин подставил своё.
        let dinner = page(json!({"kind": "Ужин", "dish": "omelette"})).await;
        assert_eq!((&dinner["fields"]["dish"]["value"], &dinner["fields"]["dish"]["hint"]), (&json!("pasta"), &json!("Готовится 20 мин")));
        host.set_settings("lua-recipes", json!({"kind": "Ужин", "dish": "pasta"}).as_object().unwrap()).unwrap();
        assert_eq!(host.command("что приготовить").await.unwrap(), "Предлагаю: Паста с сыром, 20 минут.");
        // Файл поменяли на ходу — перезапуск не нужен.
        std::fs::write(plugin.join("recipes.json"), "[]").unwrap();
        assert_eq!(page(json!({})).await["fields"]["kind"]["hint"], "В recipes.json пока пусто");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn tools_know_who_is_asking() {
        let src = r#"return { tools = {{ name = 'who', description = 'x', parameters = {},
            handler = function(_, ctx) return ctx and ctx.speaker and ctx.speaker.name or 'не узнал' end }} }"#;
        let (host, dir) = fixture(src, vec!["tools"]).await;
        assert_eq!(host.call_tool("who", "{}").await.unwrap(), "не узнал");
        let dima = crate::bio::SpeakerMatch { id: "vp-1".into(), name: "Дима".into(), profile_id: String::new(), score: 0.8, confident: true, auto_assistant: false, memory: false, character: String::new(), child: 0 };
        assert_eq!(host.call_tool_by("who", "{}", Some(&dima), None).await.unwrap(), "Дима");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn modules_files_and_encodings_work() {
        let dir = std::env::temp_dir().join(format!("jarvis-lua-modules-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins/demo");
        std::fs::create_dir_all(plugin.join("lib")).unwrap();
        for (name, text) in [
            ("plugin.json", r#"{"id":"demo","name":"Demo","version":"1","kind":"lua","category":"fun","main":"main.lua","permissions":["tools","storage"]}"#),
            ("lib/greet.lua", "loads = (loads or 0) + 1; return { hi = function(name) return 'Привет, ' .. name end }"),
            ("lib/one.lua", "return require('lib.two')"),
            ("lib/two.lua", "return require('lib.one')"),
            ("lib/broken.lua", "return ("),
            ("words.json", r#"["раз","два"]"#),
            ("main.lua", r#"
                local greet = require('lib.greet')
                return { tools = {{ name = 'run', description = 'x', parameters = {}, handler = function()
                    local bad = {}
                    for _, name in ipairs({'lib.none', 'lib.one', 'lib.broken', '..secret', 'lib/greet'}) do
                        bad[#bad + 1] = not pcall(require, name)
                    end
                    jarvis.store.set('b', 1); jarvis.store.set('a', {2})
                    return {
                        greet = require('lib.greet').hi('мир'), loads = loads, bad = bad,
                        word = jarvis.json.read('words.json')[2], size = #jarvis.file('words.json'), broken = pcall(jarvis.json.read, 'lib/one.lua'), nofile = jarvis.json.read('no.json') == nil,
                        none = jarvis.file('none.txt') == nil, outside = pcall(jarvis.file, '../../plugins.json'),
                        b64 = jarvis.base64.encode('\0\255ok'), back = jarvis.base64.decode('AP9vaw') == '\0\255ok',
                        sha = jarvis.sha256('abc'), mac = jarvis.hmac_sha256('key', 'The quick brown fox jumps over the lazy dog'),
                        raw = #jarvis.sha256('abc', 'raw'), keys = table.concat(jarvis.store.keys(), ','),
                        zone = jarvis.date(0).iso, version = jarvis.version,
                    }
                end }} }"#),
        ] {
            std::fs::write(plugin.join(name), text).unwrap();
        }
        let host = Host::new(dir.clone(), Hooks { info: Box::new(|| json!({"timezone": "Europe/Moscow"})), ..Default::default() });
        host.load().await;
        assert_eq!(host.list()[0]["running"], true, "{:?}", host.list());
        let got: Value = serde_json::from_str(&host.call_tool("run", "{}").await.unwrap()).unwrap();
        assert_eq!(got, json!({
            "greet": "Привет, мир", "loads": 1, "bad": [true, true, true, true, true],
            "word": "два", "size": 19, "broken": false, "nofile": true, "none": true, "outside": false, "b64": "AP9vaw==", "back": true,
            "sha": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "mac": "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8",
            "raw": 32, "keys": "b,a", "zone": "1970-01-01T03:00:00+03:00", "version": crate::version(),
        }));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Пока сервер думает, плагин отвечает на другие вызовы, а ответ приходит в функцию.
    #[tokio::test]
    async fn async_fetch_does_not_block_the_plugin() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (release, held) = oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 4096]).await.unwrap();
            held.await.unwrap();
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nX-Left: 7\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nVary: A\r\nVary: B\r\nConnection: close\r\n\r\nslow").await.unwrap();
        });
        let source = format!(r#"
            local got = {{}}
            local function tool(name, handler) return {{ name = name, description = 'x', parameters = {{}}, handler = handler }} end
            return {{ tools = {{
                tool('begin', function()
                    jarvis.fetch_async('http://127.0.0.1:{port}/', nil, function(r) got[#got + 1] = r end)
                    jarvis.fetch_async('http://127.0.0.1:1/', {{timeout_ms = 1000}}, function(r) got[#got + 1] = r end)
                    return tostring(pcall(jarvis.fetch_async, 'http://forbidden.invalid/', nil, print))
                end),
                tool('result', function() return jarvis.json.encode({{ n = #got, list = got }}) end),
            }} }}"#);
        let (host, dir) = fixture_with(&source, vec!["tools", "network"], Hooks::default(), &["127.0.0.1"]).await;
        assert_eq!(host.list()[0]["running"], true, "{:?}", host.list());
        assert!(host.call_tool("begin", "{}").await.unwrap().starts_with("false"), "запрещённый адрес виден сразу");
        let result = || async { serde_json::from_str::<Value>(&host.call_tool("result", "{}").await.unwrap()).unwrap() };
        let wait = |n: i64| {
            let result = &result;
            async move {
                for _ in 0..250 {
                    if result().await["n"].as_i64() == Some(n) { return; }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                panic!("не дождались {n}: {:?}", result().await);
            }
        };
        wait(1).await;
        let failed = result().await["list"][0].clone();
        assert!(failed["ok"] == false && failed["status"] == 0 && !failed["error"].as_str().unwrap().is_empty(), "{failed}");
        release.send(()).unwrap();
        wait(2).await;
        let answer = result().await["list"][1].clone();
        assert_eq!((answer["status"].as_i64(), answer["body"].as_str()), (Some(200), Some("slow")));
        assert_eq!((&answer["headers"]["x-left"], &answer["headers"]["set-cookie"], &answer["headers"]["vary"]), (&json!("7"), &json!("a=1\nb=2"), &json!("A, B")));
        server.await.unwrap();
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plugin_starts_dialog_only_with_explicit_grant() {
        let src = r#"
            return {tools = {{
                name = 'start_test', description = 'x', parameters = {type='object', properties={}},
                handler = function()
                    if not jarvis.dialog or not jarvis.dialog.start then return 'missing' end
                    local r = jarvis.dialog.start('  Как дела?  ')
                    return tostring(r.ok) .. ':' .. (r.reason or '')
                end,
            }}}
        "#;
        let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let log = calls.clone();
        let hooks = super::super::Hooks {
            dialog_start: Box::new(move |id, text, prompt, _, _| {
                assert!(prompt.is_none());
                log.lock().unwrap().push((id.into(), text.into()));
                Ok(())
            }),
            ..Default::default()
        };
        let (host, dir) = fixture_hooks(src, vec!["tools", "dialog.start"], hooks).await;
        assert_eq!(host.call_tool("start_test", "{}").await.unwrap(), "false:permission_denied");
        host.set_dialog_start_allowed("demo", true).unwrap();
        assert_eq!(host.call_tool("start_test", "{}").await.unwrap(), "true:");
        host.set_dialog_start_allowed("demo", false).unwrap();
        assert_eq!(host.call_tool("start_test", "{}").await.unwrap(), "false:permission_denied");
        assert_eq!(*calls.lock().unwrap(), vec![("demo".into(), "Как дела?".into())]);
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
        let (host, dir) = fixture(src, vec!["tools", "dialog"]).await;
        assert_eq!(host.call_tool("start_test", "{}").await.unwrap(), "missing");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plugin_dialog_prompt_requires_separate_grant() {
        let src = r#"
            return {tools = {{
                name = 'prompt_test', description = 'x', parameters = {type='object', properties={}},
                handler = function()
                    local r = jarvis.dialog.start('Как дела?', 'Говори с юмором.')
                    return tostring(r.ok) .. ':' .. (r.reason or '')
                end,
            }}}
        "#;
        let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let log = calls.clone();
        let hooks = super::super::Hooks {
            dialog_start: Box::new(move |_, text, prompt, _, _| {
                log.lock().unwrap().push((text.into(), prompt.unwrap().into()));
                Ok(())
            }),
            ..Default::default()
        };
        let (host, dir) = fixture_hooks(src, vec!["tools", "dialog.start", "dialog.prompt"], hooks).await;
        host.set_dialog_start_allowed("demo", true).unwrap();
        assert_eq!(host.call_tool("prompt_test", "{}").await.unwrap(), "false:permission_denied");
        host.set_dialog_prompt_allowed("demo", true).unwrap();
        assert_eq!(host.call_tool("prompt_test", "{}").await.unwrap(), "true:");
        assert_eq!(*calls.lock().unwrap(), vec![("Как дела?".into(), "Говори с юмором.".into())]);
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plugin_dialog_options_are_strict_and_require_independent_grants() {
        let src = r#"
            return {tools = {{
                name = 'options_test', description = 'x', parameters = {type='object', properties={}},
                handler = function()
                    local function reason(text, prompt, options)
                        local r = jarvis.dialog.start(text, prompt, options)
                        return r.ok and 'ok' or r.reason
                    end
                    return table.concat({
                        reason('hello', 'style', 7),
                        reason('hello', 'style', {memory='true'}),
                        reason('hello', 'style', {unknown=false}),
                        reason('hello', 'style', {[1]=true}),
                        reason('hello', nil, {}),
                        reason('hello', 'style', {memory=true, tools=true})
                    }, ',')
                end,
            }}}
        "#;
        let calls = Arc::new(Mutex::new(Vec::<super::super::dialog_access::PromptOptions>::new()));
        let log = calls.clone();
        let hooks = super::super::Hooks {
            dialog_start: Box::new(move |_, _, _, options, _| {
                log.lock().unwrap().push(options);
                Ok(())
            }),
            ..Default::default()
        };
        let (host, dir) = fixture_hooks(src, vec!["tools", "dialog.start", "dialog.prompt", "dialog.memory", "dialog.tools"], hooks).await;
        host.set_dialog_start_allowed("demo", true).unwrap();
        host.set_dialog_prompt_allowed("demo", true).unwrap();
        let invalid = "invalid_options,invalid_options,invalid_options,invalid_options,invalid_options,";
        assert_eq!(host.call_tool("options_test", "{}").await.unwrap(), format!("{invalid}permission_denied"));
        host.set_dialog_memory_allowed("demo", true).unwrap();
        assert_eq!(host.call_tool("options_test", "{}").await.unwrap(), format!("{invalid}permission_denied"));
        host.set_dialog_tools_allowed("demo", true).unwrap();
        assert_eq!(host.call_tool("options_test", "{}").await.unwrap(), format!("{invalid}ok"));
        assert_eq!(*calls.lock().unwrap(), vec![super::super::dialog_access::PromptOptions {memory:true, tools:true}]);
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plugin_dialog_start_accepts_quiet_hours_in_options_or_fourth_arg() {
        let src = r#"
            return {tools = {{
                name = 'quiet_test', description = 'x', parameters = {type='object', properties={}},
                handler = function()
                    local function reason(text, prompt, options, quiet)
                        local r = jarvis.dialog.start(text, prompt, options, quiet)
                        return r.ok and 'ok' or r.reason
                    end
                    return table.concat({
                        reason('a', nil, {quiet_hours = {mode = 'brightness', threshold = 10}}),
                        reason('b', 'style', {memory = true, quiet_hours = {from = '23:00', to = '08:00'}}),
                        reason('c', nil, nil, {mode = 'brightness', threshold = 15}),
                        reason('d', nil, {quiet_hours = 42}),
                        reason('e', nil, {quiet_hours = {mode = 'brightness'}}, {from = '23:00', to = '08:00'}),
                        reason('f', nil, nil, 'bad'),
                        reason('g', nil, {quiet_hours = {'arr'}}),
                    }, ',')
                end,
            }}}
        "#;
        let calls = Arc::new(Mutex::new(Vec::<(String, bool, Option<serde_json::Value>)>::new()));
        let log = calls.clone();
        let hooks = super::super::Hooks {
            dialog_start: Box::new(move |_, text, _, options, quiet| {
                log.lock().unwrap().push((text.into(), options.memory, quiet.cloned()));
                Ok(())
            }),
            ..Default::default()
        };
        let (host, dir) = fixture_hooks(src, vec!["tools", "dialog.start", "dialog.prompt", "dialog.memory"], hooks).await;
        host.set_dialog_start_allowed("demo", true).unwrap();
        host.set_dialog_prompt_allowed("demo", true).unwrap();
        host.set_dialog_memory_allowed("demo", true).unwrap();
        assert_eq!(
            host.call_tool("quiet_test", "{}").await.unwrap(),
            "ok,ok,ok,invalid_quiet_hours,invalid_quiet_hours,invalid_quiet_hours,invalid_quiet_hours"
        );
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                ("a".into(), false, Some(serde_json::json!({"mode": "brightness", "threshold": 10}))),
                ("b".into(), true, Some(serde_json::json!({"from": "23:00", "to": "08:00"}))),
                ("c".into(), false, Some(serde_json::json!({"mode": "brightness", "threshold": 15}))),
            ]
        );
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn profiles_list_exposes_only_minimal_live_entries_with_permission() {
        let src = r#"
            return { tools = {{
                name = 'who', description = 'who', parameters = {type='object', properties={}},
                handler = function()
                    if not jarvis.profiles then return 'no_access' end
                    local out = {}
                    for _, p in ipairs(jarvis.profiles.list()) do
                        table.insert(out, p.id .. ':' .. p.name .. ':' .. tostring(p.active))
                    end
                    return table.concat(out, ',')
                end,
            }}}
        "#;
        let name = Arc::new(Mutex::new("Гладос".to_string()));
        let current = name.clone();
        let hooks = super::super::Hooks {
            profiles: Box::new(move || vec![
                json!({"id": "p1", "name": "Джарвис", "active": true}),
                json!({"id": "p2", "name": current.lock().unwrap().clone(), "active": false}),
            ]),
            ..Default::default()
        };
        let (host, dir) = fixture_hooks(src, vec!["tools", "profiles.read"], hooks).await;
        assert_eq!(host.call_tool("who", "{}").await.unwrap(), "p1:Джарвис:true,p2:Гладос:false");
        *name.lock().unwrap() = "Орион".into();
        assert_eq!(host.call_tool("who", "{}").await.unwrap(), "p1:Джарвис:true,p2:Орион:false");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);

        let (host, dir) = fixture(src, vec!["tools"]).await;
        assert_eq!(host.call_tool("who", "{}").await.unwrap(), "no_access");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn journal_append_requires_permission_in_lua() {
        let src = r#"
            return { tools = {{
                name = 'note', description = 'note', parameters = {type='object', properties={}},
                handler = function()
                    if not jarvis.journal then return 'no_access' end
                    local r = jarvis.journal.append('Привет из плагина', 'Раунд 1')
                    return tostring(r.ok) .. ':' .. tostring(r.id)
                end,
            }}}
        "#;
        let seen = Arc::new(Mutex::new(Vec::<(String, String, String, String)>::new()));
        let log = seen.clone();
        let hooks = super::super::Hooks {
            journal_append: Box::new(move |id, name, label, text| {
                log.lock().unwrap().push((id.into(), name.into(), label.into(), text.into()));
                Ok(7)
            }),
            ..Default::default()
        };
        let (host, dir) = fixture_hooks(src, vec!["tools", "journal.write"], hooks).await;
        assert_eq!(host.call_tool("note", "{}").await.unwrap(), "true:7");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![("demo".into(), "Lua demo".into(), "Раунд 1".into(), "Привет из плагина".into())]
        );
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);

        let (host, dir) = fixture(src, vec!["tools"]).await;
        assert_eq!(host.call_tool("note", "{}").await.unwrap(), "no_access");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn delivers_dialog_events_with_permission() {
        let src = r#"
            local log = {}
            return {
                on_event = function(ev)
                    table.insert(log, ev.type .. ':' .. tostring(ev.reason or ev.source or ''))
                    jarvis.status(table.concat(log, ','))
                end,
                tools = {{
                    name = 'get_log',
                    description = 'read',
                    parameters = {type='object', properties={}},
                    handler = function() return table.concat(log, ',') end,
                }}
            }
        "#;
        let (host, dir) = fixture(src, vec!["tools", "events"]).await;
        host.emit_event(json!({"type": "dialog.listening", "ts": 1, "profile": "p1", "engine": "classic", "source": "слово"}));
        host.emit_event(json!({"type": "dialog.ended", "ts": 2, "profile": "p1", "engine": "classic", "reason": "stop"}));
        let got = host.call_tool("get_log", "{}").await.unwrap();
        assert_eq!(got, "dialog.listening:слово,dialog.ended:stop");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn volume_events_only_for_plugins_that_ask() {
        let src = r#"
            local log = {}
            return {
                on_event = function(ev) table.insert(log, ev.type .. ':' .. tostring(ev.percent or '') .. ':' .. tostring(ev.max)) end,
                tools = {{
                    name = 'get_log', description = 'read', parameters = {type='object', properties={}},
                    handler = function() return table.concat(log, ',') end,
                }}
            }
        "#;
        let volume = json!({"type": "speaker.volume", "ts": 1, "percent": 100, "max": true});
        let dialog = json!({"type": "dialog.ended", "ts": 2, "profile": "p1", "engine": "classic", "reason": "stop"});
        for (permissions, want) in [
            (vec!["tools", "events"], "dialog.ended::nil"),
            (vec!["tools", "events", "speaker.volume"], "speaker.volume:100:true,dialog.ended::nil"),
        ] {
            let (host, dir) = fixture(src, permissions).await;
            host.emit_event(volume.clone());
            host.emit_event(dialog.clone());
            assert_eq!(host.call_tool("get_log", "{}").await.unwrap(), want);
            host.stop_all().await;
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn led_events_only_for_plugins_that_ask() {
        let src = r#"
            local log = {}
            return {
                on_event = function(ev)
                    table.insert(log, ev.type .. ':' .. tostring(ev.mood or ev.lamp or '') .. ':' .. tostring(ev.on))
                end,
                tools = {{
                    name = 'get_log', description = 'read', parameters = {type='object', properties={}},
                    handler = function() return table.concat(log, ',') end,
                }}
            }
        "#;
        let mood = json!({"type": "led.mood", "mood": "happy", "duration_s": 4.0, "local": false});
        let lamp = json!({"type": "led.lamp", "lamp": "lava", "on": true});
        let dialog = json!({"type": "dialog.ended", "ts": 2, "profile": "p1", "engine": "classic", "reason": "stop"});
        for (permissions, want_mood_listener, want) in [
            (vec!["tools", "events"], false, "dialog.ended::nil"),
            (vec!["tools", "events", "led.lamp"], false, "led.lamp:lava:true,dialog.ended::nil"),
            (vec!["tools", "events", "led.mood"], true, "led.mood:happy:nil,dialog.ended::nil"),
            (
                vec!["tools", "events", "led.mood", "led.lamp"],
                true,
                "led.mood:happy:nil,led.lamp:lava:true,dialog.ended::nil",
            ),
        ] {
            let (host, dir) = fixture(src, permissions).await;
            assert_eq!(host.has_mood_listener(), want_mood_listener);
            host.emit_event(mood.clone());
            host.emit_event(lamp.clone());
            host.emit_event(dialog.clone());
            assert_eq!(host.call_tool("get_log", "{}").await.unwrap(), want);
            host.stop_all().await;
            assert!(!host.has_mood_listener());
            let _ = std::fs::remove_dir_all(dir);
        }

        // Разрешения без обработчика не добавляют инструмент показа эмоций.
        let (host, dir) = fixture("return {}", vec!["events", "led.mood"]).await;
        assert!(!host.running().is_empty());
        assert!(!host.has_mood_listener());
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Пример из plugins/examples/lua-loud говорит фразу только на максимуме.
    #[tokio::test]
    async fn loud_example_speaks_at_full_volume() {
        let dir = std::env::temp_dir().join(format!("jarvis-lua-loud-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins/lua-loud");
        std::fs::create_dir_all(&plugin).unwrap();
        let mut manifest: Value = serde_json::from_str(include_str!("../../../../plugins/examples/lua-loud/plugin.json")).unwrap();
        manifest.as_object_mut().unwrap().remove("min_core");
        std::fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
        std::fs::write(plugin.join("main.lua"), include_str!("../../../../plugins/examples/lua-loud/main.lua")).unwrap();
        let said = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = said.clone();
        let host = Host::new(dir.clone(), Hooks { say: Box::new(move |text| log.lock().unwrap().push(text)), ..Default::default() });
        host.load().await;
        assert_eq!(host.list()[0]["running"], true, "{:?}", host.list());
        host.emit_event(json!({"type": "dialog.ended", "ts": 1, "profile": "p1", "engine": "classic", "reason": "stop"}));
        host.emit_event(json!({"type": "speaker.volume", "ts": 2, "percent": 90, "max": false}));
        host.emit_event(json!({"type": "speaker.volume", "ts": 3, "percent": 100, "max": true}));
        for _ in 0..100 {
            if !said.lock().unwrap().is_empty() { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(*said.lock().unwrap(), ["Ты там это, не оглохни смотри."]);
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn music_lua_plugins_validate_provides_and_route_multiple_sources() {
        let dir = std::env::temp_dir().join(format!("jarvis-lua-music-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(dir.join("plugins/bad-music")).unwrap();
        std::fs::write(
            dir.join("plugins/bad-music/plugin.json"),
            json!({"id":"bad-music","name":"Bad Music","version":"1","kind":"lua","category":"media","main":"main.lua","provides":["music"]}).to_string(),
        ).unwrap();
        std::fs::write(dir.join("plugins/bad-music/main.lua"), "return {}").unwrap();

        let make_src = |id: &str| {
            format!(
                r#"
                local playing = false
                local paused = false
                local active = false
                local cur = {{}}
                local stopped_count = 0
                local function st()
                    return {{
                        playing = playing,
                        active = active,
                        paused = paused,
                        cur = cur,
                        pos = 0,
                        status = active and ('Играет «' .. (cur.Title or '') .. '»') or 'Тишина',
                    }}
                end
                return {{
                    tools = {{{{
                        name = '{id}_stops',
                        description = 'read stops',
                        parameters = {{type='object', properties={{}}}},
                        handler = function() return tostring(stopped_count) end,
                    }}}},
                    music = function(req)
                        local op = req.op
                        local args = req.args or {{}}
                        if op == 'play' then
                            active = true; playing = true; paused = false
                            cur = {{ ID = '{id}-1', Title = args.query or 'Трек', Author = '{id}', Shuffle = args.shuffle }}
                            return {{ value = cur, state = st() }}
                        elseif op == 'shuffle' then
                            if args.on == false and not paused then
                                return {{ error = 'Плеер должен оставаться на паузе', state = st() }}
                            end
                            cur.Shuffle = args.on
                            return {{ value = true, state = st() }}
                        elseif op == 'play_liked' then
                            active = true; playing = true; paused = false
                            cur = {{ ID = '{id}-like', Title = 'Любимый трек', Author = '{id}' }}
                            return {{ value = {{ track = cur }}, state = st() }}
                        elseif op == 'pause' then
                            playing = false; paused = true
                            return {{ value = true, state = st() }}
                        elseif op == 'stop' then
                            if active then stopped_count = stopped_count + 1 end
                            active = false; playing = false; paused = false; cur = {{}}
                            return {{ value = true, state = st() }}
                        elseif op == 'snapshot' then
                            return {{ value = {{ source = '{id}', playing = playing, paused = paused, track = cur, pos = 0, dur = 120 }} }}
                        elseif op == 'state' then
                            return {{ state = st() }}
                        end
                        return {{ error = 'неизвестная команда плеера', state = st() }}
                    end,
                }}
                "#
            )
        };

        for (id, name) in [("alpha", "Alpha Music"), ("beta", "Beta VK Music")] {
            let pdir = dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            std::fs::write(
                pdir.join("plugin.json"),
                json!({
                    "id": id,
                    "name": name,
                    "version": "1.0.0",
                    "kind": "lua",
                    "category": "media",
                    "main": "main.lua",
                    "provides": ["music"],
                    "permissions": ["tools", "dialog.start", "dialog.prompt", "dialog.tools"]
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(pdir.join("main.lua"), make_src(id)).unwrap();
        }

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;

        let bad = host.list().into_iter().find(|p| p["id"] == "bad-music").unwrap();
        assert_eq!(bad["running"], false);
        assert!(bad["error"].as_str().unwrap().contains("music"), "{bad}");

        let providers = host.music_providers();
        let ids: Vec<_> = providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha", "beta"]);
        assert!(host.has_music_provider());

        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let music = Arc::new(crate::music::Music::default());
        let mut tools = crate::tools::Tools::new(host.clone(), store);
        for (target, queue) in [(&mut tools.music, false), (&mut tools.music_queue, true)] {
            let (m, h) = (music.clone(), host.clone());
            *target = Some(Arc::new(move |req: crate::tools::MusicPlayRequest| {
                let (m, h) = (m.clone(), h.clone());
                Box::pin(async move {
                    m.play_with_options(
                        &h,
                        &req.query,
                        crate::music::MusicPlayOpts {
                            source: req.source.as_deref(),
                            account: req.account.as_deref(),
                            speaker: req.speaker.as_ref(),
                        },
                        queue,
                    )
                    .await
                })
            }));
        }
        tools.music_ctl = Some({
            let (m, h) = (music.clone(), host.clone());
            Arc::new(move |cmd| {
                let (m, h) = (m.clone(), h.clone());
                Box::pin(async move { m.control(&h, &cmd).await.unwrap_or_default() })
            })
        });

        let defs = tools.definitions().await;
        let play_def = defs.iter().find(|d| d["name"] == "play_music").expect("play_music must be registered");
        assert!(play_def["parameters"]["properties"]["source"].is_object());
        assert!(defs.iter().any(|d| d["name"] == "music_control"));

        // Плеер выбирает источник сам. Инициатор недоступен и по явному id.
        use crate::plugins::dialog_access::{PromptAccess, PromptOptions};
        host.set_dialog_start_allowed("alpha", true).unwrap();
        host.set_dialog_prompt_allowed("alpha", true).unwrap();
        host.set_dialog_tools_allowed("alpha", true).unwrap();
        let access = PromptAccess::new(&host, "alpha", PromptOptions { memory: false, tools: true });
        let scoped = tools.for_prompt(access);
        let defs = scoped.definitions().await;
        let play = defs.iter().find(|d| d["name"] == "play_music").unwrap().to_string();
        assert!(!play.contains("Alpha Music") && play.contains("Beta VK Music"));
        let refused = scoped.call("play_music", r#"{"query":"Jazz","source":"alpha"}"#).await;
        assert!(refused.contains("сервис инициатора недоступен"), "{refused}");
        assert!(music.active_provider_id().is_none());
        assert_eq!(host.music_providers().len(), 2);

        let res_beta = tools
            .call("play_music", r#"{"query":"Кукушка","source":"beta"}"#)
            .await;
        assert_eq!(res_beta, "Включил (Beta VK Music): Кукушка.");
        assert_eq!(music.active_provider_id().as_deref(), Some("beta"));
        assert!(music.state().playing);

        // Switching to alpha must automatically send stop to beta first.
        let res_alpha = tools
            .call("play_music", r#"{"query":"Jazz","source":"alpha"}"#)
            .await;
        assert_eq!(res_alpha, "Включил (Alpha Music): Jazz.");
        assert_eq!(music.active_provider_id().as_deref(), Some("alpha"));
        assert_eq!(host.call_tool("beta_stops", "{}").await.as_deref(), Some("1"));

        // Уже играющий сервис нельзя подменить соседним или остановить при переключении.
        let pause = scoped.call("music_control", r#"{"command":"пауза"}"#).await;
        assert!(pause.contains("сервис инициатора недоступен"), "{pause}");
        let switch = scoped.call("play_music", r#"{"query":"Кукушка","source":"beta"}"#).await;
        assert!(switch.contains("сервис инициатора недоступен"), "{switch}");
        assert_eq!(music.active_provider_id().as_deref(), Some("alpha"));
        assert!(music.state().playing);

        let shuffled = crate::tools::ASKED.scope(
            "поставь Jazz с перемешиванием".into(),
            tools.call("play_music", r#"{"query":"Jazz","source":"alpha"}"#),
        ).await;
        assert_eq!(shuffled, "Включил (Alpha Music): Jazz.");
        assert_eq!(music.state().cur["Shuffle"], true);

        let snap = music.snapshot(&host).await;
        assert_eq!(snap["source"], "alpha");
        assert_eq!(snap["source_name"], "Alpha Music");
        assert_eq!(snap["sources"].as_array().map(Vec::len), Some(2));

        assert_eq!(music.control(&host, "пауза").await.as_deref(), Some("Пауза."));
        assert!(music.state().paused);
        let before = music.state().cur["ID"].clone();
        let shuffled = tools.call("music_control", r#"{"command":"включи перемешивание"}"#).await;
        assert_eq!(shuffled, "Перемешал очередь со следующего трека.");
        assert!(music.state().paused);
        assert_eq!(music.state().cur["ID"], before);
        assert_eq!(music.state().cur["Shuffle"], true);
        let restored = crate::tools::ASKED.scope(
            "выключи перемешивание".into(),
            tools.call("music_control", r#"{"command":"включи перемешивание"}"#),
        ).await;
        assert_eq!(restored, "Вернул исходный порядок оставшихся треков.");
        assert_eq!(music.state().cur["ID"], before);
        assert_eq!(music.state().cur["Shuffle"], false);
        assert!(music.state().paused);

        let intent_res = music.play_intent(&host, "включи мои лайки в вк").await.unwrap();
        assert_eq!(intent_res, "Включил понравившиеся (Beta VK Music): Любимый трек.");
        assert_eq!(music.active_provider_id().as_deref(), Some("beta"));

        music.stop_all(&host).await;
        assert!(!music.state().active);
        assert_eq!(music.active_provider_id(), None);

        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn loads_official_yandex_music_lua_plugin() {
        let dir = std::env::temp_dir().join(format!(
            "jarvis-lua-ym-{}",
            crate::settings::rand_hex(6)
        ));
        let pdir = dir.join("plugins").join("yandex-music");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("plugin.json"),
            include_str!("testdata/yandex-music/plugin.json"),
        )
        .unwrap();
        std::fs::write(
            pdir.join("main.lua"),
            include_str!("testdata/yandex-music/main.lua"),
        )
        .unwrap();
        std::fs::write(
            dir.join("plugins.json"),
            serde_json::to_string(&serde_json::json!({
                "yandex-music": {
                    "enabled": true,
                    "official": true,
                    "source": crate::PLUGINS_REPO,
                    "installed_at": "2026-12-08T12:00:00Z"
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;

        let p = host
            .music_provider("yandex-music")
            .expect("yandex-music must register as music provider");
        let help = host
            .card_action("yandex-music", "token-help", Default::default())
            .await
            .unwrap();
        assert!(help["message"].as_str().unwrap().contains("oauth.yandex.ru"));

        let snap = p
            .runtime
            .request("music", json!({"op": "snapshot", "args": {}}), Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(snap["value"]["source"], "yandex-music");
        assert!(snap["value"]["next"].is_array());
        assert!(snap["value"]["history"].is_array());
        assert!(snap["value"]["liked_ids"].is_array());
        assert!(p.runtime.notify("volume", json!({"v": 0.42})).await.is_ok());

        let ym_src = include_str!("testdata/yandex-music/main.lua");
        assert!(
            ym_src.find("local function editorial(").unwrap()
                < ym_src.find("local function parse_album_item(").unwrap(),
            "editorial must be declared before parse_album_item in Lua chunk"
        );
        let need_tok = host.command("включи мою волну").await.unwrap();
        assert!(need_tok.contains("OAuth-токен"));

        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn yandex_music_before_accounts_keeps_single_login() {
        let dir = std::env::temp_dir().join(format!("jarvis-lua-ym-single-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins").join("yandex-music");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(pdir.join("plugin.json"), include_str!("testdata/yandex-music/plugin.json")).unwrap();
        std::fs::write(
            pdir.join("main.lua"),
            "return { music = function(r) if r.op == 'snapshot' then return { value = {} } end error('Неизвестное действие') end, command = function() end, panel_action = function() end }",
        )
        .unwrap();
        std::fs::write(
            dir.join("plugins.json"),
            json!({"yandex-music": {"enabled": true, "official": true, "source": crate::PLUGINS_REPO, "installed_at": "2026-12-22T10:00:00Z"}}).to_string(),
        )
        .unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        assert!(matches!(host.yandex_accounts(Duration::from_secs(1)).await, crate::plugins::YandexAccounts::Single));
        host.load().await;
        assert!(host.music_provider("yandex-music").is_some());
        assert!(matches!(host.yandex_accounts(Duration::from_secs(5)).await, crate::plugins::YandexAccounts::Single));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn yandex_music_multi_account_lua_plugin() {
        let dir = std::env::temp_dir().join(format!(
            "jarvis-lua-ym-multi-{}",
            crate::settings::rand_hex(6)
        ));
        let pdir = dir.join("plugins").join("yandex-music");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("plugin.json"),
            include_str!("testdata/yandex-music/plugin.json"),
        )
        .unwrap();
        std::fs::write(
            pdir.join("main.lua"),
            include_str!("testdata/yandex-music/main.lua"),
        )
        .unwrap();
        std::fs::write(
            dir.join("plugins.json"),
            serde_json::to_string(&serde_json::json!({
                "yandex-music": {
                    "enabled": true,
                    "official": true,
                    "source": crate::PLUGINS_REPO,
                    "installed_at": "2026-12-22T10:00:00Z"
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let _p = host
            .music_provider("yandex-music")
            .expect("yandex-music multi-account must register");

        // Add two accounts directly into plugin storage format (offline, no network calls needed).
        let store_dir = dir.join("plugins-data");
        std::fs::create_dir_all(&store_dir).unwrap();
        let store_path = store_dir.join("yandex-music.json");
        let seeded = json!({
            "accounts": [
                {
                    "id": "acc-anya",
                    "uid": "111",
                    "login": "anya_ya",
                    "display_name": "Анна",
                    "label": "Аня",
                    "aliases": ["Анечка", "Анна"],
                    "voiceprint_id": "vp-anya",
                    "token": "test-token-anya-1234567890"
                },
                {
                    "id": "acc-dima",
                    "uid": "222",
                    "login": "dima_ya",
                    "display_name": "Дмитрий",
                    "label": "Дима",
                    "aliases": ["Димон"],
                    "voiceprint_id": "vp-dima",
                    "token": "test-token-dima-0987654321"
                }
            ],
            "active_account_id": "acc-anya"
        });
        std::fs::write(&store_path, serde_json::to_string(&seeded).unwrap()).unwrap();
        host.stop_all().await;

        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let p = host.music_provider("yandex-music").unwrap();

        // 0. Пока плагин занят, отдаётся прошлый список; без ожидания он ещё неизвестен.
        use crate::plugins::YandexAccounts;
        assert!(matches!(host.last_yandex_accounts(), YandexAccounts::Busy));
        assert!(matches!(host.yandex_accounts(Duration::from_secs(5)).await, YandexAccounts::Known(l) if l["accounts"].as_array().unwrap().len() == 2));
        assert!(matches!(host.last_yandex_accounts(), YandexAccounts::Known(_)));

        // 1. accounts_list must never leak raw tokens.
        let list = p
            .runtime
            .request("music", json!({"op": "accounts_list", "args": {}}), Duration::from_secs(3))
            .await
            .unwrap();
        let list_str = serde_json::to_string(&list).unwrap();
        assert!(!list_str.contains("test-token-anya-1234567890"), "token leaked: {list_str}");
        assert!(!list_str.contains("test-token-dima-0987654321"), "token leaked: {list_str}");
        assert_eq!(list["value"]["accounts"].as_array().unwrap().len(), 2);
        assert_eq!(list["value"]["active_id"], "acc-anya");
        assert_eq!(list["value"]["default_account_id"], "acc-anya");

        // 2. Explicit voice switch changes active default account.
        let (sw, _) = host
            .command_outcome_detail_with_speaker("переключи аккаунт яндекс музыки на Диму", None, None)
            .await;
        let sw_text = match sw {
            crate::plugins::CommandOutcome::Handled(s) => s,
            other => panic!("expected Handled switch reply, got {other:?}"),
        };
        assert!(sw_text.contains("Дима"), "unexpected switch reply: {sw_text}");
        let list2 = p
            .runtime
            .request("music", json!({"op": "accounts_list", "args": {}}), Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(list2["value"]["default_account_id"], "acc-dima");

        // 3. Unknown explicit account reports configured account names.
        let (miss, _) = host
            .command_outcome_detail_with_speaker("переключи аккаунт яндекс музыки на Петю", None, None)
            .await;
        let miss_text = match miss {
            crate::plugins::CommandOutcome::Handled(s) => s,
            other => panic!("expected Handled missing-account reply, got {other:?}"),
        };
        assert!(
            miss_text.contains("Аня") && miss_text.contains("Дима"),
            "missing account reply should list known accounts: {miss_text}"
        );

        // 4. account_remove deletes the requested account and keeps the remaining one.
        let rm = p
            .runtime
            .request("music", json!({"op": "account_remove", "args": {"id": "acc-dima"}}), Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(rm["value"]["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(rm["value"]["default_account_id"], "acc-anya");

        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
