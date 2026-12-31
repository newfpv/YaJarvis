//! Локальный HTTPS на том же порту панели (определение TLS по первому байту ClientHello 0x16).
//! Самоподписанный ECDSA P-256 сертификат создаётся один раз и хранится в data_dir
//! (panel-tls.crt 0644 + panel-tls.key 0600), чтобы владелец мог сверить SHA-256 отпечаток.

use super::{App, bad, reply};
use crate::settings::rand_hex;
use axum::{
    Router,
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, RwLock},
    task::{Context, Poll},
    time::Duration,
};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

const CERT_FILE: &str = "panel-tls.crt";
const KEY_FILE: &str = "panel-tls.key";
const CERT_VALID_DAYS: i64 = 790;

#[derive(Clone, Copy, Debug)]
pub struct IsHttps(pub bool);

pub fn is_https(req: &Request) -> bool {
    req.extensions().get::<IsHttps>().is_some_and(|v| v.0)
}

#[derive(Clone)]
struct CertBundle {
    acceptor: TlsAcceptor,
    cert_pem: String,
    fingerprint: String,
    valid_until: String,
    sans: Vec<String>,
}

pub struct TlsState {
    data_dir: PathBuf,
    bundle: RwLock<CertBundle>,
}

impl TlsState {
    pub fn load_or_create(data_dir: &Path, domain: &str) -> Self {
        let cert_path = data_dir.join(CERT_FILE);
        let key_path = data_dir.join(KEY_FILE);
        let loaded = load_bundle(&cert_path, &key_path, domain);
        let bundle = match loaded {
            Ok(b) => b,
            Err(err) => {
                if cert_path.exists() || key_path.exists() {
                    log::warn!("https: не удалось загрузить сертификат ({err}), создаю новый");
                }
                create_and_save(data_dir, domain).unwrap_or_else(|e| {
                    log::warn!("https: не удалось сохранить сертификат на диск ({e}), использую временный в памяти");
                    generate_bundle(domain).expect("генерация TLS-сертификата")
                })
            }
        };
        Self {
            data_dir: data_dir.to_path_buf(),
            bundle: RwLock::new(bundle),
        }
    }

    pub fn acceptor(&self) -> TlsAcceptor {
        self.bundle.read().unwrap().acceptor.clone()
    }

    pub fn info(&self, settings: &crate::settings::Settings, active_https: bool) -> Value {
        let b = self.bundle.read().unwrap();
        json!({
            "available": true,
            "active": active_https,
            "only": settings.https_only,
            "fingerprint": b.fingerprint,
            "valid_until": b.valid_until,
            "sans": b.sans,
        })
    }

    pub fn cert_pem(&self) -> String {
        self.bundle.read().unwrap().cert_pem.clone()
    }

    pub fn rotate(&self, domain: &str) -> Result<(), String> {
        let next = create_and_save(&self.data_dir, domain)?;
        *self.bundle.write().unwrap() = next;
        Ok(())
    }

    #[cfg(test)]
    pub fn fingerprint(&self) -> String {
        self.bundle.read().unwrap().fingerprint.clone()
    }
}

