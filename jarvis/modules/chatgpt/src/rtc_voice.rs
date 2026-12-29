mod dot;
use super::{Callback,ChatGpt,opus,rtc_runtime::RoutedRuntime,live_stats::Meter};
use std::{sync::{Arc,Mutex,atomic::{AtomicBool,AtomicUsize,Ordering}},collections::BTreeMap,time::{Duration,Instant}};
use serde_json::{Value,json};
use base64::{Engine,engine::general_purpose::STANDARD as B64};
use webrtc::{peer_connection::{PeerConnection,PeerConnectionBuilder,PeerConnectionEventHandler,RTCIceGatheringState,RTCIceConnectionState,RTCPeerConnectionState},data_channel::{DataChannel,DataChannelEvent},media_stream::{track_local::{TrackLocal,static_sample::TrackLocalStaticSample},track_remote::{TrackRemote,TrackRemoteEvent}}};
use rtc::{peer_connection::{configuration::{RTCConfigurationBuilder,media_engine::MediaEngine,interceptor_registry::register_default_interceptors,setting_engine::SettingEngineBuilder},sdp::RTCSessionDescription},rtp_transceiver::rtp_sender::{RTCRtpCodec,RTCRtpCodecParameters,RTCRtpEncodingParameters,RTCRtpCodingParameters,RtpCodecKind},media_stream::MediaStreamTrack};
pub const LIVE_11: &str = "gpt-live-1.1-codex";
const LIVE_1: &str = "gpt-live-1-codex";
const MIN_PLAYOUT_BUFFER: Duration = Duration::from_millis(60);
const MAX_PLAYOUT_BUFFER: Duration = Duration::from_millis(180);
const LATE_PACKET_GRACE: Duration = Duration::from_millis(40);
const REBUFFER_STEP: Duration = Duration::from_millis(30);
const STREAM_RESET_GAP: Duration = Duration::from_millis(500);
const MAX_SEQ_JUMP: u16 = 8;
const AUDIO_PAYLOAD: u8 = 111;
const AUDIO_SSRC: u32 = 0x4a415256;
// Общие для каталога аккаунта ChatGPT и звонков Codex V3. Голоса
// Realtime API (V2) нельзя автоматически переносить в этот список.
pub const CHATGPT_VOICES: &[&str] = &[
    "cove", "juniper", "maple", "spruce", "ember", "vale", "breeze", "arbor", "sol",
    "aube", "rivage", "bubbie", "haetsal", "hanul", "himari", "rindo", "leher", "neer",
    "miko", "sonna", "rio", "viola", "tinta",
];
pub struct RtcVoice {dot:Mutex<Option<dot::Call>>,is_dot:bool,pub id:String,pub requested_model:&'static str,meter:Arc<Meter>,pc:Arc<dyn PeerConnection>,dc:Arc<dyn DataChannel>,dc_state:tokio::sync::watch::Receiver<u8>,session_ready:tokio::sync::watch::Receiver<bool>,pending:Arc<Mutex<Vec<i16>>>,overflow_samples:AtomicUsize,stop:tokio::sync::watch::Sender<bool>,tasks:Mutex<Vec<tokio::task::JoinHandle<()>>>}
struct Guard(Option<Arc<dyn PeerConnection>>);
impl Drop for Guard{fn drop(&mut self){if let Some(pc)=self.0.take() && let Ok(rt)=tokio::runtime::Handle::try_current(){rt.spawn(async move{let _=pc.close().await;});}}}
struct StandbyInner{
    network:Value,
    runtime:Arc<RoutedRuntime>,
    tcp_only:bool,
    pc:Arc<dyn PeerConnection>,
    track:Arc<TrackLocalStaticSample>,
    dc:Arc<dyn DataChannel>,
    offer:String,
    handler:Arc<Handler>,
    conn_rx:tokio::sync::watch::Receiver<u8>,
    stop:tokio::sync::watch::Sender<bool>,
    stop_rx:tokio::sync::watch::Receiver<bool>,
    created:Instant,
}
pub struct StandbyPeer(Option<StandbyInner>);
impl StandbyPeer{
    pub fn matches(&self,network:&Value)->bool{
        self.0.as_ref().is_some_and(|inner|{
            inner.network==*network
                && !inner.handler.broken.load(Ordering::Acquire)
                && inner.created.elapsed()<Duration::from_secs(600)
        })
    }
    pub fn fresh_for_warm(&self, network: &Value) -> bool {
        self.0.as_ref().is_some_and(|inner| {
            inner.network == *network
                && !inner.handler.broken.load(Ordering::Acquire)
                && inner.created.elapsed() < Duration::from_secs(480)
        })
    }
    pub async fn build(services:&Callback,network:Value)->Result<Self,String>{
        let runtime=Arc::new(RoutedRuntime::new_standby(&network)?);
        use rtc::ice::network_type::NetworkType::{Tcp4, Udp4};

        let udp_only = network["voice_transport"] == "udp";
        if udp_only && !runtime.udp() {
            return Err("VPN не поддерживает UDP для звонка ChatGPT".into());
        }
        let tcp_only = network["voice_transport"] == "tcp" || !runtime.udp();
        let networks = match (tcp_only, udp_only) {
            (true, _) => vec![Tcp4],
            (_, true) => vec![Udp4],
            _ => vec![Udp4, Tcp4],
        };
        let mut media=MediaEngine::default();
        let codec=RTCRtpCodec{mime_type:"audio/opus".into(),clock_rate:48000,channels:2,sdp_fmtp_line:"minptime=10;useinbandfec=1;maxplaybackrate=48000;maxaveragebitrate=128000".into(),rtcp_feedback:vec![]};
        media.register_codec(RTCRtpCodecParameters{rtp_codec:codec.clone(),payload_type:AUDIO_PAYLOAD,..Default::default()},RtpCodecKind::Audio).map_err(|e|e.to_string())?;
        let registry=register_default_interceptors(rtc::interceptor::Registry::new(),&mut media).map_err(|e|e.to_string())?;
        let mut setting=SettingEngineBuilder::new()
            .with_network_types(networks)
            .with_ice_connection_attempts(Some(Duration::from_millis(25)),Some(80))
            .with_host_acceptance_min_wait(Some(Duration::ZERO))
            .with_srflx_acceptance_min_wait(Some(Duration::ZERO))
            .with_prflx_acceptance_min_wait(Some(Duration::ZERO))
            .with_relay_acceptance_min_wait(Some(Duration::ZERO));
        if runtime.proxied() {
            // mDNS is local multicast and cannot follow the authenticated SOCKS route.
            setting = setting.with_multicast_dns_mode(rtc::ice::mdns::MulticastDnsMode::Disabled);
        }
        let setting = setting.build();
        let (stop,stop_rx)=tokio::sync::watch::channel(false);
        let (conn_tx,conn_rx)=tokio::sync::watch::channel(0u8);
        let gathered=Arc::new(tokio::sync::Notify::new());
        let handler=Arc::new(Handler{gathered:gathered.clone(),services:services.clone(),id:Mutex::new(None),meter:Mutex::new(None),stop:stop_rx.clone(),conn_tx,track:AtomicBool::new(false),broken:AtomicBool::new(false),playout:Arc::new(Playout::new())});
        // The proxied TCP stream's local endpoint is loopback. Advertise the same
        // IP for ICE active candidates; NoAccept still prevents incoming direct traffic.
        let pc:Arc<dyn PeerConnection>=Arc::new(PeerConnectionBuilder::new().with_configuration(RTCConfigurationBuilder::new().build()).with_setting_engine(setting).with_media_engine(media).with_interceptor_registry(registry).with_runtime(runtime.clone()).with_handler(handler.clone()).with_udp_addrs(if tcp_only{vec![]}else{vec!["0.0.0.0:0".to_string()]}).with_tcp_addrs(if udp_only { vec![] } else { vec![if runtime.proxied() { "127.0.0.1:0".to_string() } else { "0.0.0.0:0".to_string() }] }).build().await.map_err(|e|e.to_string())?);
        let mut guard=Guard(Some(pc.clone()));
        let ssrc = AUDIO_SSRC;
        let track=Arc::new(TrackLocalStaticSample::new(Instant::now(),MediaStreamTrack::new("jarvis".into(),"audio".into(),"jarvis".into(),RtpCodecKind::Audio,vec![RTCRtpEncodingParameters{rtp_coding_parameters:RTCRtpCodingParameters{ssrc:Some(ssrc),..Default::default()},codec,..Default::default()}])).map_err(|e|e.to_string())?);
        pc.add_track(track.clone() as Arc<dyn TrackLocal>).await.map_err(|e|e.to_string())?;
        let dc=pc.create_data_channel("oai-events",None).await.map_err(|e|e.to_string())?;
        let offer=pc.create_offer(None).await.map_err(|e|e.to_string())?;
        pc.set_local_description(offer).await.map_err(|e|e.to_string())?;
        let _=tokio::time::timeout(Duration::from_secs(3),gathered.notified()).await;
        let offer=pc.local_description().await.ok_or("Нет предложения SDP")?.sdp;
        guard.0.take();
        Ok(Self(Some(StandbyInner{network,runtime,tcp_only,pc,track,dc,offer,handler,conn_rx,stop,stop_rx,created:Instant::now()})))
    }
    pub async fn close(mut self){
        if let Some(inner)=self.0.take(){
            let _=inner.stop.send_replace(true);
            let _=inner.pc.close().await;
        }
    }
}
impl Drop for StandbyPeer{
    fn drop(&mut self){
        if let Some(inner)=self.0.take(){
            let _=inner.stop.send_replace(true);
            if let Ok(rt)=tokio::runtime::Handle::try_current(){
                rt.spawn(async move{let _=inner.pc.close().await;});
            }
        }
    }
}
async fn emit(services:&Callback,id:&str,kind:&str,value:Value){let _=services("voice.event".into(),json!({"id":id,"kind":kind,"value":value})).await;}
async fn emit_user_final(services:&Callback,id:&str,text:&str){let _=services("voice.event".into(),json!({"id":id,"kind":"user","value":text,"final":true})).await;}
// GPT-Live V3 дробит даже отдельные слова между событиями added. Только
// turn.done содержит окончательный текст. Старые сессии присылают delta
// и затем итоговый added или completed.
#[derive(Default)]
struct UserTranscripts {
    has_deltas: bool,
    last_turn: Option<String>,
}

#[derive(Debug, PartialEq)]
enum UserText<'a> {
    Part(&'a str),
    Final(&'a str),
}

impl UserTranscripts {
    fn read<'a>(&mut self, kind: &str, event: &'a Value) -> Option<UserText<'a>> {
        let part = || event["item"]["text"].as_str()
            .or_else(|| event["transcript"].as_str())
            .or_else(|| event["delta"].as_str());
        match kind {
            "session.input_transcript.delta" | "input_transcript.delta"
            | "conversation.item.input_audio_transcription.delta" => {
                let text = part()?;
                self.has_deltas = true;
                Some(UserText::Part(text))
            }
            "session.input_transcript.added" | "input_transcript.added" => {
                let text = part()?;
                Some(if std::mem::take(&mut self.has_deltas) { UserText::Final(text) } else { UserText::Part(text) })
            }
            "conversation.item.input_audio_transcription.completed" => {
                self.has_deltas = false;
                Some(UserText::Final(part()?))
            }
            "turn.done" if event["turn"]["role"] == "user" => {
                let turn = &event["turn"];
                let text = turn["transcript"].as_str()?.trim();
                if text.is_empty() { return None; }
                if let Some(id) = turn["id"].as_str().filter(|id| !id.is_empty()) {
                    if self.last_turn.as_deref() == Some(id) { return None; }
                    self.last_turn = Some(id.to_owned());
                }
                self.has_deltas = false;
                Some(UserText::Final(text))
            }
            _ => None,
        }
    }
}

