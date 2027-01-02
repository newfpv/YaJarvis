use crate::{
    gemini_pool::{GeminiPool, effective_keys, now_unix, selected_live_models},
    journal::Journal,
    plugins::{Host, Runtime, dialog_access::PromptAccess},
    session::{Dialog, ReplyAudio, Session, queue_mic, take_mic},
    settings::{Profile, Settings, Store},
    tools::Tools,
    voice_error::{Stage, VoiceFailure, classify},
    vpn::{Proxy, Route},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    time::Duration,
};

/// Пока разговор жив, «включи музыку» ждёт ответа плагина. Если разговор оборвался посреди
/// загрузки (стрим упал, сессию закрыли), вызов инструмента прерывается, но плагин уже грузит
/// трек и сам его запустит. Этот страж отменяет такую загрузку: музыка не должна включаться
/// после ошибки без подтверждения.
struct MusicLoadGuard {
    tools: Option<Arc<Tools>>,
    pending: Arc<AtomicUsize>,
    who: String,
}

impl Drop for MusicLoadGuard {
    fn drop(&mut self) {
        if self.pending.load(Ordering::SeqCst) == 0 {
            return;
        }
        let Some(tools) = self.tools.clone() else { return };
        log::warn!("{}: разговор закончился, пока грузилась музыка — отменяю запуск", self.who);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { tools.cancel_loading_music().await });
        }
    }
}

/// Что ответить модели, когда она вызвала инструмент, которого ей не давали. Gemini так просит поиск,
/// когда он выключен или у ключа кончилась его квота: на сухое «не объявлен» она молчала или повторяла вызов.
fn missing_tool(name: &str, defs: &[Value]) -> String {
    let search = |name: &str| {
        let name = name.to_lowercase();
        name.contains("search") && ["google", "web", "internet"].iter().any(|word| name.contains(word))
    };
    if !search(name) {
        return "Такого инструмента нет, не вызывай его снова. Ответь без него или честно скажи, что этого не умеешь.".into();
    }
    match defs.iter().filter_map(|d| d["name"].as_str()).find(|other| search(other)) {
        Some(other) => format!("Поиск Google сейчас недоступен. Вызови вместо него {other} с тем же вопросом."),
        None => "Поиск в интернете сейчас недоступен, не вызывай его снова. Ответь по памяти и предупреди, что свежих данных нет.".into(),
    }
}

pub struct VoiceOptions {
    pub plugin_started: bool,
    pub gemini_pool: Option<Arc<GeminiPool>>,
    pub store: Option<Store>,
    pub proxy: Option<Arc<Proxy>>,
    pub allow_failover: bool,
    pub eleven_fallbacks: Vec<(String, String)>,
    pub speaker: Option<crate::bio::Speaker>,
}

impl Default for VoiceOptions {
    fn default() -> Self {
        Self {
            plugin_started: false,
            gemini_pool: None,
            store: None,
            proxy: None,
            allow_failover: true,
            eleven_fallbacks: Vec::new(),
            speaker: None,
        }
    }
}

fn max_samples_per_tick(provider_id: &str, samples_per_tick: usize) -> usize {
    if provider_id == "openai" {
        // OpenAI Realtime rejects append bursts faster than 1.2x real time.
        samples_per_tick + samples_per_tick / 6
    } else {
        samples_per_tick * 4
    }
}

fn gemini_candidates(
    keys: &[String],
    active_key: &str,
    models: &[String],
    pool: Option<&GeminiPool>,
    allow_failover: bool,
    now: i64,
) -> Vec<crate::gemini_pool::Candidate> {
    let mut candidates = if let Some(pool) = pool {
        pool.candidates(keys, active_key, models, now)
    } else if let (Some(key), Some(model)) = (keys.first(), models.first()) {
        vec![crate::gemini_pool::Candidate {
            key_index: 0,
            key: key.clone(),
            tail: crate::gemini_pool::key_tail(key),
            model: model.clone(),
        }]
    } else {
        vec![]
    };
    if !allow_failover {
        candidates.truncate(1);
    }
    candidates
}

/// Состояние входящего звука Gemini. Расшифровка может запаздывать или
/// опережать звук, поэтому границу ответа определяем по событиям сервера.
#[derive(Default, PartialEq)]
enum GeminiAudio {
    #[default]
    Idle,
    Streaming,
    Discarding,
}

pub struct Voice {
    id: String,
    dialog: Arc<Dialog>,
    rt: tokio::runtime::Handle,
    pending: Mutex<Vec<i16>>,
    output: Mutex<ReplyAudio>,
    audio: Mutex<Option<Receiver<Vec<i16>>>>,
    ready: Mutex<Option<Receiver<Result<(), String>>>>,
    commands: tokio::sync::mpsc::Sender<String>,
    cancelled: AtomicBool,
    close: tokio::sync::Notify,
    interrupted: AtomicBool,
    gemini_audio: Mutex<GeminiAudio>,
    last_failure: Mutex<Option<VoiceFailure>>,
    mic_level: Mutex<MicLevel>,
    prompt_access: Option<PromptAccess>,
}

/// Предел усиления тихого голоса для Gemini: выше поднимается уже шум комнаты.
const GEMINI_MIC_GAIN: f32 = 10.0;
/// То же, пока звучит ответ и новая фраза не подтверждена: остаток эха не должен её начать.
pub(crate) const GEMINI_GAIN_OVER_REPLY: f32 = 2.0;

/// Усиление тихого микрофона для ElevenLabs, ChatGPT и Gemini. Конец фразы там ищет сервер, и на тихой записи он слышит
/// только её начало: разговор молча висит до тайм-аута. Мерка — первый голос в записи, обычно само слово активации.
#[derive(Default)]
pub(crate) struct MicLevel {
    heard: Vec<i16>,
    gain: Option<f32>,
}

impl MicLevel {
    /// Уже найденное усиление; нового звука не слушает.
    fn known(&self) -> Option<f32> {
        self.gain
    }
    pub(crate) fn gain(&mut self, who: &str, pcm: &[i16]) -> f32 {
        if let Some(gain) = self.gain {
            return gain;
        }
        self.heard.extend_from_slice(pcm);
        let extra = self.heard.len().saturating_sub(3 * crate::audio::MIC_RATE as usize);
        self.heard.drain(..extra);
        self.gain = quiet_mic_gain(&self.heard);
        if let Some(gain) = self.gain {
            self.heard = Vec::new();
            if gain > 1.0 {
                log::info!("{who}: микрофон тихий, нужно усиление в {gain:.1} раза");
            }
        }
        self.gain.unwrap_or(1.0)
    }
}

pub(crate) fn louder(pcm: &[i16], gain: f32) -> Vec<i16> {
    pcm.iter().map(|&v| jarvis_dsp::audio::soft_clip_f32(f32::from(v) * gain)).collect()
}

/// Эти сервисы сами решают, где началась речь, и на тихом микрофоне Мини 2 и Мини 3 её не слышат.
fn boosts_quiet_mic(engine: &str) -> bool {
    matches!(engine, "elevenlabs" | "grok")
}

/// Порог речи у xAI по умолчанию 0,85: с метра от колонки сервер не замечал, что с ним говорят.
fn grok_session(instructions: &str, voice: &str, defs: &[Value]) -> Value {
    json!({"type":"session.update","session":{"instructions":instructions,"voice":voice,"turn_detection":{"type":"server_vad","threshold":0.5},"audio":{"input":{"format":{"type":"audio/pcm","rate":24000}},"output":{"format":{"type":"audio/pcm","rate":24000}}},"tools":defs}})
}

fn openai_live_voice(voice: &str) -> Value {
    if voice.starts_with("voice_") {
        json!({"id": voice})
    } else {
        json!(voice)
    }
}

fn isolated_openai_start(p: &Profile, model: &str, voice: &str, instructions: &str) -> Value {
    json!({
        "type": "session.start",
        "session": {"model": model, "instructions": instructions,
            "audio": {"format": {"type": "audio/pcm", "rate": 16000}, "output": {"voice": openai_live_voice(voice)}}},
        "delegation": {"type": "responses", "responses": {
            "model": if p.backend_model.is_empty() { crate::settings::BACKEND_MODELS[0] } else { &p.backend_model },
            "instructions": instructions, "tools": [], "tool_choice": "none",
            "reasoning": {"effort": crate::chatgpt::effort(&p.backend_model, &p.effort)}
        }}
    })
}

/// None — голоса ещё не было, усиливать пока нечего: поднялся бы только шум комнаты.
fn quiet_mic_gain(pcm: &[i16]) -> Option<f32> {
    const FRAME: usize = crate::audio::MIC_RATE as usize / 50;
    const VOICED: usize = 10;
    let mut levels: Vec<f32> = pcm
        .chunks_exact(FRAME)
        .map(|f| (f.iter().map(|&v| f32::from(v).powi(2)).sum::<f32>() / FRAME as f32).sqrt())
        .collect();
    if levels.len() < 25 {
        return None;
    }
    levels.sort_by(f32::total_cmp);
    let room = levels[levels.len() / 10];
    let loudest = &levels[levels.len() - VOICED..];
    if loudest[0] < (room * 4.0).max(40.0) {
        return None;
    }
    Some((2500.0 * VOICED as f32 / loudest.iter().sum::<f32>()).clamp(1.0, 20.0))
}

