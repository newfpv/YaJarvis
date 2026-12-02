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
        reject: false,
        ack: Arc::new(AtomicBool::new(true)),
    };
    let app = Router::new()
        .route("/api/states", get(states))
        .route("/api/states/{id}", get(self::state))
        .route("/api/services", get(services_handler))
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
    assert_eq!(posts.last().unwrap().0, "vacuum/stop");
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
