//! Optional cloud providers. Each provider is independently selected at compile time.
use serde_json::{Value,json};
use std::{time::Duration,net::SocketAddr,sync::Mutex};
use base64::{Engine,engine::general_purpose::STANDARD};
pub type Socket=tokio_tungstenite::WebSocketStream<reqwest::Upgraded>;
pub use tokio_tungstenite::tungstenite::Message;

pub struct Provider {
    id:&'static str,
    base:reqwest::Url,
    client:Mutex<Option<(Value,reqwest::Client)>>,
    stream_client:Mutex<Option<(Value,reqwest::Client)>>,
    websocket:Mutex<Option<(Value,reqwest::Client)>>,
}
impl Provider {
    pub fn new(id:&str)->Result<Self,String> {
        let (id,url):(&'static str,&str)=match id {
            #[cfg(feature="openai")] "openai"=>("openai","https://api.openai.com/"),
            #[cfg(feature="gemini")] "gemini"=>("gemini","https://generativelanguage.googleapis.com/"),
            #[cfg(feature="grok")] "grok"=>("grok","https://api.x.ai/"),
            #[cfg(feature="elevenlabs")] "elevenlabs"=>("elevenlabs","https://api.elevenlabs.io/"),
            _=>return Err("Провайдер не включён в сборку".into()),
        };
        Ok(Self{id,base:reqwest::Url::parse(url).map_err(|e|e.to_string())?,client:Mutex::default(),stream_client:Mutex::default(),websocket:Mutex::default()})
    }
    pub fn id(&self)->&'static str{self.id}
    pub async fn socket(&self,key:&str,network:&Value)->Result<Socket,String>{
        self.socket_for(key,network,None).await
    }
    pub async fn socket_for(&self,key:&str,network:&Value,session:Option<&Value>)->Result<Socket,String>{
        if key.is_empty() || key.len()>4096 || key.bytes().any(|b|b<33 || b>126){return Err("Неверный API-ключ".into());}
        let secret=if self.id=="elevenlabs"{
            let session=session.filter(|s|s.is_object()).ok_or("Нужны настройки ElevenLabs Realtime")?;
            let value=self.request(json!({"key":key,"op":"realtime.session","body":{"session":session,"expires_after":{"seconds":600}}}),network.clone()).await?;
            Some(value["value"].as_str().filter(|s|!s.is_empty()&&s.len()<=4096&&s.bytes().all(|b|(33..=126).contains(&b))).ok_or("ElevenLabs не выдал вход для сессии")?.to_string())
        }else{None};
        let path=match self.id{
            #[cfg(feature="openai")] "openai" if session.is_some_and(|v| v["type"] == "transcription") => "v1/realtime?intent=transcription",
            #[cfg(feature="openai")] "openai"=>"v1/live/sessions",
            #[cfg(feature="grok")] "grok"=>"v1/realtime",
            #[cfg(feature="gemini")] "gemini"=>"ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
            #[cfg(feature="elevenlabs")] "elevenlabs"=>"v1/convai/realtime",
            _=>return Err("Нет голосового WebSocket у этого провайдера".into()),
        };
        let mut url=self.base.join(path).map_err(|_|"Неверный адрес провайдера")?;
        if self.id=="gemini"{url.query_pairs_mut().append_pair("key",key);}
        self.connect_ws(url, key, secret.as_deref(), network).await
    }
    pub async fn stt_socket(&self, key: &str, network: &Value, model: &str, language: &str, keyterms: &[String]) -> Result<Socket, String> {
        if key.is_empty() || key.len() > 4096 || key.bytes().any(|b| b < 33 || b > 126) {
            return Err("Неверный API-ключ".into());
        }
        let url = match self.id {
            #[cfg(feature = "elevenlabs")]
            "elevenlabs" => scribe_stt_url(&self.base, model, language, keyterms)?,
            #[cfg(feature = "gemini")]
            "gemini" => {
                let _ = keyterms;
                if !segment_valid(model) {
                    return Err("Неверная модель STT".into());
                }
                let mut url = self
                    .base
                    .join("ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent")
                    .map_err(|_| "Неверный адрес провайдера")?;
                url.query_pairs_mut().append_pair("key", key);
                url
            }
            _ => {
                let _ = (model, language, keyterms);
                return Err("Провайдер не поддерживает потоковое распознавание".into());
            }
        };
        self.connect_ws(url, key, None, network).await
    }
    async fn connect_ws(&self, url: reqwest::Url, key: &str, bearer: Option<&str>, network: &Value) -> Result<Socket, String> {
        use tokio_tungstenite::tungstenite::{handshake::{client::generate_key,derive_accept_key},protocol::{Role,WebSocketConfig}};
        let via_vpn = network["socks"].as_str().is_some();
        let build_ws = |c: reqwest::Client| {
            let nonce = generate_key();
            let expected = derive_accept_key(nonce.as_bytes());
            let request = c
                .get(url.clone())
                .header("Connection", "Upgrade")
                .header("Upgrade", "websocket")
                .header("Sec-WebSocket-Version", "13")
                .header("Sec-WebSocket-Key", nonce);
            let request = if self.id == "gemini" {
                request
            } else if let Some(secret) = bearer {
                request.bearer_auth(secret)
            } else {
                self.authenticate(request, key)
            };
            async move { (expected, request.send().await) }
        };
        let client = self.client_for(network, true)?;
        let (mut expected, first_res) = build_ws(client).await;
        let response = match first_res {
            Ok(resp) => resp,
            Err(err) => {
                let route_tag = if via_vpn { "vpn" } else { "direct" };
                eprintln!(
                    "{}: сетевой сбой WebSocket (route={route_tag}): {}",
                    self.id,
                    net_error_chain(&err, key)
                );
                if should_retry_transport(&err) {
                    self.websocket.lock().unwrap().take();
                    let fresh = build_client(network, true)?;
                    let (exp2, retry_res) = build_ws(fresh).await;
                    expected = exp2;
                    match retry_res {
                        Ok(resp) => resp,
                        Err(err2) => {
                            eprintln!(
                                "{}: повтор WebSocket не удался (route={route_tag}): {}",
                                self.id,
                                net_error_chain(&err2, key)
                            );
                            return Err(classify_net_error_with_route(
                                "Не подключиться к голосовому провайдеру",
                                &err2,
                                via_vpn,
                            ));
                        }
                    }
                } else {
                    return Err(classify_net_error_with_route(
                        "Не подключиться к голосовому провайдеру",
                        &err,
                        via_vpn,
                    ));
                }
            }
        };
        if response.status()!=101 || response.headers().get("Sec-WebSocket-Accept").and_then(|h|h.to_str().ok())!=Some(expected.as_str()) || response.headers().contains_key("Sec-WebSocket-Extensions") || response.headers().contains_key("Sec-WebSocket-Protocol"){
            let status = response.status();
            let retry_after = header_retry_after(response.headers());
            let mut response = response;
            let bytes = read_body(&mut response, 16 * 1024).await.unwrap_or_default();
            let detail = format_http_error_detail(key, retry_after, &bytes);
            if self.id == "gemini" && status.as_u16() == 404 {
                return Err(if detail.is_empty() {
                    "Gemini Live вернул HTTP 404 на адресе голосового WebSocket".into()
                } else {
                    format!("Gemini Live вернул HTTP 404 на адресе голосового WebSocket: {detail}")
                });
            }
            return Err(if detail.is_empty() {
                format!("{}: голосовой WebSocket отклонён (HTTP {})", self.id, status.as_u16())
            } else {
                format!("{}: голосовой WebSocket отклонён (HTTP {}) {detail}", self.id, status.as_u16())
            });
        }
        let upgraded=response.upgrade().await.map_err(|_|"Обрыв голосового соединения")?;
        let config=WebSocketConfig::default().max_message_size(Some(4*1024*1024)).max_frame_size(Some(4*1024*1024)).write_buffer_size(16*1024).max_write_buffer_size(256*1024);
        Ok(tokio_tungstenite::WebSocketStream::from_raw_socket(upgraded,Role::Client,Some(config)).await)
    }
    fn client_for(&self, network: &Value, websocket: bool) -> Result<reqwest::Client, String> {
        if let Some(error) = network["error"].as_str() {
            return Err(error.into());
        }
        if !network.is_object() {
            return Err("Хост не предоставил сетевой маршрут".into());
        }
        let mut saved = if websocket { &self.websocket } else { &self.client }.lock().unwrap();
        if let Some((route, client)) = saved.as_ref() {
            if route == network {
                return Ok(client.clone());
            }
        }
        let client = build_client(network, websocket)?;
        *saved = Some((network.clone(), client.clone()));
        Ok(client)
    }
    fn client_for_stream(&self, network: &Value) -> Result<reqwest::Client, String> {
        if let Some(error) = network["error"].as_str() {
            return Err(error.into());
        }
        if !network.is_object() {
            return Err("Хост не предоставил сетевой маршрут".into());
        }
        let mut saved = self.stream_client.lock().unwrap();
        if let Some((route, client)) = saved.as_ref() {
            if route == network {
                return Ok(client.clone());
            }
        }
        let client = build_client_with_timeout(network, false, None)?;
        *saved = Some((network.clone(), client.clone()));
        Ok(client)
    }
    pub fn close(&self) {
        self.client.lock().unwrap().take();
        self.stream_client.lock().unwrap().take();
        self.websocket.lock().unwrap().take();
    }
    fn authenticate(&self, request: reqwest::RequestBuilder, key: &str) -> reqwest::RequestBuilder {
        match self.id {
            "gemini" => request.header("x-goog-api-key", key),
            "elevenlabs" => request.header("xi-api-key", key),
            _ => request.bearer_auth(key),
        }
    }
    fn build_request(
        &self,
        client: &reqwest::Client,
        op: &str,
        params: &Value,
        model: &str,
        stt_audio: Option<&[u8]>,
    ) -> Result<(reqwest::RequestBuilder, bool), String> {
        let segment = segment_valid;
        let mut binary = false;
        let request = match (self.id, op) {
            #[cfg(feature = "elevenlabs")]
            ("elevenlabs", "realtime.session") => client
                .post(self.base.join("v1/convai/realtime/client_secrets").unwrap())
                .json(&params["body"]),
            (_, "settings.validate" | "models") => {
                let path = match self.id {
                    "gemini" => "v1beta/models",
                    "elevenlabs" => "v1/user/subscription",
                    _ => "v1/models",
                };
                client.get(self.base.join(path).map_err(|e| e.to_string())?)
            }
            #[cfg(feature = "openai")]
            ("openai", "text") => client
                .post(self.base.join("v1/responses").unwrap())
                .timeout(text_timeout(params))
                .json(&params["body"]),
            #[cfg(feature = "grok")]
            ("grok", "text") => client
                .post(self.base.join("v1/chat/completions").unwrap())
                .timeout(text_timeout(params))
                .json(&params["body"]),
            #[cfg(feature = "gemini")]
            ("gemini", "text" | "tts" | "stt") => {
                if !segment(model) {
                    return Err("Неверная модель Gemini".into());
                }
                client
                    .post(self.base.join(&format!("v1beta/models/{model}:generateContent")).unwrap())
                    .json(&params["body"])
            }
            #[cfg(feature = "gemini")]
            ("gemini", "interactions.create") => client
                .post(self.base.join("v1beta/interactions").unwrap())
                .json(&params["body"]),
            #[cfg(feature = "gemini")]
            ("gemini", "interactions.get") => {
                let id = params["id"].as_str().unwrap_or("");
                if !interaction_id_valid(id) {
                    return Err("Неверный ID задачи Gemini".into());
                }
                client.get(self.base.join(&format!("v1beta/interactions/{id}")).unwrap())
            }
            #[cfg(feature = "gemini")]
            ("gemini", "agents.list") => client.get(self.base.join("v1beta/agents").unwrap()),
            #[cfg(feature = "openai")]
            ("openai", "tts") => {
                binary = true;
                let mut body = params["body"].clone();
                body["response_format"] = json!("pcm");
                client
                    .post(self.base.join("v1/audio/speech").unwrap())
                    .json(&body)
            }
            #[cfg(feature = "elevenlabs")]
            ("elevenlabs", "tts") => {
                let voice = params["voice"].as_str().unwrap_or("");
                if !segment(voice) {
                    return Err("Неверный ID голоса".into());
                }
                binary = true;
                client
                    .post(self.base.join(&format!("v1/text-to-speech/{voice}")).unwrap())
                    .query(&[("output_format", "pcm_24000")])
                    .json(&params["body"])
            }
            #[cfg(feature = "elevenlabs")]
            ("elevenlabs", "voices") => client
                .get(self.base.join("v2/voices").unwrap())
                .query(&[("page_size", "100")]),
            #[cfg(any(feature = "openai", feature = "elevenlabs"))]
            ("openai" | "elevenlabs", "stt") => {
                let data = stt_audio.ok_or("Неверный звук STT")?.to_vec();
                let path = if self.id == "openai" {
                    "v1/audio/transcriptions"
                } else {
                    "v1/speech-to-text"
                };
                let field = if self.id == "openai" { "model" } else { "model_id" };
                if !segment(model) {
                    return Err("Неверная модель STT".into());
                }
                let (file_name, mime) = match params["format"].as_str().unwrap_or("wav").to_ascii_lowercase().as_str() {
                    "ogg" => ("speech.ogg", "audio/ogg"),
                    "mp3" => ("speech.mp3", "audio/mpeg"),
                    "m4a" => ("speech.m4a", "audio/mp4"),
                    "webm" => ("speech.webm", "audio/webm"),
                    _ => ("speech.wav", "audio/wav"),
                };
                let mut form = reqwest::multipart::Form::new()
                    .text(field, model.to_string())
                    .part("file", reqwest::multipart::Part::bytes(data).file_name(file_name).mime_str(mime).unwrap());
                if let Some(language) = params["language"].as_str().filter(|s| !s.is_empty()) {
                    form = form.text(
                        if self.id == "openai" { "language" } else { "language_code" },
                        language.to_string(),
                    );
                }
                if self.id == "elevenlabs" {
                    // Иначе кашель и смех приходят текстом: «(кашляет)» (#401).
                    form = form.text("tag_audio_events", "false");
                }
                let keyterms = extract_stt_keyterms(params);
                if !keyterms.is_empty() {
                    if self.id == "elevenlabs" && !model.starts_with("scribe_v1") {
                        for term in keyterms {
                            form = form.text("keyterms", term);
                        }
                    } else if self.id == "openai" {
                        form = form.text("prompt", openai_stt_prompt(&keyterms));
                    }
                }
                client.post(self.base.join(path).unwrap()).multipart(form)
            }
            _ => return Err(format!("{} не поддерживает операцию {op}", self.id)),
        };
        Ok((request, binary))
    }
    pub async fn request(&self, params: Value, network: Value) -> Result<Value, String> {
        let key = params["key"].as_str().unwrap_or("").trim();
        if key.is_empty() || key.len() > 4096 || key.bytes().any(|b| b < 33 || b > 126) {
            return Err("Неверный API-ключ".into());
        }
        let op = params["op"].as_str().unwrap_or("");
        if matches!(op, "text" | "tts" | "realtime.session" | "interactions.create")
            && !params["body"].is_object()
        {
            return Err("Нужен объект body".into());
        }
        if self.id == "gemini" && op == "stt" && !params["body"].is_object() {
            return Err("Нужен объект body".into());
        }
        if op == "realtime.session" && params["body"].to_string().len() > 128 * 1024 {
            return Err("Слишком большие настройки сессии".into());
        }
        let model = params["model"].as_str().unwrap_or("");
        if !segment_valid(model) && op == "text" { /* checked in build_request */ }
        let via_vpn = network["socks"].as_str().is_some();
        let fresh_http1 = op == "realtime.session";
        let mut active_client = if fresh_http1 {
            build_client(&network, true)?
        } else {
            self.client_for(&network, false)?
        };
        #[cfg(feature = "gemini")]
        if self.id == "gemini" && op == "settings.validate" {
            return self.validate_gemini_key(&active_client, key).await;
        }
        let stt_audio: Option<Vec<u8>> = if matches!(self.id, "openai" | "elevenlabs") && op == "stt" {
            let data = STANDARD
                .decode(params["audio"].as_str().unwrap_or(""))
                .map_err(|_| "Неверный звук STT")?;
            if data.len() > 8 * 1024 * 1024 || data.is_empty() {
                return Err("Звук STT: от 1 байта до 8 МБ".into());
            }
            Some(data)
        } else {
            None
        };
        let (request, binary) = self.build_request(&active_client, op, &params, model, stt_audio.as_deref())?;
        let mut response = match self.authenticate(request, key).send().await {
            Ok(resp) => resp,
            Err(err) => {
                let route_tag = if via_vpn { "vpn" } else { "direct" };
                eprintln!(
                    "{}: сетевой сбой (op={op}, route={route_tag}): {}",
                    self.id,
                    net_error_chain(&err, key)
                );
                if should_retry_transport(&err) {
                    if !fresh_http1 {
                        self.client.lock().unwrap().take();
                    }
                    active_client = build_client(&network, true)?;
                    let (retry_req, _) =
                        self.build_request(&active_client, op, &params, model, stt_audio.as_deref())?;
                    match self.authenticate(retry_req, key).send().await {
                        Ok(resp) => resp,
                        Err(err2) => {
                            eprintln!(
                                "{}: повтор не удался (op={op}, route={route_tag}): {}",
                                self.id,
                                net_error_chain(&err2, key)
                            );
                            return Err(classify_net_error_with_route(
                                "Нет соединения с провайдером",
                                &err2,
                                via_vpn,
                            ));
                        }
                    }
                } else {
                    return Err(classify_net_error_with_route(
                        "Нет соединения с провайдером",
                        &err,
                        via_vpn,
                    ));
                }
            }
        };
        let mut status = response.status();
        let mut retry_after = header_retry_after(response.headers());
        let limit = if binary { 16 * 1024 * 1024 } else { 4 * 1024 * 1024 };
        let mut bytes = read_body(&mut response, limit).await?;
        if self.id == "gemini"
            && (op == "text" || op == "tts" || op == "stt" || op.starts_with("interactions.") || op == "agents.list")
            && gemini_rejected_key(status, &bytes)
        {
            // Match the working Live API credential transport and keep the same network route.
            let (retry_req, _) =
                self.build_request(&active_client, op, &params, model, stt_audio.as_deref())?;
            let mut response = retry_req
                .query(&[("key", key)])
                .send()
                .await
                .map_err(|e| classify_net_error_with_route("Нет соединения с провайдером", &e, via_vpn))?;
            status = response.status();
            retry_after = header_retry_after(response.headers());
            bytes = read_body(&mut response, limit).await?;
        }
        if !status.is_success() {
            let detail = format_http_error_detail(key, retry_after, &bytes);
            return Err(format!("{} ответил {}: {detail}", self.id, status.as_u16()));
        }
        if binary {
            if bytes.len() % 2 != 0 {
                return Err("Неверный PCM от провайдера".into());
            }
            return Ok(json!({"audio": STANDARD.encode(bytes), "rate": 24000}));
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| "Провайдер вернул неверный JSON")?;
        #[cfg(feature = "gemini")]
        if self.id == "gemini" {
            if op == "tts" {
                return gemini_tts_result(&value);
            }
            if op == "stt" {
                return gemini_stt_result(&value);
            }
        }
        if op == "settings.validate" {
            let valid = match self.id {
                "gemini" => value["models"].is_array(),
                "elevenlabs" => value["character_limit"].is_number(),
                _ => value["data"].is_array(),
            };
            if !valid {
                return Err("Провайдер не подтвердил API-ключ".into());
            }
        }
        Ok(value)
    }

