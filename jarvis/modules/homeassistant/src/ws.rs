use super::*;
use futures_util::{SinkExt, StreamExt};
use std::{collections::BTreeMap, sync::RwLock};
use tokio::sync::watch;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

type WsStream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct AreaInfo {
    pub area_id: String,
    pub name: String,
    pub aliases: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct EntityMeta {
    pub entity_id: String,
    pub device_id: Option<String>,
    pub area_id: Option<String>,
    pub aliases: Vec<String>,
    pub hidden_by: Option<String>,
    pub disabled_by: Option<String>,
}

#[derive(Default)]
pub(crate) struct LiveState {
    pub connected: bool,
    pub entities: BTreeMap<String, Entity>,
    pub areas: BTreeMap<String, AreaInfo>,
    pub devices_area: BTreeMap<String, String>,
    pub entity_meta: BTreeMap<String, EntityMeta>,
    pub script_fields: BTreeMap<String, Vec<String>>,
    pub last_event: Option<Instant>,
}

impl LiveState {
    pub fn area_for_entity(&self, entity_id: &str) -> Option<&AreaInfo> {
        let meta = self.entity_meta.get(entity_id)?;
        let area_id = meta
            .area_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                meta.device_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .and_then(|d| self.devices_area.get(d).map(String::as_str))
            })?;
        self.areas.get(area_id)
    }

    pub fn resolve_area_id(&self, query: &str) -> Option<String> {
        let q = norm(query);
        if q.is_empty() {
            return None;
        }
        if self.areas.contains_key(query.trim()) {
            return Some(query.trim().to_string());
        }
        for area in self.areas.values() {
            if norm(&area.name) == q || jarvis_home_common::parser::room_matches(&area.name, query) {
                return Some(area.area_id.clone());
            }
            if area
                .aliases
                .iter()
                .any(|a| norm(a) == q || jarvis_home_common::parser::room_matches(a, query))
            {
                return Some(area.area_id.clone());
            }
        }
        None
    }

    pub fn is_hidden_or_disabled(&self, entity_id: &str) -> bool {
        self.entity_meta
            .get(entity_id)
            .is_some_and(|m| m.disabled_by.is_some() || m.hidden_by.is_some())
    }

    pub fn device_map(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for (id, meta) in &self.entity_meta {
            if let Some(dev) = meta.device_id.as_deref().filter(|s| !s.is_empty()) {
                out.insert(id.clone(), dev.to_string());
            }
        }
        out
    }
}

pub(crate) struct WsHandle {
    pub state: Arc<RwLock<LiveState>>,
    shutdown: watch::Sender<bool>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for WsHandle {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        if let Some(handle) = self.task.lock().unwrap().take() {
            handle.abort();
        }
    }
}

fn build_handle(
    state: Arc<RwLock<LiveState>>,
    shutdown: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
) -> Arc<WsHandle> {
    Arc::new(WsHandle {
        state,
        shutdown,
        task: Mutex::new(task),
    })
}

pub(crate) fn spawn_idle() -> Arc<WsHandle> {
    let state = Arc::new(RwLock::new(LiveState::default()));
    let (shutdown, _rx) = watch::channel(false);
    build_handle(state, shutdown, None)
}

pub(crate) fn spawn(cfg: Config, http: reqwest::Client) -> Arc<WsHandle> {
    let state = Arc::new(RwLock::new(LiveState::default()));
    let (shutdown, rx) = watch::channel(false);
    let task = if cfg.ready() && tokio::runtime::Handle::try_current().is_ok() {
        let st = state.clone();
        Some(tokio::spawn(run_loop(cfg, http, st, rx)))
    } else {
        None
    };
    build_handle(state, shutdown, task)
}

fn compact_entity(mut e: Entity) -> Entity {
    if let Some(obj) = e.attributes.as_object_mut() {
        obj.remove("entity_picture");
        obj.remove("access_token");
    }
    e
}

