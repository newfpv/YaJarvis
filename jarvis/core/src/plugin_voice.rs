//! Сторонний Realtime-провайдер в плагине (#137). Ядро держит микрофон, плеер, журнал и
//! инструменты, плагин держит соединение с моделью (Qwen Realtime и т.п.).
//!
//! Ядро → плагин: `realtime.open`, `realtime.feed` (PCM 16 кГц, base64), `realtime.say`,
//! `realtime.close`. Плагин → ядро: `realtime.event` (речь, текст, голос, ошибки) и
//! `realtime.tool` (вызов инструмента Джарвиса, ответ — его результат).

use crate::{
    journal::Journal,
    plugins::{Host, Runtime},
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
    pub tools: Arc<Tools>,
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
    tools: Arc<Tools>,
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

    fn start(rt: &tokio::runtime::Handle, o: Open, readback: bool) -> Arc<PluginVoice> {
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
            dialog: Dialog::new(o.journal.clone(), &name, if o.model.is_empty() { &name } else { &o.model }),
            rt: rt.clone(),
            tools: o.tools.clone(),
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
        self.cancelled.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    fn fail(&self, stage: crate::voice_error::Stage, error: &str) {
        *self.last_failure.lock().unwrap() =
            Some(crate::voice_error::classify(&self.plugin, stage, error, None, false));
    }

    async fn run(self: Arc<Self>, o: Open, started: SyncSender<Result<(), String>>) {
        let options = match o.options {
            Ok(options) => options,
            Err(e) => {
                let _ = started.send(Err(e));
                return self.finish();
            }
        };
        let n = match o.host.realtime_provider(&self.plugin) {
            Ok(n) => n,
            Err(e) => {
                let _ = started.send(Err(e));
                return self.finish();
            }
        };
        *self.provider.lock().unwrap() = Some(n.clone());
        SESSIONS.lock().unwrap().insert(self.id.clone(), Arc::downgrade(&self));
        let (instructions, tools) = if self.readback {
            (o.instructions, Vec::new())
        } else {
            let (context, tools) = self.tools.prepare_except(Some(&self.plugin)).await;
            let mut instructions = if context.is_empty() { o.instructions } else { format!("{}\n{context}", o.instructions) };
            instructions.push_str(&crate::bio::speaker_note(o.speaker).await);
            (instructions, tools)
        };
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
        if let Err(e) = &res
            && !self.cancelled.load(Ordering::SeqCst)
        {
            self.fail(crate::voice_error::Stage::Connect, e);
        }
        let ok = res.is_ok();
        let _ = started.send(res);
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while ok && !self.cancelled.load(Ordering::SeqCst) {
            tokio::select! {
                _ = self.wake.notified() => continue,
                _ = tick.tick() => {}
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
                log::info!("{}: realtime.feed: {e}", self.plugin);
                self.fail(crate::voice_error::Stage::Stream, &e);
                break;
            }
        }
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
            log::info!("{plugin}: ошибка Realtime: {}", crate::plugins::clip(text, 240));
            s.fail(crate::voice_error::Stage::Stream, text);
            s.dialog.finish_turn(text);
        }
        "closed" => s.cancel(),
        _ => {}
    }
}

/// `realtime.tool {id, name, arguments}`: выполнить инструмент Джарвиса. Ответ: `{result}`.
pub async fn on_tool(plugin: &str, p: Value) -> Result<Value, String> {
    let s = session(plugin, &p).ok_or("Разговор уже закрыт")?;
    let name = p["name"].as_str().filter(|n| !n.is_empty()).ok_or("Нужно имя инструмента")?.to_string();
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
    if matches!(name.as_str(), "home_assistant" | "smart_home" | "smart_life" | "xiaomi_home") {
        let local = s.local_home.lock().await;
        if *local || s.cancelled.load(Ordering::SeqCst) {
            return Err("Команду уже приняла колонка".into());
        }
        s.dialog.note_tool_call();
    } else {
        s.dialog.note_tool_call();
    }
    s.dialog.working(1);
    let result = match s.tools.taken_by_speaker(&name, &arguments).await {
        Some(reply) => reply,
        None => match tokio::time::timeout(Duration::from_secs(limit), s.tools.call(&name, &arguments)).await {
            Ok(result) => result,
            Err(_) => {
                if name == "play_music" {
                    s.tools.cancel_loading_music().await;
                }
                "Инструмент не ответил вовремя".into()
            }
        },
    };
    s.dialog.working(-1);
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