impl Voice {
    pub fn open(
        rt: &tokio::runtime::Handle,
        host: Arc<Host>,
        tools: Option<Arc<Tools>>,
        journal: Arc<Journal>,
        settings: Settings,
        profile: Profile,
        instructions: String,
    ) -> Arc<Self> {
        Self::open_with(
            rt,
            host,
            tools,
            journal,
            settings,
            profile,
            instructions,
            VoiceOptions::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_with(
        rt: &tokio::runtime::Handle,
        host: Arc<Host>,
        tools: Option<Arc<Tools>>,
        journal: Arc<Journal>,
        settings: Settings,
        profile: Profile,
        instructions: String,
        opts: VoiceOptions,
    ) -> Arc<Self> {
        Self::open_mode(rt, host, tools, journal, settings, profile, instructions, opts, None)
    }

    /// У разговора плагина свой журнал и один движок. Инструменты
    /// передаются отдельно, только с разрешением на этот разговор.
    #[allow(clippy::too_many_arguments)]
    pub fn open_with_prompt(
        rt: &tokio::runtime::Handle,
        host: Arc<Host>,
        settings: Settings,
        profile: Profile,
        instructions: String,
        access: PromptAccess,
        tools: Option<Arc<Tools>>,
        proxy: Arc<Proxy>,
        gemini_pool: Arc<GeminiPool>,
    ) -> Arc<Self> {
        let opts = VoiceOptions { plugin_started: true, allow_failover: false, proxy: Some(proxy), gemini_pool: Some(gemini_pool), ..Default::default() };
        Self::open_mode(rt, host, tools, Arc::new(Journal::default()), settings, profile, instructions, opts, Some(access))
    }

    #[allow(clippy::too_many_arguments)]
    fn open_mode(
        rt: &tokio::runtime::Handle,
        host: Arc<Host>,
        tools: Option<Arc<Tools>>,
        journal: Arc<Journal>,
        settings: Settings,
        profile: Profile,
        mut instructions: String,
        mut opts: VoiceOptions,
        prompt_access: Option<PromptAccess>,
    ) -> Arc<Self> {
        let isolated = prompt_access.is_some();
        let id = match profile.engine.as_str() {
            "" | "live" => "openai",
            "eleven_realtime" => "elevenlabs",
            id => id,
        }
        .to_string();
        let (tx, rx) = sync_channel(128);
        let (ready, ready_rx) = sync_channel(1);
        let (commands, command_rx) = tokio::sync::mpsc::channel(16);
        let mut dialog = Dialog::new(journal, &id, &profile.live_model).with_plugin_opening(opts.plugin_started);
        if id == "openai" && tools.is_some() && !isolated {
            dialog.trace = Some(crate::lat::LiveTrace::new());
        }
        let me = Arc::new(Self {
            id: id.clone(),
            dialog: Arc::new(dialog),
            rt: rt.clone(),
            pending: Mutex::default(),
            output: Mutex::new(ReplyAudio { tx: Some(tx), ..Default::default() }),
            audio: Mutex::new(Some(rx)),
            ready: Mutex::new(Some(ready_rx)),
            commands,
            cancelled: AtomicBool::new(false),
            close: tokio::sync::Notify::new(),
            interrupted: AtomicBool::new(false),
            gemini_audio: Mutex::default(),
            last_failure: Mutex::new(None),
            mic_level: Default::default(),
            prompt_access,
        });
        let run = me.clone();
        rt.spawn(async move {
            let note = crate::bio::speaker_note(opts.speaker.take(), true).await;
            instructions.push_str(&note);
            for (_, text) in &mut opts.eleven_fallbacks {
                text.push_str(&note);
            }
            let result = tokio::select! {
                result = run.run(host, tools, settings, profile, instructions, ready.clone(), command_rx, opts, isolated) => result,
                _ = run.close.notified() => Ok(()),
            };
            if let Err(error) = result {
                // Ответ провайдера может содержать фрагмент инструкций.
                let error = if isolated {
                    if run.prompt_revoked() { "Разрешение на инструкции отозвано".to_string() }
                    else { "Не удалось открыть или продолжить голосовой разговор".to_string() }
                } else { error };
                // Если ready ещё не принят — ошибку запишет Engine::converse (без дубля в журнале).
                if ready.try_send(Err(error.clone())).is_err() {
                    run.dialog.finish_turn(&error);
                }
            }
            run.output.lock().unwrap().tx.take();
            if let Some(access) = &run.prompt_access { access.close(); }
            run.cancelled.store(true, Ordering::SeqCst);
        });
        me
    }

    fn set_failure(&self, mut failure: VoiceFailure) {
        if self.prompt_access.is_some() {
            failure.detail = format!("Голосовой движок вернул ошибку ({})", failure.code());
        }
        *self.last_failure.lock().unwrap() = Some(failure);
    }

    fn prompt_revoked(&self) -> bool {
        self.prompt_access.as_ref().is_some_and(PromptAccess::revoked)
    }

    fn check_prompt_access(&self) -> Result<(), String> {
        if self.prompt_revoked() { Err("Разрешение на инструкции отозвано".into()) } else { Ok(()) }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        host: Arc<Host>,
        tools: Option<Arc<Tools>>,
        settings: Settings,
        p: Profile,
        instructions: String,
        ready: SyncSender<Result<(), String>>,
        mut commands: tokio::sync::mpsc::Receiver<String>,
        opts: VoiceOptions,
        isolated: bool,
    ) -> Result<(), String> {
        self.check_prompt_access()?;
        if isolated && (p.is_classic() || !matches!(self.id.as_str(), "openai" | "gemini" | "grok" | "elevenlabs")) {
            return Err("Движок не поддерживает разговор с инструкциями".into());
        }
        let provider = host.provider(&self.id)?;
        let vpn_blocked = || {
            opts.proxy
                .as_ref()
                .is_some_and(|proxy| matches!(proxy.route(&self.id), Route::Blocked(_)))
        };
        let tz = jiff::tz::TimeZone::get(&settings.timezone).unwrap_or(jiff::tz::TimeZone::UTC);

        if self.id == "gemini" {
            return self
                .run_gemini(
                    provider,
                    tools,
                    settings,
                    p,
                    instructions,
                    ready,
                    &mut commands,
                    opts,
                    &tz,
                    isolated,
                )
                .await;
        }
        if self.id == "elevenlabs" {
            return self
                .run_elevenlabs(
                    provider,
                    tools,
                    settings,
                    p,
                    instructions,
                    ready,
                    &mut commands,
                    opts,
                    &tz,
                    isolated,
                )
                .await;
        }

        let key = match self.id.as_str() {
            "openai" => settings.openai_key.clone(),
            "grok" => settings.grok_key.clone(),
            _ => return Err("Этот движок требует классический режим".into()),
        };
        let prepare = async {
            match &tools {
                Some(tools) => tools.prepare().await,
                None => (String::new(), vec![]),
            }
        };
        let ((context, defs), socket) = match tokio::try_join!(
            async {
                let result = prepare.await;
                if let Some(trace) = &self.dialog.trace { trace.mark("контекст готов"); }
                Ok::<_, String>(result)
            },
            async {
                if let Some(trace) = &self.dialog.trace { trace.mark("начало подключения"); }
                let link = Link::open(provider, &key, Value::Null).await?;
                if let Some(trace) = &self.dialog.trace { trace.mark("соединение открыто"); }
                Ok::<_, String>(link)
            }
        ) {
            Ok(pair) => pair,
            Err(err) => {
                self.set_failure(classify(&self.id, Stage::Connect, &err, None, vpn_blocked()));
                return Err(err);
            }
        };

        let model = if p.live_model.is_empty() {
            match self.id.as_str() {
                "grok" => "grok-voice-latest",
                _ => LIVE_MODEL,
            }
        } else {
            &p.live_model
        };
        let voice = if p.voice.is_empty() {
            match self.id.as_str() {
                "grok" => "Ara",
                _ => "cedar",
            }
        } else {
            &p.voice
        };
        let start = match self.id.as_str() {
            "grok" => grok_session(&format!("{instructions}\n{context}"), voice, &defs),
            "openai" if isolated && tools.is_none() => isolated_openai_start(&p, model, voice, &instructions),
            _ => {
                let mut backend = defs.clone();
                if p.web_search {
                    backend.push(json!({"type":"web_search"}));
                }
                json!({"type":"session.start","session":{"model":model,"instructions":instructions,"audio":{"format":{"type":"audio/pcm","rate":16000},"output":{"voice":openai_live_voice(voice)}},"delegation":{"type":"responses","responses":{"model":if p.backend_model.is_empty(){crate::settings::BACKEND_MODELS[0]}else{&p.backend_model},"instructions":format!("{}\n{context}",crate::rules::BACKEND_RULES),"tools":backend,"tool_choice":"auto","reasoning":{"effort":crate::chatgpt::effort(&p.backend_model,&p.effort)}}}}})
            }
        };
        self.drive_socket(
            socket,
            &key,
            model,
            Some(start),
            tools,
            defs,
            ready,
            &mut commands,
            None,
            None,
            None,
            &tz,
            &vpn_blocked,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_elevenlabs(
        &self,
        provider: Runtime,
        tools: Option<Arc<Tools>>,
        settings: Settings,
        p: Profile,
        instructions: String,
        ready: SyncSender<Result<(), String>>,
        commands: &mut tokio::sync::mpsc::Receiver<String>,
        opts: VoiceOptions,
        tz: &jiff::tz::TimeZone,
        isolated: bool,
    ) -> Result<(), String> {
        let vpn_blocked = || {
            opts.proxy
                .as_ref()
                .is_some_and(|proxy| matches!(proxy.route("elevenlabs"), Route::Blocked(_)))
        };
        let key = if !settings.elevenlabs_key.trim().is_empty() {
            settings.elevenlabs_key.trim().to_string()
        } else {
            settings
                .eleven_keys
                .iter()
                .map(|k| k.key.trim())
                .find(|k| !k.is_empty())
                .unwrap_or("")
                .to_string()
        };
        if key.is_empty() {
            let failure = classify(
                "elevenlabs",
                Stage::Config,
                "Добавьте ключ ElevenLabs в «Подключениях»",
                None,
                false,
            );
            self.set_failure(failure.clone());
            return Err(failure.detail);
        }

        let (context, defs) = match &tools {
            Some(tools) => tools.prepare().await,
            None => (String::new(), vec![]),
        };
        let mut candidates: Vec<(String, String)> = Vec::new();
        let mut push_candidate = |label: String, text: String| {
            if !candidates.iter().any(|(_, existing)| existing == &text) {
                candidates.push((label, text));
            }
        };
        push_candidate("полный промпт".into(), format!("{instructions}\n{context}"));
        if !isolated {
            for (label, alt) in &opts.eleven_fallbacks {
                push_candidate(label.clone(), format!("{alt}\n{context}"));
            }
            if !context.trim().is_empty() {
                if let Some((_, last_alt)) = opts.eleven_fallbacks.last() {
                    push_candidate("базовый промпт без контекста".into(), last_alt.clone());
                } else {
                    push_candidate("промпт без контекста".into(), instructions);
                }
            }
        }

        let model = match p.live_model.as_str() {
            "eleven_realtime_v1_max" => "eleven_realtime_v1_max",
            _ => "eleven_realtime_v1_mini",
        };
        let total = candidates.len();
        for (attempt_idx, (label, cand_instructions)) in candidates.iter().enumerate() {
            self.check_prompt_access()?;
            if self.cancelled.load(Ordering::SeqCst) {
                return Ok(());
            }
            let next_label = candidates.get(attempt_idx + 1).map(|(lbl, _)| lbl.as_str());
            let session = eleven_session(&p, &settings.language, cand_instructions, &defs);
            let mut socket = match Link::open(provider.clone(), &key, session).await {
                Ok(s) => s,
                Err(err) => {
                    if is_eleven_policy_error(&err)
                        && let Some(next_lbl) = next_label
                    {
                        log::warn!(
                            "ElevenLabs: фильтр Prohibited Uses Policy отклонил {label} — пробую {next_lbl}"
                        );
                        continue;
                    }
                    self.set_failure(classify("elevenlabs", Stage::Connect, &err, None, vpn_blocked()));
                    return Err(err);
                }
            };
            match wait_eleven_setup(&mut socket, &key).await {
                Ok(negotiated_rate) => {
                    self.dialog.set_model(model);
                    if attempt_idx > 0 {
                        log::info!("ElevenLabs: разговор открыт после упрощения промпта ({label})");
                    }
                    let _ = ready.try_send(Ok(()));
                    return self
                        .drive_socket(
                            socket,
                            &key,
                            model,
                            None,
                            tools,
                            defs,
                            ready,
                            commands,
                            None,
                            Some(true),
                            negotiated_rate,
                            tz,
                            &vpn_blocked,
                        )
                        .await;
                }
                Err((ws_code, err_msg)) => {
                    if is_eleven_policy_error(&err_msg)
                        && let Some(next_lbl) = next_label
                    {
                        log::warn!(
                            "ElevenLabs: фильтр Prohibited Uses Policy отклонил {label} — пробую {next_lbl}"
                        );
                        continue;
                    }
                    let failure = classify("elevenlabs", Stage::Connect, &err_msg, ws_code, vpn_blocked());
                    self.set_failure(failure);
                    return Err(err_msg);
                }
            }
        }
        debug_assert!(total > 0);
        let err = "ElevenLabs отклонил голосовую сессию".to_string();
        self.set_failure(classify("elevenlabs", Stage::Connect, &err, None, vpn_blocked()));
        Err(err)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_gemini(
        &self,
        provider: Runtime,
        tools: Option<Arc<Tools>>,
        settings: Settings,
        p: Profile,
        instructions: String,
        ready: SyncSender<Result<(), String>>,
        commands: &mut tokio::sync::mpsc::Receiver<String>,
        opts: VoiceOptions,
        tz: &jiff::tz::TimeZone,
        isolated: bool,
    ) -> Result<(), String> {
        let vpn_blocked = || {
            opts.proxy
                .as_ref()
                .is_some_and(|proxy| matches!(proxy.route("gemini"), Route::Blocked(_)))
        };
        let all_keys = effective_keys(&settings.gemini_keys, &settings.gemini_key);
        if all_keys.is_empty() {
            let failure = classify("gemini", Stage::Config, "Добавьте ключ Gemini в «Подключениях»", None, false);
            self.set_failure(failure.clone());
            return Err(failure.detail);
        }
        let models = selected_live_models(&p);
        let (context, defs) = match &tools {
            Some(tools) => tools.prepare().await,
            None => (String::new(), vec![]),
        };
        let voice = if p.voice.is_empty() { "Kore" } else { &p.voice };

        let candidates = gemini_candidates(
            &all_keys, &settings.gemini_key, &models, opts.gemini_pool.as_deref(), opts.allow_failover, now_unix(),
        );

        if candidates.is_empty() {
            if isolated {
                let failure = classify("gemini", Stage::Connect, "Нет доступной пары ключа и модели Gemini", None, false);
                self.set_failure(failure.clone());
                return Err(failure.detail);
            }
            let failure = opts
                .gemini_pool
                .as_ref()
                .map(|pool| pool.all_exhausted_failure(&all_keys, &models, now_unix(), tz))
                .unwrap_or_else(|| classify("gemini", Stage::Connect, "Все ключи Gemini в лимите", None, false));
            log::warn!("Gemini: {} | Что делать: {}", failure.detail, failure.action);
            self.set_failure(failure.clone());
            return Err(failure.detail);
        }

        'cand: for (attempt_idx, cand) in candidates.iter().enumerate() {
            if self.cancelled.load(Ordering::SeqCst) {
                return Ok(());
            }
            // A previous model can have placed this entire key on hold.
            let available = |candidate: &crate::gemini_pool::Candidate| opts.gemini_pool.as_ref()
                .is_none_or(|pool| pool.available(&candidate.key, &candidate.model, now_unix()));
            if !available(cand) { continue; }
            let next_cand = || candidates[attempt_idx + 1..].iter().find(|c| available(c));
            let mut search = tools.is_some() && p.web_search && !crate::gemini::search_blocked(&cand.model);
            loop {
            self.check_prompt_access()?;
            let socket = match Link::open(provider.clone(), &cand.key, Value::Null).await {
                Ok(s) => s,
                Err(err) => {
                    let failure = classify("gemini", Stage::Connect, &err, None, vpn_blocked());
                    if let Some(pool) = &opts.gemini_pool
                        && !isolated
                        && let Some(ev) = pool.record_failure(
                            &cand.key,
                            cand.key_index,
                            &cand.model,
                            &failure,
                            now_unix(),
                            tz,
                        )
                    {
                        let next_cand = next_cand();
                        log_gemini_switch(&ev.summary, &cand.model, next_cand, opts.allow_failover);
                        if opts.allow_failover && next_cand.is_some() {
                            continue 'cand;
                        }
                        let final_failure = if next_cand.is_none() {
                            pool.all_exhausted_failure(&all_keys, &models, now_unix(), tz)
                        } else {
                            failure
                        };
                        log::warn!("Gemini: {} | Что делать: {}", final_failure.detail, final_failure.action);
                        self.set_failure(final_failure.clone());
                        return Err(final_failure.detail);
                    }
                    self.set_failure(failure.clone());
                    return Err(err);
                }
            };

            let start = crate::gemini::live_setup(
                &cand.model,
                voice,
                if isolated { "" } else { &p.voice_fallback },
                &format!("{instructions}\n{context}{}", crate::rules::model_note(&cand.model)),
                &settings.language,
                &defs,
                search,
            );
            let mut socket = socket;
            self.check_prompt_access()?;
            if let Err(err) = send(&mut socket, start).await {
                let failure = classify("gemini", Stage::Connect, &err, None, vpn_blocked());
                self.set_failure(failure);
                return Err(err);
            }

            // Ждём setupComplete или мгновенный отказ по квоте/ключу (WS Close 1011 / error) до старта разговора.
            match wait_gemini_setup(&mut socket, &cand.key).await {
                Ok(()) => {
                    if !isolated && let Some(pool) = &opts.gemini_pool {
                        pool.record_success(&cand.key, &cand.model);
                    }
                    self.dialog.set_model(&cand.model);
                    if attempt_idx > 0 {
                        log::info!(
                            "Gemini: переключение сработало -> ключ #{} ({}), модель {}",
                            cand.key_index + 1,
                            cand.tail,
                            cand.model
                        );
                    }
                    if cand.key != settings.gemini_key
                        && let Some(store) = &opts.store
                    {
                        let new_key = cand.key.clone();
                        let _ = store.update(|s| -> Result<(), std::io::Error> {
                            if s.gemini_keys.contains(&new_key) {
                                s.gemini_key = new_key;
                            }
                            Ok(())
                        });
                    }
                    let _ = ready.try_send(Ok(()));
                    return self
                        .drive_socket(
                            socket,
                            &cand.key,
                            &cand.model,
                            None,
                            tools,
                            defs,
                            ready,
                            commands,
                            if isolated { None } else { opts.gemini_pool.as_ref().map(|p| (p.clone(), cand.key_index)) },
                            Some(true),
                            None,
                            tz,
                            &vpn_blocked,
                        )
                        .await;
                }
                Err((ws_code, err_msg)) => {
                    // квоту съел поиск Google, а не модель: тот же ключ и модель, но без поиска
                    if search && crate::gemini::is_quota_error(&err_msg) {
                        crate::gemini::block_search(&cand.model);
                        search = false;
                        continue;
                    }
                    // код языка не подошёл модели: тот же ключ и модель, но без него
                    if crate::gemini::is_language_error(&err_msg) && crate::gemini::relax_language(&cand.model, &settings.language) {
                        continue;
                    }
                    let failure = classify("gemini", Stage::Connect, &err_msg, ws_code, vpn_blocked());
                    if let Some(pool) = &opts.gemini_pool
                        && !isolated
                        && let Some(ev) = pool.record_failure(
                            &cand.key,
                            cand.key_index,
                            &cand.model,
                            &failure,
                            now_unix(),
                            tz,
                        )
                    {
                        let next_cand = next_cand();
                        log_gemini_switch(&ev.summary, &cand.model, next_cand, opts.allow_failover);
                        if opts.allow_failover && next_cand.is_some() {
                            continue 'cand;
                        }
                        let final_failure = if next_cand.is_none() {
                            pool.all_exhausted_failure(&all_keys, &models, now_unix(), tz)
                        } else {
                            failure
                        };
                        log::warn!("Gemini: {} | Что делать: {}", final_failure.detail, final_failure.action);
                        self.set_failure(final_failure.clone());
                        return Err(final_failure.detail);
                    }
                    self.set_failure(failure);
                    return Err(err_msg);
                }
            }
            }
        }

        if isolated {
            let failure = classify("gemini", Stage::Connect, "Нет доступной пары ключа и модели Gemini", None, false);
            self.set_failure(failure.clone());
            return Err(failure.detail);
        }
        let failure = opts
            .gemini_pool
            .as_ref()
            .map(|pool| pool.all_exhausted_failure(&all_keys, &models, now_unix(), tz))
            .unwrap_or_else(|| classify("gemini", Stage::Connect, "Не удалось открыть сессию Gemini", None, false));
        self.set_failure(failure.clone());
        Err(failure.detail)
    }

    #[allow(clippy::too_many_arguments)]
    async fn drive_socket(
        &self,
        mut socket: Link,
        key: &str,
        model: &str,
        initial_send: Option<Value>,
        tools: Option<Arc<Tools>>,
        defs: Vec<Value>,
        ready: SyncSender<Result<(), String>>,
        commands: &mut tokio::sync::mpsc::Receiver<String>,
        gemini_ctx: Option<(Arc<GeminiPool>, usize)>,
        already_started: Option<bool>,
        initial_input_rate: Option<u64>,
        tz: &jiff::tz::TimeZone,
        vpn_blocked: &impl Fn() -> bool,
    ) -> Result<(), String> {
        self.check_prompt_access()?;
        if let Some(start) = initial_send {
            if let Err(err) = send(&mut socket, start).await {
                self.set_failure(classify(&self.id, Stage::Connect, &err, None, vpn_blocked()));
                return Err(err);
            }
        }
        let trace = self.dialog.trace.as_ref();
        if let Some(t) = trace { t.mark("запрос сессии отправлен"); }
        let gemini = self.id == "gemini";
        // Send the real-time stream every 40 ms. Drain up to 160 ms per tick
        // while catching up with speech captured during setup.
        const TICK_MS: u64 = 40;
        const SAMPLES_PER_TICK: usize = crate::audio::MIC_RATE as usize * TICK_MS as usize / 1000;
        let max_samples_per_tick = max_samples_per_tick(&self.id, SAMPLES_PER_TICK);
        let mut started = already_started.unwrap_or(false);
        let mut tasks = tokio::task::JoinSet::<(String, String, String, Value)>::new();
        let music_loading = Arc::new(AtomicUsize::new(0));
        let _music_guard = MusicLoadGuard { tools: tools.clone(), pending: music_loading.clone(), who: self.id.clone() };
        let mut interval = tokio::time::interval(Duration::from_millis(TICK_MS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut handles = std::collections::HashMap::<String, RunningTool>::new();
        let mut seen = std::collections::HashSet::new();
        let mut pending_calls = Vec::<Value>::new();
        let mut backend = BackendWork::default();
        let mut music_turn = crate::music::MusicTurnTracker::default();
        let mut music_turn_id = 0i64;
        let mut up = jarvis_dsp::audio::Upsampler::new(3);
        let mut phase = 0;
        let mut speaking = false;
        let mut replies = LiveReplies::default();
        let mut gemini_turn_id = 0i64;
        let mut gemini_turn_grounded = false;
        let mut gemini_turn_interrupted = false;
        let mut gemini_nudged_turn = 0i64;
        let mut gemini_calls = GeminiCalls::default();
        let mut batch = ToolBatch::default();
        let mut diag = SessionDiag::new(
            &self.id,
            initial_input_rate.unwrap_or(if matches!(self.id.as_str(), "grok" | "elevenlabs") {
                24_000
            } else {
                16_000
            }),
        );
        loop {
            tokio::select! {
                biased;
                result = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(t) = trace { t.mark("завершение инструмента"); }
                    self.dialog.working(-1);
                    let (name, args, outcome, value) = match result.ok_or("Вызов инструмента завершился")? {
                        Ok(item) => item,
                        Err(e) if e.is_cancelled() => {
                            if tasks.is_empty() && !self.dialog.stop_requested()
                                && let Some(message) = batch.finish() {
                                send(&mut socket, message).await?;
                            }
                            continue;
                        }
                        Err(e) => return Err(e.to_string()),
                    };
                    self.check_prompt_access()?;
                    let id = if gemini { value.get("id") } else { value.pointer("/item/call_id") };
                    let id = id.and_then(Value::as_str).unwrap_or_default();
                    // abort() can race completion. Ignore an already finished result
                    // when the provider withdrew its call before we joined it.
                    let Some(running) = handles.remove(id) else {
                        if tasks.is_empty() && !self.dialog.stop_requested()
                            && let Some(message) = batch.finish() {
                            send(&mut socket, message).await?;
                        }
                        continue;
                    };
                    let turn_id = self.dialog.utterance().0;
                    if turn_id != music_turn_id {
                        music_turn = crate::music::MusicTurnTracker::default();
                        music_turn_id = turn_id;
                    }
                    music_turn.observe_tool(&name, &args, &outcome);
                    if tasks.is_empty() && self.dialog.user_turns()==1
                        && matches!(name.as_str(),"set_lamp" | "set_speaker_volume" | "get_speaker_volume" | "bluetooth" | "schedule" | "delayed_action" | "smart_home" | "alice_command")
                        && !outcome.starts_with("Команду обрабатывает") && !outcome.ends_with('?')
                        && !crate::music::wants_keep_talking(&self.dialog.utterance().1)
                    {
                        self.dialog.request_close_after_reply();
                    }
                    if self.dialog.stop_requested() {
                        return Ok(());
                    }
                    let mut value = value;
                    if tasks.is_empty()
                        && music_turn.should_close(&outcome)
                        && !crate::music::wants_keep_talking(&self.dialog.utterance().1)
                    {
                        self.dialog.on_bot_note(&outcome);
                        self.dialog.request_close_after_reply();
                        let short_hint = format!(
                            "{outcome} Музыка уже играет, разговор сразу закроется после твоего ответа. Если перед запуском ты уже сказал, что включаешь, не повторяйся — подтверди 1–2 словами (например: «Включил», «Готово», «Всё, сделал»), без повтора плейлиста, источника и названия трека и без вопросов."
                        );
                        if let Some(res_slot) = value.pointer_mut("/response/result") {
                            *res_slot = Value::String(short_hint);
                        } else if let Some(out_slot) = value.pointer_mut("/item/output") {
                            *out_slot = Value::String(short_hint);
                        }
                    }
                    match self.id.as_str() {
                        "gemini" => {
                            gemini_calls.complete(value);
                            gemini_calls.flush(&socket).await?;
                        }
                        "openai" | "elevenlabs" => {
                            send(&mut socket, value).await?;
                            batch.resume.insert(running.response);
                        }
                        _ => {
                            send(&mut socket, value).await?;
                            send(&mut socket, json!({"type":"response.create"})).await?;
                        }
                    }
                    if tasks.is_empty() && let Some(message) = batch.finish() {
                        send(&mut socket, message).await?;
                    }
                },
                Some(text) = commands.recv(), if started => {
                    if self.prompt_access.is_some() { continue; }
                    let value = match self.id.as_str() {
                        "gemini" => json!({"clientContent":{"turns":[{"role":"user","parts":[{"text":format!("Произнеси дословно: {text}")}]}],"turnComplete":true}}),
                        "grok" | "elevenlabs" => json!({"type":"conversation.item.create","item":{"type":"message","role":"user","content":[{"type":"input_text","text":format!("Произнеси дословно: {text}")}]}}),
                        _ => json!({"type":"session.commentary.append","delegation_id":null,"content":text}),
                    };
                    send(&mut socket, value).await?;
                    if matches!(self.id.as_str(), "grok" | "elevenlabs") {
                        send(&mut socket, json!({"type":"response.create"})).await?;
                    }
                },
                _ = interval.tick(), if started && (!gemini || tools.is_some() || self.prompt_access.is_some()) => {
                    self.check_prompt_access()?;
                    let mut pcm = take_mic(&mut self.pending.lock().unwrap(), max_samples_per_tick);
                    let padding = pcm.is_empty();
                    if padding {
                        pcm.resize(SAMPLES_PER_TICK, 0);
                    }
                    let has_signal = pcm.iter().any(|&s| s != 0);
                    let mic_samples = pcm.len();
                    self.dialog.sent_audio(&pcm);
                    if diag.input_rate == 24_000 {
                        let input = up.run(&pcm);
                        pcm = input.iter().skip(phase).step_by(2).copied().collect();
                        phase = (phase + input.len()) % 2;
                    }
                    diag.note_sent(pcm.len(), has_signal);
                    let data = B64.encode(pcm.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
                    let value = match self.id.as_str() {
                        "gemini" => json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":data}}}),
                        "grok" | "elevenlabs" => json!({"type":"input_audio_buffer.append","audio":data}),
                        _ => json!({"type":"session.input_audio.append","audio":data}),
                    };
                    self.check_prompt_access()?;
                    if let Err(err) = send(&mut socket, value).await {
                        self.set_failure(classify(&self.id, Stage::Stream, &err, None, vpn_blocked()));
                        return Err(err);
                    }
                    if let Some(t) = trace { t.sent(mic_samples, padding); }
                },
                message = socket.events.recv() => {
                    let Some(message) = message else { return Ok(()); };
                    let mut message = match message {
                        Ok(m) => m,
                        Err(err) => {
                            let st = if started { Stage::Stream } else { Stage::Connect };
                            self.set_failure(classify(&self.id, st, &err, None, vpn_blocked()));
                            return Err(err);
                        }
                    };
                    if let Some(close) = message["close"].as_str() {
                        let code = message["code"].as_u64().map(|c| c as u16);
                        let detail = close.replace(key, "***").chars().take(220).collect::<String>();
                        let abnormal = code.is_some_and(|c| c != 1000) || !detail.is_empty();
                        if !started || abnormal {
                            let msg = if detail.is_empty() {
                                format!("{} закрыл голосовое соединение (код {})", self.id, code.unwrap_or(1006))
                            } else {
                                format!("{}: {detail}", self.id)
                            };
                            let st = if started { Stage::Stream } else { Stage::Connect };
                            let failure = classify(&self.id, st, &msg, code, vpn_blocked());
                            if let Some((pool, key_idx)) = &gemini_ctx
                                && let Some(ev) = pool.record_failure(key, *key_idx, model, &failure, now_unix(), tz)
                            {
                                log::warn!("Gemini (во время разговора): {}", ev.summary);
                            }
                            self.set_failure(failure);
                            return Err(msg);
                        }
                        return Ok(());
                    }
                    let event = message["event"].take();
                    if gemini && let Some(ids) = event.pointer("/toolCallCancellation/ids").and_then(Value::as_array) {
                        for id in ids.iter().filter_map(Value::as_str) {
                            if let Some(running) = handles.remove(id) {
                                running.abort.abort();
                            }
                        }
                        // Withdraw all IDs before flushing, including already completed siblings.
                        gemini_calls.cancel(ids);
                        if !self.dialog.stop_requested() {
                            gemini_calls.flush(&socket).await?;
                        }
                    }
                    if let Some(id) = failed_response(&event) {
                        handles.retain(|_, running| running.response != id);
                        batch.resume.remove(id);
                        pending_calls.retain(|call| call["response_id"] != id);
                    }
                    let kind = event["type"].as_str().unwrap_or("");
                    // Тип события приходит от провайдера и может содержать произвольный текст.
                    diag.note_event(if self.prompt_access.is_some() { "" } else { kind });
                    if event.get("setupComplete").is_some() || ["session.started", "session.updated", "session.created"].contains(&kind) {
                        if let Some(rate) = negotiated_input_rate(&event) {
                            diag.input_rate = rate;
                        }
                        if !started {
                            started = true;
                            if let Some(t) = trace { t.mark("сессия готова"); }
                            if self.id == "openai" {
                                let max_buf = 4 * crate::audio::MIC_RATE as usize;
                                let mut pending = self.pending.lock().unwrap();
                                if let Some(t) = trace {
                                    t.emit("очередь микрофона", format_args!("buffer_ms={} dropped_ms={}",
                                        pending.len()/16, pending.len().saturating_sub(max_buf)/16));
                                }
                                if pending.len() > max_buf {
                                    let drop_n = pending.len() - max_buf;
                                    pending.drain(..drop_n);
                                }
                            }
                            let _ = ready.try_send(Ok(()));
                        }
                        continue;
                    }
                    if kind == "error" || event.get("error").is_some() {
                        let message = event
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("Провайдер отклонил голосовую сессию");
                        let msg: String = message.replace(key, "***").chars().take(240).collect();
                        if self.id == "openai" && started && live_error_is_minor(&event) {
                            if self.prompt_access.is_none() {
                                log::warn!("openai: {msg}");
                            }
                            continue;
                        }
                        let st = if started { Stage::Stream } else { Stage::Connect };
                        let failure = classify(&self.id, st, &msg, None, vpn_blocked());
                        if let Some((pool, key_idx)) = &gemini_ctx
                            && let Some(ev) = pool.record_failure(key, *key_idx, model, &failure, now_unix(), tz)
                        {
                            log::warn!("Gemini (ошибка сессии): {}", ev.summary);
                        }
                        self.set_failure(failure);
                        return Err(msg);
                    }
                    if ["session.closed"].contains(&kind) {
                        return Ok(());
                    }
                    let cur_turn = self.dialog.bot_turn_snapshot().0;
                    if cur_turn != 0 && cur_turn != gemini_turn_id {
                        gemini_turn_id = cur_turn;
                        gemini_turn_grounded = false;
                        gemini_turn_interrupted = false;
                    }
                    if let Some(t) = trace {
                        match kind {
                            "input_audio_buffer.speech_started" => t.mark("провайдер заметил начало речи"),
                            "input_audio_buffer.speech_stopped" => t.mark("провайдер заметил конец речи"),
                            "response.created" => t.mark("провайдер начал ответ"),
                            "session.output_audio.done" => t.mark("конец аудио от модели"),
                            _ => {}
                        }
                    }
                    if self.speech_started(kind, &mut replies) {
                        diag.speech_started += 1;
                        if self.id == "openai" { speaking = false; }
                    }
                    if self.id != "openai" && should_interrupt_on_event(kind, speaking, &event) {
                        if self.prompt_access.is_none() {
                            log::info!("{}: сервер оборвал ответ ({})", self.id, if kind.is_empty() { "interrupted" } else { kind });
                        }
                        // Gemini ends the interrupted turn on the wire. Muting until a
                        // transcript arrives can swallow the next short reply entirely.
                        if gemini {
                            self.finish_gemini_audio();
                        } else {
                            self.dialog.mute();
                        }
                        self.interrupted.store(true, Ordering::SeqCst);
                        speaking = false;
                        gemini_turn_interrupted = true;
                    }
                    if kind == "response.created" {
                        self.dialog.unmute();
                    }
                    if matches!(
                        kind,
                        "session.input_transcript.delta"
                            | "conversation.item.input_audio_transcription.delta"
                            | "conversation.item.input_audio_transcription.completed"
                    ) {
                        diag.transcripts += 1;
                        if kind.ends_with("completed") {
                            self.dialog.on_user_final(event["transcript"].as_str().unwrap_or(""));
                            self.dialog.unmute();
                        } else {
                            self.dialog.on_user(event["delta"].as_str().unwrap_or(""));
                        }
                    }
                    if ["session.output_transcript.delta", "response.audio_transcript.delta", "response.output_audio_transcript.delta"].contains(&kind) {
                        self.dialog.on_bot(event["delta"].as_str().unwrap_or(""));
                    }
                    if ["session.output_audio.delta", "response.audio.delta", "response.output_audio.delta"].contains(&kind) {
                        diag.audio_chunks += 1;
                        if self.id != "openai" || replies.accept(response_id(&event)) {
                            self.audio(event["delta"].as_str().unwrap_or("")).await?;
                            speaking = true;
                        }
                    }
                    if let Some(content) = event.get("serverContent") {
                        if let Some(text) = content.pointer("/inputTranscription/text").and_then(Value::as_str) {
                            self.dialog.on_user(text);
                        }
                        if let Some(text) = content.pointer("/outputTranscription/text").and_then(Value::as_str) {
                            self.dialog.on_bot(text);
                        }
                        let (turn_id, bot_text) = self.dialog.bot_turn_snapshot();
                        if turn_id != 0 && turn_id != gemini_turn_id {
                            gemini_turn_id = turn_id;
                            gemini_turn_grounded = false;
                            gemini_turn_interrupted = false;
                        }
                        if content.get("groundingMetadata").is_some() {
                            log::debug!("Gemini Live: получены результаты поиска");
                            gemini_turn_grounded = true;
                            let turn_id = self.dialog.utterance().0;
                            if turn_id != music_turn_id {
                                music_turn = crate::music::MusicTurnTracker::default();
                                music_turn_id = turn_id;
                            }
                            music_turn.note_other();
                        }
                        for part in content.pointer("/modelTurn/parts")
                            .filter(|_| content["interrupted"] != true)
                            .and_then(Value::as_array).into_iter().flatten() {
                            if let Some(data) = part.pointer("/inlineData/data").and_then(Value::as_str) {
                                self.audio(data).await?;
                                speaking = true;
                            }
                        }
                        if content["turnComplete"].as_bool() == Some(true) {
                            gemini_turn_interrupted |= self.finish_gemini_audio();
                            let has_wire_tool_calls = event
                                .pointer("/toolCall/functionCalls")
                                .and_then(Value::as_array)
                                .is_some_and(|calls| !calls.is_empty());
                            let nudge = self.prompt_access.is_none()
                                && self.id == "gemini"
                                && tasks.is_empty()
                                && !has_wire_tool_calls
                                && !gemini_turn_interrupted
                                && !gemini_turn_grounded
                                && !self.dialog.close_after_reply_requested()
                                && !self.dialog.close_requested()
                                && self.dialog.user_turns() > 0
                                && turn_id != 0
                                && turn_id != gemini_nudged_turn
                                && !self.dialog.tool_called_on_turn(turn_id)
                                && is_empty_promise_reply(&bot_text);
                            if nudge {
                                gemini_nudged_turn = turn_id;
                                log::info!(
                                    "gemini: пустое обещание без вызова инструмента («{}») — дожимаю ответ",
                                    bot_text.chars().take(80).collect::<String>()
                                );
                                self.dialog.touch();
                                send(
                                    &mut socket,
                                    json!({
                                        "clientContent": {
                                            "turns": [{
                                                "role": "user",
                                                "parts": [{
                                                    "text": "Ты пообещал сейчас проверить или выполнить запрос, но не вызвал ни одного инструмента и не дал ответ. Если нужные показатели уже есть в списке Home Assistant или контексте — сразу назови их без новых вступлений. Если нужен инструмент (home_assistant, play_music, pc_control и др.) — вызови его прямо сейчас молча, не повторяя «секунду»."
                                                }]
                                            }],
                                            "turnComplete": true
                                        }
                                    }),
                                )
                                .await?;
                            } else {
                                self.finish_gemini_turn(has_wire_tool_calls);
                            }
                        }
                    }
                    if kind == "session.delegation.created" {
                        self.dialog.note_tool_call();
                    }
                    if (self.prompt_access.is_none() || tools.is_some()) && let Some(delta) = backend.step(&event) {
                        if let Some(t) = trace { t.mark(if delta > 0 { "старт запроса к основной модели" } else { "запрос к основной модели завершён" }); }
                        self.dialog.working(delta);
                    }
                    let mut calls = vec![];
                    if kind == "response.event" && event["event"]["type"] == "response.output_item.done" && event["event"]["item"]["type"] == "function_call" {
                        let mut item = event["event"]["item"].clone();
                        if !item["response_id"].is_string() {
                            item["response_id"] = event["event"]["response_id"].clone();
                        }
                        calls.push(item);
                    }
                    if kind == "response.function_call_arguments.done" {
                        if self.id == "elevenlabs" {
                            if pending_calls.len() >= 32 {
                                return Err("Слишком много вызовов инструментов".into());
                            }
                            if !pending_calls.iter().any(|c| c["call_id"] == event["call_id"]) {
                                pending_calls.push(event.clone());
                            }
                        } else {
                            calls.push(event.clone());
                        }
                    }
                    if self.id == "elevenlabs" && kind == "response.done" {
                        calls = take_eleven_calls(&mut pending_calls, &event);
                    }
                    calls.extend(event.pointer("/toolCall/functionCalls").and_then(Value::as_array).cloned().unwrap_or_default());
                    let mut group = Vec::new();
                    for call in calls {
                        if tasks.len() >= 16 {
                            return Err("Слишком много вызовов инструментов".into());
                        }
                        let call_id = call[if self.id == "gemini" { "id" } else { "call_id" }].as_str().unwrap_or("").to_string();
                        if call_id.is_empty() || call_id.len() > 256 {
                            return Err("Нет ID голосового инструмента".into());
                        }
                        if !seen.insert(call_id.clone()) {
                            continue;
                        }
                        if seen.len() > 1024 {
                            return Err("Слишком много инструментов в разговоре".into());
                        }
                        let Some(tools) = tools.clone() else { continue };
                        let id = self.id.clone();
                        let declared = defs.iter().any(|d| d["name"] == call["name"]);
                        let missing = (!declared).then(|| missing_tool(call["name"].as_str().unwrap_or_default(), &defs));
                        let dialog = self.dialog.clone();
                        let can_delegate = dialog.can_delegate();
                        let turn = dialog.user_turn_snapshot();
                        let turn_id = turn.turn_id;
                        let arguments = call["arguments"].as_str().map(str::to_string).unwrap_or_else(|| call["args"].to_string());
                        let volume = declared && crate::tools::volume_tool(call["name"].as_str().unwrap_or_default(), &arguments);
                        let mark_call = declared && !volume && !matches!(call["name"].as_str(),Some("schedule" | "set_lamp" | "delayed_action"));
                        if mark_call && can_delegate {
                            self.dialog.note_tool_call();
                        }
                        if let Some(t) = trace { t.mark("вызов инструмента"); }
                        self.dialog.working(1);
                        let music_loading = music_loading.clone();
                        let response_id = call["response_id"].as_str().unwrap_or_default().to_owned();
                        let (cancel, cancelled) = tokio::sync::oneshot::channel();
                        let handle = tasks.spawn(async move {
                            let name = call["name"].as_str().unwrap_or("").to_owned();
                            if !can_delegate && !dialog.wait_for_plugin_reply(turn.has_recent_input).await {
                                let result = "Человек ещё не ответил. Ничего не выполняй до его ответа.".to_owned();
                                let payload = match id.as_str() {
                                    "gemini" => json!({"id":call["id"],"name":name,"response":{"result":result}}),
                                    _ => tool_output(&id, &call["call_id"], &result),
                                };
                                return (name, String::new(), result, payload);
                            }
                            if !can_delegate && mark_call { dialog.note_tool_call(); }
                            let vacuum = crate::tools::ha_starts_cleaning(&name, &arguments);
                            if tools.prompt_access().is_none() {
                                log::info!("{id}: модель вызвала инструмент {name} {}", arguments.chars().take(160).collect::<String>());
                            }
                            let limit = match name.as_str() { "play_music" => 35, "ask_gemini_agent" => 100, _ => 15 };
                            let music = declared && name == "play_music";
                            if music {
                                music_loading.fetch_add(1, Ordering::SeqCst);
                            }
                            // Keep reading the websocket while waiting for the end of the phrase.
                            // Taking the cloud claim before this point could create a second timer
                            // here while the full request is being delivered to the named speaker.
                            let mut missing_vacuum_request = false;
                            let volume_reply = if volume {
                                let reply = tools.taken_by_speaker(&name, &arguments).await;
                                if reply.is_none() { dialog.note_tool_call(); }
                                reply
                            } else { None };
                            let local = if declared && (vacuum || matches!(name.as_str(), "schedule" | "set_lamp" | "delayed_action")) {
                                let mut turn = dialog.user_turn_snapshot();
                                for _ in 0..32 {
                                    if !turn.text.is_empty() && (turn.user_finalized || turn.turn_complete
                                        || turn.since_last_user_chunk >= Duration::from_millis(750)) { break; }
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                    turn = dialog.user_turn_snapshot();
                                }
                                if vacuum && (turn.text.trim().is_empty() || (!turn.user_finalized && !turn.turn_complete
                                    && turn.since_last_user_chunk < Duration::from_millis(750))) {
                                    missing_vacuum_request = true;
                                    false
                                } else if (turn_id != 0 && turn.turn_id != turn_id) || tools.speaker_handles(&turn.text) {
                                    true
                                } else if matches!(name.as_str(), "schedule" | "delayed_action") {
                                    let key = serde_json::from_str::<Value>(&arguments).unwrap_or_default().to_string();
                                    !dialog.claim_cloud_schedule(key)
                                } else {
                                    dialog.note_tool_call();
                                    false
                                }
                            } else { false };
                            let result = if missing_vacuum_request {
                                "Не удалось расслышать команду целиком. Уборка не запущена. Уточни, где убрать.".to_owned()
                            } else if local || (volume && turn_id != 0 && dialog.user_turn_snapshot().turn_id != turn_id) {
                                "Команду обрабатывает колонка. Не повторяй действие и не озвучивай подтверждение.".to_string()
                            } else if let Some(reply) = volume_reply {
                                reply
                            } else if declared {
                                match dialog.deferred.native_until(
                                    tokio::time::timeout(Duration::from_secs(limit), tools.call(&name, &arguments)),
                                    async move { let _ = cancelled.await; },
                                ).await {
                                    Ok(result) => result,
                                    Err(_) => {
                                        if name == "play_music" {
                                            tools.cancel_loading_music().await;
                                        }
                                        "Инструмент не ответил вовремя".into()
                                    }
                                }
                            } else {
                                missing.unwrap_or_default()
                            };
                            if music {
                                music_loading.fetch_sub(1, Ordering::SeqCst);
                            }
                            if tools.prompt_access().is_none() {
                                log::info!("{id}: инструмент {name} → {}", result.chars().take(160).collect::<String>());
                            }
                            let payload = match id.as_str() {
                                "gemini" => json!({"id":call["id"],"name":name,"response":{"result":result}}),
                                _ => tool_output(&id, &call["call_id"], &result),
                            };
                            (name, arguments, result, payload)
                        });
                        if gemini {
                            group.push(call_id.clone());
                        }
                        handles.insert(call_id, RunningTool { response: response_id, abort: handle, _cancel: cancel });
                    }
                    gemini_calls.register(group, tokio::time::Instant::now());
                    if speaking && ["session.output_audio.done", "response.done"].contains(&kind) {
                        speaking = false;
                    }
                }
                // Все результаты готовы, а соседних вызовов больше не пришло: отправляем.
                // Выражение вычисляется и при выключенной ветке, отсюда unwrap_or_else.
                _ = tokio::time::sleep_until(gemini_calls.settle_at().unwrap_or_else(tokio::time::Instant::now)),
                    if gemini_calls.settle_at().is_some() && !self.dialog.stop_requested() => {
                    gemini_calls.flush(&socket).await?;
                }
            }
        }
    }

    fn finish_gemini_turn(&self, has_wire_tool_calls: bool) {
        // В том же сообщении следом идут вызовы. Пока они не обработаны,
        // single_reply не должен закрыть разговор между обещанием и результатом.
        if !has_wire_tool_calls {
            self.dialog.provider_turn_complete();
        }
    }

    fn speech_started(&self, kind: &str, replies: &mut LiveReplies) -> bool {
        if kind != "input_audio_buffer.speech_started"
            && !(self.id == "openai" && kind == "session.input_audio.speech_started")
        {
            return false;
        }
        self.dialog.confirmed_speech(std::time::Instant::now());
        // Audio and speech events come from the same socket task. response.done
        // can precede playback by seconds. Do not drain frames from the next reply.
        if self.id == "openai" && replies.interrupt() {
            self.output.lock().unwrap().interrupt();
        }
        true
    }

    fn finish_gemini_audio(&self) -> bool {
        std::mem::take(&mut *self.gemini_audio.lock().unwrap()) == GeminiAudio::Discarding
    }

    async fn audio(&self, data: &str) -> Result<(), String> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Ok(());
        }
        if data.len() > MAX_PCM_B64 {
            return Err(format!("Слишком большой кусок PCM ({} КБ)", data.len() / 1024));
        }
        let bytes = B64.decode(data).map_err(|_| "Неверный голосовой PCM")?;
        if bytes.len() % 2 != 0 {
            return Err("Неверный голосовой PCM".into());
        }
        if bytes.is_empty() {
            return Ok(());
        }
        if let Some(trace) = &self.dialog.trace {
            let audible = bytes.chunks_exact(2).any(|v| !(-600..=600).contains(&i16::from_le_bytes([v[0], v[1]])));
            trace.received(bytes.len()/2, audible);
        }
        // A GPT-Live connection keeps sending PCM during silence. Only speech
        // should extend the idle timeout. Still forward every sample to the player.
        if self.id != "openai" || live_audio_active(&bytes) {
            self.dialog.heard_voice();
        }
        let output = self.output.lock().unwrap().tx.clone();
        if let Some(output) = output {
            for bytes in bytes.chunks(2400) {
                let mut pcm = bytes
                    .chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]]))
                    .collect();
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                loop {
                    if self.cancelled.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    // Синхронизируем проверку и отправку с потоком микрофона.
                    // После сброса очереди ни один старый фрагмент не должен запустить плеер.
                    let sent = if self.id == "gemini" {
                        let mut state = self.gemini_audio.lock().unwrap();
                        if *state == GeminiAudio::Discarding {
                            return Ok(());
                        }
                        *state = GeminiAudio::Streaming;
                        output.try_send(pcm)
                    } else if self.id == "openai" {
                        self.output.lock().unwrap().send(pcm)
                    } else {
                        output.try_send(pcm)
                    };
                    match sent {
                        Ok(()) => break,
                        Err(TrySendError::Full(pending)) if tokio::time::Instant::now() < deadline => pcm = pending,
                        Err(TrySendError::Full(_)) => return Err("Динамик не успевает принять голос".into()),
                        Err(TrySendError::Disconnected(_)) => return Ok(()),
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
        Ok(())
    }
}

// Only labelled audio can be rejected as a late retransmission. An unlabelled
// delta may start a new reply immediately, with no silent gap or response.created.
#[derive(Default)]
struct LiveReplies {
    active: bool,
    current: Option<String>,
    cancelled: std::collections::VecDeque<String>,
}

impl LiveReplies {
    fn accept(&mut self, id: Option<&str>) -> bool {
        // Keep identifiers bounded even if a custom endpoint sends a large value.
        let id = id.filter(|id| !id.is_empty() && id.len() <= 256);
        if id.is_some_and(|id| self.cancelled.iter().any(|old| old == id)) {
            return false;
        }
        self.active = true;
        if id != self.current.as_deref() {
            self.current = id.map(str::to_owned);
        }
        true
    }

    fn interrupt(&mut self) -> bool {
        if let Some(id) = self.current.take() {
            if self.cancelled.len() == 8 { self.cancelled.pop_front(); }
            self.cancelled.push_back(id);
        }
        std::mem::take(&mut self.active)
    }
}

struct RunningTool {
    response: String,
    abort: tokio::task::AbortHandle,
    // Removing the entry signals the deferred receiver without aborting tools.
    _cancel: tokio::sync::oneshot::Sender<()>,
}

// Gemini speaks after a tool response, so one model turn gets one response.
// Gemini 4 Live sends the calls of a turn as separate toolCall messages, so a
// group stays open for a moment and takes the calls that follow (#500). A later
// turn gets its own group and is never blocked behind a slow earlier call.
// A closed pending group has at least one outstanding task (limit 16).
const GEMINI_CALL_SETTLE: Duration = Duration::from_millis(200);

#[derive(Default)]
struct GeminiCalls {
    groups: Vec<GeminiGroup>,
}

struct GeminiGroup {
    calls: Vec<GeminiCall>,
    open_until: tokio::time::Instant,
}

struct GeminiCall {
    id: String,
    reply: Option<Value>,
}

impl GeminiCalls {
    fn register(&mut self, ids: Vec<String>, now: tokio::time::Instant) {
        if ids.is_empty() {
            return;
        }
        let calls = ids.into_iter().map(|id| GeminiCall { id, reply: None });
        let open_until = now + GEMINI_CALL_SETTLE;
        match self.groups.last_mut().filter(|group| now < group.open_until) {
            Some(group) => {
                group.calls.extend(calls);
                group.open_until = open_until;
            }
            None => self.groups.push(GeminiGroup { calls: calls.collect(), open_until }),
        }
    }

    fn complete(&mut self, reply: Value) {
        let mut calls = self.groups.iter_mut().flat_map(|group| &mut group.calls);
        if let Some(call) = calls.find(|call| reply["id"] == call.id) {
            call.reply = Some(reply);
        }
    }

    fn cancel(&mut self, ids: &[Value]) {
        self.groups.retain_mut(|group| {
            group.calls.retain(|call| !ids.iter().any(|id| id.as_str() == Some(call.id.as_str())));
            !group.calls.is_empty()
        });
    }

    /// Когда отправлять ответ, который уже собран и только ждёт соседних вызовов.
    fn settle_at(&self) -> Option<tokio::time::Instant> {
        self.groups.iter()
            .filter(|group| group.calls.iter().all(|call| call.reply.is_some()))
            .map(|group| group.open_until)
            .min()
    }

    fn take_ready(&mut self, now: tokio::time::Instant) -> Option<Value> {
        let i = self.groups.iter()
            .position(|g| now >= g.open_until && g.calls.iter().all(|c| c.reply.is_some()))?;
        let replies: Vec<_> = self.groups.remove(i).calls.into_iter().filter_map(|c| c.reply).collect();
        Some(json!({"toolResponse":{"functionResponses":replies}}))
    }

    async fn flush(&mut self, socket: &Link) -> Result<(), String> {
        while let Some(message) = self.take_ready(tokio::time::Instant::now()) {
            let count = message["toolResponse"]["functionResponses"].as_array().map_or(0, Vec::len);
            send(socket, message).await?;
            log::info!("gemini: tool_response sent={count} pending_groups={}", self.groups.len());
        }
        Ok(())
    }
}

#[derive(Default)]
struct ToolBatch {
    resume: std::collections::HashSet<String>,
}

impl ToolBatch {
    fn finish(&mut self) -> Option<Value> {
        if self.resume.is_empty() { return None; }
        self.resume.clear();
        Some(json!({"type":"response.create"}))
    }
}

fn response_id(event: &Value) -> Option<&str> {
    event["response"]["id"].as_str().or_else(|| event["response_id"].as_str()).filter(|id| !id.is_empty())
}

fn failed_response(event: &Value) -> Option<&str> {
    let v = if event["type"] == "response.event" { &event["event"] } else { event };
    match v["type"].as_str()? {
        "response.cancelled" | "response.canceled" | "response.failed" | "response.incomplete" => response_id(v),
        "response.done" if matches!(v["response"]["status"].as_str(),
            Some("cancelled" | "canceled" | "failed" | "incomplete")) => response_id(v),
        _ => None,
    }
}

// Older ElevenLabs events may not include a response id. Keep the original
// single-batch behaviour only for unassociated calls.
fn take_eleven_calls(pending: &mut Vec<Value>, event: &Value) -> Vec<Value> {
    let id = response_id(event);
    let ok = matches!(event["response"]["status"].as_str(), None | Some("completed"));
    let mut calls = Vec::new();
    pending.retain(|call| {
        if let (Some(a), Some(b)) = (id, response_id(call)) && a != b { return true; }
        if ok { calls.push(call.clone()); }
        false
    });
    calls
}

/// Живая модель OpenAI по ключу API, если в профиле не выбрана другая.
fn live_audio_active(bytes:&[u8]) -> bool {
    bytes.chunks_exact(2).any(|v| i16::from_le_bytes([v[0],v[1]]).unsigned_abs()>80)
}

pub const LIVE_MODEL: &str = "gpt-live-1.2";

/// Ответ инструмента. У GPT-Live своё имя события: `conversation.item.create` она отвергает и закрывает разговор (#209).
fn tool_output(provider: &str, call_id: &Value, output: &str) -> Value {
    let kind = if provider == "openai" { "response.item.create" } else { "conversation.item.create" };
    json!({"type":kind,"item":{"type":"function_call_output","call_id":call_id,"output":output}})
}

/// Ошибка GPT-Live, после которой сервер продолжает разговор.
fn live_error_is_minor(event: &Value) -> bool {
    matches!(
        event.pointer("/error/code").and_then(Value::as_str),
        Some("responses_validation_failed" | "tool_outputs_required" | "function_call_outputs_required" | "immutable_field_update")
    )
}

/// Какие ответы бэкенда GPT-Live ещё готовятся. После результата инструмента приходит новый ответ уже без
/// `session.delegation.created`, поэтому считаем по их ID, а не по событиям.
#[derive(Default)]
struct BackendWork(std::collections::HashSet<String>);

impl BackendWork {
    /// На сколько изменилось число ответов в работе.
    fn step(&mut self, event: &Value) -> Option<i32> {
        let inner = &event["event"];
        let id = |v: &Value| v.as_str().unwrap_or("").to_string();
        match event["type"].as_str()? {
            "session.delegation.created" => {
                let delegation = &event["delegation"];
                let response = if delegation["response_id"].is_string() { &delegation["response_id"] } else { &event["response_id"] };
                self.0.insert(id(response)).then_some(1)
            }
            "response.event" => match inner["type"].as_str()? {
                "response.created" => {
                    let response = id(&inner["response"]["id"]);
                    // Делегирование пришло без ID ответа: это он и есть.
                    if self.0.remove("") {
                        self.0.insert(response);
                        return None;
                    }
                    self.0.insert(response).then_some(1)
                }
                "response.completed" | "response.failed" | "response.cancelled" | "response.incomplete" => {
                    (self.0.remove(&id(&inner["response"]["id"])) || self.0.remove("")).then_some(-1)
                }
                _ => None,
            },
            _ => None,
        }
    }
}

/// Предел одного аудиособытия в base64. Grok после вызова инструмента присылает
/// ответ одним куском на несколько секунд, а прежние 128 000 символов (~2 с при 24 кГц)
/// обрывали фразу. Дальше кусок всё равно режется по 2400 байт, так что ~3 минуты звука
/// здесь только защита от мусора, а не от памяти динамика.
const MAX_PCM_B64: usize = 8 * 1024 * 1024;

fn is_eleven_policy_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("prohibited uses policy")
        || lower.contains("submit a request to appeal")
        || lower.contains("content policy")
        || (lower.contains("violate") && lower.contains("policy"))
}

async fn wait_eleven_setup(socket: &mut Link, key: &str) -> Result<Option<u64>, (Option<u16>, String)> {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(10), socket.events.recv())
            .await
            .map_err(|_| (None, "ElevenLabs не ответил на setup вовремя".to_string()))?;
        let Some(msg) = msg else {
            return Err((None, "ElevenLabs закрыл соединение до начала разговора".into()));
        };
        let mut msg = msg.map_err(|e| (None, e))?;
        if let Some(close) = msg["close"].as_str() {
            let code = msg["code"].as_u64().map(|c| c as u16);
            let detail: String = close.replace(key, "***").chars().take(220).collect();
            let text = if detail.is_empty() {
                format!(
                    "elevenlabs закрыл голосовое соединение до начала разговора (код {})",
                    code.unwrap_or(1006)
                )
            } else {
                format!("elevenlabs: {detail}")
            };
            return Err((code, text));
        }
        let event = msg["event"].take();
        let kind = event["type"].as_str().unwrap_or("");
        if ["session.created", "session.started", "session.updated"].contains(&kind) {
            return Ok(negotiated_input_rate(&event));
        }
        if kind == "error" || event.get("error").is_some() {
            let message = event
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("ElevenLabs отклонил голосовую сессию");
            let text: String = message.replace(key, "***").chars().take(240).collect();
            return Err((None, format!("elevenlabs: {text}")));
        }
    }
}

async fn wait_gemini_setup(socket: &mut Link, key: &str) -> Result<(), (Option<u16>, String)> {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(10), socket.events.recv())
            .await
            .map_err(|_| (None, "Gemini не ответил на setup вовремя".to_string()))?;
        let Some(msg) = msg else {
            return Err((None, "Gemini закрыл соединение до начала разговора".into()));
        };
        let mut msg = msg.map_err(|e| (None, e))?;
        if let Some(close) = msg["close"].as_str() {
            let code = msg["code"].as_u64().map(|c| c as u16);
            let detail: String = close.replace(key, "***").chars().take(220).collect();
            let text = if detail.is_empty() {
                format!("gemini закрыл голосовое соединение до начала разговора (код {})", code.unwrap_or(1006))
            } else {
                format!("gemini: {detail}")
            };
            return Err((code, text));
        }
        let event = msg["event"].take();
        if event.get("setupComplete").is_some() {
            return Ok(());
        }
        if event["type"].as_str() == Some("error") || event.get("error").is_some() {
            let message = event
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("Gemini отклонил голосовую сессию");
            let text: String = message.replace(key, "***").chars().take(240).collect();
            return Err((None, format!("gemini: {text}")));
        }
    }
}

