//! One Classic utterance on a pinned plugin process connection.
use jarvis_plugin_sdk::{json, process::rpc::Peer, streaming_stt as sdk};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex, mpsc, oneshot, watch},
    time::{Instant, sleep_until},
};

// VAD counts voiced 20 ms frames. Microphone callbacks may end anywhere.
const VAD_SAMPLES: usize = sdk::RATE as usize / 50;

pub(super) struct VadFrames {
    partial: [i16; VAD_SAMPLES],
    used: usize,
}

impl VadFrames {
    pub(super) fn new() -> Self {
        Self {
            partial: [0; VAD_SAMPLES],
            used: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.used = 0;
    }

    /// VAD counts from the start of the frame, but echo starts at the
    /// first sample of the new packet. Zero means there is no new marker.
    pub(super) fn echo_span(&self, samples: usize) -> usize {
        if samples == 0 {
            return 0;
        }
        self.used.saturating_add(samples)
    }

    /// Borrow aligned frames directly. Only copy a frame split across callbacks.
    pub(super) fn next<'a, 'pcm: 'a>(&'a mut self, input: &mut &'pcm [i16]) -> Option<&'a [i16]> {
        if self.used == 0 && input.len() >= VAD_SAMPLES {
            let (frame, rest) = input.split_at(VAD_SAMPLES);
            *input = rest;
            return Some(frame);
        }
        let take = input.len().min(VAD_SAMPLES - self.used);
        let (part, rest) = input.split_at(take);
        *input = rest;
        self.partial[self.used..self.used + take].copy_from_slice(part);
        self.used += take;
        if self.used < VAD_SAMPLES {
            return None;
        }
        self.used = 0;
        Some(&self.partial)
    }
}

const QUEUE_BLOCKS: usize = 48;
const BLOCK: usize = sdk::MAX_FRAME_SAMPLES as usize;
// Leave at least half the queue for speech during a delayed audio handoff.
pub(super) const MAX_PREROLL: usize = QUEUE_BLOCKS * BLOCK / 2;
const OPEN_TIMEOUT: Duration = Duration::from_secs(2);
const FEED_TIMEOUT: Duration = Duration::from_secs(2);
const END_TIMEOUT: Duration = Duration::from_secs(4);
const CANCEL_TIMEOUT: Duration = Duration::from_millis(500);
pub(super) const FINAL_BUDGET: Duration = Duration::from_secs(5);
const DEADLINE: &str = Failure::Deadline.code();
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug)]
pub(super) enum Failure {
    Cancelled,
    Deadline,
    Disconnected,
    QueueOverflow,
    OpenFailed,
    InvalidOpenReply,
    InvalidFrame,
    FeedFailed,
    InvalidAck,
    EndFailed,
    InvalidFinal,
}

impl Failure {
    const fn code(self) -> &'static str {
        match self {
            Self::Cancelled => "stream_cancelled",
            Self::Deadline => "stream_deadline",
            Self::Disconnected => "stream_disconnected",
            Self::QueueOverflow => "stream_queue_overflow",
            Self::OpenFailed => "stream_open_failed",
            Self::InvalidOpenReply => "stream_invalid_open_reply",
            Self::InvalidFrame => "stream_invalid_frame",
            Self::FeedFailed => "stream_feed_failed",
            Self::InvalidAck => "stream_invalid_ack",
            Self::EndFailed => "stream_end_failed",
            Self::InvalidFinal => "stream_invalid_final",
        }
    }
}

#[derive(Clone, Copy)]
enum Status {
    Listening,
    Finishing(Instant),
    Stopped(Failure),
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Outcome {
    Final(String),
    Wav,
}

pub(super) enum Recognition {
    Stream { text: String, deadline: Instant },
    Other(Result<String, String>),
}

impl Recognition {
    pub(super) fn accept(self) -> Result<String, String> {
        match self {
            Self::Stream { deadline, .. } if Instant::now() >= deadline => Err(DEADLINE.into()),
            Self::Stream { text, .. } => Ok(text),
            Self::Other(result) => result,
        }
    }
}

#[derive(Default)]
pub(super) struct QueueStats {
    admitted: AtomicU64,
    pub(super) pending: AtomicU64,
    peak_pending: AtomicU64,
    pending_at_end: AtomicU64,
}

#[derive(Default)]
struct RpcStats {
    sent: u32,
    acknowledged: u32,
    calls: u32,
    first_ack_ms: Option<u128>,
}

#[derive(Default)]
pub(super) enum Candidate {
    #[default]
    Idle,
    Deferred,
    Active(Turn),
    Unavailable,
}

impl Candidate {
    /// A single voiced frame cannot displace a pending final.
    pub(super) fn should_open(&mut self, started: bool, confirmed: bool, pending: bool) -> bool {
        if started && pending {
            *self = Self::Deferred;
        }
        if matches!(self, Self::Deferred) {
            confirmed
        } else {
            started
        }
    }

