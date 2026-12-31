use super::{Host, Manifest};
use futures_util::{SinkExt, StreamExt};
use jarvis_chatgpt::{Callback, ChatGpt};
use jarvis_cloud::{Message, Provider};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::mpsc, task::AbortHandle};

struct Cloud {
    provider: Provider,
    services: Callback,
    current: Mutex<Option<Arc<Live>>>,
    next: AtomicU64,
}

struct Live {
    id: u64,
    send: mpsc::Sender<Value>,
    received: tokio::sync::Mutex<mpsc::Receiver<Result<Value, String>>>,
    task: AbortHandle,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Cloud {
    fn new(id: &str, services: Callback) -> Result<Self, String> {
        Ok(Self {
            provider: Provider::new(id)?,
            services,
            current: Mutex::new(None),
            next: AtomicU64::new(1),
        })
    }

    async fn open_live(&self, params: Value) -> Result<Value, String> {
        let key = params["key"].as_str().ok_or("Нет API-ключа")?;
        let network = (self.services)("network".into(), Value::Null).await?;
        let session = params.get("session").filter(|value| !value.is_null());
        let mut socket = self.provider.socket_for(key, &network, session).await?;
        let (send, mut outgoing) = mpsc::channel::<Value>(8);
        let (incoming, received) = mpsc::channel(12);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    value = outgoing.recv() => {
                        let Some(value) = value else { break };
                        if socket.send(value.to_string().into()).await.is_err() {
                            let _ = incoming.send(Err("Обрыв голосового соединения".into())).await;
                            break;
                        }
                    }
                    message = socket.next() => match message {
                        Some(Ok(Message::Close(frame))) => {
                            let (code, reason) = frame
                                .map(|f| (u16::from(f.code), f.reason.to_string()))
                                .unwrap_or((1000, String::new()));
                            let _ = incoming.send(Ok(json!({"close":reason,"code":code}))).await;
                            break;
                        }
                        Some(Ok(message)) if message.is_text() || message.is_binary() => {
                            let event = serde_json::from_slice::<Value>(&message.into_data())
                                .map(|event| json!({"event":event}))
                                .map_err(|_| "Неверное голосовое событие".into());
                            if incoming.send(event).await.is_err() { break }
                        }
                        Some(Ok(_)) => {}
                        Some(Err(_)) => {
                            let _ = incoming.send(Err("Обрыв голосового соединения".into())).await;
                            break;
                        }
                        None => break,
                    }
                }
            }
        }).abort_handle();
        let live = Arc::new(Live {
            id,
            send,
            received: tokio::sync::Mutex::new(received),
            task,
        });
        if let Some(previous) = self.current.lock().unwrap().replace(live) {
            previous.task.abort();
        }
        Ok(json!({"id":id}))
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        if method == self.provider.id() {
            let network = (self.services)("network".into(), Value::Null).await?;
            return Box::pin(self.provider.request(params, network)).await;
        }
        if method == "live.open" {
            return Box::pin(self.open_live(params)).await;
        }
        let id = params["id"].as_u64().ok_or("Нет голосовой сессии")?;
        if method == "live.close" {
            let mut current = self.current.lock().unwrap();
            if current.as_ref().is_some_and(|live| live.id == id) {
                if let Some(live) = current.take() {
                    live.task.abort();
                }
            }
            return Ok(Value::Null);
        }
        let live = self
            .current
            .lock()
            .unwrap()
            .clone()
            .filter(|live| live.id == id)
            .ok_or("Голосовая сессия завершилась")?;
        match method {
            "live.send" => {
                live.send
                    .send(params["event"].clone())
                    .await
                    .map_err(|_| "Голосовая сессия завершилась")?;
                Ok(Value::Null)
            }
            "live.recv" => {
                let mut received = live.received.lock().await;
                match tokio::time::timeout(Duration::from_secs(12), received.recv()).await {
                    Ok(value) => value.unwrap_or(Ok(Value::Null)),
                    Err(_) => Ok(json!({"idle":true})),
                }
            }
            _ => Err(format!("Неподдерживаемый метод {method}")),
        }
    }

    async fn request_stream(
        &self,
        params: Value,
        on_delta: mpsc::UnboundedSender<String>,
    ) -> Result<Value, String> {
        let network = (self.services)("network".into(), Value::Null).await?;
        Box::pin(self.provider.request_stream(params, network, on_delta)).await
    }

    async fn tts_stream(&self, params: Value) -> Result<(reqwest::Response, usize), String> {
        let network = (self.services)("network".into(), Value::Null).await?;
        Box::pin(self.provider.tts_stream(params, network)).await
    }

    fn stop(&self) {
        if let Some(live) = self.current.lock().unwrap().take() {
            live.task.abort();
        }
        self.provider.close();
    }
}

