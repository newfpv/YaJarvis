//! Framed JSON for independently installed Rust executables.
pub mod rpc;
use super::{Map, Plugin, Value, json};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const API: u64 = 1;
const MAX_FRAME: usize = 4 << 20;
/// Большой ответ — ошибка этого вызова, а не конец плагина (#610).
pub const TOO_LARGE: &str = "Ответ слишком большой: больше 4 МБ";

pub async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<Value> {
    let bytes = reader.read_u32_le().await? as usize;
    if bytes == 0 || bytes > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid plugin frame length",
        ));
    }
    let mut data = vec![0; bytes];
    reader.read_exact(&mut data).await?;
    serde_json::from_slice(&data).map_err(io::Error::other)
}

pub async fn write_frame(writer: &mut (impl AsyncWrite + Unpin), value: &Value) -> io::Result<()> {
    let data = serde_json::to_vec(value).map_err(io::Error::other)?;
    if data.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Plugin frame is too large",
        ));
    }
    writer.write_u32_le(data.len() as u32).await?;
    writer.write_all(&data).await?;
    writer.flush().await
}

pub struct Init {
    pub settings: Map<String, Value>,
    pub info: Value,
}

/// Runs the plugin over stdin/stdout. The current directory holds its data.
/// Use stderr for diagnostics and stdout only for the protocol.
pub async fn serve(start: impl FnOnce(Init) -> Result<Box<dyn Plugin>, String>) -> io::Result<()> {
    let mut input = tokio::io::stdin();
    let mut output = tokio::io::stdout();
    let init = read_frame(&mut input).await?;
    if init["method"] != "init" || init["params"]["api"] != API {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unsupported plugin protocol",
        ));
    }
    let result = start(Init {
        settings: init["params"]["settings"]
            .as_object()
            .cloned()
            .unwrap_or_default(),
        info: init["params"]["info"].clone(),
    });
    let plugin = match result {
        Ok(plugin) => plugin,
        Err(message) => {
            write_frame(&mut output, &json!({"error": message})).await?;
            return Ok(());
        }
    };
    let result = async {
        write_frame(
            &mut output,
            &json!({"result": {"api": API, "tools": plugin.tools()}}),
        )
        .await?;
        loop {
            let call = read_frame(&mut input).await?;
            let method = call["method"].as_str().unwrap_or("");
            let params = call["params"].clone();
            let result = match method {
                "shutdown" => break Ok(()),
                "configure" => {
                    plugin.configure(params.as_object().cloned().unwrap_or_default());
                    Ok(Value::Null)
                }
                _ => plugin.request(method, params).await,
            };
            let reply = match result {
                Ok(value) => json!({"result": value}),
                Err(error) => json!({"error": error}),
            };
            match write_frame(&mut output, &reply).await {
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    write_frame(&mut output, &json!({"error": TOO_LARGE})).await?;
                }
                sent => sent?,
            }
        }
    }
    .await;
    plugin.stop();
    result
}

/// Протокол 2: двусторонний RPC. Плагин может сам звать ядро (`plugins.call`, `music.spectrum`,
/// `realtime.event`…), ядро зовёт плагин параллельно (до 24 запросов сразу).
pub const RPC_API: u64 = rpc::PROTOCOL;

/// Связь плагина с ядром для обратных вызовов. Клонируется дёшево.
#[derive(Clone)]
pub struct HostLink(rpc::Peer);