fn log_gemini_switch(
    summary: &str,
    current_model: &str,
    next: Option<&crate::gemini_pool::Candidate>,
    allow_failover: bool,
) {
    if !allow_failover {
        log::warn!("Gemini: {summary}.");
        return;
    }
    match next {
        Some(n) if n.model == current_model => {
            log::warn!(
                "Gemini: {summary}. Переключаюсь на ключ #{} ({}).",
                n.key_index + 1,
                n.tail
            );
        }
        Some(n) => {
            log::warn!(
                "Gemini: {summary}. Свободных ключей на {current_model} нет, перехожу на {} (ключ #{} {}).",
                n.model,
                n.key_index + 1,
                n.tail
            );
        }
        None => {
            log::warn!("Gemini: {summary}. Свободных ключей и отмеченных моделей больше нет.");
        }
    }
}

struct SessionDiag {
    id: String,
    started_at: std::time::Instant,
    input_rate: u64,
    sent_chunks: u64,
    nonzero_chunks: u64,
    sent_samples: u64,
    events_in: u64,
    speech_started: u64,
    transcripts: u64,
    audio_chunks: u64,
    first_event_ms: Option<u128>,
    seen_kinds: Vec<String>,
}

impl SessionDiag {
    fn new(id: &str, input_rate: u64) -> Self {
        Self {
            id: id.to_owned(),
            started_at: std::time::Instant::now(),
            input_rate,
            sent_chunks: 0,
            nonzero_chunks: 0,
            sent_samples: 0,
            events_in: 0,
            speech_started: 0,
            transcripts: 0,
            audio_chunks: 0,
            first_event_ms: None,
            seen_kinds: Vec::new(),
        }
    }