    /// Потоковый синтез речи (PCM 24 кГц s16le) без буферизации всего ответа и без base64.
    pub async fn tts_stream(&self, params: Value, network: Value) -> Result<(reqwest::Response, usize), String> {
        let key = params["key"].as_str().unwrap_or("").trim();
        if key.is_empty() || key.len() > 4096 || key.bytes().any(|b| b < 33 || b > 126) {
            return Err("Неверный API-ключ".into());
        }
        if !params["body"].is_object() {
            return Err("Нужен объект body".into());
        }
        let build = |client: &reqwest::Client| -> Result<reqwest::RequestBuilder, String> {
            match self.id {
                #[cfg(feature = "openai")]
                "openai" => {
                    let mut body = params["body"].clone();
                    body["response_format"] = json!("pcm");
                    Ok(client.post(self.base.join("v1/audio/speech").unwrap()).json(&body))
                }
                #[cfg(feature = "elevenlabs")]
                "elevenlabs" => {
                    let voice = params["voice"].as_str().unwrap_or("");
                    if !segment_valid(voice) {
                        return Err("Неверный ID голоса".into());
                    }
                    Ok(client
                        .post(self.base.join(&format!("v1/text-to-speech/{voice}/stream")).unwrap())
                        .query(&[("output_format", "pcm_24000")])
                        .json(&params["body"]))
                }
                _ => Err(format!("{} не поддерживает потоковый TTS", self.id)),
            }
        };
        let via_vpn = network["socks"].as_str().is_some();
        let active_client = self.client_for_stream(&network)?;
        let request = build(&active_client)?;
        let send_limit = Duration::from_secs(30);
        let route_label = if via_vpn { "через туннель" } else { "напрямую" };
        let mut response = match tokio::time::timeout(send_limit, self.authenticate(request, key).send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                if should_retry_transport(&err) {
                    self.stream_client.lock().unwrap().take();
                    let retry_client = build_client_with_timeout(&network, true, None)?;
                    let retry_req = build(&retry_client)?;
                    tokio::time::timeout(send_limit, self.authenticate(retry_req, key).send())
                        .await
                        .map_err(|_| format!("Нет соединения с провайдером: провайдер не ответил вовремя (маршрут: {route_label})"))?
                        .map_err(|e| classify_net_error_with_route("Нет соединения с провайдером", &e, via_vpn))?
                } else {
                    return Err(classify_net_error_with_route("Нет соединения с провайдером", &err, via_vpn));
                }
            }
            Err(_) => {
                return Err(format!(
                    "Нет соединения с провайдером: провайдер не ответил вовремя (маршрут: {route_label})"
                ));
            }
        };
        let status = response.status();
        if !status.is_success() {
            let retry_after = header_retry_after(response.headers());
            let bytes = read_body(&mut response, 256 * 1024).await.unwrap_or_default();
            let detail = format_http_error_detail(key, retry_after, &bytes);
            return Err(format!("{} ответил {}: {detail}", self.id, status.as_u16()));
        }
        Ok((response, 24000))
    }

    /// Потоковый текстовый запрос LLM (SSE): отдаёт дельты текста по мере генерации,
    /// а в конце возвращает JSON в том же формате, что и `request`.
    pub async fn request_stream(
        &self,
        params: Value,
        network: Value,
        on_delta: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> Result<Value, String> {
        let op = params["op"].as_str().unwrap_or("");
        if op != "text" || !matches!(self.id, "openai" | "grok" | "gemini") {
            return self.request(params, network).await;
        }
        let key = params["key"].as_str().unwrap_or("").trim();
        if key.is_empty() || key.len() > 4096 || key.bytes().any(|b| b < 33 || b > 126) {
            return Err("Неверный API-ключ".into());
        }
        if !params["body"].is_object() {
            return Err("Нужен объект body".into());
        }
        let model = params["model"].as_str().unwrap_or("");
        let build = |client: &reqwest::Client| -> Result<reqwest::RequestBuilder, String> {
            match self.id {
                #[cfg(feature = "openai")]
                "openai" => {
                    let mut body = params["body"].clone();
                    body["stream"] = json!(true);
                    Ok(client
                        .post(self.base.join("v1/responses").unwrap())
                        .header("Accept", "text/event-stream")
                        .json(&body))
                }
                #[cfg(feature = "grok")]
                "grok" => {
                    let mut body = params["body"].clone();
                    body["stream"] = json!(true);
                    Ok(client
                        .post(self.base.join("v1/chat/completions").unwrap())
                        .header("Accept", "text/event-stream")
                        .json(&body))
                }
                #[cfg(feature = "gemini")]
                "gemini" => {
                    if !segment_valid(model) {
                        return Err("Неверная модель Gemini".into());
                    }
                    Ok(client
                        .post(self.base.join(&format!("v1beta/models/{model}:streamGenerateContent")).unwrap())
                        .query(&[("alt", "sse")])
                        .header("Accept", "text/event-stream")
                        .json(&params["body"]))
                }
                _ => Err(format!("{} не поддерживает потоковый текст", self.id)),
            }
        };
        let via_vpn = network["socks"].as_str().is_some();
        let route_label = if via_vpn { "через туннель" } else { "напрямую" };
        let send_timeout = text_timeout(&params);
        let mut active_client = self.client_for_stream(&network)?;
        let req = build(&active_client)?;
        let mut response = match tokio::time::timeout(send_timeout, self.authenticate(req, key).send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                if should_retry_transport(&err) {
                    self.stream_client.lock().unwrap().take();
                    active_client = build_client_with_timeout(&network, true, None)?;
                    let retry_req = build(&active_client)?;
                    tokio::time::timeout(send_timeout, self.authenticate(retry_req, key).send())
                        .await
                        .map_err(|_| format!("Нет соединения с провайдером: провайдер не ответил вовремя (маршрут: {route_label})"))?
                        .map_err(|e| classify_net_error_with_route("Нет соединения с провайдером", &e, via_vpn))?
                } else {
                    return Err(classify_net_error_with_route("Нет соединения с провайдером", &err, via_vpn));
                }
            }
            Err(_) => {
                return Err(format!(
                    "Нет соединения с провайдером: провайдер не ответил вовремя (маршрут: {route_label})"
                ));
            }
        };
        let mut status = response.status();
        if !status.is_success() {
            let mut retry_after = header_retry_after(response.headers());
            let mut bytes = read_body(&mut response, 512 * 1024).await?;
            if self.id == "gemini" && gemini_rejected_key(status, &bytes) {
                let retry_req = build(&active_client)?;
                response = tokio::time::timeout(send_timeout, retry_req.query(&[("key", key)]).send())
                    .await
                    .map_err(|_| format!("Нет соединения с провайдером: провайдер не ответил вовремя (маршрут: {route_label})"))?
                    .map_err(|e| classify_net_error_with_route("Нет соединения с провайдером", &e, via_vpn))?;
                status = response.status();
                if !status.is_success() {
                    retry_after = header_retry_after(response.headers());
                    bytes = read_body(&mut response, 512 * 1024).await?;
                    let detail = format_http_error_detail(key, retry_after, &bytes);
                    return Err(format!("{} ответил {}: {detail}", self.id, status.as_u16()));
                }
            } else {
                let detail = format_http_error_detail(key, retry_after, &bytes);
                return Err(format!("{} ответил {}: {detail}", self.id, status.as_u16()));
            }
        }
        match self.id {
            #[cfg(feature = "openai")]
            "openai" => read_openai_responses_sse(response, &on_delta, send_timeout).await,
            #[cfg(feature = "grok")]
            "grok" => read_chat_completions_sse(response, &on_delta, send_timeout).await,
            #[cfg(feature = "gemini")]
            "gemini" => read_gemini_sse(response, &on_delta, send_timeout).await,
            _ => Err(format!("{} не поддерживает потоковый текст", self.id)),
        }
    }
}

