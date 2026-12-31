//! Сторонний Realtime-провайдер в плагине (#137). Ядро держит микрофон, плеер, журнал и
//! инструменты, плагин держит соединение с моделью (Qwen Realtime и т.п.).
//!
//! Ядро → плагин: `realtime.open`, `realtime.feed` (PCM 16 кГц, base64), `realtime.say`,
//! `realtime.close`. Плагин → ядро: `realtime.event` (речь, текст, голос, ошибки) и
//! `realtime.tool` (вызов инструмента Джарвиса, ответ — его результат).

use crate::{
    journal::Journal,
    plugins::{Host, Runtime, dialog_access::PromptAccess},
    session::{Dialog, Session, queue_mic, take_mic},
    tools::Tools,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};

/// Сколько звука микрофона (16 кГц) уходит плагину за такт 20 мс.
const FEED_MAX: usize = 3200;
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
pub const READY_TIMEOUT: Duration = Duration::from_secs(OPEN_TIMEOUT.as_secs() + 3);
/// Частота голоса модели, если плагин не сказал свою.
const DEFAULT_RATE: usize = 24_000;
/// Кусок голоса в одном событии: не больше 2 с на 48 кГц.
const MAX_AUDIO_B64: usize = 400 * 1024;

/// Имена движков ядра: плагин с таким id не может стать Realtime-провайдером.
pub const RESERVED: &[&str] = &["", "live", "openai", "gemini", "grok", "eleven_realtime", "elevenlabs", "chatgpt", "classic"];

static SESSIONS: LazyLock<Mutex<HashMap<String, Weak<PluginVoice>>>> = LazyLock::new(Mutex::default);

pub struct Open {
    pub host: Arc<Host>,
    pub plugin: String,
    pub tools: Option<Arc<Tools>>,
    pub plugin_started: bool,
    pub(crate) prompt_access: Option<PromptAccess>,
    pub journal: Arc<Journal>,
    pub instructions: String,
    pub voice: String,
    pub model: String,
    pub language: String,
    pub options: Result<Option<serde_json::Map<String, Value>>, String>,
    pub web_search: bool,
    pub speaker: Option<crate::bio::Speaker>,
}

mod feedback;
mod scope;

pub struct PluginVoice {
    readback: bool,
    local_home: tokio::sync::Mutex<bool>,
    feedback: Option<feedback::Feedback>,
    id: String,
    plugin: String,
    dialog: Dialog,
    rt: tokio::runtime::Handle,
    tools: Option<Arc<Tools>>,
    prompt_access: Option<PromptAccess>,
    prompt_tools: std::sync::OnceLock<Vec<String>>,
    pending: Mutex<Vec<i16>>,
    output: Mutex<scope::Output>,
    out_rx: Mutex<Option<Receiver<Vec<i16>>>>,
    rate: AtomicUsize,
    provider: Mutex<Option<Runtime>>,
    started: Mutex<Option<Receiver<Result<(), String>>>>,
    cancelled: AtomicBool,
    interrupted: AtomicBool,
    first_audio: AtomicBool,
    output_overflow: AtomicUsize,
    wake: tokio::sync::Notify,
    done: (Mutex<bool>, Condvar),
    last_failure: Mutex<Option<crate::voice_error::VoiceFailure>>,
}

fn new_id() -> String {
    format!("rt-{}", crate::settings::rand_hex(8))
}

impl PluginVoice {
    pub fn open(rt: &tokio::runtime::Handle, o: Open) -> Arc<PluginVoice> {
        Self::start(rt, o, false)
    }

    pub(crate) fn readback(rt: &tokio::runtime::Handle, o: Open) -> Arc<PluginVoice> {
        Self::start(rt, o, true)
    }

