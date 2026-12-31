//! Потоковое WebSocket STT для встроенных облачных провайдеров (`elevenlabs` Scribe, `gemini` Live Transcribe).
use super::{
    Context,
    streaming::{Failure, Outcome, QueueStats},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use jarvis_cloud::Message;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};

const CLOUD_OPEN_TIMEOUT: Duration = Duration::from_secs(4);
const GEMINI_SETTLED_GRACE: Duration = Duration::from_millis(350);
const GEMINI_FINAL_GRACE: Duration = Duration::from_millis(1500);
const GEMINI_EMPTY_GRACE: Duration = Duration::from_millis(2500);
const SCRIBE_COMMIT_TIMEOUT: Duration = Duration::from_millis(3500);

fn pcm_le_bytes(pcm: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pcm.len() * 2);
    for sample in pcm {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn gemini_setup_payload(model: &str, keyterms: &[String]) -> Value {
    let mut transcription = json!({ "languageCodes": [] });
    if !keyterms.is_empty() {
        transcription["customVocabulary"] = json!(keyterms);
    }
    json!({
        "setup": {
            "model": format!("models/{model}"),
            "generationConfig": { "responseModalities": ["TEXT"] },
            "inputAudioTranscription": transcription
        }
    })
}

fn final_text_or_interim(finals: &[String], interim: &str) -> String {
    let interim = interim.trim();
    if finals.is_empty() {
        interim.to_owned()
    } else if interim.is_empty() {
        finals.join(" ")
    } else {
        format!("{} {}", finals.join(" "), interim)
    }
}

fn msg_json(msg: Message) -> Option<Value> {
    match msg {
        Message::Text(text) => serde_json::from_str(&text).ok(),
        Message::Binary(bytes) => serde_json::from_slice(&bytes).ok(),
        _ => None,
    }
}

pub(super) async fn run_cloud_stt(
    context: Arc<Context>,
    engine: &str,
    model: &str,
    input: mpsc::Receiver<Vec<i16>>,
    queue: &QueueStats,
) -> Result<Outcome, Failure> {
    if context.prompt_access.as_ref().is_some_and(|a| a.revoked()) {
        return Err(Failure::Cancelled);
    }
    let result = match engine {
        "elevenlabs" => run_elevenlabs(&context, model, input, queue).await,
        "gemini" => run_gemini(&context, model, input, queue).await,
        _ => Err("Провайдер не поддерживает потоковое распознавание".into()),
    };
    match result {
        Ok(outcome) => Ok(outcome),
        Err(err) => {
            log::warn!("потоковый STT ({engine}/{model}): {err}, переключаюсь на обычный запрос");
            Ok(Outcome::Wav)
        }
    }
}

async fn run_elevenlabs(
    context: &Context,
    model: &str,
    input: mpsc::Receiver<Vec<i16>>,
    queue: &QueueStats,
) -> Result<Outcome, String> {
    let key = context.settings.elevenlabs_key.trim();
    if key.is_empty() {
        return Err("Нет ключа ElevenLabs".into());
    }
    let keyterms = crate::settings::parse_stt_vocabulary(&context.profile.stt_vocabulary);
    let ws = context
        .host
        .provider("elevenlabs")?
        .stt_socket(key, model, &context.settings.language, &keyterms, CLOUD_OPEN_TIMEOUT)
        .await?;
    run_scribe_ws(ws, input, queue).await
}

async fn run_gemini(
    context: &Context,
    model: &str,
    input: mpsc::Receiver<Vec<i16>>,
    queue: &QueueStats,
) -> Result<Outcome, String> {
    let provider = context.host.provider("gemini")?;
    let language = context.settings.language.clone();
    let keyterms = crate::settings::parse_stt_vocabulary(&context.profile.stt_vocabulary);
    let ws = super::with_gemini_key(&context.gemini(), model, |key| {
        let provider = provider.clone();
        let language = language.clone();
        let keyterms = keyterms.clone();
        async move {
            let mut ws = provider
                .stt_socket(&key, model, &language, &keyterms, CLOUD_OPEN_TIMEOUT)
                .await?;
            let setup = gemini_setup_payload(model, &keyterms);
            ws.send(Message::Text(setup.to_string().into()))
                .await
                .map_err(|e| format!("Gemini STT setup send: {e}"))?;
            wait_gemini_setup(&mut ws, model).await?;
            Ok(ws)
        }
    })
    .await?;
    run_gemini_ws(ws, input, queue).await
}

async fn wait_gemini_setup<S, E>(ws: &mut S, model: &str) -> Result<(), String>
where
    S: Stream<Item = Result<Message, E>> + Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    let wait = async {
        while let Some(item) = ws.next().await {
            let msg = item.map_err(|e| format!("Gemini STT setup recv: {e}"))?;
            match msg {
                Message::Ping(payload) => {
                    let _ = ws.send(Message::Pong(payload)).await;
                }
                Message::Close(frame) => {
                    let why = frame
                        .map(|f| format!("{} {}", f.code, f.reason))
                        .unwrap_or_default();
                    return Err(format!("Gemini STT ({model}) закрыл соединение при настройке: {why}"));
                }
                other => {
                    if let Some(v) = msg_json(other) {
                        if v.get("setupComplete").is_some() {
                            return Ok(());
                        }
                        if let Some(err) = v.get("error") {
                            return Err(format!("Gemini STT setup error: {err}"));
                        }
                    }
                }
            }
        }
        Err(format!("Gemini STT ({model}) оборвался до setupComplete"))
    };
    tokio::time::timeout(CLOUD_OPEN_TIMEOUT, wait)
        .await
        .map_err(|_| format!("Таймаут настройки Gemini STT ({model})"))?
}

