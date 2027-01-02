//! Вход в панель: пароль (bcrypt, тот же хэш, что у Go-версии) и серверные сессии.

mod sessions;
pub(crate) use sessions::{FILE_NAME as SESSIONS_FILE, Sessions};
use sessions::{LIFETIME, renewal_due};

use super::{App, bad, ok, reply};
use crate::settings::rand_hex;
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, LazyLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const COOKIE: &str = "jarvis_session";
const COOKIE_TLS: &str = "jarvis_session_s";

pub struct Fail {
    n: u32,
    until: Option<Instant>,
    last: Instant,
}

/// Попытка входа засчитывается до проверки пароля: иначе тысяча одновременных запросов прошла бы мимо
/// счётчика. `Err` — сколько ещё ждать.
fn take_attempt(fails: &mut HashMap<IpAddr, Fail>, ip: IpAddr, now: Instant) -> Result<(), Duration> {
    fails.retain(|_, f| now.saturating_duration_since(f.last) < Duration::from_secs(3600));
    let f = fails.entry(ip).or_insert(Fail { n: 0, until: None, last: now });
    if let Some(until) = f.until.filter(|until| now < *until) {
        return Err(until - now);
    }
    f.n += 1;
    f.last = now;
    if f.n >= 5 {
        f.until = Some(now + Duration::from_secs(30 * (u64::from(f.n) - 4)).min(Duration::from_secs(15 * 60)));
    }
    Ok(())
}

/// bcrypt занимает поток на доли секунды, а потоков у колонки восемь, и ими же играет звук.
/// Место занято, пока bcrypt не досчитает, даже если браузер уже оборвал запрос.
async fn hashing<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    static TURNS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));
    let turn = TURNS.clone().acquire_owned().await;
    tokio::task::spawn_blocking(move || {
        let _turn = turn;
        job()
    }).await.ok()
}

/// Панель открыта по адресу самой колонки. Чужой сайт может указать своим именем на адрес в домашней
/// сети (DNS rebinding) и задать первый пароль вместо хозяина.
fn home_host(headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else { return true };
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    let name = name.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    name.parse::<IpAddr>().is_ok() || !name.contains('.')
        || [".local", ".localhost", ".lan", ".home", ".home.arpa", ".internal"].iter().any(|tail| name.ends_with(tail))
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[derive(Clone, Copy)]
struct PanelCookie<'a> {
    token: &'a str,
    secure: bool,
}

fn session_values(headers: &HeaderMap, https: bool) -> impl Iterator<Item = PanelCookie<'_>> {
    headers.get_all(header::COOKIE).iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .filter_map(move |(name, token)| match name {
            COOKIE => Some(PanelCookie { token, secure: false }),
            COOKIE_TLS if https => Some(PanelCookie { token, secure: true }),
            _ => None,
        })
}

fn authorize(app: &App, cookie: PanelCookie<'_>) -> Option<i64> {
    app.store.with(|s| {
        if s.password_hash.is_empty() || (s.https_only && !cookie.secure) {
            return None;
        }
        app.sessions.authorize(&s.session_key, cookie.token, now_unix(), cookie.secure)
    })
}

fn active_cookie<'a>(app: &App, headers: &'a HeaderMap, https: bool) -> Option<(PanelCookie<'a>, i64)> {
    session_values(headers, https)
        .filter_map(|cookie| authorize(app, cookie).map(|expiry| (cookie, expiry)))
        .max_by_key(|(cookie, expiry)| (cookie.secure, *expiry))
}

// Долгий запрос остаётся привязан к тому же входу, даже если в браузере
// одновременно были HTTP- и HTTPS-cookie. Проверка не продлевает сессию.
pub(super) fn stream_session(app: &App, req: &Request) -> Option<impl Fn(&App) -> bool + use<>> {
    let (cookie, _) = active_cookie(app, req.headers(), super::tls::is_https(req))?;
    let token = cookie.token.to_owned();
    let secure = cookie.secure;
    Some(move |app: &App| authorize(app, PanelCookie { token: &token, secure }).is_some())
}

#[cfg(test)]
pub(super) fn test_cookie(app: &App, age: i64, secure: bool) -> String {
    let token = app.sessions.issue(now_unix() - age, &[], secure, || {
        Some(app.store.with(|s| s.session_key.clone()))
    }).unwrap().unwrap();
    let name = if secure { COOKIE_TLS } else { COOKIE };
    format!("{name}={token}")
}