    pub(super) fn take(&mut self) -> Option<Turn> {
        match std::mem::take(self) {
            Self::Active(turn) => Some(turn),
            _ => None,
        }
    }
}

// Owned by one Classic dialogue. Only a cleanly completed turn is reusable.
pub(super) type DialogueLink = Arc<Mutex<Option<crate::cloud_voice::Link>>>;

pub(super) struct Turn {
    tx: Option<mpsc::Sender<Vec<i16>>>,
    tail: Vec<i16>,
    min_chunk: usize,
    status: watch::Sender<Status>,
    result: oneshot::Receiver<Result<Outcome, Failure>>,
    queue: Arc<QueueStats>,
    max_pending: usize,
}

impl Turn {
    pub(super) fn openai(provider: crate::plugins::Runtime, key: String, link: DialogueLink) -> Self {
        // Late VAD confirmation can deliver an entire utterance in one callback.
        let max_pending = sdk::MAX_SAMPLES as usize;
        let (tx, rx) = mpsc::channel(max_pending.div_ceil(BLOCK) + 1);
        let (status, mut state) = watch::channel(Status::Listening);
        let (done, result) = oneshot::channel();
        let queue = Arc::new(QueueStats::default());
        let counters = queue.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let outcome = tokio::select! {
                biased;
                reason = stopped(&mut state) => Err(reason),
                result = openai_transcribe(provider, key, rx, &counters, link) => result,
            };
            let code = match &outcome { Ok(_) => "ok", Err(e) => e.code() };
            log::info!("Тайминг: OpenAI STT stream status={code} elapsed_ms={} input_ms={} peak_queue_ms={} queue_at_end_ms={}",
                started.elapsed().as_millis(), counters.admitted.load(Relaxed)/16,
                counters.peak_pending.load(Relaxed)/16, counters.pending_at_end.load(Relaxed)/16);
            let _ = done.send(outcome);
        });
        Self { tx: Some(tx), tail: Vec::new(), status, result, queue, min_chunk: 1, max_pending }
    }

    #[cfg(test)]
    fn new(peer: Peer, model: String, language: String) -> Self {
        Self::open(peer, model, language, Arc::default())
    }

    pub(super) fn open_cloud(
        context: Arc<super::Context>,
        engine: String,
        model: String,
    ) -> Self {
        let (tx, rx) = mpsc::channel(QUEUE_BLOCKS + 1);
        let (status, mut state) = watch::channel(Status::Listening);
        let (done, result) = oneshot::channel();
        let queue = Arc::new(QueueStats::default());
        let counters = queue.clone();
        tokio::spawn(async move {
            let outcome = tokio::select! {
                biased;
                reason = stopped(&mut state) => Err(reason),
                value = super::cloud_stt::run_cloud_stt(context, &engine, &model, rx, &counters) => value,
            };
            let outcome = if matches!(*state.borrow(), Status::Finishing(deadline) if Instant::now() >= deadline)
            {
                Err(Failure::Deadline)
            } else {
                outcome
            };
            let outcome = match outcome {
                Err(reason) if !matches!(reason, Failure::Cancelled) => {
                    log::warn!("потоковый STT ({engine}/{model}): {}, переключаюсь на обычный запрос", reason.code());
                    Ok(Outcome::Wav)
                }
                other => other,
            };
            let label = match &outcome {
                Ok(Outcome::Wav) => "fallback_wav",
                Ok(Outcome::Final(text)) if text.is_empty() => "silence",
                Ok(Outcome::Final(_)) => "final",
                Err(reason) => reason.code(),
            };
            let _ = done.send(outcome);
            log::debug!("Classic cloud streaming STT ({engine}/{model}): outcome={label}");
        });
        Self {
            tx: Some(tx),
            tail: Vec::new(),
            min_chunk: 1600, max_pending: QUEUE_BLOCKS * BLOCK,
            status,
            result,
            queue,
        }
    }

    pub(super) fn open(
        peer: Peer,
        model: String,
        language: String,
        serial: Arc<Mutex<()>>,
    ) -> Self {
        // The first and last frames may both be partial.
        let (tx, rx) = mpsc::channel(QUEUE_BLOCKS + 1);
        let (status, mut state) = watch::channel(Status::Listening);
        let (done, result) = oneshot::channel();
        let queue = Arc::new(QueueStats::default());
        let counters = queue.clone();
        let id = NEXT_SESSION.fetch_add(1, Relaxed);
        let started = Instant::now();
        tokio::spawn(async move {
            let mut stats = RpcStats::default();
            // An older turn holds this lock through its bounded Cancel. An
            // aborted waiter never opens a session or sends a Cancel.
            let guard = tokio::select! {
                biased;
                reason = stopped(&mut state) => Err(reason),
                _ = peer.closed() => Err(Failure::Disconnected),
                guard = serial.lock() => Ok(guard),
            };
            let outcome = match &guard {
                Ok(_) => {
                    let offer = sdk::Open {
                        session: id,
                        version: sdk::VERSION,
                        format: sdk::Format::PcmS16le,
                        rate: sdk::RATE,
                        channels: 1,
                        max_frame_samples: sdk::MAX_FRAME_SAMPLES,
                        max_samples: sdk::MAX_SAMPLES,
                        model,
                        language,
                    };
                    tokio::select! {
                        biased;
                        reason = stopped(&mut state) => Err(reason),
                        value = run(&peer, offer, rx, &counters, &mut stats, started) => value,
                    }
                }
                Err(reason) => Err(*reason),
            };
            let outcome = if matches!(*state.borrow(), Status::Finishing(deadline) if Instant::now() >= deadline)
            {
                Err(Failure::Deadline)
            } else {
                outcome
            };
            let status = match &outcome {
                Ok(Outcome::Wav) => "unsupported_before_pcm",
                Ok(Outcome::Final(text)) if text.is_empty() => "silence",
                Ok(Outcome::Final(_)) => "final",
                Err(reason) => reason.code(),
            };
            let cancel = outcome.is_err() && stats.calls > 0 && peer.running();
            let _ = done.send(outcome);
            let cleanup = if cancel {
                // The caller already has its outcome. Stay on the original connection.
                if cancel_session(&peer, id).await {
                    "acknowledged"
                } else {
                    "failed"
                }
            } else {
                "none"
            };
            drop(guard);
            let ms = |samples| samples / u64::from(sdk::RATE / 1000);
            log::debug!(
                "Classic streaming STT: outcome={status} admitted_samples={} sent_samples={} ack_samples={} \
                 rpc_calls={} first_ack_ms={:?} peak_unacked_ms={} unacked_at_vad_end_ms={} cleanup={cleanup}",
                counters.admitted.load(Relaxed),
                stats.sent,
                stats.acknowledged,
                stats.calls,
                stats.first_ack_ms,
                ms(counters.peak_pending.load(Relaxed)),
                ms(counters.pending_at_end.load(Relaxed)),
            );
        });
        Self {
            tx: Some(tx),
            tail: Vec::new(),
            min_chunk: 1,
            status,
            result,
            queue,
            max_pending: QUEUE_BLOCKS * BLOCK,
        }
    }

    pub(super) fn push(&mut self, mut pcm: &[i16]) {
        let Some(tx) = &self.tx else { return };
        if pcm.is_empty() || tx.is_closed() || matches!(*self.status.borrow(), Status::Stopped(_)) {
            return;
        }
        let samples = pcm.len() as u64;
        let pending = self.queue.pending.fetch_add(samples, Relaxed);
        if pending + samples > self.max_pending as u64 {
            self.queue.pending.fetch_sub(samples, Relaxed);
            self.status
                .send_replace(Status::Stopped(Failure::QueueOverflow));
            return;
        }
        self.queue.admitted.fetch_add(samples, Relaxed);
        self.queue
            .peak_pending
            .fetch_max(pending + samples, Relaxed);

        // Send immediately when caught up. Under backpressure pack small
        // callbacks into full frames, keeping only one partial tail.
        let mut caught_up = pending == self.tail.len() as u64;
        while !pcm.is_empty() {
            let take = pcm.len().min(BLOCK - self.tail.len());
            self.tail.extend_from_slice(&pcm[..take]);
            pcm = &pcm[take..];
            if (caught_up && self.tail.len() >= self.min_chunk) || self.tail.len() == BLOCK {
                self.flush();
                caught_up = false;
            }
        }
    }

    fn flush(&mut self) {
        if !self.tail.is_empty()
            && let Some(tx) = &self.tx
            && let Err(mpsc::error::TrySendError::Full(_)) =
                tx.try_send(std::mem::take(&mut self.tail))
        {
            self.status
                .send_replace(Status::Stopped(Failure::QueueOverflow));
        }
    }

    #[cfg(test)]
    pub(super) fn finish(self) -> impl Future<Output = Result<Outcome, String>> {
        self.finish_by(Instant::now() + FINAL_BUDGET)
    }

    pub(super) fn finish_by(
        mut self,
        deadline: Instant,
    ) -> impl Future<Output = Result<Outcome, String>> {
        self.flush();
        self.queue
            .pending_at_end
            .store(self.queue.pending.load(Relaxed), Relaxed);
        let previous = *self.status.borrow();
        if matches!(previous, Status::Listening) {
            self.status.send_replace(Status::Finishing(deadline));
        }
        // Close the PCM queue without spending a slot or waiting for one.
        drop(self.tx.take());
        async move {
            if let Status::Stopped(reason) = previous {
                return Err(reason.code().into());
            }
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => {
                    self.status.send_replace(Status::Stopped(Failure::Deadline));
                    Err(DEADLINE.into())
                }
                result = &mut self.result => result
                    .map_err(|_| Failure::Disconnected.code().to_owned())?
                    .map_err(|reason| reason.code().to_owned()),
            }
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.status.send_if_modified(|status| {
            if matches!(status, Status::Stopped(_)) {
                return false;
            }
            *status = Status::Stopped(Failure::Cancelled);
            true
        });
    }
}

