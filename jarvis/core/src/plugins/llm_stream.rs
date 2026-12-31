//! Один набор потоков на соединение API 2. Отмена запроса сразу отзывает его stream_id.
use jarvis_plugin_sdk::process::rpc::Peer;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Mutex, time::Duration};
use tokio::sync::mpsc::UnboundedSender;

const LIMIT: usize = 32 * 1024;

#[derive(Default)]
pub(super) struct Streams {
    active: Mutex<HashMap<String, Output>>,
}

struct Output {
    tx: UnboundedSender<String>,
    sent: String,
}

struct Active<'a>(&'a Streams, String);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.active.lock().unwrap().remove(&self.1);
    }
}

impl Streams {
    pub fn delta(&self, params: &Value) -> Result<Value, String> {
        let id = params["stream_id"].as_str().ok_or("invalid_stream_id")?;
        let text = params["text"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("invalid_text")?;
        let mut streams = self.active.lock().unwrap();
        let out = streams.get_mut(id).ok_or("stream_closed")?;
        if out.sent.len() + text.len() > LIMIT {
            return Err("text_too_long".into());
        }
        out.tx.send(text.into()).map_err(|_| "stream_closed")?;
        out.sent.push_str(text);
        Ok(Value::Null)
    }

    pub async fn chat(
        &self,
        peer: &Peer,
        mut request: Value,
        tx: &UnboundedSender<String>,
    ) -> Result<Value, String> {
        let active = Active(self, crate::settings::rand_hex(16));
        request["stream_id"] = json!(active.1);
        self.active.lock().unwrap().insert(
            active.1.clone(),
            Output {
                tx: tx.clone(),
                sent: String::new(),
            },
        );
        let reply = peer
            .call("llm.chat", request, Duration::from_secs(30))
            .await?;
        let out = self.active.lock().unwrap().remove(&active.1).unwrap();
        let answer = reply
            .as_str()
            .or_else(|| reply["text"].as_str())
            .unwrap_or_default();
        let tools = reply["tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty());
        if answer.len() > LIMIT || (!tools && answer.trim().is_empty()) {
            return Err("Текстовый плагин вернул пустой или слишком длинный ответ".into());
        }
        let tail = answer
            .strip_prefix(&out.sent)
            .ok_or("Ответ плагина расходится с потоком текста")?;
        if !tail.is_empty() && (!tools || !out.sent.is_empty()) {
            tx.send(tail.to_owned()).map_err(|_| "stream_closed")?;
        }
        if tools && !out.sent.is_empty() {
            tx.send("\n".into()).map_err(|_| "stream_closed")?;
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{duplex, split};
    use tokio::sync::{Notify, mpsc};

    fn connect(
        streams: Arc<Streams>,
        handler: jarvis_plugin_sdk::process::rpc::Handler,
    ) -> (Peer, Peer) {
        let (a, b) = duplex(65536);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let host = Peer::open(
            ar,
            aw,
            Box::new(move |_, method, params| {
                assert_eq!(method, "llm.delta");
                let result = streams.delta(&params);
                Box::pin(async move { result })
            }),
        );
        (host, Peer::open(br, bw, handler))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_api2_llm_can_opt_in() {
        let mut m = super::super::Manifest {
            id: "sample-llm".into(),
            name: "Sample".into(),
            category: "assistant".into(),
            kind: "rust".into(),
            api: 2,
            arch: super::super::arch().into(),
            main: "plugin".into(),
            provides: vec!["llm".into(), "llm_stream".into()],
            ..Default::default()
        };
        m.validate().unwrap();
        m.api = 1;
        assert!(m.validate().is_err());
        m.api = 2;
        m.provides.remove(0);
        assert!(m.validate().is_err());
        m.kind = "lua".into();
        m.provides.push("llm".into());
        assert!(m.validate().is_err());
    }

    #[tokio::test]
    async fn early_text_then_only_missing_tail() {
        let streams = Arc::new(Streams::default());
        let release = Arc::new(Notify::new());
        let wait = release.clone();
        let (host, plugin) = connect(
            streams.clone(),
            Box::new(move |peer, method, params| {
                let wait = wait.clone();
                Box::pin(async move {
                    assert_eq!(method, "llm.chat");
                    let id = &params["stream_id"];
                    peer.call(
                        "llm.delta",
                        json!({"stream_id":id,"text":"Первое предложение."}),
                        Duration::from_secs(1),
                    )
                    .await?;
                    wait.notified().await;
                    Ok(json!({"text":"Первое предложение. Второе."}))
                })
            }),
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let read = async {
            let first = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap();
            assert_eq!(first.unwrap(), "Первое предложение.");
            release.notify_one();
        };
        let (result, ()) = tokio::join!(streams.chat(&host, json!({}), &tx), read);
        assert_eq!(result.unwrap()["text"], "Первое предложение. Второе.");
        assert_eq!(rx.try_recv().unwrap(), " Второе.");
        assert!(rx.try_recv().is_err());
        assert!(streams.active.lock().unwrap().is_empty());
        plugin.close();
    }

    #[tokio::test]
    async fn cancellation_rejects_late_foreign_and_oversized_deltas() {
        let streams = Arc::new(Streams::default());
        let (ids, mut id) = mpsc::unbounded_channel();
        let (host, plugin) = connect(
            streams.clone(),
            Box::new(move |_, _, params| {
                ids.send(params["stream_id"].clone()).unwrap();
                Box::pin(std::future::pending())
            }),
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let id = {
            let req = streams.chat(&host, json!({}), &tx);
            tokio::pin!(req);
            let id = tokio::select! {
                _ = &mut req => panic!("request completed before cancellation"),
                id = id.recv() => id.unwrap(),
            };
            let delta = json!({"stream_id":id,"text":"да"});
            assert_eq!(
                Streams::default().delta(&delta).unwrap_err(),
                "stream_closed"
            );
            let large = json!({"stream_id":id,"text":"я".repeat(LIMIT)});
            assert_eq!(streams.delta(&large).unwrap_err(), "text_too_long");
            streams.delta(&delta).unwrap();
            id
        };
        assert_eq!(rx.try_recv().unwrap(), "да");
        assert!(
            streams
                .delta(&json!({"stream_id":id,"text":"поздно"}))
                .is_err()
        );
        drop(tx);
        assert!(rx.recv().await.is_none());
        plugin.close();
    }

    #[tokio::test]
    async fn tools_are_not_spoken_and_final_text_is_not_duplicated() {
        let streams = Arc::new(Streams::default());
        let (host, plugin) = connect(
            streams.clone(),
            Box::new(|peer, _, params| {
                Box::pin(async move {
                    let reply = &params["reply"];
                    if let Some(text) = params.get("delta") {
                        peer.call(
                            "llm.delta",
                            json!({"stream_id":params["stream_id"],"text":text}),
                            Duration::from_secs(1),
                        )
                        .await?;
                    }
                    Ok(reply.clone())
                })
            }),
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let tools = json!({"text":"Проверю.","tool_calls":[{"name":"time"}]});
        assert_eq!(
            streams
                .chat(&host, json!({"delta":"Проверю.","reply":tools}), &tx)
                .await
                .unwrap(),
            tools
        );
        assert_eq!(rx.try_recv().unwrap(), "Проверю.");
        assert_eq!(rx.try_recv().unwrap(), "\n");
        streams
            .chat(&host, json!({"reply":"Полдень."}), &tx)
            .await
            .unwrap();
        assert_eq!(rx.try_recv().unwrap(), "Полдень.");
        assert!(rx.try_recv().is_err());
        assert!(
            streams
                .chat(&host, json!({"delta":"Один","reply":"Два"}), &tx)
                .await
                .is_err()
        );
        plugin.close();
    }
}