fn sha256_colon(der: &[u8]) -> String {
    Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn cert_sans(domain: &str) -> Vec<String> {
    let mut sans = vec!["localhost".to_string(), "127.0.0.1".to_string()];
    let push_uniq = |list: &mut Vec<String>, item: String| {
        if !item.is_empty() && !list.iter().any(|s| s.eq_ignore_ascii_case(&item)) {
            list.push(item);
        }
    };
    push_uniq(&mut sans, domain.trim().trim_end_matches('.').to_ascii_lowercase());
    push_uniq(&mut sans, "yajarvis.local".to_string());
    if let Some(ip) = crate::mdns::current_lan_ipv4() {
        push_uniq(&mut sans, ip.to_string());
    }
    sans
}

fn validity_window() -> ((i32, u8, u8), (i32, u8, u8)) {
    let now = jiff::Timestamp::now();
    let tz = jiff::tz::TimeZone::UTC;
    let z = now.to_zoned(tz.clone());
    // На колонке до синхронизации часов бывает 1970 год: ставим безопасное окно.
    if z.year() < 2025 {
        return ((2026, 1, 1), (2028, 2, 28));
    }
    let start = (now - jiff::SignedDuration::from_secs(24 * 3600)).to_zoned(tz.clone());
    let end = (now + jiff::SignedDuration::from_secs(CERT_VALID_DAYS * 24 * 3600)).to_zoned(tz);
    (
        (i32::from(start.year()), start.month() as u8, start.day() as u8),
        (i32::from(end.year()), end.month() as u8, end.day() as u8),
    )
}

fn build_acceptor(cert_der: CertificateDer<'static>, key_der: PrivateKeyDer<'static>) -> Result<TlsAcceptor, String> {
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_no_client_auth()
    .with_single_cert(vec![cert_der], key_der)
    .map_err(|e| e.to_string())?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

fn generate_bundle(domain: &str) -> Result<CertBundle, String> {
    let sans = cert_sans(domain);
    let mut params = rcgen::CertificateParams::new(sans.clone()).map_err(|e| e.to_string())?;
    params.distinguished_name.push(rcgen::DnType::CommonName, format!("YaJarvis ({domain})"));
    let ((sy, sm, sd), (ey, em, ed)) = validity_window();
    params.not_before = rcgen::date_time_ymd(sy, sm, sd);
    params.not_after = rcgen::date_time_ymd(ey, em, ed);
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|e| e.to_string())?;
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    let cert_der = cert.der().clone().into_owned();
    let fingerprint = sha256_colon(cert_der.as_ref());
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let acceptor = build_acceptor(cert_der, key_der)?;
    Ok(CertBundle {
        acceptor,
        cert_pem: cert.pem(),
        fingerprint,
        valid_until: format!("{ey:04}-{em:02}-{ed:02}"),
        sans,
    })
}

fn decode_pem_block(pem: &str, label: &str) -> Result<Vec<u8>, String> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin).ok_or_else(|| format!("нет блока {label}"))? + begin.len();
    let rest = &pem[start..];
    let stop = rest.find(&end).ok_or_else(|| format!("не закрыт блок {label}"))?;
    let compact: String = rest[..stop].chars().filter(|c| !c.is_ascii_whitespace()).collect();
    B64.decode(compact).map_err(|e| format!("некорректный base64 {label}: {e}"))
}

fn write_bundle(data_dir: &Path, b: &CertBundle, key_pem: &str) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    crate::settings::write_atomic(&data_dir.join(KEY_FILE), key_pem.as_bytes(), 0o600)
        .map_err(|e| e.to_string())?;
    crate::settings::write_atomic(&data_dir.join(CERT_FILE), b.cert_pem.as_bytes(), 0o644)
        .map_err(|e| e.to_string())?;
    // Метаданные для отображения даты/SAN без парсера ASN.1 при перезагрузке.
    let meta = json!({"valid_until": b.valid_until, "sans": b.sans}).to_string();
    let _ = crate::settings::write_atomic(&data_dir.join("panel-tls.json"), meta.as_bytes(), 0o644);
    Ok(())
}

fn create_and_save(data_dir: &Path, domain: &str) -> Result<CertBundle, String> {
    let sans = cert_sans(domain);
    let mut params = rcgen::CertificateParams::new(sans.clone()).map_err(|e| e.to_string())?;
    params.distinguished_name.push(rcgen::DnType::CommonName, format!("YaJarvis ({domain})"));
    let ((sy, sm, sd), (ey, em, ed)) = validity_window();
    params.not_before = rcgen::date_time_ymd(sy, sm, sd);
    params.not_after = rcgen::date_time_ymd(ey, em, ed);
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|e| e.to_string())?;
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    let cert_der = cert.der().clone().into_owned();
    let fingerprint = sha256_colon(cert_der.as_ref());
    let key_pem = key.serialize_pem();
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let acceptor = build_acceptor(cert_der, key_der)?;
    let bundle = CertBundle {
        acceptor,
        cert_pem: cert.pem(),
        fingerprint,
        valid_until: format!("{ey:04}-{em:02}-{ed:02}"),
        sans,
    };
    write_bundle(data_dir, &bundle, &key_pem)?;
    Ok(bundle)
}