#[cfg(any(feature = "openai", feature = "grok", feature = "gemini"))]
async fn read_sse_events(
    mut response: reqwest::Response,
    first_timeout: Duration,
    mut on_event: impl FnMut(&str) -> Result<bool, String>,
) -> Result<(), String> {
    const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
    const STREAM_MAX_TOTAL: Duration = Duration::from_secs(300);
    let mut pending = Vec::new();
    let mut total = 0usize;
    let mut saw_event = false;
    let started = tokio::time::Instant::now();
    loop {
        let remaining = STREAM_MAX_TOTAL.saturating_sub(started.elapsed());
        let wait = if saw_event { STREAM_IDLE_TIMEOUT } else { first_timeout }.min(remaining);
        if wait.is_zero() {
            return Err("Провайдер не ответил вовремя".into());
        }
        let chunk = match tokio::time::timeout(wait, response.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => break,
            Ok(Err(_)) => return Err("Обрыв потокового ответа провайдера".to_string()),
            Err(_) => return Err("Провайдер не ответил вовремя".into()),
        };
        total += chunk.len();
        if total > 16 * 1024 * 1024 {
            return Err("Слишком большой потоковый ответ провайдера".into());
        }
        pending.extend_from_slice(&chunk);
        while let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let text = std::str::from_utf8(&line)
                .map_err(|_| "Неверная кодировка SSE-ответа".to_string())?
                .trim_end();
            let Some(data) = text.strip_prefix("data:").map(str::trim_start) else {
                continue;
            };
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            saw_event = true;
            if on_event(data)? {
                return Ok(());
            }
        }
    }
    if !pending.is_empty() {
        let text = std::str::from_utf8(&pending)
            .map_err(|_| "Неверная кодировка SSE-ответа".to_string())?
            .trim();
        if let Some(data) = text.strip_prefix("data:").map(str::trim_start)
            && !data.is_empty()
            && data != "[DONE]"
        {
            let _ = on_event(data)?;
        }
    }
    Ok(())
}

#[cfg(feature = "openai")]
async fn read_openai_responses_sse(
    response: reqwest::Response,
    on_delta: &tokio::sync::mpsc::UnboundedSender<String>,
    first_timeout: Duration,
) -> Result<Value, String> {
    let mut output: Vec<Value> = Vec::new();
    let mut delta_text = String::new();
    let mut completed = false;
    read_sse_events(response, first_timeout, |data| {
        let event: Value = serde_json::from_str(data).map_err(|_| "Неверное SSE-событие OpenAI".to_string())?;
        match event["type"].as_str() {
            Some("response.output_text.delta") => {
                if let Some(delta) = event["delta"].as_str().filter(|s| !s.is_empty()) {
                    delta_text.push_str(delta);
                    let _ = on_delta.send(delta.to_owned());
                }
            }
            Some("response.output_item.done") => {
                if output.len() < 512 {
                    output.push(event["item"].clone());
                }
            }
            Some("response.completed") => {
                completed = true;
                if let Some(items) = event["response"]["output"].as_array().filter(|i| !i.is_empty()) {
                    output = items.clone();
                }
                return Ok(true);
            }
            Some("response.failed" | "response.incomplete" | "error") => {
                let msg = event["response"]["error"]["message"]
                    .as_str()
                    .or_else(|| event["error"]["message"].as_str())
                    .or_else(|| event["message"].as_str())
                    .unwrap_or("OpenAI не завершил потоковый ответ");
                return Err(msg.chars().take(200).collect());
            }
            _ => {}
        }
        Ok(false)
    })
    .await?;
    if !completed && output.is_empty() && delta_text.is_empty() {
        return Err("Ответ OpenAI оборван до завершения".into());
    }
    if output.is_empty() && !delta_text.is_empty() {
        output.push(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": delta_text}]}));
    }
    Ok(json!({"output": output}))
}

#[cfg(feature = "grok")]
async fn read_chat_completions_sse(
    response: reqwest::Response,
    on_delta: &tokio::sync::mpsc::UnboundedSender<String>,
    first_timeout: Duration,
) -> Result<Value, String> {
    let mut content = String::new();
    let mut calls: Vec<(String, String, String)> = Vec::new();
    read_sse_events(response, first_timeout, |data| {
        let event: Value = serde_json::from_str(data).map_err(|_| "Неверное SSE-событие Grok".to_string())?;
        if let Some(err) = event.get("error").filter(|e| !e.is_null()) {
            let msg = err["message"].as_str().unwrap_or("Grok вернул ошибку в потоке");
            return Err(msg.chars().take(200).collect());
        }
        let delta = &event["choices"][0]["delta"];
        if let Some(text) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            content.push_str(text);
            let _ = on_delta.send(text.to_owned());
        }
        if let Some(tc_list) = delta["tool_calls"].as_array() {
            for tc in tc_list {
                let idx = tc["index"].as_u64().unwrap_or(calls.len() as u64) as usize;
                if idx >= 32 {
                    return Err("Модель вернула слишком много инструментов".into());
                }
                while calls.len() <= idx {
                    calls.push((String::new(), String::new(), String::new()));
                }
                if let Some(id) = tc["id"].as_str().filter(|s| !s.is_empty()) {
                    calls[idx].0.push_str(id);
                }
                if let Some(name) = tc["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                    calls[idx].1.push_str(name);
                }
                if let Some(args) = tc["function"]["arguments"].as_str().filter(|s| !s.is_empty()) {
                    calls[idx].2.push_str(args);
                }
            }
        }
        Ok(false)
    })
    .await?;
    let mut msg = json!({"role": "assistant", "content": content});
    if !calls.is_empty() {
        let tc: Vec<Value> = calls
            .into_iter()
            .map(|(id, name, arguments)| json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments}}))
            .collect();
        msg["tool_calls"] = Value::Array(tc);
    }
    Ok(json!({"choices": [{"message": msg}]}))
}

#[cfg(feature = "gemini")]
async fn read_gemini_sse(
    response: reqwest::Response,
    on_delta: &tokio::sync::mpsc::UnboundedSender<String>,
    first_timeout: Duration,
) -> Result<Value, String> {
    let mut parts: Vec<Value> = Vec::new();
    let mut grounding: Option<Value> = None;
    read_sse_events(response, first_timeout, |data| {
        let event: Value = serde_json::from_str(data).map_err(|_| "Неверное SSE-событие Gemini".to_string())?;
        if let Some(err) = event.get("error").filter(|e| !e.is_null()) {
            let msg = err["message"].as_str().unwrap_or("Gemini вернул ошибку в потоке");
            return Err(msg.chars().take(200).collect());
        }
        let cand = &event["candidates"][0];
        if cand.get("groundingMetadata").is_some_and(|g| !g.is_null()) {
            grounding = Some(cand["groundingMetadata"].clone());
        }
        if let Some(chunk_parts) = cand["content"]["parts"].as_array() {
            for part in chunk_parts {
                if let Some(text) = part["text"].as_str().filter(|s| !s.is_empty()) {
                    let is_thought = part["thought"] == true;
                    if !is_thought {
                        let _ = on_delta.send(text.to_owned());
                    }
                    // Склеиваем подряд идущие текстовые части одного типа (не мысль / мысль) для компактной истории.
                    if let Some(last) = parts.last_mut()
                        && last.get("text").is_some()
                        && (last["thought"] == true) == is_thought
                        && last.get("functionCall").is_none()
                    {
                        if let Some(prev) = last["text"].as_str() {
                            let mut combined = prev.to_owned();
                            combined.push_str(text);
                            last["text"] = Value::String(combined);
                            continue;
                        }
                    }
                    parts.push(part.clone());
                } else if part["functionCall"].is_object() {
                    parts.push(part.clone());
                }
            }
        }
        Ok(false)
    })
    .await?;
    if parts.is_empty() {
        return Err("Gemini не вернул ответ".into());
    }
    let mut candidate = json!({"content": {"role": "model", "parts": parts}});
    if let Some(gm) = grounding {
        candidate["groundingMetadata"] = gm;
    }
    Ok(json!({"candidates": [candidate]}))
}

#[cfg(feature = "gemini")]
impl Provider {
    /// Речь Gemini по мере готовности: куски моно PCM 24 кГц уходят в `sound`, пока фраза ещё озвучивается.
    pub async fn speak(&self, params: Value, network: Value, mut sound: impl FnMut(Vec<u8>) + Send) -> Result<(), String> {
        let key = params["key"].as_str().unwrap_or("").trim();
        if key.is_empty() || key.len() > 4096 || key.bytes().any(|b| b < 33 || b > 126) {
            return Err("Неверный API-ключ".into());
        }
        let via_vpn = network["socks"].as_str().is_some();
        let client = self.client_for(&network, false)?;
        let request = || self.build_request(&client, "interactions.create", &params, "", None).map(|(request, _)| request);
        let failed = |e: reqwest::Error| classify_net_error_with_route("Нет соединения с провайдером", &e, via_vpn);
        let mut response = self.authenticate(request()?, key).send().await.map_err(failed)?;
        if !response.status().is_success() {
            let mut bytes = read_body(&mut response, 64 * 1024).await?;
            if gemini_rejected_key(response.status(), &bytes) {
                response = request()?.query(&[("key", key)]).send().await.map_err(failed)?;
                bytes = if response.status().is_success() { vec![] } else { read_body(&mut response, 64 * 1024).await? };
            }
            if !response.status().is_success() {
                let detail = format_http_error_detail(key, header_retry_after(response.headers()), &bytes);
                return Err(format!("gemini ответил {}: {detail}", response.status().as_u16()));
            }
        }
        let (mut events, mut odd, mut any) = (Events::default(), Vec::new(), false);
        while let Some(chunk) = response.chunk().await.map_err(|_| "Оборван ответ провайдера")? {
            for data in events.feed(&chunk)? {
                if data == "[DONE]" {
                    return if any { Ok(()) } else { Err("Gemini не вернул аудио".into()) };
                }
                let event: Value = serde_json::from_str(&data).map_err(|_| "Провайдер вернул неверный JSON")?;
                odd.extend(gemini_sound(&event)?);
                let whole = odd.len() & !1;
                if whole > 0 {
                    any = true;
                    let rest = odd.split_off(whole);
                    sound(std::mem::replace(&mut odd, rest));
                }
            }
        }
        if any { Ok(()) } else { Err("Gemini не вернул аудио".into()) }
    }
}