fn transcription_config() -> serde_json::Value {
    json!({"type":"session.update","session":{"type":"transcription","audio":{"input":{
        "format":{"type":"audio/pcm","rate":24000},
        "transcription":{"model":"gpt-live-transcribe"},"turn_detection":null
    }}}})
}

trait SttWire {
    async fn send(&self, value: serde_json::Value) -> Result<(), String>;
    async fn recv(&mut self) -> Option<Result<serde_json::Value, String>>;
}

impl SttWire for crate::cloud_voice::Link {
    async fn send(&self, value: serde_json::Value) -> Result<(), String> {
        crate::cloud_voice::send(self, value).await
    }
    async fn recv(&mut self) -> Option<Result<serde_json::Value, String>> {
        self.events.recv().await
    }
}

async fn openai_transcribe(provider: crate::plugins::Runtime, key: String,
    rx: mpsc::Receiver<Vec<i16>>, queue: &QueueStats, link: DialogueLink) -> Result<Outcome, Failure> {
    let started = Instant::now();
    let mut idle = link.lock().await;
    // Never replay a partially sent utterance. A stale link is replaced before sending.
    let previous = idle.take().filter(|s| !s.events.is_closed() && s.events.is_empty());
    let reused = previous.is_some();
    let mut socket = match previous {
        Some(s) => s,
        None => crate::cloud_voice::Link::open(provider, &key, transcription_config()["session"].clone())
            .await.map_err(|_| Failure::OpenFailed)?,
    };
    log::info!("Тайминг: STT socket_open_ms={} reused={reused}", started.elapsed().as_millis());
    let (result, reusable) = transcribe_wire(&mut socket, rx, queue, started, reused).await?;
    if reusable { *idle = Some(socket); }
    Ok(result)
}