fn load_bundle(cert_path: &Path, key_path: &Path, domain: &str) -> Result<CertBundle, String> {
    let cert_pem = std::fs::read_to_string(cert_path).map_err(|e| e.to_string())?;
    let key_pem = std::fs::read_to_string(key_path).map_err(|e| e.to_string())?;
    let cert_bytes = decode_pem_block(&cert_pem, "CERTIFICATE")?;
    let key_bytes = decode_pem_block(&key_pem, "PRIVATE KEY")?;
    let fingerprint = sha256_colon(&cert_bytes);
    let cert_der = CertificateDer::from(cert_bytes);
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_bytes));
    let acceptor = build_acceptor(cert_der, key_der)?;
    let meta: Value = cert_path
        .with_file_name("panel-tls.json")
        .pipe_read()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let valid_until = meta["valid_until"].as_str().unwrap_or("").to_string();
    let sans = meta["sans"]
        .as_array()
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_else(|| cert_sans(domain));
    Ok(CertBundle {
        acceptor,
        cert_pem,
        fingerprint,
        valid_until,
        sans,
    })
}

trait PipeRead {
    fn pipe_read(&self) -> Option<String>;
}

impl PipeRead for Path {
    fn pipe_read(&self) -> Option<String> {
        std::fs::read_to_string(self).ok()
    }
}

pub fn safe_https_location(headers: &HeaderMap, path_and_query: &str) -> Option<HeaderValue> {
    let host = headers.get(header::HOST)?.to_str().ok()?.trim();
    if host.is_empty()
        || host.len() > 260
        || host.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'/' || b == b'\\' || b == b'@')
    {
        return None;
    }
    let path = if path_and_query.starts_with('/')
        && !path_and_query.starts_with("//")
        && !path_and_query.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        path_and_query
    } else {
        "/"
    };
    HeaderValue::from_str(&format!("https://{host}{path}")).ok()
}

#[derive(Deserialize)]
pub struct HttpsModeReq {
    only: bool,
}

pub async fn set_mode(State(app): State<App>, req: Request) -> Response {
    let active_https = is_https(&req);
    let Ok(body) = axum::body::to_bytes(req.into_body(), 4096).await else {
        return bad("слишком большой запрос");
    };
    let Ok(input) = serde_json::from_slice::<HttpsModeReq>(&body) else {
        return bad("ожидался JSON {\"only\": true|false}");
    };
    if input.only && !active_https {
        return bad("Сначала откройте панель по https:// и подтвердите сертификат, чтобы не потерять доступ");
    }
    let rotate_session = input.only;
    if let Err(e) = app.store.update(|s| {
        s.https_only = input.only;
        if rotate_session {
            s.session_key = rand_hex(32);
        }
        Ok::<(), std::io::Error>(())
    }) {
        return bad(e.to_string());
    }
    let s = app.store.get();
    let body = json!({"ok": true, "https": app.tls.info(&s, active_https)});
    if rotate_session {
        return super::auth::after_settings_saved(
            &app, s.password_hash, true, body, "Режим только HTTPS включён. Войдите в панель заново.",
        ).await;
    }
    reply(StatusCode::OK, body)
}