impl HostLink {
    /// Вызов метода ядра. Ошибки (`Плагин занят`, нет права в манифесте…) приходят строкой.
    pub async fn call(&self, method: &str, params: Value, timeout: std::time::Duration) -> Result<Value, String> {
        self.0.call(method, params, timeout).await
    }
    /// Инструменты других запущенных плагинов (право `plugins`).
    pub async fn plugins(&self) -> Result<Value, String> {
        self.call("plugins.list", Value::Null, std::time::Duration::from_secs(5)).await
    }
    /// Вызов инструмента другого плагина (право `plugins`). Ответ: `{ok, result | error+code, request_id, ms}`.
    pub async fn call_plugin(&self, id: &str, tool: &str, arguments: Value, timeout_ms: u64) -> Result<Value, String> {
        let wait = std::time::Duration::from_millis(timeout_ms.clamp(1000, 60_000) + 2000);
        self.call("plugins.call", json!({"id": id, "tool": tool, "arguments": arguments, "timeout_ms": timeout_ms}), wait).await
    }
    /// Спектр музыки, цвета обложки и кольца (право `spectrum`).
    pub async fn spectrum(&self) -> Result<Value, String> {
        self.call("music.spectrum", Value::Null, std::time::Duration::from_secs(2)).await
    }
    /// Возможности RGB-кольца (право `led.rgb`). Проверяйте supported перед записью.
    pub async fn led_capabilities(&self) -> Result<Value, String> {
        self.call("led.rgb.capabilities", Value::Null, std::time::Duration::from_secs(2)).await
    }
    /// Кадр трёх зон Лайт 2: RGB 0..255, TTL 50..=2000 мс, не чаще 20 кадров/с.
    pub async fn led_set_rgb(&self, zones: [[u8; 3]; 3], ttl_ms: u64) -> Result<(), String> {
        self.call("led.rgb.set", json!({"zones": zones, "ttl_ms": ttl_ms}), std::time::Duration::from_secs(2)).await.map(|_| ())
    }
    /// Вернуть своё кольцо системе. false — у этого плагина нет активной аренды.
    pub async fn led_release(&self) -> Result<bool, String> {
        self.call("led.rgb.release", Value::Null, std::time::Duration::from_secs(2)).await
            .and_then(|v| v.as_bool().ok_or_else(|| "invalid response for led.rgb.release".into()))
    }
    /// Следующий кусок озвучиваемого текста из llm.chat. Дождитесь подтверждения
    /// перед отправкой следующего фрагмента. При отмене запроса вернётся stream_closed.
    pub async fn llm_delta(&self, stream_id: &str, text: &str) -> Result<(), String> {
        self.call("llm.delta", json!({"stream_id":stream_id,"text":text}), std::time::Duration::from_secs(3))
            .await.map(|_| ())
    }
    /// Маршрутизация сети для «Плагины» (право `network`): `{}` напрямую, `{socks,user,pass}` через VPN, `{error}`.
    pub async fn network(&self) -> Result<Value, String> {
        self.call("network", Value::Null, std::time::Duration::from_secs(3)).await
    }
    /// Отложенный ответ голосового инструмента по `continuation.ticket`. Право `dialog.complete`.
    /// Успех подтверждает приём результата в очередь. Озвучивание зависит от состояния разговора.
    pub async fn complete_dialog(&self, ticket: &str, result: &str) -> Result<(), String> {
        self.call("dialog.complete", json!({"ticket":ticket, "result":result}), std::time::Duration::from_secs(5))
            .await.map(|_| ())
    }

    /// Зарегистрировать внешний источник (право `system.source`).
    pub async fn source_register(&self, source: Value) -> Result<Value, String> {
        self.call("system.source.register", source, std::time::Duration::from_secs(5)).await
    }
    /// Обновить зарегистрированный источник (право `system.source`).
    pub async fn source_update(&self, source: Value) -> Result<Value, String> {
        self.call("system.source.update", source, std::time::Duration::from_secs(5)).await
    }
    /// Захватить эксклюзивное владение источником (право `system.source`).
    pub async fn source_claim(&self, id: Option<&str>) -> Result<Value, String> {
        let params = id.map_or(Value::Null, |id| json!({"id": id}));
        self.call("system.source.claim", params, std::time::Duration::from_secs(5)).await
    }
    /// Освободить источник и снять его из реестра (право `system.source`).
    pub async fn source_release(&self, id: Option<&str>) -> Result<Value, String> {
        let params = id.map_or(Value::Null, |id| json!({"id": id}));
        self.call("system.source.release", params, std::time::Duration::from_secs(5)).await
    }
    /// Состояние источников/preemption (право `system.source`).
    pub async fn source_status(&self) -> Result<Value, String> {
        self.call("system.source.status", Value::Null, std::time::Duration::from_secs(3)).await
    }
    /// Системная громкость (право `system.volume`): `{percent, muted, ducked}`.
    pub async fn volume_get(&self) -> Result<Value, String> {
        self.call("system.volume.get", Value::Null, std::time::Duration::from_secs(3)).await
    }
    /// Выставить системную громкость 0..100 (право `system.volume`); `origin` — для эхо-подавления.
    pub async fn volume_set(&self, percent: i64, origin: &str) -> Result<Value, String> {
        self.call("system.volume.set", json!({"percent": percent, "origin": origin}), std::time::Duration::from_secs(8)).await
    }
    /// Переключить mute колонки (право `system.volume`).
    pub async fn volume_mute(&self, muted: bool, origin: &str) -> Result<Value, String> {
        self.call("system.volume.mute", json!({"muted": muted, "origin": origin}), std::time::Duration::from_secs(8)).await
    }
    /// Опубликовать сервис в общем mDNS-ответчике (право `system.mdns`).
    pub async fn mdns_advertise(&self, service: &str, instance: &str, port: u16, txt: Value, host: Option<&str>) -> Result<Value, String> {
        self.call("mdns.advertise", json!({
            "service": service, "instance": instance, "port": port, "txt": txt, "host": host,
        }), std::time::Duration::from_secs(5)).await
    }