/// События SSE: строки `data:` до пустой строки.
#[cfg(feature = "gemini")]
#[derive(Default)]
struct Events {
    line: Vec<u8>,
    data: String,
}

#[cfg(feature = "gemini")]
impl Events {
    fn feed(&mut self, bytes: &[u8]) -> Result<Vec<String>, String> {
        let mut ready = vec![];
        for &b in bytes {
            if b != b'\n' {
                if self.line.len() >= 4 * 1024 * 1024 {
                    return Err("Слишком большой ответ провайдера".into());
                }
                self.line.push(b);
                continue;
            }
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.line)).trim_end_matches('\r').to_owned();
            if line.is_empty() {
                if !self.data.is_empty() {
                    ready.push(std::mem::take(&mut self.data));
                }
            } else if let Some(data) = line.strip_prefix("data:") {
                self.data.push_str(data.trim_start());
            }
        }
        Ok(ready)
    }
}

/// Звук из события потока, если он там есть.
#[cfg(feature = "gemini")]
fn gemini_sound(event: &Value) -> Result<Vec<u8>, String> {
    if event["event_type"] == "error" || event["error"].is_object() {
        let field = |name: &str| event["error"][name].as_str().map(str::to_owned).unwrap_or_else(|| event["error"][name].to_string());
        return Err(format!("gemini ответил {}: {}", field("code"), field("message")));
    }
    let delta = &event["delta"];
    if delta["type"] != "audio" {
        return Ok(vec![]);
    }
    let bytes = STANDARD.decode(delta["data"].as_str().unwrap_or("")).map_err(|_| "Gemini вернул некорректное аудио")?;
    let plain = delta["sample_rate"].as_u64().is_none_or(|rate| rate == 24000) && delta["channels"].as_u64().is_none_or(|n| n == 1);
    if !plain || bytes.starts_with(b"RIFF") {
        return Err("Gemini прислал поток в другом формате".into());
    }
    Ok(bytes)
}

#[cfg(feature = "gemini")]
fn gemini_stt_result(value: &Value) -> Result<Value, String> {
    let mut answer = String::new();
    if let Some(parts) = value["candidates"][0]["content"]["parts"].as_array() {
        for part in parts {
            if let Some(text) = part["text"].as_str().filter(|_| part["thought"] != true) {
                answer.push_str(text);
            }
        }
    }
    let text = answer.trim();
    // Тишина и шум дают пустой ответ. Ошибка только тогда, когда Gemini не ответил вовсе.
    if text.is_empty() && value["candidates"].as_array().is_none_or(Vec::is_empty) {
        return Err("Gemini не распознал речь".into());
    }
    Ok(json!({"text": text}))
}

#[cfg(feature = "gemini")]
fn gemini_tts_result(value: &Value) -> Result<Value, String> {
    let mut pcm = Vec::new();
    let mut rate = 0usize;
    for candidate in value["candidates"].as_array().into_iter().flatten() {
        let before = pcm.len();
        for part in candidate["content"]["parts"].as_array().into_iter().flatten() {
            let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data")) else {
                continue;
            };
            let Some(encoded) = inline["data"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let mime = inline["mimeType"]
                .as_str()
                .or_else(|| inline["mime_type"].as_str())
                .unwrap_or("");
            let bytes = STANDARD
                .decode(encoded)
                .map_err(|_| "Gemini вернул некорректное аудио")?;
            let (chunk, chunk_rate) = gemini_audio_pcm(&bytes, mime)?;
            if rate == 0 {
                rate = chunk_rate;
            } else if rate != chunk_rate {
                return Err("Gemini вернул части аудио с разной частотой".into());
            }
            pcm.extend_from_slice(&chunk);
        }
        if pcm.len() > before {
            break;
        }
    }
    if pcm.is_empty() || rate == 0 {
        return Err("Gemini не вернул аудио".into());
    }
    if !matches!(rate, 16000 | 24000 | 48000) {
        return Err(format!("Gemini TTS вернул неподдерживаемую частоту {rate} Гц"));
    }
    Ok(json!({"audio": STANDARD.encode(&pcm), "rate": rate}))
}

#[cfg(feature = "gemini")]
fn gemini_mime_number(mime: &str, key: &str) -> Option<usize> {
    mime.split(';').skip(1).find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        if !name.trim().eq_ignore_ascii_case(key) {
            return None;
        }
        let digits: String = value.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse().ok()
    })
}

#[cfg(feature = "gemini")]
fn gemini_audio_pcm(bytes: &[u8], mime: &str) -> Result<(Vec<u8>, usize), String> {
    let lower = mime.to_ascii_lowercase();
    if lower.starts_with("audio/wav")
        || lower.starts_with("audio/x-wav")
        || bytes.starts_with(b"RIFF")
    {
        return wav_pcm(bytes);
    }
    let channels = gemini_mime_number(mime, "channels").unwrap_or(1).max(1);
    let rate = gemini_mime_number(mime, "rate").unwrap_or(24000);
    downmix_pcm(bytes, channels, rate)
}

#[cfg(feature = "gemini")]
fn downmix_pcm(data: &[u8], channels: usize, rate: usize) -> Result<(Vec<u8>, usize), String> {
    if channels == 0 || rate == 0 {
        return Err("Gemini вернул аудио без частоты или каналов".into());
    }
    let frame = channels.saturating_mul(2);
    if frame == 0 {
        return Err("Gemini вернул аудио без частоты или каналов".into());
    }
    let usable = data.len() - data.len() % frame;
    if usable == 0 {
        return Err("Gemini вернул пустое аудио".into());
    }
    if channels == 1 {
        return Ok((data[..usable].to_vec(), rate));
    }
    let mut out = Vec::with_capacity(usable / channels);
    for frame_bytes in data[..usable].chunks_exact(frame) {
        let mut sum = 0i32;
        for channel in 0..channels {
            let i = channel * 2;
            sum += i16::from_le_bytes([frame_bytes[i], frame_bytes[i + 1]]) as i32;
        }
        let sample = (sum / channels as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    Ok((out, rate))
}

#[cfg(feature = "gemini")]
fn wav_pcm(bytes: &[u8]) -> Result<(Vec<u8>, usize), String> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("Gemini вернул некорректный WAV".into());
    }
    let mut pos = 12usize;
    let mut format = 0u16;
    let mut channels = 0usize;
    let mut rate = 0usize;
    let mut bits = 0usize;
    let mut data: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        let start = pos + 8;
        let end = start.saturating_add(size).min(bytes.len());
        let chunk = &bytes[start..end];
        if id == b"fmt " && chunk.len() >= 16 {
            format = u16::from_le_bytes([chunk[0], chunk[1]]);
            channels = u16::from_le_bytes([chunk[2], chunk[3]]) as usize;
            rate = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as usize;
            bits = u16::from_le_bytes([chunk[14], chunk[15]]) as usize;
            if format == 0xFFFE && chunk.len() >= 26 {
                format = u16::from_le_bytes([chunk[24], chunk[25]]);
            }
        } else if id == b"data" {
            data = Some(chunk);
        }
        pos = start.saturating_add(size).saturating_add(size & 1);
    }
    if format != 1 || bits != 16 || channels == 0 {
        return Err("Gemini вернул WAV в неподдерживаемом формате".into());
    }
    let data = data.filter(|d| !d.is_empty()).ok_or("Gemini вернул пустое аудио")?;
    downmix_pcm(data, channels, rate)
}

/// Конспект памяти большая модель пишет дольше минуты; обычному ответу хватает её.
fn text_timeout(params: &Value) -> Duration {
    Duration::from_secs(params["timeout"].as_u64().unwrap_or(60).clamp(1, 120))
}
fn build_client(network: &Value, force_http1_fresh: bool) -> Result<reqwest::Client, String> {
    build_client_with_timeout(network, force_http1_fresh, Some(Duration::from_secs(60)))
}
fn build_client_with_timeout(
    network: &Value,
    force_http1_fresh: bool,
    timeout: Option<Duration>,
) -> Result<reqwest::Client, String> {
    if let Some(error) = network["error"].as_str() {
        return Err(error.into());
    }
    if !network.is_object() {
        return Err("Хост не предоставил сетевой маршрут".into());
    }
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10));
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    // Forcing the request version does not disable HTTP/2 negotiation over TLS.
    if force_http1_fresh {
        builder = builder.http1_only().pool_max_idle_per_host(0);
    }
    if let Some(socks) = network["socks"].as_str() {
        let addr: SocketAddr = socks.parse().map_err(|_| "Неверный SOCKS VPN")?;
        let user = network["user"].as_str().unwrap_or("");
        let pass = network["pass"].as_str().unwrap_or("");
        if !addr.ip().is_loopback() || addr.port() == 0 || user.is_empty() || pass.is_empty() {
            return Err("Неверный SOCKS VPN".into());
        }
        builder = builder.proxy(
            reqwest::Proxy::all(format!("socks5h://{socks}"))
                .map_err(|_| "Неверный SOCKS VPN")?
                .basic_auth(user, pass),
        );
    }
    builder.build().map_err(|_| "Не создать HTTP-клиент".into())
}

fn segment_valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 180
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !matches!(value, "." | "..")
}

#[cfg(feature = "gemini")]
fn interaction_id_valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.contains("..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.~:+=".contains(&b))
}

#[cfg(feature = "gemini")]
fn is_gemini_region_error(bytes: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    lower.contains("location is not supported")
        || lower.contains("unsupported_country_region_territory")
        || lower.contains("not available in your country")
        || lower.contains("not supported in your region")
        || lower.contains("country, region, or territory not supported")
}

#[cfg(feature = "gemini")]
fn pick_gemini_probe_model(models_response: &Value) -> String {
    let mut candidates = Vec::new();
    for item in models_response["models"].as_array().into_iter().flatten() {
        let Some(raw) = item["name"].as_str() else { continue };
        let name = raw.strip_prefix("models/").unwrap_or(raw).trim();
        if !segment_valid(name) {
            continue;
        }
        let supports_gen = item["supportedGenerationMethods"]
            .as_array()
            .is_none_or(|arr| arr.iter().any(|v| v.as_str() == Some("generateContent")));
        if !supports_gen {
            continue;
        }
        candidates.push(name);
    }
    for preferred in ["gemini-2.5-flash-lite", "gemini-2.5-flash", "gemini-2.0-flash"] {
        if candidates.contains(&preferred) {
            return preferred.to_string();
        }
    }
    for name in candidates {
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("gemini-")
            && !["embedding", "tts", "image", "audio", "aqa", "robotics"]
                .iter()
                .any(|skip| lower.contains(skip))
        {
            return name.to_string();
        }
    }
    "gemini-2.5-flash".to_string()
}