pub async fn rotate(State(app): State<App>, req: Request) -> Response {
    let active_https = is_https(&req);
    let domain = app.mdns.active_domain();
    if let Err(e) = app.tls.rotate(&domain) {
        return bad(format!("Не удалось перевыпустить сертификат: {e}"));
    }
    log::info!("https: сертификат панели перевыпущен");
    reply(StatusCode::OK, json!({"ok": true, "https": app.tls.info(&app.store.get(), active_https)}))
}

pub async fn cert(State(app): State<App>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/x-pem-file"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"yajarvis-panel.crt\""),
            (header::CACHE_CONTROL, "no-store"),
        ],
        app.tls.cert_pem(),
    )
        .into_response()
}

struct TokioIo<T>(T);

impl<T: tokio::io::AsyncRead + Unpin> hyper::rt::Read for TokioIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<std::io::Result<()>> {
        let n = unsafe {
            let mut tbuf = tokio::io::ReadBuf::uninit(buf.as_mut());
            match tokio::io::AsyncRead::poll_read(Pin::new(&mut self.0), cx, &mut tbuf) {
                Poll::Ready(Ok(())) => tbuf.filled().len(),
                other => return other,
            }
        };
        unsafe { buf.advance(n) };
        Poll::Ready(Ok(()))
    }
}

impl<T: tokio::io::AsyncWrite + Unpin> hyper::rt::Write for TokioIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write(Pin::new(&mut self.0), cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_flush(Pin::new(&mut self.0), cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_shutdown(Pin::new(&mut self.0), cx)
    }

    fn is_write_vectored(&self) -> bool {
        tokio::io::AsyncWrite::is_write_vectored(&self.0)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write_vectored(Pin::new(&mut self.0), cx, bufs)
    }
}

fn make_service(
    router: Router,
    peer: SocketAddr,
    https: bool,
) -> impl hyper::service::Service<
    hyper::Request<hyper::body::Incoming>,
    Response = Response,
    Error = std::convert::Infallible,
    Future = impl std::future::Future<Output = Result<Response, std::convert::Infallible>> + Send,
> {
    hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
        let mut r = router.clone();
        async move {
            let mut req: Request = req.map(Body::new);
            req.extensions_mut().insert(ConnectInfo(peer));
            req.extensions_mut().insert(IsHttps(https));
            let resp = tower::ServiceExt::oneshot(&mut r, req).await;
            Ok::<Response, std::convert::Infallible>(resp.unwrap_or_else(|e| match e {}))
        }
    })
}