async fn wait_scribe_start<S, E>(ws: &mut S) -> Result<(), String>
where
    S: Stream<Item = Result<Message, E>> + Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    let wait = async {
        while let Some(item) = ws.next().await {
            let msg = item.map_err(|e| format!("Scribe setup recv: {e}"))?;
            match msg {
                Message::Ping(payload) => {
                    let _ = ws.send(Message::Pong(payload)).await;
                }
                Message::Close(frame) => {
                    let why = frame
                        .map(|f| format!("{} {}", f.code, f.reason))
                        .unwrap_or_default();
                    return Err(format!("Scribe WS закрылся при подключении: {why}"));
                }
                other => {
                    if let Some(v) = msg_json(other) {
                        let mt = v["message_type"].as_str().unwrap_or("");
                        if mt == "session_started" {
                            return Ok(());
                        }
                        if matches!(
                            mt,
                            "auth_error" | "error" | "quota_exceeded" | "rate_limited" | "input_error"
                        ) {
                            let detail = v["error"].as_str().unwrap_or(mt);
                            return Err(format!("Scribe: {detail}"));
                        }
                    }
                }
            }
        }
        Err("Scribe WS оборвался до session_started".into())
    };
    tokio::time::timeout(CLOUD_OPEN_TIMEOUT, wait)
        .await
        .map_err(|_| "Таймаут подключения Scribe".to_owned())?
}