// Вызов voice.brain разрешает только событие делегирования. В старых
// сообщениях нет type/target у item, а id и content бывают на верхнем уровне.
fn take_delegation(event: &Value, seen: &mut std::collections::HashSet<String>) -> Option<(String, String)> {
    let nested = event.get("item").or_else(|| event.get("delegation"));
    if nested.and_then(|item| item.get("type")).is_some_and(|kind| kind != "delegation") {
        return None;
    }
    let item = nested.unwrap_or(event);
    if item.get("target").is_some_and(|target| target != "client") {
        return None;
    }
    let id = item["id"].as_str()?;
    if id.trim().is_empty() || seen.contains(id) {
        return None;
    }
    let task = item["content"].as_array()?.iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<String>();
    if task.trim().is_empty() {
        return None;
    }
    seen.insert(id.to_owned());
    Some((id.to_owned(), task))
}

fn selected_voice(value: &Value) -> Result<&str, String> {
    let voice = value.as_str().filter(|voice| !voice.is_empty()).unwrap_or("cove");
    CHATGPT_VOICES
        .contains(&voice)
        .then_some(voice)
        .ok_or_else(|| "Этот голос недоступен для подписки ChatGPT".into())
}

fn is_rejected_model(payload: &Value) -> bool {
    let error = &payload["error"];
    matches!(error["code"].as_str(), Some("model_not_found" | "unsupported_model" | "model_not_available" | "invalid_model"))
        || error["param"] == "model"
}

fn is_free_plan(plan: Option<&str>) -> bool {
    plan.is_some_and(|p| p.trim().eq_ignore_ascii_case("free"))
}

fn is_not_found_detail(payload: &Value) -> bool {
    payload["error"].is_null()
        && payload["code"].is_null()
        && payload["detail"]
            .as_str()
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("not found"))
}

async fn probe_free_plan(provider: &ChatGpt, client: &reqwest::Client, auth: &Value) -> bool {
    let (Some(access), Some(account)) = (auth["access"].as_str(), auth["account"].as_str()) else {
        return false;
    };
    let Ok(response) = client
        .get(&provider.usage_url)
        .timeout(Duration::from_secs(5))
        .bearer_auth(access)
        .header("ChatGPT-Account-Id", account)
        .header("Accept", "application/json")
        .header("User-Agent", "codex-cli")
        .send()
        .await
    else {
        return false;
    };
    let Ok(data) = super::json_response(response).await else {
        return false;
    };
    if !is_free_plan(data["plan_type"].as_str()) {
        return false;
    }
    if !is_free_plan(auth["plan"].as_str())
        && let Some(local_id) = auth["_local_id"].as_str().filter(|s| !s.is_empty())
    {
        let mut after = auth.clone();
        after["plan"] = "free".into();
        let _ = (provider.services)(
            "auth.set".into(),
            json!({"id": local_id, "before": auth, "after": after}),
        )
        .await;
    }
    true
}

#[allow(clippy::too_many_arguments)]
async fn classify_signaling_failure(
    provider: &ChatGpt,
    client: &reqwest::Client,
    auth: &Value,
    voice: &str,
    status: reqwest::StatusCode,
    retry: i64,
    payload: Option<Value>,
    meter: Option<&Arc<Meter>>,
) -> String {
    let code = status.as_u16();
    if let Some(f) = payload
        .as_ref()
        .and_then(|p| super::account_error::classify(code, p, retry))
    {
        if let Some(m) = meter
            && f.reason == "limit"
        {
            m.limit();
            m.finish_background();
        }
        return f.wire();
    }
    if code == 404
        && payload.as_ref().is_some_and(is_not_found_detail)
        && (is_free_plan(auth["plan"].as_str()) || probe_free_plan(provider, client, auth).await)
    {
        return super::account_error::Failure {
            reason: "access",
            retry: retry.clamp(1, 86400),
        }
        .wire();
    }
    if matches!(code, 400 | 404 | 422) {
        return format!("ChatGPT отклонил голос {voice} или параметры звонка ({status})");
    }
    format!("ChatGPT ответил HTTP {code}; причина не подтверждает проблему аккаунта")
}

fn audio_bitrate(sdp: &str) -> i32 {
    let mut in_audio = false;
    let mut bitrate = opus::SPEECH_BITRATE;
    let prefix = format!("a=fmtp:{AUDIO_PAYLOAD} ");
    for line in sdp.lines() {
        if let Some(media) = line.strip_prefix("m=") {
            in_audio = media.starts_with("audio ");
        } else if in_audio && let Some(params) = line.strip_prefix(&prefix) {
            for param in params.split(';') {
                if let Some((key, value)) = param.trim().split_once('=')
                    && key.trim().eq_ignore_ascii_case("maxaveragebitrate")
                    && let Ok(limit @ 6000..=510000) = value.trim().parse::<i32>()
                {
                    bitrate = bitrate.min(limit);
                }
            }
        }
    }
    bitrate
}

// Serialize PCM delivery with the interruption event: an already running IPC
// completes before the core clears playback; queued PCM belongs to an epoch.
struct Playout {
    epoch: tokio::sync::watch::Sender<u64>,
    delivery: tokio::sync::Mutex<()>,
}
impl Playout {
    fn new() -> Self {
        Self { epoch: tokio::sync::watch::channel(0).0, delivery: tokio::sync::Mutex::new(()) }
    }
    async fn interrupt(&self, services: &Callback, id: &str) {
        let _delivery = self.delivery.lock().await;
        self.epoch.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        emit(services, id, "speech_started", Value::Null).await;
    }
}