    fn start(rt: &tokio::runtime::Handle, mut o: Open, readback: bool) -> Arc<PluginVoice> {
        let (tx, rx) = sync_channel(400);
        let (stx, srx) = sync_channel(1);
        let (name, feedback) = {
            let g = o.host.inner.lock().unwrap();
            let m = g.plugins.get(&o.plugin).map(|p| &p.manifest);
            let name = m.map_or(&o.plugin, |m| &m.name).clone();
            let enabled = m.is_some_and(|m| m.permissions.iter().any(|s| s == "realtime.feedback.v1"));
            (name, enabled.then(feedback::Feedback::default))
        };
        let s = Arc::new(PluginVoice {
            readback,
            local_home: tokio::sync::Mutex::new(false),
            feedback,
            id: new_id(),
            plugin: o.plugin.clone(),
            dialog: Dialog::new(o.journal.clone(), &name, if o.model.is_empty() { &name } else { &o.model })
                .with_plugin_opening(o.plugin_started),
            rt: rt.clone(),
            tools: o.tools.clone(),
            prompt_access: o.prompt_access.take(),
            prompt_tools: Default::default(),
            pending: Mutex::default(),
            output: Mutex::new(scope::Output::new(tx)),
            out_rx: Mutex::new(Some(rx)),
            rate: AtomicUsize::new(DEFAULT_RATE),
            provider: Mutex::default(),
            started: Mutex::new(Some(srx)),
            cancelled: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            first_audio: AtomicBool::new(false),
            output_overflow: AtomicUsize::new(0),
            wake: tokio::sync::Notify::new(),
            done: (Mutex::new(false), Condvar::new()),
            last_failure: Mutex::new(None),
        });
        let me = s.clone();
        rt.spawn(async move { me.run(o, stx).await });
        s
    }