    fn note_sent(&mut self, samples: usize, nonzero: bool) {
        self.sent_chunks += 1;
        self.sent_samples += samples as u64;
        if nonzero {
            self.nonzero_chunks += 1;
        }
    }

    fn note_event(&mut self, kind: &str) {
        self.events_in += 1;
        if self.first_event_ms.is_none() {
            self.first_event_ms = Some(self.started_at.elapsed().as_millis());
        }
        if !kind.is_empty() && self.seen_kinds.len() < 12 && !self.seen_kinds.iter().any(|k| k == kind) {
            self.seen_kinds.push(kind.to_owned());
        }
    }
}

impl Drop for SessionDiag {
    fn drop(&mut self) {
        if self.id != "gemini" && self.sent_chunks > 0 && self.audio_chunks == 0 {
            log::info!(
                "{}: сессия завершилась без аудиоответа (mic_rate={}, session_rate={}, кадров={}, ненулевых={}, сэмплов={}, событий={}, первое={} мс, speech_started={}, транскриптов={}, типы=[{}])",
                self.id,
                crate::audio::MIC_RATE,
                self.input_rate,
                self.sent_chunks,
                self.nonzero_chunks,
                self.sent_samples,
                self.events_in,
                self.first_event_ms.map_or_else(|| "-".into(), |ms| ms.to_string()),
                self.speech_started,
                self.transcripts,
                self.seen_kinds.join(", "),
            );
        }
    }
}