    /// Снять сервис из mDNS-ответчика (право `system.mdns`).
    pub async fn mdns_withdraw(&self, service: &str, instance: &str) -> Result<Value, String> {
        self.call("mdns.withdraw", json!({"service": service, "instance": instance}), std::time::Duration::from_secs(5)).await
    }

    /// Текущий адрес/подсеть (право `network` или `system.mdns`).
    pub async fn net_status(&self) -> Result<Value, String> {
        self.call("net.status", Value::Null, std::time::Duration::from_secs(3)).await
    }

    /// Событие Realtime-разговора (`provides: ["realtime"]`).
    pub async fn realtime_event(&self, id: &str, kind: &str, value: Value, last: bool) -> Result<(), String> {
        self.call("realtime.event", json!({"id": id, "kind": kind, "value": value, "final": last}), std::time::Duration::from_secs(5))
            .await
            .map(|_| ())
    }
    /// Выполнить инструмент Джарвиса для Realtime-модели. Ответ — текст результата.
    pub async fn realtime_tool(&self, id: &str, name: &str, arguments: Value) -> Result<String, String> {
        let reply = self
            .call("realtime.tool", json!({"id": id, "name": name, "arguments": arguments}), std::time::Duration::from_secs(110))
            .await?;
        Ok(reply["result"].as_str().unwrap_or_default().to_owned())
    }
    /// Открыть приватный UNIX-сокет внешнего аудио (`provides: ["audio_tap"]`, `permissions: ["audio.tap"]`).
    pub async fn audio_tap_open(&self) -> Result<String, String> {
        let reply = self
            .call("audio.tap.open", Value::Null, std::time::Duration::from_secs(5))
            .await?;
        reply["socket"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Ядро не вернуло путь сокета audio.tap".into())
    }
    /// Задать маршруты каналов (`voice`, `cue`, `music`: `{local?: bool, tap?: bool}`).
    pub async fn audio_tap_route(&self, routes: Value) -> Result<Value, String> {
        self.call("audio.tap.route", routes, std::time::Duration::from_secs(5)).await
    }
    /// Закрыть сессию `audio.tap` и вернуть воспроизведение на локальный динамик.
    pub async fn audio_tap_close(&self) -> Result<(), String> {
        self.call("audio.tap.close", Value::Null, std::time::Duration::from_secs(5))
            .await
            .map(|_| ())
    }
}

/// Как [`serve`], но по протоколу 2 (`"api": 2` в plugin.json). `start` получает [`HostLink`]
/// для обратных вызовов ядра. Запросы ядра идут в `Plugin::request` параллельно.
pub async fn serve_rpc(
    start: impl FnOnce(Init, HostLink) -> Result<Box<dyn Plugin>, String> + Send + 'static,
) -> io::Result<()> {
    use std::sync::{Arc, Mutex};
    type Slot = Arc<Mutex<Option<Arc<dyn Plugin>>>>;
    let slot: Slot = Arc::default();
    let start = Arc::new(Mutex::new(Some(start)));
    let handler_slot = slot.clone();
    let peer = rpc::Peer::open(
        tokio::io::stdin(),
        tokio::io::stdout(),
        Box::new(move |peer, method, params| {
            let slot = handler_slot.clone();
            let start = start.clone();
            Box::pin(async move {
                if method == "init" {
                    if params["api"] != RPC_API {
                        return Err("Unsupported plugin protocol".into());
                    }
                    let start = start.lock().unwrap().take().ok_or("Плагин уже запущен")?;
                    let init = Init {
                        settings: params["settings"].as_object().cloned().unwrap_or_default(),
                        info: params["info"].clone(),
                    };
                    let plugin: Arc<dyn Plugin> = Arc::from(start(init, HostLink(peer))?);
                    let tools = plugin.tools();
                    *slot.lock().unwrap() = Some(plugin);
                    return Ok(json!({"api": RPC_API, "tools": tools}));
                }
                let plugin = slot.lock().unwrap().clone().ok_or("Плагин ещё не запущен")?;
                match method.as_str() {
                    "shutdown" => {
                        plugin.stop();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            peer.close();
                        });
                        Ok(Value::Null)
                    }
                    "configure" => {
                        plugin.configure(params.as_object().cloned().unwrap_or_default());
                        Ok(Value::Null)
                    }
                    _ => plugin.request(&method, params).await,
                }
            })
        }),
    );
    peer.closed().await;
    if let Some(plugin) = slot.lock().unwrap().take() {
        plugin.stop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn source_commands_keep_the_id_and_propagate_refusals() {
        let (client, server) = tokio::io::duplex(1024);
        let (rx, tx) = tokio::io::split(client);
        let host = HostLink(rpc::Peer::open(
            rx, tx, Box::new(|_, _, _| Box::pin(async { Err("unexpected event".into()) })),
        ));
        let (rx, tx) = tokio::io::split(server);
        let core = rpc::Peer::open(
            rx, tx,
            Box::new(|_, method, params| Box::pin(async move {
                match method.as_str() {
                    "system.source.register" if params == json!({"kind":"dlna","id":"room"}) => Ok(json!("room")),
                    "system.source.update" if params == json!({"state":"playing"}) => Ok(json!(true)),
                    "system.source.claim" if params == json!({"id":"room"}) => Err("Занято".into()),
                    "system.source.release" if params.is_null() => Ok(json!({"released":true})),
                    "system.source.status" if params.is_null() => Ok(json!({"sources":[]})),
                    _ => Err("unexpected source command".into()),
                }
            })),
        );
        assert_eq!(host.source_register(json!({"kind":"dlna","id":"room"})).await.unwrap(), "room");
        assert_eq!(host.source_update(json!({"state":"playing"})).await.unwrap(), true);
        assert_eq!(host.source_claim(Some("room")).await.unwrap_err(), "Занято");
        assert_eq!(host.source_release(None).await.unwrap()["released"], true);
        assert_eq!(host.source_status().await.unwrap()["sources"], json!([]));
        core.close();
    }

    #[tokio::test]
    async fn volume_commands_keep_the_remote_tag_and_report_a_refusal() {
        let (client, server) = tokio::io::duplex(1024);
        let (rx, tx) = tokio::io::split(client);
        let host = HostLink(rpc::Peer::open(
            rx,
            tx,
            Box::new(|_, _, _| Box::pin(async { Err("unexpected event".into()) })),
        ));
        let (rx, tx) = tokio::io::split(server);
        let core = rpc::Peer::open(
            rx,
            tx,
            Box::new(|_, method, params| Box::pin(async move {
                match method.as_str() {
                    "system.volume.get" if params.is_null() => {
                        Ok(json!({"percent":30, "muted":true, "ducked":false}))
                    }
                    "system.volume.set" if params == json!({"percent":34,"origin":"dial"}) => {
                        Ok(json!({"percent":35}))
                    }
                    "system.volume.mute" if params == json!({"muted":false,"origin":"dial"}) => {
                        Err("Громкость занята".into())
                    }
                    _ => Err("unexpected volume command".into()),
                }
            })),
        );
        assert_eq!(host.volume_get().await.unwrap()["muted"], true);
        assert_eq!(host.volume_set(34, "dial").await.unwrap()["percent"], 35);
        assert_eq!(host.volume_mute(false, "dial").await.unwrap_err(), "Громкость занята");
        core.close();
    }

    #[tokio::test]
    async fn roundtrip_and_reject_oversized_frame() {
        let (mut writer, mut reader) = tokio::io::duplex(256);
        let value = json!({"method": "init", "params": {"api": API}});
        write_frame(&mut writer, &value).await.unwrap();
        assert_eq!(read_frame(&mut reader).await.unwrap(), value);
        writer.write_u32_le((MAX_FRAME + 1) as u32).await.unwrap();
        assert_eq!(
            read_frame(&mut reader).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