// RTP has no response ID. Fence known buffered/reordered packets only; an
// unseen higher sequence cannot be distinguished from the next reply here.
#[derive(Default)]
struct RtpSequenceFence {
    highest: Option<u16>,
    floor: Option<u16>,
}
impl RtpSequenceFence {
    fn observe(&mut self, sequence: u16) -> bool {
        if self.floor.is_some_and(|floor| sequence.wrapping_sub(floor) >= 32768) { return false; }
        if self.highest.is_none_or(|highest| sequence.wrapping_sub(highest) < 32768) {
            self.highest = Some(sequence);
        }
        true
    }
    fn interrupt(&mut self) -> Option<u16> {
        self.floor = self.highest.map(|highest| highest.wrapping_add(1));
        self.floor
    }
    fn played(&mut self, next: u16) {
        // Advance the fence with playout so a long call can wrap RTP sequence
        // numbers; clearing/rebuffering must never reopen the discarded range.
        if self.floor.is_some() { self.floor = Some(next); }
    }
}

async fn forward_audio(
    services: Callback,
    id: String,
    mut stop: tokio::sync::watch::Receiver<bool>,
    playout: Arc<Playout>,
    mut audio: tokio::sync::mpsc::Receiver<(u64, Vec<i16>)>,
) {
    let mut last_heard = None::<Instant>;
    while let Some((epoch, pcm)) = audio.recv().await {
        let delivery = tokio::select! {
            biased;
            _ = stop.changed() => break,
            delivery = playout.delivery.lock() => delivery,
        };
        if epoch != *playout.epoch.borrow() { continue; }
        // Avoid spending another IPC roundtrip on queued digital silence
        // after a scheduler stall. Keep a little headroom and all speech.
        if audio.len() >= 4 && pcm.iter().all(|v| v.unsigned_abs() < 96) {
            if *stop.borrow() { break; }
            continue;
        }
        let send = async {
            let now = Instant::now();
            if last_heard.is_none_or(|time| now.duration_since(time) >= Duration::from_millis(200))
                && pcm.iter().any(|v| v.unsigned_abs() > 400)
            {
                emit(&services, &id, "heard", Value::Null).await;
                last_heard = Some(now);
            }
            let data: Vec<u8> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
            emit(&services, &id, "audio", B64.encode(data).into()).await;
        };
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = send => {}
        }
        drop(delivery);
    }
}
struct Handler {gathered:Arc<tokio::sync::Notify>,services:Callback,id:Mutex<Option<String>>,meter:Mutex<Option<Arc<Meter>>>,stop:tokio::sync::watch::Receiver<bool>,conn_tx:tokio::sync::watch::Sender<u8>,track:AtomicBool,broken:AtomicBool,playout:Arc<Playout>}
impl Handler {
    fn claim(&self, id: String) { *self.id.lock().unwrap() = Some(id); }
    fn current_id(&self) -> Option<String> { self.id.lock().unwrap().clone() }
}
#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self,state:RTCIceGatheringState){if state==RTCIceGatheringState::Complete{self.gathered.notify_one();}}
    async fn on_ice_connection_state_change(&self,state:RTCIceConnectionState){
        if self.current_id().is_some() { eprintln!("chatgpt_voice_connect stage=ice state={state:?}"); }
    }
    async fn on_connection_state_change(&self,state:RTCPeerConnectionState){
        if self.current_id().is_some() { eprintln!("chatgpt_voice_connect stage=peer state={state:?}"); }
        match state {
            RTCPeerConnectionState::Connected => {
                let _ = self.conn_tx.send_if_modified(|s| if *s == 0 { *s = 1; true } else { false });
            }
            RTCPeerConnectionState::Failed|RTCPeerConnectionState::Closed => {
                self.broken.store(true,Ordering::Release);
                if let Some(m)=self.meter.lock().unwrap().as_ref(){m.finish_background();}
                let _ = self.conn_tx.send_replace(2);
                if let Some(id)=self.current_id(){emit(&self.services,&id,"closed",Value::Null).await;}
            }
            _ => {}
        }
    }
    async fn on_track(&self,track:Arc<dyn TrackRemote>){
        if track.kind().await!=RtpCodecKind::Audio || self.track.swap(true,Ordering::SeqCst){return;}
        let Some(id)=self.current_id() else {return;};
        let services=self.services.clone();let mut stop=self.stop.clone();let meter=self.meter.lock().unwrap().clone();
        let (audio, receiver) = tokio::sync::mpsc::channel(16);
        let playout = self.playout.clone();
        let mut interruption = playout.epoch.subscribe();
        tokio::spawn(forward_audio(services.clone(), id.clone(), stop.clone(), playout, receiver));
        tokio::spawn(async move {
            let mut decoder=match opus::Decoder::new(){Ok(d)=>d,Err(e)=>{emit(&services,&id,"error",e.into()).await;return;}};
            let mut packets=BTreeMap::<u16,Vec<u8>>::new();let mut expected=None;let mut due=None;let mut last=Instant::now();let mut frame=960;
            let mut epoch = *interruption.borrow_and_update();
            let mut fence = RtpSequenceFence::default();
            let mut target_buf = MIN_PLAYOUT_BUFFER;
            let mut rebuffering = true;
            let mut clean_streak = 0u32;
            let mut underruns = 0u32;
            let mut concealed = 0u32;
            let mut late = 0u32;
            let mut dropped = 0u32;
            let mut decoded = 0u32;
            let mut peak_gap = Duration::ZERO;
            loop {tokio::select!{
                biased;
                _=stop.changed()=>break,
                changed=interruption.changed()=>{
                    if changed.is_err() { break; }
                    epoch = *interruption.borrow_and_update();
                    packets.clear();
                    fence.interrupt();
                    // Reanchor on the first fresh packet. Do not conceal the gap
                    // between turns as lost speech from the cancelled stream.
                    expected = None;
                    due = None;
                    frame = 960;
                    rebuffering = true;
                    clean_streak = 0;
                    decoder = match opus::Decoder::new() {
                        Ok(decoder) => decoder,
                        Err(e) => { emit(&services, &id, "error", e.into()).await; break; }
                    };
                },
                event=track.poll()=>match event{
                    Some(TrackRemoteEvent::OnRtpPacket(packet))=>{
                        let sequence=packet.header.sequence_number;
                        if packet.payload.len()>65535{break;}
                        if !fence.observe(sequence) { late += 1; continue; }
                        let now=Instant::now();
                        if due.is_none() && now.duration_since(last) > STREAM_RESET_GAP {
                            expected = None;
                        }
                        let next=*expected.get_or_insert(sequence);
                        if sequence.wrapping_sub(next)>=32768{late+=1;continue;}
                        if due.is_some() && now.duration_since(last)<STREAM_RESET_GAP {
                            peak_gap=peak_gap.max(now.duration_since(last));
                        }
                        packets.insert(sequence,packet.payload.to_vec());
                        last=now;
                        if !packets.contains_key(&next) {
                            let earliest = packets.keys().min_by_key(|k| k.wrapping_sub(next)).copied();
                            if earliest.is_some_and(|e| e.wrapping_sub(next) > MAX_SEQ_JUMP) {
                                expected = earliest;
                            }
                        }
                        let target_frames = ((target_buf.as_millis() as usize) / 20).max(2);
                        if due.is_none(){
                            due=Some(now+target_buf);
                            rebuffering = true;
                        }
                        if rebuffering && packets.len() >= target_frames && due.is_some_and(|d| d > now) {
                            due = Some(now);
                        }
                        if packets.len()>64{
                            let cur = expected.unwrap_or(sequence);
                            if let Some(farthest)=packets.keys().max_by_key(|k|k.wrapping_sub(cur)).copied(){
                                packets.remove(&farthest);
                            }
                        }
                    },Some(TrackRemoteEvent::OnEnded)|None=>break,_=>{},
                },
                _=async {
                    if let Some(deadline) = due {
                        let grace = if expected.is_some_and(|next| !packets.contains_key(&next))
                            && (packets.is_empty() || packets.len() < 3)
                        {
                            LATE_PACKET_GRACE
                        } else {
                            Duration::ZERO
                        };
                        tokio::time::sleep_until(tokio::time::Instant::from_std(deadline + grace)).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }=>{
                    let now=Instant::now();
                    if packets.is_empty() {
                        rebuffering = true;
                        if now.duration_since(last) > STREAM_RESET_GAP {
                            due=None;
                            expected=None;
                        } else {
                            underruns += 1;
                            clean_streak = 0;
                            target_buf = (target_buf + REBUFFER_STEP).min(MAX_PLAYOUT_BUFFER);
                            due = None;
                        }
                        continue;
                    }
                    rebuffering = false;
                    let next=expected.unwrap();let packet=packets.remove(&next);let fec=packet.is_none() && packets.contains_key(&next.wrapping_add(1));
                    if packet.is_some() {
                        decoded += 1;
                        clean_streak += 1;
                        if clean_streak >= 500 && target_buf > MIN_PLAYOUT_BUFFER {
                            target_buf = target_buf.saturating_sub(Duration::from_millis(20)).max(MIN_PLAYOUT_BUFFER);
                            clean_streak = 0;
                        }
                    } else {
                        concealed += 1;
                        clean_streak = 0;
                    }
                    let input=packet.as_deref().or_else(||if fec{packets.get(&next.wrapping_add(1)).map(Vec::as_slice)}else{None});
                    let pcm=match decoder.decode(input,fec,if packet.is_some(){5760}else{frame}){Ok(p)=>p,Err(_)=>{emit(&services,&id,"error",json!("Повреждённый пакет Opus")).await;break;}};
                    if packet.is_some(){if let Some(m)=&meter{m.received(pcm.len());}}
                    frame=pcm.len().max(120);expected=Some(next.wrapping_add(1));
                    fence.played(next.wrapping_add(1));
                    // Keep the RTP playout clock anchored. Scheduling from `now` adds
                    // every timer's lateness to all subsequent packets and builds seconds of lag.
                    let elapsed = Duration::from_secs_f64(frame as f64 / 48_000.0);
                    let next_due = due.unwrap() + elapsed;
                    due = Some(if now.saturating_duration_since(next_due) > Duration::from_millis(120) {
                        now + elapsed
                    } else {
                        next_due
                    });
                    let target_frames = ((target_buf.as_millis() as usize) / 20).max(2);
                    if decoded > 5 && packets.len() > target_frames + 8 && pcm.iter().all(|v| v.unsigned_abs() < 150) {
                        due = Some(now);
                        continue;
                    }
                    if audio.try_send((epoch, pcm)).is_err() {
                        if audio.is_closed() { break; }
                        dropped += 1;
                    }
                },
            }}
            if decoded > 0 {
                eprintln!("ChatGPT: звук RTP: {decoded} пакетов, опоздали {late}, замаскировано пропусков {concealed}, добуферизаций {underruns} (буфер {} мс), очередь PCM пропустила {dropped}, интервал пакетов до {} мс", target_buf.as_millis(), peak_gap.as_millis());
            }
        });
    }
}
async fn log_receive_stats(pc: &dyn PeerConnection) {
    use rtc::statistics::{StatsSelector, report::RTCStatsReportEntry as Entry};

    let protocol = if let Some(sctp) = pc.sctp().await {
        sctp.transport().ice_transport().get_selected_candidate_pair().await
            .ok().flatten().map(|pair| pair.remote().protocol)
    } else {
        None
    }.unwrap_or_default();
    let report = pc.get_stats(Instant::now(), StatsSelector::None).await;
    for entry in report.iter() {
        let Entry::InboundRtp(stats) = entry else { continue };
        let rtp = &stats.received_rtp_stream_stats;
        if rtp.rtp_stream_stats.kind != RtpCodecKind::Audio || rtp.packets_received == 0 {
            continue;
        }
        eprintln!(
            "ChatGPT: WebRTC audio transport={protocol} received={} lost={} discarded={}",
            rtp.packets_received, rtp.packets_lost, stats.packets_discarded
        );
    }
}