async fn run_scribe_ws<S, E>(
    mut ws: S,
    mut input: mpsc::Receiver<Vec<i16>>,
    queue: &QueueStats,
) -> Result<Outcome, String>
where
    S: Stream<Item = Result<Message, E>> + Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    wait_scribe_start(&mut ws).await?;
    let mut sent_samples = 0u64;
    let mut committed = false;
    let mut committed_at: Option<Instant> = None;
    let mut committed_parts: Vec<String> = Vec::new();
    let mut _last_partial = String::new();

    loop {
        let commit_deadline = committed_at.map(|at| at + SCRIBE_COMMIT_TIMEOUT);
        tokio::select! {
            biased;
            next = input.recv(), if !committed => match next {
                Some(pcm) => {
                    if pcm.is_empty() {
                        continue;
                    }
                    queue.pending.fetch_sub(pcm.len() as u64, Relaxed);
                    sent_samples += pcm.len() as u64;
                    let msg = json!({
                        "message_type": "input_audio_chunk",
                        "audio_base_64": B64.encode(pcm_le_bytes(&pcm)),
                        "commit": false,
                        "sample_rate": 16000
                    });
                    ws.send(Message::Text(msg.to_string().into()))
                        .await
                        .map_err(|e| format!("Scribe send audio: {e}"))?;
                }
                None => {
                    if sent_samples == 0 {
                        let _ = ws.send(Message::Close(None)).await;
                        return Ok(Outcome::Final(String::new()));
                    }
                    let msg = json!({
                        "message_type": "input_audio_chunk",
                        "audio_base_64": "",
                        "commit": true,
                        "sample_rate": 16000
                    });
                    ws.send(Message::Text(msg.to_string().into()))
                        .await
                        .map_err(|e| format!("Scribe send commit: {e}"))?;
                    committed = true;
                    committed_at = Some(Instant::now());
                }
            },
            incoming = ws.next() => match incoming {
                Some(Ok(Message::Ping(payload))) => {
                    let _ = ws.send(Message::Pong(payload)).await;
                }
                Some(Ok(Message::Close(_))) | None => {
                    if committed && !committed_parts.is_empty() {
                        return Ok(Outcome::Final(committed_parts.join(" ")));
                    }
                    return Err("Scribe WS закрылся".into());
                }
                Some(Ok(other)) => {
                    let Some(v) = msg_json(other) else { continue };
                    match v["message_type"].as_str().unwrap_or("") {
                        "partial_transcript" => {
                            if let Some(t) = v["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                                _last_partial = t.to_owned();
                            }
                        }
                        "committed_transcript" | "committed_transcript_with_timestamps" => {
                            if let Some(t) = v["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                                committed_parts.push(t.to_owned());
                            }
                            if committed {
                                let _ = ws.send(Message::Close(None)).await;
                                return Ok(Outcome::Final(committed_parts.join(" ")));
                            }
                        }
                        mt @ (
                            "error"
                            | "auth_error"
                            | "quota_exceeded"
                            | "input_error"
                            | "rate_limited"
                            | "commit_throttled"
                            | "transcriber_error"
                        ) => {
                            let detail = v["error"].as_str().unwrap_or(mt);
                            return Err(format!("{mt}: {detail}"));
                        }
                        _ => {}
                    }
                }
                Some(Err(e)) => {
                    if committed && !committed_parts.is_empty() {
                        return Ok(Outcome::Final(committed_parts.join(" ")));
                    }
                    return Err(format!("Scribe WS read: {e}"));
                }
            },
            _ = async {
                match commit_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            }, if committed => {
                let _ = ws.send(Message::Close(None)).await;
                if !committed_parts.is_empty() {
                    return Ok(Outcome::Final(committed_parts.join(" ")));
                }
                return Err("Таймаут финализации Scribe".into());
            }
        }
    }
}