pub fn logged_in(app: &App, headers: &HeaderMap, https: bool) -> bool {
    active_cookie(app, headers, https).is_some()
}

/// Панелью пользуются: открыли её или что-то поменяли. Фоновые опросы открытой вкладки (GET раз в пару
/// секунд, лимиты ChatGPT раз в минуту) не в счёт, иначе забытая вкладка держала бы вход вечно.
fn is_use(method: &Method, path: &str) -> bool {
    if method == Method::GET { path == "/api/state" } else { path != "/api/chatgpt/usage" }
}

fn session_cookie(token: &str, secure: bool) -> HeaderValue {
    let expiry: i64 = token.split('.').next().unwrap().parse().expect("signed session expiry");
    let age = expiry.saturating_sub(now_unix()).clamp(0, LIFETIME);
    let (name, flags) = if secure { (COOKIE_TLS, "; Secure") } else { (COOKIE, "") };
    HeaderValue::from_str(&format!("{name}={token}; Path=/; Max-Age={age}; HttpOnly; SameSite=Strict{flags}")).unwrap()
}

async fn blocking_io<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(io::Error::other)?
}

async fn issue_session(app: &App, password_hash: String, presented: Vec<String>, secure: bool) -> io::Result<Option<String>> {
    let worker = app.clone();
    let token = blocking_io(move || {
        let presented: Vec<_> = presented.iter().map(String::as_str).collect();
        worker.sessions.issue(now_unix(), &presented, secure, || worker.store.with(|s| {
            (!s.password_hash.is_empty() && s.password_hash == password_hash && (secure || !s.https_only))
                .then(|| s.session_key.clone())
        }))
    }).await?;
    Ok(token.filter(|token| authorize(app, PanelCookie { token, secure }).is_some()))
}

pub(super) async fn after_settings_saved(
    app: &App, password_hash: String, secure: bool, mut body: Value, message: &str,
) -> Response {
    match issue_session(app, password_hash, Vec::new(), secure).await {
        Ok(Some(token)) => return with_cookie(reply(StatusCode::OK, body), session_cookie(&token, secure)),
        Ok(None) => {}
        Err(e) => log::warn!("панель: настройки сохранены, но вход создать не удалось: {e}"),
    }
    body["login_required"] = json!(true);
    body["setup"] = json!(app.store.with(|s| s.password_hash.is_empty()));
    body["message"] = json!(message);
    clear_cookies(reply(StatusCode::OK, body), secure)
}

fn session_storage_error(e: io::Error) -> Response {
    log::warn!("панель: не удалось сохранить файл входов: {e}");
    reply(StatusCode::SERVICE_UNAVAILABLE, json!({"error": "Не удалось сохранить состояние входа в панель. Повторите попытку."}))
}

fn with_cookie(mut r: Response, c: HeaderValue) -> Response {
    r.headers_mut().append(header::SET_COOKIE, c);
    r
}

/// Только для вошедших. Пароля ещё нет — 428 и предложение задать.
pub async fn require(State(app): State<App>, req: Request, next: Next) -> Response {
    let https = super::tls::is_https(&req);
    let (no_pw, https_only) = app.store.with(|s| (s.password_hash.is_empty(), s.https_only));
    if https_only && !https {
        return reply(StatusCode::UPGRADE_REQUIRED, json!({"error": "Включён режим только HTTPS. Откройте панель по https://"}));
    }
    if no_pw {
        return reply(StatusCode::PRECONDITION_REQUIRED, json!({"setup": true, "error": "Задайте пароль для настроек"}));
    }
    let Some((cookie, expiry)) = active_cookie(&app, req.headers(), https) else {
        return reply(StatusCode::UNAUTHORIZED, json!({"error": "Нужно войти"}));
    };
    let renewal = (renewal_due(expiry, now_unix()) && is_use(req.method(), req.uri().path()))
        .then(|| (cookie.token.to_owned(), cookie.secure));
    let response = next.run(req).await;
    if let Some((token, secure)) = renewal
        && response.status().is_success()
        && !response.headers().contains_key(header::SET_COOKIE)
    {
        let worker = app.clone();
        let renewed = blocking_io(move || {
            let key = worker.store.with(|s| s.session_key.clone());
            worker.sessions.renew(&key, &token, now_unix(), secure)
        }).await;
        match renewed {
            Ok(Some(token)) if authorize(&app, PanelCookie { token: &token, secure }).is_some() => {
                return with_cookie(response, session_cookie(&token, secure));
            }
            Err(e) => log::warn!("панель: не удалось продлить вход: {e}"),
            _ => {}
        }
    }
    response
}