struct ConnectedRtc {
    playout: Arc<Playout>,
    dot: Option<dot::Call>,
    requested_model: &'static str,
    pc: Arc<dyn PeerConnection>,
    track: Arc<TrackLocalStaticSample>,
    dc: Arc<dyn DataChannel>,
    bitrate: i32,
    guard: Guard,
    t_dtls: Duration,
    attach_rx: Option<tokio::sync::watch::Receiver<Option<Result<(), String>>>>,
    stop: tokio::sync::watch::Sender<bool>,
    receiver: tokio::sync::watch::Receiver<bool>,
}

// Count only transport types, not candidate addresses, SDP or user data.
fn candidate_counts(answer: &str) -> (usize, usize) {
    let mut counts = (0, 0);
    for line in answer.lines().filter(|line| line.starts_with("a=candidate:")) {
        match line.split_ascii_whitespace().nth(2) {
            Some(p) if p.eq_ignore_ascii_case("tcp") => counts.0 += 1,
            Some(p) if p.eq_ignore_ascii_case("udp") => counts.1 += 1,
            _ => {}
        }
    }
    counts
}

#[cfg(test)]
#[test]
fn candidate_counts_ignores_addresses_and_non_candidates() {
    assert_eq!(candidate_counts("a=candidate:1 1 TCP 123 192.0.2.1 443 typ host\r\na=candidate:2 1 udp 123 192.0.2.2 9999 typ host\r\na=other: tcp "), (1, 1));
    assert_eq!(candidate_counts("a=candidate:1 1 UDP 123 192.0.2.1 443 typ host"), (0, 1));
}

// webrtc 0.21.1 parses inline SDP candidates, but only add_ice_candidate
// queues an outbound TCP connect for passive candidates. Re-submit each
// usable endpoint once (audio/data m-lines may carry duplicate candidates).
fn passive_tcp_candidates(answer: &str) -> Vec<rtc::peer_connection::transport::RTCIceCandidateInit> {
    use rtc::ice::{candidate::unmarshal_candidate, tcp_type::TcpType};
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    for line in answer.lines().filter_map(|line| line.strip_prefix("a=candidate:")) {
        let Ok(candidate) = unmarshal_candidate(line) else { continue };
        if candidate.network_type() != rtc::ice::network_type::NetworkType::Tcp4
            || candidate.tcp_type() != TcpType::Passive { continue; }
        let Ok(ip) = candidate.address().parse::<std::net::Ipv4Addr>() else { continue };
        if candidate.port() == 0 || !seen.insert((ip, candidate.port())) { continue; }
        result.push(rtc::peer_connection::transport::RTCIceCandidateInit {
            candidate: format!("candidate:{line}"),
            ..Default::default()
        });
    }
    result
}

#[cfg(test)]
#[test]
fn passive_tcp_candidates_ignore_active_udp_and_duplicate_endpoints() {
    let answer = concat!(
        "a=candidate:1 1 TCP 123 192.0.2.1 443 typ host tcptype passive\r\n",
        "a=candidate:2 1 tcp 122 192.0.2.1 443 typ host tcptype passive\r\n",
        "a=candidate:3 1 tcp 123 192.0.2.1 9 typ host tcptype active\r\n",
        "a=candidate:4 1 udp 123 192.0.2.2 9999 typ host\r\n",
        "a=candidate:5 1 tcp 123 192.0.2.3 8443 typ host tcptype passive\r\n"
    );
    let candidates=passive_tcp_candidates(answer);
    assert_eq!(candidates.len(),2);
    assert!(candidates.iter().all(|c| c.candidate.contains("tcptype passive")));
}

// Inline SDP alone does not start outbound ICE-TCP. A network that advertises
// UDP may still drop it (for example, on a router upstream of the station).
fn tcp_checks(answer: &str, tcp_only: bool) -> Result<Vec<rtc::peer_connection::transport::RTCIceCandidateInit>, String> {
    let checks = passive_tcp_candidates(answer);
    if tcp_only && checks.is_empty() {
        return Err("Для звонка нужен TCP, но ChatGPT не предложил подходящее TCP-подключение".into());
    }
    Ok(checks)
}

#[test]
fn mixed_ice_queues_tcp_even_if_udp_is_advertised() {
    let udp = "a=candidate:1 1 UDP 123 192.0.2.2 9999 typ host\r\n";
    let both = format!("{udp}a=candidate:2 1 TCP 122 192.0.2.1 443 typ host tcptype passive\r\n");
    assert_eq!(tcp_checks(&both, false).unwrap().len(), 1);
    assert_eq!(tcp_checks(&both, true).unwrap().len(), 1);
    assert!(tcp_checks(udp, false).unwrap().is_empty());
    assert!(tcp_checks(udp, true).is_err());
}