    fn cancel(&self) {
        if let Some(access) = &self.prompt_access { access.close(); }
        self.cancelled.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    fn fail(&self, stage: crate::voice_error::Stage, error: &str) -> String {
        let mut failure = crate::voice_error::classify(&self.plugin, stage, error, None, false);
        let message = crate::plugins::dialog_access::provider_message(self.prompt_access.as_ref(), &mut failure, error);
        *self.last_failure.lock().unwrap() = Some(failure);
        message
    }

    async fn run(self: Arc<Self>, o: Open, started: SyncSender<Result<(), String>>) {
        let options = match o.options {
            Ok(options) => options,
            Err(e) => {
                let _ = started.send(Err(e));
                return self.finish();
            }
        };
        let revoked = || self.prompt_access.as_ref().is_some_and(PromptAccess::revoked);
        if revoked() {
            let _ = started.send(Err("Плагину запрещено задавать инструкции".into()));
            return self.finish();
        }
        let n = match o.host.realtime_provider(&self.plugin) {
            Ok(n) => n,
            Err(e) => {
                let _ = started.send(Err(e));
                return self.finish();
            }
        };
        *self.provider.lock().unwrap() = Some(n.clone());
        let (instructions, tools) = if self.readback {
            (o.instructions, Vec::new())
        } else {
            let (context, tools) = match &self.tools {
                Some(tools) => tools.prepare_except(Some(&self.plugin)).await,
                None => (String::new(), Vec::new()),
            };
            let mut instructions = if context.is_empty() { o.instructions } else { format!("{}\n{context}", o.instructions) };
            instructions.push_str(&crate::bio::speaker_note(o.speaker, true).await);
            (instructions, tools)
        };
        if revoked() || self.cancelled.load(Ordering::SeqCst) {
            let _ = started.send(Err("разговор отменён".into()));
            return self.finish();
        }
        if self.prompt_access.is_some() {
            let _ = self.prompt_tools.set(tools.iter().filter_map(|d| d["name"].as_str().map(str::to_owned)).collect());
        }
        SESSIONS.lock().unwrap().insert(self.id.clone(), Arc::downgrade(&self));
        let mut params = json!({
            "id": self.id,
            "instructions": instructions,
            "voice": o.voice,
            "model": o.model,
            "language": o.language,
            "input_rate": 16000,
            "tools": tools,
        });
        if let Some(options) = options {
            params["profile"] = json!({"options":options,"web_search":o.web_search && !self.readback});
        }
        if self.readback {
            params["purpose"] = json!("readback");
        } else if self.feedback.is_some() {
            params["extensions"] = json!(["input.v1", "output.v1", "cut.v2", "turn.v1", "fragments.v1"]);
        }
        let open = n.request("realtime.open", params, OPEN_TIMEOUT);
        let res = tokio::select! {
            r = open => r,
            _ = self.wake.notified() => Err("разговор отменён".into()),
        };
        let res = if revoked() { Err("разговор отменён".into()) } else { res };
        let res = res.map(|reply| {
            if self.feedback.is_some() && reply["transcript"] == "fragments" {
                self.dialog.mark_fragments();
            }
            if let Some(rate) = reply["rate"].as_u64().filter(|r| (8000..=48000).contains(r)) {
                self.rate.store(rate as usize, Ordering::Relaxed);
            }
            if let Some(model) = reply["model"].as_str().filter(|m| !m.is_empty()) {
                self.dialog.set_model(model);
            }
        });
        let res = res.map_err(|e| {
            if self.cancelled.load(Ordering::SeqCst) { "разговор отменён".into() }
            else { self.fail(crate::voice_error::Stage::Connect, &e) }
        });
        let ok = res.is_ok();
        let _ = started.send(res);
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while ok && !self.cancelled.load(Ordering::SeqCst) {
            tokio::select! {
                _ = self.wake.notified() => continue,
                _ = tick.tick() => {}
            }
            if revoked() || self.cancelled.load(Ordering::SeqCst) {
                break;
            }
            let pcm = take_mic(&mut self.pending.lock().unwrap(), FEED_MAX);
            if pcm.is_empty() {
                continue;
            }
            self.dialog.sent_audio(&pcm);
            let bytes: Vec<u8> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
            let mut feed = json!({"id": self.id, "pcm": B64.encode(bytes)});
            if let Some(f) = &self.feedback { f.attach(&mut feed); }
            if let Err(e) = n.request("realtime.feed", feed, Duration::from_secs(3)).await {
                let e = self.fail(crate::voice_error::Stage::Stream, &e);
                log::info!("{}: realtime.feed: {e}", self.plugin);
                break;
            }
        }
        if let Some(access) = &self.prompt_access { access.close(); }
        self.output.lock().unwrap().tx.take();
        SESSIONS.lock().unwrap().remove(&self.id);
        let mut closing = json!({"id": self.id});
        if let Some(f) = &self.feedback {
            f.output("stopped");
            f.attach(&mut closing);
        }
        let _ = n.request("realtime.close", closing, Duration::from_secs(1)).await;
        let lost = self.output_overflow.load(Ordering::Relaxed);
        if lost > 0 {
            log::warn!("{}: очередь голоса переполнилась, пропущено кадров — {lost}", self.plugin);
        }
        self.finish();
    }

    fn finish(&self) {
        self.output.lock().unwrap().tx.take();
        *self.done.0.lock().unwrap() = true;
        self.done.1.notify_all();
    }

    fn audio(&self, b64: &str, generation: Option<u64>) {
        if b64.len() > MAX_AUDIO_B64 {
            return log::info!("{}: слишком большой кусок голоса", self.plugin);
        }
        let Ok(data) = B64.decode(b64) else { return };
        if data.len() % 2 != 0 || data.is_empty() {
            return;
        }
        if generation.is_some() && data.len() > 4 * self.rate() { return; }
        let pcm = data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        let mut output = self.output.lock().unwrap();
        if !output.admit(generation) { return; }
        let Some(tx) = &output.tx else { return };
        match tx.try_send(pcm) {
            Ok(()) => {
                if generation.is_some() { output.queued += 1; }
                drop(output);
                if !self.first_audio.swap(true, Ordering::AcqRel) { self.dialog.heard_voice(); }
                self.playback("queued");
            }
            Err(std::sync::mpsc::TrySendError::Full(_)) => {
                self.output_overflow.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {}
        }
    }
}

fn session(plugin: &str, params: &Value) -> Option<Arc<PluginVoice>> {
    let id = params["id"].as_str()?;
    let s = SESSIONS.lock().unwrap().get(id).and_then(Weak::upgrade)?;
    // Плагин видит только свои разговоры.
    (s.plugin == plugin && !s.cancelled.load(Ordering::SeqCst)).then_some(s)
}

/// `realtime.event {id, kind, value, final}` от плагина.
pub fn on_event(plugin: &str, p: Value) {
    let Some(s) = session(plugin, &p) else { return };
    let kind = p["kind"].as_str().unwrap_or("");
    if s.readback && !matches!(kind, "audio" | "error" | "closed") {
        return;
    }
    let text = p["value"].as_str().unwrap_or("");
    match kind {
        "speech_started" => {
            s.dialog.confirmed_speech(Instant::now());
            if s.first_audio.load(Ordering::Acquire) && !s.output.lock().unwrap().labelled() {
                s.interrupted.store(true, Ordering::Release);
            }
        }
        "user" => {
            if p["final"].as_bool() == Some(true) {
                s.dialog.on_streamed_user_final(text);
            } else {
                s.dialog.on_user(text);
            }
        }
        "bot" => s.dialog.on_bot(text),
        "audio" => s.audio(text, None),
        "audio_part" if s.feedback.is_some() => {
            if let (Some(seq @ 1..), Some(data)) = (p["value"]["seq"].as_u64(), p["value"]["pcm"].as_str()) {
                s.audio(data, Some(seq));
            }
        }
        "turn_begin" | "user_part" | "bot_part" if s.feedback.is_some() => {
            s.dialog.addressed(kind, &p["value"]);
        }
        "utterance" if s.feedback.is_some() => {
            if s.dialog.addressed_onset(p["value"]["turn"].as_u64())
                && let Some(seq) = p["value"]["seq"].as_u64() {
                s.output.lock().unwrap().cancel(seq);
            }
        }
        "cancel_output" if s.feedback.is_some() => {
            if let Some(seq) = p["value"].as_u64() { s.output.lock().unwrap().cancel(seq); }
        }
        "heard" => s.dialog.heard_voice(),
        "model" => s.dialog.set_model(text),
        "working" => {
            let delta = p["value"].as_i64().unwrap_or(0) as i32;
            if delta > 0 {
                s.dialog.note_tool_call();
            }
            s.dialog.working(delta);
        }
        "error" => {
            let message = s.fail(crate::voice_error::Stage::Stream, text);
            log::info!("{plugin}: ошибка Realtime: {}", crate::plugins::clip(&message, 240));
            s.dialog.finish_turn(&message);
        }
        "closed" => s.cancel(),
        _ => {}
    }
}

/// `realtime.tool {id, name, arguments}`: выполнить инструмент Джарвиса. Ответ: `{result}`.
pub async fn on_tool(plugin: &str, p: Value) -> Result<Value, String> {
    let s = session(plugin, &p).ok_or("Разговор уже закрыт")?;
    let tools = s.tools.as_ref().ok_or("Инструменты недоступны в этом разговоре")?;
    let name = p["name"].as_str().filter(|n| !n.is_empty()).ok_or("Нужно имя инструмента")?.to_string();
    if let Some(access) = &s.prompt_access
        && (!access.options().tools || access.revoked() || !s.prompt_tools.get().is_some_and(|names| names.contains(&name)))
    {
        return Err("Инструмент недоступен в этом разговоре".into());
    }
    let arguments = match &p["arguments"] {
        Value::String(raw) => raw.clone(),
        Value::Null => "{}".into(),
        other => other.to_string(),
    };
    let limit = match name.as_str() {
        "play_music" => 35,
        "ask_gemini_agent" => 100,
        _ => 15,
    };
    if s.readback {
        return Err("Для чтения готового текста инструменты недоступны".into());
    }
    if !s.dialog.can_delegate() && !s.dialog.wait_for_plugin_reply(s.dialog.user_turn_snapshot().has_recent_input).await {
        return Ok(json!({"result": "Человек ещё не ответил. Ничего не выполняй до его ответа."}));
    }
    if s.cancelled.load(Ordering::SeqCst) || s.prompt_access.as_ref().is_some_and(PromptAccess::revoked) {
        return Err("Разговор уже закрыт".into());
    }
    if matches!(name.as_str(), "home_assistant" | "smart_home" | "smart_life" | "xiaomi_home") {
        let local = s.local_home.lock().await;
        if *local || s.cancelled.load(Ordering::SeqCst) {
            return Err("Команду уже приняла колонка".into());
        }
        s.dialog.note_tool_call();
    } else {
        s.dialog.note_tool_call();
    }
    struct Working<'a>(&'a Dialog);
    impl Drop for Working<'_> {
        fn drop(&mut self) { self.0.working(-1); }
    }
    s.dialog.working(1);
    let _working = Working(&s.dialog);
    let result = match tools.taken_by_speaker(&name, &arguments).await {
        Some(reply) => reply,
        None => match s.dialog.deferred.native(tokio::time::timeout(Duration::from_secs(limit), tools.call_except(&name, &arguments, Some(plugin)))).await {
            Ok(result) => result,
            Err(_) => {
                if name == "play_music" {
                    tools.cancel_loading_music().await;
                }
                "Инструмент не ответил вовремя".into()
            }
        },
    };
    if s.cancelled.load(Ordering::Acquire) || s.dialog.stop_requested() || s.prompt_access.as_ref().is_some_and(PromptAccess::revoked) {
        return Err("Разговор закрыт".into());
    }
    log::info!("{plugin}: вызов инструмента завершён");
    Ok(json!({"result": result}))
}

