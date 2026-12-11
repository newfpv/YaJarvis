use super::*;
use axum::{
    Json, Router,
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::task::JoinHandle;

#[derive(Clone)]
struct Fake {
    entities: Arc<Mutex<Vec<Entity>>>,
    posts: Arc<Mutex<Vec<(String, Value)>>>,
    devices: Arc<Mutex<BTreeMap<String, String>>>,
    automations: Arc<Mutex<BTreeMap<String, Value>>>,
    deletes: Arc<Mutex<Vec<String>>>,
    conv_calls: Arc<Mutex<Vec<String>>>,
    reject: bool,
    ack: Arc<AtomicBool>,
}
struct Server {
    url: String,
    task: JoinHandle<()>,
    state: Fake,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn entity(id: &str, state: &str) -> Entity {
    Entity {
        entity_id: id.into(),
        state: state.into(),
        ..Default::default()
    }
}
async fn mock_ws(upgrade: WebSocketUpgrade, State(s): State<Fake>) -> Response {
    upgrade.on_upgrade(move |mut ws: WebSocket| async move {
        ws.send(Message::Text(
            json!({"type":"auth_required"}).to_string().into(),
        ))
        .await
        .unwrap();
        let Some(Ok(Message::Text(auth))) = ws.recv().await else {
            return;
        };
        let auth: Value = serde_json::from_str(&auth).unwrap();
        assert_eq!(auth["access_token"], "test-token");
        ws.send(Message::Text(json!({"type":"auth_ok"}).to_string().into()))
            .await
            .unwrap();
        let Some(Ok(Message::Text(req))) = ws.recv().await else {
            return;
        };
        let req: Value = serde_json::from_str(&req).unwrap();
        assert_eq!(req["type"], "config/entity_registry/list");
        let result: Vec<Value> = s
            .devices
            .lock()
            .unwrap()
            .iter()
            .map(|(id, device)| json!({"entity_id":id,"device_id":device}))
            .collect();
        let _ = ws
            .send(Message::Text(
                json!({"id":req["id"],"success":true,"result":result})
                    .to_string()
                    .into(),
            ))
            .await;
    })
}
fn auth(h: &HeaderMap) -> bool {
    h.get("authorization")
        .is_some_and(|v| v == "Bearer test-token")
}
async fn states(State(s): State<Fake>, h: HeaderMap) -> Response {
    if s.reject || !auth(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(s.entities.lock().unwrap().clone()).into_response()
}
async fn state(State(s): State<Fake>, Path(id): Path<String>, h: HeaderMap) -> Response {
    if !auth(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match s
        .entities
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.entity_id == id)
        .cloned()
    {
        Some(e) => Json(e).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
async fn service(
    State(s): State<Fake>,
    Path((domain, action)): Path<(String, String)>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if !auth(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    s.posts
        .lock()
        .unwrap()
        .push((format!("{domain}/{action}"), v.clone()));
    let mut entities = s.entities.lock().unwrap();
    if let Some(e) = entities
        .iter_mut()
        .find(|e| e.entity_id == v["entity_id"].as_str().unwrap_or(""))
    {
        e.state = match action.as_str() {
            "turn_on" => "on",
            "turn_off" => "off",
            "open_cover" => "open",
            "close_cover" => "closed",
            "start" => "cleaning",
            "pause" => "paused",
            "stop" => "idle",
            "return_to_base" => "returning",
            _ => &e.state,
        }
        .into();
        if let Some(pct) = v.get("brightness_pct").and_then(Value::as_u64) {
            e.attributes["brightness"] = json!((pct * 255 / 100) as u64);
        }
        if let Some(rgb) = v.get("rgb_color") {
            e.attributes["rgb_color"] = rgb.clone();
        }
        if let Some(temp) = v.get("temperature") {
            e.attributes["temperature"] = temp.clone();
        }
        e.last_updated = jiff::Timestamp::now().to_string();
    }
    if action == "send_message" && s.ack.load(Ordering::Relaxed) {
        if let Some(e) = entities.iter_mut().find(|e| e.entity_id == "sensor.result") {
            e.state = r#"{"code":0}"#.into();
            e.last_reported = jiff::Timestamp::now().to_string();
        }
    }
    Json(json!([])).into_response()
}
async fn template_handler(h: HeaderMap, Json(v): Json<Value>) -> Response {
    if !auth(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let tpl = v["template"].as_str().unwrap_or("");
    format!("TPL:{tpl}").into_response()
}
async fn history_handler(Path(_ts): Path<String>, h: HeaderMap) -> Response {
    if !auth(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!([[
        {"entity_id": "sensor.power", "state": "120.5", "last_changed": "2026-12-01T10:00:00Z"},
        {"entity_id": "sensor.power", "state": "240.5", "last_changed": "2026-12-01T11:00:00Z"},
        {"entity_id": "sensor.power", "state": "180.5", "last_changed": "2026-12-01T12:00:00Z"}
    ]]))
    .into_response()
}
async fn save_scene(State(s): State<Fake>, Path(key): Path<String>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    if !auth(&h) { return StatusCode::UNAUTHORIZED.into_response(); }
    s.posts.lock().unwrap().push((key, v.clone()));
    let mut scene = entity("scene.evening", "unknown");
    scene.attributes = json!({"friendly_name": v["name"]});
    s.entities.lock().unwrap().push(scene);
    Json(json!({"result":"ok"})).into_response()
}
async fn get_config(State(s): State<Fake>, Path((kind, key)): Path<(String, String)>, h: HeaderMap) -> Response {
    if !auth(&h) { return StatusCode::UNAUTHORIZED.into_response(); }
    if kind != "automation" {
        return StatusCode::NOT_FOUND.into_response();
    }
    match s.automations.lock().unwrap().get(&key).cloned() {
        Some(cfg) => Json(cfg).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
async fn delete_config(State(s): State<Fake>, Path((kind, key)): Path<(String, String)>, h: HeaderMap) -> Response {
    if !auth(&h) { return StatusCode::UNAUTHORIZED.into_response(); }
    if kind != "automation" {
        return StatusCode::NOT_FOUND.into_response();
    }
    let removed = s.automations.lock().unwrap().remove(&key).is_some();
    if !removed {
        return StatusCode::NOT_FOUND.into_response();
    }
    s.deletes.lock().unwrap().push(key.clone());
    s.entities.lock().unwrap().retain(|e| e.attributes["id"].as_str() != Some(key.as_str()));
    Json(json!({"result":"ok"})).into_response()
}
async fn conversation_process(State(s): State<Fake>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    if !auth(&h) { return StatusCode::UNAUTHORIZED.into_response(); }
    let text = v["text"].as_str().unwrap_or("").to_string();
    s.conv_calls.lock().unwrap().push(text.clone());
    Json(json!({
        "response": {
            "response_type": "action_done",
            "speech": {"plain": {"speech": format!("Запущено: {text}")}}
        }
    }))
    .into_response()
}
async fn save_config(State(s): State<Fake>, Path((kind, key)): Path<(String, String)>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    if !auth(&h) { return StatusCode::UNAUTHORIZED.into_response(); }
    s.posts.lock().unwrap().push((format!("{kind}:{key}"), v.clone()));
    if kind == "automation" {
        s.automations.lock().unwrap().insert(key.clone(), v.clone());
    }
    let mut entities = s.entities.lock().unwrap();
    if let Some(existing) = entities.iter_mut().find(|e| {
        e.domain() == kind && (e.attributes["id"].as_str() == Some(key.as_str()) || e.entity_id == format!("{kind}.{key}"))
    }) {
        existing.attributes["friendly_name"] = v["alias"].clone();
        existing.attributes["id"] = json!(key);
    } else {
        let mut e = entity(&format!("{kind}.{key}"), if kind == "automation" { "on" } else { "off" });
        e.attributes = json!({"friendly_name": v["alias"], "id": key});
        entities.push(e);
    }
    Json(json!({"result":"ok"})).into_response()
}
async fn services_handler(h: HeaderMap) -> Response {
    if !auth(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!([{
        "domain": "script",
        "services": {
            "clean_one": {
                "fields": {"room_id": {"description": "Room ID"}}
            }
        }
    }]))
    .into_response()
}
async fn server(entities: Vec<Entity>) -> Server {
    let state = Fake {
        entities: Arc::new(Mutex::new(entities)),
        posts: Arc::default(),
        devices: Arc::default(),
        automations: Arc::default(),
        deletes: Arc::default(),
        conv_calls: Arc::default(),
        reject: false,
        ack: Arc::new(AtomicBool::new(true)),
    };
    let app = Router::new()
        .route("/api/states", get(states))
        .route("/api/states/{id}", get(self::state))
        .route("/api/services", get(services_handler))
        .route("/api/conversation/process", post(conversation_process))
        .route("/api/config/scene/config/{id}", post(save_scene))
        .route("/api/config/{kind}/config/{id}", get(get_config).post(save_config).delete(delete_config))
        .route("/api/services/{domain}/{action}", post(service))
        .route("/api/template", post(template_handler))
        .route("/api/history/period/{ts}", get(history_handler))
        .route("/api/websocket", get(mock_ws))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Server { url, task, state }
}
fn params(s: &Server, op: &str, args: Value, rooms: Vec<Room>) -> Value {
    json!({"op":op,"config":{"url":s.url,"token":"test-token","rooms":rooms},"args":args})
}
fn binding() -> Room {
    Room {
        name: "Кухня".into(),
        aliases: vec!["kitchen".into()],
        vacuum: "vacuum.robot".into(),
        entity: "notify.room_sweep".into(),
        room_ids: "7".into(),
        info_entity: "sensor.room_information".into(),
        info_room: "Kitchen".into(),
        result_entity: "sensor.result".into(),
        service_data: Value::Null,
    }
}

#[tokio::test]
async fn scene_is_saved_then_discovered_and_run_separately() {
    let server = server(vec![entity("light.desk", "off")]).await;
    let ha = HomeAssistant::new().unwrap();
    let scene = json!({"action":"create_scene","scene_name":"Вечер","scene_entities":[
        {"entity_id":"light.desk","state":"on","attributes":{"brightness":64}}
    ]});
    let answer = ha.request(params(&server, "control", json!(scene.to_string()), vec![])).await.unwrap();
    assert!(answer.as_str().unwrap().contains("сохранена"));
    let list = ha.request(params(&server, "catalog", json!(true), vec![])).await.unwrap();
    assert!(list.as_array().unwrap().iter().any(|e| e["entity_id"] == "scene.evening"));
    assert!(ha.request(params(&server, "create_scene", scene, vec![])).await.is_err());
    assert!(ha.request(params(&server, "run_scene", json!("light.desk"), vec![])).await.is_err());
    ha.request(params(&server, "run_scene", json!("scene.evening"), vec![])).await.unwrap();
    let posts = server.state.posts.lock().unwrap();
    assert_eq!(posts.len(), 2);
    assert!(posts[0].0.starts_with("jarvis_"));
    assert_eq!(posts[0].1, json!({"name":"Вечер","entities":{"light.desk":{"state":"on","brightness":64}}}));
    assert_eq!(posts[1].0, "scene/turn_on");
}

#[tokio::test]
async fn stop_targets_only_the_cleaning_robot_even_with_child_lock_and_another_vacuum() {
    let server = server(vec![entity("vacuum.cleaner", "cleaning"), entity("vacuum.second", "docked"),
        entity("switch.cleaner_child_lock", "on"), entity("button.cleaner_stop_working_a_1", "unknown")]).await;
    let ha = HomeAssistant::new().unwrap();
    let reply = ha.request(params(&server, "fast", json!("Джарвис, выключи пылес ос"), vec![])).await.unwrap();
    assert_eq!(reply["ok"], true);
    assert_eq!(server.state.posts.lock().unwrap().as_slice(),
        &[("vacuum/stop".into(), json!({"entity_id":"vacuum.cleaner"}))]);
}

#[test]
fn urls_and_room_names() {
    assert_eq!(
        validate_url(" http://localhost:8123/base/ ").unwrap(),
        "http://localhost:8123/base"
    );
    for s in [
        "file:///tmp/x",
        "http://u:pass@localhost",
        "http://localhost/?x=1",
        "http://localhost/#x",
    ] {
        assert!(validate_url(s).is_err(), "{s}");
    }
    assert!(commands::room_mention("убери на кухне", "Кухня"));
    assert!(!commands::room_mention("убери в кухонном шкафу", "Кухня"));
    assert!(!valid_entity("light.x/../../services"));
}
#[tokio::test]
async fn controls_confirmed_states_and_refuses_unknown_rooms() {
    let server = server(vec![
        entity("light.test", "off"),
        entity("vacuum.robot", "docked"),
    ])
    .await;
    let ha = HomeAssistant::new().unwrap();
    let result = ha
        .request(params(
            &server,
            "control",
            json!(r#"{"entity_id":"light.test","action":"turn_on"}"#),
            vec![],
        ))
        .await
        .unwrap();
    assert_eq!(result, "light.test: включено.");
    assert_eq!(server.state.posts.lock().unwrap().len(), 1);
    let result = ha
        .request(params(
            &server,
            "control",
            json!(r#"{"entity_id":"vacuum.robot","action":"clean_room","room":"Неизвестная"}"#),
            vec![],
        ))
        .await
        .unwrap();
    assert!(result.as_str().unwrap().contains("ещё не настроена"));
    assert_eq!(server.state.posts.lock().unwrap().len(), 1);
    let result = ha
        .request(params(
            &server,
            "command",
            json!("Джарвис, убери спальню!"),
            vec![],
        ))
        .await
        .unwrap();
    assert!(
        result
            .as_str()
            .unwrap()
            .contains("Всю квартиру вместо неё не запускаю")
    );
    assert_eq!(server.state.posts.lock().unwrap().len(), 1);
    assert_eq!(
        ha.request(params(
            &server,
            "intent",
            json!("Джарвис, останови пылесос!"),
            vec![]
        ))
        .await
        .unwrap(),
        true
    );
    assert_eq!(
        ha.request(params(
            &server,
            "intent",
            json!("Расскажи про пылесос"),
            vec![]
        ))
        .await
        .unwrap(),
        false
    );
}
#[tokio::test]
async fn room_ids_are_refreshed_and_success_requires_fresh_ack() {
    let mut info = entity("sensor.room_information", "unknown");
    info.attributes = json!({"rooms":[{"id":23,"name":"Kitchen"}]});
    let server = server(vec![
        entity("vacuum.robot", "docked"),
        entity("notify.room_sweep", "unknown"),
        info,
        entity("sensor.result", r#"{"code":9}"#),
    ])
    .await;
    let ha = HomeAssistant::new().unwrap();
    let result = ha
        .request(params(
            &server,
            "command",
            json!("Джарвис, убери на кухне!"),
            vec![binding()],
        ))
        .await
        .unwrap();
    assert!(
        result.as_str().unwrap().contains("подтвердил команду"),
        "{result}"
    );
    let posts = server.state.posts.lock().unwrap();
    assert_eq!(posts[0].0, "notify/send_message");
    assert_eq!(posts[0].1["message"], "'23'");
    drop(posts);
    server.state.ack.store(false, Ordering::Relaxed);
    {
        let mut entities = server.state.entities.lock().unwrap();
        let result = entities
            .iter_mut()
            .find(|e| e.entity_id == "sensor.result")
            .unwrap();
        result.state = r#"{"code":0}"#.into();
        result.last_updated = "2000-01-01T00:00:00Z".into();
        result.last_reported = result.last_updated.clone();
    }
    let result = ha
        .request(params(
            &server,
            "control",
            json!(r#"{"action":"clean_room","room":"Кухня"}"#),
            vec![binding()],
        ))
        .await
        .unwrap();
    assert!(
        result.as_str().unwrap().contains("Жду подтверждения"),
        "старый успех не подтверждает новую команду: {result}"
    );
    // Пропавшая комната не подменяется прежним номером зоны.
    server
        .state
        .entities
        .lock()
        .unwrap()
        .iter_mut()
        .find(|e| e.entity_id == "sensor.room_information")
        .unwrap()
        .attributes = json!({"rooms":[{"id":4,"name":"Bedroom"}]});
    let result = ha
        .request(params(
            &server,
            "control",
            json!(r#"{"action":"clean_room","room":"Кухня"}"#),
            vec![binding()],
        ))
        .await
        .unwrap();
    assert!(result.as_str().unwrap().contains("изменилась"));
    assert_eq!(server.state.posts.lock().unwrap().len(), 2);
}
#[tokio::test]
async fn discovers_rooms_from_same_device_via_websocket() {
    let mut info = entity("sensor.robot_room_information", "unknown");
    info.attributes = json!({"rooms":[{"id":23,"name":"Kitchen"}]});
    let server = server(vec![
        entity("vacuum.robot", "docked"),
        info,
        entity("notify.robot_start_vacuum_room_sweep_a_7_1", "unknown"),
        entity("notify.other_start_vacuum_room_sweep_a_7_1", "unknown"),
        entity("sensor.robot_action_result_p_7_1", "unknown"),
    ])
    .await;
    for e in server.state.entities.lock().unwrap().iter() {
        server.state.devices.lock().unwrap().insert(
            e.entity_id.clone(),
            if e.entity_id.contains("other") {
                "other"
            } else {
                "robot"
            }
            .into(),
        );
    }
    let ha = HomeAssistant::new().unwrap();
    let result = ha
        .request(params(&server, "rooms", Value::Null, vec![]))
        .await
        .unwrap();
    assert_eq!(result[0]["name"], "Кухня");
    assert_eq!(result[0]["room_ids"], "23");
    assert_eq!(
        result[0]["result_entity"],
        "sensor.robot_action_result_p_7_1"
    );
    assert_eq!(
        result[0]["entity"],
        "notify.robot_start_vacuum_room_sweep_a_7_1"
    );
}

#[tokio::test]
async fn stops_robot_and_only_its_own_washing_base() {
    let server = server(vec![
        entity("vacuum.robot", "cleaning"),
        entity(
            "sensor.robot_base_station_working_status_1",
            r#"{"mode":3}"#,
        ),
        entity("button.robot_stop_mop_wash_a_1", "unknown"),
        entity("button.other_stop_mop_wash_a_1", "unknown"),
    ])
    .await;
    for e in server.state.entities.lock().unwrap().iter() {
        server.state.devices.lock().unwrap().insert(
            e.entity_id.clone(),
            if e.entity_id.contains("other") {
                "other"
            } else {
                "robot"
            }
            .into(),
        );
    }
    let ha = HomeAssistant::new().unwrap();
    let result = ha
        .request(params(
            &server,
            "command",
            json!("Останови пылесос"),
            vec![],
        ))
        .await
        .unwrap();
    assert_eq!(result, "vacuum.robot: ожидает.");
    let posts = server.state.posts.lock().unwrap();
    assert!(
        posts
            .iter()
            .any(|(op, v)| op == "button/press"
                && v["entity_id"] == "button.robot_stop_mop_wash_a_1")
    );
    assert!(
        !posts
            .iter()
            .any(|(_, v)| v["entity_id"] == "button.other_stop_mop_wash_a_1")
    );
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].0, "vacuum/stop");
}
#[tokio::test]
async fn validates_config_and_preserves_token_only_for_same_server() {
    let server = server(vec![entity("light.test", "off")]).await;
    let ha = HomeAssistant::new().unwrap();
    let mut p = params(&server, "settings.validate", Value::Null, vec![]);
    p["config"]["token"] = "".into();
    p["previous"] = json!({"url":server.url,"token":"test-token"});
    let validated = ha.request(p.clone()).await.unwrap();
    assert_eq!(validated["token"], "test-token");
    p["previous"]["url"] = "http://other.invalid".into();
    assert!(ha.request(p).await.unwrap_err().contains("токен"));
    let mut room = binding();
    room.entity = "script.missing".into();
    assert!(
        ha.request(params(
            &server,
            "settings.validate",
            Value::Null,
            vec![room]
        ))
        .await
        .is_err()
    );
}
#[tokio::test]
async fn caches_states_but_drops_cache_on_config_changes() {
    let server = server(vec![entity("light.test", "off")]).await;
    let ha = HomeAssistant::new().unwrap();
    assert_eq!(
        ha.request(params(&server, "catalog", false.into(), vec![]))
            .await
            .unwrap()[0]["state"],
        "off"
    );
    server.state.entities.lock().unwrap()[0].state = "on".into();
    assert_eq!(
        ha.request(params(&server, "catalog", false.into(), vec![]))
            .await
            .unwrap()[0]["state"],
        "off"
    );
    assert_eq!(
        ha.request(params(&server, "catalog", true.into(), vec![]))
            .await
            .unwrap()[0]["state"],
        "on"
    );
    let mut bad = params(&server, "catalog", false.into(), vec![]);
    bad["config"]["token"] = "invalid".into();
    assert!(ha.request(bad).await.is_err());
}

#[tokio::test]
async fn fast_handles_lights_brightness_color_covers_climate_and_ignores_unrelated() {
    let mut lamp_zal = entity("light.zal_svet", "off");
    lamp_zal.attributes = json!({"friendly_name": "Свет зал", "brightness": 102});
    let mut lamp_kitchen = entity("light.kitchen_svet", "off");
    lamp_kitchen.attributes = json!({"friendly_name": "Свет кухня"});
    let mut curtain = entity("cover.bedroom_curtain", "closed");
    curtain.attributes = json!({"friendly_name": "Шторы спальня"});
    let mut ac = entity("climate.ac", "off");
    ac.attributes = json!({"friendly_name": "Кондиционер"});
    let mut sc = entity("scene.night", "scening");
    sc.attributes = json!({"friendly_name": "Ночь"});
    let server = server(vec![lamp_zal, lamp_kitchen, curtain, ac, sc]).await;
    let ha = HomeAssistant::new().unwrap();

    let call_fast = |text: &str, room: &str| {
        let mut p = params(&server, "fast", json!(text), vec![]);
        p["room"] = json!(room);
        ha.request(p)
    };

    let r = call_fast("Джарвис, включи свет", "Зал").await.unwrap();
    assert_eq!(r["handled"], true);
    assert_eq!(r["ok"], true);
    assert_eq!(r["silent"], true);
    let posts = server.state.posts.lock().unwrap();
    assert_eq!(posts.last().unwrap().0, "light/turn_on");
    assert_eq!(posts.last().unwrap().1["entity_id"], "light.zal_svet");
    drop(posts);

    let r = call_fast("сделай свет на кухне ярче", "Зал").await.unwrap();
    assert_eq!(r["handled"], true);
    assert_eq!(r["ok"], true);
    assert_eq!(r["silent"], true);
    assert_eq!(server.state.posts.lock().unwrap().last().unwrap().1["entity_id"], "light.kitchen_svet");

    let r = call_fast("поставь яркость света в зале 60%", "").await.unwrap();
    assert_eq!(r["handled"], true);
    assert_eq!(r["ok"], true);
    assert_eq!(r["silent"], true);
    assert_eq!(server.state.posts.lock().unwrap().last().unwrap().1["brightness_pct"], 60);

    let r = call_fast("сделай свет в зале синим", "").await.unwrap();
    assert_eq!(r["handled"], true);
    assert_eq!(r["ok"], true);
    assert_eq!(r["silent"], true);
    assert_eq!(server.state.posts.lock().unwrap().last().unwrap().1["rgb_color"], json!([0, 48, 255]));

    let r = call_fast("открой шторы в спальне", "").await.unwrap();
    assert_eq!(r["handled"], true);
    assert_eq!(r["ok"], true);
    assert_eq!(r["silent"], true);
    assert_eq!(server.state.posts.lock().unwrap().last().unwrap().0, "cover/open_cover");

    let r = call_fast("поставь кондиционер на 23 градуса", "").await.unwrap();
    assert_eq!(r["handled"], true);
    assert_eq!(r["ok"], true);
    assert_eq!(r["silent"], true);
    let posts = server.state.posts.lock().unwrap();
    assert_eq!(posts.last().unwrap().0, "climate/set_temperature");
    assert_eq!(posts.last().unwrap().1["temperature"], 23.0);
    drop(posts);

    let r = call_fast("запусти сценарий ночь", "").await.unwrap();
    assert_eq!(r["handled"], true);
    assert_eq!(r["ok"], true);
    assert_eq!(r["silent"], true);
    assert_eq!(server.state.posts.lock().unwrap().last().unwrap().0, "scene/turn_on");

    assert_eq!(call_fast("включи музыку", "Зал").await.unwrap()["handled"], false);
    assert_eq!(call_fast("включи свет в лаборатории", "Зал").await.unwrap()["handled"], false);
}

#[tokio::test]
async fn context_keeps_late_switches_and_room_measurements() {
    let mut entities: Vec<_> = (0..120)
        .map(|i| entity(&format!("light.test_{i:03}"), "off"))
        .collect();
    let mut test_relay = entity("switch.zz_test_relay", "on");
    test_relay.attributes = json!({"friendly_name":"Тестовое реле"});
    entities.push(test_relay);
    let mut temperature = entity("sensor.room_1_temperature", "22.9");
    temperature.attributes = json!({"friendly_name":"Температура тестовой комнаты","device_class":"temperature","unit_of_measurement":"°C"});
    entities.push(temperature);
    let mut humidity = entity("sensor.room_1_humidity", "45");
    humidity.attributes = json!({"device_class":"humidity","unit_of_measurement":"%"});
    entities.push(humidity);
    entities.push(entity("sensor.energy_total", "1000"));
    let mut climate = entity("climate.room_1", "heat");
    climate.attributes = json!({"current_temperature":22.9,"temperature":23.5,"current_humidity":45});
    entities.push(climate);
    let server = server(entities).await;
    let ha = HomeAssistant::new().unwrap();
    let context = ha.request(params(&server,"context",Value::Null,vec![])).await.unwrap();
    let text = context.as_str().unwrap();
    assert!(text.contains("switch.zz_test_relay «Тестовое реле»: включено"), "{text}");
    assert!(text.contains("sensor.room_1_temperature «Температура тестовой комнаты»: 22.9 °C"), "{text}");
    assert!(text.contains("45 %"), "{text}");
    assert!(text.contains("текущая температура: 22.9; заданная температура: 23.5; текущая влажность: 45%"), "{text}");
    assert!(!text.contains("sensor.energy_total"));
    assert!(server.state.posts.lock().unwrap().is_empty());
    let status = ha.request(params(&server,"control",json!(r#"{"entity_id":"sensor.room_1_temperature","action":"status"}"#),vec![])).await.unwrap();
    assert_eq!(status,"Температура тестовой комнаты: 22.9 °C.");
    assert!(server.state.posts.lock().unwrap().is_empty());
}

#[test]
fn calendars_and_todo_lists_reach_the_model() {
    let mut cal = entity("calendar.family", "off");
    cal.attributes = json!({"friendly_name":"Семья","message":"Стоматолог","start_time":"2026-12-03 18:00:00","end_time":"2026-12-03 19:00:00"});
    assert!(cal.in_context());
    assert_eq!(cal.state_description(), "ближайшее событие «Стоматолог» в 2026-12-03 18:00");
    cal.state = "on".into();
    assert_eq!(cal.state_description(), "сейчас идёт «Стоматолог» до 2026-12-03 19:00");
    cal.attributes = json!({"friendly_name":"Семья"});
    cal.state = "off".into();
    assert_eq!(cal.state_description(), "ближайших событий нет");
    let todo = entity("todo.shopping", "3");
    assert!(todo.in_context());
    assert_eq!(todo.state_description(), "незавершённых дел: 3");
    let mut status = entity("sensor.router_status", "online");
    status.attributes = json!({"friendly_name":"Роутер"});
    assert!(status.in_context(), "текстовые *_status датчики остаются в контексте");

    let mut uptime = entity("sensor.miniserver_uptime", "7д 17ч 28м");
    uptime.attributes = json!({"friendly_name":"MiniServer Uptime"});
    assert!(uptime.in_context(), "текстовые *_uptime датчики попадают в контекст");
    uptime.state = "unavailable".into();
    assert!(!uptime.in_context());

    let mut load = entity("sensor.miniserver_cpu_load", "3.11");
    load.attributes = json!({"friendly_name":"MiniServer CPU Load"});
    assert!(load.in_context(), "безразмерные *_cpu_load датчики попадают в контекст");
    load.state = "unknown".into();
    assert!(!load.in_context());
}

#[test]
fn unavailable_measurements_do_not_invent_readings() {
    let mut e = entity("climate.test", "unavailable");
    e.attributes = json!({"current_temperature":24,"temperature":25});
    assert_eq!(e.state_description(),"недоступно");
    e.entity_id = "sensor.temperature".into();
    e.state = "unknown".into();
    e.attributes = json!({"device_class":"temperature","unit_of_measurement":"°C"});
    assert_eq!(e.state_description(),"состояние пока неизвестно");
}

#[tokio::test]
async fn supports_search_get_state_history_template_call_service_climate_lock_and_batch() {
    let mut ac = entity("climate.ac", "off");
    ac.attributes = json!({"friendly_name": "Кондиционер", "current_temperature": 24.0, "temperature": 22.0});
    let mut fan = entity("fan.breezer", "off");
    fan.attributes = json!({"friendly_name": "Бризер", "percentage": 50});
    let mut lock = entity("lock.child", "unlocked");
    lock.attributes = json!({"friendly_name": "Блокировка розетки"});
    let mut sel = entity("select.mode", "auto");
    sel.attributes = json!({"friendly_name": "Режим", "options": ["auto", "quiet"]});
    let mut num = entity("number.volume", "50");
    num.attributes = json!({"friendly_name": "Громкость"});
    let mut power = entity("sensor.power", "180.5");
    power.attributes = json!({"friendly_name": "Мощность", "device_class": "power", "unit_of_measurement": "W", "entity_picture": "should_be_stripped"});
    let mut clean_script = entity("script.clean_one", "off");
    clean_script.attributes = json!({"friendly_name": "Уборка комнаты"});

    let server = server(vec![ac, fan, lock, sel, num, power, clean_script]).await;
    let ha = HomeAssistant::new().unwrap();

    // search
    let sres = ha.request(params(&server, "control", json!(r#"{"action":"search","query":"мощность","domain":"sensor"}"#), vec![])).await.unwrap();
    assert!(sres.as_str().unwrap().contains("sensor.power"), "{sres}");
    assert!(sres.as_str().unwrap().contains("180.5 W"), "{sres}");

    // get_state strips noisy attributes
    let gres = ha.request(params(&server, "control", json!(r#"{"action":"get_state","entity_id":"sensor.power"}"#), vec![])).await.unwrap();
    assert!(gres.as_str().unwrap().contains("180.5 W"));
    assert!(!gres.as_str().unwrap().contains("should_be_stripped"));

    // history
    let hres = ha.request(params(&server, "control", json!(r#"{"action":"history","entity_id":"sensor.power","hours":12}"#), vec![])).await.unwrap();
    assert!(hres.as_str().unwrap().contains("мин 120.50") && hres.as_str().unwrap().contains("макс 240.50"), "{hres}");

    // render_template
    let tres = ha.request(params(&server, "control", json!(r#"{"action":"render_template","template":"{{ states('sensor.power') }}"}"#), vec![])).await.unwrap();
    assert!(tres.as_str().unwrap().starts_with("TPL:"));

    // call_service blocks unsafe core services and runs safe ones
    let blocked = ha.request(params(&server, "control", json!(r#"{"action":"call_service","service":"homeassistant.restart"}"#), vec![])).await.unwrap();
    assert!(blocked.as_str().unwrap().contains("запрещён"), "{blocked}");

    let cres = ha.request(params(&server, "control", json!(r#"{"action":"call_service","service":"script.clean_one","data":{"room_id":5}}"#), vec![])).await.unwrap();
    assert!(cres.as_str().unwrap().contains("выполнен"));
    assert_eq!(server.state.posts.lock().unwrap().last().unwrap().1["room_id"], 5);

    // set_climate + lock + select_option + set_value + batch
    let bres = ha.request(params(&server, "control", json!(r#"{"action":"batch","actions":[
        {"action":"set_climate","entity_id":"climate.ac","hvac_mode":"cool","temperature":21},
        {"action":"lock","entity_id":"lock.child"},
        {"action":"select_option","entity_id":"select.mode","option":"quiet"},
        {"action":"set_value","entity_id":"number.volume","value":80}
    ]}"#), vec![])).await.unwrap();
    let btxt = bres.as_str().unwrap();
    assert!(btxt.contains("1.") && btxt.contains("4."), "{btxt}");

    // fast-path ClimateMode, FanSpeed, Lock
    let f1 = ha.request(params(&server, "fast", json!("включи охлаждение на кондиционере"), vec![])).await.unwrap();
    assert_eq!(f1["handled"], true);
    let f2 = ha.request(params(&server, "fast", json!("поставь вентилятор бризер на 80%"), vec![])).await.unwrap();
    assert_eq!(f2["handled"], true);
    let f3 = ha.request(params(&server, "fast", json!("заблокируй замок"), vec![])).await.unwrap();
    assert_eq!(f3["handled"], true);

    // Multi-room script binding + script variables
    let r1 = Room {
        name: "Кухня".into(),
        aliases: vec![],
        vacuum: "vacuum.robot".into(),
        entity: "script.clean_one".into(),
        room_ids: "6".into(),
        info_entity: String::new(),
        info_room: String::new(),
        result_entity: String::new(),
        service_data: json!({"room_id": 6}),
    };
    let r2 = Room {
        name: "Коридор".into(),
        aliases: vec![],
        vacuum: "vacuum.robot".into(),
        entity: "script.clean_one".into(),
        room_ids: "7".into(),
        info_entity: String::new(),
        info_room: String::new(),
        result_entity: String::new(),
        service_data: json!({"room_id": 7}),
    };
    let mvac = ha.request(params(&server, "command", json!("убери на кухне и в коридоре"), vec![r1, r2])).await.unwrap();
    assert!(mvac.as_str().unwrap().contains("Кухня, Коридор"), "{mvac}");

    // Context includes script fields after catalog/context call
    let ctx = ha.request(params(&server, "context", Value::Null, vec![])).await.unwrap();
    assert!(ctx.as_str().unwrap().contains("script.clean_one «Уборка комнаты» (поля: room_id)"), "{ctx}");
}

#[tokio::test]
async fn live_ws_sync_populates_areas_and_fast_aliases() {
    let (tx, _rx) = tokio::sync::broadcast::channel::<String>(16);
    let tx_ws = tx.clone();
    let app = Router::new()
        .route("/api/states", get(|| async {
            Json(json!([{"entity_id": "light.desk", "state": "on", "attributes": {"friendly_name": "Подсветка"}}]))
        }))
        .route("/api/states/light.desk", get(|| async {
            Json(json!({"entity_id": "light.desk", "state": "on", "attributes": {"friendly_name": "Подсветка"}}))
        }))
        .route("/api/websocket", get(move |upgrade: WebSocketUpgrade| {
            let mut rx = tx_ws.subscribe();
            async move {
                upgrade.on_upgrade(move |mut ws: WebSocket| async move {
                    ws.send(Message::Text(json!({"type": "auth_required"}).to_string().into())).await.unwrap();
                    let _ = ws.recv().await;
                    ws.send(Message::Text(json!({"type": "auth_ok"}).to_string().into())).await.unwrap();
                    loop {
                        tokio::select! {
                            msg = ws.recv() => {
                                let Some(Ok(Message::Text(txt))) = msg else { break };
                                let v: Value = serde_json::from_str(&txt).unwrap();
                                let id = v["id"].clone();
                                let reply = match v["type"].as_str().unwrap_or("") {
                                    "config/entity_registry/list" => json!([
                                        {"entity_id": "light.desk", "area_id": "zal"}
                                    ]),
                                    "config/area_registry/list" => json!([
                                        {"area_id": "zal", "name": "Зал", "aliases": ["гостиная"]}
                                    ]),
                                    "config/device_registry/list" => json!([]),
                                    "get_states" => json!([
                                        {"entity_id": "light.desk", "state": "off", "attributes": {"friendly_name": "Подсветка"}}
                                    ]),
                                    _ => Value::Null,
                                };
                                ws.send(Message::Text(json!({"id": id, "type": "result", "success": true, "result": reply}).to_string().into())).await.unwrap();
                            }
                            ev = rx.recv() => {
                                if let Ok(msg) = ev {
                                    let _ = ws.send(Message::Text(msg.into())).await;
                                }
                            }
                        }
                    }
                })
            }
        }))
        .route("/api/services/light/turn_on", post(|| async { Json(json!([])) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let ha = HomeAssistant::new().unwrap();
    let cfg = json!({
        "url": url,
        "token": "ws-test",
        "aliases": [{"name": "стол", "entity_id": "light.desk", "area": "Зал"}]
    });
    // Trigger initial client creation & WS startup
    let _ = ha.request(json!({"op": "info", "config": cfg})).await.unwrap();
    for _ in 0..30 {
        let info = ha.request(json!({"op": "info", "config": cfg})).await.unwrap();
        if info["ws_connected"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let info = ha.request(json!({"op": "info", "config": cfg})).await.unwrap();
    assert_eq!(info["ws_connected"], true, "{info}");
    assert_eq!(info["areas"], 1);

    // Push live WS state_changed event without touching REST /api/states!
    let _ = tx.send(json!({
        "type": "event",
        "event": {
            "event_type": "state_changed",
            "data": {
                "entity_id": "light.desk",
                "new_state": {"entity_id": "light.desk", "state": "on", "attributes": {"friendly_name": "Подсветка"}}
            }
        }
    }).to_string());
    tokio::time::sleep(Duration::from_millis(50)).await;

    let cat = ha.request(json!({"op": "catalog", "config": cfg, "args": false})).await.unwrap();
    assert_eq!(cat[0]["state"], "on", "expected live WS state update: {cat}");

    // Fast-path by alias + area
    let f = ha.request(json!({"op": "fast", "config": cfg, "args": "включи стол в зале", "room": ""})).await.unwrap();
    assert_eq!(f["handled"], true, "{f}");

    let target = "abcdef123456abcdef123456";
    for address in ["112233445566112233445566", target] {
        let _ = tx.send(json!({"type":"event","event":{
            "event_type":"yajarvis_sound","data":{"target":address,"sound":"on","volume":40}
        }}).to_string());
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let sounds = ha.request(json!({"op":"sounds","config":cfg,"args":target})).await.unwrap();
    assert_eq!(sounds, json!([{"target":target,"sound":"on","volume":40}]));
    assert_eq!(ha.request(json!({"op":"sounds","config":cfg,"args":target})).await.unwrap(), json!([]));

    // Context groups under [Зал]
    let ctx = ha.request(json!({"op": "context", "config": cfg})).await.unwrap();
    assert!(ctx.as_str().unwrap().contains("[Зал]"), "{ctx}");

    ha.stop();
    task.abort();
}

#[tokio::test]
async fn humidifier_water_heater_security_guards_and_stop() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let humid_calls = Arc::new(AtomicUsize::new(0));
    let svc_calls = Arc::new(AtomicUsize::new(0));
    let h_c = humid_calls.clone();
    let s_c = svc_calls.clone();

    let app = Router::new()
        .route("/api/states", get(|| async {
            Json(json!([
                {
                    "entity_id": "humidifier.bedroom",
                    "state": "on",
                    "attributes": {
                        "friendly_name": "Увлажнитель",
                        "current_humidity": 42,
                        "humidity": 55,
                        "mode": "auto"
                    }
                },
                {
                    "entity_id": "water_heater.boiler",
                    "state": "eco",
                    "attributes": {
                        "friendly_name": "Бойлер",
                        "current_temperature": 48,
                        "temperature": 60,
                        "temperature_unit": "°C"
                    }
                },
                {
                    "entity_id": "light.desk",
                    "state": "on",
                    "attributes": {"friendly_name": "Лампа стола"}
                },
                {
                    "entity_id": "light.secret",
                    "state": "on",
                    "attributes": {"friendly_name": "Секретная лампа"}
                },
                {
                    "entity_id": "lock.front",
                    "state": "locked",
                    "attributes": {"friendly_name": "Входной замок"}
                }
            ]))
        }))
        .route("/api/states/humidifier.bedroom", get(|| async {
            Json(json!({
                "entity_id": "humidifier.bedroom",
                "state": "off",
                "attributes": {"friendly_name": "Увлажнитель"}
            }))
        }))
        .route("/api/services/humidifier/turn_off", post(move || {
            let h_c = h_c.clone();
            async move {
                h_c.fetch_add(1, Ordering::SeqCst);
                Json(json!([]))
            }
        }))
        .route("/api/services/{domain}/{svc}", post(move || {
            let s_c = s_c.clone();
            async move {
                s_c.fetch_add(1, Ordering::SeqCst);
                Json(json!([]))
            }
        }))
        .route("/api/websocket", get(|upgrade: WebSocketUpgrade| async move {
            upgrade.on_upgrade(|mut ws: WebSocket| async move {
                ws.send(Message::Text(json!({"type": "auth_required"}).to_string().into())).await.unwrap();
                let _ = ws.recv().await;
                ws.send(Message::Text(json!({"type": "auth_ok"}).to_string().into())).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.recv().await {
                    let v: Value = serde_json::from_str(&txt).unwrap();
                    let id = v["id"].clone();
                    let reply = match v["type"].as_str().unwrap_or("") {
                        "config/entity_registry/list" => json!([]),
                        "config/area_registry/list" => json!([{"area_id": "zal", "name": "Зал"}]),
                        "config/device_registry/list" => json!([]),
                        "get_states" => json!([
                            {"entity_id": "humidifier.bedroom", "state": "on", "attributes": {"friendly_name": "Увлажнитель", "current_humidity": 42, "humidity": 55, "mode": "auto"}},
                            {"entity_id": "water_heater.boiler", "state": "eco", "attributes": {"friendly_name": "Бойлер", "current_temperature": 48, "temperature": 60, "temperature_unit": "°C"}},
                            {"entity_id": "light.desk", "state": "on", "attributes": {"friendly_name": "Лампа стола"}},
                            {"entity_id": "light.secret", "state": "on", "attributes": {"friendly_name": "Секретная лампа"}},
                            {"entity_id": "lock.front", "state": "locked", "attributes": {"friendly_name": "Входной замок"}}
                        ]),
                        _ => Value::Null,
                    };
                    ws.send(Message::Text(json!({"id": id, "type": "result", "success": true, "result": reply}).to_string().into())).await.unwrap();
                }
            })
        }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let ha = HomeAssistant::new().unwrap();
    let cfg = json!({
        "url": url,
        "token": "sec-test",
        "exclude_domains": ["lock"],
        "exclude_entities": ["light.secret"]
    });

    for _ in 0..30 {
        let info = ha.request(json!({"op": "info", "config": cfg})).await.unwrap();
        if info["ws_connected"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let info = ha.request(json!({"op": "info", "config": cfg})).await.unwrap();
    assert_eq!(info["ws_connected"], true, "{info}");

    // Failed settings.validate keeps the live connected WS client intact
    let bad = ha
        .request(json!({
            "op": "settings.validate",
            "config": {"url": "http://127.0.0.1:9", "token": "bad-tok"}
        }))
        .await;
    assert!(bad.is_err());
    let info_after = ha.request(json!({"op": "info", "config": cfg})).await.unwrap();
    assert_eq!(info_after["ws_connected"], true, "{info_after}");

    // Context includes humidifier & water_heater descriptions and skips excluded entities
    let ctx = ha.request(json!({"op": "context", "config": cfg})).await.unwrap();
    let ctx_s = ctx.as_str().unwrap();
    assert!(ctx_s.contains("humidifier.bedroom"), "{ctx_s}");
    assert!(ctx_s.contains("текущая влажность: 42%"), "{ctx_s}");
    assert!(ctx_s.contains("заданная влажность: 55%"), "{ctx_s}");
    assert!(ctx_s.contains("режим: auto"), "{ctx_s}");
    assert!(ctx_s.contains("water_heater.boiler"), "{ctx_s}");
    assert!(ctx_s.contains("заданная температура: 60 °C"), "{ctx_s}");
    assert!(!ctx_s.contains("light.secret"), "{ctx_s}");
    assert!(!ctx_s.contains("lock.front"), "{ctx_s}");

    // Fast-path humidifier status + turn_off
    let st_fast = ha
        .request(json!({"op": "fast", "config": cfg, "args": "статус увлажнителя", "room": ""}))
        .await
        .unwrap();
    assert_eq!(st_fast["handled"], true, "{st_fast}");
    assert!(st_fast["answer"].as_str().unwrap().contains("42%"), "{st_fast}");

    let off_fast = ha
        .request(json!({"op": "fast", "config": cfg, "args": "выключи увлажнитель", "room": ""}))
        .await
        .unwrap();
    assert_eq!(off_fast["handled"], true, "{off_fast}");
    assert_eq!(off_fast["ok"], true, "{off_fast}");
    assert_eq!(humid_calls.load(Ordering::SeqCst), 1);

    // Search respects exclusions
    let search_res = ha
        .request(json!({"op": "control", "config": cfg, "args": json!({"action": "search"}).to_string()}))
        .await
        .unwrap();
    let search_txt = search_res.as_str().unwrap();
    assert!(search_txt.contains("light.desk"), "{search_txt}");
    assert!(!search_txt.contains("light.secret"), "{search_txt}");
    assert!(!search_txt.contains("lock.front"), "{search_txt}");

    // call_service security checks
    for bad_call in [
        json!({"action": "call_service", "service": "shell_command.reboot"}),
        json!({"action": "call_service", "service": "python_script.eval"}),
        json!({"action": "call_service", "service": "light.turn_off", "entity_id": "all"}),
        json!({"action": "call_service", "service": "light.turn_off", "data": {"entity_id": "all"}}),
        json!({"action": "call_service", "service": "light.turn_off", "entity_id": "light.secret"}),
        json!({"action": "call_service", "service": "lock.unlock", "entity_id": "lock.front"}),
        json!({"action": "call_service", "service": "light.turn_on", "area": "Несуществующая"}),
    ] {
        let res = ha
            .request(json!({"op": "control", "config": cfg, "args": bad_call.to_string()}))
            .await
            .unwrap();
        let msg = res.as_str().unwrap();
        assert!(!msg.contains("выполнен"), "unexpected success for {bad_call}: {msg}");
    }
    assert_eq!(svc_calls.load(Ordering::SeqCst), 0);

    // op: "stop" clears the active client immediately
    let stopped = ha.request(json!({"op": "stop"})).await.unwrap();
    assert_eq!(stopped, true);
    assert!(ha.current.lock().unwrap().is_none());

    task.abort();
}

#[tokio::test]
async fn live_ws_handles_device_registry_update_and_empty_area_list() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (tx, _rx) = tokio::sync::broadcast::channel::<String>(16);
    let empty_areas = Arc::new(AtomicBool::new(false));
    let moved_device = Arc::new(AtomicBool::new(false));
    let tx_ws = tx.clone();
    let empty_flag = empty_areas.clone();
    let dev_flag = moved_device.clone();

    let app = Router::new()
        .route("/api/states", get(|| async {
            Json(json!([
                {"entity_id": "sensor.dev1_t", "state": "22", "attributes": {"friendly_name": "Датчик", "unit_of_measurement": "°C"}}
            ]))
        }))
        .route("/api/websocket", get(move |upgrade: WebSocketUpgrade| {
            let mut rx = tx_ws.subscribe();
            let empty_flag = empty_flag.clone();
            let dev_flag = dev_flag.clone();
            async move {
                upgrade.on_upgrade(move |mut ws: WebSocket| async move {
                    ws.send(Message::Text(json!({"type": "auth_required"}).to_string().into())).await.unwrap();
                    let _ = ws.recv().await;
                    ws.send(Message::Text(json!({"type": "auth_ok"}).to_string().into())).await.unwrap();
                    loop {
                        tokio::select! {
                            msg = ws.recv() => {
                                let Some(Ok(Message::Text(txt))) = msg else { break };
                                let v: Value = serde_json::from_str(&txt).unwrap();
                                let id = v["id"].clone();
                                let reply = match v["type"].as_str().unwrap_or("") {
                                    "config/entity_registry/list" => json!([
                                        {"entity_id": "sensor.dev1_t", "device_id": "dev1"}
                                    ]),
                                    "config/area_registry/list" => {
                                        if empty_flag.load(Ordering::SeqCst) {
                                            json!([])
                                        } else {
                                            json!([
                                                {"area_id": "zal", "name": "Зал"},
                                                {"area_id": "kuh", "name": "Кухня"}
                                            ])
                                        }
                                    }
                                    "config/device_registry/list" => {
                                        let area = if dev_flag.load(Ordering::SeqCst) { "kuh" } else { "zal" };
                                        json!([{"id": "dev1", "area_id": area}])
                                    }
                                    "get_states" => json!([
                                        {"entity_id": "sensor.dev1_t", "state": "22", "attributes": {"friendly_name": "Датчик", "unit_of_measurement": "°C"}}
                                    ]),
                                    _ => Value::Null,
                                };
                                ws.send(Message::Text(json!({"id": id, "type": "result", "success": true, "result": reply}).to_string().into())).await.unwrap();
                            }
                            ev = rx.recv() => {
                                if let Ok(msg) = ev {
                                    let _ = ws.send(Message::Text(msg.into())).await;
                                }
                            }
                        }
                    }
                })
            }
        }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let ha = HomeAssistant::new().unwrap();
    let cfg = json!({"url": url, "token": "ws-reg-test"});
    for _ in 0..30 {
        let info = ha.request(json!({"op": "info", "config": cfg})).await.unwrap();
        if info["ws_connected"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let info = ha.request(json!({"op": "info", "config": cfg})).await.unwrap();
    assert_eq!(info["ws_connected"], true, "{info}");
    assert_eq!(info["areas"], 2);

    moved_device.store(true, Ordering::SeqCst);
    let _ = tx.send(json!({
        "type": "event",
        "event": {"event_type": "device_registry_updated"}
    }).to_string());
    let mut moved = false;
    for _ in 0..30 {
        let ctx = ha.request(json!({"op": "context", "config": cfg})).await.unwrap();
        if ctx.as_str().unwrap_or("").contains("[Кухня]") {
            moved = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(moved, "expected sensor.dev1_t to move to Кухня after device_registry_updated");

    empty_areas.store(true, Ordering::SeqCst);
    let _ = tx.send(json!({
        "type": "event",
        "event": {"event_type": "area_registry_updated"}
    }).to_string());
    let mut cleared = false;
    for _ in 0..30 {
        let info = ha.request(json!({"op": "info", "config": cfg})).await.unwrap();
        if info["areas"] == 0 {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(cleared, "expected empty area_registry/list reply to clear cached areas");

    ha.stop();
    task.abort();
}

#[tokio::test]
async fn jarvis_creates_scripts_and_automations_in_home_assistant() {
    let mut door = entity("binary_sensor.door", "off");
    door.attributes = json!({"friendly_name":"Дверь","device_class":"door"});
    let server = server(vec![entity("light.hall", "off"), door, entity("switch.boiler", "off")]).await;
    let ha = HomeAssistant::new().unwrap();
    let control = |v: Value| params(&server, "control", json!(v.to_string()), vec![]);

    let script = json!({"action":"create_script","name":"Кино","steps":[
        {"service":"light.turn_off","entity_id":"light.hall"},
        {"delay":"0:00:05"},
        {"service":"switch.turn_on","entity_id":["switch.boiler"],"data":{}}
    ]});
    let reply = ha.request(control(script.clone())).await.unwrap();
    assert!(reply.as_str().unwrap().contains("Скрипт «Кино» сохранён"), "{reply}");
    // Повтор с тем же именем перезаписывает тот же скрипт, а не плодит копии.
    ha.request(control(script)).await.unwrap();

    let auto = json!({"action":"create_automation","name":"Свет при входе","triggers":[
        {"entity_id":"binary_sensor.door","to":"on"},{"sun":"sunset","offset":"-00:30"}
    ],"conditions":[{"weekdays":["mon","fri"]},{"after":"18:00"}],
    "steps":[{"service":"light.turn_on","entity_id":"light.hall","data":{"brightness_pct":60}}]});
    let reply = ha.request(control(auto)).await.unwrap();
    assert!(reply.as_str().unwrap().contains("сохранена и включена"), "{reply}");

    for bad in [
        json!({"action":"create_script","name":"Плохо","steps":[{"service":"shell_command.rm","entity_id":"light.hall"}]}),
        json!({"action":"create_script","name":"Нет такого","steps":[{"service":"light.turn_on","entity_id":"light.nope"}]}),
        json!({"action":"create_automation","name":"Без триггера","triggers":[],"steps":[{"delay":"00:00:01"}]}),
        json!({"action":"create_automation","name":"Кривое время","triggers":[{"time":"25:00"}],"steps":[{"delay":"00:00:01"}]}),
    ] {
        let reply = ha.request(control(bad.clone())).await.unwrap();
        assert!(!reply.as_str().unwrap().contains("сохран"), "{bad} → {reply}");
    }

    let posts = server.state.posts.lock().unwrap().clone();
    assert_eq!(posts.len(), 3);
    assert_eq!(posts[0].0, posts[1].0, "одно имя — один ключ");
    assert!(posts[0].0.starts_with("script:jarvis_"));
    assert_eq!(posts[0].1["sequence"], json!([
        {"action":"light.turn_off","target":{"entity_id":"light.hall"}},
        {"delay":"00:00:05"},
        {"action":"switch.turn_on","target":{"entity_id":["switch.boiler"]}}
    ]));
    assert!(posts[2].0.starts_with("automation:jarvis_"));
    let a = &posts[2].1;
    assert_eq!(a["id"].as_str(), posts[2].0.strip_prefix("automation:"));
    assert_eq!(a["triggers"], json!([
        {"trigger":"state","entity_id":"binary_sensor.door","to":"on"},
        {"trigger":"sun","event":"sunset","offset":"-00:30:00"}
    ]));
    assert_eq!(a["conditions"], json!([
        {"condition":"time","weekday":["mon","fri"]},{"condition":"time","after":"18:00:00"}
    ]));
    assert_eq!(a["actions"][0]["data"], json!({"brightness_pct":60}));
}

#[tokio::test]
async fn panel_lists_cards_and_runs_only_safe_buttons() {
    let mut auto = entity("automation.night", "on");
    auto.attributes = json!({"friendly_name":"Ночь","last_triggered":"2026-12-01T22:00:00Z","entity_picture":"/x.png"});
    let server = server(vec![entity("light.hall", "off"), auto]).await;
    let ha = HomeAssistant::new().unwrap();
    let mut p = params(&server, "panel", Value::Null, vec![]);
    p["config"]["exclude_entities"] = json!(["light.hall"]);
    let panel = ha.request(p).await.unwrap();
    let cards = panel["entities"].as_array().unwrap();
    let night = cards.iter().find(|c| c["entity_id"] == "automation.night").unwrap();
    assert_eq!(night["attributes"], json!({"friendly_name":"Ночь","last_triggered":"2026-12-01T22:00:00Z"}));
    assert_eq!(night["excluded"], false);
    assert_eq!(cards.iter().find(|c| c["entity_id"] == "light.hall").unwrap()["excluded"], true);

    let press = |action: &str, id: &str| params(&server, "panel_control", json!({"action":action,"entity_id":id}), vec![]);
    ha.request(press("toggle", "light.hall")).await.unwrap();
    ha.request(press("trigger", "automation.night")).await.unwrap();
    assert!(ha.request(press("call_service", "light.hall")).await.is_err());
    let posts = server.state.posts.lock().unwrap();
    assert_eq!(posts[0].0, "light/toggle");
    assert_eq!(posts[1].0, "automation/trigger");
}

#[tokio::test]
async fn turn_on_light_in_hall_means_wall_switches_not_lamp_features() {
    let named = |id: &str, state: &str, name: &str| {
        let mut e = entity(id, state);
        e.attributes = json!({"friendly_name": name});
        e
    };
    let server = server(vec![
        named("light.konditsioner_displei", "on", "Кондиционер Дисплей"),
        named("switch.gostinaia_lampa_ne_bespokoit", "off", "Лампа Не беспокоить"),
        named("light.gostinaia_lampa", "off", "Лампа"),
        named("light.shliuz", "off", "Подсветка стол"),
        named("switch.deerma_humidifier_jsq_led", "on", "deerma.humidifier.jsq Светодиод"),
        named("switch.kamera_ir_lamp", "on", "Камера ИК подсветка"),
        named("switch.shliuz_vykliuchatel_1", "off", "Выключатель зал Выключатель 1"),
        named("switch.shliuz_vykliuchatel_2", "off", "Выключатель зал Выключатель 2"),
        named("switch.shliuz_vykliuchatel_1_3", "off", "Выключатель кухня Выключатель 1"),
    ])
    .await;
    let ha = HomeAssistant::new().unwrap();
    let mut p = params(&server, "fast", json!("включи свет"), vec![]);
    p["room"] = json!("Зал");
    let reply = ha.request(p).await.unwrap();
    assert_eq!(reply["ok"], true, "{reply}");
    let touched: Vec<String> = server.state.posts.lock().unwrap().iter().map(|(s, v)| format!("{s} {}", v["entity_id"].as_str().unwrap_or(""))).collect();
    assert_eq!(touched, ["switch/turn_on switch.shliuz_vykliuchatel_1", "switch/turn_on switch.shliuz_vykliuchatel_2"]);

    server.state.posts.lock().unwrap().clear();
    let mut p = params(&server, "fast", json!("включи весь свет"), vec![]);
    p["room"] = json!("Зал");
    ha.request(p).await.unwrap();
    let mut touched: Vec<String> = server.state.posts.lock().unwrap().iter().map(|(_, v)| v["entity_id"].as_str().unwrap_or("").to_string()).collect();
    touched.sort();
    assert_eq!(touched, ["light.gostinaia_lampa", "light.shliuz", "switch.shliuz_vykliuchatel_1", "switch.shliuz_vykliuchatel_1_3", "switch.shliuz_vykliuchatel_2"],
        "весь свет — без дисплея кондиционера, светодиода увлажнителя, ИК камеры и «не беспокоить»");
}

#[tokio::test]
async fn device_settings_rename_retype_and_hide() {
    let named = |id: &str, state: &str, name: &str| {
        let mut e = entity(id, state);
        e.attributes = json!({"friendly_name": name});
        e
    };
    let server = server(vec![
        named("light.gostinaia_lampa", "off", "Лампа"),
        named("light.konditsioner_displei", "on", "Кондиционер Дисплей"),
        named("switch.shliuz_vykliuchatel_1", "off", "Выключатель зал Выключатель 1"),
        named("switch.shliuz_vykliuchatel_2", "off", "Выключатель зал Выключатель 2"),
    ])
    .await;
    let ha = HomeAssistant::new().unwrap();

    // Правка со страницы: модуль возвращает новые настройки, токен не трогает.
    let base = json!({"url": server.url, "token": "test-token"});
    let edit = |cfg: Value, args: Value| json!({"op": "device.update", "config": cfg, "args": args});
    let cfg = ha.request(edit(base.clone(), json!({"entity_id": "light.gostinaia_lampa", "name": "Торшер зал", "kind": "main_light"}))).await.unwrap();
    let cfg = ha.request(edit(cfg, json!({"entity_id": "switch.shliuz_vykliuchatel_2", "kind": "device", "hidden": false}))).await.unwrap();
    let cfg = ha.request(edit(cfg, json!({"entity_id": "light.konditsioner_displei", "hidden": true}))).await.unwrap();
    assert_eq!(cfg["token"], "test-token");
    assert_eq!(cfg["devices"]["light.gostinaia_lampa"]["kind"], "main_light");
    assert_eq!(cfg["exclude_entities"], json!(["light.konditsioner_displei"]));
    assert!(ha.request(edit(cfg.clone(), json!({"entity_id": "light.gostinaia_lampa", "kind": "lamp"}))).await.is_err());
    let reset = ha.request(edit(cfg.clone(), json!({"entity_id": "switch.shliuz_vykliuchatel_2", "kind": ""}))).await.unwrap();
    assert!(reset["devices"].get("switch.shliuz_vykliuchatel_2").is_none(), "пустая правка удаляется");

    // «Включи свет» слушается ручных типов: торшер стал основным светом, вторая клавиша — не свет.
    let mut p = json!({"op": "fast", "config": cfg.clone(), "args": "включи свет", "room": "Зал"});
    let reply = ha.request(p.take()).await.unwrap();
    assert_eq!(reply["ok"], true, "{reply}");
    let mut touched: Vec<String> = server.state.posts.lock().unwrap().iter().map(|(s, v)| format!("{s} {}", v["entity_id"].as_str().unwrap_or(""))).collect();
    touched.sort();
    assert_eq!(touched, ["light/turn_on light.gostinaia_lampa", "switch/turn_on switch.shliuz_vykliuchatel_1"]);

    // Страница видит и новое, и исходное имя, и тип по умолчанию.
    let panel = ha.request(json!({"op": "panel", "config": cfg})).await.unwrap();
    let card = |id: &str| panel["entities"].as_array().unwrap().iter().find(|c| c["entity_id"] == id).unwrap().clone();
    let lamp = card("light.gostinaia_lampa");
    assert_eq!((lamp["name"].as_str(), lamp["ha_name"].as_str(), lamp["kind"].as_str(), lamp["auto_kind"].as_str()),
        (Some("Торшер зал"), Some("Лампа"), Some("main_light"), Some("light")));
    assert_eq!(card("light.konditsioner_displei")["auto_kind"], "device");
    assert_eq!(card("light.konditsioner_displei")["excluded"], true);
    assert_eq!(card("switch.shliuz_vykliuchatel_1")["auto_kind"], "main_light");
}

#[tokio::test]
async fn corridor_light_alias_hits_only_bound_switch_and_skips_hidden() {
    let named = |id: &str, state: &str, name: &str| {
        let mut e = entity(id, state);
        e.attributes = json!({"friendly_name": name});
        e
    };
    let server = server(vec![
        named("switch.shliuz_vykliuchatel_1_2", "off", "Выключатель коридор Выключатель 1"),
        named("switch.shliuz_vykliuchatel_2_2", "off", "Выключатель коридор Выключатель 2"),
        named("switch.shliuz_vykliuchatel_3_2", "off", "Выключатель коридор Выключатель 3"),
        named("light.secret_corridor", "off", "Ночник коридор"),
        named("vacuum.mijia_5", "docked", "Mijia 5"),
    ])
    .await;
    let ha = HomeAssistant::new().unwrap();
    let cfg = json!({
        "url": server.url,
        "token": "test-token",
        "exclude_entities": ["light.secret_corridor", "switch.shliuz_vykliuchatel_2_2"],
        "aliases": [
            {"name": "свет в коридоре", "entity_id": "switch.shliuz_vykliuchatel_3_2", "area": "Коридор"}
        ]
    });

    // Алиас «свет в коридоре» должен включать ровно одну нужную клавишу, а не все 3 клавиши коридора.
    let reply = ha
        .request(json!({"op": "fast", "config": cfg, "args": "включи свет в коридоре", "room": "Зал"}))
        .await
        .unwrap();
    assert_eq!(reply["handled"], true, "{reply}");
    assert_eq!(reply["ok"], true, "{reply}");
    let touched: Vec<String> = server
        .state
        .posts
        .lock()
        .unwrap()
        .iter()
        .map(|(s, v)| format!("{s} {}", v["entity_id"].as_str().unwrap_or("")))
        .collect();
    assert_eq!(touched, ["switch/turn_on switch.shliuz_vykliuchatel_3_2"]);

    // «Весь свет» не должен трогать скрытые устройства из exclude_entities.
    server.state.posts.lock().unwrap().clear();
    let all_reply = ha
        .request(json!({"op": "fast", "config": cfg, "args": "включи весь свет", "room": "Зал"}))
        .await
        .unwrap();
    assert_eq!(all_reply["ok"], true, "{all_reply}");
    let mut touched_all: Vec<String> = server
        .state
        .posts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, v)| v["entity_id"].as_str().unwrap_or("").to_string())
        .collect();
    touched_all.sort();
    assert_eq!(
        touched_all,
        ["switch.shliuz_vykliuchatel_1_2", "switch.shliuz_vykliuchatel_3_2"]
    );
}

#[tokio::test]
async fn custom_phrase_automations_fire_via_fast_path_including_oov_and_yo() {
    let mut auto = entity("automation.custom_phrases", "on");
    auto.attributes = json!({"friendly_name": "Мои фразы", "id": "1234"});
    let server = server(vec![auto, entity("light.hall", "off")]).await;
    server.state.automations.lock().unwrap().insert(
        "1234".into(),
        json!({
            "id": "1234",
            "alias": "Мои фразы",
            "triggers": [
                {"trigger": "conversation", "command": ["подрочи хуй", "я ушёл"]}
            ],
            "actions": [{"action": "light.turn_on", "target": {"entity_id": "light.hall"}}]
        }),
    );

    let ha = HomeAssistant::new().unwrap();
    let cfg = json!({"url": server.url, "token": "test-token"});

    let r1 = ha
        .request(json!({"op": "fast", "config": cfg, "args": "Джарвис, подрочи хуй", "room": ""}))
        .await
        .unwrap();
    assert_eq!(r1["handled"], true, "{r1}");
    assert_eq!(r1["ok"], true, "{r1}");

    // «ё» при произнесении как «е» («я ушел») находит оригинальную фразу «я ушёл» для HA Assist.
    let r2 = ha
        .request(json!({"op": "fast", "config": cfg, "args": "я ушел", "room": ""}))
        .await
        .unwrap();
    assert_eq!(r2["handled"], true, "{r2}");
    assert_eq!(r2["ok"], true, "{r2}");

    let calls = server.state.conv_calls.lock().unwrap().clone();
    assert_eq!(calls, ["подрочи хуй", "я ушёл"]);
}

#[tokio::test]
async fn visual_automation_roundtrips_and_conditions_and_speaker_sound() {
    let server = server(vec![entity("binary_sensor.door", "off"), entity("person.owner", "not_home")]).await;
    let ha = HomeAssistant::new().unwrap();
    let config = json!({"url":server.url,"token":"test-token"});
    let created = ha.request(json!({"op":"save_automation","config":config,"args":{
        "name":"Дверь закрыта и никого нет",
        "all_states":true,
        "conditions":[{"entity_id":"binary_sensor.door","state":"off"},{"entity_id":"person.owner","state":"not_home"}],
        "steps":[{"sound":"notification","volume":40,"sound_target":"abcdef123456abcdef123456"}]
    }})).await.unwrap();
    let saved = server.state.automations.lock().unwrap()[created["id"].as_str().unwrap()].clone();
    assert_eq!(saved["triggers"].as_array().unwrap().len(), 2);
    assert_eq!(saved["conditions"].as_array().unwrap().len(), 2);
    assert_eq!(saved["actions"][0]["event"], "yajarvis_sound");
    assert_eq!(saved["actions"][0]["event_data"]["volume"], 40);
    let list = ha.request(json!({"op":"automations","config":config})).await.unwrap();
    assert_eq!(list[0]["editable_visual"], true);
    assert_eq!(list[0]["triggers"][0]["kind"], "all_states");
    assert_eq!(list[0]["steps"][0], json!({"kind":"sound","sound":"notification","volume":40}));
}

#[tokio::test]
async fn jarvis_rules_keep_conditions_and_actions_after_restart() {
    let mock = server(vec![entity("light.hall", "off")]).await;
    let port = mock.url.rsplit(':').next().unwrap();
    let dir = std::env::temp_dir().join(format!("yajarvis-rules-{}-{port}", std::process::id()));
    let config = json!({"url":mock.url,"token":"test-token"});
    let created = {
        let ha = HomeAssistant::with_rules_dir(dir.clone()).unwrap();
        ha.request(json!({"op":"save_automation","config":config,"args":{
            "name":"Свет в коридоре",
            "triggers":[{"phrases":["включи свет в коридоре"]}],
            "conditions":[{"entity_id":"light.hall","state":"off"}],
            "steps":[
                {"service":"light.turn_on","entity_id":"light.hall"},
                {"sound":"notification","volume":40,"use_current_volume":true,"sound_target":"abcdef123456abcdef123456"}
            ]
        }})).await.unwrap()
    };
    let restarted = HomeAssistant::with_rules_dir(dir.clone()).unwrap();
    let index = restarted.request(json!({"op":"local_phrases","config":config})).await.unwrap();
    assert_eq!(index[0]["phrases"], json!(["включи свет в коридоре"]));
    let local = restarted.request(json!({"op":"automations","config":config,"args":{"local_only":true}})).await.unwrap();
    assert_eq!(local[0]["id"], created["id"]);
    assert_eq!(local[0]["conditions"][0]["entity_id"], "light.hall");
    assert_eq!(local[0]["steps"][0]["service"], "light.turn_on");
    assert_eq!(local[0]["steps"][1]["use_current_volume"], true);

    restarted.request(json!({"op":"run_phrase","config":config,"args":"включи свет в коридоре"})).await.unwrap();
    assert_eq!(mock.state.posts.lock().unwrap().last().unwrap().0,"automation/trigger");
    restarted.request(json!({"op":"delete_automation","config":config,"args":created["id"]})).await.unwrap();
    drop(restarted);
    let restarted = HomeAssistant::with_rules_dir(dir.clone()).unwrap();
    let local = restarted.request(json!({"op":"automations","config":config,"args":{"local_only":true}})).await.unwrap();
    assert_eq!(local, json!([]));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn jarvis_phrase_runs_saved_automation_with_conditions() {
    let server = server(vec![entity("light.hall", "off")]).await;
    let ha = HomeAssistant::new().unwrap();
    let config = json!({"url":server.url,"token":"test-token"});
    ha.request(json!({"op":"save_automation","config":config,"args":{
        "name":"Свет в коридоре",
        "triggers":[{"phrases":["включи свет в коридоре"]}],
        "conditions":[{"entity_id":"light.hall","state":"off"}],
        "steps":[{"service":"light.turn_on","entity_id":"light.hall"}]
    }})).await.unwrap();
    ha.request(json!({"op":"run_phrase","config":config,"args":"включи свет в коридоре"})).await.unwrap();
    let posts = server.state.posts.lock().unwrap();
    assert_eq!(posts.last().unwrap().0,"automation/trigger");
    assert_eq!(posts.last().unwrap().1["skip_condition"],false);
    assert!(server.state.conv_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn visual_automations_list_save_edit_delete_and_protect_complex_if_blocks() {
    let mut simple = entity("automation.morning", "on");
    simple.attributes = json!({"friendly_name": "Утро", "id": "auto_morning"});
    let mut complex = entity("automation.away", "on");
    complex.attributes = json!({"friendly_name": "Сложный уход", "id": "auto_complex"});

    let mut lamp = entity("light.hall", "off");
    lamp.attributes = json!({"friendly_name": "Люстра зал"});
    let mut door = entity("binary_sensor.door", "off");
    door.attributes = json!({"friendly_name": "Входная дверь", "device_class": "door"});

    let server = server(vec![simple, complex, lamp, door]).await;
    {
        let mut autos = server.state.automations.lock().unwrap();
        autos.insert(
            "auto_morning".into(),
            json!({
                "id": "auto_morning",
                "alias": "Утро",
                "triggers": [{"trigger": "time", "at": "07:30:00"}],
                "conditions": [{"condition": "time", "weekday": ["mon", "fri"]}],
                "actions": [{"action": "light.turn_on", "target": {"entity_id": "light.hall"}, "data": {"brightness_pct": 80}}]
            }),
        );
        autos.insert(
            "auto_complex".into(),
            json!({
                "id": "auto_complex",
                "alias": "Сложный уход",
                "triggers": [{"trigger": "state", "entity_id": "binary_sensor.door", "from": "off", "to": "on"}],
                "conditions": [],
                "actions": [{
                    "if": [{"condition": "state", "entity_id": "light.hall", "state": "on"}],
                    "then": [{"action": "light.turn_off", "target": {"entity_id": "light.hall"}}]
                }]
            }),
        );
    }

    let ha = HomeAssistant::new().unwrap();
    let cfg = json!({"url": server.url, "token": "test-token", "exclude_entities": ["light.hall"]});

    // 1. Чтение списка: простая редактируема визуально, сложная с if/then защищена.
    let list = ha.request(json!({"op": "automations", "config": cfg})).await.unwrap();
    let arr = list.as_array().unwrap();
    let m = arr.iter().find(|x| x["id"] == "auto_morning").unwrap();
    let c = arr.iter().find(|x| x["id"] == "auto_complex").unwrap();
    assert_eq!(m["editable_visual"], true, "{m}");
    assert_eq!(m["triggers"][0], json!({"kind": "time", "at": "07:30"}));
    assert_eq!(m["steps"][0]["service"], "light.turn_on");
    assert_eq!(c["editable"], true);
    assert_eq!(c["editable_visual"], false, "{c}");

    // 2. Создание нового сценария «ЕСЛИ → ТО» (даже со скрытой от голоса сущностью из панели).
    let created = ha
        .request(json!({
            "op": "save_automation",
            "config": cfg,
            "args": {
                "name": "Кино дома",
                "triggers": [{"phrases": ["включи кино", "я смотрю кино"]}],
                "steps": [
                    {"service": "light.turn_on", "entity_id": "light.hall", "data": {"brightness_pct": 30}},
                    {"delay": "00:00:05"},
                    {"service": "light.turn_off", "entity_id": "light.hall"}
                ]
            }
        }))
        .await
        .unwrap();
    assert_eq!(created["ok"], true, "{created}");
    let created_id = created["id"].as_str().unwrap().to_string();
    assert!(created_id.starts_with("jarvis_"));

    // 3. Редактирование существующей автоматизации по её id с переименованием.
    let edited = ha
        .request(json!({
            "op": "save_automation",
            "config": cfg,
            "args": {
                "id": created_id,
                "name": "Кино вечер",
                "triggers": [{"phrases": ["погнали кино"]}],
                "steps": [{"service": "light.turn_off", "entity_id": "light.hall"}]
            }
        }))
        .await
        .unwrap();
    assert_eq!(edited["id"], created["id"]);
    assert_eq!(edited["name"], "Кино вечер");
    assert_eq!(
        server.state.automations.lock().unwrap()[created["id"].as_str().unwrap()]["alias"],
        "Кино вечер"
    );

    // 4. Удаление автоматизации по id.
    let deleted = ha
        .request(json!({"op": "delete_automation", "config": cfg, "args": created["id"]}))
        .await
        .unwrap();
    assert_eq!(deleted["ok"], true);
    assert_eq!(server.state.deletes.lock().unwrap().as_slice(), [created["id"].as_str().unwrap()]);
}
#[test]
fn bulk_visibility_preserves_previously_hidden_devices_and_rejects_bad_ids() {
    let mut config = Config { exclude_entities: vec!["light.hidden".into()], ..Config::default() };
    config.apply_visibility(&json!({"entity_ids": ["light.hall", "switch.desk"], "hidden": true})).unwrap();
    assert_eq!(config.exclude_entities.len(), 3);
    let before = config.clone();
    assert!(config.apply_visibility(&json!({"entity_ids": ["light.hall", "invalid"], "hidden": false})).is_err());
    assert_eq!(config, before);
    config.apply_visibility(&json!({"entity_ids": ["light.hall", "switch.desk"], "hidden": false})).unwrap();
    assert_eq!(config.exclude_entities, ["light.hidden"]);
}

#[test]
fn build_panel_control_cmd_validates_color_kelvin_and_effect() {
    let valid = build_panel_control_cmd(&json!({
        "entity_id": "light.desk",
        "action": "turn_on",
        "brightness_pct": 80,
        "rgb_color": [254.6, 127.6, 0],
        "color_temp_kelvin": 4200,
        "effect": "  Rainbow  ",
    }))
    .unwrap();
    assert_eq!(valid["brightness_pct"], 80);
    assert_eq!(valid["rgb_color"], json!([255, 128, 0]));
    assert_eq!(valid["color_temp_kelvin"], 4200);
    assert_eq!(valid["effect"], "Rainbow");

    let filtered = build_panel_control_cmd(&json!({
        "entity_id": "light.desk",
        "action": "turn_on",
        "rgb_color": [300, 0, 0],
        "color_temp_kelvin": 500,
        "effect": "   ",
    }))
    .unwrap();
    assert!(filtered.get("rgb_color").is_none());
    assert!(filtered.get("color_temp_kelvin").is_none());
    assert!(filtered.get("effect").is_none());

    assert!(build_panel_control_cmd(&json!({"entity_id": "light.desk", "action": "bad"})).is_err());
}

#[tokio::test]
async fn panel_includes_color_attributes_and_controls_color_temp() {
    let mut lamp = entity("light.strip", "on");
    lamp.attributes = json!({
        "friendly_name": "Лента",
        "brightness": 200,
        "color_mode": "rgb",
        "supported_color_modes": ["color_temp", "rgb"],
        "rgb_color": [255, 100, 40],
        "color_temp_kelvin": 3500,
        "min_color_temp_kelvin": 2200,
        "max_color_temp_kelvin": 6500,
        "effect_list": ["None", "Rainbow"],
        "effect": "None",
    });
    let srv = server(vec![lamp]).await;
    let cfg = json!({"url": srv.url, "token": "test-token"});
    let ha = HomeAssistant::new().unwrap();
    let panel = ha.request(json!({"op": "panel", "config": cfg})).await.unwrap();
    let card = &panel["entities"][0]["attributes"];
    assert_eq!(card["supported_color_modes"], json!(["color_temp", "rgb"]));
    assert_eq!(card["rgb_color"], json!([255, 100, 40]));
    assert_eq!(card["color_temp_kelvin"], 3500);
    assert_eq!(card["min_color_temp_kelvin"], 2200);
    assert_eq!(card["max_color_temp_kelvin"], 6500);
    assert_eq!(card["effect_list"], json!(["None", "Rainbow"]));
    assert_eq!(card["effect"], "None");

    ha.request(json!({
        "op": "panel_control",
        "config": cfg,
        "args": {
            "entity_id": "light.strip",
            "action": "turn_on",
            "rgb_color": [10, 132, 255],
        }
    }))
    .await
    .unwrap();
    assert_eq!(
        srv.state.posts.lock().unwrap().last().unwrap().1["rgb_color"],
        json!([10, 132, 255])
    );
}

#[tokio::test]
async fn sensor_round_override_applies_to_panel_context_and_get_state() {
    let mut temp = entity("sensor.temp", "24.2");
    temp.attributes = json!({"friendly_name": "Температура", "device_class": "temperature", "unit_of_measurement": "°C"});
    let mut raid = entity("sensor.raid", "51.6");
    raid.attributes = json!({"friendly_name": "Место на рейде", "unit_of_measurement": "%"});
    let mut scale = entity("sensor.scale", "70.5");
    scale.attributes = json!({"friendly_name": "Весы", "unit_of_measurement": "kg"});
    let mut zero = entity("sensor.zero", "-0.2");
    zero.attributes = json!({"friendly_name": "Улица", "device_class": "temperature", "unit_of_measurement": "°C"});

    let srv = server(vec![temp, raid, scale, zero]).await;
    let ha = HomeAssistant::new().unwrap();
    let base = json!({"url": srv.url, "token": "test-token"});
    let edit = |cfg: Value, args: Value| json!({"op": "device.update", "config": cfg, "args": args});

    let cfg = ha.request(edit(base.clone(), json!({"entity_id": "sensor.temp", "round": true}))).await.unwrap();
    let cfg = ha.request(edit(cfg, json!({"entity_id": "sensor.raid", "round": true}))).await.unwrap();
    let cfg = ha.request(edit(cfg, json!({"entity_id": "sensor.zero", "round": true}))).await.unwrap();
    let cfg = ha.request(edit(cfg, json!({"entity_id": "sensor.scale", "round": true}))).await.unwrap();
    assert_eq!(cfg["devices"]["sensor.temp"]["round"], true);

    let cfg = ha.request(edit(cfg, json!({"entity_id": "sensor.scale", "round": false}))).await.unwrap();
    assert!(cfg["devices"].get("sensor.scale").is_none(), "пустая правка удаляется");

    let panel = ha.request(json!({"op": "panel", "config": cfg.clone()})).await.unwrap();
    let card = |id: &str| panel["entities"].as_array().unwrap().iter().find(|c| c["entity_id"] == id).unwrap().clone();
    assert_eq!(card("sensor.temp")["round"], true);
    assert_eq!(card("sensor.temp")["state"], "24.2");
    assert_eq!(card("sensor.scale")["round"], false);

    let ctx = ha.request(json!({"op": "context", "config": cfg.clone()})).await.unwrap();
    let ctx_s = ctx.as_str().unwrap();
    assert!(ctx_s.contains("«Температура»: 24 °C"), "{ctx_s}");
    assert!(ctx_s.contains("«Место на рейде»: 52 %"), "{ctx_s}");
    assert!(ctx_s.contains("«Улица»: 0 °C"), "{ctx_s}");
    assert!(ctx_s.contains("«Весы»: 70.5 kg"), "{ctx_s}");

    let gres = ha
        .request(json!({"op": "control", "config": cfg, "args": r#"{"action":"get_state","entity_id":"sensor.temp"}"#}))
        .await
        .unwrap();
    let gs = gres.as_str().unwrap();
    assert!(gs.contains(": 24 °C"), "{gs}");
    assert!(!gs.contains("_jarvis_round"), "{gs}");
}