async fn run_gemini_ws<S, E>(
    mut ws: S,
    mut input: mpsc::Receiver<Vec<i16>>,
    queue: &QueueStats,
) -> Result<Outcome, String>
where
    S: Stream<Item = Result<Message, E>> + Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    let mut sent_samples = 0u64;
    let mut ended = false;
    let mut ended_at: Option<Instant> = None;
    let mut final_parts: Vec<String> = Vec::new();
    let mut last_interim = String::new();
    let mut turn_settled = false;

    loop {
        let grace_deadline = ended_at.map(|at| {
            if turn_settled && !final_parts.is_empty() {
                at + GEMINI_SETTLED_GRACE
            } else if !final_parts.is_empty() || !last_interim.is_empty() {
                at + GEMINI_FINAL_GRACE
            } else {
                at + GEMINI_EMPTY_GRACE
            }
        });

        tokio::select! {
            biased;
            next = input.recv(), if !ended => match next {
                Some(pcm) => {
                    if pcm.is_empty() {
                        continue;
                    }
                    queue.pending.fetch_sub(pcm.len() as u64, Relaxed);
                    sent_samples += pcm.len() as u64;
                    let msg = json!({
                        "realtimeInput": {
                            "audio": {
                                "mimeType": "audio/pcm;rate=16000",
                                "data": B64.encode(pcm_le_bytes(&pcm))
                            }
                        }
                    });
                    ws.send(Message::Text(msg.to_string().into()))
                        .await
                        .map_err(|e| format!("Gemini STT send audio: {e}"))?;
                }
                None => {
                    if sent_samples == 0 {
                        let _ = ws.send(Message::Close(None)).await;
                        return Ok(Outcome::Final(String::new()));
                    }
                    let msg = json!({
                        "realtimeInput": { "audioStreamEnd": true }
                    });
                    ws.send(Message::Text(msg.to_string().into()))
                        .await
                        .map_err(|e| format!("Gemini STT send end: {e}"))?;
                    ended = true;
                    ended_at = Some(Instant::now());
                }
            },
            incoming = ws.next() => match incoming {
                Some(Ok(Message::Ping(payload))) => {
                    let _ = ws.send(Message::Pong(payload)).await;
                }
                Some(Ok(Message::Close(_))) | None => {
                    if ended && (!final_parts.is_empty() || !last_interim.is_empty()) {
                        return Ok(Outcome::Final(final_text_or_interim(&final_parts, &last_interim)));
                    }
                    return Err("Gemini STT WS закрылся".into());
                }
                Some(Ok(other)) => {
                    let Some(v) = msg_json(other) else { continue };
                    if let Some(err) = v.get("error") {
                        return Err(format!("Gemini STT error: {err}"));
                    }
                    if let Some(sc) = v.get("serverContent") {
                        if let Some(t) = sc.pointer("/interimInputTranscription/text").and_then(Value::as_str) {
                            let trimmed = t.trim();
                            if !trimmed.is_empty() {
                                last_interim = trimmed.to_owned();
                            }
                        }
                        if let Some(t) = sc.pointer("/inputTranscription/text").and_then(Value::as_str) {
                            let trimmed = t.trim();
                            if !trimmed.is_empty() {
                                if final_parts.last().map(String::as_str) != Some(trimmed) {
                                    final_parts.push(trimmed.to_owned());
                                }
                                last_interim.clear();
                            }
                        }
                        if sc["generationComplete"].as_bool() == Some(true)
                            || sc["turnComplete"].as_bool() == Some(true)
                        {
                            turn_settled = true;
                            if ended && (!final_parts.is_empty() || !last_interim.is_empty()) {
                                let _ = ws.send(Message::Close(None)).await;
                                return Ok(Outcome::Final(final_text_or_interim(&final_parts, &last_interim)));
                            }
                        }
                    }
                }
                Some(Err(e)) => {
                    if ended && (!final_parts.is_empty() || !last_interim.is_empty()) {
                        return Ok(Outcome::Final(final_text_or_interim(&final_parts, &last_interim)));
                    }
                    return Err(format!("Gemini STT WS read: {e}"));
                }
            },
            _ = async {
                match grace_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            }, if ended => {
                let _ = ws.send(Message::Close(None)).await;
                if final_parts.is_empty() && last_interim.is_empty() {
                    return Err("Gemini STT не вернул текст вовремя".into());
                }
                return Ok(Outcome::Final(final_text_or_interim(&final_parts, &last_interim)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        pin::Pin,
        task::{Context as TaskContext, Poll},
    };

    struct MockWs {
        out: mpsc::UnboundedSender<Message>,
        incoming: mpsc::UnboundedReceiver<Message>,
    }

    fn mock_ws() -> (
        MockWs,
        mpsc::UnboundedSender<Message>,
        mpsc::UnboundedReceiver<Message>,
    ) {
        let (c_tx, s_rx) = mpsc::unbounded_channel();
        let (s_tx, c_rx) = mpsc::unbounded_channel();
        (MockWs { out: c_tx, incoming: c_rx }, s_tx, s_rx)
    }

    impl Stream for MockWs {
        type Item = Result<Message, std::io::Error>;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
            self.incoming.poll_recv(cx).map(|opt| opt.map(Ok))
        }
    }

    impl Sink<Message> for MockWs {
        type Error = std::io::Error;
        fn poll_ready(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
        fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            self.out
                .send(item)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "closed"))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn scribe_stream_sends_audio_commits_and_returns_final() {
        let (ws, server_tx, mut server_rx) = mock_ws();
        let (pcm_tx, pcm_rx) = mpsc::channel(4);
        let queue = QueueStats::default();
        queue.pending.store(4, Relaxed);
        let task = tokio::spawn(async move { run_scribe_ws(ws, pcm_rx, &queue).await });

        server_tx
            .send(Message::Text(json!({"message_type": "session_started"}).to_string().into()))
            .unwrap();
        pcm_tx.send(vec![10, 20, 30, 40]).await.unwrap();
        drop(pcm_tx);

        let chunk: Value = serde_json::from_str(server_rx.recv().await.unwrap().to_text().unwrap()).unwrap();
        assert_eq!(chunk["message_type"], "input_audio_chunk");
        assert_eq!(chunk["commit"], false);
        assert_eq!(chunk["sample_rate"], 16000);
        assert!(!chunk["audio_base_64"].as_str().unwrap().is_empty());

        let commit: Value = serde_json::from_str(server_rx.recv().await.unwrap().to_text().unwrap()).unwrap();
        assert_eq!(commit["message_type"], "input_audio_chunk");
        assert_eq!(commit["commit"], true);

        server_tx
            .send(Message::Text(
                json!({"message_type": "committed_transcript", "text": "привет мир"})
                    .to_string()
                    .into(),
            ))
            .unwrap();

        assert_eq!(task.await.unwrap().unwrap(), Outcome::Final("привет мир".into()));
    }

    #[tokio::test]
    async fn gemini_stream_sends_audio_end_and_returns_final() {
        let (ws, server_tx, mut server_rx) = mock_ws();
        let (pcm_tx, pcm_rx) = mpsc::channel(4);
        let queue = QueueStats::default();
        queue.pending.store(3, Relaxed);
        let task = tokio::spawn(async move { run_gemini_ws(ws, pcm_rx, &queue).await });

        pcm_tx.send(vec![1, 2, 3]).await.unwrap();
        drop(pcm_tx);

        let audio: Value = serde_json::from_str(server_rx.recv().await.unwrap().to_text().unwrap()).unwrap();
        assert_eq!(audio["realtimeInput"]["audio"]["mimeType"], "audio/pcm;rate=16000");

        let end: Value = serde_json::from_str(server_rx.recv().await.unwrap().to_text().unwrap()).unwrap();
        assert_eq!(end["realtimeInput"]["audioStreamEnd"], true);

        server_tx
            .send(Message::Text(
                json!({
                    "serverContent": {
                        "inputTranscription": { "text": "включи свет" },
                        "turnComplete": true
                    }
                })
                .to_string()
                .into(),
            ))
            .unwrap();

        assert_eq!(task.await.unwrap().unwrap(), Outcome::Final("включи свет".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn gemini_stream_returns_promptly_after_early_server_vad_turn_complete() {
        let (ws, server_tx, mut server_rx) = mock_ws();
        let (pcm_tx, pcm_rx) = mpsc::channel(4);
        let queue = QueueStats::default();
        queue.pending.store(2, Relaxed);
        let task = tokio::spawn(async move { run_gemini_ws(ws, pcm_rx, &queue).await });

        pcm_tx.send(vec![5, 6]).await.unwrap();
        let _ = server_rx.recv().await.unwrap();
        server_tx
            .send(Message::Text(
                json!({
                    "serverContent": {
                        "inputTranscription": { "text": "который час" },
                        "turnComplete": true
                    }
                })
                .to_string()
                .into(),
            ))
            .unwrap();
        tokio::task::yield_now().await;
        drop(pcm_tx);
        let _ = server_rx.recv().await.unwrap();

        let started = Instant::now();
        let outcome = task.await.unwrap().unwrap();
        assert_eq!(outcome, Outcome::Final("который час".into()));
        assert!(started.elapsed() <= GEMINI_SETTLED_GRACE + Duration::from_millis(50));
    }

    #[tokio::test]
    async fn scribe_stream_error_reports_err_for_wav_fallback() {
        let (ws, server_tx, _server_rx) = mock_ws();
        let (_pcm_tx, pcm_rx) = mpsc::channel(4);
        let queue = QueueStats::default();
        let task = tokio::spawn(async move { run_scribe_ws(ws, pcm_rx, &queue).await });

        server_tx
            .send(Message::Text(
                json!({"message_type": "auth_error", "error": "invalid key"})
                    .to_string()
                    .into(),
            ))
            .unwrap();

        let err = task.await.unwrap().unwrap_err();
        assert!(err.contains("invalid key"), "err={err}");
    }

    #[test]
    fn gemini_setup_payload_enables_multilingual_auto_detection() {
        let setup = gemini_setup_payload("gemini-transcribe-live-1", &[]);
        assert_eq!(setup["setup"]["model"], "models/gemini-transcribe-live-1");
        assert_eq!(setup["setup"]["generationConfig"]["responseModalities"], json!(["TEXT"]));
        assert_eq!(setup["setup"]["inputAudioTranscription"]["languageCodes"], json!([]));
        assert!(setup["setup"]["inputAudioTranscription"].get("customVocabulary").is_none());

        let with_vocab = gemini_setup_payload("gemini-3.5-transcribe-live", &["WLED".into(), "Теппо".into()]);
        assert_eq!(
            with_vocab["setup"]["inputAudioTranscription"]["customVocabulary"],
            json!(["WLED", "Теппо"])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn gemini_empty_after_audio_end_returns_err_for_wav_fallback() {
        let (ws, server_tx, mut server_rx) = mock_ws();
        let (pcm_tx, pcm_rx) = mpsc::channel(4);
        let queue = QueueStats::default();
        queue.pending.store(2, Relaxed);
        let task = tokio::spawn(async move { run_gemini_ws(ws, pcm_rx, &queue).await });

        pcm_tx.send(vec![5, 6]).await.unwrap();
        let _ = server_rx.recv().await.unwrap();
        drop(pcm_tx);
        let _ = server_rx.recv().await.unwrap();
        server_tx
            .send(Message::Text(
                json!({ "serverContent": { "turnComplete": true } })
                    .to_string()
                    .into(),
            ))
            .unwrap();

        let started = Instant::now();
        let err = task.await.unwrap().unwrap_err();
        assert!(err.contains("не вернул текст"), "err={err}");
        assert!(started.elapsed() >= GEMINI_EMPTY_GRACE);
    }

    #[tokio::test(start_paused = true)]
    async fn scribe_commit_timeout_returns_err_for_wav_fallback() {
        let (ws, server_tx, mut server_rx) = mock_ws();
        let (pcm_tx, pcm_rx) = mpsc::channel(4);
        let queue = QueueStats::default();
        queue.pending.store(2, Relaxed);
        let task = tokio::spawn(async move { run_scribe_ws(ws, pcm_rx, &queue).await });

        server_tx
            .send(Message::Text(json!({"message_type": "session_started"}).to_string().into()))
            .unwrap();
        pcm_tx.send(vec![10, 20]).await.unwrap();
        drop(pcm_tx);
        let _ = server_rx.recv().await.unwrap();
        let _ = server_rx.recv().await.unwrap();

        let started = Instant::now();
        let err = task.await.unwrap().unwrap_err();
        assert!(err.contains("Таймаут финализации"), "err={err}");
        assert!(started.elapsed() >= SCRIBE_COMMIT_TIMEOUT);
    }
}