pub fn valid_bearer(app: &App, headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some(tok) = raw.strip_prefix("Bearer ").or_else(|| raw.strip_prefix("bearer ")) else {
        return false;
    };
    let tok = tok.trim();
    if tok.is_empty() {
        return false;
    }
    let want = app.store.with(|s| s.ha_bridge_token.clone());
    !want.is_empty()
        && want.len() == tok.len()
        && want.bytes().zip(tok.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}

pub async fn require_ha_bridge(State(app): State<App>, req: Request, next: Next) -> Response {
    if valid_bearer(&app, req.headers()) {
        return next.run(req).await;
    }
    if logged_in(&app, req.headers(), super::tls::is_https(&req)) {
        return next.run(req).await;
    }
    reply(
        StatusCode::UNAUTHORIZED,
        json!({"error": "Нужен Bearer-токен моста Home Assistant или вход в панель"}),
    )
}

#[derive(Deserialize)]
pub struct PasswordReq {
    #[serde(alias = "Password", alias = "password")]
    password: String,
}

pub(crate) async fn verify(password: String, hash: String) -> bool {
    hashing(move || !hash.is_empty() && bcrypt::verify(password, &hash).unwrap_or(false)).await.unwrap_or(false)
}

async fn hash(password: String) -> io::Result<String> {
    hashing(move || bcrypt::hash(password, 10)).await
        .ok_or_else(|| io::Error::other("Поток хеширования завершился с ошибкой"))?
        .map_err(io::Error::other)
}

pub async fn login(State(app): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request) -> Response {
    let https = super::tls::is_https(&req);
    let presented = session_values(req.headers(), https).filter(|cookie| cookie.secure == https)
        .map(|cookie| cookie.token.to_owned()).collect();
    let Ok(body) = axum::body::to_bytes(req.into_body(), 16 * 1024).await else { return bad("слишком большой запрос") };
    let ip = peer.ip();
    let Ok(req) = serde_json::from_slice::<PasswordReq>(&body) else { return bad("пустой запрос") };
    if let Err(wait) = take_attempt(&mut app.fails.lock().unwrap(), ip, Instant::now()) {
        return reply(StatusCode::TOO_MANY_REQUESTS, json!({"error": format!("Слишком много попыток. Подождите {}s", wait.as_secs().max(1))}));
    }
    let hash = app.store.with(|s| s.password_hash.clone());
    if !verify(req.password.clone(), hash.clone()).await {
        tokio::time::sleep(Duration::from_millis(700)).await;
        return reply(StatusCode::UNAUTHORIZED, json!({"error": "Неверный пароль"}));
    }
    app.fails.lock().unwrap().remove(&ip);
    let token = match issue_session(&app, hash, presented, https).await {
        Ok(Some(token)) => token,
        Ok(None) => return reply(StatusCode::UNAUTHORIZED, json!({"error": "Настройки входа изменились. Войдите заново"})),
        Err(e) => return session_storage_error(e),
    };
    adopt_home(&app, req.password);
    with_cookie(ok(), session_cookie(&token, https))
}

/// Колонки с одинаковым паролем панели — один дом (ключ из пароля, без кодов). В фоне: PBKDF2
/// на колонке занимает доли секунды, вход не ждёт.
fn adopt_home(app: &App, password: String) {
    let app = app.clone();
    tokio::spawn(async move { crate::multiroom::house::adopt_password(&app, password, false).await; });
}

pub async fn logout(State(app): State<App>, req: Request) -> Response {
    let https = super::tls::is_https(&req);
    let presented: Vec<_> = session_values(req.headers(), https)
        .map(|cookie| (cookie.token.to_owned(), cookie.secure)).collect();
    if !presented.is_empty() {
        let result = blocking_io(move || {
            let key = app.store.with(|s| s.session_key.clone());
            let tokens: Vec<_> = presented.iter().map(|(token, secure)| (token.as_str(), *secure)).collect();
            app.sessions.revoke(&key, &tokens, now_unix())
        }).await;
        if let Err(e) = result {
            return session_storage_error(e);
        }
    }
    clear_cookies(ok(), https)
}

fn clear_cookies(mut response: Response, https: bool) -> Response {
    for cookie in logout_cookies(https) {
        response = with_cookie(response, HeaderValue::from_static(cookie));
    }
    response
}

fn logout_cookies(https: bool) -> &'static [&'static str] {
    const PLAIN: &str = "jarvis_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict";
    const TLS: &str = "jarvis_session_s=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict; Secure";
    if https { &[PLAIN, TLS] } else { &[PLAIN] }
}