pub enum Builtin {
    ChatGpt(ChatGpt),
    Cloud(Cloud),
}

impl Builtin {
    /// Start an in-process voice or cloud provider bound to the plugin host hooks.
    pub fn start(id: &str, host: Weak<Host>) -> Result<Arc<Self>, String> {
        let provider_id = id.to_owned();
        let manifest = Manifest {
            id: provider_id.clone(),
            ..Default::default()
        };
        let services: Callback = Arc::new(move |method, params| {
            let host = host.clone();
            let id = provider_id.clone();
            let manifest = manifest.clone();
            Box::pin(async move {
                let host = host.upgrade().ok_or("Ядро завершилось")?;
                if id == "chatgpt" && method == "voice.event" {
                    (host.hooks.event)(&manifest, &method, params);
                    return Ok(Value::Null);
                }
                (host.hooks.request)(id, method, params).await
            })
        });
        match id {
            "chatgpt" => Ok(Arc::new(Self::ChatGpt(ChatGpt::new(services)))),
            "openai" | "gemini" | "grok" | "elevenlabs" => {
                Ok(Arc::new(Self::Cloud(Cloud::new(id, services)?)))
            }
            _ => Err(format!("Встроенный провайдер «{id}» не найден")),
        }
    }

    /// Execute an in-process provider request subject to the caller timeout.
    pub fn request<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async move {
            let fut: Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> = match self {
                Self::ChatGpt(provider) => Box::pin(provider.request(method, params)),
                Self::Cloud(provider) => Box::pin(provider.request(method, params)),
            };
            tokio::time::timeout(timeout, fut)
                .await
                .map_err(|_| "Провайдер не ответил вовремя".to_string())?
        })
    }

    /// Речь по мере готовности (Gemini): куски PCM 24 кГц.
    pub async fn speak(&self, params: Value, timeout: Duration, sound: impl FnMut(Vec<u8>) + Send) -> Result<(), String> {
        let Self::Cloud(cloud) = self else { return Err("Провайдер не отдаёт речь потоком".into()) };
        let network = (cloud.services)("network".into(), Value::Null).await?;
        tokio::time::timeout(timeout, cloud.provider.speak(params, network, sound)).await
            .map_err(|_| "Провайдер не ответил вовремя".to_string())?
    }

    /// Открыть WebSocket для потокового распознавания речи (`elevenlabs`, `gemini`).
    pub async fn stt_socket(&self, key: &str, model: &str, language: &str, keyterms: &[String], timeout: Duration) -> Result<jarvis_cloud::Socket, String> {
        let Self::Cloud(cloud) = self else { return Err("Провайдер не поддерживает потоковое распознавание".into()) };
        let network = (cloud.services)("network".into(), Value::Null).await?;
        tokio::time::timeout(timeout, cloud.provider.stt_socket(key, &network, model, language, keyterms)).await
            .map_err(|_| "Провайдер не ответил вовремя".to_string())?
    }

    /// Execute an in-process streaming LLM request, forwarding text deltas as they arrive.
    /// The initial `timeout` bounds waiting for the first token; once deltas flow, each token
    /// extends the deadline by `STREAM_IDLE_TIMEOUT` up to `STREAM_MAX_TOTAL`.
    pub fn request_stream<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        timeout: Duration,
        on_delta: mpsc::UnboundedSender<String>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async move {
            const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
            const STREAM_MAX_TOTAL: Duration = Duration::from_secs(300);
            let streaming = matches!(
                self,
                Self::ChatGpt(_) if method == "codex.request"
            ) || matches!(
                self,
                Self::Cloud(provider) if method == provider.provider.id()
            );
            if !streaming {
                let fut: Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> = match self {
                    Self::ChatGpt(provider) => Box::pin(provider.request(method, params)),
                    Self::Cloud(provider) => Box::pin(provider.request(method, params)),
                };
                return tokio::time::timeout(timeout, fut)
                    .await
                    .map_err(|_| "Провайдер не ответил вовремя".to_string())?;
            }
            let (inner_tx, inner_rx) = mpsc::unbounded_channel::<String>();
            let fut: Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> = match self {
                Self::ChatGpt(provider) => Box::pin(provider.codex_stream(params, Some(inner_tx))),
                Self::Cloud(provider) => Box::pin(provider.request_stream(params, inner_tx)),
            };
            run_stream_with_idle_timeout(
                fut,
                timeout,
                STREAM_IDLE_TIMEOUT,
                STREAM_MAX_TOTAL.max(timeout),
                on_delta,
                inner_rx,
            )
            .await
        })
    }

    /// Open a streaming PCM TTS HTTP response for built-in cloud providers (`openai`, `elevenlabs`).
    pub fn tts_stream<'a>(
        &'a self,
        params: Value,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(reqwest::Response, usize)>, String>> + Send + 'a>> {
        Box::pin(async move {
            match self {
                Self::Cloud(provider) => {
                    let res = tokio::time::timeout(timeout, provider.tts_stream(params))
                        .await
                        .map_err(|_| "Провайдер TTS не ответил вовремя".to_string())??;
                    Ok(Some(res))
                }
                Self::ChatGpt(_) => Ok(None),
            }
        })
    }

    /// Gracefully shut down active voice calls and drop cached HTTP clients.
    pub fn stop(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            match self {
                Self::ChatGpt(provider) => provider.shutdown().await,
                Self::Cloud(provider) => provider.stop(),
            }
        })
    }
}