#[cfg(feature = "gemini")]
impl Provider {
    async fn validate_gemini_key(&self, client: &reqwest::Client, key: &str) -> Result<Value, String> {
        let send_error = |error: reqwest::Error| classify_net_error("Нет соединения с провайдером", &error);
        let models_url = self.base.join("v1beta/models").map_err(|e| e.to_string())?;
        let mut response = self
            .authenticate(client.get(models_url.clone()).query(&[("pageSize", "50")]), key)
            .send()
            .await
            .map_err(send_error)?;
        let mut status = response.status();
        let mut retry_after = header_retry_after(response.headers());
        let mut bytes = read_body(&mut response, 4 * 1024 * 1024).await?;
        let mut use_query_key = false;
        if gemini_rejected_key(status, &bytes) {
            let mut retry_resp = client
                .get(models_url)
                .query(&[("pageSize", "50"), ("key", key)])
                .send()
                .await
                .map_err(send_error)?;
            status = retry_resp.status();
            retry_after = header_retry_after(retry_resp.headers());
            bytes = read_body(&mut retry_resp, 4 * 1024 * 1024).await?;
            use_query_key = true;
        }
        if !status.is_success() {
            if is_gemini_region_error(&bytes) {
                return Err("Gemini недоступен из этого региона (User location is not supported). Подключите рабочий узел VPN и включите его для Gemini в «Подключениях → VPN», затем добавьте ключ снова.".into());
            }
            if gemini_rejected_key(status, &bytes) {
                return Err("Gemini отклонил API-ключ: неверный или отозванный ключ".into());
            }
            let detail = format_http_error_detail(key, retry_after, &bytes);
            return Err(format!("gemini ответил {}: {detail}", status.as_u16()));
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| "Провайдер вернул неверный JSON")?;
        if !value["models"].is_array() {
            return Err("Провайдер не подтвердил API-ключ".into());
        }

        let probe_model = pick_gemini_probe_model(&value);
        let probe_url = self
            .base
            .join(&format!("v1beta/models/{probe_model}:generateContent"))
            .map_err(|e| e.to_string())?;
        let probe_body = json!({
            "contents": [{"parts": [{"text": "."}]}],
            "generationConfig": {"maxOutputTokens": 1}
        });
        let probe_req = if use_query_key {
            client.post(probe_url.clone()).query(&[("key", key)])
        } else {
            self.authenticate(client.post(probe_url.clone()), key)
        };
        let mut p_resp = probe_req.json(&probe_body).send().await.map_err(send_error)?;
        let mut p_status = p_resp.status();
        let mut p_retry_after = header_retry_after(p_resp.headers());
        let mut p_bytes = read_body(&mut p_resp, 4 * 1024 * 1024).await?;
        if !use_query_key && gemini_rejected_key(p_status, &p_bytes) {
            let mut p_retry = client
                .post(probe_url)
                .query(&[("key", key)])
                .json(&probe_body)
                .send()
                .await
                .map_err(send_error)?;
            p_status = p_retry.status();
            p_retry_after = header_retry_after(p_retry.headers());
            p_bytes = read_body(&mut p_retry, 4 * 1024 * 1024).await?;
        }

        if p_status.is_success() {
            return Ok(value);
        }
        if is_gemini_region_error(&p_bytes) {
            return Err("Gemini недоступен из этого региона (User location is not supported). Подключите рабочий узел VPN и включите его для Gemini в «Подключениях → VPN», затем добавьте ключ снова.".into());
        }
        if p_status == reqwest::StatusCode::UNAUTHORIZED || gemini_rejected_key(p_status, &p_bytes) {
            let detail = format_http_error_detail(key, p_retry_after, &p_bytes);
            return Err(format!("Gemini отклонил API-ключ: {detail}"));
        }
        if p_status == reqwest::StatusCode::FORBIDDEN {
            let detail = format_http_error_detail(key, p_retry_after, &p_bytes);
            return Err(format!("Gemini запретил доступ по этому ключу (403): {detail}"));
        }
        if p_status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || p_status == reqwest::StatusCode::NOT_FOUND
            || p_status.is_server_error()
        {
            return Ok(value);
        }
        let detail = format_http_error_detail(key, p_retry_after, &p_bytes);
        Err(format!("Gemini отклонил проверку ключа (HTTP {}): {detail}", p_status.as_u16()))
    }
}

fn error_chain_lower(error: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut detail = error.to_string().to_ascii_lowercase();
    let mut src = error.source();
    while let Some(s) = src {
        detail.push(' ');
        detail.push_str(&s.to_string().to_ascii_lowercase());
        src = s.source();
    }
    detail
}

fn net_error_chain(error: &reqwest::Error, key: &str) -> String {
    use std::error::Error as _;
    let mut parts = vec![error.to_string()];
    let mut src = error.source();
    while let Some(s) = src {
        let text = s.to_string();
        if parts.last() != Some(&text) {
            parts.push(text);
        }
        src = s.source();
    }
    let joined = parts.join(" | ");
    let clean = if key.is_empty() {
        joined
    } else {
        joined.replace(key, "***")
    };
    clean.chars().take(240).collect()
}

fn should_retry_transport(error: &reqwest::Error) -> bool {
    if error.is_timeout() {
        return false;
    }
    let detail = error_chain_lower(error);
    error.is_connect()
        || detail.contains("tls")
        || detail.contains("handshake")
        || detail.contains("certificate")
        || detail.contains("ssl")
        || detail.contains("unexpected eof")
        || detail.contains("eof")
        || detail.contains("incomplete")
        || detail.contains("connection reset")
        || detail.contains("broken pipe")
        || detail.contains("closed before message completed")
        || detail.contains("connection closed")
        || detail.contains("channel closed")
        || detail.contains("connection aborted")
        || detail.contains("h2")
        || detail.contains("http2")
}

fn classify_net_error_with_route(prefix: &str, error: &reqwest::Error, via_vpn: bool) -> String {
    let base = classify_net_error(prefix, error);
    let route = if via_vpn { "через туннель" } else { "напрямую" };
    format!("{base} (маршрут: {route})")
}

fn classify_net_error(prefix: &str, error: &reqwest::Error) -> String {
    let detail = error_chain_lower(error);
    if error.is_timeout() {
        format!("{prefix}: провайдер не ответил вовремя")
    } else if detail.contains("socks") || detail.contains("proxy") {
        format!("{prefix}: ошибка VPN-прокси")
    } else if detail.contains("dns") || detail.contains("lookup") || detail.contains("resolve") {
        format!("{prefix}: ошибка DNS")
    } else if detail.contains("tls")
        || detail.contains("handshake")
        || detail.contains("certificate")
        || detail.contains("ssl")
    {
        format!("{prefix}: ошибка TLS-соединения")
    } else {
        prefix.to_string()
    }
}

fn header_retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    raw.parse::<u64>().ok().filter(|&s| s > 0)
}

fn format_http_error_detail(key: &str, retry_after: Option<u64>, bytes: &[u8]) -> String {
    let data: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    let mut tags = Vec::new();
    if let Some(secs) = retry_after {
        tags.push(format!("retry={secs}s"));
    }
    if let Some(details) = data.pointer("/error/details").and_then(Value::as_array) {
        for detail in details {
            if let Some(delay) = detail.get("retryDelay").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                if !tags.iter().any(|t| t.starts_with("retry=")) {
                    tags.push(format!("retry={delay}"));
                }
            }
            if let Some(reason) = detail.get("reason").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                tags.push(format!("reason={reason}"));
            }
            if let Some(violations) = detail.get("violations").and_then(Value::as_array) {
                for v in violations.iter().take(2) {
                    if let Some(qid) = v.get("quotaId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        tags.push(format!("quota={qid}"));
                    }
                    if let Some(limit) = v.get("quotaValue").and_then(Value::as_str).filter(|s| *s == "0") {
                        tags.push(format!("limit: {limit}"));
                    }
                }
            }
        }
    }
    if let Some(status) = data.pointer("/error/status").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        if !tags.iter().any(|t| t.contains(status)) {
            tags.push(status.to_string());
        }
    }
    let message = data
        .pointer("/error/message")
        .or_else(|| data.pointer("/detail/message"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .replace(key, "***");
    let message: String = message.chars().take(220).collect();
    if tags.is_empty() {
        message
    } else if message.is_empty() {
        format!("[{}]", tags.join(", "))
    } else {
        format!("[{}] {message}", tags.join(", "))
    }
}

async fn read_body(response: &mut reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "Оборван ответ провайдера")? {
        if bytes.len() + chunk.len() > limit {
            return Err("Слишком большой ответ провайдера".into());
        }
        bytes.extend(chunk);
    }
    Ok(bytes)
}

fn gemini_rejected_key(status: reqwest::StatusCode, bytes: &[u8]) -> bool {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return true;
    }
    if status != reqwest::StatusCode::BAD_REQUEST {
        return false;
    }
    let Ok(body) = serde_json::from_slice::<Value>(bytes) else { return false };
    body["error"]["details"].as_array().is_some_and(|details| {
        details.iter().any(|detail| detail["reason"] == "API_KEY_INVALID")
    }) || body["error"]["message"].as_str().is_some_and(|message| {
        message.to_ascii_lowercase().contains("api key not valid")
    })
}