async fn transcribe_wire(socket: &mut impl SttWire, mut rx: mpsc::Receiver<Vec<i16>>,
    queue: &QueueStats, started: Instant, reused: bool) -> Result<(Outcome, bool), Failure> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    if !reused { socket.send(transcription_config()).await.map_err(|_| Failure::OpenFailed)?; }
    let mut ready = reused;
    let mut item: Option<String> = None;
    let mut committed: Option<Instant> = None;
    let mut first_delta = true;
    let mut sent = 0usize;
    loop {
        tokio::select! {
            biased;
            _ = sleep_until(started + Duration::from_secs(8)), if !ready => return Err(Failure::OpenFailed),
            event = socket.recv() => {
                let event = event.and_then(Result::ok).ok_or(Failure::Disconnected)?;
                if event.get("close").is_some() { return Err(Failure::Disconnected); }
                // live.recv wraps provider messages, but transport close is top-level.
                let event = event.get("event").unwrap_or(&event);
                match event["type"].as_str().unwrap_or("") {
                    "session.updated" => {
                        if event["session"]["type"] != "transcription" ||
                            event["session"]["audio"]["input"]["transcription"]["model"] != "gpt-live-transcribe"
                        { return Err(Failure::InvalidOpenReply); }
                        ready = true;
                        log::info!("Тайминг: поток STT готов open_ms={}", started.elapsed().as_millis());
                    }
                    "input_audio_buffer.committed" if committed.is_some() && item.is_none() => {
                        item = event["item_id"].as_str().filter(|id| !id.is_empty()).map(str::to_owned);
                    }
                    "conversation.item.input_audio_transcription.delta" if first_delta => {
                        first_delta = false;
                        log::info!("Тайминг: STT первый фрагмент elapsed_ms={}", started.elapsed().as_millis());
                    }
                    "conversation.item.input_audio_transcription.completed" if committed.is_some() => {
                        let matched = item.as_deref().is_some_and(|id| Some(id) == event["item_id"].as_str());
                        if (reused || item.is_some()) && !matched { continue; }
                        log::info!("Тайминг: STT final after_commit_ms={}", committed.unwrap().elapsed().as_millis());
                        let text = event["transcript"].as_str().ok_or(Failure::InvalidFinal)?;
                        return Ok((Outcome::Final(text.trim().to_owned()), matched));
                    }
                    "error" | "conversation.item.input_audio_transcription.failed" => return Err(Failure::EndFailed),
                    _ => {}
                }
            }
            frame = rx.recv(), if ready && committed.is_none() => {
                if let Some(pcm) = frame {
                    queue.pending.fetch_sub(pcm.len() as u64, Relaxed);
                    sent += pcm.len();
                    if sent > sdk::MAX_SAMPLES as usize { return Err(Failure::InvalidFrame); }
                    let samples = super::resample_pcm(&pcm, 16000, 24000);
                    let bytes = samples.into_iter().flat_map(i16::to_le_bytes).collect::<Vec<_>>();
                    socket.send(json!({"type":"input_audio_buffer.append","audio":STANDARD.encode(bytes)}))
                        .await.map_err(|_| Failure::FeedFailed)?;
                    if sent == pcm.len() {
                        log::info!("Тайминг: STT first_append_ms={}", started.elapsed().as_millis());
                    }
                } else {
                    if sent == 0 { return Err(Failure::InvalidFrame); }
                    socket.send(json!({"type":"input_audio_buffer.commit"})).await.map_err(|_| Failure::EndFailed)?;
                    committed = Some(Instant::now());
                    log::info!("Тайминг: STT commit_ms={} audio_ms={}", started.elapsed().as_millis(), sent/16);
                }
            }
        }
    }
}

async fn cancel_session(peer: &Peer, session: u64) -> bool {
    peer.call(sdk::CANCEL, json!(sdk::Cancel { session }), CANCEL_TIMEOUT)
        .await
        .is_ok_and(|reply| reply.is_null())
}

async fn stopped(state: &mut watch::Receiver<Status>) -> Failure {
    let status = state
        .wait_for(|s| !matches!(s, Status::Listening))
        .await
        .map(|s| *s);
    match status {
        Ok(Status::Finishing(deadline)) => {
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => Failure::Deadline,
                _ = state.changed() => match *state.borrow() {
                    Status::Stopped(reason) => reason,
                    _ => Failure::Cancelled,
                }
            }
        }
        Ok(Status::Stopped(reason)) => reason,
        _ => Failure::Cancelled,
    }
}

// Serde can also deserialize a struct from a positional array. The wire
// protocol requires named fields, especially for a transcript used as input.
fn parse_reply<T: serde::de::DeserializeOwned>(
    value: serde_json::Value,
    invalid: Failure,
) -> Result<T, Failure> {
    if !value.is_object() {
        return Err(invalid);
    }
    serde_json::from_value(value).map_err(|_| invalid)
}