impl Session for PluginVoice {
    fn local_home(&self) -> Option<&tokio::sync::Mutex<bool>> { Some(&self.local_home) }
    fn retry_silent_say(&self) -> bool { false }
    fn input_state(&self, active: bool, muted: bool, gated: bool) {
        if let Some(f) = &self.feedback { f.input(active, muted, gated); }
    }
    fn playback(&self, event: &'static str) {
        if let Some(f) = &self.feedback { f.output(event); }
    }
    fn wants_playback(&self) -> bool { self.feedback.is_some() }
    fn speech_onset(&self) {
        if let Some(f) = &self.feedback {
            f.edge("double_talk");
        }
        // Ответ с номерами отменяет сам провайдер: он знает, к какой реплике относится звук.
        if self.output.lock().unwrap().labelled() { return; }
        if self.first_audio.load(Ordering::Acquire) {
            self.interrupted.store(true, Ordering::Release);
            if let Some(n) = self.provider.lock().unwrap().clone() {
                let p = json!({"id": self.id});
                self.rt.spawn(async move {
                    let _ = n.request("realtime.interrupt", p, Duration::from_millis(500)).await;
                });
            }
        }
    }
    fn wake_interrupt(&self) {
        let mut output = self.output.lock().unwrap();
        if output.cancel_current() {
            self.dialog.mute_for_wake();
        } else {
            self.dialog.mute();
        }
    }
    fn addressed_audio(&self) -> bool {
        self.feedback.is_some() && self.output.lock().unwrap().addressed()
    }
    fn cut_output(&self, out: &Receiver<Vec<i16>>, frame: &mut Result<Vec<i16>, std::sync::mpsc::RecvTimeoutError>) -> bool {
        self.feedback.is_some() && self.output.lock().unwrap().consume(out, frame)
    }
    fn interrupted(&self) -> bool {
        self.interrupted.swap(false, Ordering::AcqRel) && !self.output.lock().unwrap().labelled()
    }
    fn feed(&self, pcm: &[i16]) {
        if self.readback { return; }
        if self.prompt_access.as_ref().is_some_and(PromptAccess::revoked) {
            self.pending.lock().unwrap().clear();
            return;
        }
        queue_mic(&mut self.pending.lock().unwrap(), pcm);
    }
    fn take_audio(&self) -> Option<Receiver<Vec<i16>>> {
        self.out_rx.lock().unwrap().take()
    }
    fn rate(&self) -> usize {
        self.rate.load(Ordering::Relaxed)
    }
    fn ready(&self, timeout: Duration) -> Result<(), String> {
        let Some(rx) = self.started.lock().unwrap().take() else { return Ok(()) };
        rx.recv_timeout(timeout).unwrap_or_else(|_| Err("Realtime-плагин не ответил вовремя".into()))
    }
    fn say(&self, text: &str) -> Result<(), String> {
        if self.prompt_access.is_some() {
            return Err("Команды недоступны в разговоре плагина с инструкциями".into());
        }
        let n = self.provider.lock().unwrap().clone().ok_or("Realtime-плагин не готов")?;
        let p = json!({"id": self.id, "text": text});
        self.rt.block_on(async move { n.request("realtime.say", p, Duration::from_secs(20)).await }).map(|_| ())
    }
    fn close(&self) {
        self.cancel();
        let g = self.done.0.lock().unwrap();
        let _ = self.done.1.wait_timeout_while(g, Duration::from_secs(3), |d| !*d);
    }
    fn dialog(&self) -> &Dialog {
        &self.dialog
    }
    fn last_failure(&self) -> Option<crate::voice_error::VoiceFailure> {
        self.last_failure.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn opening_session_accepts_audio_but_never_tools() {
    let dir = std::env::temp_dir().join(format!("jarvis-realtime-{}", new_id()));
    let s = PluginVoice::open(&tokio::runtime::Handle::current(), Open {
        host: Host::new(dir.clone(), crate::plugins::Hooks::default()),
        plugin: "voice".into(), tools: None, plugin_started: false, prompt_access: None,
        journal: Arc::new(Journal::default()), instructions: String::new(),
        voice: String::new(), model: String::new(), language: "ru".into(), options: Ok(None), web_search: false, speaker: None,
    });
    SESSIONS.lock().unwrap().insert(s.id.clone(), Arc::downgrade(&s));
    let audio = s.take_audio().unwrap();
    on_event("voice", json!({"id":s.id, "kind":"audio", "value":B64.encode([1u8, 0, 2, 0])}));
    assert_eq!(audio.try_recv().unwrap(), [1, 2]);
    let call = json!({"id":s.id, "name":"play_music", "arguments":{}});
    assert_eq!(on_tool("voice", call).await.unwrap_err(), "Инструменты недоступны в этом разговоре");
    on_event("voice", json!({"id":s.id, "kind":"error", "value":"stream interrupted"}));
    assert!(s.last_failure().is_some());
    SESSIONS.lock().unwrap().remove(&s.id);
    s.cancel();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn revoked_prompt_does_not_open_a_realtime_provider() {
    let dir = std::env::temp_dir().join(format!("jarvis-realtime-{}", new_id()));
    let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
    let s = PluginVoice::open(&tokio::runtime::Handle::current(), Open {
        prompt_access: Some(PromptAccess::new(&host, "talker", Default::default())),
        host, plugin: "voice".into(), tools: None, plugin_started: true,
        journal: Arc::new(Journal::default()), instructions: "Отвечай кратко".into(),
        voice: String::new(), model: String::new(), language: "ru".into(), options: Ok(None), web_search: false, speaker: None,
    });
    s.feed(&[1; 320]);
    assert!(s.pending.lock().unwrap().is_empty());
    assert!(s.say("команда").is_err());
    let wait = s.clone();
    let result = tokio::task::spawn_blocking(move || wait.ready(Duration::from_secs(3))).await.unwrap();
    assert_eq!(result.unwrap_err(), "Плагину запрещено задавать инструкции");
    assert!(s.provider.lock().unwrap().is_none());
    assert!(!SESSIONS.lock().unwrap().contains_key(&s.id));
    let message = s.fail(crate::voice_error::Stage::Connect, "bad instructions: test-private-prompt");
    assert!(!message.contains("test-private-prompt"));
    assert!(!s.last_failure().unwrap().log_line().contains("test-private-prompt"));
    let _ = std::fs::remove_dir_all(dir);
}