async fn run_stream_with_idle_timeout<F>(
    fut: F,
    first_timeout: Duration,
    idle_timeout: Duration,
    max_total: Duration,
    on_delta: mpsc::UnboundedSender<String>,
    mut inner_rx: mpsc::UnboundedReceiver<String>,
) -> Result<Value, String>
where
    F: Future<Output = Result<Value, String>>,
{
    let started = tokio::time::Instant::now();
    let hard_deadline = started + max_total.max(first_timeout);
    let mut deadline = (started + first_timeout).min(hard_deadline);
    let sleep = tokio::time::sleep_until(deadline);
    tokio::pin!(sleep);
    tokio::pin!(fut);
    let mut rx_open = true;
    loop {
        tokio::select! {
            biased;
            res = &mut fut => {
                while let Ok(delta) = inner_rx.try_recv() {
                    let _ = on_delta.send(delta);
                }
                return res;
            }
            delta = inner_rx.recv(), if rx_open => match delta {
                Some(delta) => {
                    let _ = on_delta.send(delta);
                    let next = (tokio::time::Instant::now() + idle_timeout).min(hard_deadline);
                    if next > deadline {
                        deadline = next;
                        sleep.as_mut().reset(deadline);
                    }
                }
                None => rx_open = false,
            },
            _ = &mut sleep => {
                return Err("Провайдер не ответил вовремя".to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stream_timeout_extends_while_deltas_flow() {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let fut = async move {
            for i in 0..5 {
                tokio::time::sleep(Duration::from_millis(60)).await;
                let _ = in_tx.send(format!("part{i} "));
            }
            Ok(json!({"answer": "ok"}))
        };
        let res = run_stream_with_idle_timeout(
            fut,
            Duration::from_millis(120),
            Duration::from_millis(120),
            Duration::from_secs(2),
            out_tx,
            in_rx,
        )
        .await
        .unwrap();
        assert_eq!(res["answer"], "ok");
        let mut got = Vec::new();
        while let Ok(d) = out_rx.try_recv() {
            got.push(d);
        }
        assert_eq!(got.len(), 5);
    }

    #[tokio::test]
    async fn stream_timeout_fires_on_silent_start_or_midstream_stall() {
        let (out_tx, _out_rx) = mpsc::unbounded_channel();
        let (_in_tx, in_rx) = mpsc::unbounded_channel();
        let err = run_stream_with_idle_timeout(
            std::future::pending::<Result<Value, String>>(),
            Duration::from_millis(60),
            Duration::from_millis(60),
            Duration::from_secs(1),
            out_tx,
            in_rx,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Провайдер не ответил вовремя");

        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let fut = async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = in_tx.send("hello".into());
            std::future::pending::<Result<Value, String>>().await
        };
        let err = run_stream_with_idle_timeout(
            fut,
            Duration::from_millis(80),
            Duration::from_millis(70),
            Duration::from_secs(1),
            out_tx,
            in_rx,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Провайдер не ответил вовремя");
        assert_eq!(out_rx.try_recv().unwrap(), "hello");
    }

    #[tokio::test]
    async fn stream_timeout_respects_hard_total_cap() {
        let (out_tx, _out_rx) = mpsc::unbounded_channel();
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let fut = async move {
            loop {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let _ = in_tx.send("tick".into());
            }
        };
        let err = run_stream_with_idle_timeout(
            fut,
            Duration::from_millis(100),
            Duration::from_millis(100),
            Duration::from_millis(160),
            out_tx,
            in_rx,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Провайдер не ответил вовремя");
    }
}