async fn run(
    peer: &Peer,
    offer: sdk::Open,
    mut input: mpsc::Receiver<Vec<i16>>,
    queue: &QueueStats,
    stats: &mut RpcStats,
    started: Instant,
) -> Result<Outcome, Failure> {
    let session = offer.session;
    stats.calls += 1;
    let reply = peer
        .call(sdk::OPEN, json!(offer), OPEN_TIMEOUT)
        .await
        .map_err(|_| Failure::OpenFailed)?;
    match parse_reply(reply, Failure::InvalidOpenReply)? {
        sdk::OpenReply::Ready {
            session: id,
            version: sdk::VERSION,
        } if id == session => {}
        sdk::OpenReply::Unsupported => return Ok(Outcome::Wav),
        _ => return Err(Failure::InvalidOpenReply),
    }

    // Peer::call monitors disconnection during RPCs. Keep the same guarantee
    // between calls, even if capture never produces another frame.
    let mut closed = std::pin::pin!(peer.closed());
    loop {
        let next = tokio::select! {
            biased;
            _ = &mut closed => return Err(Failure::Disconnected),
            next = input.recv() => next,
        };
        let Some(pcm) = next else { break };
        let frame = sdk::Audio::from_pcm(session, stats.acknowledged, &pcm)
            .map_err(|_| Failure::InvalidFrame)?;
        let next = stats.acknowledged + frame.samples;
        stats.calls += 1;
        stats.sent = next;
        let ack = peer
            .call(sdk::FEED, json!(frame), FEED_TIMEOUT)
            .await
            .map_err(|_| Failure::FeedFailed)?;
        let ack: sdk::Ack = parse_reply(ack, Failure::InvalidAck)?;
        if ack.session != session || ack.received != next {
            return Err(Failure::InvalidAck);
        }
        if stats.acknowledged == 0 {
            stats.first_ack_ms = Some(started.elapsed().as_millis());
        }
        queue.pending.fetch_sub(u64::from(frame.samples), Relaxed);
        stats.acknowledged = next;
    }

    stats.calls += 1;
    let reply = peer
        .call(
            sdk::END,
            json!(sdk::End {
                session,
                samples: stats.acknowledged
            }),
            END_TIMEOUT,
        )
        .await
        .map_err(|_| Failure::EndFailed)?;
    let result: sdk::Final = parse_reply(reply, Failure::InvalidFinal)?;
    if result.session != session
        || result.samples != stats.acknowledged
        || result.text.len() > sdk::MAX_TEXT_BYTES
    {
        return Err(Failure::InvalidFinal);
    }
    Ok(Outcome::Final(result.text.trim().to_owned()))
}

#[cfg(all(test, feature = "lua", target_os = "linux"))]
mod process_tests;

#[cfg(test)]
mod fault_tests {
    use super::*;
    use tokio::io::{duplex, split};

    struct MockWire {
        events: mpsc::UnboundedReceiver<serde_json::Value>,
        out: mpsc::UnboundedSender<serde_json::Value>,
    }
    impl SttWire for MockWire {
        async fn send(&self, value: serde_json::Value) -> Result<(), String> {
            self.out.send(value).unwrap();
            Ok(())
        }
        async fn recv(&mut self) -> Option<Result<serde_json::Value, String>> {
            self.events.recv().await.map(Ok)
        }
    }