#[cfg(all(test, feature = "gemini"))]
mod gemini_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn gemini_text_retries_rejected_header_using_live_key_transport() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let server = tokio::spawn(async move {
            for header_auth in [true, false] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                while !raw.ends_with(b"\r\n\r\n") {
                    raw.push(socket.read_u8().await.unwrap());
                    assert!(raw.len() < 8192);
                }
                let header = String::from_utf8(raw).unwrap().to_ascii_lowercase();
                assert_eq!(header.contains("x-goog-api-key: test-key"), header_auth);
                assert_eq!(header.contains("?key=test-key"), !header_auth);
                assert!(!header.contains("authorization:"));
                let length = header.lines().find_map(|line| line.strip_prefix("content-length:"))
                    .unwrap().trim().parse().unwrap();
                let mut body = vec![0; length];
                socket.read_exact(&mut body).await.unwrap();
                assert_eq!(body, br#"{"contents":[]}"#);
                let (status, body) = if header_auth {
                    ("400 Bad Request", r#"{"error":{"details":[{"reason":"API_KEY_INVALID"}]}}"#)
                } else {
                    ("200 OK", r#"{"candidates":[]}"#)
                };
                let http = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                socket.write_all(http.as_bytes()).await.unwrap();
            }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            let result = provider.request(json!({"op":"text","key":"test-key",
                "model":"gemini-test","body":{"contents":[]}}), json!({})).await.unwrap();
            assert_eq!(result, json!({"candidates":[]}));
            server.await.unwrap();
        }).await.unwrap();
        assert!(!gemini_rejected_key(reqwest::StatusCode::BAD_REQUEST,
            br#"{"error":{"message":"Unknown name parameters"}}"#));
    }

    #[tokio::test]
    async fn text_waits_as_long_as_the_caller_asked() {
        for (limit, ok) in [(json!(1), false), (Value::Null, true)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut provider = Provider::new("openai").unwrap();
            provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
            let server = tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let _ = read_http_request(&mut socket).await;
                    tokio::time::sleep(Duration::from_millis(1600)).await;
                    let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"output\":[]}").await;
                }
            });
            let result = provider.request(json!({"op":"text","key":"test-key","model":"gpt","timeout":limit,"body":{}}), json!({})).await;
            assert_eq!(result.is_ok(), ok, "{result:?}");
            server.abort();
        }
    }

    #[test]
    fn extracts_retry_after_and_quota_ids_without_leaking_key() {
        let body = br#"{
            "error": {
                "code": 429,
                "status": "RESOURCE_EXHAUSTED",
                "message": "Quota exceeded for key AIzaSecretKey999",
                "details": [
                    {"@type": "type.googleapis.com/google.rpc.QuotaFailure", "violations": [{"quotaId": "GenerateRequestsPerMinutePerProjectPerModel"}]},
                    {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "42s"}
                ]
            }
        }"#;
        let detail = format_http_error_detail("AIzaSecretKey999", None, body);
        assert!(detail.contains("retry=42s"));
        assert!(detail.contains("quota=GenerateRequestsPerMinutePerProjectPerModel"));
        assert!(!detail.contains("AIzaSecretKey999"));
        assert!(detail.contains("***"));
    }

    async fn read_http_request(socket: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
        let mut raw = Vec::new();
        while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
            raw.push(socket.read_u8().await.unwrap());
            assert!(raw.len() < 16 * 1024);
        }
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = String::from_utf8(raw[..split].to_vec()).unwrap();
        let len: usize = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok())?
            })
            .unwrap_or(0);
        let mut body = raw[split..].to_vec();
        if body.len() < len {
            let need = len - body.len();
            let mut rest = vec![0u8; need];
            socket.read_exact(&mut rest).await.unwrap();
            body.extend_from_slice(&rest);
        }
        (head, body)
    }

    #[tokio::test]
    async fn gemini_tts_posts_generate_content_and_returns_raw_pcm() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (head, body) = read_http_request(&mut socket).await;
            assert!(head.starts_with("POST /v1beta/models/gemini-test-tts:generateContent "), "{head}");
            assert!(head.to_ascii_lowercase().contains("x-goog-api-key: test-key"), "{head}");
            let req: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(req["contents"][0]["parts"][0]["text"], "привет");
            assert_eq!(req["generationConfig"]["responseModalities"][0], "AUDIO");
            assert_eq!(req["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"], "Kore");
            let reply = r#"{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"audio/L16;codec=pcm;rate=24000","data":"AQACAA=="}}]}}]}"#;
            socket
                .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes())
                .await
                .unwrap();
        });
        let res = provider
            .request(
                json!({"op":"tts","key":"test-key","model":"gemini-test-tts","body":{
                    "contents":[{"parts":[{"text":"привет"}]}],
                    "generationConfig":{"responseModalities":["AUDIO"],"speechConfig":{"voiceConfig":{"prebuiltVoiceConfig":{"voiceName":"Kore"}}}}
                }}),
                json!({}),
            )
            .await
            .unwrap();
        assert_eq!(res, json!({"audio":"AQACAA==","rate":24000}));
        server.await.unwrap();
    }

    /// Сервер, который отдаёт поток кусками, рвущимися посреди строки и отсчёта.
    async fn stream_reply(status: &'static str, pieces: Vec<String>) -> (Provider, tokio::task::JoinHandle<Value>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (head, body) = read_http_request(&mut socket).await;
            assert!(head.starts_with("POST /v1beta/interactions "), "{head}");
            assert!(head.to_ascii_lowercase().contains("x-goog-api-key: test-key"), "{head}");
            socket.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            for piece in pieces {
                socket.write_all(piece.as_bytes()).await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            serde_json::from_slice(&body).unwrap()
        });
        (provider, server)
    }

    #[tokio::test]
    async fn gemini_speech_arrives_in_pieces_while_it_is_made() {
        let audio = |bytes: &[u8]| format!("event: step.delta\r\ndata: {}\r\n\r\n", json!({"index":0,"delta":{"type":"audio","data":STANDARD.encode(bytes)},"event_type":"step.delta"}));
        let all = [
            "event: interaction.created\ndata: {\"event_type\":\"interaction.created\",\"interaction\":{}}\n\n".to_owned(),
            audio(&[1, 0, 2]), audio(&[0, 3, 0]),
            "event: interaction.completed\ndata: {\"event_type\":\"interaction.completed\"}\n\nevent: done\ndata: [DONE]\n\n".to_owned(),
        ].concat();
        let (provider, server) = stream_reply("200 OK", vec![all[..150].into(), all[150..].into()]).await;
        let mut got = vec![];
        provider.speak(json!({"key":"test-key","body":{"stream":true}}), json!({}), |pcm| got.push(pcm)).await.unwrap();
        assert_eq!(got, [vec![1, 0], vec![2, 0, 3, 0]], "отсчёт, разорванный между событиями, склеен");
        assert_eq!(server.await.unwrap()["stream"], true);
    }

    #[tokio::test]
    async fn gemini_speech_stream_reports_failures() {
        let error = "event: error\ndata: {\"error\":{\"message\":\"Deadline expired\",\"code\":\"gateway_timeout\"},\"event_type\":\"error\"}\n\n";
        for (status, piece, expected) in [
            ("200 OK", error, "gateway_timeout: Deadline expired"),
            ("200 OK", "data: [DONE]\n\n", "не вернул аудио"),
            ("404 Not Found", "{\"error\":{\"message\":\"no such model\"}}", "gemini ответил 404"),
        ] {
            let (provider, server) = stream_reply(status, vec![piece.into()]).await;
            let err = provider.speak(json!({"key":"test-key","body":{}}), json!({}), |_| panic!("звука нет")).await.unwrap_err();
            assert!(err.contains(expected), "{err}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn gemini_tts_strips_wav_header_before_returning_pcm() {
        let pcm = [0x34u8, 0x12, 0x78, 0x56];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&24000u32.to_le_bytes());
        wav.extend_from_slice(&48000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(&pcm);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let reply = json!({"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"audio/wav","data":STANDARD.encode(&wav)}}]}}]}).to_string();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut socket).await;
            socket
                .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes())
                .await
                .unwrap();
        });
        let res = provider
            .request(
                json!({"op":"tts","key":"test-key","model":"gemini-test-tts","body":{"contents":[]}}),
                json!({}),
            )
            .await
            .unwrap();
        assert_eq!(res["rate"], 24000);
        assert_eq!(STANDARD.decode(res["audio"].as_str().unwrap()).unwrap(), pcm);
        server.await.unwrap();
    }

    #[test]
    fn gemini_pcm_downmixes_and_parses_rate() {
        let (pcm, rate) = gemini_audio_pcm(&[1, 0, 3, 0], "audio/l16; rate=16000; channels=2").unwrap();
        assert_eq!(rate, 16000);
        assert_eq!(pcm, 2i16.to_le_bytes());
    }

    #[tokio::test]
    async fn gemini_stt_posts_audio_and_extracts_text() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let audio = STANDARD.encode(b"RIFF-test");
        let expected = audio.clone();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (head, body) = read_http_request(&mut socket).await;
            assert!(head.starts_with("POST /v1beta/models/gemini-test-stt:generateContent "), "{head}");
            assert!(head.to_ascii_lowercase().contains("x-goog-api-key: test-key"), "{head}");
            let req: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(req["contents"][0]["parts"][1]["inlineData"]["data"], expected);
            assert_eq!(req["contents"][0]["parts"][1]["inlineData"]["mimeType"], "audio/wav");
            let reply = r#"{"candidates":[{"content":{"parts":[{"text":"Hello "},{"thought":true,"text":"ignore"},{"text":"world"}]}}]}"#;
            socket
                .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes())
                .await
                .unwrap();
        });
        let res = provider
            .request(
                json!({"op":"stt","key":"test-key","model":"gemini-test-stt","body":{
                    "contents":[{"role":"user","parts":[{"text":"Расшифруй"},{"inlineData":{"mimeType":"audio/wav","data":audio}}]}]
                }}),
                json!({}),
            )
            .await
            .unwrap();
        assert_eq!(res, json!({"text":"Hello world"}));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn gemini_validate_accepts_aq_key_after_models_and_generate_probe() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let aq_key = "AQ.Ab8RN6Ip6wBOyP0oGNwgsd0JXExampleKey";
        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let (h1, _) = read_http_request(&mut s1).await;
            assert!(h1.starts_with("GET /v1beta/models?pageSize=50 "), "{h1}");
            assert!(h1.to_ascii_lowercase().contains(&format!("x-goog-api-key: {}", aq_key.to_ascii_lowercase())));
            let b1 = r#"{"models":[{"name":"models/gemini-2.5-flash","supportedGenerationMethods":["generateContent"]}]}"#;
            s1.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b1}", b1.len()).as_bytes()).await.unwrap();

            let (mut s2, _) = listener.accept().await.unwrap();
            let (h2, body2) = read_http_request(&mut s2).await;
            assert!(h2.starts_with("POST /v1beta/models/gemini-2.5-flash:generateContent "), "{h2}");
            assert!(h2.to_ascii_lowercase().contains(&format!("x-goog-api-key: {}", aq_key.to_ascii_lowercase())));
            assert!(!body2.is_empty());
            let b2 = r#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}]}"#;
            s2.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b2}", b2.len()).as_bytes()).await.unwrap();
        });
        let res = provider
            .request(json!({"op":"settings.validate","key":aq_key}), json!({}))
            .await
            .unwrap();
        assert!(res["models"].is_array());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn gemini_validate_rejects_region_blocked_even_when_models_succeeds() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut s1).await;
            let b1 = r#"{"models":[{"name":"models/gemini-2.5-flash-lite","supportedGenerationMethods":["generateContent"]}]}"#;
            s1.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b1}", b1.len()).as_bytes()).await.unwrap();

            let (mut s2, _) = listener.accept().await.unwrap();
            let (h2, _) = read_http_request(&mut s2).await;
            assert!(h2.starts_with("POST /v1beta/models/gemini-2.5-flash-lite:generateContent "), "{h2}");
            let b2 = r#"{"error":{"code":400,"status":"FAILED_PRECONDITION","message":"User location is not supported for the API use."}}"#;
            s2.write_all(format!("HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b2}", b2.len()).as_bytes()).await.unwrap();
        });
        let err = provider
            .request(json!({"op":"settings.validate","key":"AQ.Ab8RN6Ip6wBOyP0oGNwgsd0JXExampleKey"}), json!({}))
            .await
            .unwrap_err();
        assert!(err.contains("VPN"), "{err}");
        assert!(err.contains("User location is not supported"), "{err}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn gemini_validate_accepts_rate_limited_valid_key_on_probe() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut s1).await;
            let b1 = r#"{"models":[{"name":"models/gemini-2.5-flash"}]}"#;
            s1.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b1}", b1.len()).as_bytes()).await.unwrap();

            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut s2).await;
            let b2 = r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"Quota exceeded"}}"#;
            s2.write_all(format!("HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b2}", b2.len()).as_bytes()).await.unwrap();
        });
        let res = provider
            .request(json!({"op":"settings.validate","key":"AQ.Ab8RN6Ip6wBOyP0oGNwgsd0JXExampleKey"}), json!({}))
            .await
            .unwrap();
        assert!(res["models"].is_array());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn gemini_validate_rejects_invalid_key_before_probe() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let server = tokio::spawn(async move {
            for expect_query in [false, true] {
                let (mut s, _) = listener.accept().await.unwrap();
                let (h, _) = read_http_request(&mut s).await;
                assert_eq!(h.contains("?pageSize=50&key="), expect_query, "{h}");
                let b = r#"{"error":{"code":400,"message":"API key not valid.","details":[{"reason":"API_KEY_INVALID"}]}}"#;
                s.write_all(format!("HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).as_bytes()).await.unwrap();
            }
        });
        let err = provider
            .request(json!({"op":"settings.validate","key":"bad-key"}), json!({}))
            .await
            .unwrap_err();
        assert!(err.contains("отклонил API-ключ"), "{err}");
        server.await.unwrap();
    }
}

#[cfg(feature = "elevenlabs")]
fn scribe_language_code(language: &str) -> Option<String> {
    let trimmed = language.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "auto" {
        return None;
    }
    let subtag = trimmed.split(['-', '_']).next().unwrap_or("");
    if (2..=3).contains(&subtag.len()) && subtag.bytes().all(|b| b.is_ascii_alphabetic()) {
        Some(subtag.to_owned())
    } else {
        None
    }
}