fn negotiated_input_rate(event: &Value) -> Option<u64> {
    let rate = event
        .pointer("/session/audio/input/format/rate")
        .or_else(|| event.pointer("/session/audio/format/rate"))
        .and_then(Value::as_u64)?;
    matches!(rate, 16_000 | 24_000).then_some(rate)
}

fn should_interrupt_on_event(kind: &str, speaking: bool, event: &Value) -> bool {
    (kind == "input_audio_buffer.speech_started" && speaking)
        || event.pointer("/serverContent/interrupted").and_then(Value::as_bool) == Some(true)
}

fn is_empty_promise_reply(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 140
        || trimmed.contains('?')
        || trimmed.chars().any(|c| c.is_ascii_digit())
    {
        return false;
    }
    let norm = trimmed.to_lowercase().replace('ё', "е");
    const DONE_OR_ANSWER: &[&str] = &[
        "включил", "выключил", "сделал", "готово", "открыл", "закрыл", "поставил", "запустил",
        "остановил", "нашел", "проверил", "посмотрел", "глянул", "не нашел", "не получ", "не могу",
        "не удал", "ошибк", "недоступ", "нет данных", "нет инф", "онлайн", "офлайн", "оффлайн",
        "в сети", "не в сети", "градус", "процент", "мегабит", "гигабайт", "слушаю", "на связи",
        "тут", "че хотел", "чего хотел",
    ];
    if DONE_OR_ANSWER.iter().any(|m| norm.contains(m)) {
        return false;
    }
    const PROMISE_VERBS: &[&str] = &[
        "гляну", "проверю", "посмотрю", "поищу", "проверяю", "смотрю", "ищу", "узнаю", "уточню",
        "чекну", "подберу", "найду", "врублю", "врубаю", "включу", "включаю", "поставлю", "запущу",
    ];
    if PROMISE_VERBS.iter().any(|v| norm.contains(v)) {
        return true;
    }
    const SHORT_STALL: &[&str] = &["секунд", "минутк", "момент", "подожди", "погоди"];
    trimmed.chars().count() <= 32 && SHORT_STALL.iter().any(|w| norm.contains(w))
}

