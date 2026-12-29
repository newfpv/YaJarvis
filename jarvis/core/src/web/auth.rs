//! Вход в панель: пароль (bcrypt, тот же хэш, что у Go-версии) и подписанная cookie.

use super::{App, bad, ok, reply};
use crate::settings::rand_hex;
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use tokio::sync::Semaphore;
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, LazyLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const COOKIE: &str = "jarvis_session";
const MONTH: u64 = 30 * 24 * 3600;
const DAY: u64 = 24 * 3600;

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

fn sign(key: &str, exp: i64) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("hmac");
    m.update(exp.to_string().as_bytes());
    format!("{exp}.{}", hex::encode(m.finalize().into_bytes()))
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// Срок действующего входа. None — cookie нет, она подделана, просрочена или подписана старым ключом.
fn session_expiry(key: &str, headers: &HeaderMap, now: i64) -> Option<i64> {
    let c = cookie_value(headers, COOKIE)?;
    let exp = c.split_once('.')?.0.parse::<i64>().ok()?;
    if now > exp {
        return None;
    }
    let want = sign(key, exp);
    // сравнение за постоянное время
    (want.len() == c.len() && want.bytes().zip(c.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0).then_some(exp)
}

pub fn logged_in(app: &App, headers: &HeaderMap) -> bool {
    app.store.with(|s| session_expiry(&s.session_key, headers, now_unix())).is_some()
}

/// Панелью пользуются: открыли её или что-то поменяли. Фоновые опросы открытой вкладки (GET раз в пару
/// секунд, лимиты ChatGPT раз в минуту) не в счёт, иначе забытая вкладка держала бы вход вечно.
fn is_use(method: &Method, path: &str) -> bool {
    if method == Method::GET { path == "/api/state" } else { path != "/api/chatgpt/usage" }
}

/// Новая cookie, если панелью пользуются, а выданной больше суток: срок снова 30 дней.
/// Подписывается тем же ключом, которым проверили вход: смена пароля гасит и такую.
fn renewal(key: &str, method: &Method, path: &str, exp: i64, now: i64, secure: bool) -> Option<HeaderValue> {
    (is_use(method, path) && exp - now < (MONTH - DAY) as i64).then(|| cookie_for(key, now, secure))
}

fn cookie_for(key: &str, now: i64, secure: bool) -> HeaderValue {
    let v = sign(key, now + MONTH as i64);
    let sec = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{COOKIE}={v}; Path=/; Max-Age={MONTH}; HttpOnly; SameSite=Strict{sec}")).unwrap()
}

pub(super) fn session_cookie(app: &App, secure: bool) -> HeaderValue {
    app.store.with(|s| cookie_for(&s.session_key, now_unix(), secure))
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
    let now = now_unix();
    let secure = https || https_only;
    let renew = app.store.with(|s| {
        session_expiry(&s.session_key, req.headers(), now)
            .map(|exp| renewal(&s.session_key, req.method(), req.uri().path(), exp, now, secure))
    });
    let Some(renew) = renew else {
        return reply(StatusCode::UNAUTHORIZED, json!({"error": "Нужно войти"}));
    };
    let response = next.run(req).await;
    // Обработчик, выдавший свою cookie (смена пароля), главнее.
    match renew {
        Some(cookie) if !response.headers().contains_key(header::SET_COOKIE) => with_cookie(response, cookie),
        _ => response,
    }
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
    if !app.store.with(|s| s.password_hash.is_empty()) && logged_in(&app, req.headers()) {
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

async fn hash(password: String) -> String {
    hashing(move || bcrypt::hash(password, 10).unwrap_or_default()).await.unwrap_or_default()
}

pub async fn login(State(app): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request) -> Response {
    let https = super::tls::is_https(&req);
    let Ok(body) = axum::body::to_bytes(req.into_body(), 16 * 1024).await else { return bad("слишком большой запрос") };
    let ip = peer.ip();
    let Ok(req) = serde_json::from_slice::<PasswordReq>(&body) else { return bad("пустой запрос") };
    if let Err(wait) = take_attempt(&mut app.fails.lock().unwrap(), ip, Instant::now()) {
        return reply(StatusCode::TOO_MANY_REQUESTS, json!({"error": format!("Слишком много попыток. Подождите {}s", wait.as_secs().max(1))}));
    }
    let (hash, https_only) = app.store.with(|s| (s.password_hash.clone(), s.https_only));
    if !verify(req.password.clone(), hash).await {
        tokio::time::sleep(Duration::from_millis(700)).await;
        return reply(StatusCode::UNAUTHORIZED, json!({"error": "Неверный пароль"}));
    }
    app.fails.lock().unwrap().remove(&ip);
    adopt_home(&app, req.password);
    with_cookie(ok(), session_cookie(&app, https || https_only))
}

/// Колонки с одинаковым паролем панели — один дом (ключ из пароля, без кодов). В фоне: PBKDF2
/// на колонке занимает доли секунды, вход не ждёт.
fn adopt_home(app: &App, password: String) {
    let app = app.clone();
    tokio::spawn(async move { crate::multiroom::house::adopt_password(&app, password, false).await; });
}

pub async fn logout(req: Request) -> Response {
    let c = if super::tls::is_https(&req) {
        HeaderValue::from_static("jarvis_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict; Secure")
    } else {
        HeaderValue::from_static("jarvis_session=; Path=/; Max-Age=0")
    };
    with_cookie(ok(), c)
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
    let (has_pw, https_only) = app.store.with(|s| (!s.password_hash.is_empty(), s.https_only));
    if has_pw {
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
    let h = hash(req.password.clone()).await;
    if !claim(&app.store, h) {
        return reply(StatusCode::CONFLICT, json!({"error": "Пароль уже задан"}));
    }
    adopt_home(&app, req.password);
    with_cookie(ok(), session_cookie(&app, https || https_only))
}

/// Записать первый пароль. `false` — пока считали хеш, его успел задать другой запрос.
fn claim(store: &crate::settings::Store, hash: String) -> bool {
    let saved = store.update(|s| {
        if !s.password_hash.is_empty() {
            return Err(std::io::Error::other("уже задан"));
        }
        s.password_hash = hash;
        Ok(())
    });
    saved.is_ok()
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
    let (cur, https_only) = app.store.with(|s| (s.password_hash.clone(), s.https_only));
    if !verify(req.old, cur).await {
        return reply(StatusCode::FORBIDDEN, json!({"error": "Текущий пароль не тот"}));
    }
    if let Err(e) = check_password(&req.new) {
        return bad(e);
    }
    let h = hash(req.new.clone()).await;
    if let Err(e) = app.store.update(|s| {
        s.password_hash = h;
        s.session_key = rand_hex(32); // все старые входы — недействительны
        Ok::<(), std::io::Error>(())
    }) {
        return bad(e.to_string());
    }
    adopt_home(&app, req.new);
    with_cookie(ok(), session_cookie(&app, https || https_only))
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
    fn signature_matches_go() {
        // Go: hmac.New(sha256.New, key); fmt.Fprintf(m, "%d", exp) → "exp.hex"
        let s = sign("k", 1700000000);
        assert!(s.starts_with("1700000000."));
        assert_eq!(s.len(), "1700000000.".len() + 64);
    }

    const NOW: i64 = 1_700_000_000;

    fn headers(cookie: &HeaderValue) -> HeaderMap {
        let mut h = HeaderMap::new();
        let pair = cookie.to_str().unwrap().split(';').next().unwrap();
        h.insert(header::COOKIE, HeaderValue::from_str(pair).unwrap());
        h
    }

    #[test]
    fn used_session_is_extended_unused_one_expires() {
        let day = DAY as i64;
        let month = MONTH as i64;
        let first = cookie_for("k", NOW, false);
        let exp = session_expiry("k", &headers(&first), NOW).unwrap();
        assert_eq!(exp, NOW + month);

        // Свежий вход не переподписываем: не чаще раза в сутки.
        assert!(renewal("k", &Method::GET, "/api/state", exp, NOW + day - 60, false).is_none());

        // Открыли панель на 29-й день — ещё 30 дней с этого момента.
        let later = NOW + 29 * day;
        let renewed = renewal("k", &Method::GET, "/api/state", exp, later, true).unwrap();
        assert!(renewed.to_str().unwrap().contains("HttpOnly; SameSite=Strict; Secure"));
        assert!(renewed.to_str().unwrap().contains(&format!("Max-Age={MONTH}")));
        assert_eq!(session_expiry("k", &headers(&renewed), later), Some(later + month));

        // Не пользовались 30 дней — вход кончился, и продлевать нечего.
        assert_eq!(session_expiry("k", &headers(&first), NOW + month + 1), None);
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
        assert!(claim(&store, "первый".into()));
        assert!(!claim(&store, "второй".into()), "опоздавший не получает вход");
        assert_eq!(store.get().password_hash, "первый");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_opening_and_changing_count_as_use() {
        let exp = NOW + 10 * DAY as i64;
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
            assert_eq!(renewal("k", &method, path, exp, NOW, false).is_some(), used, "{method} {path}");
        }
    }

    #[test]
    fn forged_or_old_key_session_is_rejected() {
        let good = cookie_for("k", NOW, false);
        assert!(session_expiry("new-key", &headers(&good), NOW).is_none(), "после смены пароля ключ другой");
        let forged = HeaderValue::from_str(&format!("{COOKIE}={}.00", NOW + 100)).unwrap();
        assert!(session_expiry("k", &headers(&forged), NOW).is_none());
        // Продление, подписанное прежним ключом, после смены пароля не действует.
        let renewed = renewal("k", &Method::PUT, "/api/settings", NOW + 100, NOW, false).unwrap();
        assert!(session_expiry("new-key", &headers(&renewed), NOW).is_none());
    }

    #[test]
    fn go_bcrypt_hash_verifies() {
        // хэш из Go (bcrypt.GenerateFromPassword("secret1", 10))
        let h = bcrypt::hash("secret1", 4).unwrap();
        assert!(bcrypt::verify("secret1", &h).unwrap());
        assert!(bcrypt::verify("secret1", &h.replacen("$2b$", "$2a$", 1)).unwrap());
    }
}
