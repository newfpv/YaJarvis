//! ChatGPT по подписке: голос (GPT-Live) и «мозг» (Codex) живут в плагине chatgpt, ядро — мост:
//! звук микрофона уходит плагину (voice.feed), голос и расшифровки приходят событиями voice.event.

pub(crate) mod home;

use crate::{
    journal::Journal,
    plugins::{BoxFut, Host, Runtime, dialog_access::PromptAccess},
    session::{Dialog, Session, queue_mic, take_mic},
    settings::{BACKEND_MODELS, Profile},
    tools::Tools,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use jarvis_chatgpt::CHATGPT_VOICES as VOICES;
// Если нет response.done, через минуту разговор продлевают только текст и звук.
const DOT_RESPONSE_WAIT: Duration = Duration::from_secs(60);
const LIVE_MODEL: &str = "GPT-Live по подписке";

/// Пауза перед следующим голосовым звонком после HTTP 429.
pub static LIMITED_UNTIL: AtomicI64 = AtomicI64::new(0);
/// Сколько звука микрофона (16 кГц) уходит плагину за такт 20 мс.
const FEED_MAX: usize = 3200;
/// Пределы усиления тихого микрофона. Выше 10 шум комнаты перерастает порог тишины в MicClock,
/// и очередь после подключения не догоняется. Во время ответа меньше, чтобы не поднять остаток эха.
const MIC_GAIN_MAX: f32 = 10.0;
const MIC_GAIN_OVER_REPLY: f32 = 3.0;
fn unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn voice_limit() -> Option<String> {
    // Eligibility and cooldown now belong to individual saved accounts.
    None
}

fn clip_error(text:&str)->String{text.chars().take(240).collect()}
async fn await_open(future:impl std::future::Future<Output=Result<Value,String>>,closed:&tokio::sync::Notify)->Result<(),String>{
    tokio::pin!(future);
    tokio::select!{
        biased;
        result=&mut future=>result.map(|_|()),
        _=closed.notified()=>tokio::time::timeout(Duration::from_millis(100),&mut future).await.unwrap_or_else(|_|Err("разговор отменён".into())).map(|_|()),
    }
}

pub fn voice(v: &str) -> Option<String> {
    let v = v.trim().to_ascii_lowercase();
    if v.is_empty() { return Some("cove".into()); }
    VOICES.contains(&v.as_str()).then_some(v)
}

pub fn new_id() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    let h = hex::encode(b);
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// Вход в ChatGPT есть: refresh и account.
pub fn signed_in(v: &Value) -> bool {
    ["refresh", "account"].iter().all(|k| v.get(k).and_then(Value::as_str).is_some_and(|s| !s.is_empty()))
}

pub struct BrainReply {
    pub text: String,
    pub close_dialog: bool,
}

pub enum Brain {
    Subscription(Arc<dyn Fn(String) -> BoxFut<Result<BrainReply, String>> + Send + Sync>),
    Plugin { host: Arc<Host>, id: String, turn: AtomicUsize, home: Option<home::LiveHome> },
}

impl Brain {
    pub fn plugin(host: Arc<Host>, id: &str) -> Self {
        Self::Plugin { host, id: id.to_owned(), turn: AtomicUsize::new(0), home: None }
    }

    pub(crate) fn plugin_with_home(host: Arc<Host>, id: &str, tools: Arc<Tools>) -> Self {
        let mut brain = Self::plugin(host, id);
        if let Self::Plugin { home, .. } = &mut brain {
            *home = Some(home::LiveHome::new(tools));
        }
        brain
    }

    /// Плагин ведёт собственный диалог. Не передаём историю колонки, настройки
    /// модели подписки или инструменты дома. Сбой не переключает обработчик.
    pub(crate) async fn answer(
        &self,
        task: &str,
        with_history: impl FnOnce(&str) -> String,
    ) -> Result<BrainReply, String> {
        let (host, id, turn) = match self {
            Self::Subscription(ask) => return ask(with_history(task)).await,
            Self::Plugin { host, id, turn, .. } => (host, id, turn),
        };
        let current = turn.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let error = "Нет ответа от выбранного помощника. Проверьте подключение.";
        // Лимит каждого отдельного вызова плагина не меняется.
        let query = live_plugin_reply(host, id, task, || turn.load(Ordering::Acquire) == current);
        let answer = match tokio::time::timeout(Duration::from_secs(183), query).await {
            Ok(Ok(reply)) => reply,
            Err(_) => "Помощник не успел ответить.".to_owned(),
            // Не произносим технические ошибки плагина.
            _ => error.to_owned(),
        };
        // Перебивание с новой задачей делает прежний голосовой ответ неактуальным.
        let text = if turn.load(Ordering::Acquire) == current { answer } else { String::new() };
        Ok(BrainReply { text, close_dialog: false })
    }
}

/// Только ответ с явным pending_id разрешает опрос. Исходная команда
/// отправляется один раз, даже при потере соединения или смене запроса.
async fn live_plugin_reply(host: &Host, id: &str, task: &str, current: impl Fn() -> bool) -> Result<String, ()> {
    // 24 вызова по 7,5 с у плагина с длинным опросом. Быстрый плагин
    // тоже не сможет зациклиться до внешнего таймаута.
    const ATTEMPTS: usize = 24;
    let mut request = json!({
        "messages":[{"role":"system","content":"Ответь кратко для озвучивания."},
                    {"role":"user","content":task}],
        "tools":[], "live_poll":true
    });
    let mut ticket = String::new();
    for round in 1..=ATTEMPTS {
        if !current() { return Ok(String::new()); }
        let out = host.plugin_chat(id, request, None).await.map_err(|_| ())?;
        if !current() { return Ok(String::new()); }
        if out.get("tool_calls").is_some_and(|calls| !calls.is_null() && !calls.as_array().is_some_and(Vec::is_empty)) {
            return Err(());
        }
        let answer = out.as_str().or_else(|| out["text"].as_str()).ok_or(())?.trim();
        if answer.is_empty() || answer.len() > 32 * 1024 { return Err(()); }
        let Some(pending) = out.get("pending_id").filter(|v| !v.is_null()) else { return Ok(answer.to_owned()); };
        let next = pending.as_str().ok_or(())?;
        if !(16..=80).contains(&next.len())
            || !next.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            || (!ticket.is_empty() && next != ticket)
        {
            return Err(());
        }
        if round == ATTEMPTS { return Ok(answer.to_owned()); }
        if ticket.is_empty() { ticket.push_str(next); }
        request = json!({"live_poll":true,"poll_id":ticket});
    }
    Err(())
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Weak<ChatGptSession>>>> = LazyLock::new(Mutex::default);

pub struct ChatGptSession {
    id: String,
    dialog: Dialog,
    journal: Arc<Journal>,
    memory: Option<Arc<crate::memory::Memory>>,
    rt: tokio::runtime::Handle,
    brain: Option<Brain>,
    timers: Option<Arc<crate::timers::Timers>>,
    prompt_access: Option<PromptAccess>,
    pending: Mutex<Vec<i16>>,
    overflow_samples: AtomicUsize,
    output_overflow: AtomicUsize,
    output: Mutex<ReplyAudio>,
    out_rx: Mutex<Option<Receiver<Vec<i16>>>>,
    provider: Mutex<Option<Runtime>>,
    started: Mutex<Option<Receiver<Result<(), String>>>>,
    cancelled: AtomicBool,
    wake: tokio::sync::Notify,
    done: (Mutex<bool>, Condvar),
    created:Instant,
    first_audio:AtomicBool,
    /// Тайминги текущей реплики: конец фразы хозяина, первый текст ответа, был ли уже голос.
    turn:Mutex<TurnTiming>,
    last_input: Mutex<Option<Instant>>,
    mic_level: Mutex<crate::cloud_voice::MicLevel>,
    proxy: Option<Arc<crate::vpn::Proxy>>,
    last_failure: Mutex<Option<crate::voice_error::VoiceFailure>>,
}

pub fn valid_dot_id(id: &str) -> bool {
    let segment = |s: &str| (1..=128).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    id.split_once('~').map_or_else(|| segment(id), |(account, dot)| segment(account) && segment(dot))
}

pub struct Open {
    pub plugin_started: bool,
    pub dot_id: String,
    pub provider_managed: bool,
    /// Кто говорит. Только для GPT-Live: Dot своих инструкций не принимает.
    pub speaker: Option<crate::bio::Speaker>,
    pub host: Arc<Host>,
    pub voice: String,
    pub thread: Value,
    pub instructions: String,
    pub brain: Option<Brain>,
    pub timers: Option<Arc<crate::timers::Timers>>,
    pub journal: Arc<Journal>,
    pub memory: Option<Arc<crate::memory::Memory>>,
    pub proxy: Option<Arc<crate::vpn::Proxy>>,
}

/// Один источник истории для голосового звонка и задач бэкенда.
/// У гостя оставляем отключённую память: None в with_history означает общий журнал.
pub(super) fn voice_memory(
    tools: &Tools, s: &crate::settings::Settings, profile_id: &str,
) -> (Option<Arc<crate::memory::Memory>>, Value) {
    let memory = tools.dialog_memory(s, profile_id);
    // При null плагин использует одноразовый идентификатор звонка.
    let thread = memory.as_ref().filter(|m| m.enabled()).map(|m| m.thread());
    (memory, thread.into())
}

// Single deadline for voice.open (gathering, signaling, ICE/DTLS and any retry).
// The caller must receive the provider's classified failure before its own cutoff.
const OPEN_TIMEOUT: Duration = Duration::from_secs(42);
pub const READY_TIMEOUT: Duration = Duration::from_secs(OPEN_TIMEOUT.as_secs() + 3);

impl ChatGptSession {
    pub fn open(rt: &tokio::runtime::Handle, o: Open) -> Arc<ChatGptSession> {
        Self::open_inner(rt, o, None)
    }

    /// Разговор плагина всегда получает отдельную историю. Делегирование
    /// доступно только с явным разрешением на инструменты в этой сессии.
    pub fn open_with_prompt(
        rt: &tokio::runtime::Handle, host: Arc<Host>, access: PromptAccess, voice: String,
        instructions: String, brain: Option<Brain>, proxy: Arc<crate::vpn::Proxy>,
    ) -> Arc<ChatGptSession> {
        let brain = brain.filter(|_| access.options().tools);
        Self::open_inner(rt, Open {
            plugin_started: true, dot_id: String::new(), provider_managed: false, speaker: None, host, voice,
            thread: Value::Null, instructions, brain, timers: None, journal: Arc::new(Journal::default()),
            memory: None, proxy: Some(proxy),
        }, Some(access))
    }

    fn open_inner(rt: &tokio::runtime::Handle, o: Open, prompt_access: Option<PromptAccess>) -> Arc<ChatGptSession> {
        let (tx, rx) = sync_channel(400);
        let (stx, srx) = sync_channel(1);
        let s = Arc::new(ChatGptSession {
            id: new_id(),
            dialog: if o.dot_id.is_empty() {
                Dialog::new(o.journal.clone(), "GPT-Live (subscription)", LIVE_MODEL)
            } else {
                let mut dialog = Dialog::new(o.journal.clone(), "ChatGPT Dot", "ChatGPT Dot");
                dialog.provider_managed = o.provider_managed;
                dialog
            }.with_plugin_opening(o.plugin_started),
            journal: o.journal,
            memory: o.memory,
            rt: rt.clone(),
            brain: o.brain,
            timers: o.timers,
            prompt_access,
            pending: Mutex::default(),
            overflow_samples: AtomicUsize::default(),
            output_overflow: AtomicUsize::default(),
            output: Mutex::new(ReplyAudio { tx: Some(tx), ..Default::default() }),
            out_rx: Mutex::new(Some(rx)),
            provider: Mutex::default(),
            started: Mutex::new(Some(srx)),
            cancelled: AtomicBool::new(false),
            wake: tokio::sync::Notify::new(),
            done: (Mutex::new(false), Condvar::new()),
            created:Instant::now(),first_audio:AtomicBool::new(false),turn:Mutex::default(),last_input:Mutex::default(),
            mic_level: Mutex::default(),
            proxy: o.proxy,
            last_failure: Mutex::new(None),
        });
        let me = s.clone();
        rt.spawn(async move { me.run(o.host, o.voice, o.thread, o.dot_id, o.instructions, o.speaker, stx).await });
        s
    }

    fn prompt_revoked(&self) -> bool {
        self.prompt_access.as_ref().is_some_and(|access| self.cancelled.load(Ordering::SeqCst) || access.revoked())
    }

    fn fail(&self, stage: crate::voice_error::Stage, error: &str) -> String {
        let vpn_blocked = self.proxy.as_ref().is_some_and(|p| matches!(p.route("chatgpt"), crate::vpn::Route::Blocked(_)));
        let mut failure = crate::voice_error::classify("chatgpt", stage, error, None, vpn_blocked);
        let message = crate::plugins::dialog_access::provider_message(self.prompt_access.as_ref(), &mut failure, error);
        *self.last_failure.lock().unwrap() = Some(failure);
        message
    }

    // Пока устанавливалось соединение, владелец мог отозвать разрешение или обновить плагин.
    fn next_mic_frame(&self) -> Option<Vec<i16>> {
        if self.cancelled.load(Ordering::SeqCst) || self.prompt_revoked() { return None; }
        Some(take_mic(&mut self.pending.lock().unwrap(), FEED_MAX))
    }

    fn cancel(&self) {
        if let Some(access) = &self.prompt_access { access.close(); }
        self.cancelled.store(true, Ordering::SeqCst);
        // Не запрашивать следующий статус после закрытия голосовой сессии.
        if let Some(Brain::Plugin { turn, home, .. }) = &self.brain {
            if let Some(home) = home { home.close(); }
            turn.fetch_add(1, Ordering::AcqRel);
        }
        self.wake.notify_one();
    }

    async fn run(self: Arc<Self>, host: Arc<Host>, voice: String, thread: Value, dot_id: String, mut instructions: String, speaker: Option<crate::bio::Speaker>, started: SyncSender<Result<(), String>>) {
        if self.prompt_revoked() {
            let _ = started.send(Err("Разрешение на разговор отозвано".into()));
            return self.finish();
        }
        let n = match host.provider("chatgpt") {
            Ok(n) => n,
            Err(e) => {
                let _ = started.send(Err(e));
                return self.finish();
            }
        };
        drop(host);
        *self.provider.lock().unwrap() = Some(n.clone());
        SESSIONS.lock().unwrap().insert(self.id.clone(), Arc::downgrade(&self));
        let t0 = Instant::now();
        let open = async {
            if dot_id.is_empty() {
                instructions.push_str(&crate::bio::speaker_note(speaker, true).await);
            }
            if self.prompt_revoked() { return Err("Разрешение на разговор отозвано".into()); }
            let left = OPEN_TIMEOUT.saturating_sub(t0.elapsed()).max(Duration::from_secs(1));
            let response = if dot_id.is_empty() {
                let mut params = json!({"id": self.id, "profile": {"voice": voice, "thread": thread}, "instructions": instructions});
                if matches!(self.brain.as_ref(), Some(Brain::Plugin { .. })) {
                    params["plugin_wait"] = json!(true);
                }
                n.request("voice.open", params, left).await?
            } else {
                // Older plugins must reject the new method instead of calling GPT-Live.
                if !valid_dot_id(&dot_id) { return Err("Неверный ID Dot".into()); }
                n.request("voice.dot.open", json!({"id": self.id, "profile": {"dot_id": dot_id}}), left).await?
            };
            if self.prompt_access.is_none() && let Some(model) = response["requested_model"].as_str() {
                log::info!("ChatGPT: запрошена модель {model} (фактическую подтверждает событие сессии)");
            }
            Ok(response)
        };
        // `closed` may arrive immediately before the actual connection error.
        let mut res = await_open(open,&self.wake).await;
        if self.prompt_revoked() {
            self.cancel();
            res = Err("Разрешение на разговор отозвано".into());
        }
        if let Err(ref err) = res && !self.cancelled.load(Ordering::SeqCst) {
            res = Err(self.fail(crate::voice_error::Stage::Connect, err));
        }
        let ok = res.is_ok();
        if ok {
            let queued_samples = self.pending.lock().unwrap().len();
            log::info!(
                "ChatGPT: разговор готов за {:.2} с, в очереди микрофона {:.2} с",
                self.created.elapsed().as_secs_f64(),
                queued_samples as f64 / 16000.0
            );
            let warm = n.clone();
            tokio::spawn(async move {
                let _ = warm.request("voice.warm", Value::Null, Duration::from_secs(5)).await;
            });
        }
        let _ = started.send(res);
        if ok {
            for _ in 0..24 {
                let Some(pcm) = self.next_mic_frame() else { break };
                if pcm.is_empty() {
                    break;
                }
                self.dialog.sent_audio(&pcm);
                let bytes: Vec<u8> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
                if n.notify("voice.feed", json!({"id": self.id, "pcm": B64.encode(bytes)})).await.is_err() {
                    self.cancel();
                    break;
                }
            }
        }
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while ok && !self.cancelled.load(Ordering::SeqCst) {
            tokio::select! {
                _ = self.wake.notified() => continue,
                _ = tick.tick() => {}
            }
            // До 200 мс за такт, чтобы накопленный звук быстро дошёл до плагина.
            // Длинные тихие паузы сокращаем до отправки. Темп RTP задаёт плагин.
            let Some(pcm) = self.next_mic_frame() else { break };
            if pcm.is_empty() {
                continue;
            }
            self.dialog.sent_audio(&pcm);
            let bytes: Vec<u8> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
            if n.notify("voice.feed", json!({"id": self.id, "pcm": B64.encode(bytes)})).await.is_err() {
                break;
            }
        }
        if let Some(access) = &self.prompt_access { access.close(); }
        self.output.lock().unwrap().tx.take(); // канал голоса закрывается — движок поймёт, что разговор оборвался
        SESSIONS.lock().unwrap().remove(&self.id);
        let _ = n.request("voice.close", json!({"id": self.id}), Duration::from_secs(1)).await;
        let dropped = self.overflow_samples.load(Ordering::Relaxed);
        if dropped > 0 { log::warn!("ChatGPT: переполнение очереди ядра, пропущено {dropped} отсчётов микрофона"); }
        let lost = self.output_overflow.load(Ordering::Relaxed);
        if lost > 0 { log::warn!("ChatGPT: очередь ответа переполнилась, пропущено кадров звука за сеанс — {lost}"); }
        self.finish();
        if ok {
            tokio::spawn(async move {
                let _ = n.request("voice.warm", Value::Null, Duration::from_secs(5)).await;
            });
        }
    }

    fn queue(&self, pcm: &[i16], max_gain: f32) {
        if self.prompt_revoked() {
            self.pending.lock().unwrap().clear();
            return;
        }
        let gain = self.mic_level.lock().unwrap().gain("ChatGPT", pcm).min(max_gain);
        let raised;
        let pcm = if gain > 1.0 {
            raised = crate::cloud_voice::louder(pcm, gain);
            &raised[..]
        } else {
            pcm
        };
        if !self.first_audio.load(Ordering::Relaxed)
            && pcm.chunks(320).any(|frame| frame.iter().filter(|v| v.unsigned_abs() > 220).count() >= 24)
        {
            *self.last_input.lock().unwrap() = Some(Instant::now());
        }
        let mut pending = self.pending.lock().unwrap();
        let previous = pending.len();
        queue_mic(&mut pending, pcm);
        let dropped = pcm.len() - (pending.len() - previous);
        if dropped > 0 { self.overflow_samples.fetch_add(dropped, Ordering::Relaxed); }
    }

    fn finish(&self) {
        self.output.lock().unwrap().tx.take();
        *self.done.0.lock().unwrap() = true;
        self.done.1.notify_all();
    }

    /// Разговор до этого — для задачи бэкенду (без общей памяти: последние полчаса журнала).
    fn with_history(&self, task: &str) -> String {
        if let Some(m) = self.memory.as_ref() {
            if !m.enabled() { return task.into(); }
            let mem = m.transcript(4000);
            if mem.is_empty() {
                return task.into();
            }
            return format!(
                "Разговор до этого (для контекста; что было раньше — ищи инструментом recall_conversation):\n{mem}\n\n{TASK_MARK}{task}"
            );
        }
        let now = crate::journal::now_s();
        let mut lines = vec![];
        for t in self.journal.items(16).iter().rev() {
            if now - t.ts > 1800.0 {
                continue;
            }
            if !t.text.is_empty() {
                lines.push(format!("Человек: {}", t.text));
            }
            if !t.answer.is_empty() {
                lines.push(format!("Джарвис: {}", t.answer));
            }
        }
        if lines.is_empty() {
            return task.into();
        }
        let from = lines.len().saturating_sub(20);
        format!("Разговор до этого (для контекста):\n{}\n\n{TASK_MARK}{task}", lines[from..].join("\n"))
    }
}

// Доставка PCM и speech_started упорядочена в модуле RTC. Считаем только
// успешно переданные кадры, включая кадр между recv и cut_output.
#[derive(Default)]
struct ReplyAudio {
    tx: Option<SyncSender<Vec<i16>>>,
    queued: usize,
    cut: Option<usize>,
}

impl ReplyAudio {
    fn send(&mut self, pcm: Vec<i16>) -> Result<(), TrySendError<Vec<i16>>> {
        if let Some(tx) = &self.tx {
            tx.try_send(pcm)?;
            self.queued += 1;
        }
        Ok(())
    }

    fn interrupt(&mut self) {
        // Даже при пустом канале у динамика ещё может оставаться звук.
        self.cut = Some(self.queued);
    }

    fn consume(&mut self, out: &Receiver<Vec<i16>>, frame: &mut Result<Vec<i16>, RecvTimeoutError>) -> bool {
        if frame.is_ok() {
            self.queued -= 1;
        }
        let Some(mut pending) = self.cut.take() else { return false };
        if pending > 0 && frame.is_ok() {
            *frame = Err(RecvTimeoutError::Timeout);
            pending -= 1;
        }
        while pending > 0 && out.try_recv().is_ok() {
            pending -= 1;
            self.queued -= 1;
        }
        true
    }
}

impl Session for ChatGptSession {
    fn cut_pending(&self) -> bool {
        self.output.lock().unwrap().cut.is_some()
    }
    fn cut_output(&self, out: &Receiver<Vec<i16>>, frame: &mut Result<Vec<i16>, RecvTimeoutError>) -> bool {
        self.output.lock().unwrap().consume(out, frame)
    }
    fn feed(&self, pcm: &[i16]) {
        self.queue(pcm, MIC_GAIN_MAX);
    }
    fn feed_over_reply(&self, pcm: &[i16]) {
        self.queue(pcm, MIC_GAIN_OVER_REPLY);
    }
    fn calibrate_mic(&self, wake: &[i16]) {
        self.mic_level.lock().unwrap().gain("ChatGPT", wake);
    }
    fn take_audio(&self) -> Option<Receiver<Vec<i16>>> {
        self.out_rx.lock().unwrap().take()
    }
    fn rate(&self) -> usize {
        jarvis_dsp::audio::OUT_RATE
    }
    fn out_boost(&self) -> f64 {
        4.5
    }
    fn ready(&self, timeout: Duration) -> Result<(), String> {
        let Some(rx) = self.started.lock().unwrap().take() else { return Ok(()) };
        match rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(_) => Err("ChatGPT timeout".into()),
        }
    }
    fn say(&self, text: &str) -> Result<(), String> {
        if self.prompt_access.is_some() {
            return Err("Команды недоступны в разговоре плагина с инструкциями".into());
        }
        let n = self.provider.lock().unwrap().clone().ok_or("ChatGPT not ready")?;
        let p = json!({"id": self.id, "text": text});
        self.rt.block_on(async move { n.request("voice.say", p, Duration::from_secs(20)).await }).map(|_| ())
    }
    fn close(&self) {
        self.cancel();
        let g = self.done.0.lock().unwrap();
        let _ = self.done.1.wait_timeout_while(g, Duration::from_secs(3), |d| !*d);
    }
    fn live_home(&self) -> Option<&home::LiveHome> {
        match self.brain.as_ref()? {
            Brain::Plugin { home, .. } => home.as_ref(),
            _ => None,
        }
    }

    fn dialog(&self) -> &Dialog {
        &self.dialog
    }
    fn last_failure(&self) -> Option<crate::voice_error::VoiceFailure> {
        self.last_failure.lock().unwrap().clone()
    }
}

#[derive(Default)]
struct TurnTiming {
    user_at: Option<Instant>,
    bot_at: Option<Instant>,
    voice_logged: bool,
    receiving_user: bool,
}

/// Событие голосовой сессии от плагина chatgpt.
pub fn module_voice_event(p: Value) {
    let id = p.get("id").or(p.get("ID")).and_then(Value::as_str).unwrap_or("");
    let kind = p.get("kind").or(p.get("Kind")).and_then(Value::as_str).unwrap_or("");
    let value = p.get("value").or(p.get("Value")).cloned().unwrap_or(Value::Null);
    let Some(s) = SESSIONS.lock().unwrap().get(id).and_then(Weak::upgrade) else { return };
    if s.cancelled.load(Ordering::SeqCst) || s.provider.lock().unwrap().is_none() {
        return;
    }
    let text = value.as_str().unwrap_or("");
    match kind {
        "speech_started" => {
            // Some RTC sessions only send transcript deltas. A new VAD onset
            // must also delimit replies when the previous final never arrived.
            *s.turn.lock().unwrap() = TurnTiming::default();
            if s.dialog.provider_managed && s.dialog.user_turns() > 0 {
                // Не склеивать короткий «стоп» с предыдущей командой без текста ответа.
                s.dialog.provider_turn_complete();
            }
            s.dialog.confirmed_speech(Instant::now());
            if s.first_audio.load(Ordering::Acquire) {
                s.output.lock().unwrap().interrupt();
            }
        }
        "user" => {
            let finished = p.get("final").or(p.get("Final")).and_then(Value::as_bool) == Some(true);
            {
                let mut turn = s.turn.lock().unwrap();
                if !turn.receiving_user { *turn = TurnTiming::default(); }
                turn.receiving_user = !finished;
                if turn.bot_at.is_none() && !turn.voice_logged { turn.user_at = Some(Instant::now()); }
            }
            if finished { s.dialog.on_streamed_user_final(text); } else { s.dialog.on_user(text); }
        }
        "bot" => {
            {
                let mut turn = s.turn.lock().unwrap();
                if turn.bot_at.is_none() && !turn.voice_logged && !text.trim().is_empty() {
                    turn.bot_at = Some(Instant::now());
                }
            }
            s.dialog.on_bot(text)
        }
        "heard" => {
            {
                // Текст ответа и голос идут разными путями (канал событий и RTP): меряем, насколько
                // голос отстаёт от текста, чтобы отличать медленный сервер от задержки на колонке.
                let mut turn = s.turn.lock().unwrap();
                if !turn.voice_logged && (turn.user_at.is_some() || turn.bot_at.is_some()) {
                    turn.voice_logged = true;
                    let now = Instant::now();
                    let secs = |t: Option<Instant>| t.map_or("—".to_string(), |t| format!("{:.2} с", now.duration_since(t).as_secs_f64()));
                    log::info!(
                        "ChatGPT: реплика — голос через {} после расшифровки хозяина, через {} после первого текста ответа",
                        secs(turn.user_at),
                        secs(turn.bot_at)
                    );
                }
            }
            s.dialog.heard_voice();
            if !s.first_audio.swap(true,Ordering::Relaxed) {
                log::info!("ChatGPT: первый голос через {:.2} с от открытия сессии",s.created.elapsed().as_secs_f64());
                if let Some(input) = *s.last_input.lock().unwrap() {
                    log::info!("ChatGPT: от последнего речевого кадра до первого голоса {:.2} с",input.elapsed().as_secs_f64());
                }
            }
        },
        "model" => {
            s.dialog.set_model(text);
            if s.prompt_access.is_none() {
                log::info!("ChatGPT: сервер сообщил модель {}", clip_error(text));
            }
        },
        "response.created" | "response.done" if s.dialog.provider_managed && !text.is_empty() => {
            let wait = (kind == "response.created").then_some(DOT_RESPONSE_WAIT);
            s.dialog.provider_response(text, wait, Instant::now());
        }
        "working" => {
            let delta = value.as_i64().unwrap_or(0) as i32;
            if delta > 0 {
                s.dialog.note_tool_call();
            }
            s.dialog.working(delta);
        }
        "limit" => {
            let secs = value.as_i64().unwrap_or(60).clamp(1, 86400);
            LIMITED_UNTIL.store(unix() + secs, Ordering::Relaxed);
            let msg = format!("ChatGPT ограничил голосовые звонки аккаунта (429) [retry={secs}s]");
            *s.last_failure.lock().unwrap() = Some(crate::voice_error::classify(
                "chatgpt",
                crate::voice_error::Stage::Stream,
                &msg,
                None,
                false,
            ));
        }
        "error" => {
            let message = s.fail(crate::voice_error::Stage::Stream, text);
            log::info!("ChatGPT: ошибка сессии: {}", clip_error(&message));
            s.dialog.finish_turn(&message);
            if s.dialog.provider_managed { s.cancel(); }
        },
        "closed" => s.cancel(),
        "audio" => {
            let Ok(data) = B64.decode(text) else { return };
            if data.len() % 2 != 0 {
                return;
            }
            let pcm = data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
            if let Err(TrySendError::Full(_)) = s.output.lock().unwrap().send(pcm)
                && s.output_overflow.fetch_add(1, Ordering::Relaxed) == 0
            {
                log::warn!("ChatGPT: переполнена очередь от голосового модуля к плееру");
            }
        }
        _ => {}
    }
}

/// Плагин chatgpt просит бэкенд выполнить задачу голосовой модели (voice.brain).
pub async fn brain_request(params: Value) -> Result<Value, String> {
    let id = params.get("id").or(params.get("ID")).and_then(Value::as_str).unwrap_or("");
    let task = params.get("task").or(params.get("Task")).and_then(Value::as_str).unwrap_or("");
    let s = SESSIONS.lock().unwrap().get(id).and_then(Weak::upgrade).ok_or("session closed")?;
    if !s.dialog.can_delegate() && !s.dialog.wait_for_plugin_reply(s.dialog.user_turn_snapshot().has_recent_input).await {
        return Ok(Value::String("Человек ещё не ответил. Ничего не выполняй до его ответа.".into()));
    }
    if s.cancelled.load(Ordering::SeqCst) || s.prompt_revoked() { return Err("session closed".into()); }
    let brain = s.brain.as_ref().ok_or("brain unavailable")?;
    if task.trim().is_empty() || s.dialog.stop_requested() {
        return Ok(Value::String(String::new()));
    }
    let user_text = s.dialog.utterance().1;
    let command = if user_text.trim().is_empty() { task } else { &user_text };
    if s.prompt_access.is_none() && crate::stopwatch::parse(command, s.timers.as_ref().map(|tm| &tm.stopwatch)).is_some() {
        return Ok(Value::String("Секундомер обрабатывает колонка. Не ставь таймер и не повторяй подтверждение.".into()));
    }
    if s.prompt_access.is_none() && crate::multiroom::house::matches(command) {
        return Ok(Value::String("Команду обрабатывает колонка. Не вызывай сервисы, не переспрашивай и не подтверждай отправку.".into()));
    }
    let t0 = Instant::now();
    if let Brain::Plugin { home: Some(home), turn, .. } = brain {
        let outcome = home.delegated(&s.dialog, task).await;
        if s.cancelled.load(Ordering::SeqCst) || s.dialog.stop_requested() {
            return Ok(Value::String(String::new()));
        }
        match outcome {
            home::Outcome::Pass => {}
            home::Outcome::Taken => return Ok(Value::String(String::new())),
            home::Outcome::Reply(reply) => {
                turn.fetch_add(1, Ordering::AcqRel);
                log::info!("GPT-Live → {} за {:.2} с, успех: {}", reply.route, t0.elapsed().as_secs_f64(), reply.ok);
                return Ok(Value::String(reply.answer));
            }
        }
    }
    log::info!("ChatGPT: делегирование в бэкенд ({} симв.)", task.chars().count());
    let answer = s.dialog.deferred.backend(task, brain.answer(task, |t| s.with_history(t)));
    // Дать плагину вернуть последнюю реплику до таймаута voice.brain в RTC.
    let limit = if matches!(brain, Brain::Plugin { .. }) { 186 } else { 55 };
    let r = match tokio::time::timeout(Duration::from_secs(limit), answer).await {
        Ok(Ok(reply)) => {
            if s.dialog.stop_requested() || s.cancelled.load(Ordering::Acquire) || s.prompt_revoked() {
                return Ok(Value::String(String::new()));
            }
            let mut reply_text = reply.text;
            if reply.close_dialog
                && !crate::music::wants_keep_talking(&user_text)
                && !crate::music::wants_keep_talking(task)
            {
                s.dialog.on_bot_note(&reply_text);
                s.dialog.request_close_after_reply();
                reply_text = format!(
                    "{reply_text} Музыка уже играет, разговор сразу закроется. Если голосом уже сказал, что включаешь, не повторяйся — подтверди 1–2 словами («Включил», «Готово», «Всё, сделал»), без повтора плейлиста, источника и названия трека и без вопросов."
                );
            }
            Ok(Value::String(reply_text))
        }
        Ok(Err(e)) => Err(crate::llm::prompt_error(e, s.prompt_access.is_some())),
        Err(_) => Err(format!("бэкенд не ответил за {limit} с")),
    };
    match &r {
        Ok(_) => log::info!("бэкенд ответил за {:.2} с", t0.elapsed().as_secs_f64()),
        Err(e) => log::info!("бэкенд: {e} ({:.2} с)", t0.elapsed().as_secs_f64()),
    }
    r
}

/// Прогреть сетевое соединение без звонка и без передачи звука.
pub async fn warm_loop(host: Arc<Host>, store: crate::settings::Store) {
    tokio::time::sleep(Duration::from_secs(5)).await; // плагины ещё запускаются
    loop {
        if !store.is_night()
            && store.with(|s| s.profiles.iter().any(|p| p.engine == "chatgpt") && signed_in(&s.chatgpt))
            && let Ok(n) = host.provider("chatgpt")
        {
            let _ = n.request("voice.warm", Value::Null, Duration::from_secs(5)).await;
        }
        tokio::time::sleep(Duration::from_secs(25)).await;
    }
}

/// Уровни рассуждения, которые принимает модель (Sol 6.1 и Astra не знают "none").
pub fn effort(model: &str, effort: &str) -> String {
    let e = effort.trim().to_lowercase();
    let allowed: &[&str] = match model.trim().to_lowercase().as_str() {
        "gpt-6.3-astra" | "gpt-6.2-sol" | "gpt-6.2-astra" => &["low", "medium", "high", "xhigh", "max"],
        "gpt-6.1-sol" | "gpt-6-astra" => &["low", "medium", "high"],
        _ => &["none", "low", "medium", "high"],
    };
    if allowed.contains(&e.as_str()) { e } else { "low".into() }
}

// Модели подписки в каталоге Codex начинают с low. В старых профилях
// может остаться none из общих с OpenAI API настроек.
fn subscription_effort(model: &str, requested: &str) -> String {
    let level = effort(model, requested);
    if level == "none" { "low".into() } else { level }
}

/// Текстовый запрос к модели подписки через плагин (Codex) с инструментами колонки.
/// defs — инструменты (список готовит вызывающий: заодно с контекстом, параллельно).
pub async fn ask_codex(host: &Host, auth: Value, p: &Profile, instructions: &str, text: &str, tools: Option<&Tools>, defs: Vec<Value>) -> Result<String, String> {
    ask_codex_with_history(host, auth, p, instructions, &[], text, tools, defs).await
}

pub async fn ask_codex_with_history(host: &Host, auth: Value, p: &Profile, instructions: &str, history: &[crate::llm::Turn], text: &str, tools: Option<&Tools>, defs: Vec<Value>) -> Result<String, String> {
    ask_codex_with_history_detail(host, auth, p, instructions, history, text, tools, defs)
        .await
        .map(|reply| reply.text)
}

/// После этих слов в тексте для модели идёт сама просьба, а до них история разговора.
const TASK_MARK: &str = "Задача от голосового ассистента — выполни её с учётом разговора выше: ";

fn words(text: &str) -> Vec<String> {
    text.to_lowercase().replace('ё', "е").split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

/// В просьбе ровно одна команда для одного устройства. Инструменты модель вызывает по одному,
/// поэтому после первого нельзя заканчивать, если просили ещё что-то: «включи свет и скажи погоду».
/// При сомнении false: тогда ответ идёт обычным путём, через второй круг к модели.
fn single_command(task: &str) -> bool {
    const MORE: [&str; 24] = [
        "и", "а", "но", "потом", "затем", "также", "тоже", "еще", "плюс", "после", "заодно", "если", "когда", "кроме", "пока", "весь", "все",
        "всю", "везде", "всех", "оба", "обе", "или", "либо",
    ];
    const VERBS: [&str; 41] = [
        "включ", "выключ", "отключ", "подключ", "переключ", "постав", "установ", "завед", "засек", "напомн", "разбуд", "скаж", "расскаж", "покаж",
        "подскаж", "откр", "закр", "сдела", "убав", "прибав", "добав", "увелич", "уменьш", "погас", "потуш", "зажг", "найд", "узна", "провер",
        "запус", "останов", "отмен", "удал", "убер", "созда", "посчита", "отправ", "напиш", "какая", "какой", "сколько",
    ];
    let task = task.trim();
    let inner = task.trim_end_matches(['.', '!', ' ']);
    if inner.contains(['.', '!', '?', ';', '\n']) {
        return false;
    }
    let words = words(task);
    (1..=12).contains(&words.len())
        && words.iter().any(|w| w.chars().any(|c| ('а'..='я').contains(&c)))
        && !words.iter().any(|w| MORE.contains(&w.as_str()))
        && words.iter().filter(|w| VERBS.iter().any(|v| w.starts_with(v))).count() == 1
}

/// Устройство названо в просьбе в единственном числе: «включи торшер» → «Торшер».
/// «Включи свет» при лампе «Лампа 1» не подходит: за ней могут идти другие лампы.
fn names_device(task: &[String], device: &str) -> bool {
    let stem = |w: &str| w.chars().take(4).collect::<String>();
    words(device).iter().filter(|w| w.chars().count() >= 4).any(|name| {
        task.iter().any(|w| w.chars().count() >= 4 && stem(w) == stem(name) && !w.ends_with(['ы', 'и']))
    })
}

/// Фраза, которую можно сказать сразу после инструмента, без второго круга к модели.
/// Подходят только известные успешные ответы: ошибка, вопрос или незнакомый текст вернут None.
fn direct_reply(text: &str, name: &str, args: &str, result: &str) -> Option<String> {
    let task = text.rsplit(TASK_MARK).next().unwrap_or(text);
    let r = result.trim();
    let args = serde_json::from_str::<Value>(args).ok()?;
    let action = args["action"].as_str()?;
    // The reminder tool closes the dialog after saving, including after a clarification.
    if (name, action) == ("schedule", "set_reminder") {
        return r.starts_with("Напомню ").then(|| r.to_owned());
    }
    if !single_command(task) || r.chars().count() > 160 || r.contains('\n') {
        return None;
    }
    match (name, action) {
        ("schedule", "set_timer") => (r.starts_with("Хорошо, ") && r.ends_with("отсчёт пошёл.")).then(|| r.to_owned()),
        ("schedule", "set_alarm") => r.starts_with("Будильник поставлен на ").then(|| r.to_owned()),
        ("delayed_action", "set") => r.starts_with("Запланировал: ").then(|| r.to_owned()),
        ("home_assistant", "turn_on" | "turn_off") => {
            let (state, done) = if action == "turn_on" { ("включено", "включён") } else { ("выключено", "выключен") };
            // «Свет в комнате «Кухня»: Люстра, Бра (turn_on).» — вслух без перечня и служебного имени.
            if let Some(rest) = r.strip_prefix("Свет в комнате «") {
                let room = rest.split_once('»')?.0;
                return rest.ends_with(&format!("({action}).")).then(|| format!("Свет в комнате «{room}» {done}."));
            }
            let (device, now) = r.split_once(": ")?;
            let now = now.split([',', ';', '(', '.']).next().unwrap_or("").trim();
            (now == state && names_device(&words(task), device)).then(|| format!("{device}: {state}."))
        }
        _ => None,
    }
}

fn recover_after_tools(
    executed: &[String],
    music_turn: &crate::music::MusicTurnTracker,
) -> Option<BrainReply> {
    let parts: Vec<&str> = executed
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let text = parts.join(" ");
    let close_dialog = music_turn.should_close(&text);
    Some(BrainReply { text, close_dialog })
}

pub async fn ask_codex_with_history_detail(host: &Host, auth: Value, p: &Profile, instructions: &str, history: &[crate::llm::Turn], text: &str, tools: Option<&Tools>, defs: Vec<Value>) -> Result<BrainReply, String> {
    ask_codex_with_history_detail_stream(host, auth, p, instructions, history, text, tools, defs, None).await
}

#[allow(clippy::too_many_arguments)]
pub async fn ask_codex_with_history_detail_stream(host: &Host, auth: Value, p: &Profile, instructions: &str, history: &[crate::llm::Turn], text: &str, tools: Option<&Tools>, mut defs: Vec<Value>, on_delta: Option<tokio::sync::mpsc::UnboundedSender<String>>) -> Result<BrainReply, String> {
    let model = if p.effective_llm_model().is_empty() { BACKEND_MODELS[0].to_string() } else { p.effective_llm_model().to_string() };
    let effort = subscription_effort(&model, &p.effort);
    if p.web_search {
        defs.push(json!({"type": "web_search"}));
    }
    let mut input: Vec<Value> = history.iter().map(|turn| {
        let part_type = if turn.role == "assistant" { "output_text" } else { "input_text" };
        json!({"type": "message", "role": turn.role, "content": [{"type": part_type, "text": turn.content}]})
    }).collect();
    input.push(json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}));
    let session = new_id();
    let started = Instant::now();
    let mut executed: Vec<String> = Vec::new();
    let mut music_turn = crate::music::MusicTurnTracker::default();
    let access = tools.and_then(Tools::prompt_access);
    for _ in 0..5 {
        crate::llm::check_prompt_access(access)?;
        let step_timeout = if executed.is_empty() {
            crate::llm::answer_limit()
        } else {
            let rem = Duration::from_secs(40).saturating_sub(started.elapsed());
            if rem < Duration::from_secs(3) {
                if let Some(reply) = recover_after_tools(&executed, &music_turn) {
                    log::warn!(
                        "подписка: не осталось времени на повторный ответ после инструмента ({:.2} с) — возвращаю итог инструмента",
                        started.elapsed().as_secs_f64()
                    );
                    return Ok(reply);
                }
            }
            rem.min(Duration::from_secs(18))
        };
        let n = match host.provider("chatgpt") {
            Ok(n) => n,
            Err(e) => {
                if let Some(reply) = recover_after_tools(&executed, &music_turn) {
                    log::warn!("подписка: ошибка провайдера после выполнения инструмента ({e}) — возвращаю итог инструмента");
                    return Ok(reply);
                }
                return Err(e);
            }
        };
        let body = json!({"model": model, "instructions": instructions, "input": input, "tools": defs, "tool_choice": "auto",
            "parallel_tool_calls": false, "reasoning": {"effort": effort}, "store": false, "stream": true, "include": []});
        let req_params = json!({"auth": auth, "session": session, "timeout": crate::llm::answer_limit().as_secs(), "body": body});
        let req_res = match on_delta.as_ref() {
            Some(tx) => n.request_stream("codex.request", req_params, step_timeout, tx.clone()).await,
            None => n.request("codex.request", req_params, step_timeout).await,
        };
        crate::llm::check_prompt_access(access)?;
        let r = match req_res {
            Ok(r) => r,
            Err(e) => {
                if let Some(reply) = recover_after_tools(&executed, &music_turn) {
                    log::warn!("подписка: ошибка ответа после выполнения инструмента ({}) — возвращаю итог инструмента", crate::llm::prompt_error(e, access.is_some()));
                    return Ok(reply);
                }
                return Err(e);
            }
        };
        let answer = r.get("answer").or(r.get("Answer")).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let calls = r.get("calls").or(r.get("Calls")).and_then(Value::as_array).cloned().unwrap_or_default();
        if !calls.is_empty() && !answer.is_empty()
            && let Some(tx) = on_delta.as_ref()
        {
            let _ = tx.send("\n".to_string());
        }
        if calls.is_empty() {
            if answer.is_empty() {
                if let Some(reply) = recover_after_tools(&executed, &music_turn) {
                    return Ok(reply);
                }
                return Err("модель ничего не ответила".into());
            }
            let close_dialog = music_turn.should_close(&answer);
            return Ok(BrainReply { text: answer, close_dialog });
        }
        let Some(tools) = tools else { return Err("модель попросила инструмент, которого нет".into()) };
        if calls.len()>32{return Err("Слишком много вызовов инструментов".into());}
        let full_output=r["output"].as_array();
        if let Some(output)=full_output{
            if output.iter().any(|item| item["type"] == "web_search_call") {
                music_turn.note_other();
            }
            input.extend(output.clone());
        }
        let mut direct: Vec<String> = Vec::new();
        let mut direct_ok = true;
        for c in calls {
            crate::llm::check_prompt_access(access)?;
            let name = c.get("name").and_then(Value::as_str).unwrap_or("");
            let args = c.get("arguments").and_then(Value::as_str).unwrap_or("");
            if !defs.iter().any(|d| d["name"] == name) {
                direct_ok = false;
                if full_output.is_none(){input.push(json!({"type": "function_call", "name": name, "arguments": args, "call_id": c["call_id"]}));}
                input.push(json!({"type": "function_call_output", "call_id": c["call_id"], "output": crate::llm::no_such_tool(name)}));
                continue;
            }
            let limit = if name == "play_music" { 35 } else { 15 };
            // В классическом режиме локальный разбор уже отработал до модели.
            let taken = if p.is_classic() { None } else { tools.taken_by_speaker(name, args).await };
            let by_speaker = taken.is_some();
            let result = match taken {
                Some(reply) => reply,
                None => match tokio::time::timeout(Duration::from_secs(limit), tools.call(name, args)).await {
                    Ok(result) => result,
                    Err(_) => {
                        if name == "play_music" {
                            tools.cancel_loading_music().await;
                        }
                        format!("Не успел: инструмент не ответил за {limit} с.")
                    }
                },
            };
            crate::llm::check_prompt_access(access)?;
            if !by_speaker {
                executed.push(result.clone());
            }
            match direct_reply(text, name, args, &result) {
                Some(reply) if direct_ok => direct.push(reply),
                _ => direct_ok = false,
            }
            music_turn.observe_tool(name, args, &result);
            if name == "end_conversation" && tools.is_stop_requested() {
                return Ok(BrainReply { text: String::new(), close_dialog: false });
            }
            log::info!("подписка: {name}({args}) → {result}");
            if full_output.is_none(){input.push(json!({"type": "function_call", "name": c["name"], "arguments": c["arguments"], "call_id": c["call_id"]}));}
            input.push(json!({"type": "function_call_output", "call_id": c["call_id"], "output": result}));
        }
        // Команда выполнена, инструмент уже вернул готовую короткую фразу: второй круг к модели только пересказал бы её (+2–4 с).
        if direct_ok && !direct.is_empty() {
            crate::lat::mark("LLM: итог инструмента без второго шага");
            let text = direct.join(" ");
            let close_dialog = music_turn.should_close(&text);
            return Ok(BrainReply { text, close_dialog });
        }
    }
    if let Some(reply) = recover_after_tools(&executed, &music_turn) {
        return Ok(reply);
    }
    Err("модель не закончила за 5 шагов".into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn provider_close_does_not_mask_connection_failure(){
        let closed=tokio::sync::Notify::new();
        let request=async{closed.notify_one();tokio::time::sleep(std::time::Duration::from_millis(5)).await;Err("ChatGPT HTTP 403".to_string())};
        assert_eq!(super::await_open(request,&closed).await.unwrap_err(),"ChatGPT HTTP 403");
        let cancelled=tokio::sync::Notify::new();cancelled.notify_one();
        assert!(super::await_open(std::future::pending(),&cancelled).await.unwrap_err().contains("отменён"));
    }
    #[tokio::test]
    async fn subscription_still_uses_the_station_context() {
        let brain = super::Brain::Subscription(std::sync::Arc::new(|text| Box::pin(async move {
            Ok(super::BrainReply { text, close_dialog: true })
        })));
        let reply = brain.answer("question", |t| format!("context {t}")).await.unwrap();
        assert_eq!(reply.text, "context question");
        assert!(reply.close_dialog);
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn live_plugin_only_receives_the_current_task_and_reports_failures_safely() {
        use crate::plugins::{Hooks, Host};
        let dir = std::env::temp_dir().join(format!("jarvis-delegate-{}", crate::settings::rand_hex(6)));
        let plugin = dir.join("plugins/example-llm");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.json"), r#"{
            "id":"example-llm","name":"Example","version":"1.0.0","kind":"lua","category":"assistant",
            "main":"main.lua","api":1,"provides":["llm"]
        }"#).unwrap();
        std::fs::write(plugin.join("main.lua"), r#"return {
            chat = function(req)
                assert(req.live_poll == true)
                if req.poll_id then
                    assert(req.messages == nil and req.tools == nil)
                    if req.poll_id == "ticket-1111111111" then return "Ready" end
                    if req.poll_id == "ticket-2222222222" then
                        return {text="wait",pending_id="ticket-1111111111"}
                    end
                    assert(req.poll_id == "ticket-3333333333")
                    return {text="still waiting",pending_id=req.poll_id}
                end
                assert(#req.messages == 2 and req.messages[1].role == "system")
                assert(req.messages[2].role == "user" and #req.tools == 0 and req.model == nil)
                local task = req.messages[2].content
                if task == "slow" then return {text="wait",pending_id="ticket-1111111111"} end
                if task == "swapped" then return {text="wait",pending_id="ticket-2222222222"} end
                if task == "forever" then return {text="wait",pending_id="ticket-3333333333"} end
                if task == "long" then return {text="wait",pending_id=string.rep("a",81)} end
                if task == "badtype" then return {text="wait",pending_id=true} end
                if task == "invalid" then return {text="wait",pending_id="not allowed"} end
                if task == "spoken" then return "pending_id=ticket-1111111111" end
                if task == "nullpending" then return jarvis.json.decode('{"text":"Done","pending_id":null}') end
                if task == "err" then error("private error") end
                if task == "empty" then return "" end
                if task == "tool" then return {tool_calls={{name="test", id="1", arguments="{}"}}} end
                return "Voice " .. task
            end
        }"#).unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let brain = super::Brain::plugin(host.clone(), "example-llm");
        let no_history = |_: &str| -> String { panic!("read station memory") };
        for task in ["Вопрос", "А когда?", "Проверь ответ", "Новый разговор"] {
            let reply = brain.answer(task, no_history).await.unwrap();
            assert_eq!(reply.text, format!("Voice {task}"));
            assert!(!reply.close_dialog);
        }
        let unavailable = "Нет ответа от выбранного помощника. Проверьте подключение.";
        assert_eq!(brain.answer("slow", no_history).await.unwrap().text, "Ready");
        assert_eq!(brain.answer("forever", no_history).await.unwrap().text, "still waiting");
        assert_eq!(brain.answer("spoken", no_history).await.unwrap().text, "pending_id=ticket-1111111111");
        assert_eq!(brain.answer("nullpending", no_history).await.unwrap().text, "Done");
        let visits = std::sync::atomic::AtomicUsize::new(0);
        let stale = super::live_plugin_reply(&host, "example-llm", "slow",
            || visits.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2).await;
        assert_eq!(stale.unwrap(), "");
        for task in ["err", "empty", "tool", "invalid", "long", "badtype", "swapped"] {
            assert_eq!(brain.answer(task, no_history).await.unwrap().text, unavailable);
        }
        host.set_enabled("example-llm", false).await.unwrap();
        assert_eq!(brain.answer("test", no_history).await.unwrap().text, unavailable);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn continuous_dot_is_opt_in_and_live_only() {
        let mut p: super::Profile = serde_json::from_str(r#"{"engine":"chatgpt","chatgpt_dot_id":"test"}"#).unwrap();
        assert!(!p.provider_managed());
        p.dot_continuous_dialog = true;
        let mut p: super::Profile = serde_json::from_value(serde_json::to_value(p).unwrap()).unwrap();
        assert!(p.provider_managed());
        p.single_reply = true;
        assert!(!p.provider_managed());
        p.single_reply = false;
        p.mode = "classic".into();
        assert!(!p.provider_managed());
        p.mode = "live".into();
        for engine in ["openai", "gemini", "grok", "eleven_realtime", "plugin"] {
            p.engine = engine.into();
            assert!(!p.provider_managed());
        }
        p.engine = "chatgpt".into();
        p.chatgpt_dot_id.clear();
        assert!(!p.provider_managed());
    }

    #[tokio::test]
    async fn dot_response_before_transcript_keeps_stop_separate() {
        use super::*;
        // До первого await задача подключения не выполняется. Подаём события напрямую.
        let host = Host::new(std::env::temp_dir().join(new_id()), crate::plugins::Hooks::default());
        let s = ChatGptSession::open(&tokio::runtime::Handle::current(), Open {
            plugin_started: false, dot_id: "test".into(), provider_managed: true, speaker: None,
            host: host.clone(), voice: "cove".into(), thread: Value::Null, instructions: String::new(),
            brain: None, timers: None, journal: Arc::new(Journal::default()), memory: None, proxy: None,
        });
        *s.provider.lock().unwrap() = Some(host.provider("chatgpt").unwrap());
        SESSIONS.lock().unwrap().insert(s.id.clone(), Arc::downgrade(&s));
        let emit = |kind: &str, value: Value| module_voice_event(json!({"id":s.id,"kind":kind,"value":value}));
        emit("speech_started", Value::Null);
        emit("user", json!("включи свет"));
        emit("heard", Value::Null);
        emit("speech_started", Value::Null);
        emit("response.created", json!("r"));
        emit("response.created", json!("r"));
        emit("response.done", json!("wrong-id"));
        assert!(s.dialog.busy());
        assert_eq!(s.dialog.delegations(), 0);
        assert!(!s.dialog.awaiting_tool_reply());
        emit("user", json!("стоп"));
        assert_eq!(s.dialog.utterance().1, "стоп");
        assert_eq!(s.dialog.user_turns(), 2);
        emit("response.done", json!("r"));
        emit("response.done", json!("r"));
        assert!(!s.dialog.busy());
        emit("closed", Value::Null);
        assert!(s.cancelled.load(Ordering::SeqCst));
        SESSIONS.lock().unwrap().remove(&s.id);
    }

    #[test]
    fn efforts_and_ids() {
        assert_eq!(super::effort("gpt-6.3-astra", "max"), "max");
        assert_eq!(super::effort("gpt-6.3-astra", "none"), "low");
        assert_eq!(super::effort("gpt-6.1-sol", "none"), "low");
        assert_eq!(super::effort("gpt-6-luna", " High "), "high");
        let id = super::new_id();
        assert_eq!(id.len(), 36);
        assert_eq!(super::voice("Ember").as_deref(), Some("ember"));
        assert_eq!(super::voice(" AUBE ").as_deref(), Some("aube"));
        assert_eq!(super::voice("").as_deref(), Some("cove"));
        let old: super::Profile = serde_json::from_str(r#"{"engine":"chatgpt"}"#).unwrap();
        assert!(old.chatgpt_dot_id.is_empty());
        for id in ["work_1", "account~work-2"] { assert!(super::valid_dot_id(id)); }
        for id in ["", "a~", "a/b", "a~b~c", "a?b", "https://example.org"] {
            assert!(!super::valid_dot_id(id));
        }
        assert_eq!(super::voice("porto"), None);
        assert_eq!(super::voice("selva"), None);
    }

    #[test]
    fn subscription_effort_handles_legacy_profiles_without_changing_api() {
        for model in super::BACKEND_MODELS {
            assert_eq!(super::subscription_effort(model, "none"), "low");
            assert_eq!(super::subscription_effort(model, "medium"), "medium");
        }
        assert_eq!(super::subscription_effort("gpt-6.3-astra", "xhigh"), "xhigh");
        assert_eq!(super::effort("gpt-6-luna", "none"), "none");
    }

    #[test]
    fn subscription_voice_catalog_matches_validation() {
        let catalog: serde_json::Value = serde_json::from_str(include_str!("catalog.json")).unwrap();
        let groups = catalog["chatgpt_voice_groups"].as_array().unwrap();
        assert_eq!(groups.iter().map(|group| group["voices"].as_array().unwrap().len()).collect::<Vec<_>>(), [9, 14]);
        let choices: Vec<_> = groups.iter().flat_map(|group| group["voices"].as_array().unwrap())
            .map(|voice| voice["ID"].as_str().unwrap()).collect();
        assert_eq!(choices, super::VOICES);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_prompt_checks_access_before_contacting_the_provider() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("jarvis-prompt-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let access = PromptAccess::new(&host, "removed", Default::default());
        let s = ChatGptSession::open_with_prompt(
            &tokio::runtime::Handle::current(), host, access, "cove".into(),
            "Говори коротко".into(), None, crate::vpn::Proxy::new(store),
        );
        assert!(s.brain.is_none() && s.memory.is_none());
        s.feed(&[1234; 320]);
        assert!(s.pending.lock().unwrap().is_empty());
        assert!(s.say("команда").is_err());
        assert!(s.next_mic_frame().is_none());
        assert_eq!(s.ready(Duration::from_secs(3)).unwrap_err(), "Разрешение на разговор отозвано");
        assert!(s.provider.lock().unwrap().is_none());
        let message = s.fail(crate::voice_error::Stage::Stream, "rejected instructions: test-private-prompt");
        assert!(!message.contains("test-private-prompt"));
        assert!(!s.last_failure().unwrap().log_line().contains("test-private-prompt"));
        s.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn voice_memory_keeps_the_same_person_for_thread_and_backend() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("jarvis-voice-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let mut tools = Tools::new(Host::new(dir.clone(), crate::plugins::Hooks::default()), store.clone());
        let settings = store.clone();
        let root = crate::memory::Memory::load(
            dir.join("memory.json"), Box::new(move || settings.with(|s| !s.memory.off)), Box::new(jiff::Zoned::now),
        );
        root.add("Общее", "Нептун");
        tools.memory = Some(root.clone());
        let mut s = store.get();
        assert_eq!(voice_memory(&tools, &s, "main").1, root.thread());
        s.memory.separate = true;
        assert_eq!(voice_memory(&tools, &s, "main").1, root.scoped(Some("main")).thread());

        s.memory.separate = false;
        s.memory.people = true;
        store.set_dialog_voice_active(true);
        for (id, planet) in [("a", "Сатурн"), ("b", "Юпитер")] {
            let person = root.scoped(Some(&format!("person/{id}")));
            person.add("Личное", planet);
            store.set_dialog_speaker(Some(crate::bio::SpeakerMatch {
                id: id.into(), name: id.into(), profile_id: "main".into(), score: 0.95,
                confident: true, memory: true, auto_assistant: false, character: String::new(), child: 0,
            }));
            let (memory, thread) = voice_memory(&tools, &s, "main");
            assert_eq!(thread, person.thread());
            let transcript = memory.unwrap().transcript(4000);
            assert!(transcript.contains(planet) && !transcript.contains("Нептун"));
        }
        store.set_dialog_speaker(None);
        let (guest, thread) = voice_memory(&tools, &s, "main");
        assert!(thread.is_null());
        assert!(!guest.unwrap().enabled());

        store.set_dialog_voice_active(false);
        assert_eq!(voice_memory(&tools, &s, "main").1, root.thread());
        store.update(|s| -> std::io::Result<()> { s.memory.off = true; Ok(()) }).unwrap();
        assert!(voice_memory(&tools, &store.get(), "main").1.is_null());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plugin_dialog_does_not_delegate_the_opening_to_the_backend() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("jarvis-voice-{}", new_id()));
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let s = ChatGptSession::open(&tokio::runtime::Handle::current(), Open {
            plugin_started: true, dot_id: String::new(), provider_managed: false, speaker: None, host,
            voice: "cove".into(), thread: Value::Null, instructions: String::new(),
            brain: Some(Brain::Subscription(Arc::new(|task| Box::pin(async move {
                assert_eq!(task.rsplit_once(TASK_MARK).map(|(_, task)| task), Some("ответ"));
                Ok(BrainReply { text: "понял".into(), close_dialog: false })
            })))),
            timers: None, journal: Arc::new(Journal::default()), memory: None, proxy: None,
        });
        // Без сетевого соединения подставляем только обратный вызов голосовой модели.
        SESSIONS.lock().unwrap().insert(s.id.clone(), Arc::downgrade(&s));
        let ask = |task: &str| brain_request(json!({"id": s.id, "task": task}));
        s.dialog.confirmed_speech(Instant::now());
        s.dialog.on_user_final("да");
        assert_ne!(ask("вопрос").await.unwrap(), "понял");
        s.dialog.heard_input(Instant::now());
        assert_eq!(ask("ответ").await.unwrap(), "понял");
        SESSIONS.lock().unwrap().remove(&s.id);
        s.cancel();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn full_channel_and_player_start_do_not_discard_fresh_audio() {
        use super::*;
        let (tx, out) = sync_channel(1);
        let mut audio = ReplyAudio { tx: Some(tx), ..Default::default() };
        audio.send(vec![1]).unwrap();
        assert!(matches!(audio.send(vec![2]), Err(TrySendError::Full(_))));
        audio.interrupt();
        let mut frame = Ok(out.try_recv().unwrap());
        audio.send(vec![3]).unwrap();
        assert!(audio.consume(&out, &mut frame));
        assert!(frame.is_err());
        let mut frame = Ok(out.try_recv().unwrap());
        assert!(!audio.consume(&out, &mut frame));
        assert_eq!(frame.unwrap(), [3]);
        audio.interrupt();
        audio.interrupt();
        audio.send(vec![4]).unwrap();
        let mut fresh = Ok(out.try_recv().unwrap());
        assert!(audio.consume(&out, &mut fresh));
        assert_eq!(fresh.unwrap(), [4]);
        assert_eq!(audio.queued, 0);
    }

    #[tokio::test]
    async fn speech_started_keeps_the_next_answer_when_the_player_is_late() {
        use super::*;
        let host = Host::new(std::env::temp_dir().join(new_id()), crate::plugins::Hooks::default());
        let s = ChatGptSession::open(&tokio::runtime::Handle::current(), Open {
            plugin_started: false, dot_id: String::new(), provider_managed: false, speaker: None, host: host.clone(),
            voice: "cove".into(), thread: Value::Null, instructions: String::new(),
            brain: None, timers: None, journal: Arc::new(Journal::default()), memory: None, proxy: None,
        });
        *s.provider.lock().unwrap() = Some(host.provider("chatgpt").unwrap());
        SESSIONS.lock().unwrap().insert(s.id.clone(), Arc::downgrade(&s));
        let out = s.take_audio().unwrap();
        let event = |kind: &str, value: Value| module_voice_event(json!({"id":s.id,"kind":kind,"value":value}));
        let audio = |v: i16| event("audio", B64.encode(v.to_le_bytes()).into());
        event("speech_started", Value::Null);
        event("heard", Value::Null);
        audio(1000);
        audio(1100);
        let mut frame = Ok(out.try_recv().unwrap());
        event("speech_started", Value::Null);
        audio(2000);
        // Reproduce the engine loop with an old frame already in hand.
        let cut = s.cut_output(&out, &mut frame);
        if s.interrupted() { while out.try_recv().is_ok() {} }
        assert_eq!(out.try_recv().ok(), Some(vec![2000]));
        assert!(cut && frame.is_err());
        assert!(out.try_recv().is_err());
        SESSIONS.lock().unwrap().remove(&s.id);
        s.cancel();
    }

    #[cfg(feature = "lua")]
    #[test]
    fn subscription_prompt_delegates_only_with_permission_and_a_spoken_reply() {
        use super::*;
        use crate::plugins::dialog_access::PromptOptions;
        // Цикл подключения не запускаем. Вручную имитируем обратный вызов GPT-Live.
        let offline = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("jarvis-brain-{}", new_id()));
            let path = dir.join("plugins/talker");
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("main.lua"), "return {}").unwrap();
            std::fs::write(path.join("plugin.json"), json!({
                "id":"talker", "name":"Talker", "kind":"lua", "category":"fun", "main":"main.lua",
                "permissions":["dialog.start","dialog.prompt","dialog.tools"]
            }).to_string()).unwrap();
            let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
            host.load().await;
            host.set_dialog_start_allowed("talker", true).unwrap();
            host.set_dialog_prompt_allowed("talker", true).unwrap();
            host.set_dialog_tools_allowed("talker", true).unwrap();
            let proxy = crate::vpn::Proxy::new(crate::settings::Store::open(dir.join("settings.json")).unwrap());
            let open = |tools| ChatGptSession::open_with_prompt(
                offline.handle(), host.clone(), PromptAccess::new(&host, "talker", PromptOptions { memory: false, tools }),
                "cove".into(), "Отвечай кратко".into(), Some(Brain::Subscription(Arc::new(|_| Box::pin(async {
                    Ok(BrainReply { text: "Проверил".into(), close_dialog: false })
                })))), proxy.clone(),
            );
            assert!(open(false).brain.is_none());
            let s = open(true);
            assert!(s.brain.is_some() && s.memory.is_none());
            SESSIONS.lock().unwrap().insert(s.id.clone(), Arc::downgrade(&s));
            let ask = || brain_request(json!({"id":s.id, "task":"Узнай погоду"}));
            assert_ne!(ask().await.unwrap(), "Проверил");
            s.dialog.confirmed_speech(Instant::now());
            s.dialog.on_user_final("Да, узнай");
            s.dialog.heard_input(Instant::now());
            assert_eq!(ask().await.unwrap(), "Проверил");
            host.set_dialog_tools_allowed("talker", false).unwrap();
            assert!(ask().await.is_err());
            SESSIONS.lock().unwrap().remove(&s.id);
            s.cancel();
            host.stop_all().await;
            let _ = std::fs::remove_dir_all(dir);
        });
    }

    fn with_session(name: &str, check: impl FnOnce(&super::ChatGptSession)) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("jarvis-cgpt-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let host = super::Host::new(dir.clone(), crate::plugins::Hooks::default());
            let s = super::ChatGptSession::open(
                &tokio::runtime::Handle::current(),
                super::Open {
                    plugin_started: false,
                    dot_id: String::new(), provider_managed: false,
                    speaker: None,
                    host,
                    voice: "cove".into(),
                    thread: serde_json::Value::Null,
                    instructions: String::new(),
                    brain: None,
                    timers: None,
                    journal: std::sync::Arc::new(super::Journal::default()),
                    memory: None,
                    proxy: None,
                },
            );
            check(&s);
            super::Session::close(&*s);
            let _ = std::fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn pre_connect_queue_preserves_quiet_input() {
        with_session("queue", |s| {
            super::Session::feed(s, &vec![50i16; 16_000]);
            assert_eq!(s.pending.lock().unwrap().len(), 16_000);
            s.dialog.heard_input(std::time::Instant::now());
            super::Session::feed(s, &vec![2_000i16; 8_000]);
            assert_eq!(s.pending.lock().unwrap().len(), 16_000 + 8_000);
        });
    }

    fn tone(samples: usize, rms: f32) -> Vec<i16> {
        (0..samples).map(|i| ((i as f32 * 0.07).sin() * rms * std::f32::consts::SQRT_2) as i16).collect()
    }

    fn rms(pcm: &[i16]) -> f32 {
        (pcm.iter().map(|v| f32::from(*v).powi(2)).sum::<f32>() / pcm.len() as f32).sqrt()
    }

    fn wake(room: f32, voice: f32) -> Vec<i16> {
        [tone(32_000, room), tone(11_200, voice)].concat()
    }

    #[test]
    fn quiet_question_is_raised_by_the_wake_word_that_is_not_sent() {
        with_session("quiet", |s| {
            super::Session::calibrate_mic(s, &wake(2.0, 250.0));
            assert!(s.pending.lock().unwrap().is_empty(), "мерка не уходит модели");
            // Вопрос тише слова активации и ниже порога, с которого мерка нашла бы голос сама.
            super::Session::feed(s, &tone(16_000, 35.0));
            let sent = std::mem::take(&mut *s.pending.lock().unwrap());
            assert_eq!(sent.len(), 16_000);
            assert!((rms(&sent) - 350.0).abs() < 15.0, "{}", rms(&sent));
            assert!(s.last_input.lock().unwrap().is_some());
            // Во время ответа усиление меньше: в микрофоне остаток эха.
            super::Session::feed_over_reply(s, &tone(16_000, 35.0));
            assert!((rms(&s.pending.lock().unwrap()) - 105.0).abs() < 6.0);
        });
    }

    #[test]
    fn mic_gain_is_limited_and_loud_mic_is_untouched() {
        for (name, room, voice, expected) in [("limit", 2.0, 60.0, 350.0), ("loud", 80.0, 4000.0, 35.0)] {
            with_session(name, |s| {
                super::Session::calibrate_mic(s, &wake(room, voice));
                super::Session::feed(s, &tone(16_000, 35.0));
                let got = rms(&s.pending.lock().unwrap());
                assert!((got - expected).abs() < 15.0, "{name}: {got}");
            });
        }
    }

    #[test]
    fn direct_reply_only_for_one_finished_command() {
        let on = r#"{"action":"turn_on","entity_id":"light.x"}"#;
        let off = r#"{"action":"turn_off","entity_id":"light.x"}"#;
        let ha = |text: &str, args: &str, result: &str| super::direct_reply(text, "home_assistant", args, result);
        assert_eq!(ha("Включи торшер.", on, "Торшер: включено, 60%, 4000K.").as_deref(), Some("Торшер: включено."));
        assert_eq!(ha("выключи настольную лампу", off, "Настольная лампа: выключено.").as_deref(), Some("Настольная лампа: выключено."));
        assert_eq!(ha("включи свет на кухне", on, "Свет в комнате «Кухня»: Люстра, Бра (turn_on).").as_deref(), Some("Свет в комнате «Кухня» включён."));
        // история разговора перед задачей не мешает
        let long = format!("Разговор до этого (для контекста):\nЧеловек: привет\n\n{}включи торшер", super::TASK_MARK);
        assert!(ha(&long, on, "Торшер: включено.").is_some());
        // просили больше одного действия или несколько устройств: модель должна продолжить
        for text in [
            "включи торшер и скажи погоду", "включи торшер, выключи телевизор", "включи торшер. Какая погода?", "включи торшер выключи люстру",
            "включи весь свет", "включи торшеры", "включи свет", "turn on the lamp",
        ] {
            assert_eq!(ha(text, on, "Торшер: включено."), None, "{text}");
        }
        // не выполнено, не подтверждено или незнакомый ответ
        for result in ["", "Торшер: выключено.", "Торшер: недоступно.", "Команда для «Торшер» передана в Home Assistant.", "Какой торшер включить?", "Не нашёл торшер."] {
            assert_eq!(ha("включи торшер", on, result), None, "{result}");
        }
        let sched = |text: &str, action: &str, result: &str| super::direct_reply(text, "schedule", &format!(r#"{{"action":"{action}"}}"#), result);
        assert!(sched("поставь таймер на 5 минут", "set_timer", "Хорошо, 5 минут, отсчёт пошёл.").is_some());
        assert!(sched("разбуди меня в семь", "set_alarm", "Будильник поставлен на 07:00.").is_some());
        assert_eq!(sched("поставь будильник", "set_alarm", "Укажи время будильника ЧЧ:ММ или через сколько разбудить (hours/minutes)."), None);
        assert_eq!(sched("поставь таймер", "set_timer", "Могу поставить таймер от 1 секунды до 24 часов."), None);
        assert_eq!(sched("поставь таймер на 5 минут и на 10", "set_timer", "Хорошо, 5 минут, отсчёт пошёл."), None);
        assert_eq!(sched("отмени таймер", "cancel", "Отменено."), None);
        let reminder = "Напомню сегодня в 21:17, раз в 5 минут.";
        let clarification = "Через пять минут давай, давай через пять минут";
        assert_eq!(sched(clarification, "set_reminder", reminder).as_deref(), Some(reminder));
        assert_eq!(sched(clarification, "set_reminder", "Укажите время напоминания"), None);
    }

    #[test]
    fn recover_after_tools_preserves_smartlife_and_youtube_results() {
        let mut tracker = crate::music::MusicTurnTracker::default();
        assert!(super::recover_after_tools(&[], &tracker).is_none());

        let reply = super::recover_after_tools(&["Готово: «Шторы».".into()], &tracker).unwrap();
        assert_eq!(reply.text, "Готово: «Шторы».");
        assert!(!reply.close_dialog);

        tracker.observe_tool("play_music", r#"{"query":"track"}"#, "Включил с YouTube: Track.");
        let music_reply = super::recover_after_tools(&["Включил с YouTube: Track.".into()], &tracker).unwrap();
        assert_eq!(music_reply.text, "Включил с YouTube: Track.");
        assert!(music_reply.close_dialog);
    }
}
