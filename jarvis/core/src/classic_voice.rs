//! Classic STT → tools/LLM → TTS, without a Go process.
use crate::{plugins::Host,settings::{Settings,Profile},tools::Tools,journal::Journal,session::{Session,Dialog}};
use std::{future::Future,sync::{Arc,Mutex,atomic::{AtomicBool,AtomicU64,Ordering},mpsc::{Receiver,SyncSender,sync_channel}},time::Duration};
use tokio::sync::mpsc;
use serde_json::{Value,json};
mod cloud_stt;
mod streaming;
mod native_vad;
use streaming::{Candidate, Recognition};

use base64::{Engine as _,engine::general_purpose::STANDARD as B64};

struct CapturePacket {
    epoch: u64,
    echo: usize,
    pcm: Vec<i16>,
}

pub struct Classic {
    dialog:Dialog,frames:mpsc::Sender<CapturePacket>,say:mpsc::Sender<Speech>,
    capture_epoch: AtomicU64,
    out:Mutex<Option<SyncSender<Vec<i16>>>>,audio:Mutex<Option<Receiver<Vec<i16>>>>,
    closed:AtomicBool,generation:AtomicU64,interrupted:AtomicBool,sounding:AtomicBool,stop:tokio::sync::Notify,
    native_stt: bool,
    streaming_stt: bool,
    mic_mode: crate::settings::ClassicMic,
    capture_progress: Mutex<Option<std::time::Instant>>,
    lost_pcm: AtomicBool,
    capture_overflow: tokio::sync::Notify,
    capture_queued: AtomicU64,
    capture_peak: AtomicU64,
    onset:tokio::sync::Notify,
    reply_echo:std::sync::atomic::AtomicUsize,
    player_lag_ms:AtomicU64,
    last_failure:Mutex<Option<crate::voice_error::VoiceFailure>>,
    prompt_access:Option<crate::plugins::dialog_access::PromptAccess>,
}
enum Speech { Native(String), Say(String), Result(crate::deferred::Delivery) }
struct Context {
    host:Arc<Host>,tools:Arc<Tools>,settings:Settings,profile:Profile,instructions:String,phrase:String,
    prompt_access:Option<crate::plugins::dialog_access::PromptAccess>,
    speaker:Option<crate::bio::Speaker>,
    history:Mutex<Vec<crate::llm::Turn>>,
    gemini_pool:Option<Arc<crate::gemini_pool::GeminiPool>>,
    proxy:Option<Arc<crate::vpn::Proxy>>,
}
/// Распознаватели описывают звуки текстом: «(кашляет)», «[музыка]». Это не слова человека, и ответ из-за
/// них обрываться не должен (#401).
fn without_sound_tags(text:&str)->String{
    let (mut out,mut rest,mut cut)=(String::new(),text.trim(),false);
    while let Some(open)=rest.find(['(','[']){
        let close=if rest.as_bytes()[open]==b'(' {')'} else {']'};
        let Some(len)=rest[open..].find(close) else {break};
        out.push_str(&rest[..open]);
        rest=&rest[open+len+1..];
        cut=true;
    }
    out.push_str(rest);
    if !cut {return out;}
    if !out.chars().any(char::is_alphanumeric) {return String::new();}
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn gemini_stt_body(audio_b64:&str,language:&str,keyterms:&[String])->Value{
    let language=language.trim();
    let mut prompt=if language.is_empty(){
        "Дословно расшифруй речь из этого аудио. Верни ТОЛЬКО расшифрованный текст без кавычек и пояснений.".to_string()
    }else{
        format!("Дословно расшифруй речь из этого аудио (подсказка языка: {language}, но сохраняй язык оригинала). Верни ТОЛЬКО расшифрованный текст без кавычек и пояснений.")
    };
    if !keyterms.is_empty() {
        prompt.push_str(&format!("\nУчитывай словарь редких слов, имён и терминов: {}.", keyterms.join(", ")));
    }
    json!({
        "contents":[{
            "role":"user",
            "parts":[
                {"text":prompt},
                {"inlineData":{"mimeType":"audio/wav","data":audio_b64}}
            ]
        }]
    })
}
fn gemini_tts_body(text:&str,voice:&str)->Value{
    json!({
        "contents":[{"parts":[{"text":text}]}],
        "generationConfig":{
            "responseModalities":["AUDIO"],
            "speechConfig":{"voiceConfig":{"prebuiltVoiceConfig":{"voiceName":voice}}}
        }
    })
}
/// Чем сходить за распознаванием или синтезом Gemini.
pub(super) struct GeminiVoice<'a> {
    host:&'a Host,settings:&'a Settings,
    pool:Option<&'a crate::gemini_pool::GeminiPool>,
    proxy:Option<&'a crate::vpn::Proxy>,
    /// Разговор по инструкциям плагина: разрешение проверяем перед каждым запросом.
    access:Option<&'a crate::plugins::dialog_access::PromptAccess>,
}
impl Context {
    pub(super) fn gemini(&self)->GeminiVoice<'_>{
        GeminiVoice{host:&self.host,settings:&self.settings,pool:self.gemini_pool.as_deref(),proxy:self.proxy.as_deref(),access:self.prompt_access.as_ref()}
    }
}
/// Синтез, который умеет шептать: на Мини 2 первый отвечает за 2,5 с, второй за 4,3 с, лимиты у них разные.
pub(crate) const WHISPER_MODELS:[&str;2]=["gemini-3.8-flash-lite-tts","gemini-3.8-flash-tts"];
fn whisper_body(text:&str,voice:&str)->Value{
    json!({
        "contents":[{"role":"user","parts":[{"text":text,"speech_metadata":{"style":"whispering, soft and calm"}}]}],
        "generationConfig":{
            "responseModalities":["AUDIO"],
            "speechConfig":{"voiceConfig":{"voice":voice}}
        }
    })
}
/// То же для потока: звук приходит, пока фраза ещё озвучивается.
fn gemini_stream_body(model:&str,text:&str,voice:&str,style:Option<&str>)->Value{
    let mut content=json!({"type":"text","text":text});
    if let Some(style)=style{content["annotations"]=json!([{"type":"speech_metadata","style":style}]);}
    json!({
        "model":model,"stream":true,"store":false,
        "input":[{"type":"user_input","content":[content]}],
        "response_format":{"type":"audio"},
        "generation_config":{"speech_config":[{"voice":voice}]}
    })
}
/// Модели, у которых потока нет, а обычный запрос работает: больше не пробуем, чтобы не терять время на каждой фразе.
static NO_STREAM:Mutex<std::collections::BTreeSet<String>>=Mutex::new(std::collections::BTreeSet::new());
fn streams(model:&str)->bool{!NO_STREAM.lock().unwrap().contains(model)}
/// Обычный запрос сработал после отказа потока `why`.
fn stream_refused(model:&str,why:&str){
    if why.contains("400")||why.contains("404"){NO_STREAM.lock().unwrap().insert(model.to_owned());}
}
/// Речь Gemini потоком, куски 24 кГц уходят в `sound`. Ошибка снаружи — не прозвучало ничего, внутри — фраза оборвалась.
async fn gemini_stream(gemini:&GeminiVoice<'_>,model:&str,body:Value,timeout:Duration,sound:&mpsc::UnboundedSender<Vec<i16>>)->Result<Result<(),String>,String>{
    let provider=gemini.host.provider("gemini")?;
    let (provider,body)=(&provider,&body);
    with_gemini_key(gemini,model,|key|async move{
        let mut heard=false;
        let result=provider.speak(json!({"key":key,"body":body}),timeout,|pcm|{
            heard=true;
            let _=sound.send(pcm.chunks_exact(2).map(|b|i16::from_le_bytes([b[0],b[1]])).collect());
        }).await;
        // Часть фразы уже прозвучала: начинать её заново другим ключом нельзя.
        match result {Err(err) if !heard=>Err(err),result=>Ok(result)}
    }).await
}
/// Текст шёпотом, куски 24 кГц уходят в `sound`. Голоса каталога и обычные называются по-разному: не подошёл первый, берём следующий.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn whisper(host:&Host,settings:&Settings,pool:Option<&crate::gemini_pool::GeminiPool>,proxy:Option<&crate::vpn::Proxy>,model:&str,voices:&[&str],text:&str,sound:&mpsc::UnboundedSender<Vec<i16>>)->Result<(),String>{
    let gemini=GeminiVoice{host,settings,pool,proxy,access:None};
    let mut why=String::from("не выбран голос");
    for voice in voices.iter().filter(|v|!v.is_empty()) {
        let streaming=streams(model);
        if streaming {
            let body=gemini_stream_body(model,text,voice,Some("whispering, soft and calm"));
            let result=gemini_stream(&gemini,model,body,Duration::from_secs(20),sound).await;
            match result {
                Ok(done)=>{
                    if let Err(err)=done{log::warn!("шёпот: фраза оборвалась ({err})");}
                    return Ok(());
                }
                Err(err)=>why=err,
            }
            if why.contains("429")||why.contains("лимит"){break;}
            log::info!("шёпот: поток не открылся ({}), прошу фразу целиком",why.chars().take(160).collect::<String>());
        }
        match gemini_voice_request(&gemini,"tts",model,whisper_body(text,voice),Duration::from_secs(20)).await {
            Ok(result)=>{
                if streaming{stream_refused(model,&why);}
                let _=sound.send(tts_samples(&result)?);
                return Ok(());
            }
            Err(err)=>{
                let voice_refused=err.contains("400")||err.contains("INVALID_ARGUMENT");
                why=err;
                if !voice_refused{break;}
            }
        }
    }
    Err(why)
}
fn tts_samples(result:&Value)->Result<Vec<i16>,String>{
    let b64=result["audio"].as_str().or_else(||result["audio_b64"].as_str()).ok_or("Нет голоса TTS")?;
    let bytes=B64.decode(b64).map_err(|_|"Неверный голос TTS")?;
    let rate=result["rate"].as_u64().unwrap_or(24000) as usize;
    if !matches!(rate,16000|24000|48000) || bytes.len()%2!=0{return Err("Неверный формат TTS".into());}
    let samples:Vec<i16>=bytes.chunks_exact(2).map(|b|i16::from_le_bytes([b[0],b[1]])).collect();
    Ok(resample_pcm(&samples,rate,24000))
}
async fn gemini_voice_request(context:&GeminiVoice<'_>,op:&str,model:&str,body:Value,timeout:Duration)->Result<Value,String>{
    let provider=context.host.provider("gemini")?;
    let (provider,body)=(&provider,&body);
    with_gemini_key(context,model,|key|async move{
        provider.request("gemini",json!({"op":op,"key":key,"model":model,"body":body}),timeout).await
    }).await
}
/// Сходить в Gemini ключом, у которого ещё есть лимит; кончился — следующим.
pub(super) async fn with_gemini_key<T,F:Future<Output=Result<T,String>>>(context:&GeminiVoice<'_>,model:&str,call:impl Fn(String)->F)->Result<T,String>{
    crate::llm::check_prompt_access(context.access)?;
    let all_keys=crate::gemini_pool::effective_keys(&context.settings.gemini_keys,&context.settings.gemini_key);
    if all_keys.is_empty(){return Err("Добавьте ключ Gemini в «Подключениях»".into());}
    let models=vec![model.to_string()];
    let now=crate::gemini_pool::now_unix();
    let candidates=match context.pool{
        Some(pool)=>pool.candidates(&all_keys,&context.settings.gemini_key,&models,now),
        None=>all_keys.iter().enumerate().map(|(key_index,key)| crate::gemini_pool::Candidate{
            key_index,key:key.clone(),tail:crate::gemini_pool::key_tail(key),model:model.to_string(),
        }).collect(),
    };
    let tz=jiff::tz::TimeZone::get(&context.settings.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
    if candidates.is_empty(){
        if let Some(pool)=context.pool{
            return Err(pool.all_exhausted_failure(&all_keys,&models,now,&tz).detail);
        }
        return Err("Нет доступных ключей Gemini".into());
    }
    let vpn_blocked=context.proxy.is_some_and(|p| matches!(p.route("gemini"),crate::vpn::Route::Blocked(_)));
    let mut last_err:Option<String>=None;
    for (i,cand) in candidates.iter().enumerate(){
        crate::llm::check_prompt_access(context.access)?;
        match call(cand.key.clone()).await{
            Ok(value)=>{
                if let Some(pool)=context.pool{pool.record_success(&cand.key,&cand.model);}
                return Ok(value);
            }
            Err(err)=>{
                let overloaded=err.contains("503")||err.contains("UNAVAILABLE")||err.contains("overloaded")||err.contains("не ответил вовремя");
                if let Some(pool)=context.pool{
                    if !overloaded{
                        let mut failure=crate::voice_error::classify("gemini",crate::voice_error::Stage::Connect,&err,None,vpn_blocked);
                        failure.detail=crate::llm::prompt_error(failure.detail,context.access.is_some());
                        if pool.record_failure(&cand.key,cand.key_index,&cand.model,&failure,crate::gemini_pool::now_unix(),&tz).is_some(){
                            last_err=Some(err);
                            if i+1<candidates.len(){continue;}
                            return Err(pool.all_exhausted_failure(&all_keys,&models,crate::gemini_pool::now_unix(),&tz).detail);
                        }
                        return Err(err);
                    }
                }
                last_err=Some(err);
                if i+1<candidates.len(){continue;}
                return Err(last_err.unwrap_or_else(||"Gemini не ответил".into()));
            }
        }
    }
    Err(last_err.unwrap_or_else(||"Все ключи Gemini в лимите".into()))
}
fn allows_llm_to_tts_stream(tts_engine: &str, gemini_allowed: bool, gemini_enabled: bool) -> bool {
    match tts_engine {
        "none" => false,
        "gemini" => gemini_allowed && gemini_enabled,
        _ => true,
    }
}

fn tts_voice(context:&Context)->&str{
    let provider=context.profile.effective_tts_engine();
    if !context.profile.tts_voice.is_empty(){context.profile.tts_voice.as_str()}else if provider=="gemini"{crate::settings::GEMINI_TTS_DEFAULT_VOICE}else if !context.profile.voice.is_empty(){context.profile.voice.as_str()}else if provider=="openai"{"alloy"}else{""}
}
/// Модель озвучки Gemini.
fn tts_model(context:&Context)->&str{
    if context.profile.tts_model.is_empty(){crate::settings::GEMINI_TTS_DEFAULT_MODEL}else{&context.profile.tts_model}
}
/// Голос ответа уже отдаётся в плеер. Снимается и при отмене задачи.
struct Sounding<'a>(&'a AtomicBool);
impl<'a> Sounding<'a> {
    fn new(flag:&'a AtomicBool)->Self{flag.store(true,Ordering::SeqCst);Self(flag)}
}
impl Drop for Sounding<'_> {
    fn drop(&mut self){self.0.store(false,Ordering::SeqCst);}
}
impl Classic {
    pub fn open(rt:&tokio::runtime::Handle,host:Arc<Host>,tools:Arc<Tools>,journal:Arc<Journal>,settings:Settings,profile:Profile,instructions:String,phrase:String)->Arc<Self>{
        Self::open_with(rt,host,tools,journal,settings,profile,instructions,phrase,None,None,24.0,None,None)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn open_with(rt:&tokio::runtime::Handle,host:Arc<Host>,tools:Arc<Tools>,journal:Arc<Journal>,settings:Settings,profile:Profile,instructions:String,phrase:String,gemini_pool:Option<Arc<crate::gemini_pool::GeminiPool>>,proxy:Option<Arc<crate::vpn::Proxy>>,initial_background:f32,speaker:Option<crate::bio::Speaker>,opening:Option<&str>)->Arc<Self>{
        Self::open_inner(rt,host,tools,journal,settings,profile,instructions,phrase,gemini_pool,proxy,initial_background,speaker,opening,None)
    }
    /// Плагин задаёт инструкции на один разговор. История остаётся в этой сессии.
    #[allow(clippy::too_many_arguments)]
    pub fn open_with_prompt(rt:&tokio::runtime::Handle,host:Arc<Host>,tools:Arc<Tools>,settings:Settings,profile:Profile,instructions:String,phrase:String,gemini_pool:Option<Arc<crate::gemini_pool::GeminiPool>>,proxy:Option<Arc<crate::vpn::Proxy>>,initial_background:f32,opening:&str,access:crate::plugins::dialog_access::PromptAccess)->Arc<Self>{
        Self::open_inner(rt,host,tools,Arc::new(Journal::default()),settings,profile,instructions,phrase,gemini_pool,proxy,initial_background,None,Some(opening),Some(access))
    }
    #[allow(clippy::too_many_arguments)]
    fn open_inner(rt:&tokio::runtime::Handle,host:Arc<Host>,tools:Arc<Tools>,journal:Arc<Journal>,settings:Settings,profile:Profile,instructions:String,phrase:String,gemini_pool:Option<Arc<crate::gemini_pool::GeminiPool>>,proxy:Option<Arc<crate::vpn::Proxy>>,initial_background:f32,speaker:Option<crate::bio::Speaker>,opening:Option<&str>,prompt_access:Option<crate::plugins::dialog_access::PromptAccess>)->Arc<Self>{
        let profile = crate::llm::subscription_profile(&host, &profile).unwrap_or(profile);
        let context_access=prompt_access.clone();
        let (out,audio)=sync_channel(64);let (frames,mut input)=mpsc::channel(64);let (say,mut messages)=mpsc::channel(8);
        let model={let m=profile.effective_llm_model();let e=profile.effective_llm_engine();if !m.is_empty(){m}else if !e.is_empty(){e}else{&profile.backend_model}};
        let native_stt = profile.stt_engine == "alice" && profile.native_stt();
        let openai_stream = profile.openai_stream_stt();
        let streaming_stt = !native_stt && (openai_stream || (profile.stt_mode != "batch"
            && (host.supports_streaming_stt(profile.effective_stt_engine()) || crate::settings::streaming_cloud_stt_model(profile.effective_stt_engine(), &profile.stt_model).is_some())));
        let me=Arc::new(Self{native_stt,dialog:Dialog::new(journal,"классический",model).with_plugin_opening(prompt_access.is_some()),frames,say,capture_epoch:AtomicU64::new(0),out:Mutex::new(Some(out)),audio:Mutex::new(Some(audio)),closed:AtomicBool::new(false),generation:AtomicU64::new(0),interrupted:AtomicBool::new(false),sounding:AtomicBool::new(false),stop:tokio::sync::Notify::new(),onset:tokio::sync::Notify::new(),streaming_stt, mic_mode:settings.classic_mic, capture_progress:Mutex::new(None), lost_pcm: AtomicBool::new(false),capture_overflow: Default::default(),capture_queued: Default::default(),capture_peak: Default::default(),reply_echo:Default::default(),player_lag_ms:AtomicU64::new(0),last_failure:Mutex::new(None),prompt_access});
        let single_reply = profile.single_reply;
        let history = opening.into_iter().map(|text| crate::llm::Turn {
            role: "assistant", content: text.to_owned(),
        }).collect();
        let actor=me.clone();let silence_s=profile.effective_stt_silence_s();let boost_db=settings.mic_boost_db;let barge=settings.voice_barge_in;let context=Arc::new(Context{host,tools,settings,profile,instructions,phrase,speaker,history:Mutex::new(history),gemini_pool,proxy,prompt_access:context_access});
        rt.spawn(async move {
            log::info!("Classic MIC: mode={:?} pause_ms={} native_vad={} streaming={}",
                actor.mic_mode, (silence_s * 1000.0).round(), context.settings.classic_native_vad, actor.streaming_stt);
            let dialogue_link = streaming::DialogueLink::default();
            let mut gate = native_vad::Gate::new(&context.host.data_dir, context.settings.classic_native_vad);
            gate.track_end = context.settings.classic_native_end && gate.enabled();
            log::info!("Classic VAD: track_end={}",gate.track_end);
            let mut vad=Capture::boosted(silence_s,initial_background,boost_db);
            // Ответ (`tasks`) живёт, пока не распознана новая фраза: шум сам по себе его не отменяет (#238).
            let mut tasks=tokio::task::JoinSet::new();
            let mut hearing=tokio::task::JoinSet::<(u64, Recognition)>::new();
            let (mut phrases,mut answered)=(0u64,0u64);
            let mut stream = Candidate::Idle;
            let mut frames = streaming::VadFrames::new();
            let mut pending_phrase = None;
            let mut recovering = false;
            let mut access_check=tokio::time::interval(Duration::from_millis(250));
            loop {tokio::select! {
                biased;
                _=actor.stop.notified()=>break,
                _=actor.capture_overflow.notified(), if actor.streaming_stt=>{
                    log::debug!(
                        "Classic streaming STT: outcome=stream_capture_overflow capture_queued_samples={} capture_peak_samples={}",
                        actor.capture_queued.load(Ordering::Relaxed), actor.capture_peak.load(Ordering::Relaxed),
                    );
                    stream.take();
                    actor.discard_capture(&mut input);
                    frames.clear();
                    gate.reset();
                    vad.reset_stream();
                    recovering = true;
                    actor.dialog.finish_turn("stream_capture_overflow");
                    actor.lost_pcm.store(false, Ordering::Release);
                },
                _=access_check.tick(),if actor.prompt_access.is_some()=>{
                    if actor.prompt_revoked() {
                        actor.closed.store(true,Ordering::SeqCst);
                        break;
                    }
                },
                _=actor.onset.notified()=>{
                    // Детектор перебивания в engine.rs (AEC3+NS double-talk) подтвердил голос человека поверх ответа.
                    let by_name = actor.dialog.muted() && context.profile.effective_tts_engine() == "alice";
                    if by_name || barge && (actor.sounding.load(Ordering::SeqCst) || (answered > 0 && tasks.is_empty())) {
                        tasks.abort_all();
                        actor.generation.fetch_add(1,Ordering::SeqCst);
                        actor.interrupted.store(true,Ordering::SeqCst);
                        // Потоковое распознавание открывается на первом слышимом куске: его начало вместе
                        // с запасом перед фразой даст обычный детектор речи, иначе поток не откроется.
                        if !actor.streaming_stt {
                            // abort_all не ждёт Drop у Sounding. Следующий кадр уже относится к новой фразе.
                            actor.sounding.store(false, Ordering::SeqCst);
                            gate.reset(); vad.begin_barge_capture(boost_db);
                        }
                    }
                },
                Some(message)=messages.recv()=>match message {
                    Speech::Native(text) => {
                        if !actor.native_stt || actor.closed.load(Ordering::SeqCst) || actor.dialog.muted()
                            || actor.dialog.stop_requested() || actor.dialog.close_requested() {continue;}
                        if single_reply { actor.dialog.block_followups(); }
                        phrases+=1;
                        let phrase=phrases;
                        actor.dialog.waiting_for_stt(phrase);
                        actor.dialog.working(1);
                        hearing.spawn(async move { (phrase, Recognition::Other(Ok(text))) });
                    },
                    Speech::Result(mut delivery) => {
                        if vad.speaking || !hearing.is_empty() || !tasks.is_empty() || actor.dialog.muted() || actor.prompt_access.is_some()
                            || actor.dialog.stop_requested() || actor.dialog.close_requested() || actor.dialog.close_after_reply_requested() {
                            continue;
                        }
                        let seq = delivery.seq;
                        let Some(reply) = delivery.claim() else { continue };
                        let me=actor.clone();
                        let context=context.clone();
                        let generation=actor.generation.load(Ordering::SeqCst);
                        actor.dialog.working(1);
                        tasks.spawn(async move {
                            let _delivery = delivery;
                            if let Err(error) = me.speak(&context,&reply.speech,generation).await {
                                log::warn!("deferred: seq={seq} stage=tts_failed");
                                return Err(error);
                            }
                            if me.generation.load(Ordering::SeqCst)==generation {
                                let mut h=context.history.lock().unwrap();
                                h.push(crate::llm::Turn{role:"assistant",content:reply.context()});
                                log::info!("deferred: seq={seq} stage=tts_finished");
                                if h.len()>12 { h.remove(0); }
                            }
                            Ok(())
                        });
                    },
                    Speech::Say(text)=>{
                        if actor.streaming_stt {
                            stream.take();
                            pending_phrase = None;
                            frames.clear();
                            gate.reset();
                            vad.reset_stream();
                            if actor.sounding.load(Ordering::SeqCst) {
                                actor.interrupted.store(true, Ordering::SeqCst);
                            }
                        }
                        hearing.abort_all();answered=phrases;tasks.abort_all();let generation=actor.generation.fetch_add(1,Ordering::SeqCst)+1;
                        actor.dialog.working(1);
                        let me=actor.clone();let context=context.clone();tasks.spawn(async move{me.speak(&context,&text,generation).await});
                    },
                },
                result=tasks.join_next(),if !tasks.is_empty()=>{
                    actor.dialog.working(-1);
                    if (actor.native_stt || single_reply || actor.dialog.close_after_reply_requested()) && matches!(result, Some(Ok(Ok(_)))) {
                        actor.dialog.provider_turn_complete();
                    }
                    if let Some(Ok(Err(error)))=result {
                        actor.dialog.finish_turn(&error);
                        if actor.last_failure.lock().unwrap().is_some() {
                            break;
                        }
                    }
                },
                heard=hearing.join_next(),if !hearing.is_empty()=>{
                    actor.dialog.working(-1);
                    let Some(Ok((phrase,heard)))=heard else { continue };
                    if actor.streaming_stt {
                        if pending_phrase != Some(phrase) || actor.closed.load(Ordering::SeqCst)
                        {
                            continue;
                        }
                        pending_phrase = None;
                    }
                    let accepted = heard.accept();
                    actor.dialog.stt_finished(phrase, accepted.as_ref().is_ok_and(|s| !s.is_empty()) && phrase >= answered);
                    match accepted {
                        // Более новая фраза уже получила ответ: опоздавшая старая не нужна.
                        Ok(_) if phrase<answered => {},
                        Ok(text) if text.is_empty() => {
                            if single_reply { actor.dialog.provider_turn_complete(); }
                        },
                        Ok(text) => {
                            answered=phrase;
                            if !tasks.is_empty() {
                                tasks.abort_all();
                                actor.generation.fetch_add(1,Ordering::SeqCst);
                                actor.interrupted.store(true,Ordering::SeqCst);
                            }
                            let me=actor.clone();let context=context.clone();let generation=actor.generation.load(Ordering::SeqCst);
                            actor.dialog.working(1);tasks.spawn(async move{
                                me.dialog.deferred.backend(&text, me.answer(&context,&text,generation)).await
                            });
                        },
                        Err(error) => {
                            actor.dialog.finish_turn(&error);
                            if actor.last_failure.lock().unwrap().is_some() { break; }
                        },
                    }
                },
                Some(CapturePacket { epoch, echo, pcm })=input.recv()=>{
                    if actor.streaming_stt {
                        actor.capture_queued.fetch_sub(pcm.len() as u64, Ordering::Relaxed);
                        if epoch != actor.capture_epoch.load(Ordering::Acquire) {
                            continue;
                        }
                    }
                    if actor.prompt_revoked() { break; }
                    if single_reply && actor.dialog.followups_blocked() {
                        continue;
                    }
                    // Quasar has no PCM reference. Discard partial VAD and queued
                    // audio in both recognition modes, including the acoustic tail.
                    if !barge && actor.dialog.native.snapshot().protected(std::time::Instant::now()) {
                        stream.take();
                        frames.clear();
                        gate.reset();
                        vad.reset_stream();
                        continue;
                    }
                    if actor.streaming_stt {
                        vad.expect_stream_echo(frames.echo_span(echo), &mut stream);
                        if actor.sounding.load(Ordering::SeqCst) {
                            if vad.feed_during_playback(&pcm, barge, boost_db) {
                                // Сохраняем preroll, но оставляем speaking=false, чтобы следующий кадр
                                // открыл потоковый STT через обычный путь `started` (#384).
                                vad.preroll = std::mem::take(&mut vad.speech);
                                vad.speaking = false;
                                vad.voiced_frames = 0;
                                tasks.abort_all();
                                actor.generation.fetch_add(1, Ordering::SeqCst);
                                actor.sounding.store(false, Ordering::SeqCst);
                                actor.interrupted.store(true, Ordering::SeqCst);
                                actor.dialog.confirmed_speech(std::time::Instant::now());
                            } else {
                                stream.take();
                                frames.clear();
                            }
                            continue;
                        }
                        vad.clear_playback_barge();
                    } else {
                        vad.expect_echo(actor.reply_echo.swap(0, Ordering::SeqCst));
                        if actor.sounding.load(Ordering::SeqCst) {
                            gate.reset();
                            // Пока ответ льётся в плеер, тихое остаточное эхо после AEC3 не должно
                            // обрывать потоковый TTS и слать пустые куски в STT. Перебивание срабатывает
                            // либо по speech_onset() от double-talk детектора ядра, либо по устойчивой громкой речи.
                            if vad.feed_during_playback(&pcm, barge, boost_db) {
                                tasks.abort_all();
                                actor.generation.fetch_add(1,Ordering::SeqCst);
                                actor.sounding.store(false, Ordering::SeqCst);
                                actor.interrupted.store(true,Ordering::SeqCst);
                                actor.dialog.confirmed_speech(std::time::Instant::now());
                            }
                            continue;
                        }
                        vad.clear_playback_barge();
                    }
                    let mut remaining = pcm.as_slice();
                    'input: while !remaining.is_empty() {
                        let chunk = if actor.streaming_stt || gate.enabled() {
                            let Some(frame) = frames.next(&mut remaining) else { break };
                            frame
                        } else {
                            std::mem::take(&mut remaining)
                        };
                        if recovering {
                            // A gap may have cut a command in half. Wait for a
                            // full VAD pause before accepting a new command.
                            recovering = !vad.skip_until_silence(chunk);
                            continue;
                        }
                        let was_speaking = vad.speaking;
                        let was_confirmed = was_speaking && vad.voiced_frames >= 2;
                        let (started, mut finished) = vad.feed_chunks(chunk);
                        let confirmed = (vad.speaking && vad.voiced_frames >= 2) || !finished.is_empty();
                        let verified = if gate.enabled() {
                            if started { gate.start(vad.speech.len().saturating_sub(chunk.len())); }
                            let accepted = confirmed && gate.check(finished.first().unwrap_or(&vad.speech), finished.first().map(|_| vad.silence_limit)).await;
                            if accepted && vad.speaking && gate.should_finish(vad.silence,vad.silence_limit) {
                                actor.dialog.flow.hit(crate::flow::Event::NativeEnd); log::info!("Classic VAD: endpoint=native pause_ms={} audio_ms={}",vad.silence/16,vad.speech.len()/16);
                                finished.push(std::mem::take(&mut vad.speech));
                                vad.reset_stream();
                            } else if !finished.is_empty() && gate.track_end {
                                actor.dialog.flow.hit(crate::flow::Event::Pause); log::info!("Classic VAD: endpoint=local audio_ms={}",finished[0].len()/16);
                            }
                            if !vad.speaking {
                                gate.reset();
                                if !accepted {
                                    stream.take();
                                    continue;
                                }
                            }
                            accepted
                        } else { true };
                        if actor.streaming_stt {
                            // Trim in batches instead of shifting the buffer every 20 ms.
                            if vad.preroll.len() > streaming::MAX_PREROLL {
                                let keep = streaming::MAX_PREROLL - PREROLL;
                                vad.preroll.drain(..vad.preroll.len() - keep);
                            }
                            if stream.should_open(started, confirmed && verified, gate.enabled() || pending_phrase.is_some() || openai_stream) {
                                if pending_phrase.take().is_some() {
                                    hearing.abort_all();
                                }
                                let engine = context.profile.effective_stt_engine();
                                actor.dialog.flow.hit(crate::flow::Event::Stream);
                                stream = if openai_stream {
                                    match context.host.provider("openai") {
                                        Ok(provider) => {
                                            let mut turn = streaming::Turn::openai(provider, context.settings.openai_key.clone(), dialogue_link.clone());
                                            turn.push(finished.first().unwrap_or(&vad.speech));
                                            Candidate::Active(turn)
                                        }
                                        Err(_) => Candidate::Unavailable,
                                    }
                                } else if let Some(model) = crate::settings::streaming_cloud_stt_model(engine, &context.profile.stt_model) {
                                    let mut turn = streaming::Turn::open_cloud(
                                        context.clone(),
                                        engine.to_owned(),
                                        model.to_owned(),
                                    );
                                    turn.push(finished.first().unwrap_or(&vad.speech));
                                    Candidate::Active(turn)
                                } else {
                                    match context.host.stt_stream_peer(engine) {
                                        Some(link) => {
                                            let mut turn = streaming::Turn::open(
                                                link.peer, context.profile.stt_model.clone(),
                                                context.settings.language.clone(), link.stream_lock,
                                            );
                                            // Capture already holds the pre-roll and current chunk.
                                            turn.push(finished.first().unwrap_or(&vad.speech));
                                            Candidate::Active(turn)
                                        }
                                        None => Candidate::Unavailable,
                                    }
                                };
                            } else if let Candidate::Active(turn) = &mut stream {
                                turn.push(chunk);
                            }
                            if !vad.speaking && finished.is_empty() && was_speaking {
                                stream.take();
                            }
                        }
                        if verified && vad.speaking && (!actor.streaming_stt || confirmed) {
                            let now = std::time::Instant::now();
                            *actor.capture_progress.lock().unwrap() = Some(now);
                            actor.dialog.flow.hit(crate::flow::Event::Speech); actor.dialog.confirmed_speech(now);
                        }
                        let barge_start = if actor.streaming_stt { confirmed && !was_confirmed } else { started };
                        if verified && barge_start && barge && actor.sounding.load(Ordering::SeqCst) {
                            tasks.abort_all();
                            actor.generation.fetch_add(1,Ordering::SeqCst);
                            actor.interrupted.store(true,Ordering::SeqCst);
                        }
                        for utt in finished {
                            crate::lat::mark("Тайминг: конец фразы (VAD)");
                            if single_reply {
                                actor.dialog.block_followups();
                            }
                            phrases+=1;
                            actor.dialog.waiting_for_stt(phrases);
                            let me=actor.clone();let context=context.clone();let phrase=phrases;
                            let deadline = tokio::time::Instant::now() + streaming::FINAL_BUDGET;
                            let finalizing = stream.take().map(|turn| turn.finish_by(deadline));
                            if actor.streaming_stt {
                                pending_phrase = Some(phrase);
                                log::debug!(
                                    "Classic streaming STT: VAD end capture_queued_samples={} capture_peak_samples={}",
                                    actor.capture_queued.load(Ordering::Relaxed),
                                    actor.capture_peak.swap(0, Ordering::Relaxed),
                                );
                            }
                            actor.dialog.working(1);
                            hearing.spawn(async move {
                                let result = match finalizing {
                                    Some(result) => match result.await {
                                        Ok(streaming::Outcome::Final(text)) => {
                                            crate::lat::mark("STT готов");
                                            Recognition::Stream { text: without_sound_tags(&text), deadline }
                                        }
                                        Ok(streaming::Outcome::Wav) => Recognition::Other(me.recognize(&context, utt).await),
                                        Err(error) => Recognition::Other(Err(error)),
                                    },
                                    None if me.streaming_stt => {
                                        log::debug!("Classic streaming STT: outcome=stream_unavailable");
                                        Recognition::Other(Err("stream_unavailable".into()))
                                    }
                                    None => Recognition::Other(me.recognize(&context, utt).await),
                                };
                                (phrase, result)
                            });
                            if single_reply {
                                break 'input;
                            }
                        }
                    }
                },
            }}
            drop(stream);
            let abandoned = hearing.len() + tasks.len();
            hearing.shutdown().await;
            tasks.shutdown().await;
            if actor.streaming_stt && abandoned != 0 {
                actor.dialog.working(-(abandoned as i32));
            }
            actor.out.lock().unwrap().take();
        });me
    }
    fn prompt_revoked(&self)->bool {
        self.prompt_access.as_ref().is_some_and(|access| access.revoked())
    }
    fn check_prompt_access(&self)->Result<(),String> {
        if self.prompt_revoked() { Err("Разрешение на разговор отозвано".into()) } else { Ok(()) }
    }
    /// Закрыть разговор после доигрывания уже поставленной в очередь речи или звука,
    /// не обрывая плеер через `player.stop(true)`.
    fn close_after_reply(&self) {
        self.dialog.request_close_after_reply();
        self.dialog.provider_turn_complete();
    }
    fn discard_capture(&self, input: &mut mpsc::Receiver<CapturePacket>) {
        for _ in 0..input.len() {
            let Ok(packet) = input.try_recv() else { break };
            self.capture_queued.fetch_sub(packet.pcm.len() as u64, Ordering::Relaxed);
        }
        self.capture_peak.store(self.capture_queued.load(Ordering::Relaxed), Ordering::Relaxed);
    }
    fn record_failure(&self, context: &Context, provider: &str, stage: crate::voice_error::Stage, err: &str) -> String {
        let vpn_blocked = context.proxy.as_ref().is_some_and(|p| matches!(p.route(provider), crate::vpn::Route::Blocked(_)));
        let mut failure=crate::voice_error::classify(provider, stage, err, None, vpn_blocked);
        let message=crate::plugins::dialog_access::provider_message(self.prompt_access.as_ref(), &mut failure, err);
        *self.last_failure.lock().unwrap() = Some(failure);
        message
    }
    #[cfg(test)]
    async fn turn(&self,context:&Context,pcm:Vec<i16>,generation:u64)->Result<(),String>{
        let text=self.recognize(context,pcm).await?;
        if text.is_empty() { return Ok(()); }
        self.answer(context,&text,generation).await
    }
    /// Фраза в текст. Пустая строка: в записи не было речи.
    async fn recognize(&self,context:&Context,pcm:Vec<i16>)->Result<String,String>{
        self.check_prompt_access()?;
        let stt=context.profile.effective_stt_engine();
        if context.profile.stt_mode == "stream" || context.profile.openai_stream_stt() {
            return Err("Потоковый STT недоступен. Запись повторно не отправлена.".into());
        }
        self.dialog.flow.hit(crate::flow::Event::Batch); let wav_b64=B64.encode(wav(&pcm));
        let keyterms=crate::settings::parse_stt_vocabulary(&context.profile.stt_vocabulary);
        let response=match stt {
            "openai"|"elevenlabs"=>{
                let key=if stt=="openai"{&context.settings.openai_key}else{&context.settings.elevenlabs_key};
                let model=crate::settings::batch_stt_model(stt,&context.profile.stt_model);
                let mut req=json!({"op":"stt","key":key,"model":model,"language":context.settings.language,"audio":wav_b64});
                if !keyterms.is_empty() {
                    req["keyterms"]=json!(keyterms);
                }
                match context.host.provider(stt)?.request(stt,req,Duration::from_secs(45)).await {
                    Ok(v) => v,
                    Err(e) => { let safe=self.record_failure(context, stt, crate::voice_error::Stage::Connect, &e); log::warn!("классический STT ({stt}): {safe}"); return Err(safe); }
                }
            },
            "gemini"=>{
                let model=crate::settings::batch_stt_model("gemini",&context.profile.stt_model);
                let body=gemini_stt_body(&wav_b64,&context.settings.language,&keyterms);
                match gemini_voice_request(&context.gemini(),"stt",model,body,Duration::from_secs(45)).await {
                    Ok(v) => v,
                    Err(e) => { let safe=self.record_failure(context, "gemini", crate::voice_error::Stage::Connect, &e); log::warn!("классический STT (gemini): {safe}"); return Err(safe); }
                }
            },
            id=>{
                let mut req=json!({"audio_b64":wav_b64,"format":"wav","rate":16000,"model":context.profile.stt_model,"language":context.settings.language});
                if !keyterms.is_empty() {
                    req["keyterms"]=json!(keyterms);
                }
                match context.host.plugin_stt(id,req).await {
                    Ok(v) => v,
                    Err(e) => { let safe=self.record_failure(context, id, crate::voice_error::Stage::Connect, &e); log::warn!("классический STT ({id}): {safe}"); return Err(safe); }
                }
            },
        };
        crate::lat::mark("STT готов");
        let text=without_sound_tags(response.as_str().or_else(||response["text"].as_str()).unwrap_or(""));
        if text.is_empty(){log::debug!("классический STT ({stt}): пустой результат");}
        Ok(text)
    }
    fn finish_action(&self, text: &str, answer: &str) {
        if !answer.contains('?') && !crate::music::wants_keep_talking(text) && !crate::music::player_question(text) {
            if answer.is_empty() { self.dialog.request_close(); } else { self.close_after_reply(); }
            log::info!("Classic: command complete, follow=false");
        }
        self.dialog.finish_turn("");
    }
    async fn answer(&self,context:&Context,text:&str,generation:u64)->Result<(),String>{
        self.check_prompt_access()?;
        crate::lat::mark(&format!("Тайминг: STT готов input_chars={}", text.chars().count()));
        self.dialog.flow.hit(crate::flow::Event::Recognized); self.dialog.on_user_final(text);
        if self.prompt_access.is_some() {
            return self.answer_prompt(context,text,generation).await;
        }
        let command = if context.phrase == crate::wake_profiles::DEFAULT_PHRASE { text.to_owned() }
            else { crate::fastcmd::command_for_phrase(text, &context.phrase) };
        let command = command.as_str();
        if let Some(answer)=crate::multiroom::house::command_with_transcript(command, text).await{
            // Пустой ответ: просьба ушла Алисе, она ответит сама.
            self.dialog.annotate("колонки",if answer.is_empty(){crate::multiroom::house::ASKED_ALICE}else{&answer});
            if !answer.is_empty(){self.speak(context,&answer,generation).await?;}
            if answer.is_empty() { self.dialog.request_close(); self.dialog.finish_turn(""); }
            else { self.finish_action(command, &answer); }
            return Ok(())
        }
        if let Some(answer) = crate::delayed::handle(command, &context.settings.now()) {
            self.dialog.annotate("отложенное", &answer);
            self.speak(context, &answer, generation).await?;
            self.dialog.finish_turn("");
            return Ok(());
        }
        if crate::fastcmd::is_stop(command){
            if self.dialog.user_turns() == 1 && let Some(timers) = &context.tools.timers
                && !timers.is_ringing() && let Some(reply) = timers.stopwatch.short_stop(command)
            {
                self.dialog.annotate("секундомер", &reply);
                self.dialog.finish_turn("");
                self.dialog.request_close();
                return Ok(());
            }
            if crate::fastcmd::stop_pauses_music(command, context.settings.stop_pauses_music) {
                self.dialog.request_stop_all();
            }
            self.dialog.annotate("стоп", "");
            self.dialog.finish_turn("");
            self.dialog.request_stop();
            self.close();
            return Ok(());
        }
        crate::engine::emit_dialog_event_for(&context.host, "dialog.thinking", &context.profile, json!({"text": text}));
        if crate::bluetooth::asks_status(command) {
            let answer = crate::bluetooth::status_reply().await;
            self.dialog.annotate("Bluetooth", &answer);
            self.speak(context, &answer, generation).await?;
            self.dialog.finish_turn("");
            return Ok(());
        }
        if let Some(answer) = crate::led::lamp_voice(command) {
            self.dialog.annotate("подсветка", &answer);
            if self.dialog.user_turns()==1 {
                self.play_confirmation(context,command,generation).await?;
                self.close_after_reply();
            } else {
                self.speak(context, &answer, generation).await?;
            }
            self.finish_action(command, &answer);
            return Ok(());
        }
        if let Some((owner,answer))=context.host.voice_prefix_command(command, &context.profile.id).await {
            self.dialog.annotate(&owner,&answer);
            self.speak(context,&answer,generation).await?;
            self.dialog.finish_turn("");
            return Ok(());
        }
        if crate::music::is_set_current_track_as_alarm(command)
            && let Some(set_alarm) = &context.tools.set_default_alarm_music
        {
            let answer = set_alarm().await;
            self.dialog.on_bot(&answer);
            self.speak(context, &answer, generation).await?;
            self.finish_action(command, &answer);
            return Ok(());
        }
        if let Some(answer) = context.tools.timers.as_ref().and_then(|tm| tm.missed_reply(command, &context.settings.now())) {
            self.dialog.annotate("пропущенное", &answer);
            self.speak(context, &answer, generation).await?;
            self.dialog.finish_turn("");
            return Ok(());
        }
        if let Some(timers) = &context.tools.timers
            && let Some(action) = timers.stopwatch.command(command)
        {
            let answer = timers.stopwatch.apply(action);
            self.dialog.annotate("секундомер", &answer);
            self.speak(context, &answer, generation).await?;
            self.finish_action(command, &answer);
            return Ok(());
        }
        if (context.settings.native_timers || context.settings.standalone_no_alice)
                    && let Some(answer) = context.tools.timers.as_ref().and_then(|tm| {
                        let now = context.settings.now();
                        let default_dismiss = if context.settings.alarm_button_only {
                            crate::timers::DismissMode::Button
                        } else {
                            crate::timers::DismissMode::Both
                        };
                        tm.handle_voice_with(command, &now, default_dismiss)
                    })
                {
            self.dialog.annotate("таймер", &answer);
            if context.settings.modes.alice_confirmations && crate::offline_voice::confirmed_action(&answer)
                && let Some(sound) = crate::sounds::alice_confirmation(true) {
                self.play_decoded(&sound, generation).await?;
            } else {
                self.speak(context,&answer,generation).await?;
            }
            self.finish_action(command, &answer);
            return Ok(());
        }
        if let Some(question)=crate::fastcmd::clarification(command) {
            self.dialog.annotate("уточнение",question);self.speak(context,question,generation).await?;self.dialog.finish_turn("");return Ok(());
        }
        if let Some(control)=&context.tools.music_fast {
            let answer=control(command.to_string()).await;
            if let Some(answer) = answer {
                if !answer.is_empty() {
                    self.dialog.on_bot(&answer);
                    self.speak(context, &answer, generation).await?;
                }
                self.finish_action(command, &answer);
                return Ok(());
            }
        }
        let mut close_after = false;
        self.dialog.flow.hit(crate::flow::Event::Plugins); crate::lat::mark("быстрые проверки пройдены, плагины");
        let speaker = context.tools.wait_session_speaker(Duration::from_millis(600)).await;
        let (outcome, _) = context
            .host
            .command_outcome_detail_with_speaker(command, None, speaker.as_ref())
            .await;
        self.dialog.flow.hit(crate::flow::Event::Checked); crate::lat::mark("плагины ответили");
        let answer = match outcome {
            crate::plugins::CommandOutcome::Handled(answer) => {
                close_after = crate::offline_voice::confirmed_action(&answer);
                if !answer.trim().is_empty() && self.generation.load(Ordering::SeqCst)==generation {
                    let mut h=context.history.lock().unwrap();
                    h.push(crate::llm::Turn{role:"user",content:text.to_owned()});
                    h.push(crate::llm::Turn{role:"assistant",content:answer.clone()});
                    if h.len()>12 {let n=h.len()-12;h.drain(..n);}
                }
                answer
            },
            crate::plugins::CommandOutcome::Passthrough => {
                if context.profile.is_classic() && context.profile.effective_llm_engine() == "local" {
                    "Локальный режим: команда не распознана.".to_string()
                } else {
                    let history=context.history.lock().unwrap().clone();
                    // Имя по просьбе человека звучит только в первом ответе разговора.
                    let first_turn=!history.iter().any(|t| t.role=="user");
                    let (extra,defs)=context.tools.prepare().await;
                    let llm_provider = {
                        let e = context.profile.effective_llm_engine();
                        if e.is_empty() { "classic" } else { e }
                    };
                    self.dialog.flow.hit(crate::flow::Event::Think);
                    crate::lat::mark("LLM: старт");
                    let reply=match crate::llm::ask_with_history_detail_pool(&context.host,&context.settings,&context.profile,&format!("{}{}\n{}\n{extra}",context.instructions,crate::bio::speaker_note(context.speaker.clone(), first_turn).await,crate::rules::BACKEND_RULES),&history,text,&context.tools,defs,context.gemini_pool.as_deref()).await {
                        Ok(r) => r,
                        Err(e) => return Err(self.record_failure(context, llm_provider, crate::voice_error::Stage::Connect, &e)),
                    };
                    self.dialog.flow.hit(crate::flow::Event::Answer); crate::lat::mark("LLM: ответ получен");
                    if self.dialog.stop_requested() || self.dialog.close_requested() {
                        self.dialog.finish_turn("");
                        self.close();
                        return Ok(());
                    }
                    close_after = reply.close_dialog && !crate::music::wants_keep_talking(text);
                    if self.generation.load(Ordering::SeqCst)==generation{
                        let mut h=context.history.lock().unwrap();
                        h.push(crate::llm::Turn{role:"user",content:text.to_owned()});
                        h.push(crate::llm::Turn{role:"assistant",content:reply.text.clone()});
                        if h.len()>12{let drop_n=h.len()-12;h.drain(..drop_n);}
                    }
                    reply.text
                }
            }
            crate::plugins::CommandOutcome::None => {
                if let Some(on) = crate::bluetooth::parse_bt_command(command) {
                    close_after = true;
                    if on {
                        crate::bluetooth::enable_pairing(None).unwrap_or_else(|e| format!("Bluetooth: {e}"))
                    } else {
                        crate::bluetooth::disable().unwrap_or_else(|e| format!("Bluetooth: {e}"))
                    }
                } else if let Some(va) = crate::speakervol::parse_volume_command(command) {
                    let cue = crate::sounds::Sound::for_volume_action(va);
                    // Уровень слышен сразу. Оставляем короткий сигнал, голосом сообщаем только об ошибке.
                    use crate::speakervol::{self as vol, VolumeAction};
                    let result = match va {
                        VolumeAction::Mute(m) => vol::set_mute(m),
                        VolumeAction::Set(lvl) => vol::set_alice_volume(lvl),
                        VolumeAction::Step(d) | VolumeAction::StationStep(d) => {
                            let next = (vol::speaker_volume().unwrap_or(5) + d).clamp(0, 10);
                            vol::set_alice_volume(next)
                        }
                    };
                    if self.generation.load(Ordering::SeqCst) == generation {
                        if result.is_ok() {
                            self.play_sound(cue, generation).await?;
                            self.finish_action(command, "");
                        } else {
                            let error = if matches!(va, VolumeAction::Mute(_)) {
                                "Не удалось переключить звук."
                            } else { "Не удалось изменить громкость." };
                            self.dialog.on_bot(error);
                            self.speak(context, error, generation).await?;
                            self.finish_action(command, error);
                        }
                    }
                    return Ok(());
                } else if let Some(cmd) = (!context.settings.standalone_no_alice)
                    .then(|| crate::fastcmd::alice_skill_for_opts(
                        command,
                        crate::music::allow_alice_music(
                            &context.host.music_providers(),
                            context.settings.alice_music_enabled() && !context.tools.other_player_busy(),
                            command,
                        ),
                        !context.settings.native_timers,
                    ))
                    .flatten()
                {
                    tokio::task::spawn_blocking(move||crate::alice::text(&cmd,false)).await.map_err(|e|e.to_string())??;
                    self.dialog.on_bot("Передал Алисе");self.finish_action(command, "");return Ok(());
                } else if let Some(answer) = context.tools.ha_vacuum(command).await {
                    close_after = true;
                    answer
                } else if let Some(r) = context.tools.fast_smart_home(command).await {
                    close_after = r.ok;
                    if r.ok && r.silent {
                        if self.generation.load(Ordering::SeqCst) == generation {
                            self.dialog.on_bot(&r.answer);
                            self.play_confirmation(context,command,generation).await?;
                            self.finish_action(command, &r.answer);
                        }
                        return Ok(());
                    }
                    r.answer
                } else if context.profile.is_classic() && context.profile.effective_llm_engine() == "local" {
                    "Локальный режим: команда не распознана.".to_string()
                } else {
                    let history=context.history.lock().unwrap().clone();
                    let first_turn=!history.iter().any(|t| t.role=="user");
                    let (extra,defs)=context.tools.prepare().await;
                    let llm_provider = {
                        let e = context.profile.effective_llm_engine();
                        if e.is_empty() { "classic" } else { e }
                    };
                    let instructions = format!("{}{}\n{}\n{extra}",context.instructions,crate::bio::speaker_note(context.speaker.clone(), first_turn).await,crate::rules::BACKEND_RULES);
                    // У Gemini лимит TTS считается по запросам (на бесплатном ключе небольшой),
                    // поэтому потоковый LLM→TTS включается только двумя флагами: разрешением
                    // в настройках ключа Gemini и переключателем в профиле ассистента.
                    let stream_llm_to_tts = (context.profile.effective_tts_engine() != "alice" || context.settings.alice_stream_sentences) && allows_llm_to_tts_stream(
                        context.profile.effective_tts_engine(),
                        context.settings.gemini_tts_stream_allowed,
                        context.profile.gemini_tts_stream,
                    );
                    let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<String>();
                    let llm_tx = stream_llm_to_tts.then_some(delta_tx);

                    enum StreamTurnErr { Llm(String), Tts(String) }
                    let streamed_any = AtomicBool::new(false);
                    let audio_started = AtomicBool::new(false);
                    let announced = AtomicBool::new(false);
                    let spoken_text = Mutex::new(String::new());

                    let llm_fut = async {
                        self.dialog.flow.hit(crate::flow::Event::Think);
                        let reply = match crate::llm::ask_with_history_detail_pool_stream(
                            &context.host,
                            &context.settings,
                            &context.profile,
                            &instructions,
                            &history,
                            text,
                            &context.tools,
                            defs,
                            context.gemini_pool.as_deref(),
                            llm_tx,
                        )
                        .await
                        {
                            Ok(reply) => reply,
                            Err(e) => {
                                // Голос ответа уже звучит: не обрываем tts_fut и буфер плеера,
                                // даём дозвучать уже полученным предложениям.
                                if audio_started.load(Ordering::SeqCst)
                                    || (streamed_any.load(Ordering::SeqCst) && self.sounding.load(Ordering::SeqCst))
                                {
                                    return Ok::<Result<crate::llm::AskReply, String>, StreamTurnErr>(Err(e));
                                }
                                return Err(StreamTurnErr::Llm(e));
                            }
                        };
                        self.dialog.flow.hit(crate::flow::Event::Answer);
                        if self.generation.load(Ordering::SeqCst) == generation
                            && !self.dialog.stop_requested()
                            && !self.dialog.close_requested()
                            && !reply.text.is_empty()
                        {
                            self.dialog.on_bot(&reply.text);
                            announced.store(true, Ordering::SeqCst);
                        }
                        Ok::<Result<crate::llm::AskReply, String>, StreamTurnErr>(Ok(reply))
                    };

                    let tts_fut = async {
                        if !stream_llm_to_tts {
                            return Ok::<(), StreamTurnErr>(());
                        }
                        let mut sounding: Option<Sounding<'_>> = None;
                        let mut frames_sent = 0usize;
                        let mut chunker = crate::tts_stream::SentenceChunker::default();
                        let mut first = true;
                        let mut saw_first_delta = false;
                        let mut closed = false;
                        loop {
                            if !first && !self.wait_for_player_room(generation, &mut delta_rx, &mut chunker, &mut closed, &mut saw_first_delta).await {
                                return Ok(());
                            }
                            let parts = chunker.next_batch_traced(&mut delta_rx, context.profile.effective_tts_engine() == "alice", || { self.dialog.flow.hit(crate::flow::Event::Token); }).await;
                            if parts.is_empty() || self.silenced(generation) {
                                return Ok(());
                            }
                            saw_first_delta = true;
                            for seg in parts {
                                if !first && !self.wait_for_player_room_closed(generation).await {
                                    return Ok(());
                                }
                                streamed_any.store(true, Ordering::SeqCst);
                                let before = frames_sent;
                                let keep_going = self.speak_stream_part(context, &seg, generation, &mut sounding, &mut frames_sent, first).await.map_err(StreamTurnErr::Tts)?;
                                if frames_sent > 0 {
                                    audio_started.store(true, Ordering::SeqCst);
                                }
                                if frames_sent > before {
                                    let mut spoken = spoken_text.lock().unwrap();
                                    if !spoken.is_empty() {
                                        spoken.push(' ');
                                    }
                                    spoken.push_str(&seg);
                                }
                                if !keep_going {
                                    return Ok(());
                                }
                                first = false;
                            }
                        }
                    };

                    let reply = match tokio::try_join!(llm_fut, tts_fut) {
                        Ok((Ok(r), ())) => r,
                        Ok((Err(e), ())) => {
                            log::warn!("LLM ({llm_provider}): поток оборвался после начала ответа ({e}) — доигрываю полученную часть");
                            let partial = spoken_text.lock().unwrap().clone();
                            if self.generation.load(Ordering::SeqCst) == generation
                                && !self.dialog.stop_requested()
                                && !self.dialog.close_requested()
                                && !partial.is_empty()
                            {
                                if !announced.load(Ordering::SeqCst) {
                                    self.dialog.on_bot(&partial);
                                }
                                let mut h = context.history.lock().unwrap();
                                h.push(crate::llm::Turn { role: "user", content: text.to_owned() });
                                h.push(crate::llm::Turn { role: "assistant", content: partial });
                                if h.len() > 12 {
                                    let drop_n = h.len() - 12;
                                    h.drain(..drop_n);
                                }
                            }
                            self.dialog.finish_turn("");
                            return Ok(());
                        }
                        Err(StreamTurnErr::Llm(e)) => {
                            return Err(self.record_failure(context, llm_provider, crate::voice_error::Stage::Connect, &e));
                        }
                        Err(StreamTurnErr::Tts(e)) => return Err(e),
                    };
                    if self.dialog.stop_requested() || self.dialog.close_requested() {
                        self.dialog.finish_turn("");
                        self.close();
                        return Ok(());
                    }
                    close_after = reply.close_dialog && !crate::music::wants_keep_talking(text);
                    if self.generation.load(Ordering::SeqCst)==generation{
                        let mut h=context.history.lock().unwrap();
                        h.push(crate::llm::Turn{role:"user",content:text.to_owned()});
                        h.push(crate::llm::Turn{role:"assistant",content:reply.text.clone()});
                        if h.len()>12{let drop_n=h.len()-12;h.drain(..drop_n);}
                    }
                    if self.generation.load(Ordering::SeqCst)!=generation{return Ok(());}
                    if !announced.load(Ordering::SeqCst) {
                        self.dialog.on_bot(&reply.text);
                    }
                    if !streamed_any.load(Ordering::SeqCst) {
                        self.speak(context,&reply.text,generation).await?;
                    }
                    if close_after {
                        self.finish_action(command, &reply.text);
                    } else {
                        self.dialog.finish_turn("");
                    }
                    return Ok(());
                }
            }
        };
        if self.generation.load(Ordering::SeqCst)!=generation{return Ok(());}
        self.dialog.on_bot(&answer);
        self.speak(context,&answer,generation).await?;
        if close_after {
            self.finish_action(command, &answer);
        } else {
            self.dialog.finish_turn("");
        }
        Ok(())
    }
    /// В разговоре с промптом распознанная речь идёт только текстовой модели.
    async fn answer_prompt(&self,context:&Context,text:&str,generation:u64)->Result<(),String>{
        self.check_prompt_access()?;
        if text.trim().is_empty() { return Ok(()); }
        let command=crate::fastcmd::command_for_phrase(text,&context.phrase);
        if crate::fastcmd::is_stop(&command) || crate::fastcmd::norm_text(&command)=="пауза" {
            self.dialog.request_stop();
            self.dialog.finish_turn("");
            self.close();
            return Ok(());
        }
        let history=context.history.lock().unwrap().clone();
        let access=self.prompt_access.as_ref().ok_or("Нет разрешения на разговор")?;
        self.dialog.flow.hit(crate::flow::Event::Think);
        // Инструменты доступны только после распознанного ответа человека.
        let (extra, defs) = if access.options().tools {
            context.tools.prepare().await
        } else {
            (String::new(), Vec::new())
        };
        self.check_prompt_access()?;
        if self.generation.load(Ordering::SeqCst)!=generation || self.closed.load(Ordering::SeqCst) { return Ok(()); }
        let instructions = if extra.is_empty() { context.instructions.clone() } else {
            format!("{}\n\n{}", context.instructions, extra)
        };
        let reply=crate::llm::ask_with_prompt_history_detail_pool(
            &context.host,&context.settings,&context.profile,&instructions,&history,text,
            access.options().tools.then_some(context.tools.as_ref()),defs,context.gemini_pool.as_deref(),access,
        ).await?;
        self.dialog.flow.hit(crate::flow::Event::Answer);
        self.check_prompt_access()?;
        if self.generation.load(Ordering::SeqCst)!=generation || self.closed.load(Ordering::SeqCst) { return Ok(()); }
        {
            let mut h=context.history.lock().unwrap();
            h.push(crate::llm::Turn{role:"user",content:text.to_owned()});
            h.push(crate::llm::Turn{role:"assistant",content:reply.text.clone()});
            if h.len()>12 { let n=h.len()-12; h.drain(..n); }
        }
        self.dialog.on_bot(&reply.text);
        self.speak(context,&reply.text,generation).await?;
        self.dialog.finish_turn("");
        if reply.close_dialog { self.close_after_reply(); }
        Ok(())
    }
    async fn play_confirmation(&self, context: &Context, command: &str, generation: u64) -> Result<(), String> {
        if context.settings.modes.alice_confirmations && let Some(sound) = crate::sounds::alice_confirmation(false) {
            return self.play_decoded(&sound, generation).await;
        }
        self.play_sound(crate::sounds::iot_sound_for(command), generation).await
    }