fn eleven_session(profile: &Profile, language: &str, instructions: &str, tools: &[Value]) -> Value {
    let model = match profile.live_model.as_str() {
        "eleven_realtime_v1_max" => "eleven_realtime_v1_max",
        _ => "eleven_realtime_v1_mini",
    };
    let voice = if profile.tts_voice.is_empty() {
        "brian"
    } else {
        &profile.tts_voice
    };
    let lang = if language.trim().is_empty() { "ru" } else { language.trim() };
    json!({"type":"realtime","model":model,"instructions":instructions,"output_modalities":["audio"],"tools":tools,"max_duration_seconds":600,
        "audio":{"input":{"format":{"type":"audio/pcm","rate":24000},"transcription":{"language":lang},"turn_detection":{"type":"semantic_vad","eagerness":"medium","create_response":true,"interrupt_response":true}},"output":{"format":{"type":"audio/pcm"},"voice":voice}}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_to_a_tool_that_was_not_given_gets_a_useful_answer() {
        let defs = [json!({"name": "play_music"}), json!({"type": "function", "name": "internet_search"})];
        let other = missing_tool("google_search", &defs);
        assert!(other.contains("internet_search"), "{other}");
        let none = missing_tool("google_search", &defs[..1]);
        assert!(none.contains("не вызывай") && none.contains("по памяти"), "{none}");
        let unknown = missing_tool("make_coffee", &defs);
        assert!(unknown.contains("нет") && !unknown.contains("Поиск"), "{unknown}");
    }

    #[test]
    fn isolated_gemini_selects_one_available_pair() {
        let path = std::env::temp_dir().join(format!("jarvis-prompt-pool-{}.json", crate::settings::rand_hex(6)));
        let pool = GeminiPool::load(path.clone());
        let keys = vec!["first-key".to_string(), "second-key".to_string()];
        let models = vec!["first-model".to_string(), "second-model".to_string()];
        let now = now_unix();
        let failure = classify("gemini", Stage::Connect, "HTTP 429 [retry=45s, quota=PerMinute]", None, false);
        let tz = jiff::tz::TimeZone::UTC;
        pool.record_failure(&keys[0], 0, &models[0], &failure, now, &tz).unwrap();
        let candidates = gemini_candidates(&keys, &keys[0], &models, Some(&pool), false, now);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].key, keys[1]);
        assert_eq!(candidates[0].model, models[0]);
        pool.record_failure(&keys[1], 1, &models[0], &failure, now, &tz).unwrap();
        let candidates = gemini_candidates(&keys, &keys[0], &models, Some(&pool), false, now);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].key, keys[0]);
        assert_eq!(candidates[0].model, models[1]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn live_silence_is_not_voice_activity() {
        assert!(!super::live_audio_active(&[0; 3200]));
        assert!(!super::live_audio_active(&(-80i16).to_le_bytes()));
        assert!(super::live_audio_active(&(-81i16).to_le_bytes()));
        assert!(super::live_audio_active(&i16::MIN.to_le_bytes()));
    }

    #[test]
    fn live_voice_preserves_builtin_names_and_wraps_custom_ids() {
        let profile = Profile::default();
        for (voice, expected) in [("marin", json!("marin")), ("voice_example", json!({"id": "voice_example"}))] {
            let start = isolated_openai_start(&profile, "gpt-live-1.1", voice, "Test");
            assert_eq!(start["session"]["audio"]["output"]["voice"], expected);
        }
    }

    #[test]
    fn isolated_cloud_setup_has_no_tools_or_profile_prompt() {
        let mut p = Profile::default();
        p.web_search = true;
        p.prompt = "private-profile-prompt".into();
        p.gemini_agent_id = "private-agent".into();
        let instructions = "Говори коротко.";
        let openai = isolated_openai_start(&p, "live", "voice", instructions);
        assert_eq!(openai["session"]["instructions"], instructions);
        assert_eq!(openai["delegation"]["responses"]["instructions"], instructions);
        assert_eq!(openai["delegation"]["responses"]["tools"], json!([]));
        assert_eq!(openai["delegation"]["responses"]["tool_choice"], "none");
        let grok = grok_session(instructions, "voice", &[]);
        assert_eq!(grok["session"]["instructions"], instructions);
        assert_eq!(grok["session"]["tools"], json!([]));
        let gemini = crate::gemini::live_setup("model", "Kore", "", instructions, "ru", &[], false);
        assert_eq!(gemini["setup"]["systemInstruction"]["parts"][0]["text"], instructions);
        assert!(gemini["setup"].get("tools").is_none());
        let eleven = eleven_session(&p, "ru", instructions, &[]);
        assert_eq!(eleven["instructions"], instructions);
        assert_eq!(eleven["tools"], json!([]));
        for config in [openai, grok, gemini, eleven] {
            let encoded = config.to_string();
            assert!(!encoded.contains("private-profile-prompt"));
            assert!(!encoded.contains("private-agent"));
            assert!(!encoded.contains("web_search"));
            assert!(!encoded.contains("googleSearch"));
        }
    }

    #[tokio::test]
    async fn revoked_prompt_discards_pending_microphone_audio() {
        let host = Host::new(std::env::temp_dir(), crate::plugins::Hooks::default());
        let access = PromptAccess::new(&host, "missing", Default::default());
        let voice = Voice {
            id: "openai".into(),
            dialog: Arc::new(Dialog::new(Arc::new(Journal::default()), "openai", "test")),
            rt: tokio::runtime::Handle::current(),
            pending: Mutex::new(vec![1, 2, 3]),
            output: Mutex::default(),
            audio: Mutex::default(),
            ready: Mutex::default(),
            commands: tokio::sync::mpsc::channel(1).0,
            cancelled: AtomicBool::new(false),
            close: tokio::sync::Notify::new(),
            interrupted: AtomicBool::new(false),
            gemini_audio: Mutex::default(),
            last_failure: Mutex::default(),
            mic_level: Default::default(),
            prompt_access: Some(access),
        };
        assert!(voice.check_prompt_access().is_err());
        voice.feed(&[4, 5, 6]);
        assert!(voice.pending.lock().unwrap().is_empty());
        assert!(voice.say("команда").is_err());
    }

    #[test]
    fn gemini_independent_turn_can_finish_while_probe_is_pending() {
        let t = tokio::time::Instant::now();
        let later = t + Duration::from_secs(2);
        let mut calls = GeminiCalls::default();
        calls.register(vec!["slow".into()], t);
        calls.register(vec!["mood".into()], later);
        let mood = json!({"id":"mood","name":"show_mood","response":{"result":"ok"}});
        calls.complete(mood.clone());
        let done = later + GEMINI_CALL_SETTLE;
        assert_eq!(calls.take_ready(done), Some(json!({"toolResponse":{"functionResponses":[mood]}})));
        assert!(calls.take_ready(done).is_none());
        let probe = json!({"id":"slow","name":"dialog_probe","response":{"result":"data"}});
        calls.complete(probe.clone());
        assert_eq!(calls.take_ready(done), Some(json!({"toolResponse":{"functionResponses":[probe]}})));
        assert!(calls.take_ready(done).is_none());
    }

    #[test]
    fn gemini_parallel_siblings_reply_once_in_request_order() {
        let t = tokio::time::Instant::now();
        let done = t + GEMINI_CALL_SETTLE;
        let mut calls = GeminiCalls::default();
        calls.register(vec![], t);
        calls.register(vec!["a".into(), "b".into()], t);
        calls.complete(json!({"id":"b"}));
        assert!(calls.take_ready(done).is_none());
        calls.complete(json!({"id":"a"}));
        assert_eq!(calls.take_ready(done).unwrap()["toolResponse"]["functionResponses"], json!([{"id":"a"},{"id":"b"}]));
        assert!(calls.take_ready(done).is_none());
    }

    /// #500: Gemini 4 Live присылает по toolCall на каждый вызов одного хода.
    #[test]
    fn gemini_calls_sent_one_by_one_in_a_turn_reply_once() {
        let t = tokio::time::Instant::now();
        let ms = Duration::from_millis;
        let mut calls = GeminiCalls::default();
        calls.register(vec!["a".into()], t);
        calls.complete(json!({"id":"a"}));
        // Первый результат готов раньше, чем пришли соседние вызовы: ждём.
        assert!(calls.take_ready(t + ms(10)).is_none());
        assert_eq!(calls.settle_at(), Some(t + GEMINI_CALL_SETTLE));
        calls.register(vec!["b".into()], t + ms(50));
        calls.register(vec!["c".into()], t + ms(100));
        calls.complete(json!({"id":"b"}));
        assert_eq!(calls.settle_at(), None);
        // Окно прошло, но один инструмент ещё работает.
        assert!(calls.take_ready(t + ms(500)).is_none());
        calls.complete(json!({"id":"c"}));
        assert_eq!(calls.take_ready(t + ms(2000)).unwrap()["toolResponse"]["functionResponses"],
            json!([{"id":"a"},{"id":"b"},{"id":"c"}]));
        assert!(calls.groups.is_empty());
        assert_eq!(calls.settle_at(), None);
    }

    #[test]
    fn cancelled_gemini_call_does_not_strand_or_replay_the_rest_of_the_batch() {
        let t = tokio::time::Instant::now();
        let later = t + Duration::from_secs(2);
        let done = later + GEMINI_CALL_SETTLE;
        let mut calls = GeminiCalls::default();
        calls.register(vec!["first".into(), "second".into(), "third".into()], t);
        calls.register(vec!["other".into()], later);
        calls.complete(json!({"id":"first"}));
        calls.complete(json!({"id":"second"}));
        calls.cancel(&[json!("third"),json!("second"),json!("unknown")]);
        assert_eq!(calls.take_ready(done).unwrap()["toolResponse"]["functionResponses"], json!([{"id":"first"}]));
        calls.cancel(&[json!("other")]);
        calls.complete(json!({"id":"other"}));
        assert!(calls.take_ready(done).is_none());
        assert!(calls.groups.is_empty());
    }

    #[test]
    fn eleven_waits_for_matching_success_and_drops_cancelled_calls() {
        let mut pending = vec![json!({"response_id":"a","call_id":"1"}),json!({"response_id":"b","call_id":"2"})];
        for id in ["a","b"] {
            let event = json!({"type":"response.done","response":{"id":id,"status":if id=="a" {"cancelled"} else {"completed"}}});
            let calls = take_eleven_calls(&mut pending, &event);
            if id == "a" {
                assert!(calls.is_empty());
                assert_eq!(pending.len(),1);
                assert_eq!(failed_response(&event),Some("a"));
            } else {
                assert!(pending.is_empty());
                assert_eq!(calls[0]["call_id"],"2");
                assert_eq!(failed_response(&event),None);
            }
        }
        pending.push(json!({"call_id":"3"}));
        assert!(take_eleven_calls(&mut pending,&json!({"type":"response.done","response":{"status":"failed"}})).is_empty());
        assert!(pending.is_empty());
    }

    #[test]
    fn only_a_failed_response_cancels_its_own_continuation() {
        let mut batch = ToolBatch::default();
        batch.resume.extend(["a".to_owned(),"b".to_owned()]);
        let event = json!({"type":"response.event","event":{"type":"response.cancelled","response":{"id":"a"}}});
        batch.resume.remove(failed_response(&event).unwrap());
        assert_eq!(batch.finish(),Some(json!({"type":"response.create"})));
        assert!(batch.finish().is_none());
        assert_eq!(failed_response(&json!({"type":"response.failed","response_id":"b"})),Some("b"));
        assert_eq!(failed_response(&json!({"type":"response.completed","response_id":"c"})),None);
        for id in ["grok", "elevenlabs"] {
            let value = tool_output(id, &json!("abc"), "result");
            assert_eq!(value["type"], "conversation.item.create");
            assert_eq!(value["item"]["call_id"], "abc");
        }
    }

    #[test]
    fn live_tool_results_use_the_live_event() {
        let id = json!("call_1");
        let live = tool_output("openai", &id, "Включил");
        assert_eq!(live["type"], "response.item.create");
        assert_eq!(live["item"], json!({"type":"function_call_output","call_id":"call_1","output":"Включил"}));
        assert_eq!(tool_output("grok", &id, "")["type"], "conversation.item.create");
        assert!(live_error_is_minor(&json!({"type":"error","error":{"code":"tool_outputs_required"}})));
        assert!(!live_error_is_minor(&json!({"type":"error","error":{"message":"Invalid value"}})));
    }

    #[test]
    fn live_backend_stays_busy_until_the_answer_after_a_tool() {
        let mut work = BackendWork::default();
        let inner = |kind: &str, id: &str| json!({"type":"response.event","delegation_id":"d","event":{"type":kind,"response":{"id":id}}});
        assert_eq!(work.step(&json!({"type":"session.delegation.created","delegation":{"id":"d","response_id":"r1"}})), Some(1));
        assert_eq!(work.step(&inner("response.created", "r1")), None);
        assert_eq!(work.step(&inner("response.completed", "r1")), Some(-1));
        assert_eq!(work.step(&inner("response.completed", "r1")), None);
        assert_eq!(work.step(&inner("response.created", "r2")), Some(1), "продолжение после инструмента");
        assert_eq!(work.step(&inner("response.completed", "r2")), Some(-1));
        // Делегирование без ID ответа не считаем дважды.
        assert_eq!(work.step(&json!({"type":"session.delegation.created","delegation":{"id":"e"}})), Some(1));
        assert_eq!(work.step(&inner("response.created", "r3")), None);
        assert_eq!(work.step(&inner("response.failed", "r3")), Some(-1));
        assert!(work.0.is_empty());
    }

    #[test]
    fn quiet_microphone_is_raised_by_the_wake_word_level() {
        // 2 с комнаты и 0,7 с слова; громкость в RMS.
        let record = |room: f32, voice: f32| -> Vec<i16> {
            (0..43_200).map(|i| {
                let level = if i < 32_000 { room } else { voice };
                ((i as f32 * 0.07).sin() * level * std::f32::consts::SQRT_2) as i16
            }).collect()
        };
        assert!((quiet_mic_gain(&record(2.0, 250.0)).unwrap() - 10.0).abs() < 0.5);
        assert_eq!(quiet_mic_gain(&record(80.0, 4000.0)), Some(1.0), "громкий микрофон не трогаем");
        assert_eq!(quiet_mic_gain(&record(60.0, 90.0)), None, "шум без голоса");
        assert_eq!(quiet_mic_gain(&record(2.0, 60.0)), Some(20.0), "предел");
        // Без начала записи (играл отклик) мерка — первая фраза; найденное усиление больше не меняется.
        let mut level = MicLevel::default();
        let quiet = record(2.0, 250.0);
        assert_eq!(level.gain("test", &quiet[..32_000]), 1.0);
        for chunk in quiet[32_000..].chunks(320) { level.gain("test", chunk); }
        let gain = level.gain("test", &[0; 320]);
        assert!(gain > 8.0, "{gain}");
        assert_eq!(level.gain("test", &record(80.0, 4000.0)), gain);
    }

    #[test]
    fn eleven_config_preserves_voice_instructions_and_tools() {
        let p = Profile {
            live_model: "eleven_realtime_v1_max".into(),
            tts_voice: "custom-voice".into(),
            ..Default::default()
        };
        let config = eleven_session(&p, "ru", "Jarvis", &[json!({"type":"function","name":"test"})]);
        assert_eq!(config["model"], p.live_model);
        assert_eq!(config["audio"]["output"]["voice"], p.tts_voice);
        assert_eq!(config["audio"]["input"]["format"]["rate"], 24000);
        assert_eq!(config["tools"][0]["name"], "test");
        assert_eq!(config["instructions"], "Jarvis");
    }

    fn test_voice(id: &str) -> Voice {
        let (tx, rx) = sync_channel(4);
        Voice {
            id: id.into(),
            dialog: Arc::new(Dialog::new(Arc::new(Journal::default()), id, "test")),
            rt: tokio::runtime::Handle::current(),
            pending: Mutex::default(),
            output: Mutex::new(ReplyAudio { tx: Some(tx), ..Default::default() }),
            audio: Mutex::new(Some(rx)),
            ready: Mutex::default(),
            commands: tokio::sync::mpsc::channel(1).0,
            cancelled: AtomicBool::new(false),
            close: tokio::sync::Notify::new(),
            interrupted: AtomicBool::new(false),
            gemini_audio: Mutex::default(),
            last_failure: Mutex::default(),
            mic_level: Default::default(),
            prompt_access: None,
        }
    }

    #[tokio::test]
    async fn gemini_single_reply_waits_for_the_result_of_calls_in_the_same_message() {
        let v = test_voice("gemini");
        v.dialog.on_user("Который час?");
        v.dialog.on_bot("Сейчас проверю");
        v.finish_gemini_turn(true);
        assert!(!v.dialog.is_turn_complete());
        v.dialog.working(1);
        v.dialog.working(-1);
        assert!(v.dialog.awaiting_tool_reply());
        v.finish_gemini_turn(true);
        assert!(v.dialog.awaiting_tool_reply());
        assert!(!v.dialog.is_turn_complete());
        v.dialog.on_bot("Уже восемь");
        v.finish_gemini_turn(false);
        assert!(v.dialog.is_turn_complete());
        assert!(!v.dialog.awaiting_tool_reply());
    }

    #[tokio::test]
    async fn live_interrupt_preserves_fresh_audio_and_rejects_late_ids() {
        for kind in ["input_audio_buffer.speech_started", "session.input_audio.speech_started"] {
            let voice = test_voice("openai");
            let out = voice.take_audio().unwrap();
            let mut replies = LiveReplies::default();
            assert!(voice.speech_started(kind, &mut replies));
            assert!(!voice.cut_pending());
            assert!(replies.accept(Some("old")));
            voice.audio(&B64.encode([1, 0])).await.unwrap();
            voice.audio(&B64.encode([2, 0])).await.unwrap();
            let mut frame = Ok(out.try_recv().unwrap());
            assert!(voice.speech_started(kind, &mut replies));
            assert!(voice.cut_pending());
            assert!(replies.accept(Some("new")));
            voice.audio(&B64.encode([3, 0])).await.unwrap();
            assert!(!replies.accept(Some("old")));
            assert!(voice.cut_output(&out, &mut frame));
            assert!(frame.is_err());
            assert!(!voice.interrupted());
            let mut fresh = Ok(out.try_recv().unwrap());
            assert!(!voice.cut_output(&out, &mut fresh));
            assert_eq!(fresh.unwrap(), [3]);
            assert!(voice.speech_started(kind, &mut replies));
            assert!(replies.accept(None));
            voice.audio(&B64.encode([4, 0])).await.unwrap();
            let mut fresh = Ok(out.try_recv().unwrap());
            assert!(voice.cut_output(&out, &mut fresh));
            assert_eq!(fresh.unwrap(), [4]);
        }
        let other = test_voice("gemini");
        assert!(!other.speech_started("session.input_audio.speech_started", &mut LiveReplies::default()));
        assert!(!other.cut_pending());
    }

    #[tokio::test]
    async fn gemini_local_onset_stops_streaming_and_discards_late_audio() {
        let voice = test_voice("gemini");
        let out = voice.take_audio().unwrap();
        voice.dialog.on_user("Вопрос");
        voice.dialog.on_bot("Ответ");
        voice.audio(&B64.encode([1, 0])).await.unwrap();
        assert_eq!(out.try_recv().unwrap(), [1]);
        voice.speech_onset();
        assert!(voice.interrupted(), "local speech must stop playback before turnComplete");
        assert!(!voice.interrupted());
        voice.audio(&B64.encode([2, 0])).await.unwrap();
        assert!(out.try_recv().is_err(), "late PCM restarted the old answer");
        voice.speech_onset();
        assert!(!voice.interrupted());
        assert!(voice.finish_gemini_audio());
        voice.dialog.provider_turn_complete();
        // Не ждём расшифровки новой фразы, она может прийти позже звука.
        voice.audio(&B64.encode([3, 0])).await.unwrap();
        assert_eq!(out.try_recv().unwrap(), [3]);
        assert!(!voice.dialog.muted());
    }

    #[tokio::test]
    async fn music_does_not_cut_a_reply_that_is_still_coming() {
        let voice = test_voice("gemini");
        let out = voice.take_audio().unwrap();
        voice.dialog.on_user("Вопрос");
        voice.dialog.on_bot("Ответ");
        voice.audio(&B64.encode([1, 0])).await.unwrap();
        voice.speech_onset_over_music();
        assert!(!voice.interrupted(), "под музыку ответ обрывает только сервер");
        voice.audio(&B64.encode([2, 0])).await.unwrap();
        assert_eq!(out.try_iter().flatten().collect::<Vec<_>>(), [1, 2]);
        voice.dialog.provider_turn_complete();
        voice.speech_onset_over_music();
        assert!(voice.interrupted(), "сервер закончил: хвост в плеере сбрасываем, как раньше");
    }

    #[tokio::test]
    async fn gemini_interrupt_discards_pcm_waiting_for_queue_space() {
        let voice = test_voice("gemini");
        let out = voice.take_audio().unwrap();
        // Четыре пакета заполняют очередь. Пятый ждёт, пока плеер освободит место.
        let data = B64.encode(vec![1; 5 * 2400]);
        let writing = voice.audio(&data);
        tokio::pin!(writing);
        tokio::select! {
            biased;
            _ = &mut writing => panic!("the fifth packet should still be pending"),
            _ = tokio::task::yield_now() => {}
        }
        voice.speech_onset();
        assert!(voice.interrupted());
        assert_eq!(out.try_iter().count(), 4);
        writing.await.unwrap();
        assert!(out.try_recv().is_err());
    }

    #[tokio::test]
    async fn gemini_raises_a_quiet_voice_by_the_wake_word_but_less_over_the_reply() {
        let tone = |amp: f32, n: usize| -> Vec<i16> { (0..n).map(|i| (amp * (i as f32 * 0.3).sin()) as i16).collect() };
        let rms = |pcm: &[i16]| (pcm.iter().map(|&v| f32::from(v).powi(2)).sum::<f32>() / pcm.len() as f32).sqrt();
        let mut wake = tone(2.0, 16_000);
        wake.extend(tone(176.0, 8_000)); // голос издалека: RMS около 125 после +12 дБ
        let phrase = tone(176.0, 1_600);
        let sent = |voice: &Voice| rms(&std::mem::take(&mut *voice.pending.lock().unwrap()));

        let voice = test_voice("gemini");
        voice.feed_over_reply(&wake);
        assert_eq!(voice.mic_gain(), None, "по остатку ответа громкость не меряется");
        voice.pending.lock().unwrap().clear();
        voice.calibrate_mic(&wake);
        assert!(voice.pending.lock().unwrap().is_empty(), "слово активации модели не уходит");
        assert!(voice.mic_gain().is_some_and(|gain| gain > GEMINI_MIC_GAIN));
        voice.feed_over_reply(&phrase);
        assert!((sent(&voice) / rms(&phrase) - GEMINI_GAIN_OVER_REPLY).abs() < 0.1);
        voice.feed_over_reply_unboosted(&phrase);
        assert!((sent(&voice) / rms(&phrase) - 1.0).abs() < 0.05);
        voice.feed(&phrase);
        assert!((sent(&voice) / rms(&phrase) - GEMINI_MIC_GAIN).abs() < 0.3);

        let loud = test_voice("gemini");
        wake.truncate(16_000);
        wake.extend(tone(6_000.0, 8_000));
        loud.calibrate_mic(&wake);
        loud.feed(&phrase);
        assert_eq!(*loud.pending.lock().unwrap(), phrase, "громкий голос не трогаем");

        let other = test_voice("openai");
        other.calibrate_mic(&wake);
        other.feed(&phrase);
        assert_eq!(*other.pending.lock().unwrap(), phrase);
    }

    #[tokio::test]
    async fn local_onset_does_not_stop_other_providers() {
        let voice = test_voice("openai");
        voice.audio(&B64.encode([1, 0])).await.unwrap();
        voice.speech_onset();
        assert!(!voice.interrupted());
        assert!(!voice.needs_settled_playback());
    }

    #[tokio::test]
    async fn gemini_onset_after_turn_complete_discards_buffered_reply_without_muting_next_turn() {
        let voice = test_voice("gemini");
        voice.dialog.on_user("Вопрос");
        voice.dialog.on_bot("Ответ");
        voice.speech_onset();
        assert!(!voice.interrupted());
        voice.dialog.provider_turn_complete();
        voice.speech_onset();
        assert!(voice.interrupted());
        assert!(!voice.interrupted());
        voice.dialog.on_user("А дальше?");
        assert!(!voice.dialog.muted());
        voice.speech_onset();
        assert!(!voice.interrupted());
    }

    #[test]
    fn grok_hears_a_quiet_microphone() {
        // На тихом микрофоне Grok за всю сессию ни разу не прислал speech_started: порог по умолчанию 0,85.
        assert!(boosts_quiet_mic("grok") && boosts_quiet_mic("elevenlabs"));
        assert!(!boosts_quiet_mic("gemini") && !boosts_quiet_mic("openai"));
        let start = grok_session("Ты Джарвис", "Ara", &[json!({"type":"function","name":"lights"})]);
        let session = &start["session"];
        assert_eq!(session["turn_detection"], json!({"type":"server_vad","threshold":0.5}));
        assert_eq!(session["voice"], "Ara");
        assert_eq!(session["instructions"], "Ты Джарвис");
        assert_eq!(session["tools"][0]["name"], "lights");
        assert_eq!(session["audio"]["input"]["format"]["rate"], 24000);
    }

    #[test]
    fn speech_started_does_not_mute_initial_turn_before_model_speaks() {
        let ev = json!({"type": "input_audio_buffer.speech_started"});
        assert!(!should_interrupt_on_event("input_audio_buffer.speech_started", false, &ev));
        assert!(should_interrupt_on_event("input_audio_buffer.speech_started", true, &ev));
        let gemini_intr = json!({"serverContent": {"interrupted": true}});
        assert!(should_interrupt_on_event("", false, &gemini_intr));
        assert_eq!(
            negotiated_input_rate(&json!({"type":"session.created","session":{"audio":{"input":{"format":{"type":"audio/pcm","rate":16000}}}}})),
            Some(16_000)
        );
        assert_eq!(
            negotiated_input_rate(&json!({"type":"session.created","session":{"audio":{"input":{"format":{"type":"audio/pcm","rate":24000}}}}})),
            Some(24_000)
        );
    }

    #[test]
    fn openai_pacing_stays_within_realtime_limit() {
        let per_tick = 16_000 * 40 / 1000;
        let openai = max_samples_per_tick("openai", per_tick);
        assert!(openai > per_tick && openai * 10 <= per_tick * 12, "openai={openai}");
        assert_eq!(max_samples_per_tick("gemini", per_tick), per_tick * 4);
    }

    #[test]
    fn empty_promise_detection_catches_stalled_fillers_only() {
        assert!(is_empty_promise_reply("Секунду, сейчас проверю показатели сети и твоего сервака."));
        assert!(is_empty_promise_reply("Секунду, гляну показатели твоих железок."));
        assert!(is_empty_promise_reply("Секунду, гляну показатели сети."));
        assert!(is_empty_promise_reply("Секунду, сейчас гляну показатели твоих железок."));
        assert!(is_empty_promise_reply("Секунду."));

        assert!(!is_empty_promise_reply(""));
        assert!(!is_empty_promise_reply("На роутере 0.16 мегабита, сервак 76 градусов."));
        assert!(!is_empty_promise_reply("Включил."));
        assert!(!is_empty_promise_reply("Готово."));
        assert!(!is_empty_promise_reply("На связи. Чё хотел?"));
        assert!(!is_empty_promise_reply("Проверил, всё чисто."));
        assert!(!is_empty_promise_reply("Не нашёл."));
        assert!(!is_empty_promise_reply("Какой именно сервер проверить?"));
    }

    #[test]
    fn grok_tool_reply_chunk_fits_pcm_limit() {
        // 10 с PCM16 24 кГц после get_weather, как в отчёте со Станции 2.
        let ten_seconds_b64 = (24_000 * 2 * 10usize).div_ceil(3) * 4;
        assert!(ten_seconds_b64 > 128_000);
        assert!(ten_seconds_b64 <= MAX_PCM_B64);
    }

    #[test]
    fn eleven_policy_error_detection_matches_only_policy_rejections() {
        assert!(is_eleven_policy_error(
            "elevenlabs: Agent prompt and/or first message seems to violate Prohibited Uses Policy. Agent owner can submit a request to appeal."
        ));
        assert!(is_eleven_policy_error("Request rejected due to content policy"));
        assert!(!is_eleven_policy_error("Нет соединения с провайдером: ошибка TLS-соединения"));
        assert!(!is_eleven_policy_error("elevenlabs ответил 401: invalid api key"));
    }
}

