//! Classic STT → tools/LLM → TTS, without a Go process.
use crate::{plugins::Host,settings::{Settings,Profile},tools::Tools,journal::Journal,session::{Session,Dialog}};
use std::{future::Future,sync::{Arc,Mutex,atomic::{AtomicBool,AtomicU64,Ordering},mpsc::{Receiver,SyncSender,sync_channel}},time::Duration};
use tokio::sync::mpsc;
use serde_json::{Value,json};
mod streaming;

use base64::{Engine as _,engine::general_purpose::STANDARD as B64};

pub struct Classic {
    dialog:Dialog,frames:mpsc::Sender<Vec<i16>>,say:mpsc::Sender<String>,
    out:Mutex<Option<SyncSender<Vec<i16>>>>,audio:Mutex<Option<Receiver<Vec<i16>>>>,
    closed:AtomicBool,generation:AtomicU64,interrupted:AtomicBool,sounding:AtomicBool,stop:tokio::sync::Notify,
    streaming_stt: bool,
    lost_pcm: AtomicBool,
    capture_overflow: tokio::sync::Notify,
    capture_queued: AtomicU64,
    capture_peak: AtomicU64,
    reply_echo:std::sync::atomic::AtomicUsize,
    last_failure:Mutex<Option<crate::voice_error::VoiceFailure>>,
}
struct Context {
    host:Arc<Host>,tools:Arc<Tools>,settings:Settings,profile:Profile,instructions:String,phrase:String,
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

fn gemini_stt_body(audio_b64:&str,language:&str)->Value{
    let language=language.trim();
    let prompt=if language.is_empty(){
        "Дословно расшифруй речь из этого аудио. Верни ТОЛЬКО расшифрованный текст без кавычек и пояснений.".to_string()
    }else{
        format!("Дословно расшифруй речь из этого аудио (подсказка языка: {language}, но сохраняй язык оригинала). Верни ТОЛЬКО расшифрованный текст без кавычек и пояснений.")
    };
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
struct GeminiVoice<'a> {
    host:&'a Host,settings:&'a Settings,
    pool:Option<&'a crate::gemini_pool::GeminiPool>,
    proxy:Option<&'a crate::vpn::Proxy>,
}
impl Context {
    fn gemini(&self)->GeminiVoice<'_>{
        GeminiVoice{host:&self.host,settings:&self.settings,pool:self.gemini_pool.as_deref(),proxy:self.proxy.as_deref()}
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
    let gemini=GeminiVoice{host,settings,pool,proxy};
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
async fn with_gemini_key<T,F:Future<Output=Result<T,String>>>(context:&GeminiVoice<'_>,model:&str,call:impl Fn(String)->F)->Result<T,String>{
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
        match call(cand.key.clone()).await{
            Ok(value)=>{
                if let Some(pool)=context.pool{pool.record_success(&cand.key,&cand.model);}
                return Ok(value);
            }
            Err(err)=>{
                let overloaded=err.contains("503")||err.contains("UNAVAILABLE")||err.contains("overloaded")||err.contains("не ответил вовремя");
                if let Some(pool)=context.pool{
                    if !overloaded{
                        let failure=crate::voice_error::classify("gemini",crate::voice_error::Stage::Connect,&err,None,vpn_blocked);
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
        Self::open_with(rt,host,tools,journal,settings,profile,instructions,phrase,None,None,24.0,None)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn open_with(rt:&tokio::runtime::Handle,host:Arc<Host>,tools:Arc<Tools>,journal:Arc<Journal>,settings:Settings,profile:Profile,instructions:String,phrase:String,gemini_pool:Option<Arc<crate::gemini_pool::GeminiPool>>,proxy:Option<Arc<crate::vpn::Proxy>>,initial_background:f32,speaker:Option<crate::bio::Speaker>)->Arc<Self>{
        let (out,audio)=sync_channel(64);let (frames,mut input)=mpsc::channel(64);let (say,mut messages)=mpsc::channel(8);
        let model={let m=profile.effective_llm_model();let e=profile.effective_llm_engine();if !m.is_empty(){m}else if !e.is_empty(){e}else{&profile.backend_model}};
        let streaming_stt = host.stt_stream_peer(profile.effective_stt_engine()).is_some();
        let me=Arc::new(Self{dialog:Dialog::new(journal,"классический",model),frames,say,out:Mutex::new(Some(out)),audio:Mutex::new(Some(audio)),closed:AtomicBool::new(false),generation:AtomicU64::new(0),interrupted:AtomicBool::new(false),sounding:AtomicBool::new(false),stop:tokio::sync::Notify::new(),streaming_stt, lost_pcm: AtomicBool::new(false),capture_overflow: Default::default(),capture_queued: Default::default(),capture_peak: Default::default(),reply_echo:Default::default(),last_failure:Mutex::new(None)});
        let single_reply = profile.single_reply;
        let actor=me.clone();let silence_s=profile.effective_stt_silence_s();let boost_db=settings.mic_boost_db;let barge=settings.voice_barge_in;let context=Arc::new(Context{host,tools,settings,profile,instructions,phrase,speaker,history:Mutex::new(Vec::new()),gemini_pool,proxy});
        rt.spawn(async move {
            let mut vad=Capture::boosted(silence_s,initial_background,boost_db);
            // Ответ (`tasks`) живёт, пока не распознана новая фраза: шум сам по себе его не отменяет (#238).
            let mut tasks=tokio::task::JoinSet::new();
            let mut hearing=tokio::task::JoinSet::<(u64,Result<String,String>)>::new();
            let (mut phrases,mut answered)=(0u64,0u64);
            let mut stream: Option<streaming::Turn> = None;
            let mut pending_phrase = None;
            let mut deferred_open = false;
            let stream_serial = Arc::new(tokio::sync::Mutex::new(()));
            let mut pending_stream_pcm = Vec::new();
            loop {tokio::select! {
                biased;
                _=actor.stop.notified()=>break,
                _=actor.capture_overflow.notified(), if actor.streaming_stt=>{
                    log::debug!(
                        "Classic streaming STT: outcome=stream_capture_overflow capture_queued_samples={} capture_peak_samples={}",
                        actor.capture_queued.load(Ordering::Relaxed), actor.capture_peak.load(Ordering::Relaxed),
                    );
                    actor.dialog.finish_turn("stream_capture_overflow");
                    break;
                },
                Some(text)=messages.recv()=>{
                    if actor.streaming_stt {
                        stream.take();
                        pending_phrase = None;
                        deferred_open = false;
                        vad.preroll.clear();
                        vad.speech.clear();
                        vad.speaking = false;
                        vad.echo = 0;
                        vad.quiet = ECHO_GAP;
                    }
                    hearing.abort_all();answered=phrases;tasks.abort_all();let generation=actor.generation.fetch_add(1,Ordering::SeqCst)+1;
                    actor.dialog.working(1);
                    let me=actor.clone();let context=context.clone();tasks.spawn(async move{me.speak(&context,&text,generation).await});
                },
                result=tasks.join_next(),if !tasks.is_empty()=>{
                    actor.dialog.working(-1);
                    if single_reply && matches!(result, Some(Ok(_))) {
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
                            || actor.lost_pcm.load(Ordering::Acquire)
                        {
                            continue;
                        }
                        pending_phrase = None;
                    }
                    match heard {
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
                            actor.dialog.working(1);tasks.spawn(async move{me.answer(&context,&text,generation).await});
                        },
                        Err(error) => {
                            actor.dialog.finish_turn(&error);
                            if actor.last_failure.lock().unwrap().is_some() { break; }
                        },
                    }
                },
                Some(pcm)=input.recv()=>{
                    if actor.streaming_stt {
                        actor.capture_queued.fetch_sub(pcm.len() as u64, Ordering::Relaxed);
                    }
                    if single_reply && actor.dialog.followups_blocked() {
                        continue;
                    }
                    vad.expect_echo(actor.reply_echo.swap(0,Ordering::SeqCst));
                    let chunk_size = if actor.streaming_stt { 320 } else { pcm.len().max(1) };
                    'input: for chunk in pcm.chunks(chunk_size) {
                        let was_speaking = vad.speaking;
                        let was_confirmed = was_speaking && vad.voiced_frames >= 2;
                        let (started, finished) = vad.feed_chunks(chunk);
                        let confirmed = (vad.speaking && vad.voiced_frames >= 2) || !finished.is_empty();
                        if actor.streaming_stt {
                            if started {
                                deferred_open = pending_phrase.is_some();
                            }
                            let open_now = (started && !deferred_open) || (deferred_open && confirmed);
                            if open_now {
                                if deferred_open {
                                    // This candidate now meets the same voiced-frame rule as a
                                    // completed phrase. Only now can it replace the old final.
                                    pending_phrase = None;
                                    hearing.abort_all();
                                    deferred_open = false;
                                }
                                stream = context.host.stt_stream_peer(context.profile.effective_stt_engine())
                                    .map(|peer| streaming::Turn::open(
                                        peer, context.profile.stt_model.clone(), context.settings.language.clone(),
                                        stream_serial.clone(),
                                    ));
                                if let Some(turn) = stream.as_mut() {
                                    // Capture already holds the pre-roll and the current chunk.
                                    turn.push(finished.first().unwrap_or(&vad.speech));
                                }
                            } else if was_speaking && let Some(turn) = stream.as_mut() {
                                pending_stream_pcm.extend_from_slice(chunk);
                                if pending_stream_pcm.len() >= jarvis_plugin_sdk::streaming_stt::MAX_FRAME_SAMPLES as usize || !vad.speaking {
                                    turn.push(&pending_stream_pcm);
                                    pending_stream_pcm.clear();
                                }
                            }
                            if !vad.speaking && finished.is_empty() && was_speaking {
                                stream.take();
                                deferred_open = false;
                            }
                        }
                        if vad.speaking && (!actor.streaming_stt || confirmed) {
                            actor.dialog.confirmed_speech(std::time::Instant::now());
                        }
                        let barge_start = if actor.streaming_stt { confirmed && !was_confirmed } else { started };
                        if barge_start && barge && actor.sounding.load(Ordering::SeqCst) {
                            tasks.abort_all();
                            actor.generation.fetch_add(1,Ordering::SeqCst);
                            actor.interrupted.store(true,Ordering::SeqCst);
                        }
                        for utt in finished {
                            crate::lat::mark("конец фразы (VAD)");
                            if single_reply {
                                actor.dialog.block_followups();
                            }
                            phrases+=1;
                            let me=actor.clone();let context=context.clone();let phrase=phrases;
                            let finalizing = stream.take().map(streaming::Turn::finish);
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
                                        Ok(streaming::Outcome::Final(text)) => Ok(text),
                                        Ok(streaming::Outcome::Wav) => me.recognize(&context, utt).await,
                                        Err(error) => Err(error),
                                    },
                                    None if me.streaming_stt => {
                                        log::debug!("Classic streaming STT: outcome=stream_unavailable");
                                        Err("stream_unavailable".into())
                                    }
                                    None => me.recognize(&context, utt).await,
                                };
                                (phrase, result)
                            });
                            if single_reply {
                                break 'input;
                            }
                        }
                    }
                    if let Some(turn) = stream.as_mut() {
                        turn.push(&pending_stream_pcm);
                    }
                    pending_stream_pcm.clear();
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
    fn record_failure(&self, context: &Context, provider: &str, stage: crate::voice_error::Stage, err: &str) {
        let vpn_blocked = context.proxy.as_ref().is_some_and(|p| matches!(p.route(provider), crate::vpn::Route::Blocked(_)));
        *self.last_failure.lock().unwrap() = Some(crate::voice_error::classify(provider, stage, err, None, vpn_blocked));
    }
    #[cfg(test)]
    async fn turn(&self,context:&Context,pcm:Vec<i16>,generation:u64)->Result<(),String>{
        let text=self.recognize(context,pcm).await?;
        if text.is_empty() { return Ok(()); }
        self.answer(context,&text,generation).await
    }
    /// Фраза в текст. Пустая строка: в записи не было речи.
    async fn recognize(&self,context:&Context,pcm:Vec<i16>)->Result<String,String>{
        let stt=context.profile.effective_stt_engine();
        let wav_b64=B64.encode(wav(&pcm));
        let response=match stt {
            "openai"|"elevenlabs"=>{
                let key=if stt=="openai"{&context.settings.openai_key}else{&context.settings.elevenlabs_key};
                let model=crate::settings::batch_stt_model(stt,&context.profile.stt_model);
                match context.host.provider(stt)?.request(stt,json!({"op":"stt","key":key,"model":model,"language":context.settings.language,"audio":wav_b64}),Duration::from_secs(45)).await {
                    Ok(v) => v,
                    Err(e) => { log::warn!("классический STT ({stt}): {e}"); self.record_failure(context, stt, crate::voice_error::Stage::Connect, &e); return Err(e); }
                }
            },
            "gemini"=>{
                let model=crate::settings::batch_stt_model("gemini",&context.profile.stt_model);
                let body=gemini_stt_body(&wav_b64,&context.settings.language);
                match gemini_voice_request(&context.gemini(),"stt",model,body,Duration::from_secs(45)).await {
                    Ok(v) => v,
                    Err(e) => { log::warn!("классический STT (gemini): {e}"); self.record_failure(context, "gemini", crate::voice_error::Stage::Connect, &e); return Err(e); }
                }
            },
            id=>match context.host.plugin_stt(id,json!({"audio_b64":wav_b64,"format":"wav","rate":16000,"model":context.profile.stt_model,"language":context.settings.language})).await {
                Ok(v) => v,
                Err(e) => { log::warn!("классический STT ({id}): {e}"); self.record_failure(context, id, crate::voice_error::Stage::Connect, &e); return Err(e); }
            },
        };
        crate::lat::mark("STT готов");
        let text=without_sound_tags(response.as_str().or_else(||response["text"].as_str()).unwrap_or(""));
        if text.is_empty(){log::debug!("классический STT ({stt}): пустой результат");}
        Ok(text)
    }
    async fn answer(&self,context:&Context,text:&str,generation:u64)->Result<(),String>{
        self.dialog.on_user_final(text);
        let command = if context.phrase == crate::wake_profiles::DEFAULT_PHRASE { text.to_owned() }
            else { crate::fastcmd::command_for_phrase(text, &context.phrase) };
        let command = command.as_str();
        if let Some(answer)=crate::multiroom::house::command_with_transcript(command, text).await{
            self.dialog.annotate("колонки",&answer);
            self.speak(context,&answer,generation).await?;
            self.dialog.finish_turn("");
            if self.dialog.user_turns()==1 && !answer.ends_with('?') { self.dialog.request_close(); }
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
            if crate::fastcmd::is_stop_all(command) {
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
                self.dialog.request_close();
            } else {
                self.speak(context, &answer, generation).await?;
            }
            self.dialog.finish_turn("");
            return Ok(());
        }
        if let Some((owner,answer))=context.host.voice_prefix_command(command).await {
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
            self.dialog.finish_turn("");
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
            self.dialog.finish_turn("");
            if self.dialog.user_turns() == 1 { self.dialog.request_close(); }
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
            self.dialog.finish_turn("");
            if self.dialog.user_turns()==1 && !answer.ends_with('?') { self.dialog.request_close(); }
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
                self.dialog.finish_turn("");
                return Ok(());
            }
        }
        let mut close_after = false;
        crate::lat::mark("быстрые проверки пройдены, плагины");
        let speaker = context.tools.wait_session_speaker(Duration::from_millis(600)).await;
        let (outcome, _) = context
            .host
            .command_outcome_detail_with_speaker(command, None, speaker.as_ref())
            .await;
        crate::lat::mark("плагины ответили");
        let answer = match outcome {
            crate::plugins::CommandOutcome::Handled(answer) => answer,
            crate::plugins::CommandOutcome::Passthrough => {
                if context.profile.is_classic() && context.profile.effective_llm_engine() == "local" {
                    "Локальный режим: команда не распознана.".to_string()
                } else {
                    let history=context.history.lock().unwrap().clone();
                    let (extra,defs)=context.tools.prepare().await;
                    let llm_provider = {
                        let e = context.profile.effective_llm_engine();
                        if e.is_empty() { "classic" } else { e }
                    };
                    crate::lat::mark("LLM: старт");
                    let reply=match crate::llm::ask_with_history_detail_pool(&context.host,&context.settings,&context.profile,&format!("{}{}\n{}\n{extra}",context.instructions,crate::bio::speaker_note(context.speaker.clone()).await,crate::rules::BACKEND_RULES),&history,text,&context.tools,defs,context.gemini_pool.as_deref()).await {
                        Ok(r) => r,
                        Err(e) => { self.record_failure(context, llm_provider, crate::voice_error::Stage::Connect, &e); return Err(e); }
                    };
                    crate::lat::mark("LLM: ответ получен");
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
                    if on {
                        crate::bluetooth::enable_pairing(None).unwrap_or_else(|e| format!("Bluetooth: {e}"))
                    } else {
                        crate::bluetooth::disable().unwrap_or_else(|e| format!("Bluetooth: {e}"))
                    }
                } else if let Some(va) = crate::speakervol::parse_volume_command(command) {
                    let cue = crate::sounds::Sound::for_volume_action(va);
                    let answer = match va {
                        crate::speakervol::VolumeAction::Mute(m) => {
                            if crate::speakervol::set_mute(m).is_err() {
                                "Не удалось переключить звук.".to_string()
                            } else if m { "Звук выключен.".to_string() } else { "Звук включён.".to_string() }
                        }
                        crate::speakervol::VolumeAction::Set(lvl) => {
                            let _ = crate::speakervol::set_alice_volume(lvl);
                            format!("Громкость {lvl}.")
                        }
                        crate::speakervol::VolumeAction::Step(d) | crate::speakervol::VolumeAction::StationStep(d) => {
                            let next = (crate::speakervol::speaker_volume().unwrap_or(5) + d).clamp(0, 10);
                            let _ = crate::speakervol::set_alice_volume(next);
                            format!("Громкость {next}.")
                        }
                    };
                    if self.generation.load(Ordering::SeqCst) == generation {
                        self.dialog.on_bot(&answer);
                        self.play_sound(cue, generation).await?;
                        self.dialog.finish_turn("");
                        if self.dialog.user_turns()==1 { self.dialog.request_close(); }
                    }
                    return Ok(());
                } else if let Some(cmd) = (!context.settings.standalone_no_alice)
                    .then(|| crate::fastcmd::alice_skill_for_opts(
                        command,
                        crate::music::allow_alice_music(
                            &context.host.music_providers(),
                            context.settings.alice_music_enabled(),
                            command,
                        ),
                        !context.settings.native_timers,
                    ))
                    .flatten()
                {
                    tokio::task::spawn_blocking(move||crate::alice::text(&cmd,false)).await.map_err(|e|e.to_string())??;
                    self.dialog.on_bot("Передал Алисе");self.dialog.finish_turn("");return Ok(());
                } else if let Some(answer) = context.tools.ha_vacuum(command).await {
                    answer
                } else if let Some(r) = context.tools.fast_smart_home(command).await {
                    if r.ok && r.silent {
                        if self.generation.load(Ordering::SeqCst) == generation {
                            self.dialog.on_bot(&r.answer);
                            self.play_confirmation(context,command,generation).await?;
                            self.dialog.finish_turn("");
                            if self.dialog.user_turns()==1 { self.dialog.request_close(); }
                        }
                        return Ok(());
                    }
                    r.answer
                } else if context.profile.is_classic() && context.profile.effective_llm_engine() == "local" {
                    "Локальный режим: команда не распознана.".to_string()
                } else {
                    let history=context.history.lock().unwrap().clone();
                    let (extra,defs)=context.tools.prepare().await;
                    let llm_provider = {
                        let e = context.profile.effective_llm_engine();
                        if e.is_empty() { "classic" } else { e }
                    };
                    let reply=match crate::llm::ask_with_history_detail_pool(&context.host,&context.settings,&context.profile,&format!("{}{}\n{}\n{extra}",context.instructions,crate::bio::speaker_note(context.speaker.clone()).await,crate::rules::BACKEND_RULES),&history,text,&context.tools,defs,context.gemini_pool.as_deref()).await {
                        Ok(r) => r,
                        Err(e) => { self.record_failure(context, llm_provider, crate::voice_error::Stage::Connect, &e); return Err(e); }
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
                    reply.text
                }
            }
        };
        if self.generation.load(Ordering::SeqCst)!=generation{return Ok(());}
        self.dialog.on_bot(&answer);
        self.speak(context,&answer,generation).await?;
        self.dialog.finish_turn("");
        if close_after {
            self.dialog.request_close();
        }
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
    async fn speak(&self,context:&Context,text:&str,generation:u64)->Result<(),String>{
        crate::lat::mark("TTS: старт");
        let provider=context.profile.effective_tts_engine();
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
        // У Gemini звук идёт потоком: один запрос, а речь начинается сразу. Дробить ответ незачем, лимит там по запросам.
        let mut refused=None;
        if provider=="gemini"{
            let model=tts_model(context);
            if streams(model){
                match self.speak_stream(context,model,text,generation).await{
                    Ok(())=>return Ok(()),
                    // Минуту уже промолчали: вторую на обычный запрос не тратим.
                    Err(why) if why.contains("вовремя")=>{self.record_failure(context,"gemini",crate::voice_error::Stage::Connect,&why);return Err(why);}
                    Err(why)=>{
                        log::info!("озвучка: поток не открылся ({}), прошу ответ целиком",why.chars().take(160).collect::<String>());
                        refused=Some((model,why));
                    }
                }
            }
        }
        let parts=if provider=="gemini"{vec![text.to_owned()]}else{crate::speech_parts::split(text)};
        // Ответ считается звучащим и между частями: перебить его можно в любой момент.
        let (asked,sounding)=(AtomicU64::new(0),std::sync::OnceLock::new());
        crate::speech_parts::speak(parts,|part|{
            let start=asked.fetch_add(1,Ordering::SeqCst)==0;
            async move{
                let sound=self.synthesize(context,&part).await;
                // Начало ответа уже звучит: это не сбой, из-за которого закрывают разговор.
                if sound.is_err()&&!start{*self.last_failure.lock().unwrap()=None;}
                sound
            }
        },|samples|{
            sounding.get_or_init(||{
                crate::lat::mark("TTS: синтез готов, отдаю в плеер");
                if let Some((model,why))=&refused{stream_refused(model,why);}
                Sounding::new(&self.sounding)
            });
            self.play_samples(samples,generation)
        }).await
    }
    /// Озвучить ответ потоком Gemini. Ошибка — не прозвучало ничего, и ответ можно попросить целиком.
    async fn speak_stream(&self,context:&Context,model:&str,text:&str,generation:u64)->Result<(),String>{
        let (sound,mut pieces)=mpsc::unbounded_channel();
        let gemini=context.gemini();
        let body=gemini_stream_body(model,text,tts_voice(context),None);
        self.play_stream(async move{gemini_stream(&gemini,model,body,Duration::from_secs(60),&sound).await},&mut pieces,generation).await
    }
    /// Отдавать в плеер куски, пока запрос `make` их присылает. Ответ перебили — запрос отменяется.
    async fn play_stream(&self,make:impl Future<Output=Result<Result<(),String>,String>>,pieces:&mut mpsc::UnboundedReceiver<Vec<i16>>,generation:u64)->Result<(),String>{
        let play=async{
            let mut sounding=None;
            while let Some(pcm)=pieces.recv().await{
                sounding.get_or_insert_with(||{crate::lat::mark("TTS: первый звук, отдаю в плеер");Sounding::new(&self.sounding)});
                if !matches!(self.play_samples(pcm,generation).await,Ok(Some(_))){return Err(None);}
            }
            Ok(())
        };
        match tokio::try_join!(async{make.await.map_err(Some)},play){
            Ok((Err(why),()))=>{log::warn!("озвучка: конец ответа не прозвучал ({why})");Ok(())}
            Ok(_)|Err(None)=>Ok(()),
            Err(Some(why))=>Err(why),
        }
    }
    /// Озвучить текст выбранным синтезом: 24 кГц моно.
    async fn synthesize(&self,context:&Context,text:&str)->Result<Vec<i16>,String>{
        let provider=context.profile.effective_tts_engine();
        let voice=tts_voice(context);
        let result=match provider {
            "openai"=>{
                let model=if context.profile.tts_model.is_empty(){"gpt-4o-mini-tts"}else{&context.profile.tts_model};
                let body=json!({"model":model,"voice":voice,"input":text});
                match context.host.provider("openai")?.request("openai",json!({"op":"tts","key":&context.settings.openai_key,"voice":voice,"body":body}),Duration::from_secs(60)).await {
                    Ok(v) => v,
                    Err(e) => { self.record_failure(context, "openai", crate::voice_error::Stage::Connect, &e); return Err(e); }
                }
            },
            "elevenlabs"=>{
                let model=if context.profile.tts_model.is_empty(){crate::settings::ELEVEN_DEFAULT_MODEL}else{&context.profile.tts_model};
                let body=json!({"text":text,"model_id":model});
                match context.host.provider("elevenlabs")?.request("elevenlabs",json!({"op":"tts","key":&context.settings.elevenlabs_key,"voice":voice,"body":body}),Duration::from_secs(60)).await {
                    Ok(v) => v,
                    Err(e) => { self.record_failure(context, "elevenlabs", crate::voice_error::Stage::Connect, &e); return Err(e); }
                }
            },
            "gemini"=>{
                let model=tts_model(context);
                let body=gemini_tts_body(text,voice);
                match gemini_voice_request(&context.gemini(),"tts",model,body,Duration::from_secs(60)).await {
                    Ok(v) => v,
                    Err(e) => { self.record_failure(context, "gemini", crate::voice_error::Stage::Connect, &e); return Err(e); }
                }
            },
            id=>match context.host.plugin_tts(id,json!({"text":text,"voice":voice,"model":context.profile.tts_model,"language":context.settings.language})).await {
                Ok(v) => v,
                Err(e) => { self.record_failure(context, id, crate::voice_error::Stage::Connect, &e); return Err(e); }
            },
        };
        tts_samples(&result)
    }
    /// Отдать звук в плеер. `None` — ответ перебили или разговор закрыт.
    async fn play_samples(&self,samples:Vec<i16>,generation:u64)->Result<Option<Duration>,String>{
        for chunk in samples.chunks(1200){
            let mut pcm=chunk.to_vec();
            loop {
                if self.closed.load(Ordering::SeqCst) || self.generation.load(Ordering::SeqCst)!=generation{return Ok(None);}
                let tx=self.out.lock().unwrap().clone().ok_or("Разговор закрыт")?;
                match tx.try_send(pcm){Ok(())=>break,Err(std::sync::mpsc::TrySendError::Full(data))=>pcm=data,Err(_)=>return Ok(None)}
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        Ok(Some(Duration::from_secs_f64(samples.len() as f64/24000.0)))
    }
}
impl Session for Classic {
    fn handles_commands(&self)->bool{true}
    fn feed(&self,pcm:&[i16]){
        if self.closed.load(Ordering::SeqCst) { return; }
        if !self.streaming_stt {
            let _ = self.frames.try_send(pcm.to_vec());
            return;
        }
        if self.dialog.followups_blocked() || self.lost_pcm.load(Ordering::Acquire) || pcm.is_empty() {
            return;
        }
        if pcm.len() <= jarvis_plugin_sdk::streaming_stt::MAX_SAMPLES as usize
            && let Ok(slot) = self.frames.try_reserve()
        {
            let samples = pcm.len() as u64;
            let queued = self.capture_queued.fetch_add(samples, Ordering::Relaxed) + samples;
            self.capture_peak.fetch_max(queued, Ordering::Relaxed);
            slot.send(pcm.to_vec());
            return;
        }
        self.lost_pcm.store(true, Ordering::Release);
        self.capture_overflow.notify_one();
    }
    fn expect_reply_echo(&self,samples:usize){self.reply_echo.store(samples,Ordering::SeqCst);}
    fn take_audio(&self)->Option<Receiver<Vec<i16>>>{self.audio.lock().unwrap().take()}
    fn rate(&self)->usize{24000}
    fn ready(&self,_:Duration)->Result<(),String>{Ok(())}
    fn say(&self,text:&str)->Result<(),String>{self.say.try_send(text.to_string()).map_err(|e|e.to_string())}
    fn close(&self){self.closed.store(true,Ordering::SeqCst);self.stop.notify_one();}
    fn dialog(&self)->&Dialog{&self.dialog}
    fn interrupted(&self)->bool{self.interrupted.swap(false,Ordering::SeqCst)}
    fn last_failure(&self)->Option<crate::voice_error::VoiceFailure>{self.last_failure.lock().unwrap().clone()}
}
/// Сколько звука до начала речи уходит в распознавание: 0,3 с.
const PREROLL: usize = 4800;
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
    levels: std::collections::VecDeque<f32>, // громкость последних кусков, только для местных команд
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
            levels: Default::default(),
        }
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
        if self.use_peak || chunk.len() < 320 { return false; }
        if self.levels.len() == STEADY_CHUNKS { self.levels.pop_front(); }
        self.levels.push_back(chunk.iter().map(|v| f32::from(v.unsigned_abs())).sum::<f32>() / chunk.len() as f32);
        let (min, max) = self.levels.iter().fold((f32::MAX, 0f32), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        if self.levels.len() < STEADY_CHUNKS || max >= min * 2.0 { return false; }
        self.activity.settle(self.levels.iter().sum::<f32>() / STEADY_CHUNKS as f32);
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
            let voiced = (chunk.len() >= 64 && self.activity.observe(chunk, true, self.boost_db))
                || (self.use_peak && crate::engine::loud(chunk));
            let steady = self.steady_noise(chunk);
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
            ("my-llm","llm",r#"return {chat=function(req) assert(req.model=='custom-m');if #req.messages==2 then return 'ответ 1' end;assert(#req.messages==4 and req.messages[2].content=='вопрос 1' and req.messages[3].content=='ответ 1');return 'ответ 2' end}"#),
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
        let sess=Classic::open(&tokio::runtime::Handle::current(),host.clone(),tools.clone(),journal.clone(),Settings::default(),profile.clone(),"inst".into(),"Джарвис".into());
        let rx=sess.take_audio().unwrap();
        let ctx=Context{host:host.clone(),tools,settings:Settings::default(),profile,instructions:"inst".into(),phrase:"Джарвис".into(),speaker:None,history:Mutex::new(Vec::new()),gemini_pool:None,proxy:None};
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
        let ctx=Context{host:host.clone(),tools,settings:Settings::default(),profile,instructions:"inst".into(),phrase:"Джарвис".into(),speaker:None,history:Mutex::new(Vec::new()),gemini_pool:None,proxy:None};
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
        let ctx = Context { speaker: None,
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
        let dir = std::env::temp_dir().join(format!("jarvis-classic-noise-{}", crate::settings::rand_hex(6)));
        let heard = heard.iter().map(|t| format!("'{t}'")).collect::<Vec<_>>().join(",");
        let audio = reply_samples * 2 / 3; // столько раз «AQEB» (три байта 0x01)
        for (id, provides, src) in [
            ("my-stt", "stt", format!("local n=0;local heard={{{heard}}};return {{transcribe=function() n=n+1;return {{text=heard[n] or ''}} end}}")),
            ("my-llm", "llm", format!("return {{chat=function(req) jarvis.test_sleep({llm_ms});return 'ответ на '..req.messages[#req.messages].content end}}")),
            ("my-tts", "tts", format!("return {{speak=function() return {{audio=string.rep('AQEB',{audio}),rate=24000}} end}}")),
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
    async fn phrase(sess: &Classic) {
        sess.feed(&sine_wave(4800, 2000));
        sess.feed(&vec![0; 12800]);
        tokio::time::sleep(Duration::from_millis(150)).await;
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
}