async fn connect_rtc_call(
    provider: &ChatGpt,
    id: &str,
    voice: &str,
    thread: &str,
    instructions: &str,
    claim_call_id: Option<&str>,
    dot_id: Option<&str>,
    auth: &Value,
    meter: Option<&Arc<Meter>>,
    t0: Instant,
) -> Result<ConnectedRtc, String> {
    let network = (provider.services)("network".into(), json!({})).await?;
    if let Some(error) = network["error"].as_str() {
        return Err(error.into());
    }
    let (peer, peer_source) = match provider.take_standby(&network) {
        Some(peer) => (peer, "standby"),
        None => (StandbyPeer::build(&provider.services, network.clone()).await?, "cold"),
    };
    let t_peer = t0.elapsed();
    let mut peer = peer;
    let StandbyInner {
        runtime,
        tcp_only,
        pc,
        track,
        dc,
        offer,
        handler,
        mut conn_rx,
        stop,
        stop_rx: receiver,
        ..
    } = peer.0.take().unwrap();
    let guard = Guard(Some(pc.clone()));
    if let Some(claim_id) = claim_call_id {
        handler.claim(claim_id.to_owned());
    } else {
        handler.track.store(true, Ordering::SeqCst);
    }
    if let Some(m) = meter {
        *handler.meter.lock().unwrap() = Some(m.clone());
    }
    runtime.arm();
    let access = auth["access"].as_str().ok_or("Нет токена")?;
    let account = auth["account"].as_str().ok_or("Нет аккаунта")?;
    let client = provider.client_for(&network)?;
    let dot_target = dot_id.map(|id| dot::root(account, id)).transpose()?;
    let make_post = |url: &str, account_id: &str| {
        #[cfg(test)]
        let url = if provider.call_url.starts_with("http://127.0.0.1:") {
            url.replacen("https://chatgpt.com", provider.call_url.trim_end_matches("/call"), 1)
        } else { url.to_string() };
        client.post(url).bearer_auth(access).header("ChatGPT-Account-ID", account_id)
    };
    let post = |url: &str| make_post(url, account);
    let dot_post = |url: &str| {
        let acct = dot_target.as_ref().map_or(account, |(owner, _)| owner.as_str());
        make_post(url, acct)
            .header("Originator", "Codex Browser")
            .header("X-Openai-Web-Frontend", "codex_webview")
            .header("OAI-Language", "ru-RU")
    };
    let send = |model| {
        let session = json!({
            "model": model,
            "instructions": instructions,
            "audio": {"output": {"voice": voice}},
            "delegation": {"type": "client"},
            "initial_items": [{"type": "message", "role": "developer", "content": [{"type": "input_text", "text": instructions}]}]
        });
        post(&provider.call_url)
            .header("OpenAI-Alpha", "quicksilver=v2")
            .header("session-id", thread)
            .header("thread-id", thread)
            .header("x-session-id", id)
            .header("originator", "codex_cli_rs")
            .json(&json!({"sdp": offer, "session": session}))
            .send()
    };
    let mut requested_model = LIVE_11;
    let mut response = if let Some((_, root)) = &dot_target {
        requested_model = "chatgpt-dot";
        dot_post(root).timeout(Duration::from_secs(12))
            .json(&json!({"instant_connect": true, "sdp": offer})).send().await
    } else {
        send(requested_model).await
    }.map_err(|e| {
        let detail = super::net_error("Не создать звонок ChatGPT", &e);
        eprintln!("chatgpt_voice_connect stage=signaling outcome=network_error proxy={} tcp_only={tcp_only}", runtime.proxied());
        detail
    })?;
    if dot_target.is_some() && !response.status().is_success() {
        let code = response.status().as_u16();
        if matches!(code, 401 | 403 | 404) {
            return Err(format!("Dot недоступен (HTTP {code}) — проверьте аккаунт ChatGPT и ID Dot"));
        }
        return Err(format!("Dot недоступен (HTTP {code})"));
    }
    if dot_target.is_none() && matches!(response.status().as_u16(), 400 | 404 | 422) {
        let (status, retry, payload) = super::account_error::read_body(response).await;
        if !payload.as_ref().is_some_and(is_rejected_model) {
            return Err(if claim_call_id.is_some() {
                classify_signaling_failure(
                    provider, &client, auth, voice, status, retry, payload, meter,
                )
                .await
            } else {
                format!("ChatGPT отклонил голос {voice} или параметры звонка ({status})")
            });
        }
        requested_model = LIVE_1;
        response = send(requested_model).await.map_err(|e| {
            eprintln!("chatgpt_voice_connect stage=signaling_fallback outcome=network_error proxy={} tcp_only={tcp_only}", runtime.proxied());
            super::net_error("Не создать резервный звонок ChatGPT", &e)
        })?;
    }
    if !response.status().is_success() {
        if claim_call_id.is_none() {
            return Err(super::account_error::rejected(response).await);
        }
        let (status, retry, payload) = super::account_error::read_body(response).await;
        return Err(classify_signaling_failure(
            provider, &client, auth, voice, status, retry, payload, meter,
        )
        .await);
    }
    let mut dot = dot_target.as_ref().map(|(_, root)| dot::Call::bind(root, &response, dot_post)).transpose()?;
    let mut attach_rx = None;
    if let Some(call) = dot.as_mut() {
        let (attach_tx, rx) = tokio::sync::watch::channel(None);
        call.spawn_attach(move |res| async move {
            let _ = attach_tx.send_replace(Some(res));
        });
        attach_rx = Some(rx);
    }
    let answer = response.text().await.map_err(|_| "Нет ответа SDP")?;
    if dot.is_some() && !answer.starts_with("v=0") { return Err("Dot не вернул описание звонка".into()); }
    if answer.len() > 1024 * 1024 {
        return Err("Слишком большой SDP".into());
    }
    let t_http = t0.elapsed();
    let (tcp_candidates, udp_candidates) = candidate_counts(&answer);
    eprintln!("chatgpt_voice_connect stage=signaling outcome=ok proxy={} tcp_only={tcp_only} tcp_candidates={tcp_candidates} udp_candidates={udp_candidates}", runtime.proxied());
    let passive_candidates = if network["voice_transport"] == "udp" {
        if udp_candidates == 0 {
            return Err("[rtc_ice_dtls] ChatGPT не предложил UDP-подключение".into());
        }
        Vec::new()
    } else {
        tcp_checks(&answer, tcp_only)?
    };
    let bitrate = audio_bitrate(&answer);
    if claim_call_id.is_some() {
        eprintln!(
            "ChatGPT: Opus, микрофон 16 кГц моно, целевой битрейт {} кбит/с, ответ 48 кГц",
            bitrate / 1000
        );
    }
    pc.set_remote_description(RTCSessionDescription::answer(answer).map_err(|e| e.to_string())?)
        .await
        .map_err(|e| e.to_string())?;
    let offered = passive_candidates.len();
    let mut queued = 0;
    for candidate in passive_candidates {
        if pc.add_ice_candidate(candidate).await.is_ok() {
            queued += 1;
        }
    }
    eprintln!("chatgpt_voice_connect stage=tcp_ice offered={offered} queued={queued}");
    if tcp_only && queued == 0 {
        return Err("[rtc_ice_dtls] Не удалось активировать TCP ICE".into());
    }
    let connected = tokio::time::timeout(Duration::from_secs(12), async {
        let state = *conn_rx
            .wait_for(|&s| s != 0)
            .await
            .map_err(|_| "Канал ChatGPT закрылся".to_string())?;
        if state == 1 {
            Ok(())
        } else {
            Err("Канал ChatGPT закрылся".to_string())
        }
    }).await;
    let (attempts, successes, failures, timeouts) = runtime.tcp_diagnostics();
    let outcome = match &connected { Ok(Ok(())) => "ok", Ok(Err(_)) => "closed", Err(_) => "timeout" };
    eprintln!("chatgpt_voice_connect stage=ice_dtls outcome={outcome} proxy={} tcp_only={tcp_only} socks_attempts={attempts} socks_successes={successes} socks_failures={failures} socks_timeouts={timeouts}", runtime.proxied());
    if !matches!(&connected, Ok(Ok(()))) {
        if runtime.proxied() && tcp_only && attempts > 0 && successes == 0 && failures + timeouts == attempts {
            return Err("ошибка VPN-прокси: не удалось открыть TCP ICE через SOCKS".into());
        }
        return Err("[rtc_ice_dtls] Голосовой канал ChatGPT не установился".into());
    }
    let t_dtls = t0.elapsed();
    let tag = if claim_call_id.is_some() { "ChatGPT" } else { "ChatGPT (STT)" };
    eprintln!(
        "{tag}: open breakdown: peer={}ms ({peer_source}) http={}ms dtls={}ms total={}ms",
        t_peer.as_millis(),
        (t_http - t_peer).as_millis(),
        (t_dtls - t_http).as_millis(),
        t_dtls.as_millis()
    );
    Ok(ConnectedRtc {
        playout: handler.playout.clone(),
        dot,
        requested_model,
        pc,
        track,
        dc,
        bitrate,
        guard,
        t_dtls,
        attach_rx,
        stop,
        receiver,
    })
}