    async fn play_sound(&self, kind: crate::sounds::Sound, generation: u64) -> Result<(), String> {
        let s = crate::sounds::load(kind, self.rate());
        self.play_decoded(&s, generation).await
    }

    async fn play_decoded(&self, s: &crate::sounds::DecodedSound, generation: u64) -> Result<(), String> {
        let rate = self.rate();
        let samples: Vec<i16> = if s.rate == rate {
            if s.native {
                s.pcm.iter().map(|&v| (v as f64 * 0.16) as i16).collect()
            } else {
                s.pcm.clone()
            }
        } else {
            let n = (s.pcm.len() * rate) / s.rate.max(1);
            (0..n).map(|i| {
                let pos = i as f64 * s.rate as f64 / rate as f64;
                let idx = (pos as usize).min(s.pcm.len().saturating_sub(1));
                let next = (idx + 1).min(s.pcm.len().saturating_sub(1));
                let frac = pos - idx as f64;
                let v = s.pcm[idx] as f64 * (1.0 - frac) + s.pcm[next] as f64 * frac;
                (if s.native { v * 0.16 } else { v }) as i16
            }).collect()
        };
        let _sounding = Sounding::new(&self.sounding);
        for chunk in samples.chunks(1200) {
            let mut pcm = chunk.to_vec();
            loop {
                if self.generation.load(Ordering::SeqCst) != generation {
                    return Ok(());
                }
                let tx = self.out.lock().unwrap().clone().ok_or("Разговор закрыт")?;
                match tx.try_send(pcm) {
                    Ok(()) => break,
                    Err(std::sync::mpsc::TrySendError::Full(data)) => pcm = data,
                    Err(_) => return Ok(()),
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        Ok(())
    }
    /// Говорить больше не надо: перебили, закрыли разговор или плагин лишился разрешения.
    fn silenced(&self, generation: u64) -> bool {
        self.closed.load(Ordering::SeqCst) || self.prompt_revoked() || self.generation.load(Ordering::SeqCst) != generation
    }

    /// Пока в очереди плеера уже достаточно готового звука, не открываем следующий HTTP-запрос TTS,
    /// продолжая принимать дельты от LLM в `chunker` (защита от переполнения 60-секундной очереди плеера
    /// и от лишнего расхода TTS при перебивании).
    async fn wait_for_player_room(
        &self,
        generation: u64,
        delta_rx: &mut mpsc::UnboundedReceiver<String>,
        chunker: &mut crate::tts_stream::SentenceChunker,
        closed: &mut bool,
        saw_first_delta: &mut bool,
    ) -> bool {
        if self.player_lag_ms.load(Ordering::Relaxed) < TTS_LAG_HIGH_MS {
            return !self.silenced(generation);
        }
        let mut last_lag = self.player_lag_ms.load(Ordering::Relaxed);
        let mut stalled_since = tokio::time::Instant::now();
        while self.player_lag_ms.load(Ordering::Relaxed) > TTS_LAG_LOW_MS {
            if self.silenced(generation) {
                return false;
            }
            let lag = self.player_lag_ms.load(Ordering::Relaxed);
            if lag < last_lag {
                last_lag = lag;
                stalled_since = tokio::time::Instant::now();
            } else if stalled_since.elapsed() >= TTS_LAG_STAGNATION_TIMEOUT {
                log::warn!("TTS backpressure: очередь плеера ({lag} мс) не убывает >10 с — прерываю ожидание");
                return false;
            }
            if !*closed {
                tokio::select! {
                    biased;
                    delta = delta_rx.recv() => match delta {
                        Some(d) => {
                            if !*saw_first_delta {
                                *saw_first_delta = true; self.dialog.flow.hit(crate::flow::Event::Token);
                                crate::lat::mark("LLM: первый токен");
                            }
                            chunker.push(&d);
                        }
                        None => *closed = true,
                    },
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            } else {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        !self.silenced(generation)
    }

    async fn wait_for_player_room_closed(&self, generation: u64) -> bool {
        if self.player_lag_ms.load(Ordering::Relaxed) < TTS_LAG_HIGH_MS {
            return !self.silenced(generation);
        }
        let mut last_lag = self.player_lag_ms.load(Ordering::Relaxed);
        let mut stalled_since = tokio::time::Instant::now();
        while self.player_lag_ms.load(Ordering::Relaxed) > TTS_LAG_LOW_MS {
            if self.silenced(generation) {
                return false;
            }
            let lag = self.player_lag_ms.load(Ordering::Relaxed);
            if lag < last_lag {
                last_lag = lag;
                stalled_since = tokio::time::Instant::now();
            } else if stalled_since.elapsed() >= TTS_LAG_STAGNATION_TIMEOUT {
                log::warn!("TTS backpressure: очередь плеера ({lag} мс) не убывает >10 с — прерываю ожидание");
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        !self.silenced(generation)
    }

    async fn send_pcm_frame<'a>(
        &'a self,
        mut pcm: Vec<i16>,
        generation: u64,
        sounding: &mut Option<Sounding<'a>>,
        frames_sent: &mut usize,
    ) -> Result<bool, String> {
        if pcm.is_empty() {
            return Ok(true);
        }
        if sounding.is_none() {
            crate::lat::mark("TTS: первый звук в плеере");
            *sounding = Some(Sounding::new(&self.sounding));
        }
        loop {
            if self.silenced(generation) {
                return Ok(false);
            }
            let tx = self.out.lock().unwrap().clone().ok_or("Разговор закрыт")?;
            match tx.try_send(pcm) {
                Ok(()) => {
                    *frames_sent += 1;
                    return Ok(true);
                }
                Err(std::sync::mpsc::TrySendError::Full(data)) => pcm = data,
                Err(_) => return Ok(false),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn play_pcm_http_stream<'a>(
        &'a self,
        mut response: reqwest::Response,
        rate: usize,
        format: crate::tts_stream::PcmFormat,
        generation: u64,
        sounding: &mut Option<Sounding<'a>>,
        frames_sent: &mut usize,
    ) -> Result<(), String> {
        let mut streamer = crate::tts_stream::PcmStreamer::new(rate, format)?;
        loop {
            if self.silenced(generation) {
                return Ok(());
            }
            let chunk = match tokio::time::timeout(Duration::from_secs(15), response.chunk()).await {
                Ok(Ok(Some(bytes))) => bytes,
                Ok(Ok(None)) => break,
                Ok(Err(e)) => return Err(format!("Обрыв потока TTS: {}", crate::net::short(&e))),
                Err(_) => return Err("Поток TTS не отвечает".into()),
            };
            for frame in streamer.push_bytes(&chunk)? {
                if !self.send_pcm_frame(frame, generation, sounding, frames_sent).await? {
                    return Ok(());
                }
            }
        }
        if !streamer.received_audio() {
            return Err("Поток TTS вернул пустой звук".into());
        }
        for frame in streamer.finish()? {
            if !self.send_pcm_frame(frame, generation, sounding, frames_sent).await? {
                return Ok(());
            }
        }
        Ok(())
    }

    async fn send_buffered_tts<'a>(
        &'a self,
        result: &Value,
        generation: u64,
        sounding: &mut Option<Sounding<'a>>,
        frames_sent: &mut usize,
    ) -> Result<(), String> {
        let samples = tts_samples(result)?;
        crate::lat::mark("TTS: синтез готов, отдаю в плеер");
        for chunk in samples.chunks(1200) {
            if !self.send_pcm_frame(chunk.to_vec(), generation, sounding, frames_sent).await? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Озвучивает очередной сегмент из потока LLM; если начало ответа уже прозвучало,
    /// повторяет неначатый сегмент один раз и не закрывает разговор при сбое хвоста.
    async fn speak_stream_part<'a>(
        &'a self,
        context: &Context,
        seg: &str,
        generation: u64,
        sounding: &mut Option<Sounding<'a>>,
        frames_sent: &mut usize,
        first: bool,
    ) -> Result<bool, String> {
        if context.profile.effective_tts_engine() == "alice" {
            if self.silenced(generation) { return Ok(false); }
            self.dialog.flow.hit(crate::flow::Event::Synthesis); crate::lat::mark(&format!("Тайминг Алиса: сегмент first={first} chars={}", seg.chars().count()));
            self.speak_alice(context, seg, generation).await?;
            return Ok(!self.silenced(generation));
        }
        let before = *frames_sent;
        match self.speak_segment(context, seg, generation, sounding, frames_sent, first).await {
            Ok(()) => Ok(true),
            Err(err) if *frames_sent == 0 => Err(err),
            Err(mut err) => {
                if *frames_sent == before
                    && !self.closed.load(Ordering::SeqCst)
                    && self.generation.load(Ordering::SeqCst) == generation
                {
                    *self.last_failure.lock().unwrap() = None;
                    match self.speak_segment(context, seg, generation, sounding, frames_sent, false).await {
                        Ok(()) => return Ok(true),
                        Err(retry_err) => err = retry_err,
                    }
                }
                *self.last_failure.lock().unwrap() = None;
                log::warn!("озвучка: конец ответа не прозвучал ({})",
                    crate::llm::prompt_error(err, self.prompt_access.is_some()));
                Ok(false)
            }
        }
    }

    async fn finish_plugin_stream_response<'a>(
        &'a self,
        context: &Context,
        id: &str,
        voice: &str,
        text: &str,
        first_res: &Value,
        generation: u64,
        sounding: &mut Option<Sounding<'a>>,
        frames_sent: &mut usize,
    ) -> Result<(), String> {
        match context.host.open_plugin_tts_stream(id, &first_res["stream"]).await {
            Ok(stream) => match self
                .play_pcm_http_stream(stream.response, stream.rate, stream.format, generation, sounding, frames_sent)
                .await
            {
                Ok(()) => Ok(()),
                Err(e) => Err(self.record_failure(context, id, crate::voice_error::Stage::Connect, &e))
            },
            Err(crate::plugins::PluginTtsOpenError::HttpStatus { status, message })
                if first_res["fallback_on_error"] == true =>
            {
                log::warn!("TTS ({id}): {}, переключаюсь на резервный путь плагина", crate::llm::prompt_error(message, self.prompt_access.is_some()));
                let fb_req = json!({"text": text, "voice": voice, "model": context.profile.tts_model, "language": context.settings.language, "stream": false, "stream_error_status": status});
                let result = match context.host.plugin_tts(id, fb_req).await {
                    Ok(v) => v,
                    Err(e) => {
                        return Err(self.record_failure(context, id, crate::voice_error::Stage::Connect, &e));
                    }
                };
                self.send_buffered_tts(&result, generation, sounding, frames_sent).await
            }
            Err(err) => {
                Err(self.record_failure(context, id, crate::voice_error::Stage::Connect, &err.into_message()))
            }
        }
    }

    async fn speak_alice(&self, context: &Context, text: &str, generation: u64) -> Result<(), String> {
        self.check_prompt_access()?;
        if self.silenced(generation) || text.trim().is_empty() { return Ok(()); }
        if context.settings.standalone_no_alice || !crate::alice::present() {
            return Err(self.record_failure(context, "alice", crate::voice_error::Stage::Connect, "Штатная Алиса недоступна"));
        }
        let _sounding = Sounding::new(&self.sounding);
        self.dialog.flow.hit(crate::flow::Event::Synthesis); crate::lat::mark("Тайминг Алиса: передача ответа");
        let phrase = text.to_owned();
        // При отмене задачи закрывается приёмник, и поток останавливает свою озвучку.
        let (stop, guard) = tokio::sync::oneshot::channel::<()>();
        let native = self.dialog.native.clone();
        let mut speech = tokio::task::spawn_blocking(move || {
            crate::alice::vocalize_tracked(&phrase, Duration::from_secs(90), || stop.is_closed(), Some(&native))
        });
        loop {
            tokio::select! {
                result = &mut speech => {
                    if self.silenced(generation) { return Ok(()); }
                    return result.unwrap_or_else(|_| Err("Сбой озвучки Алисы".into()))
                        .map_err(|e| self.record_failure(context, "alice", crate::voice_error::Stage::Stream, &e));
                }
                _ = tokio::time::sleep(Duration::from_millis(50)) => {
                    if self.silenced(generation) {
                        drop(guard);
                        let _ = speech.await;
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn speak(&self, context: &Context, text: &str, generation: u64) -> Result<(), String> {
        self.check_prompt_access()?;
        let provider = context.profile.effective_tts_engine();
        if provider == "alice" {
            return self.speak_alice(context, text, generation).await;
        }
        if provider == "none" {
            self.dialog.flow.hit(crate::flow::Event::Synthesis); crate::lat::mark("TTS: старт");
            let ok = !text.starts_with("Не ")
                && !text.starts_with("Локальный режим")
                && !text.starts_with("Ошибка");
            return self
                .play_sound(
                    if ok {
                        crate::sounds::Sound::TurnOn
                    } else {
                        crate::sounds::Sound::Error
                    },
                    generation,
                )
                .await;
        }
        // Потоковые провайдеры (встроенные OpenAI/ElevenLabs и подтверждённые потоковые плагины)
        // отдают первый звук сразу и без разрыва интонации в одном запросе.
        // У Gemini лимит считается по запросам, и он небольшой: там ответ тоже просим целиком.
        let single_request = matches!(provider, "openai" | "elevenlabs" | "gemini")
            || context.host.plugin_supports_tts_stream(provider);
        let parts = if single_request {
            vec![text.to_owned()]
        } else {
            crate::speech_parts::split(text)
        };
        if parts.len() <= 1 {
            let mut sounding = None;
            let mut frames_sent = 0usize;
            let single = parts.first().map(String::as_str).unwrap_or(text);
            return self.speak_segment(context, single, generation, &mut sounding, &mut frames_sent, true).await;
        }
        // Плагин озвучки, чья поддержка `stream` ещё не подтверждена (или буферный плагин):
        // первую часть запрашиваем с `stream = true`. Если плагин вернул поток — запоминаем это
        // и склеиваем остаток в один потоковый запрос; иначе идём конвейером `speech_parts`.
        self.dialog.flow.hit(crate::flow::Event::Synthesis); crate::lat::mark("TTS: старт");
        let voice = tts_voice(context);
        let first_req = json!({"text": &parts[0], "voice": voice, "model": context.profile.tts_model, "language": context.settings.language, "stream": true});
        let first_res = match context.host.plugin_tts(provider, first_req).await {
            Ok(v) => v,
            Err(e) => {
                return Err(self.record_failure(context, provider, crate::voice_error::Stage::Connect, &e));
            }
        };
        if first_res["stream"].is_object() {
            context.host.mark_plugin_tts_stream(provider);
            let mut sounding = None;
            let mut frames_sent = 0usize;
            self.finish_plugin_stream_response(
                context,
                provider,
                voice,
                &parts[0],
                &first_res,
                generation,
                &mut sounding,
                &mut frames_sent,
            )
            .await?;
            if self.silenced(generation) {
                return Ok(());
            }
            let rest = parts[1..].join(" ");
            if !rest.is_empty() {
                let _ = self.speak_stream_part(context, &rest, generation, &mut sounding, &mut frames_sent, false).await?;
            }
            return Ok(());
        }
        let first_pcm = match tts_samples(&first_res) {
            Ok(pcm) => pcm,
            Err(e) => {
                return Err(self.record_failure(context, provider, crate::voice_error::Stage::Connect, &e));
            }
        };
        let first_slot = Mutex::new(Some(first_pcm));
        // Ответ считается звучащим и между частями: перебить его можно в любой момент.
        let (asked, sounding) = (AtomicU64::new(0), std::sync::OnceLock::new());
        crate::speech_parts::speak(
            parts,
            |part| {
                let start = asked.fetch_add(1, Ordering::SeqCst) == 0;
                let cached = if start { first_slot.lock().unwrap().take() } else { None };
                async move {
                    if let Some(pcm) = cached {
                        return Ok(pcm);
                    }
                    let sound = self.synthesize_plugin(context, provider, voice, &part).await;
                    // Начало ответа уже звучит: это не сбой, из-за которого закрывают разговор.
                    if sound.is_err() && !start {
                        *self.last_failure.lock().unwrap() = None;
                    }
                    sound
                }
            },
            |samples| {
                sounding.get_or_init(|| {
                    crate::lat::mark("TTS: синтез готов, отдаю в плеер");
                    Sounding::new(&self.sounding)
                });
                self.play_samples(samples, generation)
            },
        )
        .await
    }

    /// Озвучить очередную часть буферным плагином: 24 кГц моно (для конвейера `speech_parts`).
    async fn synthesize_plugin(&self, context: &Context, id: &str, voice: &str, text: &str) -> Result<Vec<i16>, String> {
        let req = json!({"text": text, "voice": voice, "model": context.profile.tts_model, "language": context.settings.language});
        let result = match context.host.plugin_tts(id, req).await {
            Ok(v) => v,
            Err(e) => {
                return Err(self.record_failure(context, id, crate::voice_error::Stage::Connect, &e));
            }
        };
        tts_samples(&result)
    }

    /// Отдать звук в плеер. `None` — ответ перебили или разговор закрыт.
    async fn play_samples(&self, samples: Vec<i16>, generation: u64) -> Result<Option<Duration>, String> {
        for chunk in samples.chunks(1200) {
            let mut pcm = chunk.to_vec();
            loop {
                if self.silenced(generation) {
                    return Ok(None);
                }
                let tx = self.out.lock().unwrap().clone().ok_or("Разговор закрыт")?;
                match tx.try_send(pcm) {
                    Ok(()) => break,
                    Err(std::sync::mpsc::TrySendError::Full(data)) => pcm = data,
                    Err(_) => return Ok(None),
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        Ok(Some(Duration::from_secs_f64(samples.len() as f64 / 24000.0)))
    }

    /// Gemini: один запрос на весь ответ (лимит там по запросам), звук идёт потоком.
    /// Модель без потока отвечает целиком.
    async fn speak_gemini<'a>(
        &'a self,
        context: &Context,
        text: &str,
        generation: u64,
        sounding: &mut Option<Sounding<'a>>,
        frames_sent: &mut usize,
    ) -> Result<(), String> {
        self.check_prompt_access()?;
        let model = tts_model(context);
        let fail = |why: &str| self.record_failure(context, "gemini", crate::voice_error::Stage::Connect, why);
        let mut refused = None;
        if streams(model) {
            match self.speak_stream(context, model, text, generation, sounding, frames_sent).await {
                Ok(()) => return Ok(()),
                // Минуту уже промолчали: вторую на обычный запрос не тратим.
                Err(why) if why.contains("вовремя") => return Err(fail(&why)),
                Err(why) => {
                    log::info!("озвучка: поток не открылся ({}), прошу ответ целиком",
                        crate::llm::prompt_error(why.clone(), context.prompt_access.is_some()).chars().take(160).collect::<String>());
                    refused = Some(why);
                }
            }
        }
        let body = gemini_tts_body(text, tts_voice(context));
        let result = gemini_voice_request(&context.gemini(), "tts", model, body, Duration::from_secs(60)).await.map_err(|why| fail(&why))?;
        let samples = tts_samples(&result)?;
        if let Some(why) = refused {
            stream_refused(model, &why);
        }
        crate::lat::mark("TTS: синтез готов, отдаю в плеер");
        for chunk in samples.chunks(1200) {
            if !self.send_pcm_frame(chunk.to_vec(), generation, sounding, frames_sent).await? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Озвучить ответ потоком Gemini. Ошибка — не прозвучало ничего, и ответ можно попросить целиком.
    async fn speak_stream<'a>(
        &'a self,
        context: &Context,
        model: &str,
        text: &str,
        generation: u64,
        sounding: &mut Option<Sounding<'a>>,
        frames_sent: &mut usize,
    ) -> Result<(), String> {
        let (sound, mut pieces) = mpsc::unbounded_channel();
        let gemini = context.gemini();
        let body = gemini_stream_body(model, text, tts_voice(context), None);
        self.play_stream_into(
            async move { gemini_stream(&gemini, model, body, Duration::from_secs(60), &sound).await },
            &mut pieces,
            generation,
            sounding,
            frames_sent,
        )
        .await
    }

    #[cfg(test)]
    async fn play_stream(
        &self,
        make: impl Future<Output = Result<Result<(), String>, String>>,
        pieces: &mut mpsc::UnboundedReceiver<Vec<i16>>,
        generation: u64,
    ) -> Result<(), String> {
        let mut sounding = None;
        let mut frames_sent = 0usize;
        self.play_stream_into(make, pieces, generation, &mut sounding, &mut frames_sent).await
    }

    /// Отдавать в плеер куски, пока запрос `make` их присылает. Ответ перебили — запрос отменяется.
    async fn play_stream_into<'a>(
        &'a self,
        make: impl Future<Output = Result<Result<(), String>, String>>,
        pieces: &mut mpsc::UnboundedReceiver<Vec<i16>>,
        generation: u64,
        sounding: &mut Option<Sounding<'a>>,
        frames_sent: &mut usize,
    ) -> Result<(), String> {
        let play = async {
            while let Some(pcm) = pieces.recv().await {
                for chunk in pcm.chunks(1200) {
                    match self.send_pcm_frame(chunk.to_vec(), generation, sounding, frames_sent).await {
                        Ok(true) => {}
                        Ok(false) => return Err(None),
                        Err(e) => return Err(Some(e)),
                    }
                }
            }
            Ok(())
        };
        match tokio::try_join!(async { make.await.map_err(Some) }, play) {
            Ok((Err(why), ())) => {
                log::warn!("озвучка: конец ответа не прозвучал ({})", crate::llm::prompt_error(why, self.prompt_access.is_some()));
                Ok(())
            }
            Ok(_) | Err(None) => Ok(()),
            Err(Some(why)) => Err(why),
        }
    }

    async fn speak_segment<'a>(
        &'a self,
        context: &Context,
        text: &str,
        generation: u64,
        sounding: &mut Option<Sounding<'a>>,
        frames_sent: &mut usize,
        first_segment: bool,
    ) -> Result<(), String> {
        if first_segment {
            self.dialog.flow.hit(crate::flow::Event::Synthesis); crate::lat::mark("TTS: старт");
        }
        let provider = context.profile.effective_tts_engine();
        if provider == "none" {
            let ok = !text.starts_with("Не ")
                && !text.starts_with("Локальный режим")
                && !text.starts_with("Ошибка");
            return self
                .play_sound(
                    if ok {
                        crate::sounds::Sound::TurnOn
                    } else {
                        crate::sounds::Sound::Error
                    },
                    generation,
                )
                .await;
        }
        if provider == "gemini" {
            return self.speak_gemini(context, text, generation, sounding, frames_sent).await;
        }
        self.check_prompt_access()?;
        let voice = tts_voice(context);
        let result = match provider {
            "openai" => {
                let model = if context.profile.tts_model.is_empty() { "gpt-4o-mini-tts" } else { &context.profile.tts_model };
                let body = json!({"model": model, "voice": voice, "input": text});
                let params = json!({"op": "tts", "key": &context.settings.openai_key, "voice": voice, "body": body});
                let rt = context.host.provider("openai")?;
                match rt.tts_stream(params.clone(), Duration::from_secs(30)).await {
                    Ok(Some((resp, rate))) => {
                        return match self.play_pcm_http_stream(resp, rate, crate::tts_stream::PcmFormat::RawPcm, generation, sounding, frames_sent).await {
                            Ok(()) => Ok(()),
                            Err(e) => Err(self.record_failure(context, "openai", crate::voice_error::Stage::Connect, &e))
                        };
                    }
                    Ok(None) => match rt.request("openai", params, Duration::from_secs(60)).await {
                        Ok(v) => v,
                        Err(e) => return Err(self.record_failure(context, "openai", crate::voice_error::Stage::Connect, &e))
                    },
                    Err(e) => return Err(self.record_failure(context, "openai", crate::voice_error::Stage::Connect, &e))
                }
            }
            "elevenlabs" => {
                let model = if context.profile.tts_model.is_empty() { crate::settings::ELEVEN_DEFAULT_MODEL } else { &context.profile.tts_model };
                let body = json!({"text": text, "model_id": model});
                let params = json!({"op": "tts", "key": &context.settings.elevenlabs_key, "voice": voice, "body": body});
                let rt = context.host.provider("elevenlabs")?;
                match rt.tts_stream(params.clone(), Duration::from_secs(30)).await {
                    Ok(Some((resp, rate))) => {
                        return match self.play_pcm_http_stream(resp, rate, crate::tts_stream::PcmFormat::RawPcm, generation, sounding, frames_sent).await {
                            Ok(()) => Ok(()),
                            Err(e) => Err(self.record_failure(context, "elevenlabs", crate::voice_error::Stage::Connect, &e))
                        };
                    }
                    Ok(None) => match rt.request("elevenlabs", params, Duration::from_secs(60)).await {
                        Ok(v) => v,
                        Err(e) => return Err(self.record_failure(context, "elevenlabs", crate::voice_error::Stage::Connect, &e))
                    },
                    Err(e) => return Err(self.record_failure(context, "elevenlabs", crate::voice_error::Stage::Connect, &e))
                }
            }
            id => {
                let base_req = json!({"text": text, "voice": voice, "model": context.profile.tts_model, "language": context.settings.language, "stream": true});
                let first_res = match context.host.plugin_tts(id, base_req).await {
                    Ok(v) => v,
                    Err(e) => return Err(self.record_failure(context, id, crate::voice_error::Stage::Connect, &e))
                };
                if first_res["stream"].is_object() {
                    context.host.mark_plugin_tts_stream(id);
                    return self
                        .finish_plugin_stream_response(context, id, voice, text, &first_res, generation, sounding, frames_sent)
                        .await;
                } else {
                    first_res
                }
            }
        };
        self.send_buffered_tts(&result, generation, sounding, frames_sent).await
    }
}
impl Session for Classic {
    fn capturing_phrase(&self) -> bool {
        self.capture_progress.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_secs(1))
    }
    fn classic_mic(&self) -> crate::settings::ClassicMic { self.mic_mode }
    fn handles_commands(&self)->bool{true}
    fn submit_native(&self,text:String)->bool {
        self.native_stt && !self.closed.load(Ordering::SeqCst) && !text.trim().is_empty()
            && self.say.try_send(Speech::Native(text)).is_ok()
    }
    fn needs_settled_playback(&self) -> bool { !self.streaming_stt }
    fn feed(&self,pcm:&[i16]){
        if self.native_stt { return; }
        if self.closed.load(Ordering::SeqCst) || self.prompt_revoked() { return; }
        if !self.streaming_stt {
            let _ = self.frames.try_send(CapturePacket { epoch: 0, echo: 0, pcm: pcm.to_vec() });
            return;
        }
        if self.dialog.followups_blocked() || pcm.is_empty() {
            return;
        }
        let epoch = self.capture_epoch.load(Ordering::Acquire);
        // The marker belongs to the next captured samples, even if this
        // packet is later discarded on overflow or by a replacement request.
        let echo = self.reply_echo.swap(0, Ordering::SeqCst);
        if self.lost_pcm.load(Ordering::Acquire) {
            return;
        }
        let samples = pcm.len() as u64;
        let limit = u64::from(jarvis_plugin_sdk::streaming_stt::MAX_SAMPLES);
        if let Ok(slot) = self.frames.try_reserve()
            && let Ok(previous) = self.capture_queued.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |queued| {
                queued.checked_add(samples).filter(|&total| total <= limit)
            })
        {
            let queued = previous + samples;
            self.capture_peak.fetch_max(queued, Ordering::Relaxed);
            slot.send(CapturePacket { epoch, echo, pcm: pcm.to_vec() });
            return;
        }
        if !self.lost_pcm.swap(true, Ordering::AcqRel) {
            self.capture_overflow.notify_one();
        }
    }
    fn expect_reply_echo(&self,samples:usize){self.reply_echo.store(samples,Ordering::SeqCst);}
    fn take_audio(&self)->Option<Receiver<Vec<i16>>>{self.audio.lock().unwrap().take()}
    fn rate(&self)->usize{24000}
    fn ready(&self,_:Duration)->Result<(),String>{Ok(())}
    fn say(&self,text:&str)->Result<(),String>{
        if self.prompt_access.is_some() {
            return Err("Команды недоступны в разговоре плагина с инструкциями".into());
        }
        let slot = self.say.try_reserve().map_err(|error| error.to_string())?;
        if self.streaming_stt {
            // The actor may already have both older and newer PCM in its inbox.
            // Only an accepted request invalidates the preceding audio.
            self.capture_epoch.fetch_add(1, Ordering::AcqRel);
        }
        slot.send(Speech::Say(text.to_owned()));
        Ok(())
    }
    fn submit_result(&self,delivery:crate::deferred::Delivery)->Result<(),String>{
        self.say.try_send(Speech::Result(delivery)).map_err(|e|e.to_string())
    }
    fn close(&self){
        if let Some(access) = &self.prompt_access { access.close(); }
        self.closed.store(true,Ordering::SeqCst);self.stop.notify_one();
    }
    fn dialog(&self)->&Dialog{&self.dialog}
    fn speech_onset(&self){if !self.closed.load(Ordering::SeqCst){self.onset.notify_one();}}
    fn wake_interrupt(&self) {
        self.dialog.mute();
        if self.dialog.native.snapshot().active() { self.onset.notify_one(); }
    }
    fn interrupted(&self)->bool{self.interrupted.swap(false,Ordering::SeqCst)}
    fn backpressure_audio(&self)->bool{true}
    fn set_player_lag(&self,lag:Duration){self.player_lag_ms.store(lag.as_millis().min(u64::MAX as u128) as u64,Ordering::Relaxed);}
    fn last_failure(&self)->Option<crate::voice_error::VoiceFailure>{self.last_failure.lock().unwrap().clone()}
}
/// Пороги запаса в очереди плеера для троттлинга следующих сегментов потокового TTS.
const TTS_LAG_HIGH_MS: u64 = 15_000;
const TTS_LAG_LOW_MS: u64 = 10_000;
const TTS_LAG_STAGNATION_TIMEOUT: Duration = Duration::from_secs(10);
/// Сколько звука до начала речи уходит в распознавание: 0,3 с.
const PREROLL: usize = 4800;
/// Пока звучит ответ, подтверждение голоса может прийти лишь на ударном слоге.
const BARGE_PREROLL: usize = 16_000 * 800 / 1000;
/// Пауза, после которой звук поверх отклика можно выбросить: 0,2 с.
const ECHO_GAP: usize = 3200;
/// Полсекунды кусками по 20 мс: за это время громкость речи успевает заметно упасть, а ровного шума — нет.
const STEADY_CHUNKS: usize = 25;

pub(crate) struct Capture {
    preroll: Vec<i16>,
    speech: Vec<i16>,
    silence: usize,
    speaking: bool,
    voiced_frames: usize,
    silence_limit: usize,
    use_peak: bool,
    boost_db: i64,
    activity: crate::engine::InputActivity,
    echo: usize,   // ещё столько отсчётов может звучать отклик
    quiet: usize,  // тишина подряд перед речью: по ней видно, что поверх отклика никто не говорит
    barge_confirmed: bool,
    playback_loud_frames: usize, // устойчивые громкие кадры поверх активного TTS для прямого перебивания
    levels: std::collections::VecDeque<f32>, // громкость последних кадров для оценки фона
}

impl Default for Capture {
    fn default() -> Self {
        Self::new(0.7, 24.0, 0)
    }
}

impl Capture {
    /// Звук уже усилен на `boost_db`: фон усиливаем так же, а порог второй раз не опускаем.
    fn boosted(silence_s: f64, background: f32, boost_db: i64) -> Self {
        let gain = 10f32.powf(boost_db.clamp(0, 24) as f32 / 20.0);
        Self::new(silence_s, background * gain, 0)
    }

    fn new(silence_s: f64, initial_background: f32, boost_db: i64) -> Self {
        let silence_limit = (silence_s.clamp(0.4, 5.0) * 16000.0).round() as usize;
        Self {
            preroll: Vec::new(),
            speech: Vec::new(),
            silence: 0,
            speaking: false,
            voiced_frames: 0,
            silence_limit,
            use_peak: true,
            boost_db,
            activity: crate::engine::InputActivity::with_background(initial_background),
            echo: 0,
            quiet: ECHO_GAP,
            barge_confirmed: false,
            playback_loud_frames: 0,
            levels: Default::default(),
        }
    }

    fn clear_playback_barge(&mut self) {
        self.playback_loud_frames = 0;
    }

    /// Начать захват новой фразы сразу после подтверждённого перебивания (`speech_onset`), сохранив preroll.
    fn begin_barge_capture(&mut self, boost_db: i64) {
        if self.barge_confirmed {
            return;
        }
        self.barge_confirmed = true;
        self.levels.clear();
        self.playback_loud_frames = 0;
        self.silence = 0;
        self.voiced_frames = self.voiced_frames.max(2);
        // Плеер ещё звучит после окончания синтеза. VAD уже мог начать эту же фразу.
        if !self.speaking {
            self.speaking = true;
            self.speech = std::mem::take(&mut self.preroll);
        }
        let start = self.speech.len().saturating_sub(BARGE_PREROLL);
        let prefix = &mut self.speech[start..];
        let extra = (crate::settings::MIC_BOOST_DB.1 - boost_db).clamp(0, 12);
        jarvis_dsp::audio::gain_pcm(prefix, extra);
        log::info!("перебивание: захват до подтверждения {} мс, усиление +{} дБ", prefix.len() / 16, extra);
    }

    fn feed_during_playback(&mut self, pcm: &[i16], barge: bool, boost_db: i64) -> bool {
        const BARGE_MEAN_ABS: f32 = 450.0;
        const BARGE_CONSECUTIVE_FRAMES: usize = 6; // 120 мс устойчивой громкой речи
        self.barge_confirmed = false;
        self.speaking = false;
        self.speech.clear();
        self.silence = 0;
        self.voiced_frames = 0;
        if !barge {
            self.playback_loud_frames = 0;
            self.preroll.clear();
            return false;
        }
        let mut chunks = pcm.chunks(320);
        while let Some(chunk) = chunks.next() {
            self.preroll.extend_from_slice(chunk);
            if self.preroll.len() > BARGE_PREROLL {
                let drop_n = self.preroll.len() - BARGE_PREROLL;
                self.preroll.drain(..drop_n);
            }
            if chunk.len() < 64 {
                continue;
            }
            let mean_abs = chunk.iter().map(|v| f32::from(v.unsigned_abs())).sum::<f32>() / chunk.len() as f32;
            if mean_abs >= BARGE_MEAN_ABS {
                self.playback_loud_frames += 1;
                if self.playback_loud_frames >= BARGE_CONSECUTIVE_FRAMES {
                    self.begin_barge_capture(boost_db);
                    for rest in chunks {
                        self.speech.extend_from_slice(rest);
                    }
                    return true;
                }
            } else {
                self.playback_loud_frames = 0;
            }
        }
        false
    }

    fn reset_stream(&mut self) {
        self.levels.clear();
        self.preroll.clear();
        self.speech.clear();
        self.speaking = false;
        self.voiced_frames = 0;
        self.silence = 0;
        self.echo = 0;
        self.quiet = ECHO_GAP;
    }

    fn expect_stream_echo(&mut self, samples: usize, stream: &mut Candidate) {
        if samples == 0 {
            return;
        }
        self.expect_echo(self.echo.max(samples));
        if self.speaking && self.voiced_frames == 1 {
            // Echo cannot confirm an isolated noise frame. Keep the audio
            // in case speech continues through the end of the echo.
            stream.take();
            self.preroll = std::mem::take(&mut self.speech);
            self.speaking = false;
            self.voiced_frames = 0;
            self.silence = 0;
        }
    }

    fn skip_until_silence(&mut self, chunk: &[i16]) -> bool {
        self.echo = self.echo.saturating_sub(chunk.len());
        if (chunk.len() >= 64 && self.activity.observe(chunk, true, self.boost_db))
            || crate::engine::loud(chunk)
        {
            self.silence = 0;
        } else {
            self.silence += chunk.len();
        }
        self.silence >= self.silence_limit
    }

    pub(crate) fn local(silence_s: f64, background: f32, boost_db: i64) -> Self {
        Self { use_peak: false, ..Self::new(silence_s, background, boost_db) }
    }

    /// Фраза не начнётся, пока звучит отклик. Сам звук сохраняется: если человек заговорил
    /// поверх «Да?» и продолжает, начало его фразы не потеряется.
    pub(crate) fn expect_echo(&mut self, samples: usize) {
        if samples > 0 {
            self.echo = samples;
            self.quiet = 0;
        }
    }

    /// Шум, который стал громче запомненного фона (чайник, вентилятор), иначе выглядит как речь без конца:
    /// пока «человек говорит», фон не переучивается, и модель зря ждёт решения распознавателя.
    fn steady_noise(&mut self, chunk: &[i16]) -> bool {
        if chunk.len() < 320 { return false; }
        if self.use_peak {
            // Classic can see sustained vowels. Only learn a stable noise floor
            // with no pitch evidence and a noise-like crest factor.
            if !self.speaking || self.voiced_frames < 2 {
                self.levels.clear();
                return false;
            }
            let mean = chunk.iter().map(|v| f32::from(v.unsigned_abs())).sum::<f32>() / chunk.len() as f32;
            let peak = chunk.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0) as f32;
            if mean < 1.0 || (peak < mean * 2.2 && mean > self.activity.background() * 2.0)
                || crate::engine::voice_input::voiced(chunk) {
                self.levels.clear();
                return false;
            }
        }
        if self.levels.len() == STEADY_CHUNKS { self.levels.pop_front(); }
        self.levels.push_back(chunk.iter().map(|v| f32::from(v.unsigned_abs())).sum::<f32>() / chunk.len() as f32);
        let (min, max) = self.levels.iter().fold((f32::MAX, 0f32), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        if self.levels.len() < STEADY_CHUNKS || max >= min * 2.0 { return false; }
        // Временное усиление при перебивании не должно менять оценку фона следующей команды.
        if self.barge_confirmed { return max < 240.0; }
        self.activity.settle(self.levels.iter().sum::<f32>() / STEADY_CHUNKS as f32);
        if self.use_peak {
            self.levels.clear();
            log::debug!("Classic VAD: steady_background_ms={}", STEADY_CHUNKS * 20);
        }
        true
    }

    pub(crate) fn in_speech(&self) -> bool { self.speaking }

    // Only the local recognizer sees this prefix. Keep the original capture
    // intact until the longer end-of-speech threshold for a mid-phrase pause.
    pub(crate) fn local_audio(&self) -> Option<(&[i16], usize)> {
        if self.use_peak || !self.speaking || self.voiced_frames < 2 { return None; }
        Some((&self.speech, self.silence))
    }

    /// Имя целиком: останется в записи, если команда сказана слитно с ним, и уйдёт после первой паузы.
    pub(crate) fn seed_local(&mut self, name: &[i16]) {
        self.preroll.extend_from_slice(name);
        self.quiet = 0;
    }

    pub(crate) fn feed_chunks(&mut self, pcm: &[i16]) -> (bool, Vec<Vec<i16>>) {
        let mut started = false;
        let mut finished = Vec::new();
        for chunk in pcm.chunks(320) {
            // An isolated click must not restart the pause. Keep a peak fallback
            // for actual loud onsets with enough samples above the room floor.
            let level = self.activity.background();
            let voiced = (chunk.len() >= 64 && self.activity.observe(chunk, true, self.boost_db))
                || (self.use_peak && !self.barge_confirmed && crate::engine::loud(chunk)
                    && chunk.iter().filter(|v| f32::from(v.unsigned_abs()) > (level * 3.0).max(300.0))
                        .take(12).count() >= 12);
            let steady = if self.barge_confirmed {
                // На Миди пакеты могут быть короче кадра в 20 мс.
                let offset = self.speech.len() % 320;
                if offset + chunk.len() >= 320 {
                    let mut frame = [0; 320];
                    frame[..offset].copy_from_slice(&self.speech[self.speech.len() - offset..]);
                    frame[offset..].copy_from_slice(&chunk[..320 - offset]);
                    self.steady_noise(&frame)
                } else { false }
            } else {
                self.steady_noise(chunk)
            };
            let voiced = voiced && !steady;
            let echo = self.echo > 0;
            self.echo = self.echo.saturating_sub(chunk.len());
            if !self.speaking && (!voiced || echo) {
                self.quiet = if voiced { 0 } else { self.quiet + chunk.len() };
                self.preroll.extend_from_slice(chunk);
                let keep = if self.use_peak { PREROLL } else { 1600 };
                if self.quiet >= ECHO_GAP && self.preroll.len() > keep {
                    let drop_n = self.preroll.len() - keep;
                    self.preroll.drain(..drop_n);
                }
                continue;
            }
            if !self.speaking {
                self.speaking = true;
                started = true;
                self.voiced_frames = 1;
                self.silence = 0;
                self.speech = std::mem::take(&mut self.preroll);
                self.speech.extend_from_slice(chunk);
                continue;
            }
            self.speech.extend_from_slice(chunk);
            if voiced {
                self.silence = 0;
                self.voiced_frames += 1;
            } else {
                self.silence += chunk.len();
                if steady { self.silence = self.silence.max(STEADY_CHUNKS * 320); }
            }
            if self.silence >= self.silence_limit || self.speech.len() >= 16000 * 45 {
                self.speaking = false;
                self.barge_confirmed = false;
                self.silence = 0;
                let vf = std::mem::take(&mut self.voiced_frames);
                let result = std::mem::take(&mut self.speech);
                if result.len() >= 3200 && vf >= 2 {
                    finished.push(result);
                }
            }
        }
        (started, finished)
    }

    #[cfg(test)]
    fn feed(&mut self, pcm: &[i16]) -> Option<Vec<i16>> {
        self.feed_chunks(pcm).1.into_iter().next()
    }
}
fn resample_pcm(samples:&[i16],from_rate:usize,to_rate:usize)->Vec<i16>{
    if from_rate==to_rate || samples.is_empty(){return samples.to_vec();}
    let out_len=(samples.len() as u64 * to_rate as u64 / from_rate as u64) as usize;
    (0..out_len).map(|i|{
        let pos=i as u64 * from_rate as u64;
        let left=(pos / to_rate as u64) as usize;
        let frac=(pos % to_rate as u64) as f32 / to_rate as f32;
        let a=f32::from(samples[left]);
        let b=f32::from(*samples.get(left+1).unwrap_or(&samples[left]));
        (a+(b-a)*frac).round().clamp(-32768.0,32767.0) as i16
    }).collect()
}
pub(crate) fn wav(pcm:&[i16])->Vec<u8>{
    let size=(pcm.len()*2) as u32;let mut out=Vec::with_capacity(size as usize+44);out.extend(b"RIFF");out.extend((size+36).to_le_bytes());out.extend(b"WAVEfmt ");out.extend(16u32.to_le_bytes());out.extend(1u16.to_le_bytes());out.extend(1u16.to_le_bytes());out.extend(16000u32.to_le_bytes());out.extend(32000u32.to_le_bytes());out.extend(2u16.to_le_bytes());out.extend(16u16.to_le_bytes());out.extend(b"data");out.extend(size.to_le_bytes());out.extend(pcm.iter().flat_map(|p|p.to_le_bytes()));out
}
#[cfg(test)]mod tests{use super::*;#[test]fn speech_capture_is_bounded_and_wav_has_real_lengths(){let mut capture=Capture::default();for _ in 0..30{assert!(capture.feed(&[0;1600]).is_none());}assert_eq!(capture.preroll.len(),4800);assert!(capture.feed(&[2000;3200]).is_none());let data=capture.feed(&[0;11200]).unwrap();assert!(!capture.speaking);let encoded=wav(&data);assert_eq!(&encoded[..4],b"RIFF");assert_eq!(encoded.len(),44+data.len()*2);}
    #[test]
    fn coughs_are_not_words() {
        for (heard, words) in [("(кашляет)", ""), ("[щелчок].", ""), ("(смех) (кашель)", ""), ("(кашляет) включи свет", "включи свет"),
            ("включи [музыка] свет", "включи свет"), (" включи свет ", "включи свет"), ("скобка ( без пары", "скобка ( без пары")] {
            assert_eq!(without_sound_tags(heard), words, "{heard}");
        }
    }
    #[test]fn resamples_16k_24k_and_48k_to_24k(){
        let s16:Vec<i16>=(0..1600).map(|i|(i*10) as i16).collect();
        let r16=resample_pcm(&s16,16000,24000);assert_eq!(r16.len(),2400);assert_eq!(r16[0],0);
        let s24=vec![123i16;2400];assert_eq!(resample_pcm(&s24,24000,24000),s24);
        let s48:Vec<i16>=(0..4800).map(|i|(i*5) as i16).collect();
        let r48=resample_pcm(&s48,48000,24000);assert_eq!(r48.len(),2400);assert_eq!(r48[10],100);
    }
    #[cfg(feature="lua")]
    #[tokio::test]
    async fn classic_pipeline_runs_lua_stt_llm_with_history_and_tts(){
        let dir=std::env::temp_dir().join(format!("jarvis-classic-lua-{}",crate::settings::rand_hex(6)));
        for (id,provides,src) in [
            ("my-stt","stt",r#"local n=0;return {transcribe=function(req) n=n+1;assert(req.rate==16000 and req.model=='whisper-x');return {text='вопрос '..n} end}"#),
            ("my-llm","llm",r#"return {chat=function(req) assert(req.model=='custom-m');assert(req.messages[1].role=='system');assert(req.messages[1].content:find('Действуй только',1,true));assert(#req.tools>0);local seen={};for _,t in ipairs(req.tools) do local f=t['function'];assert(f.name and f.description and #f.description>0 and f.parameters);seen[f.name]=true end;assert(seen.get_speaker_volume);if #req.messages==2 then return 'ответ 1' end;assert(#req.messages==4 and req.messages[2].content=='вопрос 1' and req.messages[3].content=='ответ 1');return 'ответ 2' end}"#),
            ("my-tts","tts",r#"return {speak=function(req) return {audio='AQABAA==',rate=16000} end}"#),
        ]{
            let pdir=dir.join("plugins").join(id);std::fs::create_dir_all(&pdir).unwrap();
            std::fs::write(pdir.join("plugin.json"),json!({"id":id,"name":id,"version":"1","kind":"lua","category":"assistant","main":"main.lua","provides":[provides]}).to_string()).unwrap();
            std::fs::write(pdir.join("main.lua"),src).unwrap();
        }
        let host=Host::new(dir.clone(),crate::plugins::Hooks::default());host.load().await;
        let store=crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools=Arc::new(Tools::new(host.clone(),store));
        let journal=Arc::new(Journal::default());
        let profile=Profile{mode:"classic".into(),engine:"classic".into(),stt_engine:"my-stt".into(),stt_model:"whisper-x".into(),llm_engine:"my-llm".into(),llm_model:"custom-m".into(),tts_engine:"my-tts".into(),tts_voice:"v1".into(),..Default::default()};
        assert!(!profile.native_stt());
        for name in ["Ася","Алиса","Джарвис"] {
            let native=Profile{alice_asr:"hybrid".into(),stt_engine:"alice".into(),..profile.clone()};
            let log=Arc::new(Journal::default());
            let test=Classic::open(&tokio::runtime::Handle::current(),host.clone(),tools.clone(),log.clone(),Settings::default(),native,"inst".into(),name.into());
            let audio=test.take_audio().unwrap();
            assert!(!test.submit_native(String::new()));
            for n in 1..=2 {
                assert!(test.submit_native(format!("вопрос {n}")));
                tokio::time::timeout(Duration::from_secs(3),async{
                    while audio.try_recv().is_err() {tokio::time::sleep(Duration::from_millis(10)).await;}
                }).await.unwrap();
            }
            tokio::time::timeout(Duration::from_secs(2),async{
                while !test.dialog.is_turn_complete(){tokio::time::sleep(Duration::from_millis(10)).await;}
            }).await.unwrap();
            assert!(log.items(10).iter().any(|t|t.answer=="ответ 2"));
            test.close();
        }
        let sess=Classic::open(&tokio::runtime::Handle::current(),host.clone(),tools.clone(),journal.clone(),Settings::default(),profile.clone(),"inst".into(),"Джарвис".into());
        let rx=sess.take_audio().unwrap();
        let ctx=Context{host:host.clone(),tools,settings:Settings::default(),profile,instructions:"inst".into(),phrase:"Джарвис".into(),speaker:None,history:Mutex::new(Vec::new()),gemini_pool:None,proxy:None,prompt_access:None};
        sess.turn(&ctx,vec![0;3200],0).await.unwrap();
        let pcm1=rx.recv_timeout(Duration::from_secs(2)).unwrap();assert_eq!(pcm1.len(),3);
        sess.turn(&ctx,vec![0;3200],0).await.unwrap();
        let pcm2=rx.recv_timeout(Duration::from_secs(2)).unwrap();assert_eq!(pcm2.len(),3);
        let items=journal.items(10);assert!(items.iter().any(|t|t.answer=="ответ 2"));
        sess.close();host.stop_all().await;std::fs::remove_dir_all(dir).unwrap();
    }

    /// Плагин озвучки отвечает звуком, по которому видно номер запроса; третий запрос не удаётся.
    #[cfg(feature="lua")]
    #[tokio::test]
    async fn long_answer_is_spoken_in_parts(){
        let dir=std::env::temp_dir().join(format!("jarvis-classic-parts-{}",crate::settings::rand_hex(6)));
        let pdir=dir.join("plugins/my-tts");std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(pdir.join("plugin.json"),json!({"id":"my-tts","name":"my-tts","version":"1","kind":"lua","category":"assistant","main":"main.lua","provides":["tts"]}).to_string()).unwrap();
        let sound=|n:i16|B64.encode(n.to_le_bytes().repeat(2400));
        std::fs::write(pdir.join("main.lua"),format!(r#"local n=0;local sounds={{'{}','{}'}};return {{speak=function(req) n=n+1;assert(#req.text<600);if n>2 then error('лимит') end;return {{audio=sounds[n],rate=24000}} end}}"#,sound(1),sound(2))).unwrap();
        let host=Host::new(dir.clone(),crate::plugins::Hooks::default());host.load().await;
        let store=crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools=Arc::new(Tools::new(host.clone(),store));
        let profile=Profile{mode:"classic".into(),engine:"classic".into(),tts_engine:"my-tts".into(),..Default::default()};
        let sess=Classic::open(&tokio::runtime::Handle::current(),host.clone(),tools.clone(),Arc::new(Journal::default()),Settings::default(),profile.clone(),"inst".into(),"Джарвис".into());
        let rx=sess.take_audio().unwrap();
        let ctx=Context{host:host.clone(),tools,settings:Settings::default(),profile,instructions:"inst".into(),phrase:"Джарвис".into(),speaker:None,history:Mutex::new(Vec::new()),gemini_pool:None,proxy:None,prompt_access:None};
        let text="Завтра в Москве облачно и прохладно. ".to_owned()+&"Днём около минус пяти градусов, к вечеру пойдёт снег. ".repeat(8);
        sess.speak(&ctx,&text,0).await.unwrap();
        let mut heard=vec![];while let Ok(pcm)=rx.try_recv(){heard.extend(pcm);}
        assert_eq!(heard,[vec![1i16;2400],vec![2;2400]].concat(),"две части по порядку");
        assert!(!sess.sounding.load(Ordering::SeqCst),"ответ кончился");
        assert!(sess.last_failure().is_none(),"конец не озвучен, но разговор продолжается");
        // Начало не озвучилось совсем — это сбой, как и раньше.
        assert!(sess.speak(&ctx,"Привет.",0).await.is_err());
        assert!(sess.last_failure().is_some());
        sess.close();host.stop_all().await;std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn streamed_answer_sounds_at_once_and_stops_with_the_request() {
        let dir=std::env::temp_dir().join(format!("jarvis-classic-stream-{}",crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let host=Host::new(dir.clone(),crate::plugins::Hooks::default());
        let tools=Arc::new(Tools::new(host.clone(),crate::settings::Store::open(dir.join("settings.json")).unwrap()));
        let sess=Classic::open(&tokio::runtime::Handle::current(),host,tools,Arc::new(Journal::default()),Settings::default(),Profile::default(),"inst".into(),"Джарвис".into());
        let rx=sess.take_audio().unwrap();
        let ms=Duration::from_millis;
        // Первый кусок слышно, пока остальное ещё готовится; обрыв в середине ответ не повторяет.
        let (sound,mut pieces)=mpsc::unbounded_channel();
        let sess=&sess;
        let make=async move{
            sound.send(vec![1i16;10]).unwrap();tokio::time::sleep(ms(200)).await;
            assert_eq!(rx.try_recv().unwrap(),vec![1;10],"первый кусок не ждёт второго");
            assert!(sess.sounding.load(Ordering::SeqCst),"между кусками ответ тоже звучит");
            sound.send(vec![2;10]).unwrap();drop(sound);tokio::time::sleep(ms(50)).await;
            assert_eq!(rx.try_recv().unwrap(),vec![2;10]);
            Ok(Err("оборвалось".to_owned()))
        };
        assert_eq!(sess.play_stream(make,&mut pieces,0).await,Ok(()));
        assert!(!sess.sounding.load(Ordering::SeqCst),"ответ кончился");
        // Ничего не прозвучало: ошибка, ответ можно попросить целиком.
        let (sound,mut pieces)=mpsc::unbounded_channel();
        assert_eq!(sess.play_stream(async move{let _sound=sound;Err("404".to_owned())},&mut pieces,0).await,Err("404".into()));
        // Ответ перебили: запрос не дослушиваем.
        let (sound,mut pieces)=mpsc::unbounded_channel();
        let make=async move{sound.send(vec![3i16;10]).unwrap();std::future::pending().await};
        sess.generation.store(1,Ordering::SeqCst);
        assert_eq!(tokio::time::timeout(ms(500),sess.play_stream(make,&mut pieces,0)).await,Ok(Ok(())));
        sess.close();std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn gemini_stream_asks_for_a_style_only_when_there_is_one() {
        let plain=gemini_stream_body("m","Привет","Kore",None);
        assert_eq!((&plain["stream"],&plain["store"]),(&json!(true),&json!(false)));
        assert_eq!(plain["input"][0]["content"][0],json!({"type":"text","text":"Привет"}));
        assert_eq!(plain["generation_config"]["speech_config"][0]["voice"],"Kore");
        assert_eq!(gemini_stream_body("m","Привет","Kore",Some("whispering"))["input"][0]["content"][0]["annotations"][0]["style"],"whispering");
    }

    #[test]
    fn only_a_refused_model_loses_its_stream() {
        stream_refused("test-limited","gemini ответил 429: лимит");
        assert!(streams("test-limited"),"лимит пройдёт");
        stream_refused("test-old","gemini ответил 404: model not found");
        assert!(!streams("test-old")&&streams("test-new"));
    }

    fn sine_wave(samples: usize, amp: i16) -> Vec<i16> {
        (0..samples)
            .map(|i| ((i as f64 * 2.0 * std::f64::consts::PI * 300.0 / 16000.0).sin() * amp as f64).round() as i16)
            .collect()
    }

    #[test]
    fn streaming_pause_keeps_the_beginning_and_accepts_a_continuation() {
        let mut capture = Capture::local(0.55, 24., 0);
        capture.seed_local(&[3; 2400]);
        assert!(capture.local_audio().is_none());
        capture.feed_chunks(&sine_wave(6400, 800));
        assert!(capture.feed_chunks(&[0; 2880]).1.is_empty());
        let (prefix, gap) = capture.local_audio().unwrap();
        assert_eq!(gap, 2880);
        assert!(prefix.starts_with(&[3; 2400]));
        let first = prefix.to_vec();
        capture.feed_chunks(&sine_wave(6400, 800));
        assert_eq!(capture.local_audio().unwrap().1, 0);
        let full = capture.feed_chunks(&[0; 8960]).1;
        assert_eq!(full.len(), 1);
        assert!(full[0].starts_with(&first));
        assert!(capture.local_audio().is_none());
    }

    /// Слитная фраза: распознаватель на колонке получает имя целиком. От хвоста «…вис» он слышал
    /// «включи» вместо «выключи», а в шуме терял глагол.
    #[test]
    fn local_capture_keeps_the_whole_name_of_a_joined_command() {
        let name = sine_wave(16_000, 900);
        let mut joined = Capture::local(0.55, 24., 0);
        joined.seed_local(&name);
        joined.feed_chunks(&[3; 1280]); // 80 мс между словами: всё ещё одна фраза
        joined.feed_chunks(&sine_wave(6400, 800));
        assert!(joined.local_audio().unwrap().0.starts_with(&name));
        // После имени пауза: распознаватель получает только саму команду.
        let mut paused = Capture::local(0.55, 24., 0);
        paused.seed_local(&name);
        paused.feed_chunks(&[3; 6400]);
        paused.feed_chunks(&sine_wave(6400, 800));
        assert_eq!(paused.local_audio().unwrap().0.len(), 1600 + 6400);
    }

    #[test]
    fn local_capture_ignores_isolated_peaks_and_finishes_a_spoken_command() {
        let mut capture = Capture::local(0.5, 35., 0);
        let mut noise = [15; 320];
        noise[20] = 900;
        for _ in 0..100 { assert!(!capture.feed_chunks(&noise).0); }
        assert!(capture.feed_chunks(&sine_wave(6400, 800)).0);
        let turns = (0..35).flat_map(|_| capture.feed_chunks(&noise).1).collect::<Vec<_>>();
        assert_eq!(turns.len(), 1);
    }

    #[test]
    fn local_capture_does_not_take_a_louder_room_for_speech() {
        // фон был 6, включили чайник: ровный шум около 60 с обычным разбросом
        let mut seed = 7u32;
        let mut noise = |chunks: usize| (0..chunks * 320).map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            ((seed >> 16) % 241) as i16 - 120
        }).collect::<Vec<_>>();
        let mut capture = Capture::local(0.55, 6.0, 12);
        let finished = capture.feed_chunks(&noise(40)).1;
        assert!(!capture.in_speech(), "шум принят за речь");
        assert!(finished.len() <= 1);
        // команда поверх этого шума слышна и заканчивается по паузе
        let mut command = noise(25);
        for word in 0..4 {
            let voice = sine_wave(4000, 2500 + word * 300);
            command.extend(voice.iter().zip(noise(13)).map(|(v, n)| v + n));
            command.extend(noise(5));
        }
        assert!(capture.feed_chunks(&command).0);
        assert!(capture.in_speech());
        assert_eq!(capture.feed_chunks(&noise(35)).1.len(), 1);
    }

    #[test]
    fn classic_clicks_do_not_restart_pause() {
        let mut cap = Capture::new(0.7,24.,0);
        let mut clicks = vec![0i16;11200];
        for i in (0..clicks.len()).step_by(1600) { clicks[i]=25000; }
        assert!(!cap.feed_chunks(&clicks).0);
        assert!(cap.feed_chunks(&sine_wave(8000,1200)).0);
        assert!(cap.feed_chunks(&clicks[..10880]).1.is_empty());
        assert_eq!(cap.feed_chunks(&clicks[10880..]).1.len(),1);
    }

    #[test]
    fn classic_steady_fan_after_speech_ends_but_long_tone_survives() {
        let mut cap = Capture::new(0.7,20.,0);
        assert!(cap.feed_chunks(&sine_wave(16*16000,1200)).1.is_empty());
        assert!(cap.speaking);
        let mut seed = 23u32;
        let fan: Vec<i16> = (0..16000).map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let a = (seed>>24) as i16;
            let b = ((seed>>16)&255) as i16;
            a+b-255
        }).collect();
        assert_eq!(cap.feed_chunks(&fan).1.len(),1);
        assert!(!cap.speaking);
        assert!(cap.feed_chunks(&sine_wave(6400,1200)).0);
    }

    #[test]
    fn classic_varying_speech_survives_small_pauses_and_room_clicks() {
        let mut cap = Capture::new(0.7, 30., 0);
        let mut input = vec![];
        for i in 0..100 {
            input.extend(sine_wave(2400, if i%2==0 { 1300 } else { 370 }));
            input.extend(vec![18i16;1600]);
        }
        assert!(cap.feed_chunks(&input).1.is_empty());
        let mut pause = vec![22i16;11200];
        for idx in (0..pause.len()).step_by(1920) { pause[idx] = 7000; }
        assert_eq!(cap.feed_chunks(&pause).1.len(), 1);
    }

    #[test]
    fn barge_preserves_quiet_prefix_once_and_limits_gain() {
        for (boost, extra) in [(5, 12), (20, 4), (24, 0)] {
            let mut c = Capture::boosted(0.4, 24.0, boost);
            let mut prefix = vec![0; BARGE_PREROLL];
            prefix[1600..4800].fill(80);
            prefix[8000..].fill(120);
            assert!(!c.feed_during_playback(&[7; 320], true, boost));
            assert!(!c.feed_during_playback(&prefix, true, boost));
            assert!(!c.speaking);
            c.begin_barge_capture(boost);
            c.begin_barge_capture(boost);
            jarvis_dsp::audio::gain_pcm(&mut prefix, extra);
            let tail = vec![900; 3200];
            assert!(c.feed(&tail).is_none());
            let silence = vec![0; 6400];
            assert_eq!(c.feed(&silence).unwrap(), [prefix, tail, silence].concat());
        }
    }

    #[test]
    fn barge_confirms_an_existing_phrase_without_restarting_it() {
        let mut c = Capture::boosted(0.4, 24.0, 5);
        for _ in 0..2 {
            let mut prefix = vec![240; BARGE_PREROLL + 320];
            assert!(c.feed(&prefix).is_none());
            assert!(c.speaking);
            c.begin_barge_capture(5);
            c.begin_barge_capture(5);
            jarvis_dsp::audio::gain_pcm(&mut prefix[320..], 12);
            let tail = vec![950; 3200];
            assert!(c.feed(&tail).is_none());
            let silence = vec![0; 6400];
            assert_eq!(c.feed(&silence).unwrap(), [prefix, tail, silence].concat());
        }
    }

    #[test]
    fn barge_ends_on_amplified_background_with_single_peaks() {
        for size in [160, 320] {
            let mut c = Capture::boosted(0.4, 4.0, 5);
            c.begin_barge_capture(5);
            assert!(c.feed(&[900; 9600]).is_none());
            let mut noise = vec![90; size];
            noise[0] = 800;
            assert!((0..9600 / size).any(|_| c.feed(&noise).is_some()));
            assert!(!c.speaking);
        }
    }

    #[test]
    fn loud_barge_keeps_the_rest_of_the_packet() {
        let mut c = Capture::default();
        let mut packet = vec![800; 6 * 320];
        packet.extend_from_slice(&[950; 441]);
        assert!(!c.feed_during_playback(&packet, false, 24));
        assert!(c.preroll.is_empty());
        assert!(c.feed_during_playback(&packet, true, 24));
        assert_eq!(c.speech, packet);
    }

    #[test]
    fn capture_hears_quiet_speech_below_loud_threshold() {
        let wave = sine_wave(16000, 140);
        assert!(!crate::engine::loud(&wave));
        let mut capture = Capture::new(0.7, 24.0, 0);
        assert!(capture.feed(&vec![0; 4800]).is_none());
        let (_, utts) = capture.feed_chunks(&wave);
        assert!(utts.is_empty());
        assert!(capture.speaking);
        let (_, utts) = capture.feed_chunks(&vec![0; 11200]);
        assert_eq!(utts.len(), 1);
        assert!(!capture.speaking);
    }

    #[test]
    fn capture_ignores_steady_background_noise() {
        let noise = sine_wave(32000, 36);
        let mut capture = Capture::new(0.7, 40.0, 0);
        assert!(capture.feed_chunks(&noise).1.is_empty());
        assert!(!capture.speaking);
        assert!(capture.feed_chunks(&vec![0; 16000]).1.is_empty());
    }

    #[test]
    fn wake_reply_echo_is_not_a_phrase_of_its_own() {
        let quiet = |ms: usize| vec![10i16; ms * 16];
        let voice = |ms: usize| sine_wave(ms * 16, 3000);
        // Записано на Миди: «Да?» 0,2–0,6 с, тишина; человек отвечает через секунду.
        let mut hold = quiet(200);
        hold.extend(voice(400));
        hold.extend(quiet(100));
        let mut capture = Capture::new(0.7, 24.0, 0);
        capture.expect_echo(hold.len() + 4000);
        assert_eq!(capture.feed_chunks(&hold), (false, vec![]));
        assert_eq!(capture.feed_chunks(&quiet(1000)), (false, vec![]));
        assert!(capture.feed_chunks(&voice(800)).0);
        let utts = capture.feed_chunks(&quiet(700)).1;
        assert_eq!(utts.len(), 1);
        // 0,3 с до речи, сама речь и пауза — без отклика
        assert_eq!(utts[0].len(), PREROLL + (800 + 700) * 16);
        assert!(utts[0][..PREROLL].iter().all(|v| *v == 10));

        // Без пометки тот же отклик уходил в распознавание отдельной фразой.
        let mut before = Capture::new(0.7, 24.0, 0);
        before.feed_chunks(&hold);
        assert_eq!(before.feed_chunks(&quiet(1000)).1.len(), 1);
    }

    #[test]
    fn speech_started_over_wake_reply_keeps_its_beginning() {
        let mut hold = vec![10i16; 3200];
        hold.extend(sine_wave(16000, 3000));
        let mut capture = Capture::new(0.7, 24.0, 0);
        capture.expect_echo(12000);
        assert!(capture.feed_chunks(&hold).0);
        let utts = capture.feed_chunks(&vec![10; 11200]).1;
        assert_eq!(utts.len(), 1);
        assert_eq!(utts[0].len(), hold.len() + 11200);
    }

    #[test]
    fn capture_respects_custom_stt_silence_s() {
        let wave = sine_wave(8000, 200);
        let mut capture = Capture::new(2.0, 24.0, 0);
        let (_, u1) = capture.feed_chunks(&wave);
        assert!(u1.is_empty() && capture.speaking);
        let (_, u2) = capture.feed_chunks(&vec![0; 19200]); // 1.2 с паузы < 2.0 с
        assert!(u2.is_empty() && capture.speaking);
        let (_, u3) = capture.feed_chunks(&sine_wave(6400, 200));
        assert!(u3.is_empty() && capture.speaking);
        let (_, u4) = capture.feed_chunks(&vec![0; 32000]); // 2.0 с тишины
        assert_eq!(u4.len(), 1);
        assert!(!capture.speaking);
    }

    #[test]
    fn capture_splits_monolithic_buffer_into_20ms_frames() {
        let mut buf = vec![0i16; 6400];
        buf.extend_from_slice(&sine_wave(12800, 200));
        buf.extend_from_slice(&vec![0i16; 16000]);
        buf.extend_from_slice(&vec![0i16; 12800]);
        assert_eq!(buf.len(), 48000);
        let mut capture = Capture::new(0.7, 24.0, 0);
        let (started, utts) = capture.feed_chunks(&buf);
        assert!(started);
        assert_eq!(utts.len(), 1);
        assert!(!capture.speaking);
    }

    #[cfg(feature="lua")]
    #[tokio::test]
    async fn local_llm_and_none_tts_run_without_cloud_calls() {
        let dir = std::env::temp_dir().join(format!("jarvis-classic-local-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins").join("my-stt");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("plugin.json"),
            json!({"id":"my-stt","name":"my-stt","version":"1","kind":"lua","category":"assistant","main":"main.lua","provides":["stt"]}).to_string(),
        ).unwrap();
        std::fs::write(
            pdir.join("main.lua"),
            r#"return {transcribe=function() return {text='неизвестная локальная фраза'} end}"#,
        ).unwrap();

        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools = Arc::new(Tools::new(host.clone(), store));
        let journal = Arc::new(Journal::default());
        let profile = Profile {
            mode: "classic".into(),
            engine: "classic".into(),
            stt_engine: "my-stt".into(),
            llm_engine: "local".into(),
            tts_engine: "none".into(),
            ..Default::default()
        };
        let sess = Classic::open(
            &tokio::runtime::Handle::current(),
            host.clone(),
            tools.clone(),
            journal.clone(),
            Settings::default(),
            profile.clone(),
            "inst".into(),
            "Джарвис".into(),
        );
        let rx = sess.take_audio().unwrap();
        let ctx = Context { speaker: None, prompt_access: None,
            host: host.clone(),
            tools,
            settings: Settings::default(),
            profile,
            instructions: "inst".into(),
            phrase: "Джарвис".into(),
            history: Mutex::new(Vec::new()),
            gemini_pool: None,
            proxy: None,
        };
        sess.turn(&ctx, vec![0; 3200], 0).await.unwrap();
        let pcm = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!pcm.is_empty());
        let items = journal.items(10);
        assert!(items.iter().any(|t| t.answer == "Локальный режим: команда не распознана."));
        sess.close();
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Разговор целиком: фразы подаются микрофоном, распознавание отвечает по списку,
    /// модель думает `llm_ms`, голос синтезируется плагином.
    #[cfg(feature="lua")]
    async fn noisy_talk(heard: &[&str], llm_ms: u64, reply_samples: usize, barge: bool) -> (Arc<Classic>, Receiver<Vec<i16>>, Arc<Journal>, Arc<Host>, std::path::PathBuf) {
        let audio = reply_samples * 2 / 3; // столько раз «AQEB» (три байта 0x01)
        let llm = format!("return {{chat=function(req) jarvis.test_sleep({llm_ms});return 'ответ на '..req.messages[#req.messages].content end}}");
        let tts = format!("return {{speak=function() return {{audio=string.rep('AQEB',{audio}),rate=24000}} end}}");
        mock_talk(heard, llm, tts, barge).await
    }

    #[cfg(feature="lua")]
    async fn mock_talk(heard: &[&str], llm: String, tts: String, barge: bool) -> (Arc<Classic>, Receiver<Vec<i16>>, Arc<Journal>, Arc<Host>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-classic-noise-{}", crate::settings::rand_hex(6)));
        let heard = heard.iter().map(|t| format!("'{t}'")).collect::<Vec<_>>().join(",");
        for (id, provides, src) in [
            ("my-stt", "stt", format!("local n=0;local heard={{{heard}}};return {{transcribe=function() n=n+1;return {{text=heard[n] or ''}} end}}")),
            ("my-llm", "llm", llm),
            ("my-tts", "tts", tts),
        ] {
            let pdir = dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            std::fs::write(pdir.join("plugin.json"), json!({"id":id,"name":id,"version":"1","kind":"lua","category":"assistant","main":"main.lua","provides":[provides]}).to_string()).unwrap();
            std::fs::write(pdir.join("main.lua"), src).unwrap();
        }
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools = Arc::new(Tools::new(host.clone(), store));
        let journal = Arc::new(Journal::default());
        let profile = Profile { mode: "classic".into(), engine: "classic".into(), stt_engine: "my-stt".into(), llm_engine: "my-llm".into(), llm_model: "m".into(), tts_engine: "my-tts".into(), tts_voice: "v".into(), ..Default::default() };
        let settings = Settings { voice_barge_in: barge, ..Settings::default() };
        let sess = Classic::open(&tokio::runtime::Handle::current(), host.clone(), tools, journal.clone(), settings, profile, "inst".into(), "Джарвис".into());
        let rx = sess.take_audio().unwrap();
        (sess, rx, journal, host, dir)
    }

    #[cfg(feature="lua")]
    #[tokio::test]
    async fn deferred_classic_speaks_only_the_name_and_remembers_the_numbers() {
        use crate::deferred::{Action, Port};
        let llm = r#"return {chat=function(req)
            local previous = req.messages[#req.messages - 1]
            assert(previous.role == 'assistant' and not string.find(previous.content, '43'))
            local used, total = string.match(previous.content, 'Кедр (%d+)/(%d+)')
            return tostring(tonumber(total) - tonumber(used)) .. ' ГБ'
        end}"#;
        let tts = r#"local n=0; return {speak=function(req)
            n=n+1
            assert(req.text == (n == 1 and 'Кедр' or '43 ГБ'))
            return {audio=string.rep('AQEB',80),rate=24000}
        end}"#;
        let (sess, rx, journal, host, dir) = mock_talk(&["Сколько свободно?"], llm.into(), tts.into(), true).await;
        let inbox = &sess.dialog().deferred;
        let _active = inbox.activate();
        let port = Arc::new(Port::default());
        inbox.backend("Назови диск", async {
            let mut params = json!({});
            let call = port.reserve(&mut params).unwrap();
            call.finish(&mut json!({"deferred":true}));
            port.complete(&json!({"ticket":params["continuation"]["ticket"],"result":"Кедр 37/80"})).unwrap();
        }).await;
        let Some(Action::Render { seq, .. }) = inbox.poll(true) else { panic!() };
        inbox.rendered(seq, Some(json!({"speech":"Кедр","facts":"Кедр 37/80"}).to_string()));
        let Some(Action::Speak(delivery)) = inbox.poll(true) else { panic!() };
        sess.submit_result(delivery).unwrap();
        assert!(heard_answer(&rx, Duration::from_secs(3)).await);
        tokio::time::timeout(Duration::from_secs(3), async {
            while inbox.pending() { tokio::task::yield_now().await; }
        }).await.unwrap();
        phrase(&sess).await;
        assert!(heard_answer(&rx, Duration::from_secs(3)).await);
        assert!(journal.items(10).iter().any(|t| t.answer == "43 ГБ"));
        sess.close();
        host.stop_all().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(feature="lua")]
    async fn phrase(sess: &Classic) {
        sess.feed(&sine_wave(4800, 2000));
        sess.feed(&vec![0; 12800]);
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    #[cfg(feature="lua")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn prompt_conversation_uses_only_its_own_history_and_no_commands() {
        let dir = std::env::temp_dir().join(format!("jarvis-classic-prompt-{}", crate::settings::rand_hex(6)));
        for (id, provides, src) in [
            ("talker", "", "return {}"),
            ("my-stt", "stt", "local n=0; return {transcribe=function() n=n+1; return {text=n==1 and 'выключи свет' or 'а дальше?'} end}"),
            ("my-llm", "llm", r#"return {chat=function(req)
                assert(#req.tools == 0)
                assert(req.messages[1].role == 'system' and req.messages[1].content == 'роль')
                assert(req.messages[2].role == 'assistant' and req.messages[2].content == 'Как дела?')
                if #req.messages == 3 then
                    assert(req.messages[3].content == 'выключи свет')
                    return 'Первый ответ'
                end
                assert(#req.messages == 5 and req.messages[4].role == 'assistant')
                return 'Второй ответ'
            end}"#),
            ("my-tts", "tts", "return {speak=function() return {audio='AQE=',rate=24000} end}"),
        ] {
            let pdir=dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            let manifest=if id=="talker" {
                json!({"id":id,"name":id,"version":"1","kind":"lua","category":"assistant","main":"main.lua","permissions":["dialog.start","dialog.prompt"]})
            } else {
                json!({"id":id,"name":id,"version":"1","kind":"lua","category":"assistant","main":"main.lua","provides":[provides]})
            };
            std::fs::write(pdir.join("plugin.json"),manifest.to_string()).unwrap();
            std::fs::write(pdir.join("main.lua"),src).unwrap();
        }
        let host=Host::new(dir.clone(),crate::plugins::Hooks::default());
        host.load().await;
        host.set_dialog_start_allowed("talker",true).unwrap();
        host.set_dialog_prompt_allowed("talker",true).unwrap();
        let store=crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools=Arc::new(Tools::new(host.clone(),store));
        let profile=Profile { mode:"classic".into(),engine:"classic".into(),stt_engine:"my-stt".into(),
            llm_engine:"my-llm".into(),tts_engine:"my-tts".into(),web_search:true,
            gemini_agent_id:"unused".into(),..Default::default() };
        let sess=Classic::open_with_prompt(&tokio::runtime::Handle::current(),host.clone(),tools,
            Settings::default(),profile,"роль".into(),"Джарвис".into(),None,None,24.0,"Как дела?",
            crate::plugins::dialog_access::PromptAccess::new(&host,"talker",Default::default()));
        assert!(!crate::llm::prompt_error("private-marker".into(),true).contains("private-marker"));
        assert!(sess.say("команда").is_err());
        assert_eq!(crate::llm::prompt_error("ordinary error".into(),false),"ordinary error");
        let rx=sess.take_audio().unwrap();
        phrase(&sess).await;
        assert!(heard_answer(&rx,Duration::from_secs(5)).await,"первая реплика не озвучена");
        phrase(&sess).await;
        assert!(heard_answer(&rx,Duration::from_secs(5)).await,"продолжение не озвучено");
        host.set_dialog_prompt_allowed("talker",false).unwrap();
        assert!(sess.prompt_revoked());
        assert!(sess.check_prompt_access().is_err());
        phrase(&sess).await;
        assert!(!heard_answer(&rx,Duration::from_millis(300)).await);
        sess.close();host.stop_all().await;
        let _=std::fs::remove_dir_all(dir);
    }

    #[cfg(feature="lua")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn prompt_conversation_can_use_a_scoped_tool_after_recognition() {
        let dir=std::env::temp_dir().join(format!("jarvis-classic-tools-{}",crate::settings::rand_hex(6)));
        for (id, provides, src) in [
            ("talker", "tools", r#"return {tools={{name="talker_echo",description="Проверка",parameters={type="object",properties={}},handler=function() error("Не вызывать") end}}}"#),
            ("helper", "tools", r#"return {tools={{name="helper_echo",description="Проверка",parameters={type="object",properties={}},handler=function() return "проверено" end}}}"#),
            ("my-stt", "stt", "return {transcribe=function() return {text='проверь'} end}"),
            ("my-llm", "llm", r#"return {chat=function(req)
                local found = {}
                for _, t in ipairs(req.tools) do found[t["function"].name] = true end
                assert(found.helper_echo and not found.talker_echo)
                assert(not found.recall_conversation and not found.edit_memory)
                assert(req.messages[2].content == "Как дела?")
                if req.messages[#req.messages].role == "user" then
                    assert(req.messages[#req.messages].content == "проверь")
                    return {text="",tool_calls={{id="c1",name="helper_echo",arguments="{}"}}}
                end
                assert(req.messages[#req.messages].role == "tool")
                assert(req.messages[#req.messages].content:find("проверено",1,true))
                return "Готово"
            end}"#),
            ("my-tts", "tts", "return {speak=function() return {audio='AQE=',rate=24000} end}"),
        ] {
            let pdir=dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            let permissions=if id=="talker" {
                json!(["tools","dialog.start","dialog.prompt","dialog.tools"])
            } else if id=="helper" { json!(["tools"]) } else { json!([]) };
            let manifest=json!({"id":id,"name":id,"version":"1","kind":"lua","category":"assistant",
                "main":"main.lua","provides":[provides],"permissions":permissions});
            std::fs::write(pdir.join("plugin.json"),manifest.to_string()).unwrap();
            std::fs::write(pdir.join("main.lua"),src).unwrap();
        }
        let host=Host::new(dir.clone(),crate::plugins::Hooks::default());
        host.load().await;
        host.set_dialog_start_allowed("talker",true).unwrap();
        host.set_dialog_prompt_allowed("talker",true).unwrap();
        host.set_dialog_tools_allowed("talker",true).unwrap();
        let access=crate::plugins::dialog_access::PromptAccess::new(&host,"talker",
            crate::plugins::dialog_access::PromptOptions{memory:false,tools:true});
        let store=crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let ordinary=Tools::new(host.clone(),store.clone());
        let tools=ordinary.for_prompt(access.clone());
        let profile=Profile{mode:"classic".into(),engine:"classic".into(),stt_engine:"my-stt".into(),
            llm_engine:"my-llm".into(),tts_engine:"my-tts".into(),..Default::default()};
        assert!(crate::llm::ask_with_prompt_history_detail_pool(
            &host,&Settings::default(),&profile,"роль",&[],"проверь",Some(&ordinary),vec![],None,&access
        ).await.is_err(), "обычные инструменты нельзя передать вместо ограниченных");
        assert!(crate::llm::ask_with_prompt_history_detail_pool(
            &host,&Settings::default(),&profile,"роль",&[],"   ",Some(&tools),vec![],None,&access
        ).await.is_err(), "без ответа человека модель не запускается");
        let sess=Classic::open_with_prompt(&tokio::runtime::Handle::current(),host.clone(),tools,
            Settings::default(),profile,"роль".into(),"Джарвис".into(),None,None,24.0,"Как дела?",access);
        let rx=sess.take_audio().unwrap();
        phrase(&sess).await;
        assert!(heard_answer(&rx,Duration::from_secs(5)).await,"первая реплика не озвучена");
        phrase(&sess).await;
        assert!(heard_answer(&rx,Duration::from_secs(5)).await,"инструмент не вызван");
        host.set_dialog_tools_allowed("talker",false).unwrap();
        assert!(sess.check_prompt_access().is_err());
        sess.close();host.stop_all().await;
        let _=std::fs::remove_dir_all(dir);
    }

    #[cfg(feature="lua")]
    async fn heard_answer(rx: &Receiver<Vec<i16>>, wait: Duration) -> bool {
        let until = std::time::Instant::now() + wait;
        while std::time::Instant::now() < until {
            if rx.try_recv().is_ok() { return true; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[cfg(feature="lua")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn noise_does_not_cancel_an_answer_that_is_being_prepared() {
        for barge in [false, true] {
            let (sess, rx, journal, host, dir) = noisy_talk(&["погода", "", ""], 900, 100, barge).await;
            phrase(&sess).await;
            phrase(&sess).await;
            phrase(&sess).await;
            assert!(heard_answer(&rx, Duration::from_secs(5)).await, "ответ пропал, перебивание {barge}");
            assert!(journal.items(10).iter().any(|t| t.answer == "ответ на погода"));
            assert!(!sess.interrupted());
            sess.close(); host.stop_all().await; let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[cfg(feature="lua")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_new_phrase_replaces_the_answer_that_is_being_prepared() {
        let (sess, rx, journal, host, dir) = noisy_talk(&["погода", "время"], 700, 100, true).await;
        phrase(&sess).await;
        phrase(&sess).await;
        assert!(heard_answer(&rx, Duration::from_secs(5)).await);
        assert!(!heard_answer(&rx, Duration::from_millis(1200)).await, "прозвучал и старый ответ");
        let items = journal.items(10);
        assert!(items.iter().any(|t| t.answer == "ответ на время"));
        assert!(!items.iter().any(|t| t.answer == "ответ на погода"));
        sess.close(); host.stop_all().await; let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature="lua")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_sounding_answer_is_cut_only_when_barge_in_is_on() {
        for barge in [true, false] {
            // 10 с голоса: очередь плеера (64 куска) полна, ответ ещё отдаётся
            let (sess, rx, _journal, host, dir) = noisy_talk(&["погода", ""], 0, 240_000, barge).await;
            phrase(&sess).await;
            assert!(heard_answer(&rx, Duration::from_secs(5)).await);
            tokio::time::sleep(Duration::from_millis(200)).await;
            sess.feed(&sine_wave(4800, 2000));
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(sess.interrupted(), barge);
            sess.close(); host.stop_all().await; let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[cfg(feature="lua")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn quiet_playback_echo_never_cuts_a_sounding_answer_but_speech_onset_does() {
        let (sess, rx, _journal, host, dir) = noisy_talk(&["погода", ""], 0, 240_000, true).await;
        assert!(sess.needs_settled_playback(), "первая фраза не должна расходовать перебивание до озвучки");
        phrase(&sess).await;
        assert!(heard_answer(&rx, Duration::from_secs(5)).await);
        tokio::time::sleep(Duration::from_millis(200)).await;
        // Остаточное эхо после AEC3 (уровень ~50–80) НЕ должно обрывать звучащий ответ!
        sess.feed(&sine_wave(8000, 90));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!sess.interrupted(), "тихое остаточное эхо оборвало ответ");
        // Реальное перебивание от double-talk детектора (`speech_onset`) обрывает ответ сразу!
        sess.speech_onset();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(sess.interrupted(), "speech_onset не прервал звучащий ответ");
        sess.close(); host.stop_all().await; let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn microphone_gain_is_counted_once() {
        // Тихий шум 3 с усилением 12 дБ приходит уже как 12: это не речь.
        let mut capture = Capture::boosted(0.7, 4.0, 12);
        assert!(!capture.feed_chunks(&sine_wave(16000, 28)).0);
        // И после полной тишины, когда выученный фон ушёл к нулю, порог остаётся обычным.
        capture.feed_chunks(&vec![0; 48000]);
        assert!(!capture.feed_chunks(&sine_wave(16000, 28)).0);
        assert!(capture.feed_chunks(&sine_wave(8000, 400)).0);
    }

    #[cfg(feature="lua")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lua_streaming_tts_starts_audio_before_response_finishes_and_falls_back_on_http_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let release_tail = Arc::new(tokio::sync::Notify::new());
        let server_release = release_tail.clone();
        let server = tokio::spawn(async move {
            // Запрос 1: chunked PCM — первый кусок сразу, второй ждёт release_tail.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 4096];
                let n = sock.read(&mut req).await.unwrap();
                let req_str = String::from_utf8_lossy(&req[..n]);
                assert!(req_str.starts_with("POST /ok "), "{req_str}");
                assert!(req_str.to_ascii_lowercase().contains("x-test: 1"), "{req_str}");
                let chunk1: Vec<u8> = (0..1000i16).flat_map(|i| (i * 3).to_le_bytes()).collect();
                let chunk2: Vec<u8> = (0..600i16).flat_map(|i| (i * 5).to_le_bytes()).collect();
                sock.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").await.unwrap();
                sock.write_all(format!("{:x}\r\n", chunk1.len()).as_bytes()).await.unwrap();
                sock.write_all(&chunk1).await.unwrap();
                sock.write_all(b"\r\n").await.unwrap();
                sock.flush().await.unwrap();
                // Ждём подтверждения, что клиент УЖЕ получил первый звук до окончания ответа!
                server_release.notified().await;
                sock.write_all(format!("{:x}\r\n", chunk2.len()).as_bytes()).await.unwrap();
                sock.write_all(&chunk2).await.unwrap();
                sock.write_all(b"\r\n0\r\n\r\n").await.unwrap();
            }
            // Запрос 2: HTTP 401 -> должен сработать fallback_on_error в Lua!
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 4096];
                let _ = sock.read(&mut req).await.unwrap();
                sock.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            }
        });

        let dir = std::env::temp_dir().join(format!("jarvis-stream-tts-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins").join("stream-tts");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("plugin.json"),
            json!({
                "id": "stream-tts",
                "name": "Stream TTS",
                "version": "1",
                "kind": "lua",
                "category": "assistant",
                "main": "main.lua",
                "provides": ["tts"],
                "permissions": ["network"],
                "network_allow": ["127.0.0.1"]
            })
            .to_string(),
        )
        .unwrap();
        let lua_src = format!(
            r#"return {{
                speak = function(req)
                    if req.text == "evil" then
                        return {{ stream = {{ url = "https://evil.example/tts", rate = 16000 }} }}
                    end
                    if req.stream then
                        local path = (req.text == "fail401") and "/fail" or "/ok"
                        return {{
                            stream = {{
                                url = "http://{addr}" .. path,
                                method = "POST",
                                headers = {{ ["X-Test"] = "1" }},
                                body = req.text,
                                rate = 16000,
                                format = "pcm",
                            }},
                            fallback_on_error = true,
                        }}
                    end
                    assert(req.stream_error_status == 401)
                    return {{ audio = "AQABAA==", rate = 24000 }}
                end
            }}"#
        );
        std::fs::write(pdir.join("main.lua"), lua_src).unwrap();

        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools = Arc::new(Tools::new(host.clone(), store));
        let journal = Arc::new(Journal::default());
        let profile = Profile {
            mode: "classic".into(),
            engine: "classic".into(),
            tts_engine: "stream-tts".into(),
            ..Default::default()
        };
        let sess = Classic::open(
            &tokio::runtime::Handle::current(),
            host.clone(),
            tools.clone(),
            journal,
            Settings::default(),
            profile.clone(),
            "inst".into(),
            "Джарвис".into(),
        );
        let rx = sess.take_audio().unwrap();
        let ctx = Arc::new(Context {
            host: host.clone(),
            tools,
            settings: Settings::default(),
            profile,
            instructions: "inst".into(),
            phrase: "Джарвис".into(),
            speaker: None,
            history: Mutex::new(Vec::new()),
            gemini_pool: None,
            proxy: None, prompt_access: None,
        });

        // 1. Первый звук должен прийти в плеер ДО завершения HTTP-ответа!
        let sess_run = sess.clone();
        let ctx_run = ctx.clone();
        let speak_task = tokio::spawn(async move { sess_run.speak(&ctx_run, "привет поток", 0).await });
        let first_pcm = tokio::task::spawn_blocking(move || {
            let first = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            (first, rx)
        })
        .await
        .unwrap();
        assert!(!first_pcm.0.is_empty());
        assert!(!speak_task.is_finished(), "HTTP ответ ещё не завершён, но первый звук уже должен играть");
        release_tail.notify_one();
        speak_task.await.unwrap().unwrap();
        let rx = first_pcm.1;
        let mut total = first_pcm.0.len();
        while let Ok(frame) = rx.try_recv() {
            total += frame.len();
        }
        // 1600 сэмплов @ 16 кГц = ровно 2400 сэмплов @ 24 кГц!
        assert_eq!(total, 2400);

        // 2. HTTP 401 -> fallback_on_error вызывает speak(stream=false, stream_error_status=401).
        sess.speak(&ctx, "fail401", 0).await.unwrap();
        let fb = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(fb.len(), 2);

        // 3. Домен вне network_allow строго блокируется!
        let err = sess.speak(&ctx, "evil", 0).await.unwrap_err();
        assert!(err.contains("network_allow"), "{err}");

        server.await.unwrap();
        sess.close();
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature="lua")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn streaming_lua_plugin_coalesces_long_answer_then_uses_single_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let received_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
        let server_bodies = received_bodies.clone();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut content_len = None;
                let mut header_end = None;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr.lines() {
                            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                                content_len = v.trim().parse::<usize>().ok();
                            }
                        }
                    }
                    if let (Some(end), Some(len)) = (header_end, content_len)
                        && buf.len() >= end + len
                    {
                        break;
                    }
                }
                let body = String::from_utf8_lossy(&buf[header_end.unwrap()..]).into_owned();
                server_bodies.lock().unwrap().push(body);
                let pcm: Vec<u8> = (0..480i16).flat_map(|i| i.to_le_bytes()).collect();
                sock.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        pcm.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
                sock.write_all(&pcm).await.unwrap();
            }
        });

        let dir = std::env::temp_dir().join(format!("jarvis-stream-long-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins").join("stream-tts-long");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("plugin.json"),
            json!({
                "id": "stream-tts-long",
                "name": "Stream TTS Long",
                "version": "1",
                "kind": "lua",
                "category": "assistant",
                "main": "main.lua",
                "provides": ["tts"],
                "permissions": ["network"],
                "network_allow": ["127.0.0.1"]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            pdir.join("main.lua"),
            format!(
                r#"return {{
                    speak = function(req)
                        assert(req.stream == true)
                        return {{
                            stream = {{
                                url = "http://{addr}/tts",
                                method = "POST",
                                body = req.text,
                                rate = 24000,
                                format = "pcm",
                            }},
                        }}
                    end
                }}"#
            ),
        )
        .unwrap();

        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools = Arc::new(Tools::new(host.clone(), store));
        let profile = Profile {
            mode: "classic".into(),
            engine: "classic".into(),
            tts_engine: "stream-tts-long".into(),
            ..Default::default()
        };
        let sess = Classic::open(
            &tokio::runtime::Handle::current(),
            host.clone(),
            tools.clone(),
            Arc::new(Journal::default()),
            Settings::default(),
            profile.clone(),
            "inst".into(),
            "Джарвис".into(),
        );
        let rx = sess.take_audio().unwrap();
        let ctx = Context {
            host: host.clone(),
            tools,
            settings: Settings::default(),
            profile,
            instructions: "inst".into(),
            phrase: "Джарвис".into(),
            speaker: None,
            history: Mutex::new(Vec::new()),
            gemini_pool: None,
            proxy: None, prompt_access: None,
        };
        let long_text = "Завтра в Москве облачно и прохладно. Днём около минус пяти градусов, ветер слабый. К вечеру пойдёт небольшой снег, поэтому лучше надеть шапку. Ночью подморозит до минус десяти градусов.";
        // Первый длинный ответ: пробуем 1-ю часть, узнаём что плагин потоковый, и склеиваем остаток в 1 запрос (итого 2 запроса).
        sess.speak(&ctx, long_text, 0).await.unwrap();
        // Второй длинный ответ: плагин уже отмечен как потоковый — весь текст идёт одним потоковым запросом без дробления!
        sess.speak(&ctx, long_text, 0).await.unwrap();
        while rx.try_recv().is_ok() {}

        server.await.unwrap();
        let bodies = received_bodies.lock().unwrap().clone();
        assert_eq!(bodies.len(), 3, "2 запроса на первый длинный ответ + 1 на второй: {bodies:?}");
        assert_eq!(bodies[0], "Завтра в Москве облачно и прохладно.");
        assert!(bodies[1].starts_with("Днём около минус пяти") && bodies[1].ends_with("минус десяти градусов."));
        assert_eq!(bodies[2], long_text);

        sess.close();
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn gemini_tts_stream_requires_both_global_and_profile_flags() {
        assert!(!super::allows_llm_to_tts_stream("none", true, true));
        assert!(super::allows_llm_to_tts_stream("openai", false, false));
        assert!(super::allows_llm_to_tts_stream("elevenlabs", false, false));
        assert!(!super::allows_llm_to_tts_stream("gemini", false, false));
        assert!(!super::allows_llm_to_tts_stream("gemini", false, true));
        assert!(!super::allows_llm_to_tts_stream("gemini", true, false));
        assert!(super::allows_llm_to_tts_stream("gemini", true, true));
    }

    #[tokio::test]
    async fn wait_for_player_room_throttles_until_lag_drops_and_collects_deltas() {
        let dir = std::env::temp_dir().join(format!("jarvis-lag-bp-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools = Arc::new(Tools::new(host.clone(), store));
        let sess = Classic::open(
            &tokio::runtime::Handle::current(),
            host.clone(),
            tools,
            Arc::new(Journal::default()),
            Settings::default(),
            Profile { mode: "classic".into(), engine: "classic".into(), ..Default::default() },
            "inst".into(),
            "Джарвис".into(),
        );
        assert!(sess.backpressure_audio());
        sess.set_player_lag(Duration::from_millis(TTS_LAG_HIGH_MS + 2000));
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let mut chunker = crate::tts_stream::SentenceChunker::default();
        let mut closed = false;
        let mut saw_first = true;
        let waiter_sess = sess.clone();
        let driver = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            let _ = tx.send("Первый кусок во время паузы. ".into());
            tokio::time::sleep(Duration::from_millis(60)).await;
            let _ = tx.send("Второй кусок.".into());
            waiter_sess.set_player_lag(Duration::from_millis(TTS_LAG_LOW_MS - 1000));
        });
        let ok = sess
            .wait_for_player_room(0, &mut rx, &mut chunker, &mut closed, &mut saw_first)
            .await;
        driver.await.unwrap();
        assert!(ok);
        let tail = chunker.finish();
        assert_eq!(tail, vec!["Первый кусок во время паузы. Второй кусок."]);

        sess.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_for_player_room_aborts_on_stagnant_player_lag() {
        let dir = std::env::temp_dir().join(format!("jarvis-lag-stagnant-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let tools = Arc::new(Tools::new(host.clone(), store));
        let sess = Classic::open(
            &tokio::runtime::Handle::current(),
            host.clone(),
            tools,
            Arc::new(Journal::default()),
            Settings::default(),
            Profile { mode: "classic".into(), engine: "classic".into(), ..Default::default() },
            "inst".into(),
            "Джарвис".into(),
        );
        sess.set_player_lag(Duration::from_millis(TTS_LAG_HIGH_MS + 1000));
        let (_tx, mut rx) = mpsc::unbounded_channel::<String>();
        let mut chunker = crate::tts_stream::SentenceChunker::default();
        let mut closed = false;
        let mut saw_first = true;
        assert!(!sess.wait_for_player_room(0, &mut rx, &mut chunker, &mut closed, &mut saw_first).await);
        assert!(!sess.wait_for_player_room_closed(0).await);
        sess.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn close_after_reply_waits_for_playback_instead_of_hard_closing() {
        let dir = std::env::temp_dir().join(format!("jarvis-classic-close-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Arc::new(Tools::new(host.clone(), crate::settings::Store::open(dir.join("settings.json")).unwrap()));
        let sess = Classic::open(
            &tokio::runtime::Handle::current(),
            host.clone(),
            tools,
            Arc::new(Journal::default()),
            Settings::default(),
            Profile::default(),
            "inst".into(),
            "Джарвис".into(),
        );
        assert!(!sess.dialog.close_requested());
        assert!(!sess.dialog.close_after_reply_requested());
        sess.close_after_reply();
        assert!(!sess.dialog.close_requested());
        assert!(sess.dialog.close_after_reply_requested());
        assert!(sess.dialog.is_turn_complete());
        sess.close();
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn gemini_stt_body_includes_vocabulary_only_when_non_empty() {
        let plain = gemini_stt_body("AAAA", "ru", &[]);
        let plain_prompt = plain["contents"][0]["parts"][0]["text"].as_str().unwrap();
        assert!(!plain_prompt.contains("словарь редких слов"), "{plain_prompt}");

        let terms = vec!["WLED".to_string(), "Теппо".to_string()];
        let with_vocab = gemini_stt_body("AAAA", "ru", &terms);
        let vocab_prompt = with_vocab["contents"][0]["parts"][0]["text"].as_str().unwrap();
        assert!(vocab_prompt.contains("WLED, Теппо"), "{vocab_prompt}");
    }
}