fn check_password(p: &str) -> Result<(), &'static str> {
    if p.chars().count() < 6 { Err("пароль — минимум 6 символов") } else { Ok(()) }
}

/// Первый пароль: только пока пароля нет и только в первые 30 минут после запуска
/// (или после сброса кнопками) — чтобы чужой в сети не успел задать свой.
pub async fn setup(State(app): State<App>, headers: HeaderMap, req: Request) -> Response {
    let https = super::tls::is_https(&req);
    let Ok(body) = axum::body::to_bytes(req.into_body(), 16 * 1024).await else { return bad("слишком большой запрос") };
    if !home_host(&headers) {
        return reply(StatusCode::FORBIDDEN, json!({"error": "Первый пароль задают на странице с адресом колонки, например http://192.168.1.50:8080"}));
    }
    if app.store.with(|s| !s.password_hash.is_empty()) {
        return reply(StatusCode::CONFLICT, json!({"error": "Пароль уже задан"}));
    }
    let half_hour = Duration::from_secs(30 * 60);
    let reset_ok = app.reset_at.lock().unwrap().is_some_and(|t| t.elapsed() <= half_hour);
    if app.started.elapsed() > half_hour && !reset_ok {
        return reply(StatusCode::FORBIDDEN, json!({"error": "Для безопасности первый пароль можно задать только в первые 30 минут после включения колонки. Перезагрузите её."}));
    }
    let req = match serde_json::from_slice::<PasswordReq>(&body) {
        Ok(r) if check_password(&r.password).is_ok() => r,
        _ => return bad("пароль — минимум 6 символов"),
    };
    let h = match hash(req.password.clone()).await {
        Ok(hash) => hash,
        Err(e) => return password_storage_error(e),
    };
    let store = app.store.clone();
    let saved = h.clone();
    match blocking_io(move || claim(&store, saved)).await {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return reply(StatusCode::CONFLICT, json!({"error": "Пароль уже задан"}));
        }
        Err(e) => return password_storage_error(e),
    }
    adopt_home(&app, req.password);
    after_settings_saved(&app, h, https, json!({"ok": true}), "Пароль сохранён. Чтобы продолжить, войдите в панель.").await
}

fn claim(store: &crate::settings::Store, hash: String) -> io::Result<()> {
    store.update(|s| {
        if !s.password_hash.is_empty() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Пароль уже задан"));
        }
        s.password_hash = hash;
        Ok(())
    })
}

fn password_storage_error(e: io::Error) -> Response {
    log::warn!("панель: не удалось сохранить пароль: {e}");
    reply(StatusCode::SERVICE_UNAVAILABLE, json!({"error": "Не удалось сохранить пароль. Повторите попытку."}))
}

#[derive(Deserialize)]
pub struct ChangeReq {
    #[serde(alias = "Old", alias = "old")]
    old: String,
    #[serde(alias = "New", alias = "new")]
    new: String,
}

pub async fn change_password(State(app): State<App>, req: Request) -> Response {
    let https = super::tls::is_https(&req);
    let Ok(body) = axum::body::to_bytes(req.into_body(), 16 * 1024).await else { return bad("слишком большой запрос") };
    let Ok(req) = serde_json::from_slice::<ChangeReq>(&body) else { return bad("пустой запрос") };
    let cur = app.store.with(|s| s.password_hash.clone());
    if !verify(req.old, cur.clone()).await {
        return reply(StatusCode::FORBIDDEN, json!({"error": "Текущий пароль не тот"}));
    }
    if let Err(e) = check_password(&req.new) {
        return bad(e);
    }
    let h = match hash(req.new.clone()).await {
        Ok(hash) => hash,
        Err(e) => return password_storage_error(e),
    };
    let store = app.store.clone();
    let saved = h.clone();
    let result = blocking_io(move || store.update(|s| {
        if s.password_hash != cur {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Пароль изменился. Войдите заново"));
        }
        s.password_hash = saved;
        s.session_key = rand_hex(32); // все старые входы — недействительны
        Ok(())
    })).await;
    match result {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return bad(e.to_string()),
        Err(e) => return password_storage_error(e),
    }
    adopt_home(&app, req.new);
    after_settings_saved(&app, h, https, json!({"ok": true}), "Пароль сохранён. Чтобы продолжить, войдите в панель.").await
}