#[derive(Debug)]
struct InsecureVerifier(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for InsecureVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn insecure_tls_connector() -> Connector {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("rustls default versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(InsecureVerifier(provider)))
        .with_no_client_auth();
    Connector::Rustls(Arc::new(tls))
}

#[derive(Clone, Copy)]
enum SyncOutcome {
    AuthInvalid,
    ConnectedThenClosed,
    Failed,
}

#[derive(Clone, Copy)]
enum RegistryKind {
    Entity,
    Area,
    Device,
}

async fn read_msg(ws: &mut WsStream) -> Option<Value> {
    while let Some(msg) = ws.next().await {
        match msg {
            Ok(Message::Text(s)) => return serde_json::from_str(&s).ok(),
            Ok(Message::Binary(b)) => return serde_json::from_slice(&b).ok(),
            Ok(Message::Ping(b)) => {
                let _ = ws.send(Message::Pong(b)).await;
            }
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
    None
}

async fn send_json(ws: &mut WsStream, v: Value) -> Result<(), ()> {
    ws.send(Message::Text(v.to_string().into()))
        .await
        .map_err(|_| ())
}

pub(crate) async fn fetch_script_fields(
    base: &str,
    token: &str,
    http: &reqwest::Client,
) -> Option<BTreeMap<String, Vec<String>>> {
    let resp = http
        .get(format!("{base}/api/services"))
        .bearer_auth(token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: Value = resp.json().await.ok()?;
    let domains = val.as_array()?;
    let mut map = BTreeMap::new();
    for entry in domains {
        if entry["domain"].as_str() == Some("script")
            && let Some(services) = entry["services"].as_object()
        {
            for (name, svc) in services {
                let mut fields: Vec<String> = svc["fields"]
                    .as_object()
                    .map(|f| f.keys().cloned().collect())
                    .unwrap_or_default();
                fields.sort();
                map.insert(format!("script.{name}"), fields);
            }
        }
    }
    Some(map)
}

async fn run_loop(
    cfg: Config,
    http: reqwest::Client,
    state: Arc<RwLock<LiveState>>,
    mut shutdown: watch::Receiver<bool>,
) {
    let delays = [2u64, 5, 10, 20, 30];
    let mut attempt = 0usize;
    loop {
        if *shutdown.borrow() {
            break;
        }
        let outcome = sync_once(&cfg, &http, &state, &mut shutdown).await;
        {
            let mut st = state.write().unwrap();
            st.connected = false;
        }
        if *shutdown.borrow() {
            break;
        }
        let secs = match outcome {
            SyncOutcome::AuthInvalid => {
                attempt = attempt.saturating_add(1);
                60
            }
            SyncOutcome::ConnectedThenClosed => {
                attempt = 0;
                delays[0]
            }
            SyncOutcome::Failed => {
                let d = delays[attempt.min(delays.len() - 1)];
                attempt = attempt.saturating_add(1);
                d
            }
        };
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tokio::time::sleep(Duration::from_secs(secs)) => {}
        }
    }
}

async fn sync_once(
    cfg: &Config,
    http: &reqwest::Client,
    state: &Arc<RwLock<LiveState>>,
    shutdown: &mut watch::Receiver<bool>,
) -> SyncOutcome {
    let Ok(base) = validate_url(&cfg.url) else {
        return SyncOutcome::Failed;
    };
    let Ok(mut ws_url) = reqwest::Url::parse(&format!("{base}/api/websocket")) else {
        return SyncOutcome::Failed;
    };
    let scheme = if ws_url.scheme() == "https" { "wss" } else { "ws" };
    if ws_url.set_scheme(scheme).is_err() {
        return SyncOutcome::Failed;
    }
    let ws_cfg = WebSocketConfig::default()
        .max_message_size(Some(8 * 1024 * 1024))
        .max_frame_size(Some(8 * 1024 * 1024));
    let connector = (cfg.insecure_tls && ws_url.scheme() == "wss").then(insecure_tls_connector);
    let conn = tokio::time::timeout(
        Duration::from_secs(6),
        connect_async_tls_with_config(ws_url.as_str(), Some(ws_cfg), false, connector),
    )
    .await;
    let Ok(Ok((mut ws, _))) = conn else {
        return SyncOutcome::Failed;
    };
    let hello = tokio::time::timeout(Duration::from_secs(5), read_msg(&mut ws)).await;
    if !matches!(hello, Ok(Some(ref v)) if v["type"] == "auth_required") {
        return SyncOutcome::Failed;
    }
    if send_json(
        &mut ws,
        json!({"type": "auth", "access_token": cfg.token}),
    )
    .await
    .is_err()
    {
        return SyncOutcome::Failed;
    }
    let auth_res = tokio::time::timeout(Duration::from_secs(5), read_msg(&mut ws)).await;
    match auth_res {
        Ok(Some(v)) if v["type"] == "auth_ok" => {}
        Ok(Some(v)) if v["type"] == "auth_invalid" => return SyncOutcome::AuthInvalid,
        _ => return SyncOutcome::Failed,
    }

    // Important: config/entity_registry/list MUST be id=1 to preserve mock_ws compatibility in tests.
    let initial = [
        (1u64, "config/entity_registry/list", Value::Null),
        (2, "config/area_registry/list", Value::Null),
        (3, "config/device_registry/list", Value::Null),
        (4, "get_states", Value::Null),
        (5, "subscribe_events", json!({"event_type": "state_changed"})),
        (6, "subscribe_events", json!({"event_type": "area_registry_updated"})),
        (7, "subscribe_events", json!({"event_type": "entity_registry_updated"})),
        (8, "subscribe_events", json!({"event_type": "device_registry_updated"})),
    ];
    for (id, kind, extra) in initial {
        let mut msg = json!({"id": id, "type": kind});
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                msg[k] = v.clone();
            }
        }
        if send_json(&mut ws, msg).await.is_err() {
            return SyncOutcome::Failed;
        }
    }

    {
        let http = http.clone();
        let base = base.clone();
        let token = cfg.token.clone();
        let st = state.clone();
        tokio::spawn(async move {
            if let Some(fields) = fetch_script_fields(&base, &token, &http).await {
                st.write().unwrap().script_fields = fields;
            }
        });
    }

    let mut next_id = 9u64;
    let mut got_states = false;
    let mut sub_ok = false;
    let mut was_ready = false;
    let mut pending_refresh: BTreeMap<u64, RegistryKind> = BTreeMap::new();
    let mut awaiting_pong: Option<tokio::time::Instant> = None;
    let mut ping_interval = tokio::time::interval(Duration::from_secs(30));
    ping_interval.tick().await;

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                let _ = ws.send(Message::Close(None)).await;
                break;
            }
            _ = ping_interval.tick() => {
                let pid = next_id;
                next_id += 1;
                if send_json(&mut ws, json!({"id": pid, "type": "ping"})).await.is_err() {
                    break;
                }
                if awaiting_pong.is_none() {
                    awaiting_pong = Some(tokio::time::Instant::now() + Duration::from_secs(10));
                }
            }
            _ = async {
                match awaiting_pong {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                break;
            }
            msg = read_msg(&mut ws) => {
                let Some(mut v) = msg else { break };
                awaiting_pong = None;
                let msg_type = v["type"].as_str().unwrap_or("");
                if msg_type == "result" {
                    let id = v["id"].as_u64().unwrap_or(0);
                    if v["success"] != true {
                        pending_refresh.remove(&id);
                        continue;
                    }
                    match id {
                        1 => apply_entity_registry(&state, v["result"].take()),
                        2 => apply_area_registry(&state, v["result"].take()),
                        3 => apply_device_registry(&state, v["result"].take()),
                        4 => {
                            if let Ok(list) = serde_json::from_value::<Vec<Entity>>(v["result"].take()) {
                                let mut st = state.write().unwrap();
                                st.entities.clear();
                                for e in list {
                                    if !e.entity_id.is_empty() {
                                        st.entities.insert(e.entity_id.clone(), compact_entity(e));
                                    }
                                }
                                got_states = true;
                                if sub_ok {
                                    st.connected = true;
                                    was_ready = true;
                                }
                            }
                        }
                        5 => {
                            sub_ok = true;
                            if got_states {
                                state.write().unwrap().connected = true;
                                was_ready = true;
                            }
                        }
                        _ => match pending_refresh.remove(&id) {
                            Some(RegistryKind::Entity) => apply_entity_registry(&state, v["result"].take()),
                            Some(RegistryKind::Area) => apply_area_registry(&state, v["result"].take()),
                            Some(RegistryKind::Device) => apply_device_registry(&state, v["result"].take()),
                            None => {}
                        },
                    }
                } else if msg_type == "event" {
                    let ev_type = v["event"]["event_type"].as_str().unwrap_or("");
                    match ev_type {
                        "state_changed" => {
                            let eid = v["event"]["data"]["entity_id"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            if !eid.is_empty() {
                                let new_state = v["event"]["data"]["new_state"].take();
                                let is_null = new_state.is_null();
                                let mut st = state.write().unwrap();
                                if let Ok(new_e) = serde_json::from_value::<Entity>(new_state)
                                    && !new_e.entity_id.is_empty()
                                {
                                    st.entities.insert(eid, compact_entity(new_e));
                                } else if is_null {
                                    st.entities.remove(&eid);
                                }
                                st.last_event = Some(Instant::now());
                            }
                        }
                        "area_registry_updated" => {
                            let rid = next_id;
                            next_id += 1;
                            pending_refresh.insert(rid, RegistryKind::Area);
                            let _ = send_json(&mut ws, json!({"id": rid, "type": "config/area_registry/list"})).await;
                        }
                        "entity_registry_updated" => {
                            let rid = next_id;
                            next_id += 1;
                            pending_refresh.insert(rid, RegistryKind::Entity);
                            let _ = send_json(&mut ws, json!({"id": rid, "type": "config/entity_registry/list"})).await;
                        }
                        "device_registry_updated" => {
                            let rid = next_id;
                            next_id += 1;
                            pending_refresh.insert(rid, RegistryKind::Device);
                            let _ = send_json(&mut ws, json!({"id": rid, "type": "config/device_registry/list"})).await;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    if was_ready {
        SyncOutcome::ConnectedThenClosed
    } else {
        SyncOutcome::Failed
    }
}

fn apply_entity_registry(state: &Arc<RwLock<LiveState>>, val: Value) {
    let Ok(rows) = serde_json::from_value::<Vec<EntityMeta>>(val) else {
        return;
    };
    let mut st = state.write().unwrap();
    st.entity_meta.clear();
    for m in rows {
        if !m.entity_id.is_empty() {
            st.entity_meta.insert(m.entity_id.clone(), m);
        }
    }
}

fn apply_area_registry(state: &Arc<RwLock<LiveState>>, val: Value) {
    let Ok(rows) = serde_json::from_value::<Vec<AreaInfo>>(val) else {
        return;
    };
    let mut st = state.write().unwrap();
    st.areas.clear();
    for a in rows {
        if !a.area_id.is_empty() {
            st.areas.insert(a.area_id.clone(), a);
        }
    }
}

fn apply_device_registry(state: &Arc<RwLock<LiveState>>, val: Value) {
    let Some(rows) = val.as_array() else {
        return;
    };
    let mut st = state.write().unwrap();
    st.devices_area.clear();
    for row in rows {
        if let (Some(id), Some(area_id)) = (row["id"].as_str(), row["area_id"].as_str())
            && !id.is_empty()
            && !area_id.is_empty()
        {
            st.devices_area.insert(id.to_string(), area_id.to_string());
        }
    }
}