#[cfg(any(feature = "openai", feature = "elevenlabs"))]
fn sanitize_stt_keyterms(raw: &[String]) -> Vec<String> {
    let mut terms = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut total_chars = 0usize;
    for item in raw {
        if terms.len() >= 100 {
            break;
        }
        let cleaned: String = item
            .chars()
            .map(|c| {
                if matches!(c, '<' | '>' | '{' | '}' | '[' | ']' | '\\') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let normalized = cleaned
            .split_whitespace()
            .take(5)
            .collect::<Vec<_>>()
            .join(" ");
        let clipped = normalized
            .chars()
            .take(50)
            .collect::<String>()
            .trim_end()
            .to_owned();
        if clipped.is_empty() || !seen.insert(clipped.clone()) {
            continue;
        }
        let n = clipped.chars().count();
        if total_chars + n > 1000 {
            continue;
        }
        total_chars += n;
        terms.push(clipped);
    }
    terms
}

#[cfg(any(feature = "openai", feature = "elevenlabs"))]
fn extract_stt_keyterms(params: &Value) -> Vec<String> {
    let Some(arr) = params["keyterms"].as_array() else {
        return Vec::new();
    };
    let raw: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect();
    sanitize_stt_keyterms(&raw)
}

#[cfg(any(feature = "openai", feature = "elevenlabs"))]
fn openai_stt_prompt(terms: &[String]) -> String {
    let mut out = String::new();
    for term in terms {
        let extra = term.chars().count() + if out.is_empty() { 0 } else { 2 };
        if out.chars().count() + extra > 500 {
            break;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(term);
    }
    out
}

#[cfg(feature = "elevenlabs")]
fn scribe_stt_url(base: &reqwest::Url, model: &str, language: &str, keyterms: &[String]) -> Result<reqwest::Url, String> {
    if !segment_valid(model) {
        return Err("Неверная модель STT".into());
    }
    let mut url = base
        .join("v1/speech-to-text/realtime")
        .map_err(|_| "Неверный адрес провайдера")?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("model_id", model);
        qp.append_pair("audio_format", "pcm_16000");
        qp.append_pair("commit_strategy", "manual");
        if model == "scribe_v3_live" {
            // Scribe v3 Live поддерживает multilang_mode: держит основной язык и переходит на другие внутри фразы.
            if let Some(code) = scribe_language_code(language) {
                qp.append_pair("language_code", &code);
            }
            qp.append_pair("multilang_mode", "true");
        }
    }
    // Для scribe_v2_realtime опускаем language_code (и не шлём multilang_mode),
    // чтобы модель сама распознавала разные языки в одном запросе.
    const SCRIBE_MAX_URL_BYTES: usize = 3500;
    for term in sanitize_stt_keyterms(keyterms) {
        let mut probe = url.clone();
        probe.query_pairs_mut().append_pair("keyterms", &term);
        if probe.as_str().len() > SCRIBE_MAX_URL_BYTES {
            break;
        }
        url = probe;
    }
    Ok(url)
}

#[cfg(all(test,feature="openai"))]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt,AsyncWriteExt};
    #[cfg(feature="elevenlabs")]
    #[tokio::test]
    async fn eleven_mints_session_then_uses_only_ephemeral_bearer_for_websocket(){
        use futures_util::{SinkExt,StreamExt};
        tokio::time::timeout(Duration::from_secs(5),async{
            let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let mut provider=Provider::new("elevenlabs").unwrap();provider.base=format!("http://{}/",listener.local_addr().unwrap()).parse().unwrap();
            let config=json!({"type":"realtime","instructions":"test","tools":[],"audio":{"input":{"format":{"rate":24000}}}});
            assert!(provider.socket_for("private-api-key",&json!({"error":"VPN blocked"}),Some(&config)).await.unwrap_err().contains("VPN blocked"));
            let server=tokio::spawn(async move{
                let (mut socket,_)=listener.accept().await.unwrap();let mut bytes=vec![];while !bytes.ends_with(b"\r\n\r\n"){bytes.push(socket.read_u8().await.unwrap());assert!(bytes.len()<8192);}
                let header=String::from_utf8_lossy(&bytes).to_lowercase();assert!(header.starts_with("post /v1/convai/realtime/client_secrets "));assert!(header.contains("xi-api-key: private-api-key"));
                let length:usize=header.lines().find_map(|l|l.strip_prefix("content-length:").map(str::trim)).unwrap().parse().unwrap();let mut body=vec![0;length];socket.read_exact(&mut body).await.unwrap();let body:Value=serde_json::from_slice(&body).unwrap();assert_eq!(body["session"]["instructions"],"test");assert_eq!(body["expires_after"]["seconds"],600);
                let body=json!({"value":"one-use-secret"}).to_string();socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).as_bytes()).await.unwrap();drop(socket);
                let (socket,_)=listener.accept().await.unwrap();let mut socket=tokio_tungstenite::accept_hdr_async(socket,|request:&tokio_tungstenite::tungstenite::handshake::server::Request,response|{assert_eq!(request.uri().path(),"/v1/convai/realtime");assert_eq!(request.headers()["authorization"],"Bearer one-use-secret");assert!(!request.headers().contains_key("xi-api-key"));Ok(response)}).await.unwrap();
                socket.send(json!({"type":"session.created"}).to_string().into()).await.unwrap();let packet=socket.next().await.unwrap().unwrap();let packet:Value=serde_json::from_slice(&packet.into_data()).unwrap();assert_eq!(packet["type"],"input_audio_buffer.append");socket.send(json!({"type":"response.audio.delta","delta":"AAA="}).to_string().into()).await.unwrap();
            });
            let mut socket=provider.socket_for("private-api-key",&json!({}),Some(&config)).await.unwrap();assert_eq!(serde_json::from_slice::<Value>(&socket.next().await.unwrap().unwrap().into_data()).unwrap()["type"],"session.created");
            socket.send(json!({"type":"input_audio_buffer.append","audio":"AAA="}).to_string().into()).await.unwrap();let reply:Value=serde_json::from_slice(&socket.next().await.unwrap().unwrap().into_data()).unwrap();assert_eq!(reply["delta"],"AAA=");server.await.unwrap();
        }).await.unwrap();
    }
    #[tokio::test]
    async fn reuses_http_connection_without_reusing_request_credentials(){
        tokio::time::timeout(Duration::from_secs(5),async{
            let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let mut provider=Provider::new("openai").unwrap();provider.base=format!("http://{}/",listener.local_addr().unwrap()).parse().unwrap();
            let server=tokio::spawn(async move{let (mut socket,_)=listener.accept().await.unwrap();for key in ["first-key","second-key"]{let mut header=Vec::new();while !header.ends_with(b"\r\n\r\n"){let b=socket.read_u8().await.unwrap();header.push(b);assert!(header.len()<8192);}assert!(String::from_utf8_lossy(&header).to_lowercase().contains(&format!("authorization: bearer {key}")));socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"data\":[]}").await.unwrap();}});
            for key in ["first-key","second-key"]{provider.request(json!({"key":key,"op":"models"}),json!({})).await.unwrap();}
            server.await.unwrap();provider.close();assert!(provider.client.lock().unwrap().is_none());
        }).await.unwrap();
    }
    #[tokio::test]
    async fn stt_forwards_ogg_filename_and_mime_when_requested(){
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let addr=listener.local_addr().unwrap();
        let mut provider=Provider::new("openai").unwrap();provider.base=format!("http://{addr}/").parse().unwrap();
        let server=tokio::spawn(async move {
            let (mut socket,_)=listener.accept().await.unwrap();
            let mut req=Vec::new();
            let mut buf=[0u8;4096];
            loop {
                let n=socket.read(&mut buf).await.unwrap();
                if n==0 { break; }
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w|w==b"\r\n\r\n") && req.windows(6).any(|w|w==b"OGGBYT") { break; }
            }
            let text=String::from_utf8_lossy(&req);
            assert!(text.contains("filename=\"speech.ogg\""), "{text}");
            assert!(text.contains("Content-Type: audio/ogg"), "{text}");
            let resp = "{\"text\":\"привет\"}";
            let http = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}", resp.len());
            socket.write_all(http.as_bytes()).await.unwrap();
        });
        let b64 = STANDARD.encode(b"OGGBYT");
        let res=provider.request(json!({"key":"test-key","op":"stt","model":"gpt-4o-mini-transcribe","format":"ogg","audio":b64}),json!({})).await.unwrap();
        assert_eq!(res["text"],"привет");
        server.await.unwrap();
    }
    #[cfg(feature = "elevenlabs")]
    #[tokio::test]
    async fn elevenlabs_does_not_describe_coughs(){
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let addr=listener.local_addr().unwrap();
        let mut provider=Provider::new("elevenlabs").unwrap();provider.base=format!("http://{addr}/").parse().unwrap();
        let server=tokio::spawn(async move {
            let (mut socket,_)=listener.accept().await.unwrap();
            let (mut req,mut buf)=(Vec::new(),[0u8;4096]);
            while !String::from_utf8_lossy(&req).trim_end().ends_with("--") {
                let n=socket.read(&mut buf).await.unwrap();
                if n==0 { break; }
                req.extend_from_slice(&buf[..n]);
            }
            let text=String::from_utf8_lossy(&req);
            assert!(text.contains("name=\"tag_audio_events\"\r\n\r\nfalse"), "{text}");
            socket.write_all("HTTP/1.1 200 OK\r\nContent-Length: 23\r\nConnection: close\r\n\r\n{\"text\":\"привет\"}".as_bytes()).await.unwrap();
        });
        let res=provider.request(json!({"key":"test-key","op":"stt","model":"scribe_v2","language":"ru","audio":STANDARD.encode(b"WAVBYT")}),json!({})).await.unwrap();
        assert_eq!(res["text"],"привет");
        server.await.unwrap();
    }
    #[tokio::test]
    async fn authenticates_and_preserves_response_and_never_bypasses_blocked_vpn(){
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let addr=listener.local_addr().unwrap();
        let mut provider=Provider::new("openai").unwrap();provider.base=format!("http://{addr}/").parse().unwrap();
        assert!(provider.request(json!({"key":"test-key","op":"models"}),json!({"error":"VPN blocked"})).await.unwrap_err().contains("VPN blocked"));
        let server=tokio::spawn(async move {let (mut socket,_)=listener.accept().await.unwrap();let mut request=[0;8192];let n=socket.read(&mut request).await.unwrap();let text=String::from_utf8_lossy(&request[..n]).to_lowercase();assert!(text.contains("authorization: bearer test-key"));assert!(text.starts_with("get /v1/models "));socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}").await.unwrap();});
        assert_eq!(provider.request(json!({"key":"test-key","op":"settings.validate"}),json!({})).await.unwrap(),json!({"data":[]}));server.await.unwrap();
    }
    #[tokio::test]
    async fn websocket_upgrade_uses_provider_route_and_validates_handshake(){
        use futures_util::{SinkExt,StreamExt};
        use tokio_tungstenite::tungstenite::{Message,handshake::server::{Request,Response}};
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let addr=listener.local_addr().unwrap();
        let mut provider=Provider::new("openai").unwrap();provider.base=format!("http://{addr}/").parse().unwrap();
        let server=tokio::spawn(async move {
            let (socket,_)=listener.accept().await.unwrap();
            let mut ws=tokio_tungstenite::accept_hdr_async(socket,|request:&Request,response:Response|{assert_eq!(request.uri().path(),"/v1/live/sessions");assert_eq!(request.headers()["authorization"],"Bearer test-key");Ok(response)}).await.unwrap();
            assert_eq!(ws.next().await.unwrap().unwrap().into_text().unwrap(),"hello");ws.send(Message::Text("ok".into())).await.unwrap();
        });
        let mut ws=provider.socket("test-key",&json!({})).await.unwrap();ws.send(Message::Text("hello".into())).await.unwrap();assert_eq!(ws.next().await.unwrap().unwrap().into_text().unwrap(),"ok");server.await.unwrap();
    }

    #[cfg(feature = "elevenlabs")]
    #[tokio::test]
    async fn request_retries_once_on_transport_drop_and_redacts_key() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut provider = Provider::new("elevenlabs").unwrap();
            provider.base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
            let server = tokio::spawn(async move {
                // First attempt: accept and immediately drop socket to simulate early TLS/EOF reset.
                let (socket1, _) = listener.accept().await.unwrap();
                drop(socket1);

                // Second attempt (retry): accept and return valid JSON.
                let (mut socket2, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    raw.push(socket2.read_u8().await.unwrap());
                    assert!(raw.len() < 16 * 1024);
                }
                let head = String::from_utf8_lossy(&raw).to_ascii_lowercase();
                assert!(head.starts_with("post /v1/convai/realtime/client_secrets "), "{head}");
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").map(str::trim))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut req_body = vec![0; len];
                socket2.read_exact(&mut req_body).await.unwrap();
                let body = r#"{"value":"one-use-secret"}"#;
                socket2
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            });
            let res = provider
                .request(
                    json!({"key":"xi-secret-test","op":"realtime.session","body":{"session":{}}}),
                    json!({}),
                )
                .await
                .unwrap();
            assert_eq!(res["value"], "one-use-secret");
            server.await.unwrap();

            // Verify net_error_chain redacts secret keys in URL/error chains.
            let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let dead_addr = dead.local_addr().unwrap();
            drop(dead);
            let err = build_client(&json!({}), true)
                .unwrap()
                .get(format!("http://{dead_addr}/v1?key=xi-secret-test"))
                .send()
                .await
                .unwrap_err();
            let sanitized = net_error_chain(&err, "xi-secret-test");
            assert!(!sanitized.contains("xi-secret-test"), "{sanitized}");
            assert!(sanitized.contains("***"), "{sanitized}");
        })
        .await
        .unwrap();
    }

    #[cfg(feature = "gemini")]
    #[tokio::test]
    async fn gemini_interactions_and_agents_build_expected_requests() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut provider = Provider::new("gemini").unwrap();
        provider.base = format!("http://{addr}/").parse().unwrap();

        let err = provider
            .request(json!({"key":"AIza-test","op":"interactions.get","id":"../bad"}), json!({}))
            .await
            .unwrap_err();
        assert!(err.contains("Неверный ID"), "{err}");

        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for reply_body in [
                r#"{"id":"inter-1","status":"in_progress"}"#,
                r#"{"id":"inter-1","status":"completed","outputs":[{"type":"text","text":"готово"}]}"#,
                r#"{"agents":[{"name":"agents/research-1"}]}"#,
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    raw.push(socket.read_u8().await.unwrap());
                    assert!(raw.len() < 16 * 1024);
                }
                let head = String::from_utf8_lossy(&raw).to_ascii_lowercase();
                let first_line = head.lines().next().unwrap_or("").to_string();
                assert!(head.contains("x-goog-api-key: aiza-test"), "{head}");
                if let Some(len) = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").map(str::trim))
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    let mut req_body = vec![0; len];
                    socket.read_exact(&mut req_body).await.unwrap();
                }
                seen.push(first_line);
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply_body}",
                            reply_body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
            seen
        });

        let created = provider
            .request(
                json!({"key":"AIza-test","op":"interactions.create","body":{"agent":"deep-research-pro-preview-12-2025","input":"hi"}}),
                json!({}),
            )
            .await
            .unwrap();
        assert_eq!(created["id"], "inter-1");

        let fetched = provider
            .request(json!({"key":"AIza-test","op":"interactions.get","id":"inter-1"}), json!({}))
            .await
            .unwrap();
        assert_eq!(fetched["status"], "completed");

        let listed = provider
            .request(json!({"key":"AIza-test","op":"agents.list"}), json!({}))
            .await
            .unwrap();
        assert_eq!(listed["agents"][0]["name"], "agents/research-1");

        let seen = server.await.unwrap();
        assert!(seen[0].starts_with("post /v1beta/interactions "), "{seen:?}");
        assert!(seen[1].starts_with("get /v1beta/interactions/inter-1 "), "{seen:?}");
        assert!(seen[2].starts_with("get /v1beta/agents "), "{seen:?}");
    }

    #[cfg(feature = "gemini")]
    #[test]
    fn gemini_stt_silence_is_empty_text_not_an_error() {
        assert_eq!(gemini_stt_result(&json!({"candidates":[{"finishReason":"STOP"}]})), Ok(json!({"text": ""})));
        assert_eq!(gemini_stt_result(&json!({"candidates":[{"content":{"parts":[{"text":" \n"}]}}]})), Ok(json!({"text": ""})));
        assert_eq!(gemini_stt_result(&json!({"candidates":[{"content":{"parts":[{"text":" привет "}]}}]})), Ok(json!({"text": "привет"})));
        assert!(gemini_stt_result(&json!({"promptFeedback":{"blockReason":"SAFETY"}})).is_err());
    }

    #[cfg(all(feature = "openai", feature = "elevenlabs"))]
    #[tokio::test]
    async fn cloud_tts_stream_returns_raw_pcm_chunks() {
        for (id, expected_path) in [("openai", "/v1/audio/speech"), ("elevenlabs", "/v1/text-to-speech/voice1/stream?output_format=pcm_24000")] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut provider = Provider::new(id).unwrap();
            provider.base = format!("http://{addr}/").parse().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut raw = vec![0u8; 4096];
                let n = socket.read(&mut raw).await.unwrap();
                let req = String::from_utf8_lossy(&raw[..n]);
                assert!(req.starts_with(&format!("POST {expected_path} ")), "{req}");
                let pcm: Vec<u8> = vec![1, 0, 2, 0, 3, 0, 4, 0];
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            pcm.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                socket.write_all(&pcm).await.unwrap();
            });
            let (mut resp, rate) = provider
                .tts_stream(json!({"key":"sk-test","voice":"voice1","body":{"text":"hi"}}), json!({}))
                .await
                .unwrap();
            assert_eq!(rate, 24000);
            let mut got = Vec::new();
            while let Some(c) = resp.chunk().await.unwrap() {
                got.extend_from_slice(&c);
            }
            assert_eq!(got, vec![1, 0, 2, 0, 3, 0, 4, 0]);
            server.await.unwrap();
        }
    }

    #[cfg(all(feature = "openai", feature = "grok", feature = "gemini"))]
    #[tokio::test]
    async fn cloud_text_stream_emits_deltas_for_openai_grok_and_gemini() {
        // OpenAI Responses SSE
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut provider = Provider::new("openai").unwrap();
            provider.base = format!("http://{addr}/").parse().unwrap();
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await.unwrap();
                let body = concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Раз. \"}\n\n",
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Два.\"}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Раз. Два.\"}]}]}}\n\n"
                );
                sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            });
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let res = provider.request_stream(json!({"op":"text","key":"sk-1","body":{"model":"gpt-5","input":[]}}), json!({}), tx).await.unwrap();
            assert_eq!(res["output"][0]["content"][0]["text"], "Раз. Два.");
            assert_eq!(rx.recv().await.as_deref(), Some("Раз. "));
            assert_eq!(rx.recv().await.as_deref(), Some("Два."));
            server.await.unwrap();
        }
        // Grok Chat Completions SSE (including tool_calls reconstruction)
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut provider = Provider::new("grok").unwrap();
            provider.base = format!("http://{addr}/").parse().unwrap();
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await.unwrap();
                let body = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Привет\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"weather\",\"arguments\":\"{\\\"city\\\":\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"SPb\\\"}\"}}]}}]}\n\n",
                    "data: [DONE]\n\n"
                );
                sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            });
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let res = provider.request_stream(json!({"op":"text","key":"xai-1","body":{"model":"grok-4","messages":[]}}), json!({}), tx).await.unwrap();
            assert_eq!(res["choices"][0]["message"]["content"], "Привет");
            assert_eq!(res["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "weather");
            assert_eq!(res["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"], "{\"city\":\"SPb\"}");
            assert_eq!(rx.recv().await.as_deref(), Some("Привет"));
            server.await.unwrap();
        }
        // Gemini SSE (thought parts must NOT be emitted to on_delta!)
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut provider = Provider::new("gemini").unwrap();
            provider.base = format!("http://{addr}/").parse().unwrap();
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await.unwrap();
                let body = concat!(
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"internal thought\",\"thought\":true}]}}]}\n\n",
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Ответ \"}]}}]}\n\n",
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"готов.\"}]}}]}\n\n"
                );
                sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            });
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let res = provider.request_stream(json!({"op":"text","key":"AIza-1","model":"gemini-3.8-flash","body":{"contents":[]}}), json!({}), tx).await.unwrap();
            let parts = res["candidates"][0]["content"]["parts"].as_array().unwrap();
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[0]["thought"], true);
            assert_eq!(parts[1]["text"], "Ответ готов.");
            assert_eq!(rx.recv().await.as_deref(), Some("Ответ "));
            assert_eq!(rx.recv().await.as_deref(), Some("готов."));
            assert!(rx.try_recv().is_err());
            server.await.unwrap();
        }
    }

    #[cfg(feature = "elevenlabs")]
    #[test]
    fn scribe_stt_url_formats_query_params() {
        let base = reqwest::Url::parse("https://api.elevenlabs.io/").unwrap();
        let u_v2 = super::scribe_stt_url(&base, "scribe_v2_realtime", "ru", &[]).unwrap();
        let q_v2: std::collections::HashMap<_, _> = u_v2.query_pairs().into_owned().collect();
        assert_eq!(u_v2.path(), "/v1/speech-to-text/realtime");
        assert_eq!(q_v2.get("model_id").map(String::as_str), Some("scribe_v2_realtime"));
        assert_eq!(q_v2.get("audio_format").map(String::as_str), Some("pcm_16000"));
        assert_eq!(q_v2.get("commit_strategy").map(String::as_str), Some("manual"));
        assert!(!q_v2.contains_key("language_code"));
        assert!(!q_v2.contains_key("multilang_mode"));
        assert!(!q_v2.contains_key("keyterms"));

        let u_v3_ru = super::scribe_stt_url(&base, "scribe_v3_live", "ru", &["WLED".into(), "Теппо".into()]).unwrap();
        let q_v3_ru: std::collections::HashMap<_, _> = u_v3_ru.query_pairs().into_owned().collect();
        assert_eq!(q_v3_ru.get("model_id").map(String::as_str), Some("scribe_v3_live"));
        assert_eq!(q_v3_ru.get("language_code").map(String::as_str), Some("ru"));
        assert_eq!(q_v3_ru.get("multilang_mode").map(String::as_str), Some("true"));
        let kt: Vec<String> = u_v3_ru
            .query_pairs()
            .filter(|(k, _)| k == "keyterms")
            .map(|(_, v)| v.into_owned())
            .collect();
        assert_eq!(kt, vec!["WLED", "Теппо"]);

        let u_v3_auto = super::scribe_stt_url(&base, "scribe_v3_live", "", &[]).unwrap();
        let q_v3_auto: std::collections::HashMap<_, _> = u_v3_auto.query_pairs().into_owned().collect();
        assert_eq!(q_v3_auto.get("model_id").map(String::as_str), Some("scribe_v3_live"));
        assert!(!q_v3_auto.contains_key("language_code"));
        assert_eq!(q_v3_auto.get("multilang_mode").map(String::as_str), Some("true"));

        assert!(super::scribe_stt_url(&base, "bad model/name", "ru", &[]).is_err());
    }

    #[cfg(feature = "elevenlabs")]
    #[test]
    fn scribe_stt_url_caps_encoded_length_for_cyrillic_keyterms() {
        let base = reqwest::Url::parse("https://api.elevenlabs.io/").unwrap();
        let terms: Vec<String> = (0..100).map(|i| format!("Термин_{i:02}_слово")).collect();
        let url = super::scribe_stt_url(&base, "scribe_v3_live", "ru", &terms).unwrap();
        assert!(url.as_str().len() <= 3500, "len={}", url.as_str().len());
        let kept: Vec<String> = url
            .query_pairs()
            .filter(|(k, _)| k == "keyterms")
            .map(|(_, v)| v.into_owned())
            .collect();
        assert!(!kept.is_empty() && kept.len() < terms.len(), "kept={}", kept.len());
        assert_eq!(kept[0], terms[0]);
    }

    #[cfg(feature = "elevenlabs")]
    #[tokio::test]
    async fn elevenlabs_stt_forwards_keyterms_only_for_scribe_v2_and_newer() {
        for (model, expect_keyterms) in [("scribe_v2", true), ("scribe_v1", false)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut provider = Provider::new("elevenlabs").unwrap();
            provider.base = format!("http://{addr}/").parse().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (mut req, mut buf) = (Vec::new(), [0u8; 4096]);
                while !String::from_utf8_lossy(&req).trim_end().ends_with("--") {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&req);
                if expect_keyterms {
                    assert!(text.contains("name=\"keyterms\"\r\n\r\nWLED"), "{text}");
                    assert!(text.contains("name=\"keyterms\"\r\n\r\nТеппо"), "{text}");
                } else {
                    assert!(!text.contains("name=\"keyterms\""), "{text}");
                }
                let resp = "{\"text\":\"ok\"}";
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                            resp.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            });
            let res = provider
                .request(
                    json!({
                        "key": "test-key",
                        "op": "stt",
                        "model": model,
                        "language": "ru",
                        "keyterms": ["WLED", "Теппо", "WLED"],
                        "audio": STANDARD.encode(b"WAVBYT")
                    }),
                    json!({}),
                )
                .await
                .unwrap();
            assert_eq!(res["text"], "ok");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn openai_stt_forwards_keyterms_as_prompt() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut provider = Provider::new("openai").unwrap();
        provider.base = format!("http://{addr}/").parse().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (mut req, mut buf) = (Vec::new(), [0u8; 4096]);
            while !String::from_utf8_lossy(&req).trim_end().ends_with("--") {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            let text = String::from_utf8_lossy(&req);
            assert!(text.contains("name=\"prompt\"\r\n\r\nWLED, Теппо"), "{text}");
            let resp = "{\"text\":\"ok\"}";
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                        resp.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let res = provider
            .request(
                json!({
                    "key": "test-key",
                    "op": "stt",
                    "model": "gpt-4o-mini-transcribe",
                    "language": "ru",
                    "keyterms": ["WLED", "Теппо"],
                    "audio": STANDARD.encode(b"WAVBYT")
                }),
                json!({}),
            )
            .await
            .unwrap();
        assert_eq!(res["text"], "ok");
        server.await.unwrap();
    }
}