pub async fn serve_dual(listener: TcpListener, router: Router, tls: Arc<TlsState>) -> std::io::Result<()> {
    loop {
        let (tcp, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(e) => {
                log::debug!("веб: accept error: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let router = router.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            let mut first = [0u8; 1];
            let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(10), tcp.peek(&mut first)).await else {
                return;
            };
            if n == 0 {
                return;
            }
            if first[0] == 0x16 {
                let acceptor = tls.acceptor();
                let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await else {
                    return;
                };
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo(stream), make_service(router, peer, true))
                    .await;
            } else {
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo(tcp), make_service(router, peer, false))
                    .await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn cert_persists_across_reload_and_rotates_cleanly() {
        let dir = std::env::temp_dir().join(format!("jarvis-tls-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let state = TlsState::load_or_create(&dir, "yajarvis.local");
        let fp1 = state.fingerprint();
        assert_eq!(fp1.split(':').count(), 32);
        let reloaded = TlsState::load_or_create(&dir, "yajarvis.local");
        assert_eq!(reloaded.fingerprint(), fp1, "после перезапуска сертификат должен сохраниться");
        state.rotate("yajarvis.local").unwrap();
        let fp2 = state.fingerprint();
        assert_ne!(fp2, fp1, "после перевыпуска отпечаток должен измениться");
        let reloaded2 = TlsState::load_or_create(&dir, "yajarvis.local");
        assert_eq!(reloaded2.fingerprint(), fp2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn safe_https_location_rejects_bad_host() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "192.168.1.50:8080".parse().unwrap());
        assert_eq!(
            safe_https_location(&h, "/security?tab=1").unwrap().to_str().unwrap(),
            "https://192.168.1.50:8080/security?tab=1"
        );
        h.insert(header::HOST, "evil@host".parse().unwrap());
        assert!(safe_https_location(&h, "/").is_none());
    }

    #[derive(Debug)]
    struct CaptureCert(Arc<RwLock<Option<Vec<u8>>>>);
    impl rustls::client::danger::ServerCertVerifier for CaptureCert {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &rustls::pki_types::ServerName<'_>,
            _: &[u8],
            _: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            *self.0.write().unwrap() = Some(end_entity.as_ref().to_vec());
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
        }
    }

    async fn raw_http(port: u16, req: &str) -> String {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(req.as_bytes()).await.unwrap();
        let mut buf = String::new();
        s.read_to_string(&mut buf).await.unwrap();
        buf
    }

    async fn raw_https(port: u16, req: &str) -> (String, Vec<u8>) {
        let seen = Arc::new(RwLock::new(None));
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(CaptureCert(seen.clone())))
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let sn = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut s = connector.connect(sn, tcp).await.unwrap();
        s.write_all(req.as_bytes()).await.unwrap();
        let mut buf = String::new();
        s.read_to_string(&mut buf).await.unwrap();
        let cert = seen.read().unwrap().clone().unwrap();
        (buf, cert)
    }

    #[tokio::test]
    async fn dual_server_enforces_https_only_secure_cookie_and_live_cert_rotation() {
        let dir = std::env::temp_dir().join(format!("jarvis-tls-srv-{}", rand_hex(6)));
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let plugins = crate::plugins::Host::new(dir.clone(), crate::plugins::Hooks::default());
        let proxy = crate::vpn::Proxy::new(store.clone());
        let mic = crate::audio::Mic::new(dir.join("mic.sock"), Box::new(|| 0));
        let player = crate::audio::Player::new(std::path::Path::new(""), Box::new(|| 40), Box::new(|| 1.0));
        let leds = crate::led::Leds::new(Box::new(crate::settings::default_led));
        let journal = Arc::new(crate::journal::Journal::default());
        let tools = Arc::new(crate::tools::Tools::new(plugins.clone(), store.clone()));
        let (listener, _) = crate::wake::Listener::new(&dir, &store, false);
        let music = Arc::new(crate::music::Music::default());
        let timers = crate::timers::Timers::open(dir.join("timers.json"));
        let bio = Arc::new(crate::bio::BioStore::open(&dir));
        let raw_mic = crate::audio::RawMicBuf::new(16000 * 3);
        let engine = crate::engine::Engine::new(
            tokio::runtime::Handle::current(),
            store.clone(),
            plugins.clone(),
            proxy.clone(),
            mic,
            player,
            leds,
            journal,
            tools,
            listener,
            dir.clone(),
            music,
            timers.clone(),
            bio.clone(),
            raw_mic,
        );
        let app = super::super::Web::new(store.clone(), plugins, proxy, dir.clone(), engine, timers, bio);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_dual(listener, super::super::router(app.clone()), app.tls.clone()));

        let body = r#"{"password":"secret-password"}"#;
        let setup_req = format!(
            "POST /api/setup HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Jarvis: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (resp, der1) = raw_https(port, &setup_req).await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        assert!(resp.contains("; Secure"), "HTTPS cookie must be Secure: {resp}");
        let read_cookie = |response: &str| {
            response.lines()
                .find_map(|line| line.strip_prefix("set-cookie: ").or_else(|| line.strip_prefix("Set-Cookie: ")))
                .unwrap().split(';').next().unwrap().to_owned()
        };
        let cookie = read_cookie(&resp);
        assert!(cookie.starts_with("jarvis_session_s="));
        assert_eq!(sha256_colon(&der1), app.tls.fingerprint());

        let state = |cookie: &str| format!(
            "GET /api/state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
        );
        let wrong_transport = raw_http(port, &state(&cookie)).await;
        assert!(wrong_transport.starts_with("HTTP/1.1 401"), "HTTPS session used over HTTP: {wrong_transport}");

        let login_req = setup_req.replace("/api/setup", "/api/login");
        let plain_login = raw_http(port, &login_req).await;
        assert!(plain_login.starts_with("HTTP/1.1 200 OK"), "{plain_login}");
        let plain = read_cookie(&plain_login);
        assert!(plain.starts_with("jarvis_session="));
        let with_cookies = login_req.replace("X-Jarvis: 1\r\n", &format!("X-Jarvis: 1\r\nCookie: {plain}; {cookie}\r\n"));
        let (secure_login, _) = raw_https(port, &with_cookies).await;
        assert!(secure_login.starts_with("HTTP/1.1 200 OK"), "{secure_login}");
        let secure = read_cookie(&secure_login);
        assert_ne!(secure, cookie);
        let (stale, _) = raw_https(port, &state(&cookie)).await;
        assert!(stale.starts_with("HTTP/1.1 401"), "TLS login must rotate its previous session.");
        let independent = raw_http(port, &state(&plain)).await;
        assert!(independent.starts_with("HTTP/1.1 200 OK"), "HTTP session must stay active.");

        let enable_body = r#"{"only":true}"#;
        let enable = |cookie: &str| format!(
            "PUT /api/security/https HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Jarvis: 1\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{enable_body}",
            enable_body.len()
        );
        let enable_http = raw_http(port, &enable(&plain)).await;
        assert!(enable_http.starts_with("HTTP/1.1 400"), "cannot enable https_only over HTTP: {enable_http}");

        let logout = raw_http(port, &format!(
            "POST /api/logout HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Jarvis: 1\r\nCookie: {plain}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )).await;
        assert!(logout.starts_with("HTTP/1.1 200 OK"), "{logout}");
        let stale_plain = raw_http(port, &state(&plain)).await;
        assert!(stale_plain.starts_with("HTTP/1.1 401"), "HTTP logout must revoke the HTTP session.");

        let (enable_https, _) = raw_https(port, &enable(&secure)).await;
        assert!(enable_https.starts_with("HTTP/1.1 200 OK"), "{enable_https}");
        assert!(enable_https.contains("; Secure"));
        let new_cookie = read_cookie(&enable_https);

        // Plain HTTP page redirects 308, API returns 426, /healthz still responds 200.
        let redir = raw_http(port, &format!("GET /security HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")).await;
        assert!(redir.starts_with("HTTP/1.1 308"), "{redir}");
        assert!(redir.contains(&format!("https://127.0.0.1:{port}/security")), "{redir}");
        let blocked = raw_http(port, &format!("GET /api/state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {new_cookie}\r\nConnection: close\r\n\r\n")).await;
        assert!(blocked.starts_with("HTTP/1.1 426"), "{blocked}");
        let hz = raw_http(port, &format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")).await;
        assert!(hz.starts_with("HTTP/1.1 200 OK"), "{hz}");

        // Enabling HTTPS-only revokes the prior login; the new session can rotate the certificate.
        let (old_state, _) = raw_https(port, &state(&secure)).await;
        assert!(old_state.starts_with("HTTP/1.1 401"), "old session must be rotated: {old_state}");
        let (rot, _) = raw_https(port, &format!("POST /api/security/https/rotate HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Jarvis: 1\r\nCookie: {new_cookie}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")).await;
        assert!(rot.starts_with("HTTP/1.1 200 OK"), "{rot}");
        let (_, der2) = raw_https(port, &format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")).await;
        assert_ne!(der1, der2, "next TLS handshake must serve the rotated certificate");
        assert_eq!(sha256_colon(&der2), app.tls.fingerprint());

        server.abort();
        let _ = std::fs::remove_dir_all(dir);
    }
}