    #[tokio::test]
    async fn wrapped_session_drains_late_vad_once() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let (reply, events) = mpsc::unbounded_channel();
        let (out, mut requests) = mpsc::unbounded_channel::<serde_json::Value>();
        let max_pending = sdk::MAX_SAMPLES as usize;
        let (tx, rx) = mpsc::channel(max_pending.div_ceil(BLOCK) + 1);
        let (status, _state) = watch::channel(Status::Listening);
        let (_done, result) = oneshot::channel();
        let queue = Arc::new(QueueStats::default());
        let mut turn = Turn { tx: Some(tx), tail: vec![], status, result, queue:queue.clone(), min_chunk: 1, max_pending };
        let pcm = vec![123i16; 11760 * 16];
        turn.push(&pcm);
        turn.flush();
        drop(turn.tx.take());
        assert_eq!(queue.pending.load(Relaxed), pcm.len() as u64);
        let server = async {
            assert_eq!(requests.recv().await.unwrap(), transcription_config());
            reply.send(json!({"event":{"type":"session.created"}})).unwrap();
            let mut ready = transcription_config();
            ready["type"] = json!("session.updated");
            reply.send(json!({"event":ready})).unwrap();
            let mut bytes = Vec::new();
            while let Some(msg) = requests.recv().await {
                if msg["type"] == "input_audio_buffer.commit" { break; }
                assert_eq!(msg["type"], "input_audio_buffer.append");
                let frame = STANDARD.decode(msg["audio"].as_str().unwrap()).unwrap();
                assert!(frame.len() <= BLOCK * 3);
                bytes.extend(frame);
            }
            assert_eq!(bytes.len(), pcm.len() * 3);
            assert_eq!(queue.pending.load(Relaxed), 0);
            for kind in ["delta","completed"] {
                reply.send(json!({"event":{"type":format!("conversation.item.input_audio_transcription.{kind}"), "transcript":" ok "}})).unwrap();
            }
            assert!(requests.recv().await.is_none());
        };
        let wire = async { transcribe_wire(&mut MockWire{events, out}, rx, &queue, Instant::now(), false).await };
        let (res, _) = tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(wire, server) }).await.unwrap();
        assert!(matches!(res, Ok((Outcome::Final(text),false)) if text == "ok"));
    }

    #[tokio::test]
    async fn two_turns_one_socket_reject_stale_final() {
        let (reply, events) = mpsc::unbounded_channel();
        let (out, mut requests) = mpsc::unbounded_channel::<serde_json::Value>();
        let mut wire = MockWire { events, out };
        for (id, reused) in [("one",false),("two",true)] {
            let (tx,rx) = mpsc::channel(1);
            tx.send(vec![1; BLOCK]).await.unwrap();
            drop(tx);
            let queue = QueueStats::default();
            queue.pending.store(BLOCK as u64, Relaxed);
            let server = async {
                if !reused {
                    let mut cfg = requests.recv().await.unwrap();
                    assert_eq!(cfg, transcription_config());
                    cfg["type"] = json!("session.updated");
                    reply.send(json!({"event":cfg})).unwrap();
                }
                assert_eq!(requests.recv().await.unwrap()["type"], "input_audio_buffer.append");
                assert_eq!(requests.recv().await.unwrap()["type"], "input_audio_buffer.commit");
                reply.send(json!({"event":{"type":"input_audio_buffer.committed","item_id":id}})).unwrap();
                for key in ["stale",id] {
                    reply.send(json!({"event":{"type":"conversation.item.input_audio_transcription.completed","item_id":key,"transcript":key}})).unwrap();
                }
            };
            let client = transcribe_wire(&mut wire,rx,&queue,Instant::now(),reused);
            let (result,_) = tokio::time::timeout(Duration::from_secs(2),async {tokio::join!(client,server)}).await.unwrap();
            assert!(matches!(result,Ok((Outcome::Final(text),true)) if text == id));
            assert!(requests.is_empty());
        }
    }

    #[tokio::test]
    async fn wrapped_error_and_transport_close_end_immediately() {
        for msg in [json!({"event":{"type":"error"}}),json!({"close":"","code":1000})] {
            let (reply, events) = mpsc::unbounded_channel();
            let (out, _requests) = mpsc::unbounded_channel();
            let (_tx, rx) = mpsc::channel(1);
            reply.send(msg.clone()).unwrap();
            let res = transcribe_wire(&mut MockWire{events,out},rx,&QueueStats::default(),Instant::now(),false).await;
            if msg.get("close").is_some() {
                assert!(matches!(res,Err(Failure::Disconnected)));
            } else {
                assert!(matches!(res,Err(Failure::EndFailed)));
            }
        }
    }

    fn pair(handler: jarvis_plugin_sdk::process::rpc::Handler) -> Peer {
        let (h, p) = duplex(32 * 1024);
        let (hr, hw) = split(h);
        let (pr, pw) = split(p);
        let _ = Peer::open(pr, pw, handler);
        Peer::open(
            hr,
            hw,
            Box::new(|_, _, _| Box::pin(async { Err("no callbacks".into()) })),
        )
    }

    #[tokio::test]
    async fn disconnect_while_idle_releases_the_stream_without_more_pcm() {
        let peer = pair(Box::new(|_, method, params| {
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                Ok(match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED => json!(sdk::Ack {
                        session,
                        received: 1
                    }),
                    _ => unreachable!(),
                })
            })
        }));
        let serial = Arc::default();
        let mut turn = Turn::open(
            peer.clone(),
            String::new(),
            String::new(),
            Arc::clone(&serial),
        );
        turn.push(&[1]);
        tokio::time::timeout(OPEN_TIMEOUT, async {
            while turn.queue.pending.load(Relaxed) != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("missing first ACK");
        peer.close();
        tokio::time::timeout(OPEN_TIMEOUT, turn.tx.as_ref().unwrap().closed())
            .await
            .expect("the dead connection still accepts PCM");
        assert!(serial.try_lock().is_ok());
        assert_eq!(turn.finish().await.unwrap_err(), "stream_disconnected");
    }

    #[tokio::test(start_paused = true)]
    async fn disconnect_while_waiting_for_another_session_fails_immediately() {
        let peer = pair(Box::new(|_, _, _| Box::pin(std::future::pending())));
        let serial = Arc::new(Mutex::new(()));
        let _busy = serial.lock().await;
        let mut turn = Turn::open(
            peer.clone(),
            String::new(),
            String::new(),
            Arc::clone(&serial),
        );
        turn.push(&[1]);
        tokio::task::yield_now().await;
        peer.close();
        let start = Instant::now();
        assert_eq!(turn.finish().await.unwrap_err(), "stream_disconnected");
        assert!(start.elapsed() < FINAL_BUDGET);
    }

    #[tokio::test]
    async fn only_null_acknowledges_cancel() {
        let peer = pair(Box::new(|_, method, params| {
            Box::pin(async move {
                assert_eq!(method, sdk::CANCEL);
                Ok(if params["session"] == 1 {
                    json!(false)
                } else {
                    json!(null)
                })
            })
        }));
        assert!(!cancel_session(&peer, 1).await);
        assert!(cancel_session(&peer, 2).await);
    }

    async fn positional_reply_error(phase: &'static str) -> String {
        let (sent, mut calls) = mpsc::unbounded_channel();
        let peer = pair(Box::new(move |_, method, params| {
            let sent = sent.clone();
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                sent.send(method.clone()).unwrap();
                Ok(match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED if phase == sdk::FEED => json!([session, 1]),
                    sdk::FEED => json!(sdk::Ack {
                        session,
                        received: 1
                    }),
                    sdk::END => json!([session, 1, "unexpected"]),
                    sdk::CANCEL => json!(null),
                    _ => unreachable!(),
                })
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[1]);
        let error = turn.finish().await.unwrap_err();
        assert_eq!(calls.recv().await.as_deref(), Some(sdk::OPEN));
        assert_eq!(calls.recv().await.as_deref(), Some(sdk::FEED));
        if phase == sdk::END {
            assert_eq!(calls.recv().await.as_deref(), Some(sdk::END));
        }
        assert_eq!(
            tokio::time::timeout(OPEN_TIMEOUT, calls.recv())
                .await
                .unwrap()
                .as_deref(),
            Some(sdk::CANCEL)
        );
        error
    }

    #[tokio::test]
    async fn positional_ack_cannot_advance_the_stream() {
        assert_eq!(
            positional_reply_error(sdk::FEED).await,
            "stream_invalid_ack"
        );
    }

    #[tokio::test]
    async fn positional_final_cannot_supply_a_transcript() {
        assert_eq!(
            positional_reply_error(sdk::END).await,
            "stream_invalid_final"
        );
    }

    #[test]
    fn vad_frames_preserve_samples_across_callback_boundaries() {
        let pcm: Vec<i16> = (0..3200).collect();
        for size in [1, 32, 159, 160, 319, 320, 321, 1024, 3200] {
            let mut frames = VadFrames::new();
            let mut actual = Vec::new();
            for mut input in pcm.chunks(size) {
                while let Some(frame) = frames.next(&mut input) {
                    assert_eq!(frame.len(), 320);
                    actual.extend_from_slice(frame);
                }
            }
            assert_eq!(actual, pcm, "callback size {size}");
        }
    }

    #[test]
    fn echo_span_accounts_for_every_partial_frame_offset() {
        for offset in 0..VAD_SAMPLES {
            let mut frames = VadFrames::new();
            let mut input = &[0; VAD_SAMPLES][..offset];
            assert!(frames.next(&mut input).is_none());
            assert_eq!(frames.echo_span(0), 0);
            assert_eq!(frames.echo_span(640), offset + 640);
            assert_eq!(frames.echo_span(usize::MAX), usize::MAX);
            frames.clear();
            assert_eq!(frames.echo_span(640), 640);
        }
    }

    #[test]
    fn vad_reset_discards_only_the_incomplete_frame() {
        let mut frames = VadFrames::new();
        let mut first = &[1; 319][..];
        assert!(frames.next(&mut first).is_none());
        frames.clear();
        let mut second = &[2; 320][..];
        assert_eq!(frames.next(&mut second), Some(&[2; 320][..]));
        assert!(second.is_empty());
    }

    #[test]
    fn a_candidate_only_replaces_a_pending_final_after_confirmation() {
        let mut candidate = Candidate::Idle;
        assert!(!candidate.should_open(true, false, true));
        assert!(!candidate.should_open(false, false, true));
        candidate.take();
        assert!(!candidate.should_open(true, false, true));
        assert!(candidate.should_open(false, true, true));
        candidate.take();
        assert!(candidate.should_open(true, false, false));
    }

    #[tokio::test(start_paused = true)]
    async fn final_must_still_be_current_when_classic_accepts_it() {
        let deadline = Instant::now() + FINAL_BUDGET;
        let ready = Recognition::Stream {
            text: "expired".into(),
            deadline,
        };
        tokio::time::advance(FINAL_BUDGET).await;
        assert_eq!(ready.accept().unwrap_err(), DEADLINE);
        assert_eq!(
            Recognition::Other(Ok("wav".into())).accept().unwrap(),
            "wav"
        );
    }

    #[tokio::test]
    async fn unsupported_before_pcm_selects_wav() {
        let peer = pair(Box::new(|_, method, _| {
            Box::pin(async move {
                assert_eq!(method, sdk::OPEN);
                Ok(json!(sdk::OpenReply::Unsupported))
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[22; 17]);
        assert_eq!(turn.finish().await.unwrap(), Outcome::Wav);
    }

    #[tokio::test]
    async fn old_final_is_discarded_and_cancelled() {
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new(move |_, method, params| {
            let events = events.clone();
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                let reply = match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED => json!(sdk::Ack {
                        session,
                        received: 1
                    }),
                    sdk::END => json!(sdk::Final {
                        session: session + 1,
                        samples: 1,
                        text: "obsolete".into()
                    }),
                    sdk::CANCEL => {
                        let _ = events.send(session);
                        json!(null)
                    }
                    _ => unreachable!(),
                };
                Ok(reply)
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[22]);
        assert_eq!(turn.finish().await.unwrap_err(), "stream_invalid_final");
        assert!(
            tokio::time::timeout(CANCEL_TIMEOUT, observed.recv())
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn final_after_cancel_cannot_complete_the_next_turn() {
        let release_final = std::sync::Arc::new(tokio::sync::Notify::new());
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new({
            let release_final = release_final.clone();
            move |_, method, params| {
                let release_final = release_final.clone();
                let events = events.clone();
                Box::pin(async move {
                    let session = params["session"].as_u64().unwrap();
                    let reply = match method.as_str() {
                        sdk::OPEN => json!(sdk::OpenReply::Ready {
                            session,
                            version: sdk::VERSION,
                        }),
                        sdk::FEED => json!(sdk::Ack {
                            session,
                            received: params["samples"].as_u64().unwrap() as u32,
                        }),
                        sdk::END => {
                            let samples = params["samples"].as_u64().unwrap() as u32;
                            if samples == 1 {
                                events.send(sdk::END).unwrap();
                                release_final.notified().await;
                                events.send("late_final").unwrap();
                            }
                            json!(sdk::Final {
                                session,
                                samples,
                                text: if samples == 1 { "obsolete" } else { "current" }.into(),
                            })
                        }
                        sdk::CANCEL => {
                            events.send(sdk::CANCEL).unwrap();
                            json!(null)
                        }
                        _ => unreachable!(),
                    };
                    Ok(reply)
                })
            }
        }));

        tokio::time::timeout(Duration::from_secs(8), async {
            let mut first = Turn::new(peer.clone(), String::new(), String::new());
            first.push(&[1]);
            let finalizing = tokio::spawn(first.finish());
            assert_eq!(observed.recv().await, Some(sdk::END));
            finalizing.abort();
            assert!(finalizing.await.unwrap_err().is_cancelled());
            assert_eq!(observed.recv().await, Some(sdk::CANCEL));

            let mut next = Turn::new(peer, String::new(), String::new());
            next.push(&[2, 3]);
            release_final.notify_one();
            assert_eq!(observed.recv().await, Some("late_final"));
            assert_eq!(
                next.finish().await.unwrap(),
                Outcome::Final("current".into())
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn finalization_has_one_budget_including_queued_feed_and_end() {
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new(move |_, method, params| {
            let events = events.clone();
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                Ok(match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED => {
                        events.send(sdk::FEED).unwrap();
                        tokio::time::sleep(Duration::from_millis(1900)).await;
                        json!(sdk::Ack {
                            session,
                            received: (params["offset"].as_u64().unwrap()
                                + params["samples"].as_u64().unwrap())
                                as u32,
                        })
                    }
                    sdk::END => {
                        tokio::time::sleep(Duration::from_millis(3800)).await;
                        json!(sdk::Final {
                            session,
                            samples: params["samples"].as_u64().unwrap() as u32,
                            text: "too late".into(),
                        })
                    }
                    sdk::CANCEL => {
                        events.send(sdk::CANCEL).unwrap();
                        std::future::pending().await
                    }
                    _ => unreachable!(),
                })
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[1; 2 * BLOCK]);
        assert_eq!(observed.recv().await, Some(sdk::FEED));
        let ended = tokio::time::Instant::now();
        assert_eq!(turn.finish().await.unwrap_err(), "stream_deadline");
        assert_eq!(ended.elapsed(), Duration::from_secs(5));
        assert_eq!(observed.recv().await, Some(sdk::FEED));
        assert_eq!(observed.recv().await, Some(sdk::CANCEL));
    }

    #[tokio::test(start_paused = true)]
    async fn full_queue_at_end_times_out_and_failed_cleanup_releases_next_turn() {
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new(move |_, method, params| {
            let events = events.clone();
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                let reply = match method.as_str() {
                    sdk::OPEN => {
                        events.send(sdk::OPEN).unwrap();
                        if params["model"] == "slow" {
                            tokio::time::sleep(Duration::from_millis(1900)).await;
                        }
                        json!(sdk::OpenReply::Ready {
                            session,
                            version: sdk::VERSION
                        })
                    }
                    sdk::FEED => {
                        let samples = params["samples"].as_u64().unwrap() as u32;
                        let offset = params["offset"].as_u64().unwrap() as u32;
                        if samples == BLOCK as u32 {
                            tokio::time::sleep(Duration::from_millis(1900)).await;
                        }
                        json!(sdk::Ack {
                            session,
                            received: offset + samples
                        })
                    }
                    sdk::END => json!(sdk::Final {
                        session,
                        samples: params["samples"].as_u64().unwrap() as u32,
                        text: "current".into(),
                    }),
                    sdk::CANCEL => {
                        events.send(sdk::CANCEL).unwrap();
                        std::future::pending().await
                    }
                    _ => unreachable!(),
                };
                Ok(reply)
            })
        }));
        let serial = Arc::default();
        let mut turn = Turn::open(
            peer.clone(),
            "slow".into(),
            String::new(),
            Arc::clone(&serial),
        );
        turn.push(&vec![1; QUEUE_BLOCKS * BLOCK]);
        assert_eq!(observed.recv().await, Some(sdk::OPEN));
        assert_eq!(turn.finish().await.unwrap_err(), DEADLINE);

        let started = Instant::now();
        let mut next = Turn::open(peer, String::new(), String::new(), serial);
        next.push(&[1, 2]);
        let result = next.finish();
        assert_eq!(observed.recv().await, Some(sdk::CANCEL));
        assert_eq!(observed.recv().await, Some(sdk::OPEN));
        assert!(started.elapsed() >= CANCEL_TIMEOUT);
        assert_eq!(result.await.unwrap(), Outcome::Final("current".into()));
    }

    #[tokio::test]
    async fn old_ack_fails_without_end_or_wav() {
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new(move |_, method, params| {
            let events = events.clone();
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                events.send(method.clone()).unwrap();
                Ok(match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED => json!(sdk::Ack {
                        session: session + 1,
                        received: 1
                    }),
                    sdk::CANCEL => json!(null),
                    _ => unreachable!(),
                })
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[1]);
        assert_eq!(turn.finish().await.unwrap_err(), "stream_invalid_ack");
        for method in [sdk::OPEN, sdk::FEED, sdk::CANCEL] {
            assert_eq!(
                tokio::time::timeout(CANCEL_TIMEOUT, observed.recv())
                    .await
                    .unwrap()
                    .as_deref(),
                Some(method)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn queued_pcm_can_keep_up_with_moderately_delayed_acks() {
        let feeds = Arc::new(AtomicU64::new(0));
        let received_feeds = Arc::clone(&feeds);
        let peer = pair(Box::new(move |_, method, params| {
            let feeds = Arc::clone(&received_feeds);
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                Ok(match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED => {
                        feeds.fetch_add(1, Relaxed);
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        let size = params["samples"].as_u64().unwrap() as u32;
                        let offset = params["offset"].as_u64().unwrap() as u32;
                        json!(sdk::Ack {
                            session,
                            received: offset + size
                        })
                    }
                    sdk::END => {
                        assert_eq!(params["samples"], 80_000);
                        json!(sdk::Final {
                            session,
                            samples: 80_000,
                            text: "neutral".into()
                        })
                    }
                    sdk::CANCEL => json!(null),
                    _ => unreachable!(),
                })
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        for _ in 0..250 {
            turn.push(&[1; 320]);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            turn.finish().await.unwrap(),
            Outcome::Final("neutral".into())
        );
        assert!(feeds.load(Relaxed) < 200);
    }

    #[tokio::test(start_paused = true)]
    async fn short_frames_fit_during_slow_open_with_preroll() {
        let peer = pair(Box::new(|_, method, _| {
            Box::pin(async move {
                assert_eq!(method, sdk::OPEN);
                tokio::time::sleep(Duration::from_millis(1900)).await;
                Ok(json!(sdk::OpenReply::Unsupported))
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[0; 4800]);
        for _ in 0..90 {
            turn.push(&[1; 320]);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(turn.finish().await.unwrap(), Outcome::Wav);
    }

    #[tokio::test]
    async fn producer_never_waits_for_a_saturated_queue() {
        let peer = pair(Box::new(|_, _, _| Box::pin(std::future::pending())));
        let mut turn = Turn::new(peer, String::new(), String::new());
        for _ in 0..=QUEUE_BLOCKS {
            turn.push(&[1; BLOCK]);
        }
        assert_eq!(turn.finish().await.unwrap_err(), "stream_queue_overflow");
    }
}
