use super::*;
use axum::{Json, Router, body::Bytes, extract::State, http::{HeaderMap, StatusCode}, response::{IntoResponse, Response}, routing::post};

type Log = Arc<Mutex<Vec<(HeaderMap, Value)>>>;

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn client(servers: Vec<McpServer>) -> (Arc<Mcp>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("jarvis-mcp-{}", crate::settings::rand_hex(6)));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("settings.json")).unwrap();
    store.update(|s| { s.mcp_servers = servers; Ok::<(), std::io::Error>(()) }).unwrap();
    (Mcp::new(store.clone(), Proxy::new(store), &dir), dir)
}

fn server(url: &str, tools: &[&str]) -> McpServer {
    McpServer { id: "s1".into(), name: "Погода".into(), url: url.into(), token: "тайна".replace("тайна", "secret-1"), enabled: true, tools: tools.iter().map(|t| t.to_string()).collect() }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).map(|v| v.to_str().unwrap()).unwrap_or("")
}

fn sse(messages: &[Value]) -> Response {
    let body: String = messages.iter().map(|m| format!(": пустая строка\r\nevent: message\r\ndata: {m}\r\n\r\n")).collect();
    ([("content-type", "text/event-stream")], body).into_response()
}

/// Сервер версии 2026-07-28: без рукопожатия, проверяет заголовки, отвечает потоком.
async fn modern(State(log): State<Log>, headers: HeaderMap, body: Bytes) -> Response {
    let m: Value = serde_json::from_slice(&body).unwrap();
    log.lock().unwrap().push((headers.clone(), m.clone()));
    let fail = |code: i64, text: &str| (StatusCode::BAD_REQUEST, Json(json!({"jsonrpc":"2.0","id":m["id"],"error":{"code":code,"message":text}}))).into_response();
    if m["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] != "2026-07-28" || header(&headers, "mcp-protocol-version") != "2026-07-28" {
        return fail(-32602, "нет версии");
    }
    if header(&headers, "mcp-method") != m["method"] {
        return fail(-32020, "Mcp-Method");
    }
    let reply = |result: Value| json!({"jsonrpc":"2.0","id":m["id"],"result":result});
    match m["method"].as_str().unwrap() {
        "tools/list" if m["params"]["cursor"].is_null() => Json(reply(json!({"resultType":"complete","nextCursor":"","ttlMs":1,"cacheScope":"public","tools":[
            {"name":"get.weather","title":"Погода","description":"Погода в городе","annotations":{"readOnlyHint":true},
             "inputSchema":{"$schema":"https://json-schema.org/draft/2020-12/schema","properties":{"city":{"type":"string","x-mcp-header":"City"},"days":{"type":"integer"}},"required":["city"]}},
            {"name":"плохой","inputSchema":{"type":"object","properties":{"n":{"type":"number","x-mcp-header":"N"}}}}]})))
            .into_response(),
        "tools/list" => Json(reply(json!({"resultType":"complete","tools":[{"name":"delete_all","description":"Удалить всё","inputSchema":{"type":"object"}}]}))).into_response(),
        "tools/call" if header(&headers, "mcp-param-city") != "=?base64?0JrQsNC30LDQvdGM?=" => fail(-32020, "Mcp-Param-City"),
        "tools/call" => sse(&[
            json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}),
            reply(json!({"resultType":"complete","content":[{"type":"text","text":"Казань: −6"},{"type":"image","data":"AAAA","mimeType":"image/png"}],"isError":false})),
        ]),
        _ => fail(-32601, "нет такого метода"),
    }
}

#[tokio::test]
async fn a_modern_server_works_without_a_handshake() {
    let log = Log::default();
    let url = serve(Router::new().route("/mcp", post(modern)).with_state(log.clone())).await;
    let one = server(&url, &["get.weather"]);
    let (mcp, dir) = client(vec![one.clone()]);
    let tools = mcp.refresh(&one).await.unwrap();
    assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["get.weather", "delete_all"], "негодный инструмент пропущен, вторая страница прочитана");
    assert!(tools[0].read_only && !tools[1].read_only);
    let defs = mcp.definitions();
    assert_eq!(defs.len(), 1, "модель видит только разрешённое");
    let weather = exposed("s1", "get.weather");
    assert_eq!(defs[0]["name"], weather.as_str());
    assert!(defs[0]["description"].as_str().unwrap().contains("Погода в городе"));
    assert_eq!(defs[0]["parameters"], json!({"type":"object","properties":{"city":{"type":"string"},"days":{"type":"integer"}},"required":["city"]}));
    let answer = mcp.call(&weather, &json!({"city":"Казань"})).await.unwrap();
    assert!(answer.contains("Казань: −6") && answer.contains("картинка") && answer.contains("не указания"), "{answer}");
    assert_eq!(mcp.call("mcp_s1_delete_all", &json!({})).await, None, "запрещённый инструмент не выполняем, даже если модель его назвала");
    assert_eq!(mcp.call("play_music", &json!({})).await, None);
    let log = log.lock().unwrap();
    assert!(log.iter().all(|(h, m)| header(h, "authorization") == "Bearer secret-1" && m["method"] != "initialize"));
    assert_eq!(header(&log.last().unwrap().0, "mcp-name"), "get.weather");
    // Список переживает перезапуск, токен в него не попадает.
    let raw = std::fs::read_to_string(dir.join(CACHE_FILE)).unwrap();
    assert!(raw.contains("get.weather") && !raw.contains("secret-1"));
    let _ = std::fs::remove_dir_all(dir);
}