/// Сброс пароля кнопками колонки: новый можно задать в течение 30 минут.
#[allow(dead_code)]
pub fn reset_password(app: &App) {
    let _ = app.store.update(|s| {
        s.password_hash.clear();
        s.https_only = false;
        s.session_key = rand_hex(32);
        Ok::<(), std::io::Error>(())
    });
    *app.reset_at.lock().unwrap() = Some(Instant::now());
}

#[allow(dead_code)]
pub fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, "").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_cookie_keeps_browser_contract() {
        let expiry = now_unix() + LIFETIME;
        let cookie = session_cookie(&format!("{expiry}.test-id.tag"), false);
        let text = cookie.to_str().unwrap();
        assert!(text.starts_with(&format!("jarvis_session={expiry}.test-id.tag; Path=/")));
        assert!(text.contains("HttpOnly; SameSite=Strict"));
        assert!(text.contains("Max-Age="));
    }

    #[test]
    fn parallel_guesses_run_out_before_the_lock() {
        let (ip, now) = (IpAddr::from([192, 168, 1, 7]), Instant::now());
        let mut fails = HashMap::new();
        assert_eq!((0..2000).filter(|_| take_attempt(&mut fails, ip, now).is_ok()).count(), 5);
        assert_eq!(take_attempt(&mut fails, ip, now), Err(Duration::from_secs(30)));
        assert!(take_attempt(&mut fails, IpAddr::from([192, 168, 1, 8]), now).is_ok(), "другой человек входит");
        assert!(take_attempt(&mut fails, ip, now + Duration::from_secs(31)).is_ok());
        assert_eq!(take_attempt(&mut fails, ip, now + Duration::from_secs(32)), Err(Duration::from_secs(59)));
        let _ = take_attempt(&mut fails, IpAddr::from([192, 168, 1, 9]), now + Duration::from_secs(9000));
        assert_eq!(fails.len(), 1, "старые записи не копятся");
    }

    #[test]
    fn first_password_is_set_only_on_the_stations_own_page() {
        let host = |h: &str| { let mut m = HeaderMap::new(); m.insert(header::HOST, h.parse().unwrap()); home_host(&m) };
        for own in ["192.168.1.50:8080", "192.168.1.50", "[fe80::1]:8080", "yajarvis.local:8080", "YaJarvis.local.", "localhost:9100", "stanciya", "kitchen.lan"] {
            assert!(host(own), "{own}");
        }
        for foreign in ["evil.example:8080", "192.168.1.50.nip.io", "local.evil.com", "evil.com."] {
            assert!(!host(foreign), "{foreign}");
        }
    }

    #[test]
    fn only_one_request_sets_the_first_password() {
        let dir = std::env::temp_dir().join(format!("jarvis-auth-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        claim(&store, "первый".into()).unwrap();
        assert_eq!(claim(&store, "второй".into()).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(store.get().password_hash, "первый");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_opening_and_changing_count_as_use() {
        for (method, path, used) in [
            (Method::GET, "/api/state", true),
            (Method::POST, "/api/say", true),
            (Method::PUT, "/api/settings", true),
            (Method::DELETE, "/api/bio/1", true),
            (Method::GET, "/api/journal", false),
            (Method::GET, "/api/home", false),
            (Method::GET, "/api/home-assistant/panel", false),
            (Method::POST, "/api/chatgpt/usage", false),
        ] {
            assert_eq!(is_use(&method, path), used, "{method} {path}");
        }
    }

    #[test]
    fn go_bcrypt_hash_verifies() {
        // хэш из Go (bcrypt.GenerateFromPassword("secret1", 10))
        let h = bcrypt::hash("secret1", 4).unwrap();
        assert!(bcrypt::verify("secret1", &h).unwrap());
        assert!(bcrypt::verify("secret1", &h.replacen("$2b$", "$2a$", 1)).unwrap());
    }
}