struct Link {
    provider: Runtime,
    id: Value,
    events: tokio::sync::mpsc::Receiver<Result<Value, String>>,
    receiver: tokio::task::JoinHandle<()>,
}

impl Link {
    async fn open(provider: Runtime, key: &str, session: Value) -> Result<Self, String> {
        let opened = provider
            .request("live.open", json!({"key":key,"session":session}), Duration::from_secs(20))
            .await?;
        let id = opened["id"].clone();
        let (tx, events) = tokio::sync::mpsc::channel(12);
        let receiver = tokio::spawn({
            let provider = provider.clone();
            let id = id.clone();
            async move {
                loop {
                    let reply = provider
                        .request("live.recv", json!({"id":id}), Duration::from_secs(15))
                        .await;
                    match reply {
                        Ok(value) if value.is_null() => break,
                        Ok(value) if value["idle"] == true => continue,
                        _ => {}
                    }
                    let end = reply.is_err();
                    if tx.send(reply).await.is_err() || end {
                        break;
                    }
                }
            }
        });
        Ok(Self {
            provider,
            id,
            events,
            receiver,
        })
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.receiver.abort();
        let provider = self.provider.clone();
        let id = self.id.clone();
        tokio::spawn(async move {
            let _ = provider.notify("live.close", json!({"id":id})).await;
        });
    }
}