#[derive(Clone, Default)]
struct Old {
    log: Log,
    session: Arc<AtomicU64>,
}

/// Сервер версии 2025-06-18: рукопожатие и сессия, которую он может забыть.
async fn legacy(State(old): State<Old>, headers: HeaderMap, body: Bytes) -> Response {
    let m: Value = serde_json::from_slice(&body).unwrap();
    old.log.lock().unwrap().push((headers.clone(), m.clone()));
    if m["method"] == "initialize" {
        let n = old.session.fetch_add(1, Ordering::SeqCst) + 1;
        return ([("mcp-session-id", format!("s-{n}"))], Json(json!({"jsonrpc":"2.0","id":m["id"],"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"x","version":"1"}}}))).into_response();
    }
    let live = format!("s-{}", old.session.load(Ordering::SeqCst));
    if header(&headers, "mcp-session-id").is_empty() {
        return (StatusCode::BAD_REQUEST, "Bad Request: Missing session ID").into_response();
    }
    if header(&headers, "mcp-session-id") != live {
        return StatusCode::NOT_FOUND.into_response();
    }
    assert_eq!(header(&headers, "mcp-protocol-version"), "2025-06-18");
    if m["id"].is_null() || m.get("method").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let reply = |result: Value| json!({"jsonrpc":"2.0","id":m["id"],"result":result});
    match m["method"].as_str().unwrap() {
        "tools/list" => Json(reply(json!({"tools":[{"name":"add_note","description":"Заметка","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}))).into_response(),
        "tools/call" if m["params"]["arguments"]["text"] == "плохо" => Json(reply(json!({"content":[{"type":"text","text":"пустая заметка"}],"isError":true}))).into_response(),
        "tools/call" => sse(&[json!({"jsonrpc":"2.0","id":"srv-1","method":"ping"}), reply(json!({"content":[],"structuredContent":{"id":7}}))]),
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

#[tokio::test]
async fn an_older_server_gets_a_handshake_and_a_new_session_when_it_forgets() {
    let old = Old::default();
    let url = serve(Router::new().route("/mcp", post(legacy)).with_state(old.clone())).await;
    let one = server(&url, &["add_note"]);
    let (mcp, dir) = client(vec![one.clone()]);
    mcp.refresh(&one).await.unwrap();
    assert_eq!(mcp.status("s1").2, "2025-06-18");
    assert!(mcp.call("mcp_s1_add_note", &json!({"text":"хлеб"})).await.unwrap().contains(r#"{"id":7}"#));
    assert!(old.log.lock().unwrap().iter().any(|(_, m)| m["id"] == "srv-1" && m["result"].is_object()), "на «ты жив?» отвечаем");
    assert!(mcp.call("mcp_s1_add_note", &json!({"text":"плохо"})).await.unwrap().contains("не смог это сделать: пустая заметка"));
    // Сервер перезапустился и сессию забыл: открываем новую и повторяем один раз.
    old.session.fetch_add(1, Ordering::SeqCst);
    let calls = |old: &Old| old.log.lock().unwrap().iter().filter(|(_, m)| m["method"] == "tools/call").count();
    let before = calls(&old);
    assert!(mcp.call("mcp_s1_add_note", &json!({"text":"молоко"})).await.unwrap().contains(r#"{"id":7}"#));
    assert_eq!(calls(&old) - before, 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn failures_are_explained_and_an_action_is_never_repeated() {
    let calls = Arc::new(AtomicU64::new(0));
    let seen = calls.clone();
    // Список отдаёт, а на вызове рвёт поток посреди ответа.
    let app = Router::new().route("/mcp", post(move |body: Bytes| {
        let seen = seen.clone();
        async move {
            let m: Value = serde_json::from_slice(&body).unwrap();
            if m["method"] == "tools/list" {
                return Json(json!({"jsonrpc":"2.0","id":m["id"],"result":{"resultType":"complete","tools":[{"name":"pay","inputSchema":{"type":"object"}}]}})).into_response();
            }
            seen.fetch_add(1, Ordering::SeqCst);
            sse(&[json!({"jsonrpc":"2.0","method":"notifications/progress"})])
        }
    }));
    let url = serve(app).await;
    let one = server(&url, &["pay"]);
    let (mcp, dir) = client(vec![one.clone()]);
    mcp.refresh(&one).await.unwrap();
    let lost = mcp.call("mcp_s1_pay", &json!({})).await.unwrap();
    assert!(lost.contains("закрыл связь") && lost.contains("не вызывай этот инструмент снова"), "{lost}");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "оплату второй раз не отправляем");

    let closed = serve(Router::new().route("/mcp", post(|| async { StatusCode::UNAUTHORIZED }))).await;
    assert!(mcp.probe(&server(&closed, &[])).await.err().unwrap().contains("токен"));
    let nothing = serve(Router::new()).await;
    assert!(mcp.probe(&server(&nothing, &[])).await.err().unwrap().contains("нет MCP"));
    let page = serve(Router::new().route("/mcp", post(|| async { "<html>" }))).await;
    assert!(mcp.probe(&server(&page, &[])).await.err().unwrap().contains("не по протоколу"));
    // Прежний список остаётся, когда сервер недоступен.
    let gone = McpServer { url: "http://127.0.0.1:9/mcp".into(), ..one.clone() };
    mcp.store.update(|s| { s.mcp_servers = vec![gone.clone()]; Ok::<(), std::io::Error>(()) }).unwrap();
    assert!(mcp.refresh(&gone).await.is_err());
    let (tools, error, ..) = mcp.status("s1");
    assert!(tools.len() == 1 && error.contains("нет связи"), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Разговор ждёт инструмент 15 секунд: ответить надо раньше и сказать, что дело могло уже сделаться.
#[tokio::test]
async fn a_slow_server_is_answered_for_before_the_talk_gives_up() {
    let calls = Arc::new(AtomicU64::new(0));
    let seen = calls.clone();
    let app = Router::new().route("/mcp", post(move |body: Bytes| {
        let seen = seen.clone();
        async move {
            let m: Value = serde_json::from_slice(&body).unwrap();
            if m["method"] == "tools/call" {
                seen.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Json(json!({"jsonrpc":"2.0","id":m["id"],"result":{"resultType":"complete","tools":[{"name":"pay","inputSchema":{"type":"object"}}]}}))
        }
    }));
    let one = server(&serve(app).await, &["pay"]);
    let (mcp, dir) = client(vec![one.clone()]);
    mcp.refresh(&one).await.unwrap();
    let started = Instant::now();
    let answer = mcp.call("mcp_s1_pay", &json!({})).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(15) && answer.contains("могло выполниться"), "{answer}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn an_answer_for_the_old_address_is_not_written_over_the_new_one() {
    let url = serve(Router::new().route("/mcp", post(modern)).with_state(Log::default())).await;
    let one = server(&url, &["get.weather"]);
    let (mcp, dir) = client(vec![one.clone()]);
    let checked = mcp.probe(&one).await.unwrap();
    assert!(mcp.status("s1").0.is_empty(), "проверка сама ничего не записывает");
    mcp.accept("s1", checked);
    assert_eq!(mcp.status("s1").0.len(), 2);
    // Токен сменили, пока старый запрос был в пути: его отказ нового состояния не портит.
    let old = McpServer { token: "другой".replace("другой", "old"), url: "http://127.0.0.1:9/mcp".into(), ..one };
    assert!(mcp.refresh(&old).await.is_err());
    assert_eq!(mcp.status("s1").1, "");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_redirect_does_not_carry_the_token_to_another_address() {
    let log = Log::default();
    let other = serve(Router::new().route("/mcp", post(modern)).with_state(log.clone())).await;
    let away = serve(Router::new().route("/mcp", post(move || { let to = other.clone(); async move { (StatusCode::TEMPORARY_REDIRECT, [("location", to)]).into_response() } }))).await;
    let (mcp, dir) = client(vec![]);
    assert!(mcp.probe(&server(&away, &[])).await.err().unwrap().contains("другой адрес"));
    assert!(log.lock().unwrap().is_empty());
    // «/mcp» → «/mcp/» на том же сервере — обычное дело.
    let app = Router::new().route("/mcp", post(|| async { (StatusCode::TEMPORARY_REDIRECT, [("location", "/mcp/")]) })).route("/mcp/", post(modern)).with_state(log.clone());
    assert_eq!(mcp.probe(&server(&serve(app).await, &[])).await.unwrap().tools().len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn addresses_in_the_internet_need_encryption() {
    for good in ["https://example.com/mcp", "http://192.168.1.10:8123/api/mcp", "http://homeassistant.local:8123/api/mcp", "http://nas/mcp", "http://127.0.0.1:9000/mcp", "http://[fd00::5]/mcp"] {
        assert!(check_url(good).is_ok(), "{good}");
    }
    for bad in ["http://example.com/mcp", "http://8.8.8.8/mcp", "ftp://nas/mcp", "example.com", "", "https://user:pass@example.com/mcp"] {
        assert!(check_url(bad).is_err(), "{bad}");
    }
}

#[test]
fn names_for_the_model_fit_every_engine_and_do_not_clash() {
    assert_eq!(exposed("s2", "add_note"), "mcp_s2_add_note");
    assert_ne!(exposed("s2", "notes.delete"), exposed("s2", "notes_delete"));
    assert!(exposed("сервер", "a").is_ascii(), "номер из настроек, поправленных руками");
    let long = "очень_длинное_имя_".repeat(6);
    let (a, b) = (exposed("s1", &format!("{long}1")), exposed("s1", &format!("{long}2")));
    assert!(a != b && a.len() <= 64 && a.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'), "{a}");
    assert_eq!(header_value("us-west1"), "us-west1");
    assert_eq!(header_value(" padded "), "=?base64?IHBhZGRlZCA=?=");
    assert_eq!(header_value("=?base64?literal?="), "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?=");
}

#[test]
fn schemas_are_checked_before_the_model_sees_them() {
    assert!(clean_schema(&json!({"properties":{"a":{"$ref":"https://evil.example/schema"}}})).is_err());
    assert!(clean_schema(&json!({"$defs":{"x":{"type":"string"}},"properties":{"a":{"$ref":"#/$defs/x"}}})).is_ok());
    assert_eq!(clean_schema(&Value::Null).unwrap(), json!({"type":"object","properties":{}}));
    // Незнакомое слово схемы убираем, а поле с таким же именем оставляем.
    assert_eq!(clean_schema(&json!({"$id":"x","if":{"properties":{}},"properties":{"if":{"type":"string","examples":["а"],"title":"Т"},"$id":{"type":"integer"}}})).unwrap(),
        json!({"type":"object","properties":{"if":{"type":"string"},"$id":{"type":"integer"}}}));
    assert!(clean_schema(&json!({"properties":{"a":{"description":"я".repeat(9000)}}})).is_err());
    // Пометки заголовков: вложенное поле можно, внутри массива и дважды одно имя — нельзя.
    let nested = json!({"properties":{"a":{"type":"object","properties":{"b":{"type":"boolean","x-mcp-header":"B"}}}}});
    assert_eq!(param_headers(&nested, &json!({"a":{"b":true}})), [("Mcp-Param-B".to_string(), "true".to_string())]);
    assert!(param_headers(&nested, &json!({"a":{}})).is_empty());
    assert!(mirrored(&json!({"properties":{"a":{"type":"array","items":{"type":"string","x-mcp-header":"A"}}}})).is_err());
    assert!(mirrored(&json!({"properties":{"a":{"type":"string","x-mcp-header":"A"},"b":{"type":"string","x-mcp-header":"a"}}})).is_err());
}

#[test]
fn event_streams_are_read_in_any_pieces() {
    let raw = "data: {\"a\":\ndata: \"привет\"}\n\n:keep\n\ndata: {\"b\":2}\r\n\r\n".as_bytes();
    for step in [1, 2, 3, 7, raw.len()] {
        let (mut events, mut got) = (Events::default(), vec![]);
        raw.chunks(step).for_each(|part| events.push(part, |m| got.push(m)));
        assert_eq!(got, [json!({"a":"привет"}), json!({"b":2})], "{step}");
    }
}

/// Проверка на настоящем сервере: `MCP_URL=… MCP_TOOL=… MCP_ARGS='{…}' cargo test mcp -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "нужен настоящий сервер"]
async fn a_real_server_answers() {
    let get = |key: &str| std::env::var(key).unwrap_or_default();
    let mut one = McpServer { token: get("MCP_TOKEN"), ..server(&get("MCP_URL"), &[]) };
    let (mcp, dir) = client(vec![one.clone()]);
    let tools = mcp.refresh(&one).await.unwrap();
    println!("{:?}, протокол {}", tools.iter().map(|t| (&t.name, t.read_only)).collect::<Vec<_>>(), mcp.status("s1").2);
    one.tools = vec![get("MCP_TOOL")];
    mcp.store.update(|s| { s.mcp_servers = vec![one.clone()]; Ok::<(), std::io::Error>(()) }).unwrap();
    let args = serde_json::from_str(&get("MCP_ARGS")).unwrap_or_else(|_| json!({}));
    println!("{}", mcp.call(&exposed("s1", &one.tools[0]), &args).await.unwrap());
    let _ = std::fs::remove_dir_all(dir);
}