impl RtcVoice {
    pub async fn transcribe(provider: &ChatGpt, params: &Value) -> Result<Value, String> {
        let audio_b64 = params["audio"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Пустые данные аудио")?;
        let raw = B64
            .decode(audio_b64)
            .map_err(|_| "Некорректные данные аудио base64".to_string())?;
        if raw.is_empty() || raw.len() > 4 * 1024 * 1024 {
            return Err("Размер голосового сообщения: от 1 байта до 4 МБ".into());
        }
        let fmt = params["format"].as_str().unwrap_or("ogg").trim().to_ascii_lowercase();
        let pcm16k = match fmt.as_str() {
            "ogg" | "oga" | "opus" => super::ogg::decode_ogg_opus_to_pcm16k(&raw)?,
            "wav" => super::ogg::decode_wav_to_pcm16k(&raw)?,
            _ => return Err("Подписка ChatGPT расшифровывает только OGG/Opus и WAV".into()),
        };

        let voice = selected_voice(&params["voice"]).unwrap_or("cove");
        let lang = params["language"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let mut instructions =
            String::from("Слушай аудио пользователя. Ответь одним коротким словом «ок». Ничего не делегируй.");
        if let Some(lang) = lang {
            instructions.push_str(&format!(" Язык речи пользователя: {lang}."));
        }

        static NEXT_TRANSCRIBE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let t0 = Instant::now();
        let seq = NEXT_TRANSCRIBE_ID.fetch_add(1, Ordering::Relaxed);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let fallback_id = format!("stt-{ts:x}-{seq}");
        let id = params["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .unwrap_or(&fallback_id);
        let auth = provider.token_available().await?;
        let scoped_thread = format!(
            "{}-{}",
            auth["_local_id"].as_str().unwrap_or("legacy"),
            id.chars().take(90).collect::<String>()
        );
        let mut conn = connect_rtc_call(
            provider,
            id,
            voice,
            &scoped_thread,
            &instructions,
            None,
            None,
            &auth,
            None,
            t0,
        )
        .await?;

        let overall = Duration::from_secs(((pcm16k.len() / 16000) as u64 + 25).clamp(25, 85));
        let audio_done = Arc::new(AtomicBool::new(false));
        let audio_done_at: Arc<Mutex<Option<Instant>>> = Arc::default();
        let mut feeder: Option<tokio::task::JoinHandle<()>> = None;

        let bitrate = conn.bitrate;
        let track = conn.track.clone();
        let receiver = conn.receiver.clone();
        let pcm_shared = Arc::new(pcm16k);

        let start_feeder = |feeder: &mut Option<tokio::task::JoinHandle<()>>| {
            if feeder.is_some() {
                return;
            }
            let track = track.clone();
            let mut receiver = receiver.clone();
            let pcm = pcm_shared.clone();
            let audio_done = audio_done.clone();
            let audio_done_at = audio_done_at.clone();
            *feeder = Some(tokio::spawn(async move {
                let Ok(mut encoder) = opus::Encoder::with_bitrate(bitrate) else {
                    audio_done.store(true, Ordering::Release);
                    *audio_done_at.lock().unwrap() = Some(Instant::now());
                    return;
                };
                let mut tick = tokio::time::interval(Duration::from_millis(20));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let silence = [0i16; 320];

                for _ in 0..10 {
                    tokio::select! {
                        _ = receiver.changed() => return,
                        _ = tick.tick() => {
                            let Ok(pkt) = encoder.encode(&silence) else { return };
                            if track.write_sample(AUDIO_SSRC, AUDIO_PAYLOAD, &rtc::media::Sample {
                                data: pkt.into(),
                                duration: Duration::from_millis(20),
                                ..rtc::media::Sample::new(Instant::now())
                            }, &[]).await.is_err() {
                                return;
                            }
                        }
                    }
                }

                let total_chunks = pcm.len().div_ceil(320);
                for idx in 0..total_chunks {
                    tokio::select! {
                        _ = receiver.changed() => return,
                        _ = tick.tick() => {
                            let start = idx * 320;
                            let end = (start + 320).min(pcm.len());
                            let mut frame = [0i16; 320];
                            frame[..end - start].copy_from_slice(&pcm[start..end]);
                            let Ok(pkt) = encoder.encode(&frame) else { return };
                            if track.write_sample(AUDIO_SSRC, AUDIO_PAYLOAD, &rtc::media::Sample {
                                data: pkt.into(),
                                duration: Duration::from_millis(20),
                                ..rtc::media::Sample::new(Instant::now())
                            }, &[]).await.is_err() {
                                return;
                            }
                        }
                    }
                }

                audio_done.store(true, Ordering::Release);
                *audio_done_at.lock().unwrap() = Some(Instant::now());

                loop {
                    tokio::select! {
                        _ = receiver.changed() => break,
                        _ = tick.tick() => {
                            let Ok(pkt) = encoder.encode(&silence) else { break };
                            if track.write_sample(AUDIO_SSRC, AUDIO_PAYLOAD, &rtc::media::Sample {
                                data: pkt.into(),
                                duration: Duration::from_millis(20),
                                ..rtc::media::Sample::new(Instant::now())
                            }, &[]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }));
        };

        let work = async {
            let mut dc_opened = false;
            let dc_deadline = tokio::time::sleep(Duration::from_secs(10));
            tokio::pin!(dc_deadline);
            let mut check = tokio::time::interval(Duration::from_millis(100));
            let mut transcript = String::new();
            let mut input = UserTranscripts::default();
            let mut committed = 0;
            let mut transcript_completed = false;
            let mut last_transcript_at: Option<Instant> = None;
            let mut response_started_at: Option<Instant> = None;
            let mut session_error: Option<String> = None;

            loop {
                tokio::select! {
                    biased;
                    _ = &mut dc_deadline, if !dc_opened => {
                        session_error = Some("Канал ChatGPT не открылся вовремя".into());
                        break;
                    }
                    _ = check.tick() => {
                        if let Some(done_at) = *audio_done_at.lock().unwrap() {
                            let has_text = !transcript.trim().is_empty();
                            if transcript_completed && has_text {
                                break;
                            }
                            if has_text && (
                                response_started_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(600))
                                || last_transcript_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(1600))
                            ) {
                                break;
                            }
                            if done_at.elapsed() >= Duration::from_secs(9) {
                                break;
                            }
                        }
                    }
                    event = conn.dc.poll() => match event {
                        Some(DataChannelEvent::OnOpen) => {
                            if !dc_opened {
                                dc_opened = true;
                                start_feeder(&mut feeder);
                            }
                        }
                        Some(DataChannelEvent::OnMessage(message)) => {
                            if !dc_opened {
                                dc_opened = true;
                                start_feeder(&mut feeder);
                            }
                            if message.data.len() > 4 * 1024 * 1024 {
                                break;
                            }
                            let Ok(ev) = serde_json::from_slice::<Value>(&message.data) else {
                                continue;
                            };
                            let kind = ev["type"].as_str().unwrap_or("");
                            if let Some(piece) = input.read(kind, &ev) {
                                let text = match piece {
                                    UserText::Part(text) => text,
                                    UserText::Final(text) => {
                                        if !text.trim().is_empty() { transcript.truncate(committed); }
                                        text.trim()
                                    }
                                };
                                if !text.is_empty() {
                                    if committed > 0 && transcript.len() == committed
                                        && !text.starts_with(char::is_whitespace) && !transcript.ends_with(char::is_whitespace)
                                    {
                                        transcript.push(' ');
                                    }
                                    transcript.push_str(text);
                                    last_transcript_at = Some(Instant::now());
                                }
                                // Файл может содержать несколько реплик. turn.done завершает
                                // одну из них, а completed — расшифровку всей записи.
                                transcript_completed = kind.ends_with(".completed");
                                if matches!(piece, UserText::Final(_)) {
                                    committed = transcript.len();
                                    if transcript_completed && audio_done.load(Ordering::Acquire) && !transcript.trim().is_empty() { break; }
                                }
                                continue;
                            }
                            match kind {
                                "session.output_transcript.delta"
                                | "output_transcript.delta"
                                | "session.output_transcript.added"
                                | "output_transcript.added"
                                | "response.done"
                                | "response.output_item.added"
                                | "response.created"
                                | "response.output_audio_transcript.delta" => {
                                    response_started_at.get_or_insert(Instant::now());
                                }
                                "session.closed" => break,
                                "error" => {
                                    let detail = ev["error"]["message"]
                                        .as_str()
                                        .or_else(|| ev["error"]["code"].as_str())
                                        .unwrap_or("Ошибка расшифровки речи ChatGPT");
                                    session_error = Some(detail.chars().take(240).collect());
                                    break;
                                }
                                _ => {}
                            }
                        }
                        Some(DataChannelEvent::OnClose) | None => break,
                        _ => {}
                    }
                }
            }

            if let Some(err) = session_error {
                return Err(err);
            }
            let clean = transcript.trim().to_string();
            if clean.is_empty() {
                Err("Речь не распознана (ChatGPT не вернул расшифровку)".into())
            } else {
                Ok(json!({"text": clean}))
            }
        };

        let result = tokio::time::timeout(overall, work)
            .await
            .unwrap_or_else(|_| Err("Время расшифровки через ChatGPT истекло".into()));

        let _ = conn.stop.send_replace(true);
        if let Some(f) = feeder.take() {
            f.abort();
            let _ = f.await;
        }
        conn.guard.0.take();
        let _ = conn.pc.close().await;
        result
    }

    #[cfg(test)]
    pub async fn open(provider: &ChatGpt, params: &Value) -> Result<Arc<Self>, String> {
        Self::open_auth(provider, params, provider.token().await?).await
    }

    pub async fn open_auth(provider: &ChatGpt, params: &Value, auth: Value) -> Result<Arc<Self>, String> {
        let t0 = Instant::now();
        let id = params["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or("Неверный ID звонка")?
            .to_string();
        let voice = selected_voice(&params["profile"]["voice"])?;
        let instructions = params["instructions"].as_str().unwrap_or("");
        let thread = params["profile"]["thread"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .unwrap_or(&id);
        let scoped_thread = format!(
            "{}-{}",
            auth["_local_id"].as_str().unwrap_or("legacy"),
            thread.chars().take(90).collect::<String>()
        );
        let meter = Meter::new(provider.services.clone(), &auth, &id);
        let mut conn = connect_rtc_call(
            provider,
            &id,
            voice,
            &scoped_thread,
            instructions,
            Some(&id),
            params["profile"]["dot_id"].as_str(),
            &auth,
            Some(&meter),
            t0,
        )
        .await?;
        meter.start();
        meter.background();
        let requested_model = conn.requested_model;
        let bitrate = conn.bitrate;
        let t_dtls = conn.t_dtls;
        let pc = conn.pc;
        let track = conn.track;
        let dc = conn.dc;
        let receiver = conn.receiver;
        let ssrc = AUDIO_SSRC;
        let is_dot = conn.dot.is_some();
        let (dc_tx,dc_state)=tokio::sync::watch::channel(u8::from(is_dot));
        let (ready_tx,session_ready)=tokio::sync::watch::channel(false);
        let pending=Arc::new(Mutex::new(Vec::<i16>::new()));let mut receiver_feed=receiver.clone();let feed=pending.clone();let services=provider.services.clone();let feed_id=id.clone();
        let feed_meter=meter.clone();
        let feeder=tokio::spawn(async move{
            let mut encoder=match opus::Encoder::with_bitrate(bitrate){Ok(e)=>e,Err(e)=>{emit(&services,&feed_id,"error",e.into()).await;return;}};
            let mut mic = super::mic::MicClock::new();
            let mut tick=tokio::time::interval(Duration::from_millis(20));tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {tokio::select!{_=receiver_feed.changed()=>break,_=tick.tick()=>{
                let pcm = mic.take(&mut feed.lock().unwrap());
                let packet=match encoder.encode(&pcm){Ok(p)=>p,Err(_)=>break};
                if track.write_sample(ssrc,AUDIO_PAYLOAD,&rtc::media::Sample{data:packet.into(),duration:Duration::from_millis(20),..rtc::media::Sample::new(Instant::now())},&[]).await.is_err(){break;}
                feed_meter.sent(20);
            }}}
            if mic.skipped_zero_samples > 0 {
                eprintln!("ChatGPT: очередь микрофона догнана, выброшено {} мс тишины (порог тишины {:.0})", mic.skipped_zero_samples / 16, mic.quiet_level);
            }
        });
        let mut events_stop=receiver.clone();let channel=dc.clone();let services=provider.services.clone();let event_id=id.clone();let event_auth=auth.clone();
        let event_meter=meter.clone();
        let playout=conn.playout.clone();
        let reader=tokio::spawn(async move{
            let mut work=tokio::task::JoinSet::new();let mut seen=std::collections::HashSet::new();
            let mut dc_opened=is_dot;
            let mut logged_ready=false;
            let mut input = UserTranscripts::default();
            let dc_deadline=tokio::time::sleep(Duration::from_secs(10));
            tokio::pin!(dc_deadline);
            loop{tokio::select!{
                biased;_=events_stop.changed()=>break,
                _=work.join_next(),if !work.is_empty()=>{},
                _=&mut dc_deadline,if !dc_opened=>break,
                event=channel.poll()=>match event{
                    Some(DataChannelEvent::OnOpen)=>{
                        if !dc_opened {
                            dc_opened=true;
                            let _=dc_tx.send_replace(1);
                            eprintln!("ChatGPT: oai-events открыт через {}ms после DTLS ({}ms всего)",t0.elapsed().saturating_sub(t_dtls).as_millis(),t0.elapsed().as_millis());
                        }
                    },
                    Some(DataChannelEvent::OnMessage(message))=>{
                        if !dc_opened {
                            dc_opened=true;
                            let _=dc_tx.send_replace(1);
                        }
                        if message.data.len()>4*1024*1024{break;}let Ok(event)=serde_json::from_slice::<Value>(&message.data)else{continue;};let _=ready_tx.send_replace(true);let kind=event["type"].as_str().unwrap_or("");let text=event["item"]["text"].as_str().or_else(||event["delta"].as_str()).unwrap_or("");
                        if let Some(piece) = input.read(kind, &event) {
                            match piece {
                                UserText::Part(text) if !text.is_empty() => emit(&services, &event_id, "user", text.into()).await,
                                UserText::Final(text) => emit_user_final(&services, &event_id, text).await,
                                _ => {}
                            }
                            continue;
                        }
                        match kind {
                            "session.started"|"session.created"|"session.updated"=>{
                                if !logged_ready && matches!(kind, "session.started" | "session.created") {
                                    logged_ready = true;
                                    eprintln!("ChatGPT: сессия готова ({kind}) через {}ms", t0.elapsed().as_millis());
                                }
                                if let Some(model)=event["session"]["model"].as_str().filter(|model|model.starts_with("gpt-live-") && model.len()<=80 && model.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'.'|b'_'))){
                                    emit(&services,&event_id,"model",model.into()).await;
                                }
                            },
                            "input_audio_buffer.speech_started"|"session.input_audio.speech_started"=>playout.interrupt(&services,&event_id).await,
                            "session.output_transcript.delta"|"output_transcript.delta"|"output_transcript.added"|"session.output_transcript.added"=>emit(&services,&event_id,"bot",text.into()).await,
                            "delegation.created"|"session.delegation.created"=>{
                                if is_dot { continue; }
                                let Some((delegation, task)) = take_delegation(&event, &mut seen) else { continue; };
                                if seen.len()>1024 || work.len()>=8{break;}
                                let services=services.clone();let id=event_id.clone();let dc=channel.clone();emit(&services,&id,"working",json!(1)).await;
                                work.spawn(async move{let answer=tokio::time::timeout(Duration::from_secs(55),(services)("voice.brain".into(),json!({"id":id,"task":task}))).await.unwrap_or_else(|_|Err("Бэкенд не ответил вовремя".into())).unwrap_or_else(|e|json!(format!("Не получилось: {e}")));
                                    let text=answer.as_str().unwrap_or("");for chunk in chunks(text,500){if dc.send_text(&json!({"type":"delegation.context.append","delegation_item_id":delegation,"channel":"speakable","content":[{"type":"input_text","text":chunk}]}).to_string()).await.is_err(){break;}}emit(&services,&id,"working",json!(-1)).await;});
                            },
                            "session.closed"=>break,
                            "error"=>{
                                let detail=event["error"]["message"].as_str().or_else(||event["error"]["code"].as_str()).unwrap_or("Ошибка голосовой сессии ChatGPT");
                                emit(&services,&event_id,"error",json!(detail.chars().take(240).collect::<String>())).await;
                                if let Some(f)=super::account_error::classify(0,&event,60){
                                    if f.reason=="limit"{event_meter.limit();}
                                    let _=(services)("accounts.failover".into(),json!({"before":event_auth,"reason":f.reason,"retry_s":f.retry,"scope":"voice","tried":[event_auth["_local_id"]]})).await;
                                    break;
                                }
                            },_=>{},
                        }
                    },Some(DataChannelEvent::OnClose)|None=>break,_=>{},
                }
            }}event_meter.finish_background();let _=dc_tx.send_replace(2);let _=ready_tx.send_replace(true);emit(&services,&event_id,"closed",Value::Null).await;
        });
        let dot = conn.dot;
        if let Some(mut rx) = conn.attach_rx {
            eprintln!(
                "ChatGPT: dot media_ready через {}ms после DTLS ({}ms всего)",
                t0.elapsed().saturating_sub(t_dtls).as_millis(),
                t0.elapsed().as_millis()
            );
            let attach_services = provider.services.clone();
            let attach_id = id.clone();
            let attach_stop = conn.stop.clone();
            tokio::spawn(async move {
                let res = {
                    rx.wait_for(|v| v.is_some()).await.ok().and_then(|g| g.clone())
                };
                if let Some(res) = res {
                    match res {
                        Ok(()) => {
                            eprintln!("ChatGPT: dot attach_ok через {}ms", t0.elapsed().as_millis());
                        }
                        Err(err) => {
                            eprintln!("ChatGPT: dot attach ошибка ({err}) через {}ms", t0.elapsed().as_millis());
                            emit(&attach_services, &attach_id, "error", err.into()).await;
                            let _ = attach_stop.send_replace(true);
                        }
                    }
                }
            });
        }
        conn.guard.0.take();
        Ok(Arc::new(Self{dot:Mutex::new(dot),is_dot,id,requested_model,meter,pc,dc,dc_state,session_ready,pending,overflow_samples:AtomicUsize::default(),stop:conn.stop,tasks:Mutex::new(vec![feeder,reader])}))
    }
    pub fn feed(&self,data:&str)->Result<(),String>{
        if data.len()>256*1024{return Err("Слишком большой кадр микрофона".into());}let bytes=B64.decode(data).map_err(|_|"Неверный PCM")?;if bytes.len()%2!=0{return Err("Неверный PCM".into());}
        let mut queue = self.pending.lock().unwrap();
        let remaining = (20 * 16_000usize).saturating_sub(queue.len());
        let dropped = (bytes.len() / 2).saturating_sub(remaining);
        if dropped > 0 { self.overflow_samples.fetch_add(dropped, Ordering::Relaxed); }
        queue.extend(bytes.chunks_exact(2).take(remaining).map(|b| i16::from_le_bytes([b[0], b[1]])));
        Ok(())
    }
    pub async fn say(&self,text:&str)->Result<(),String>{
        if self.is_dot { return Err("Dot поддерживает только голосовой разговор".into()); }
        let mut dc_state=self.dc_state.clone();
        let ready={
            let state=tokio::time::timeout(Duration::from_secs(10),dc_state.wait_for(|&s|s!=0)).await
                .map_err(|_|"Канал ChatGPT не открылся вовремя".to_string())?
                .map_err(|_|"Канал ChatGPT закрылся".to_string())?;
            *state
        };
        if ready!=1{return Err("Канал ChatGPT закрылся".into());}
        let mut session_ready = self.session_ready.clone();
        let _ = tokio::time::timeout(Duration::from_millis(800), session_ready.wait_for(|&r| r)).await;
        if *self.dc_state.borrow() != 1 {
            return Err("Канал ChatGPT закрылся".into());
        }
        for part in chunks(text,500){self.dc.send_text(&json!({"type":"session.context.append","channel":"speakable","content":[{"type":"input_text","text":part}]}).to_string()).await.map_err(|e|e.to_string())?;}
        Ok(())
    }
    pub async fn close(&self){
        let dropped = self.overflow_samples.swap(0, Ordering::Relaxed);
        if dropped > 0 { eprintln!("ChatGPT: переполнение очереди RTP, пропущено {dropped} отсчётов микрофона"); }
        log_receive_stats(self.pc.as_ref()).await;
        self.meter.finish();self.meter.flush().await;self.stop.send_replace(true);
        let dot = self.dot.lock().unwrap().take();
        if let Some(mut call) = dot { call.close().await; }
        let _=self.pc.close().await;let tasks=std::mem::take(&mut*self.tasks.lock().unwrap());for task in tasks{task.abort();let _=task.await;}
    }
}
impl Drop for RtcVoice{fn drop(&mut self){self.meter.finish_background();self.stop.send_replace(true);for task in self.tasks.lock().unwrap().drain(..){task.abort();}let pc=self.pc.clone();if let Ok(rt)=tokio::runtime::Handle::try_current(){rt.spawn(async move{let _=pc.close().await;});}}}
fn chunks(text:&str,max:usize)->Vec<&str>{let mut result=vec![];let mut rest=text;while !rest.is_empty(){let mut end=rest.len().min(max);while !rest.is_char_boundary(end){end-=1;}if end==0{end=rest.chars().next().unwrap().len_utf8();}result.push(&rest[..end]);rest=&rest[end..];}result}
#[cfg(test)]mod tests;

#[cfg(test)]
mod playout_tests {
    use super::*;

    #[test]
    fn interruption_fences_flushed_rtp_across_reordering_and_sequence_wrap() {
        let mut fence = RtpSequenceFence::default();
        assert_eq!(fence.interrupt(), None); // First user turn has no output to discard.
        for sequence in [65533, 65535, 65534] { assert!(fence.observe(sequence)); }
        assert_eq!(fence.interrupt(), Some(0));
        for sequence in [65533, 65534, 65535] { assert!(!fence.observe(sequence)); }
        assert!(fence.observe(0));
        fence.played(1);
        assert!(!fence.observe(0));
        assert!(fence.observe(1));
        assert_eq!(fence.interrupt(), Some(2));
        assert!(!fence.observe(1));
        assert!(fence.observe(2));
        // Keep progressing through more than the half-range of an RTP sequence.
        for sequence in 2..=40000 {
            assert!(fence.observe(sequence));
            fence.played(sequence.wrapping_add(1));
        }
        assert!(fence.observe(40001));
    }

    #[tokio::test]
    async fn interruption_orders_inflight_pcm_before_clear_and_discards_queued_epoch() {
        let playout = Arc::new(Playout::new());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let first = Arc::new(AtomicBool::new(true));
        let services: Callback = {
            let events = events.clone(); let entered = entered.clone();
            let release = release.clone();
            Arc::new(move |_, params| {
                let events = events.clone(); let entered = entered.clone();
                let release = release.clone(); let first = first.clone();
                Box::pin(async move {
                    if params["kind"] == "audio" && first.swap(false, Ordering::SeqCst) {
                        entered.notify_one();
                        release.notified().await;
                    }
                    events.lock().unwrap().push(params);
                    Ok(Value::Null)
                })
            })
        };
        let (_stop, stop) = tokio::sync::watch::channel(false);
        let (audio, receiver) = tokio::sync::mpsc::channel(16);
        audio.send((0, vec![1000])).await.unwrap();
        audio.send((0, vec![2000])).await.unwrap();
        let forward = tokio::spawn(forward_audio(services.clone(), "call".into(), stop, playout.clone(), receiver));
        entered.notified().await;
        let interruption = playout.interrupt(&services, "call");
        tokio::pin!(interruption);
        // Poll once to enqueue the delivery lock behind the in-flight callback.
        tokio::select! {
            biased;
            _ = &mut interruption => panic!("in-flight PCM must finish first"),
            _ = std::future::ready(()) => {}
        }
        release.notify_one();
        interruption.await;
        audio.send((1, vec![3000])).await.unwrap();
        drop(audio);
        forward.await.unwrap();
        let events = events.lock().unwrap();
        let delivered: Vec<_> = events.iter().filter(|event| event["kind"] != "heard").collect();
        assert_eq!(delivered.len(), 3);
        assert_eq!(delivered[0]["value"], B64.encode(1000i16.to_le_bytes()));
        assert_eq!(delivered[1]["kind"], "speech_started");
        assert_eq!(delivered[2]["value"], B64.encode(3000i16.to_le_bytes()));
    }

    #[tokio::test]
    async fn first_user_turn_and_repeated_interruptions_keep_the_next_reply() {
        let playout = Arc::new(Playout::new());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let services: Callback = {
            let events = events.clone();
            Arc::new(move |_, params| {
                let events = events.clone();
                Box::pin(async move { events.lock().unwrap().push(params); Ok(Value::Null) })
            })
        };
        playout.interrupt(&services, "call").await;
        playout.interrupt(&services, "call").await;
        let (_stop, stop) = tokio::sync::watch::channel(false);
        let (audio, receiver) = tokio::sync::mpsc::channel(16);
        for _ in 0..16 { audio.send((1, vec![2000])).await.unwrap(); }
        let forward = tokio::spawn(forward_audio(services, "call".into(), stop, playout, receiver));
        audio.send((2, vec![3000])).await.unwrap();
        drop(audio);
        forward.await.unwrap();
        let events = events.lock().unwrap();
        let audio: Vec<_> = events.iter().filter(|event| event["kind"] == "audio").collect();
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0]["value"], B64.encode(3000i16.to_le_bytes()));
    }
}