async fn send(socket: &Link, value: Value) -> Result<(), String> {
    socket
        .provider
        .request("live.send", json!({"id":socket.id,"event":value}), Duration::from_secs(5))
        .await
        .map(|_| ())
}

impl Voice {
    fn queue(&self, pcm: &[i16], gain: f32) {
        let mut pending = self.pending.lock().unwrap();
        if gain > 1.0 {
            queue_mic(&mut pending, &louder(pcm, gain));
        } else {
            queue_mic(&mut pending, pcm);
        }
    }
}

impl Session for Voice {
    fn cut_pending(&self) -> bool {
        self.id == "openai" && self.output.lock().unwrap().cut.is_some()
    }

    fn cut_output(&self, out: &Receiver<Vec<i16>>, frame: &mut Result<Vec<i16>, std::sync::mpsc::RecvTimeoutError>) -> bool {
        self.id == "openai" && self.output.lock().unwrap().consume(out, frame)
    }

    fn out_boost(&self) -> f64 {
        if self.id == "elevenlabs" { 0.35 } else { 1.0 }
    }
    fn feed(&self, pcm: &[i16]) {
        if self.prompt_revoked() {
            self.pending.lock().unwrap().clear();
            return;
        }
        let gain = match self.id.as_str() {
            "gemini" => self.mic_level.lock().unwrap().gain("Gemini", pcm).min(GEMINI_MIC_GAIN),
            id if boosts_quiet_mic(id) => self.mic_level.lock().unwrap().gain(id, pcm),
            _ => 1.0,
        };
        self.queue(pcm, gain);
    }
    fn feed_over_reply(&self, pcm: &[i16]) {
        if self.id == "gemini" {
            // Громкость здесь не мерим: в звуке может быть остаток нашего же ответа.
            self.queue(pcm, self.mic_gain().unwrap_or(1.0).min(GEMINI_GAIN_OVER_REPLY));
        } else {
            self.feed(pcm);
        }
    }
    fn feed_over_reply_unboosted(&self, pcm: &[i16]) {
        if self.id == "gemini" {
            self.queue(pcm, 1.0);
        } else {
            self.feed(pcm);
        }
    }
    fn calibrate_mic(&self, wake: &[i16]) {
        if self.id == "gemini" {
            self.mic_level.lock().unwrap().gain("Gemini", wake);
        }
    }
    fn mic_gain(&self) -> Option<f32> {
        if self.id == "gemini" { self.mic_level.lock().unwrap().known() } else { None }
    }
    fn take_audio(&self) -> Option<Receiver<Vec<i16>>> {
        self.audio.lock().unwrap().take()
    }
    fn rate(&self) -> usize {
        if self.id == "openai" { 16000 } else { 24000 }
    }
    fn ready(&self, timeout: Duration) -> Result<(), String> {
        let Some(rx) = self.ready.lock().unwrap().take() else {
            return Ok(());
        };
        rx.recv_timeout(timeout)
            .map_err(|_| "Голосовая сессия не открылась".to_string())?
    }
    fn say(&self, text: &str) -> Result<(), String> {
        if self.prompt_access.is_some() {
            return Err("Команды недоступны в разговоре плагина с инструкциями".into());
        }
        self.commands.try_send(text.to_string()).map_err(|e| e.to_string())
    }
    fn close(&self) {
        if let Some(access) = &self.prompt_access { access.close(); }
        self.cancelled.store(true, Ordering::SeqCst);
        self.close.notify_one();
    }
    fn dialog(&self) -> &Dialog {
        &self.dialog
    }
    fn needs_settled_playback(&self) -> bool {
        self.id == "gemini"
    }
    fn speech_onset(&self) {
        if self.id != "gemini" {
            return;
        }
        let mut state = self.gemini_audio.lock().unwrap();
        match *state {
            GeminiAudio::Streaming => {
                *state = GeminiAudio::Discarding;
                log::info!("gemini: локальное перебивание во время генерации");
            }
            // Сервер уже закончил, но в плеере остался звук.
            GeminiAudio::Idle if self.dialog.is_turn_complete() => {}
            _ => return,
        }
        self.interrupted.store(true, Ordering::SeqCst);
    }
    fn speech_onset_over_music(&self) {
        if self.id == "gemini" && self.dialog.is_turn_complete() {
            self.interrupted.store(true, Ordering::SeqCst);
        }
    }
    fn interrupted(&self) -> bool {
        self.interrupted.swap(false, Ordering::SeqCst)
    }
    fn last_failure(&self) -> Option<VoiceFailure> {
        self.last_failure.lock().unwrap().clone()
    }
}
