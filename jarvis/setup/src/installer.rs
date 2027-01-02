use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use jarvis_station::backup::{
    BackupManifest, DATA_PREFIX, MANIFEST_NAME, MAX_SINGLE_FILE, MAX_UNPACKED, MAX_ZIP,
    RESTORE_PLUGINS_FILE, pending_rust_plugins, validate_manifest, verify_and_prepare_file,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, ErrorKind, Read, Seek},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

mod adb;
mod discovery;
mod fetch;

include!(concat!(env!("OUT_DIR"), "/ui_files.rs"));

const REPO: &str = match option_env!("JARVIS_REPO") {
    Some(s) => s,
    None => "newfpv/YaJarvis",
};
/// Организация автора: оттуда берём пакет, если основной репозиторий пропал. Форкам она не запасная.
const MAIN_REPO: &str = "newfpv/YaJarvis";
const SPARE_REPO: &str = "YaJarvis/YaJarvis";
const VERSION: &str = match option_env!("JARVIS_VERSION") {
    Some(s) => s,
    None => "dev",
};
const STAGE: &str = "/tmp/jarvis-setup-stage";
const AUTOSTART_MANUAL: &str = "jarvis-autostart-manual";
const TAP_CHANGED: &str = "jarvis-tap-changed";
const MAX_PAYLOAD: usize = 40 << 20;
const INSTALL_RESERVE_KIB: u64 = 1024;
const DEFAULT_ADB_PORT: u16 = 5555;
const DEFAULT_SSH_PORT: u16 = 2222;
const ANDROID_STAGE: &str = "/data/local/tmp/jarvis-setup-stage";
const ANDROID_ROOT_DIR: &str = "/data/local/jarvis";
const ANDROID_REV5_DIR: &str = "/data/local/tmp/yj-rev5";
const ANDROID_PAYLOAD: &str = "station-android-arm64.zip";
const KNOWN_MAX_VQE_SHA256: &str =
    "f9b71b6ff3ef47a75a659ccedda0c215be821846779cf7052220e2e29c9cd2e3";
const ANDROID_REQUIRED: &[&str] = &[
    "jarvisd",
    "wake.bin",
    "oww.bin",
    "wake_oww.bin",
    "aaudio-sink",
    "mini1-pcm",
    "dns-stub",
    "libyandexvqe.so",
    "max-mic.sh",
    "start-max.sh",
    "stop-max.sh",
    "vqe-bridge",
    "max-rev5.sh",
];
const ANDROID_OPTIONAL: &[&str] = &["spotcmd", "android-pcm", "alice_mute.so", "ring_guard.so", "vqe_tap.so", "jarvisd.sh"];
const PANEL_PORTS: &[u16] = &[8080, 8088, 8081, 8090];
const STOP_OLD_JARVIS_SH: &str = r#"if [ -x "$d/jarvisd.sh" ]; then
    pids=""
    for pf in /tmp/jarvisd/loop.pid /tmp/jarvisd/jarvisd.pid /tmp/jarvisd/vqe.pid; do
        if [ -r "$pf" ]; then
            p=$(cat "$pf" 2>/dev/null || true)
            if [ -n "$p" ] && kill -0 "$p" 2>/dev/null; then
                pids="$pids $p"
            fi
        fi
    done
    "$d/jarvisd.sh" stop || true
    if [ -n "$pids" ]; then
        i=0
        while [ "$i" -lt 5 ]; do
            alive=0
            for p in $pids; do
                if kill -0 "$p" 2>/dev/null; then
                    alive=1
                    break
                fi
            done
            if [ "$alive" = 0 ]; then
                break
            fi
            sleep 1
            i=$((i + 1))
        done
        killed=0
        for p in $pids; do
            if kill -0 "$p" 2>/dev/null; then
                kill -9 "$p" 2>/dev/null || true
                killed=1
            fi
        done
        if [ "$killed" = 1 ]; then
            sleep 1
        fi
    fi
fi
rm -f /tmp/jarvisd/port /tmp/jarvisd/rust.ready"#;
const INVALID_ADB_ADDRESS: &str =
    "Укажите IPv4-адрес колонки. Порт от 1 до 65535 можно добавить через двоеточие, например 192.168.1.50:5556 (или ssh://root@192.168.1.50:2222)";
const MODELS: [&str; 3] = ["wake.bin", "oww.bin", "wake_oww.bin"];
const REQUIRED: &[&str] = &[
    "jarvisd",
    "jarvis-supervisor",
    "jarvisd.sh",
    "S98jarvisd",
    "wake.bin",
    "oww.bin",
    "wake_oww.bin",
    "vqe_tap-armhf.so",
    "vqe_tap-arm64.so",
];
type App = Arc<Setup>;

#[derive(Clone)]
struct StagedBackup {
    id: String,
    manifest: BackupManifest,
    files: Vec<(String, Vec<u8>)>,
}

struct Setup {
    token: String,
    address: SocketAddr,
    skip_panel_check: bool,
    job: Mutex<Job>,
    staged_backup: Mutex<Option<StagedBackup>>,
    adb: tokio::sync::OnceCell<PathBuf>,
    scanning: tokio::sync::Mutex<()>,
}

#[derive(Default, Serialize)]
struct Job {
    lines: Vec<String>,
    done: bool,
    error: String,
    warning: String,
    url: String,
    panel_check_skipped: bool,
    reboot_needed: bool,
    reboot_reason: String,
    reboot_state: String,
    adb_address: String,
    #[serde(skip)]
    busy: bool,
    #[serde(skip)]
    boot_id: String,
    #[serde(skip)]
    reboot_conn: Option<ConnTarget>,
    #[serde(skip)]
    reboot_su: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Transport {
    Adb,
    Ssh {
        user: String,
        key_path: String,
        password: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConnTarget {
    addr: SocketAddrV4,
    transport: Transport,
}

impl ConnTarget {
    fn adb(addr: SocketAddrV4) -> Self {
        Self { addr, transport: Transport::Adb }
    }

    fn is_ssh(&self) -> bool {
        matches!(self.transport, Transport::Ssh { .. })
    }

    fn needs_ssh_port(&self, input: &str) -> bool {
        self.is_ssh() && self.addr.ip().is_private()
            && input.trim().trim_start_matches("ssh://").trim_end_matches('/')
                .rsplit('@').next().is_some_and(|host| !host.contains(':'))
    }

    async fn resolve_check_port(mut self, input: &str) -> Self {
        // Выбираем порт до первого входа. Мастер сохранит его вместе с проверенным адресом.
        if self.needs_ssh_port(input)
            && let Some(port) = android_ssh_port(*self.addr.ip()).await
        {
            self.addr.set_port(port);
        }
        self
    }

    fn transport_name(&self) -> &'static str {
        if self.is_ssh() { "ssh" } else { "adb" }
    }

    fn display(&self) -> String {
        match &self.transport {
            Transport::Adb => self.addr.to_string(),
            Transport::Ssh { user, .. } => format!("ssh://{user}@{}", self.addr),
        }
    }
}

#[derive(Default, Serialize)]
struct Speaker {
    ip: String,
    adb_address: String,
    transport: String,
    ssh_port: Option<u16>,
    model: String,
    arch: String,
    userland: String,
    installed: String,
    root: bool,
    android: bool,
    android_sdk: Option<u32>,
    android_release: String,
    android_mode: String,
    android_mic_ready: bool,
    notes: Vec<String>,
    free_mb: u64,
    staging_mb: u64,
    ram_mb: u64,
    need_mb: Option<u64>,
    space_ok: Option<bool>,
    problems: Vec<String>,
    #[serde(skip)]
    storage: Storage,
    #[serde(skip)]
    mini1_pcm: bool,
    #[serde(skip)]
    su_bin: Option<String>,
    #[serde(skip)]
    has_aaudio: bool,
    #[serde(skip)]
    has_maind: bool,
}

#[derive(Default)]
struct Storage {
    flash_kib: u64,
    previous_kib: u64,
    temp_kib: u64,
    present_models: [bool; MODELS.len()],
}

struct Footprint {
    flash_kib: u64,
    temp_kib: u64,
}

impl Footprint {
    fn from_files(files: &BTreeMap<&str, u64>, userland: &str, present_models: &[bool; MODELS.len()], mini1_pcm: bool) -> Self {
        let tap = format!("vqe_tap-{userland}.so");
        let vqe = format!("jarvis-vqe-{userland}");
        let bio = format!("jarvis-bio-{userland}");
        let mut result = Self { flash_kib: INSTALL_RESERVE_KIB, temp_kib: INSTALL_RESERVE_KIB };
        for (&name, &bytes) in files {
            if name == "mini1-pcm" && !mini1_pcm && userland != "android-arm64" {
                continue;
            }
            if matches!(name, "jarvis-vqe-armhf" | "jarvis-vqe-arm64") && name != vqe {
                continue;
            }
            if matches!(name, "jarvis-bio-armhf" | "jarvis-bio-arm64") && name != bio {
                continue;
            }
            let kib = bytes.div_ceil(4096) * 4;
            result.temp_kib += kib;
            let kept = MODELS.iter().position(|model| *model == name).is_some_and(|i| present_models[i]);
            let unused_tap = matches!(name, "vqe_tap-armhf.so" | "vqe_tap-arm64.so") && name != tap;
            if !unused_tap && !kept {
                result.flash_kib += kib;
            }
        }
        result
    }
}

impl Speaker {
    fn check_space(&mut self, files: &BTreeMap<&str, u64>) -> Result<(), String> {
        if self.mini1_pcm && !files.contains_key("mini1-pcm") {
            return Err("Для этой Мини 1 нужен пакет с проигрывателем mini1-pcm".into());
        }
        let mut needed = Footprint::from_files(files, &self.userland, &self.storage.present_models, self.mini1_pcm);
        if self.android_mode == "max-rev5" {
            // Отдельная исполняемая копия ядра с настройками DNS в каталоге превью.
            needed.flash_kib += files.get("jarvisd").copied().unwrap_or(0).div_ceil(4096) * 4;
        }
        self.need_mb = Some(needed.flash_kib.div_ceil(1024));
        let flash_ok = self.storage.flash_kib + self.storage.previous_kib >= needed.flash_kib;
        let temp_ok = self.storage.temp_kib >= needed.temp_kib;
        self.space_ok = Some(flash_ok && temp_ok);
        if !flash_ok {
            let need_mb = needed.flash_kib.div_ceil(1024);
            if self.android_mode == "station1-root" {
                return Err(format!(
                    "На колонке нужно {need_mb} МиБ для этого пакета. Если /data неожиданно заполнен, проверьте логи /data/dropbear/freeze.log и /data/dropbear/dropbear.log"
                ));
            }
            return Err(format!("На колонке нужно {need_mb} МиБ для этого пакета"));
        }
        if !temp_ok {
            return Err(format!("Для распаковки на колонке нужно {} МиБ в /tmp", needed.temp_kib.div_ceil(1024)));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Address {
    ip: String,
    #[serde(default)]
    transport: String,
    #[serde(default)]
    ssh_user: String,
    #[serde(default)]
    ssh_key: String,
    #[serde(default)]
    ssh_password: String,
}

impl Address {
    fn to_conn(&self) -> Result<ConnTarget, String> {
        parse_target_str(&self.ip, &self.transport, &self.ssh_user, &self.ssh_key, &self.ssh_password)
    }
}

#[derive(Deserialize)]
struct Install {
    ip: String,
    #[serde(default)]
    transport: String,
    #[serde(default)]
    ssh_user: String,
    #[serde(default)]
    ssh_key: String,
    #[serde(default)]
    ssh_password: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    timezone: String,
    #[serde(default)]
    backup_id: String,
    #[serde(default)]
    android_no_mic: bool,
}

impl Install {
    fn to_conn(&self) -> Result<ConnTarget, String> {
        parse_target_str(&self.ip, &self.transport, &self.ssh_user, &self.ssh_key, &self.ssh_password)
    }
}

#[derive(Deserialize)]
struct Restore {
    ip: String,
    #[serde(default)]
    transport: String,
    #[serde(default)]
    ssh_user: String,
    #[serde(default)]
    ssh_key: String,
    #[serde(default)]
    ssh_password: String,
    backup_id: String,
}

impl Restore {
    fn to_conn(&self) -> Result<ConnTarget, String> {
        parse_target_str(&self.ip, &self.transport, &self.ssh_user, &self.ssh_key, &self.ssh_password)
    }
}

fn valid_ssh_user(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 32
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn parse_ipv4_with_default_port(input: &str, default_port: u16) -> Result<SocketAddrV4, String> {
    let input = input.trim();
    if let Ok(ip) = input.parse::<Ipv4Addr>() {
        return Ok(SocketAddrV4::new(ip, default_port));
    }
    input
        .parse::<SocketAddrV4>()
        .ok()
        .filter(|address| address.port() != 0)
        .ok_or_else(|| INVALID_ADB_ADDRESS.to_string())
}

fn parse_target_str(
    raw: &str,
    transport: &str,
    ssh_user: &str,
    ssh_key: &str,
    ssh_password: &str,
) -> Result<ConnTarget, String> {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix("ssh://") {
        let rest = rest.trim_end_matches('/');
        let (url_user, host_part) = match rest.split_once('@') {
            Some((u, h)) => (u.trim(), h.trim()),
            None => ("", rest),
        };
        let user = if !url_user.is_empty() {
            url_user
        } else if !ssh_user.trim().is_empty() {
            ssh_user.trim()
        } else {
            "root"
        };
        if !valid_ssh_user(user) {
            return Err("Некорректное имя пользователя SSH".into());
        }
        let addr = parse_ipv4_with_default_port(host_part, DEFAULT_SSH_PORT)?;
        return Ok(ConnTarget {
            addr,
            transport: Transport::Ssh {
                user: user.to_string(),
                key_path: ssh_key.trim().to_string(),
                password: ssh_password.to_string(),
            },
        });
    }
    if transport.trim().eq_ignore_ascii_case("ssh") {
        let (inline_user, host_part) = match raw.split_once('@') {
            Some((u, h)) => (u.trim(), h.trim()),
            None => ("", raw),
        };
        let user = if !inline_user.is_empty() {
            inline_user
        } else if !ssh_user.trim().is_empty() {
            ssh_user.trim()
        } else {
            "root"
        };
        if !valid_ssh_user(user) {
            return Err("Некорректное имя пользователя SSH".into());
        }
        let addr = parse_ipv4_with_default_port(host_part, DEFAULT_SSH_PORT)?;
        return Ok(ConnTarget {
            addr,
            transport: Transport::Ssh {
                user: user.to_string(),
                key_path: ssh_key.trim().to_string(),
                password: ssh_password.to_string(),
            },
        });
    }
    if !transport.trim().is_empty() && !transport.trim().eq_ignore_ascii_case("adb") {
        return Err("Неизвестный способ подключения (нужен adb или ssh)".into());
    }
    let addr = parse_ipv4_with_default_port(raw, DEFAULT_ADB_PORT)?;
    Ok(ConnTarget::adb(addr))
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!("jarvis-setup-{}", token()?));
        std::fs::create_dir(&path).map_err(|e| e.to_string())?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub const VERSION_STR: &str = VERSION;

#[derive(Debug, PartialEq, Eq)]
pub enum CliMode {
    Help,
    Version,
    Check(String),
    Serve { skip_panel_check: bool },
}

pub async fn run_check_cli(raw_addr: &str) -> Result<(), Box<dyn std::error::Error>> {
    let conn = parse_target_str(raw_addr, "", "", "", "")?.resolve_check_port(raw_addr).await;
    let app = Arc::new(Setup {
        token: token()?,
        address: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        skip_panel_check: true,
        job: Mutex::default(),
        staged_backup: Mutex::default(),
        adb: tokio::sync::OnceCell::new(),
        scanning: tokio::sync::Mutex::new(()),
    });
    let speaker = app.inspect_conn(&conn).await?;
    println!("{}", serde_json::to_string_pretty(&speaker)?);
    Ok(())
}

pub async fn run(skip_panel_check: bool) -> Result<(), Box<dyn std::error::Error>> {
    let port = std::env::var("JARVIS_SETUP_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let listener = match tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
        Ok(l) => l,
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            return Err(format!(
                "Не удалось открыть локальный порт на 127.0.0.1 ({e}). Возможно, запуск идёт в ограниченной среде или песочнице. Запустите JarvisSetup вне ограничений или используйте --check <ip> для диагностики колонки без веб-сервера."
            )
            .into());
        }
        Err(e) => return Err(e.into()),
    };
    let address = listener.local_addr()?;
    let app = Arc::new(Setup {
        token: token()?,
        address,
        skip_panel_check,
        job: Mutex::default(),
        staged_backup: Mutex::default(),
        adb: tokio::sync::OnceCell::new(),
        scanning: tokio::sync::Mutex::new(()),
    });
    let api = Router::new()
        .route("/api/scan", get(scan))
        .route("/api/check", post(check))
        .route("/api/job", get(job))
        .route("/api/install", post(install))
        .route("/api/restore", post(restore))
        .route("/api/reboot", post(reboot))
        .route(
            "/api/backup/inspect",
            post(inspect_backup).layer(DefaultBodyLimit::max(MAX_ZIP + 1)),
        )
        .route("/api/uninstall", post(uninstall))
        .route_layer(middleware::from_fn_with_state(app.clone(), authorize));
    let router = Router::new()
        .merge(api)
        .route("/token.js", get(token_js))
        .fallback(get(ui))
        .layer(middleware::from_fn_with_state(app.clone(), loopback))
        .with_state(app);
    let url = format!("http://{address}/");
    println!("Установщик Джарвиса {VERSION}: {url}");
    if std::env::var_os("JARVIS_SETUP_NOBROWSER").is_none() {
        let (cmd, args) = if cfg!(windows) {
            (
                "rundll32",
                vec!["url.dll,FileProtocolHandler", url.as_str()],
            )
        } else if cfg!(target_os = "macos") {
            ("open", vec![url.as_str()])
        } else {
            ("xdg-open", vec![url.as_str()])
        };
        let _ = std::process::Command::new(cmd).args(args).spawn();
    }
    axum::serve(listener, router).await?;
    Ok(())
}

async fn authorize(State(app): State<App>, request: Request, next: Next) -> Response {
    if request
        .headers()
        .get("X-Token")
        .and_then(|v| v.to_str().ok())
        != Some(app.token.as_str())
    {
        return reply(
            StatusCode::FORBIDDEN,
            json!({"error":"Доступ только из установщика"}),
        );
    }
    next.run(request).await
}

async fn loopback(State(app): State<App>, request: Request, next: Next) -> Response {
    if request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        != Some(app.address.to_string().as_str())
    {
        return reply(
            StatusCode::FORBIDDEN,
            json!({"error":"Откройте адрес из окна установщика"}),
        );
    }
    let mut res = next.run(request).await;
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    res.headers_mut().insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static("default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'"));
    res
}

fn token() -> Result<String, String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(hex::encode(bytes))
}

async fn token_js(State(app): State<App>) -> Response {
    let text = format!(
        "window.TOKEN={};window.VERSION={};",
        json!(app.token),
        json!(VERSION)
    );
    Response::builder()
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .body(Body::from(text))
        .unwrap()
}

async fn ui(request: Request) -> Response {
    let path = request.uri().path().strip_prefix('/').unwrap_or("");
    let name = if path.is_empty() { "index.html" } else { path };
    let Some((_, content)) = UI.iter().find(|(asset, _)| *asset == name) else {
        return Response::builder().status(404).body(Body::empty()).unwrap();
    };
    let mime = match name.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    };
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .body(Body::from(*content))
        .unwrap()
}

fn reply(status: StatusCode, value: Value) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(value.to_string()))
        .unwrap()
}
fn bad(message: impl Into<String>) -> Response {
    reply(StatusCode::BAD_REQUEST, json!({"error":message.into()}))
}

fn adb_connection_error(text: &str) -> Option<&'static str> {
    let text = text.to_ascii_lowercase();
    if text.contains("unauthorized") || text.contains("failed to authenticate") {
        Some("Колонка ответила по ADB, но не разрешила подключение.")
    } else if text.contains("device offline") {
        Some("ADB видит колонку, но она ещё не готова. Повторите подключение.")
    } else if text.contains("connection refused") || text.contains("10061") {
        Some("Колонка отклонила подключение к порту ADB. Проверьте ADB в разделе «Безопасность» её панели.")
    } else if text.contains("timed out") || text.contains("10060") {
        Some("Порт ADB не ответил вовремя. Проверьте IP колонки и доступ к ней с этого компьютера.")
    } else if text.contains("unreachable") || text.contains("no route to host") {
        Some("Компьютер не видит колонку по сети. Проверьте её IP и локальное подключение.")
    } else if text.contains("failed to connect") || text.contains("cannot connect")
        || text.contains("can't connect") || text.contains("device") && text.contains("not found")
    {
        Some("ADB не подключился. Проверьте адрес колонки и доступ к её порту ADB.")
    } else if text.contains("service name too long") {
        Some("Используется слишком старая версия ADB. Обновите Android Platform Tools или уберите старый adb из PATH.")
    } else if text.contains("error: closed") || text.contains("protocol fault") {
        Some("Соединение ADB с колонкой оборвалось. Закройте другие ADB-клиенты (например, AliceBridge) и повторите.")
    } else {
        None
    }
}

fn adb_error_detail(stderr: &str, stdout: &str) -> Option<String> {
    let line = stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with("* daemon")
                && !line.starts_with("adb server version")
        })?;
    Some(match line.char_indices().nth(180) {
        Some((idx, _)) => format!("{}…", &line[..idx]),
        None => line.to_owned(),
    })
}

impl Setup {
    async fn adb(&self, args: &[&str], seconds: u64) -> Result<String, String> {
        let path = self.adb.get_or_try_init(adb::prepare).await?;
        let mut cmd = tokio::process::Command::new(path);
        cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let result = tokio::time::timeout(Duration::from_secs(seconds), cmd.output())
            .await
        .map_err(|_| "ADB не ответил вовремя")?
        .map_err(|error| format!("Не удалось запустить ADB: {error}"))?;
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        let connect = args.first() == Some(&"connect");
        if !result.status.success() || connect {
            if let Some(detail) = adb_connection_error(&stderr)
                .or_else(|| if connect { adb_connection_error(&stdout) } else { None })
            {
                return Err(detail.into());
            }
        }
        if !result.status.success() {
            let step = if connect { "подключение" } else { "команда на колонке" };
            return match adb_error_detail(&stderr, &stdout) {
                Some(detail) => Err(format!("ADB не выполнил шаг «{step}» ({}): {detail}", result.status)),
                None => Err(format!("ADB не выполнил шаг «{step}» ({})", result.status)),
            };
        }
        Ok(stdout.trim().to_owned())
    }

    async fn shell_timeout(
        &self,
        target: SocketAddrV4,
        script: &str,
        seconds: u64,
    ) -> Result<String, String> {
        let wrapped = wrap_shell_v1(script);
        let raw = self
            .adb(&["-s", &target.to_string(), "shell", "-x", &wrapped], seconds)
            .await?;
        match parse_shell_v1_output(&raw) {
            Ok(out) => Ok(out),
            Err((rc, body)) => match adb_error_detail(&body, "") {
                Some(detail) => Err(format!("ADB не выполнил шаг «команда на колонке» (код {rc}): {detail}")),
                None => Err(format!("ADB не выполнил шаг «команда на колонке» (код {rc})")),
            },
        }
    }

    async fn shell(&self, target: SocketAddrV4, script: &str) -> Result<String, String> {
        self.shell_timeout(target, script, 40).await
    }

    async fn ssh_command(
        &self,
        conn: &ConnTarget,
        remote_cmd: &str,
        stdin_bytes: Option<&[u8]>,
        seconds: u64,
    ) -> Result<Vec<u8>, String> {
        let Transport::Ssh { user, key_path, password } = &conn.transport else {
            return Err("Внутренняя ошибка: ожидалось подключение по SSH".into());
        };
        let mut cmd = tokio::process::Command::new("ssh");
        let _askpass = if !password.is_empty() {
            let scratch = Scratch::new()?;
            let pass_file = scratch.0.join("pass.txt");
            std::fs::write(&pass_file, password.as_bytes()).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&pass_file, std::fs::Permissions::from_mode(0o600));
            }
            #[cfg(windows)]
            let script_path = {
                let p = scratch.0.join("askpass.cmd");
                let body = format!("@echo off\r\ntype \"{}\"\r\n", pass_file.display());
                std::fs::write(&p, body.as_bytes()).map_err(|e| e.to_string())?;
                p
            };
            #[cfg(not(windows))]
            let script_path = {
                use std::os::unix::fs::PermissionsExt;
                let p = scratch.0.join("askpass.sh");
                let body = format!("#!/bin/sh\ncat {}\n", sh_quote(&pass_file.to_string_lossy()));
                std::fs::write(&p, body.as_bytes()).map_err(|e| e.to_string())?;
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700));
                p
            };
            cmd.env("SSH_ASKPASS", &script_path)
                .env("SSH_ASKPASS_REQUIRE", "force")
                .env("DISPLAY", "1");
            Some(scratch)
        } else {
            cmd.args(["-o", "BatchMode=yes"]);
            None
        };
        let null_hosts = if cfg!(windows) { "NUL" } else { "/dev/null" };
        cmd.args([
            "-o", "StrictHostKeyChecking=no",
            "-o", &format!("UserKnownHostsFile={null_hosts}"),
            "-o", "LogLevel=ERROR",
            "-o", "ConnectTimeout=8",
            "-o", "ServerAliveInterval=10",
            "-o", "ServerAliveCountMax=3",
            "-p", &conn.addr.port().to_string(),
        ]);
        if !key_path.is_empty() {
            cmd.args(["-i", key_path]);
        }
        cmd.arg(format!("{user}@{}", conn.addr.ip()));
        // Dropbear на Android 6 может запускать команды с PATH без /system/bin.
        // Применяем и к "sh -s", и к передаче файлов через cat.
        cmd.arg(format!("if [ -d /system/bin ]; then export PATH=/system/bin:/system/xbin:$PATH ANDROID_ROOT=/system ANDROID_DATA=/data; fi; {remote_cmd}"));
        cmd.stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                "На компьютере не найден клиент ssh (OpenSSH). Установите его или подключитесь по ADB.".into()
            } else {
                format!("Не удалось запустить SSH: {e}")
            }
        })?;
        if let Some(bytes) = stdin_bytes
            && let Some(mut stdin) = child.stdin.take()
        {
            let write_fut = async {
                stdin.write_all(bytes).await?;
                stdin.shutdown().await
            };
            let _ = tokio::time::timeout(Duration::from_secs(seconds), write_fut).await;
        }
        let output = tokio::time::timeout(Duration::from_secs(seconds), child.wait_with_output())
            .await
            .map_err(|_| "SSH не ответил вовремя".to_string())?
            .map_err(|e| format!("Ошибка ожидания SSH: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            if let Some(msg) = ssh_connection_error(&stderr).or_else(|| ssh_connection_error(&stdout)) {
                return Err(msg.into());
            }
            return match adb_error_detail(&stderr, &stdout) {
                Some(detail) => Err(format!("SSH не выполнил команду ({}): {detail}", output.status)),
                None => Err(format!("SSH не выполнил команду ({})", output.status)),
            };
        }
        Ok(output.stdout)
    }

    async fn conn_connect(&self, conn: &ConnTarget) -> Result<(), String> {
        if !conn.addr.ip().is_private() {
            return Err("Нужен IP вашей колонки в домашней сети".into());
        }
        if conn.is_ssh() {
            self.ssh_command(conn, "true", None, 12).await?;
            Ok(())
        } else {
            self.adb(&["connect", &conn.addr.to_string()], 10).await?;
            Ok(())
        }
    }

    async fn conn_shell(
        &self,
        conn: &ConnTarget,
        script: &str,
        su_bin: Option<&str>,
    ) -> Result<String, String> {
        let unix = normalize_sh_script(script);
        if conn.is_ssh() {
            let out = self
                .ssh_command(conn, "sh -s", Some(unix.as_bytes()), 40)
                .await?;
            return Ok(String::from_utf8_lossy(&out).trim().to_owned());
        }
        if let Some(su) = su_bin {
            let cmd = format!("{su} -c {}", sh_quote(&unix));
            return self.shell(conn.addr, &cmd).await;
        }
        self.shell(conn.addr, &unix).await
    }

    async fn conn_push(&self, conn: &ConnTarget, path: &Path, remote_path: &str) -> Result<(), String> {
        if conn.is_ssh() {
            let bytes = std::fs::read(path).map_err(|e| format!("Не удалось прочитать {}: {e}", path.display()))?;
            let secs = push_seconds(bytes.len() as u64);
            let cmd = format!("cat > {}", sh_quote(remote_path));
            self.ssh_command(conn, &cmd, Some(&bytes), secs).await?;
            return Ok(());
        }
        self.push(conn.addr, path, remote_path).await
    }

    async fn conn_pull(&self, conn: &ConnTarget, remote_path: &str, path: &Path) -> Result<(), String> {
        if conn.is_ssh() {
            let cmd = format!("cat {}", sh_quote(remote_path));
            let out = self.ssh_command(conn, &cmd, None, 60).await?;
            std::fs::write(path, &out).map_err(|e| e.to_string())?;
            return Ok(());
        }
        self.pull(conn.addr, remote_path, path).await
    }

    async fn probe_adb_su(&self, target: SocketAddrV4) -> Option<String> {
        let found = self
            .shell(
                target,
                "for s in /sbin/su /system/xbin/su /system/bin/su /vendor/bin/su; do [ -x \"$s\" ] && echo \"$s\"; done; command -v su 2>/dev/null || true",
            )
            .await
            .unwrap_or_default();
        let mut seen = BTreeSet::new();
        for line in found.lines() {
            let cand = line.trim();
            if cand.is_empty() || cand.starts_with("/odm/") || !seen.insert(cand.to_string()) {
                continue;
            }
            let cmd = format!("{cand} -c 'id -u' </dev/null 2>/dev/null");
            if let Ok(Ok(out)) = tokio::time::timeout(
                Duration::from_secs(3),
                self.shell(target, &cmd),
            )
            .await
                && out.trim() == "0"
            {
                return Some(cand.to_string());
            }
        }
        None
    }

    async fn inspect(&self, target: SocketAddrV4) -> Result<Speaker, String> {
        self.inspect_conn(&ConnTarget::adb(target)).await
    }

    async fn inspect_conn(&self, conn: &ConnTarget) -> Result<Speaker, String> {
        let target = conn.addr;
        self.conn_connect(conn).await?;
        let os_marker = self
            .conn_shell(
                conn,
                "if [ -f /system/build.prop ] || [ -x /system/bin/app_process ] || [ -x /system/bin/app_process64 ]; then echo android; else echo linux; fi",
                None,
            )
            .await?;
        if os_marker.trim() == "android" {
            return self.inspect_android(conn).await;
        }
        let info = self.conn_shell(conn, r#"PATH="/usr/sbin:/usr/bin:/sbin:/bin:$PATH"; export PATH; id -u; uname -m; head -c 160 /proc/device-tree/model 2>/dev/null | tr -d '\000\n'; printf '\n'; df -k /data 2>/dev/null | awk 'END{print $4}'; awk '/MemTotal/{print $2}' /proc/meminfo; b=$({ dd if=/system/vendor/quasar/maind bs=1 count=20 2>/dev/null | od -An -tu1 2>/dev/null || od -An -tu1 -N20 /system/vendor/quasar/maind 2>/dev/null || hexdump -v -n 20 -e '1/1 "%u "' /system/vendor/quasar/maind 2>/dev/null || dd if=/system/vendor/quasar/maind bs=1 count=20 2>/dev/null | od -t u1 2>/dev/null; } | tr '\n' ' '); if [ -z "$(printf '%s' "$b" | tr -d ' \t')" ] && [ -f /system/vendor/quasar/maind ]; then if [ -r /lib/ld-linux-aarch64.so.1 ] && [ ! -r /lib/ld-linux-armhf.so.3 ]; then b=elf_arm64; elif [ -r /lib/ld-linux-armhf.so.3 ] && [ ! -r /lib/ld-linux-aarch64.so.1 ]; then b=elf_armhf; fi; fi; printf '%s\n' "$b"; m=""; test -d /etc/init.d || m="${m}init.d,"; command -v start-stop-daemon >/dev/null || m="${m}start-stop-daemon,"; if [ -z "$m" ]; then echo ready; else echo "missing:${m%,}"; fi
d=/data/opt/jarvisd
if [ -f "$d/jarvisd.prev-rust" ]; then du -k "$d/jarvisd.prev-rust" 2>/dev/null | awk '{print $1}'; else echo 0; fi
df -k /tmp 2>/dev/null | awk 'END{print $4}'
for model in wake.bin oww.bin wake_oww.bin; do if [ -e "$d/$model" ]; then echo 1; else echo 0; fi; done
if command -v aplay >/dev/null; then echo aplay; else echo missing; fi
if [ -r /lib/ld-linux-armhf.so.3 ] && [ -r /system/vendor/quasar/libs/libasound.so.2 ]; then
    tr -d '\000' 2>/dev/null </proc/device-tree/amlogic-dt-id || true
fi"#, None).await?;
        let fields: Vec<_> = info.lines().collect();
        let field = |i: usize| fields.get(i).map_or("", |s| s.trim());
        let root = field(0) == "0";
        let arch = match field(1) {
            "aarch64" | "arm64" => "arm64",
            "armv7l" | "armv8l" => "armv7",
            _ => "",
        };
        let userland = parse_elf_userland(field(5));
        let installed = self
            .conn_shell(
                conn,
                "test ! -x /data/opt/jarvisd/jarvisd || /data/opt/jarvisd/jarvisd version",
                None,
            )
            .await
            .unwrap_or_default();
        let free_kb = field(3).parse::<u64>().unwrap_or(0);
        let rollback_kb = field(7).parse::<u64>().unwrap_or(0);
        let mut sp = Speaker {
            ip: target.ip().to_string(),
            adb_address: target.to_string(),
            transport: conn.transport_name().into(),
            model: field(2).into(),
            arch: arch.into(),
            userland: userland.into(),
            installed,
            root,
            mini1_pcm: userland == "armhf" && field(13) == "axg_s420_v03",
            free_mb: free_kb / 1024,
            staging_mb: (free_kb + rollback_kb) / 1024,
            ram_mb: field(4).parse::<u64>().unwrap_or(0) / 1024,
            storage: Storage {
                flash_kib: free_kb,
                previous_kib: rollback_kb,
                temp_kib: field(8).parse().unwrap_or_default(),
                present_models: std::array::from_fn(|i| field(9 + i) == "1"),
            },
            ..Default::default()
        };
        // В дереве устройств у Станции 2 написано «Station Midi»: показываем модель по той же
        // таблице, что и ядро, иначе владелец Станции 2 видит в установщике «Миди».
        let ids = self
            .conn_shell(
                conn,
                "tr '\\000' ' ' </proc/device-tree/compatible 2>/dev/null; echo; tr -d '\\000' </proc/device-tree/amlogic-dt-id 2>/dev/null; echo; grep -o '\"deviceType\" *: *\"[^\"]*\"' /system/vendor/quasar/quasar.cfg 2>/dev/null",
                None,
            )
            .await
            .unwrap_or_default();
        let ids: Vec<_> = ids.lines().map(str::trim).collect();
        let id = |i: usize| ids.get(i).copied().unwrap_or("");
        let known = jarvis_station::model::detect(id(0), id(1), id(2), &sp.model);
        if known.id != "unknown" {
            sp.model = known.name.into();
        }
        let launch_info = self
            .conn_shell(
                conn,
                "if [ -f /data/opt/jarvisd/no-alice ] && grep -q ' /system/vendor/quasar/launch.json ' /proc/mounts 2>/dev/null; then echo 1; else echo 0; fi; cat /system/vendor/quasar/launch.json 2>/dev/null",
                None,
            )
            .await
            .unwrap_or_default();
        let (no_alice_flag, profile) = launch_info.split_once('\n').unwrap_or(("0", &launch_info));
        let no_alice_mounted = no_alice_flag.trim() == "1";
        if !root {
            sp.problems
                .push("На выбранной колонке нужны разрешённый ADB и root".into());
        }
        sp.problems
            .extend(detect_compat_problems_with(field(1), arch, userland, field(6), profile, no_alice_mounted));
        if field(12) != "aplay" && !sp.mini1_pcm {
            sp.problems.push("На колонке не найден проигрыватель aplay".into());
        }
        if sp.problems.is_empty()
            && let Some(dir) = payload_dir().0
            && let Ok(file) = std::fs::File::open(dir.join(format!("station-{}.zip", sp.arch)))
            && let Ok(files) = package_sizes(file)
            && let Err(error) = sp.check_space(&files)
        {
            sp.problems.push(error);
        }
        Ok(sp)
    }

    async fn inspect_android(&self, conn: &ConnTarget) -> Result<Speaker, String> {
        let target = conn.addr;
        let initial_uid = self
            .conn_shell(conn, "id -u", None)
            .await
            .unwrap_or_default();
        let mut su_bin = None;
        if !conn.is_ssh() && initial_uid.trim() != "0" {
            su_bin = self.probe_adb_su(target).await;
        }
        // Android 6 (Станция 1): busybox-smp даёт awk/df -P/sha256sum/head, которых нет в toolbox.
        let probe = r#"if [ -x /system/bin/busybox-smp ]; then
    b=/system/bin/busybox-smp
    df() { "$b" df -P "$@"; }
    awk() { "$b" awk "$@"; }
    sha256sum() { "$b" sha256sum "$@"; }
    head() { "$b" head "$@"; }
    tr() { "$b" tr "$@"; }
fi
id -u
uname -m
# Одна строка на поле даже при пустом ответе. Иначе SDK и версия сдвигаются.
printf '%s\n' "$(df -k /data 2>/dev/null | awk 'END{print $4}')" \
    "$(awk '/MemTotal/{print $2}' /proc/meminfo 2>/dev/null)" \
    "$(df -k /data/local/tmp 2>/dev/null | awk 'END{print $4}')"
for prop in ro.product.model ro.product.device ro.yndx.quasar.platform ro.build.version.sdk \
            ro.build.version.release ro.boot.hardware.revision ro.build.display.id; do
    printf '%s\n' "$(getprop "$prop" 2>/dev/null)"
done
if [ -f /system/vendor/quasar/maind ]; then echo 1; else echo 0; fi
if [ -f /system/lib64/libaaudio.so ]; then echo 1; else echo 0; fi
if grep -q ' /vendor/lib/soundfx ' /proc/mounts 2>/dev/null; then
    echo mounted
elif [ -r /vendor/lib/soundfx/libyandexvqe.so ]; then
    printf '%s\n' "$(sha256sum /vendor/lib/soundfx/libyandexvqe.so 2>/dev/null | awk '{print $1}')"
else
    echo unreadable
fi
head -c 160 /proc/device-tree/model 2>/dev/null | tr -d '\000\n' || true
echo
# У превью свои настройки и модели. Установка в /data/opt тоже не является обновлением.
d=/data/local/jarvis
models="$d/data"
if [ "$(id -u)" = 2000 ]; then d=/data/local/tmp/yj-rev5; models="$d"; fi
version=""
if [ -x "$d/jarvisd" ]; then version=$("$d/jarvisd" version 2>/dev/null || true); fi
echo "$version"
for model in wake.bin oww.bin wake_oww.bin; do
    if [ -e "$models/$model" ]; then echo 1; else echo 0; fi
done"#;
        let info = self.conn_shell(conn, probe, su_bin.as_deref()).await?;
        let lines: Vec<&str> = info.lines().collect();
        let field = |i: usize| lines.get(i).map_or("", |s| s.trim());
        let uid: u32 = field(0).parse().unwrap_or(u32::MAX);
        let root = uid == 0;
        let arch = match field(1) {
            "aarch64" | "arm64" => "arm64",
            "armv7l" | "armv8l" => "armv7",
            _ => "",
        };
        let free_kb = field(2).parse::<u64>().unwrap_or(0);
        let ram_kb = field(3).parse::<u64>().unwrap_or(0);
        let temp_kb = field(4).parse::<u64>().unwrap_or(0);
        let prop_model = field(5);
        let prop_device = field(6);
        let prop_platform = field(7);
        let sdk = field(8).parse::<u32>().ok();
        let release = field(9);
        let hw_rev = field(10);
        let display_id = field(11);
        let has_maind = field(12) == "1";
        let has_aaudio = field(13) == "1";
        let vqe_state = field(14);
        let dt_model = field(15);
        let installed = field(16);
        let ssh_port = if !root && !conn.is_ssh() {
            android_ssh_port(*target.ip()).await
        } else {
            None
        };
        let known = jarvis_station::model::detect(prop_platform, prop_device, prop_model, dt_model);
        let model_name = if known.id != "unknown" {
            known.name.to_string()
        } else if !dt_model.is_empty() {
            dt_model.to_string()
        } else if !prop_model.is_empty() {
            prop_model.to_string()
        } else {
            "Android Станция".to_string()
        };
        let class = classify_android(
            arch,
            uid,
            known.id,
            prop_model,
            sdk,
            hw_rev,
            display_id,
            has_maind,
            vqe_state,
            ssh_port,
        );
        let mut sp = Speaker {
            ip: target.ip().to_string(),
            adb_address: conn.display(),
            transport: conn.transport_name().into(),
            ssh_port,
            model: model_name,
            arch: arch.into(),
            userland: class.userland.into(),
            installed: installed.into(),
            root,
            android: true,
            android_sdk: sdk,
            android_release: release.into(),
            android_mode: class.mode.into(),
            android_mic_ready: class.mic_ready,
            notes: class.notes,
            free_mb: free_kb / 1024,
            staging_mb: free_kb / 1024,
            ram_mb: ram_kb / 1024,
            problems: class.problems,
            storage: Storage {
                flash_kib: free_kb,
                previous_kib: 0,
                temp_kib: temp_kb,
                present_models: std::array::from_fn(|i| field(17 + i) == "1"),
            },
            mini1_pcm: false,
            su_bin,
            has_aaudio,
            has_maind,
            ..Default::default()
        };
        if sp.problems.is_empty()
            && let Some(dir) = payload_dir().0
            && let Ok(file) = std::fs::File::open(dir.join(ANDROID_PAYLOAD))
            && let Ok(files) = android_package_sizes(file)
            && let Err(error) = sp.check_space(&files)
        {
            sp.problems.push(error);
        }
        Ok(sp)
    }

    fn start(
        self: &Arc<Self>,
        work: impl std::future::Future<Output = Result<String, String>> + Send + 'static,
    ) -> Response {
        let mut job = self.job.lock().unwrap();
        if job.busy {
            return bad("Уже выполняется другая операция");
        }
        *job = Job {
            busy: true,
            ..Default::default()
        };
        let app = self.clone();
        tokio::spawn(async move {
            let result = work.await;
            let mut job = app.job.lock().unwrap();
            job.busy = false;
            job.done = true;
            match result {
                Ok(url) => job.url = url,
                Err(error) => job.error = error,
            }
        });
        reply(StatusCode::OK, json!({"ok":true}))
    }

    fn log(&self, text: &str) {
        self.job.lock().unwrap().lines.push(text.into());
    }
    async fn push(&self, target: SocketAddrV4, path: &Path, remote_path: &str) -> Result<(), String> {
        let size = std::fs::metadata(path).map_or(0, |m| m.len());
        let path = path.to_str().ok_or("Недопустимый путь к файлу")?;
        self.adb(&["-s", &target.to_string(), "push", path, remote_path], push_seconds(size))
            .await?;
        Ok(())
    }

    async fn pull(&self, target: SocketAddrV4, remote_path: &str, path: &Path) -> Result<(), String> {
        let path = path.to_str().ok_or("Недопустимый путь к файлу")?;
        self.adb(&["-s", &target.to_string(), "pull", remote_path, path], 60)
            .await?;
        Ok(())
    }
}

/// Первая Мини принимает файл со скоростью около 50 КБ/с, и ядро копируется почти четыре минуты.
fn push_seconds(size: u64) -> u64 {
    (size / 20_000).max(120)
}

#[test]
fn a_slow_station_has_time_to_receive_the_core() {
    assert_eq!(push_seconds(1500), 120);
    let core = 14_000_000;
    assert!(push_seconds(core) >= 2 * core / 50_000);
}

fn adb_device_targets(devices: &str) -> (BTreeSet<Ipv4Addr>, Vec<SocketAddrV4>) {
    let mut known_default_addresses = BTreeSet::new();
    let mut connected_targets = Vec::new();
    for line in devices.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let Some(target) = fields
            .next()
            .and_then(|serial| serial.parse::<SocketAddrV4>().ok())
            .filter(|address| address.port() != 0)
        else {
            continue;
        };
        if target.port() == DEFAULT_ADB_PORT {
            known_default_addresses.insert(*target.ip());
        }
        if fields.next() == Some("device") {
            connected_targets.push(target);
        }
    }
    (known_default_addresses, connected_targets)
}

async fn scan(State(app): State<App>) -> Response {
    let Ok(_scanning) = app.scanning.try_lock() else {
        return bad("Поиск колонок уже идёт");
    };
    let devices = match app.adb(&["devices"], 10).await {
        Ok(d) => d,
        Err(e) => return bad(e),
    };
    let (known_default_addresses, connected_targets) = adb_device_targets(&devices);
    let nearby = discovery::nearby(&known_default_addresses).await;
    let candidates = connected_targets.into_iter().map(|target| (target, false)).chain(
        nearby
            .into_iter()
            .take(16)
            .map(|ip| (SocketAddrV4::new(ip, DEFAULT_ADB_PORT), true)),
    );
    let mut probes = tokio::task::JoinSet::new();
    for (target, new) in candidates {
        let app = app.clone();
        probes.spawn(async move {
            let found = tokio::time::timeout(Duration::from_secs(9), app.inspect(target)).await
                .ok().and_then(Result::ok).filter(|speaker| !new || !speaker.userland.is_empty() || speaker.ssh_port.is_some());
            if new && found.is_none() {
                let _ = app.adb(&["disconnect", &target.to_string()], 2).await;
            }
            found
        });
    }
    let mut speakers = Vec::new();
    while let Some(probe) = probes.join_next().await {
        if let Ok(Some(speaker)) = probe { speakers.push(speaker); }
    }
    speakers.sort_by(|a, b| a.ip.cmp(&b.ip).then_with(|| a.adb_address.cmp(&b.adb_address)));
    reply(StatusCode::OK, json!({"speakers":speakers}))
}
fn ssh_connection_error(text: &str) -> Option<&'static str> {
    let text = text.to_ascii_lowercase();
    if text.contains("permission denied") || text.contains("authentication failed") {
        Some("Не удалось войти по SSH. Проверьте SSH-ключ, пользователя или пароль.")
    } else if text.contains("connection refused") {
        Some("Колонка отклонила подключение по SSH. Проверьте Dropbear и укажите порт через двоеточие, например 192.168.1.50:22 или 192.168.1.50:2222.")
    } else if text.contains("timed out") {
        Some("Порт SSH не ответил вовремя. Проверьте IP и порт SSH колонки.")
    } else if text.contains("no route to host") || text.contains("unreachable") {
        Some("Компьютер не видит колонку по сети. Проверьте её IP и локальное подключение.")
    } else if text.contains("connection reset") || text.contains("closed by remote host") {
        Some("Соединение SSH с колонкой оборвалось. Повторите попытку.")
    } else {
        None
    }
}

async fn android_ssh_port(ip: Ipv4Addr) -> Option<u16> {
    for port in [DEFAULT_SSH_PORT, 22] {
        if probe_tcp_port(ip, port).await {
            return Some(port);
        }
    }
    None
}

async fn probe_tcp_port(ip: Ipv4Addr, port: u16) -> bool {
    tokio::time::timeout(
        Duration::from_millis(300),
        tokio::net::TcpStream::connect((ip, port)),
    )
    .await
    .is_ok_and(|res| res.is_ok())
}

struct AndroidClassification {
    mode: &'static str,
    userland: &'static str,
    mic_ready: bool,
    notes: Vec<String>,
    problems: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn classify_android(
    arch: &str,
    uid: u32,
    model_id: &str,
    prop_model: &str,
    sdk: Option<u32>,
    hw_rev: &str,
    display_id: &str,
    has_maind: bool,
    vqe_state: &str,
    ssh_port: Option<u16>,
) -> AndroidClassification {
    let mut notes = Vec::new();
    let mut problems = Vec::new();
    let root = uid == 0;
    if arch != "arm64" {
        problems.push("Для Android-сборки нужна архитектура ARM64 (aarch64)".into());
        return AndroidClassification {
            mode: "",
            userland: "",
            mic_ready: false,
            notes,
            problems,
        };
    }
    if root && prop_model == "yandexstation_2" && sdk.is_some_and(|s| s >= 26) {
        let mic_ready = vqe_state == "mounted"
            || vqe_state
                .split_whitespace()
                .next()
                .is_some_and(|h| h.eq_ignore_ascii_case(KNOWN_MAX_VQE_SHA256));
        if !mic_ready {
            let short_hash = vqe_state
                .split_whitespace()
                .next()
                .unwrap_or("неизвестно");
            let short_hash = if short_hash.len() > 12 { &short_hash[..12] } else { short_hash };
            let build = if display_id.is_empty() { "неизвестная сборка" } else { display_id };
            notes.push(format!(
                "Прошивка ({build}) пока не в списке проверенных для mic_tee (sha256: {short_hash}…). Джарвис установится в режиме панели без перехвата микрофона, чтобы не нарушить звук; пришлите этот хэш разработчикам."
            ));
        }
        notes.push(
            "Без записи в /system, /vendor и автозагрузку — после перезагрузки колонки повторите запуск через start-max.sh или JarvisSetup."
                .into(),
        );
        return AndroidClassification {
            mode: "max-root",
            userland: "android-arm64",
            mic_ready,
            notes,
            problems,
        };
    }
    if root && has_maind && model_id == "station1" && sdk == Some(23) {
        notes.push(
            "Экспериментальная установка для Станции 1 (Android 6): ядро, кольцо I2C, вывод звука, биометрия jarvis-bio, dns-stub и Bionic spotcmd. При наличии /data/dropbear/start.sh добавится автозапуск с резервной копией. Режим без Алисы включается отдельно."
                .into(),
        );
        return AndroidClassification {
            mode: "station1-root",
            userland: "android-arm64",
            mic_ready: false,
            notes,
            problems,
        };
    }
    if root {
        let mode = if model_id == "duomax" { "duomax-root" } else { "android-root" };
        notes.push(
            "Экспериментальная установка для Android ARM64: панель, звук AAudio (если доступен) и базовые функции без перехвата микрофона."
                .into(),
        );
        return AndroidClassification {
            mode,
            userland: "android-arm64",
            mic_ready: false,
            notes,
            problems,
        };
    }
    if uid == 2000
        && prop_model == "yandexstation_2"
        && sdk == Some(28)
        && matches!(hw_rev, "5" | "rev5")
    {
        if let Some(port) = ssh_port {
            notes.push(format!(
                "Обнаружен SSH на порту {port}. Для полной установки с экраном, биометрией и микрофоном mic_tee переключитесь на подключение по SSH (root). Через ADB (UID 2000) доступен режим превью без root."
            ));
        } else {
            notes.push(
                "Режим превью без root (ADB shell UID 2000): файлы установятся в /data/local/tmp/yj-rev5/ для запуска через max-rev5.sh."
                    .into(),
            );
        }
        return AndroidClassification {
            mode: "max-rev5",
            userland: "android-arm64",
            mic_ready: false,
            notes,
            problems,
        };
    }
    let mut msg = "На Android-колонке нужен root-доступ (по ADB или SSH, обычно порт 2222 или 22)".to_string();
    if let Some(port) = ssh_port {
        msg.push_str(&format!(". Обнаружен открытый порт SSH {port} — попробуйте подключиться через SSH (root)"));
    }
    problems.push(msg);
    AndroidClassification {
        mode: "",
        userland: "",
        mic_ready: false,
        notes,
        problems,
    }
}

async fn check(State(app): State<App>, input: Result<Json<Address>, JsonRejection>) -> Response {
    let Ok(Json(input)) = input else {
        return bad(INVALID_ADB_ADDRESS);
    };
    let conn = match input.to_conn() {
        Ok(c) => c.resolve_check_port(&input.ip).await,
        Err(e) => return bad(e),
    };
    match app.inspect_conn(&conn).await {
        Ok(s) => reply(StatusCode::OK, json!(s)),
        Err(e) => bad(e),
    }
}
async fn job(State(app): State<App>) -> Response {
    reply(StatusCode::OK, json!(*app.job.lock().unwrap()))
}
async fn install(State(app): State<App>, input: Result<Json<Install>, JsonRejection>) -> Response {
    let Ok(Json(input)) = input else {
        return bad(INVALID_ADB_ADDRESS);
    };
    if let Err(e) = input.to_conn() {
        return bad(e);
    }
    let work = app.clone();
    app.start(async move { install_on(&work, input).await })
}

// На некоторых прошивках Android 6 pidof возвращает все процессы независимо
// от имени. Проверяем путь даже после атомарной замены запущенного файла.
const ANDROID_PROCESS_SH: &str = r#"jarvis_pids() {
    found=1
    for proc in /proc/[0-9]*; do
        IFS= read -r comm 2>/dev/null < "$proc/comm" || continue
        [ "$comm" = "$1" ] || continue
        exe=$(readlink "$proc/exe" 2>/dev/null) || continue
        case "$exe" in
            "$d/dns/core/jarvisd"|"$d/dns/core/jarvisd (deleted)")
                [ "$1" = jarvisd ] || continue
                echo "${proc##*/}"; found=0 ;;
            "$d/$1"|"$d/$1 (deleted)") echo "${proc##*/}"; found=0 ;;
        esac
    done
    return "$found"
}
stop_jarvis_process() {
    pids=$(jarvis_pids "$1" || true)
    [ -n "$pids" ] || return 0
    for p in $pids; do kill "$p" 2>/dev/null || true; done
    i=0
    while [ "$i" -lt 25 ] && jarvis_pids "$1" >/dev/null; do
        i=$((i + 1))
        sleep 0.2
    done
    for p in $(jarvis_pids "$1" || true); do kill -9 "$p" 2>/dev/null || true; done
}"#;

// Чужую установку не останавливаем и не меняем. Даже при свободном запасном
// порте запуск второго ядра оставил бы два обработчика микрофона и две панели.
const ANDROID_CHECK_CONFLICT: &str = r#"for other in /data/opt/jarvisd /data/local/tmp/yj-rev5; do
    if (d="$other"; jarvis_pids jarvisd >/dev/null); then
        echo "YJ_OTHER_INSTALL=$other"
        exit 0
    fi
done
if [ -f /data/dropbear/start.sh ] &&
    grep -Eq '^[^#]*/data/opt/jarvisd/jarvisd[.]sh[[:space:]]+(boot|start)([[:space:]]|$)' /data/dropbear/start.sh; then
    echo "YJ_OLD_BOOT=1"
    exit 0
fi"#;

fn check_android_conflict(output: &str) -> Result<(), String> {
    if output.lines().any(|s| s.trim() == "YJ_OLD_BOOT=1") {
        return Err("В /data/dropbear/start.sh включён автозапуск старой установки /data/opt/jarvisd. Сохраните резервную копию настроек и отключите старый автозапуск перед установкой. Данные не изменены.".into());
    }
    if let Some(dir) = output.lines().find_map(|s| s.trim().strip_prefix("YJ_OTHER_INSTALL=")) {
        return Err(format!("Уже работает другая копия YaJarvis в {dir}. Сохраните резервную копию настроек, остановите старую установку и её автозапуск, затем повторите. Данные не изменены."));
    }
    Ok(())
}

fn android_uninstall_script(preview: bool) -> String {
    let (dir, stop) = if preview {
        (ANDROID_REV5_DIR, "stop_jarvis_process vqe-bridge")
    } else {
        (ANDROID_ROOT_DIR, r#"stop_jarvis_process dns-stub
if [ -x "$d/max-mic.sh" ]; then sh "$d/max-mic.sh" off || true; fi"#)
    };
    let cleanup = if preview { "" } else {
        r#"if [ -f "$d/data/.station1" ]; then
    [ -x "$d/data/jarvisd.sh" ] || exit 1
    /system/bin/sh "$d/data/jarvisd.sh" detach-android || exit 1
fi"#
    };
    format!(r#"set -eu
d={dir}
[ ! -L "$d" ] && [ ! -L "$d/data" ] || exit 1
{ANDROID_PROCESS_SH}
{cleanup}
stop_jarvis_process jarvisd
{stop}
rm -rf "$d"
echo gone"#)
}

async fn uninstall(State(app): State<App>, input: Result<Json<Address>, JsonRejection>) -> Response {
    let Ok(Json(input)) = input else {
        return bad(INVALID_ADB_ADDRESS);
    };
    let conn = match input.to_conn() {
        Ok(c) => c,
        Err(e) => return bad(e),
    };
    let work = app.clone();
    app.start(async move {
        let speaker = work.inspect_conn(&conn).await?;
        if speaker.android {
            if speaker.installed.is_empty() && speaker.android_mode != "max-rev5" {
                return Err("Джарвис на колонке не найден".into());
            }
            if speaker.root {
                work.log("Останавливаю YaJarvis и снимаю перехват микрофона…");
                work.conn_shell(&conn, &android_uninstall_script(false), speaker.su_bin.as_deref()).await?;
                work.log("Готово. YaJarvis удалён с колонки без перезагрузки");
                return Ok(String::new());
            }
            if speaker.android_mode == "max-rev5" {
                work.log("Удаляю папку превью /data/local/tmp/yj-rev5…");
                work.conn_shell(&conn, &android_uninstall_script(true), None).await?;
                work.log("Готово. Папка превью удалена");
                return Ok(String::new());
            }
            return Err("Недостаточно прав для удаления на этой Android-колонке".into());
        }
        let target = conn.addr;
        if !speaker.root || speaker.installed.is_empty() {
            return Err("Джарвис на колонке не найден".into());
        }
        let before = work.conn_shell(&conn, UNINSTALL_PROBE, None).await?;
        work.conn_shell(&conn, UNINSTALL_RUN, None).await?;
        // Раньше «удалено» показывалось сразу после запуска, даже если удаление не началось.
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = work.conn_connect(&conn).await;
            let probe = if conn.is_ssh() {
                work.conn_shell(&conn, UNINSTALL_PROBE, None).await.ok()
            } else {
                work.shell_timeout(target, UNINSTALL_PROBE, 8).await.ok()
            };
            match uninstall_step(&before, probe.as_deref()) {
                Uninstall::Wait => {}
                Uninstall::Done => return Ok(String::new()),
                Uninstall::Failed => return Err("Колонка перезагрузилась, но Джарвис остался. Попробуйте ещё раз".into()),
            }
        }
        // Сетевой ADB после удаления может не подняться: файлы стираются до перезагрузки, поэтому
        // пропавшая связь — ожидаемый конец, а ответ «всё на месте» — нет.
        match work.conn_shell(&conn, UNINSTALL_PROBE, None).await {
            Ok(_) => Err("Удаление не завершилось: Джарвис всё ещё на колонке. Перезагрузите её и попробуйте ещё раз".into()),
            Err(_) => {
                work.log("Колонка ушла в перезагрузку и пока не отвечает. Проверить удаление не удалось.");
                Ok(String::new())
            }
        }
    })
}

/// С `-p` busybox проверяет только свой pid-файл. Без него запуск отказывает, если на колонке уже
/// работает любой другой скрипт `/bin/sh`, и удаление не начинается.
const UNINSTALL_RUN: &str = "rm -f /tmp/jarvisd-uninstall.pid; start-stop-daemon -S -b -m -p /tmp/jarvisd-uninstall.pid -x /bin/sh -- /data/opt/jarvisd/jarvisd.sh uninstall";
const UNINSTALL_PROBE: &str = "cat /proc/sys/kernel/random/boot_id; if [ -e /data/opt/jarvisd/jarvisd ] || [ -e /data/opt/jarvisd/jarvisd.sh ]; then echo present; else echo gone; fi";

#[derive(Debug, PartialEq)]
enum Uninstall {
    Wait,
    Done,
    Failed,
}

fn uninstall_step(before: &str, now: Option<&str>) -> Uninstall {
    let parse = |s: &str| {
        let mut lines = s.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty());
        Some((lines.next()?, lines.next()?))
    };
    match (parse(before), now.and_then(parse)) {
        (_, Some((_, state))) if state == "gone" => Uninstall::Done,
        (Some((old, _)), Some((boot, state))) if state == "present" && boot != old => Uninstall::Failed,
        _ => Uninstall::Wait,
    }
}

#[test]
fn uninstall_is_reported_only_after_files_are_gone() {
    let before = "boot-a\npresent";
    assert_eq!(uninstall_step(before, None), Uninstall::Wait);
    assert_eq!(uninstall_step(before, Some("boot-a\r\npresent")), Uninstall::Wait);
    assert_eq!(uninstall_step(before, Some("boot-a\ngone")), Uninstall::Done);
    assert_eq!(uninstall_step(before, Some("boot-b\ngone")), Uninstall::Done);
    assert_eq!(uninstall_step(before, Some("boot-b\npresent")), Uninstall::Failed);
    assert_eq!(uninstall_step(before, Some("")), Uninstall::Wait);
    assert!(UNINSTALL_RUN.contains(" -p "));
}

async fn inspect_backup(State(app): State<App>, body: Bytes) -> Response {
    let parsed = tokio::task::spawn_blocking(move || parse_and_verify_backup(&body))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
    let (manifest, files) = match parsed {
        Ok(v) => v,
        Err(error) => return bad(error),
    };
    let id = match token() {
        Ok(id) => id,
        Err(error) => return bad(error),
    };
    let summary = json!({
        "id": id,
        "app_version": manifest.app_version,
        "schema_version": manifest.schema_version,
        "created_at": manifest.created_at,
        "model": manifest.model,
        "files": files.len(),
        "plugins": manifest.plugins.len(),
        "secrets_included": manifest.secrets_included,
    });
    *app.staged_backup.lock().unwrap() = Some(StagedBackup {
        id,
        manifest,
        files,
    });
    reply(StatusCode::OK, summary)
}

async fn restore(
    State(app): State<App>,
    input: Result<Json<Restore>, JsonRejection>,
) -> Response {
    let Ok(Json(input)) = input else {
        return bad(INVALID_ADB_ADDRESS);
    };
    let conn = match input.to_conn() {
        Ok(c) => c,
        Err(e) => return bad(e),
    };
    let backup = match get_staged_backup(&app, &input.backup_id) {
        Ok(b) => b,
        Err(error) => return bad(error),
    };
    let work = app.clone();
    app.start(async move { restore_on(&work, &conn, backup).await })
}

async fn reboot(
    State(app): State<App>,
    input: Result<Json<Address>, JsonRejection>,
) -> Response {
    let Ok(Json(input)) = input else {
        return bad(INVALID_ADB_ADDRESS);
    };
    let conn = match input.to_conn() {
        Ok(c) => c,
        Err(e) => return bad(e),
    };
    let ip = *conn.addr.ip();
    if !ip.is_private() {
        return bad("Нужен IP вашей колонки в домашней сети");
    }
    let (mut old_boot_id, existing_url, saved_conn, saved_su) = {
        let job = app.job.lock().unwrap();
        let same_host = job.adb_address.contains(&format!("{ip}:"))
            || job.reboot_conn.as_ref().is_some_and(|c| *c.addr.ip() == ip);
        (
            (same_host && !job.boot_id.is_empty()).then(|| job.boot_id.clone()),
            (same_host && !job.url.is_empty()).then(|| job.url.clone()),
            same_host.then(|| job.reboot_conn.clone()).flatten(),
            same_host.then(|| job.reboot_su.clone()).flatten(),
        )
    };
    let conn = saved_conn.unwrap_or(conn);
    if old_boot_id.is_none()
        && !app.skip_panel_check
        && let Some(url) = existing_url
        && let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_millis(1500))
            .no_proxy()
            .build()
        && let Ok(response) = client.get(format!("{url}healthz")).send().await
        && let Ok(status) = response.json::<Value>().await
        && let Some(id) = status["boot_id"].as_str()
        && !id.is_empty()
    {
        old_boot_id = Some(id.to_string());
    }
    if let Err(error) = app.conn_connect(&conn).await {
        return bad(error);
    }
    let reboot_sh = "if [ -x /system/bin/reboot ]; then setsid sh -c 'sync; sleep 1; /system/bin/reboot' </dev/null >/dev/null 2>&1 & else start-stop-daemon -S -b -x /bin/sh -- -c 'sync; sleep 1; reboot'; fi";
    match app.conn_shell(&conn, reboot_sh, saved_su.as_deref()).await {
        Ok(_) => {
            if !app.skip_panel_check {
                let start_watch = {
                    let mut job = app.job.lock().unwrap();
                    if !job.busy && job.adb_address.contains(&format!("{ip}:")) {
                        job.reboot_state = "waiting".into();
                        true
                    } else {
                        false
                    }
                };
                if start_watch {
                    tokio::spawn(wait_panel_after_reboot(app.clone(), ip, old_boot_id));
                }
            }
            reply(StatusCode::OK, json!({"ok": true}))
        }
        Err(error) => bad(error),
    }
}

async fn wait_panel_after_reboot(app: App, ip: Ipv4Addr, old_boot_id: Option<String>) {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()
    else {
        return;
    };
    let started = std::time::Instant::now();
    tokio::time::sleep(Duration::from_secs(6)).await;
    for _ in 0..45 {
        if app.job.lock().unwrap().busy {
            return;
        }
        if old_boot_id.is_some() || started.elapsed() >= Duration::from_secs(12) {
            if let Some(port) =
                probe_panel_port(&client, ip, PANEL_PORTS, old_boot_id.as_deref(), None).await
            {
                let mut job = app.job.lock().unwrap();
                if !job.busy && job.adb_address.contains(&format!("{ip}:")) {
                    job.url = format!("http://{ip}:{port}/");
                    job.reboot_needed = false;
                    job.reboot_reason.clear();
                    job.reboot_state = "done".into();
                    job.lines
                        .push(format!("Колонка перезагрузилась. {}", panel_port_log(port, false)));
                }
                return;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let mut job = app.job.lock().unwrap();
    if !job.busy && job.reboot_state == "waiting" {
        job.reboot_state = "timeout".into();
    }
}

fn get_staged_backup(app: &Setup, id: &str) -> Result<StagedBackup, String> {
    if id.is_empty() {
        return Err("Не выбран файл бэкапа".into());
    }
    let guard = app.staged_backup.lock().unwrap();
    let Some(staged) = guard.as_ref().filter(|b| b.id == id) else {
        return Err("Выбранный бэкап больше не загружен — выберите файл заново".into());
    };
    Ok(staged.clone())
}

fn parse_and_verify_backup(
    raw: &[u8],
) -> Result<(BackupManifest, Vec<(String, Vec<u8>)>), String> {
    if raw.len() > MAX_ZIP {
        return Err(format!("Архив бэкапа больше {} МБ", MAX_ZIP >> 20));
    }
    let mut zr =
        zip::ZipArchive::new(Cursor::new(raw)).map_err(|_| "Это не zip-архив бэкапа".to_string())?;
    let mut manifest_idx = None;
    let mut data_entries = BTreeMap::new();
    for i in 0..zr.len() {
        let f = zr.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().replace('\\', "/");
        if f.is_dir() {
            continue;
        }
        if f.is_symlink() || !f.is_file() {
            return Err(format!("В бэкапе недопустимый файл: {name}"));
        }
        if name == MANIFEST_NAME {
            if manifest_idx.is_some() {
                return Err("В бэкапе несколько backup.json".into());
            }
            manifest_idx = Some(i);
            continue;
        }
        if let Some(rel) = name.strip_prefix(DATA_PREFIX)
            && data_entries.insert(rel.to_string(), i).is_some()
        {
            return Err(format!("Повторяющийся файл в архиве: {name}"));
        }
    }
    let manifest_idx = manifest_idx.ok_or_else(|| "В архиве отсутствует backup.json".to_string())?;
    let mut mf_bytes = Vec::new();
    {
        let mut mf = zr.by_index(manifest_idx).map_err(|e| e.to_string())?;
        mf.by_ref()
            .take((1 << 20) + 1)
            .read_to_end(&mut mf_bytes)
            .map_err(|e| e.to_string())?;
    }
    if mf_bytes.len() > (1 << 20) {
        return Err("Манифест бэкапа слишком большой".into());
    }
    let manifest: BackupManifest =
        serde_json::from_slice(&mf_bytes).map_err(|_| "Неверный формат backup.json".to_string())?;
    validate_manifest(&manifest)?;

    let mut total = 0usize;
    let mut verified = Vec::with_capacity(manifest.files.len());
    for entry in &manifest.files {
        let Some(&idx) = data_entries.get(&entry.path) else {
            return Err(format!("В архиве отсутствует файл {}", entry.path));
        };
        let mut raw_file = Vec::new();
        {
            let mut zf = zr.by_index(idx).map_err(|e| e.to_string())?;
            zf.by_ref()
                .take((MAX_SINGLE_FILE + 1) as u64)
                .read_to_end(&mut raw_file)
                .map_err(|e| e.to_string())?;
        }
        total = total
            .checked_add(raw_file.len())
            .ok_or_else(|| "Превышен размер распакованного бэкапа".to_string())?;
        if total > MAX_UNPACKED {
            return Err("Распакованный бэкап превышает допустимый размер".into());
        }
        let processed = verify_and_prepare_file(entry, &raw_file, &manifest)?;
        verified.push((entry.path.clone(), processed));
    }
    Ok((manifest, verified))
}

fn verify_payload(bytes: &[u8], sums: &str, name: &str) -> Result<(), String> {
    let wanted = jarvis_station::checksum(sums, name)
        .ok_or_else(|| format!("В SHA256SUMS нет контрольной суммы для {name}"))?;
    if format!("{:x}", Sha256::digest(bytes)) != wanted {
        return Err(format!("Контрольная сумма {name} не совпала"));
    }
    Ok(())
}

fn local_payload(dir: &Path, name: &str, require_checksum: bool) -> Result<Option<Vec<u8>>, String> {
    let path = dir.join(name);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Не удалось открыть {name}: {error}")),
    };
    let mut bytes = Vec::new();
    file.take(MAX_PAYLOAD as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Не удалось прочитать {name}: {error}"))?;
    if bytes.len() > MAX_PAYLOAD {
        return Err(format!("{name} больше допустимого размера"));
    }
    match std::fs::read_to_string(dir.join("SHA256SUMS")) {
        Ok(sums) => verify_payload(&bytes, &sums, name)?,
        Err(error) if !require_checksum && error.kind() == ErrorKind::NotFound => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(format!(
                "Рядом с установщиком лежит {name}, но нет файла SHA256SUMS. Скачайте его из того же релиза на GitHub и положите рядом или уберите {name}: установщик скачает пакет сам"
            ));
        }
        Err(error) => return Err(format!("Не удалось прочитать SHA256SUMS рядом с {name}: {error}")),
    }
    Ok(Some(bytes))
}

fn payload_dir() -> (Option<PathBuf>, bool) {
    match std::env::var_os("JARVIS_SETUP_PAYLOAD") {
        Some(path) => (Some(PathBuf::from(path)), true),
        None => (
            std::env::current_exe().ok().and_then(|path| path.parent().map(Path::to_path_buf)),
            false,
        ),
    }
}

fn release_url(repo: &str) -> String {
    if VERSION == "dev" {
        format!("https://github.com/{repo}/releases/latest/download")
    } else {
        format!("https://github.com/{repo}/releases/download/v{VERSION}")
    }
}

/// Откуда брать пакет, если основной репозиторий удалён, перенесён или закрыт.
fn spare_release(url: &str, code: u16) -> Option<String> {
    (matches!(code, 404 | 410 | 451) && url == release_url(MAIN_REPO)).then(|| release_url(SPARE_REPO))
}

async fn payload(app: &Setup, arch: &str) -> Result<Vec<u8>, String> {
    payload_by_name(app, &format!("station-{arch}.zip")).await
}

async fn payload_for(app: &Setup, sp: &Speaker) -> Result<Vec<u8>, String> {
    if sp.android {
        payload_by_name(app, ANDROID_PAYLOAD).await
    } else {
        payload(app, &sp.arch).await
    }
}

async fn payload_by_name(app: &Setup, name: &str) -> Result<Vec<u8>, String> {
    let name = name.to_string();
    let (dir, explicit) = payload_dir();
    if let Some(dir) = dir {
        let local_name = name.clone();
        let local = tokio::task::spawn_blocking(move || local_payload(&dir, &local_name, !explicit))
            .await
            .map_err(|error| error.to_string())??;
        if let Some(bytes) = local {
            app.log(&format!("Использую локальную прошивку {name}"));
            return Ok(bytes);
        }
        if explicit {
            return Err(format!("В указанной папке нет {name}"));
        }
    }
    app.log("Скачиваю прошивку с GitHub…");
    let mut url = option_env!("JARVIS_SETUP_ASSETS").map_or_else(|| release_url(REPO), str::to_owned);
    let client = fetch::client(reqwest::redirect::Policy::default())?;
    let mut answer = fetch_package(app, &client, &url, &name).await;
    if let Err(fetch::Failure::Refused(status)) = &answer
        && let Some(spare) = spare_release(&url, status.as_u16())
        && let Ok(bytes) = fetch_package(app, &client, &spare, &name).await
    {
        app.log("Основной адрес на GitHub недоступен, прошивка взята у организации YaJarvis");
        (answer, url) = (Ok(bytes), spare);
    }
    let bytes = answer.map_err(|failure| package_failure(&name, failure))?;
    let sums = fetch::download(&client, &format!("{url}/SHA256SUMS"), 64 << 10, RETRY_PAUSE, |_, _| {})
        .await
        .map_err(|_| "Контрольные суммы пакета недоступны. Повторите установку")?;
    verify_payload(&bytes, &String::from_utf8_lossy(&sums), &name)?;
    Ok(bytes)
}

/// Перед новой попыткой даём связи прийти в себя.
const RETRY_PAUSE: Duration = Duration::from_secs(3);

async fn fetch_package(app: &Setup, client: &reqwest::Client, url: &str, name: &str) -> Result<Vec<u8>, fetch::Failure> {
    fetch::download(client, &format!("{url}/{name}"), MAX_PAYLOAD, RETRY_PAUSE, |have, whole| {
        app.log(&broken_link(have, whole));
    })
    .await
}

fn broken_link(have: usize, whole: Option<usize>) -> String {
    let mb = |bytes: usize| format!("{:.1}", bytes as f64 / 1048576.0).replace('.', ",");
    match whole {
        Some(whole) if have > 0 => format!("Связь с GitHub оборвалась, продолжаю с {} из {} МБ…", mb(have), mb(whole)),
        _ => "Связи с GitHub нет, пробую ещё раз…".into(),
    }
}

fn package_failure(name: &str, failure: fetch::Failure) -> String {
    match failure {
        fetch::Failure::Refused(_) => "Пакет для вашей колонки недоступен".into(),
        fetch::Failure::TooBig => "Пакет больше допустимого размера".into(),
        fetch::Failure::Broken(error) => format!(
            "Скачать {name} с GitHub не получилось, связь обрывается: {error}. Повторите установку. Не поможет: \
             скачайте {name} и SHA256SUMS со страницы релиза на GitHub (можно через VPN) и положите рядом с установщиком"
        ),
    }
}

#[cfg(test)]
mod address_tests {
    use super::*;

    #[test]
    fn only_resolve_an_omitted_ssh_port_on_a_private_address() {
        for (raw, transport, auto) in [
            ("192.168.1.50", "ssh", true),
            ("ssh://root@192.168.1.50/", "", true),
            ("192.168.1.50:22", "ssh", false),
            ("ssh://root@192.168.1.50:2222", "", false),
            ("192.168.1.50", "adb", false),
            ("ssh://192.0.2.1", "", false),
        ] {
            let conn = parse_target_str(raw, transport, "", "", "").unwrap();
            assert_eq!(conn.needs_ssh_port(raw), auto, "{raw}");
        }
    }

    #[test]
    fn accepts_default_and_custom_adb_ports_in_requests() {
        for (input, expected_port) in [
            ("192.168.1.50", DEFAULT_ADB_PORT),
            ("192.168.1.50:5555", DEFAULT_ADB_PORT),
            (" 192.168.1.50:5556 ", 5556),
            ("192.168.1.50:65535", 65535),
        ] {
            let expected = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), expected_port);
            let address: Address = serde_json::from_value(json!({"ip": input})).unwrap();
            let install: Install = serde_json::from_value(json!({"ip": input})).unwrap();
            assert_eq!(address.to_conn().unwrap(), ConnTarget::adb(expected));
            assert_eq!(install.to_conn().unwrap(), ConnTarget::adb(expected));
        }
        let ssh_url = parse_target_str("ssh://root@192.168.1.50:2222", "", "", "", "").unwrap();
        assert_eq!(
            ssh_url,
            ConnTarget {
                addr: SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 2222),
                transport: Transport::Ssh {
                    user: "root".into(),
                    key_path: String::new(),
                    password: String::new(),
                },
            }
        );
        let ssh_default_port = parse_target_str("ssh://192.168.1.50", "", "", "", "").unwrap();
        assert_eq!(ssh_default_port.addr.port(), DEFAULT_SSH_PORT);
        assert!(ssh_default_port.is_ssh());
        let ssh_explicit =
            parse_target_str("192.168.1.50", "ssh", "admin", "/tmp/k", "pw").unwrap();
        assert_eq!(ssh_explicit.addr.port(), DEFAULT_SSH_PORT);
        assert_eq!(ssh_explicit.display(), "ssh://admin@192.168.1.50:2222");
    }

    #[test]
    fn a_broken_download_says_what_to_do() {
        assert_eq!(super::broken_link(3 << 20, Some(9 << 20)), "Связь с GitHub оборвалась, продолжаю с 3,0 из 9,0 МБ…");
        assert_eq!(super::broken_link(0, None), "Связи с GitHub нет, пробую ещё раз…");
        let text = super::package_failure("station-arm64.zip", super::fetch::Failure::Broken("нет ответа".into()));
        assert!(text.contains("VPN") && text.contains("SHA256SUMS") && text.contains("рядом с установщиком"), "{text}");
    }

    #[test]
    fn package_comes_from_the_organisation_only_when_the_repository_is_gone() {
        let main = super::release_url("newfpv/YaJarvis");
        for code in [404, 410, 451] {
            assert_eq!(super::spare_release(&main, code), Some(super::release_url("YaJarvis/YaJarvis")));
        }
        for code in [200, 302, 403, 429, 500] {
            assert_eq!(super::spare_release(&main, code), None, "{code}");
        }
        // Форк и свой адрес пакетов при проверках не подменяем.
        assert_eq!(super::spare_release(&super::release_url("author/YaJarvis"), 404), None);
        assert_eq!(super::spare_release("http://127.0.0.1:8000", 404), None);
    }

    #[test]
    fn adb_connection_errors_distinguish_transport_and_authorization() {
        assert!(super::adb_connection_error("cannot connect: Connection refused").unwrap().contains("отклонила"));
        assert!(super::adb_connection_error("cannot connect: 10060").unwrap().contains("не ответил"));
        assert!(super::adb_connection_error("error: device unauthorized.").unwrap().contains("не разрешила"));
        assert!(super::adb_connection_error("error: device offline").unwrap().contains("не готова"));
        assert!(super::adb_connection_error("error: service name too long").unwrap().contains("старая версия ADB"));
        assert!(super::adb_connection_error("adb.exe: error: closed").unwrap().contains("оборвалось"));
        assert!(super::adb_connection_error("error: protocol fault (couldn't read status)").unwrap().contains("AliceBridge"));
        assert!(super::adb_connection_error("already connected to 192.168.1.2:5555").is_none());
        assert!(super::adb_connection_error("exit code: 1").is_none());
    }

    #[test]
    fn adb_error_detail_skips_daemon_noise_and_clips_long_lines() {
        assert_eq!(
            super::adb_error_detail(
                "* daemon not running; starting now at tcp:5037\n* daemon started successfully\nadb server version (41) doesn't match\nadb.exe: failed to check server version\nsecond line\n",
                "ignored stdout"
            ).as_deref(),
            Some("adb.exe: failed to check server version")
        );
        assert_eq!(
            super::adb_error_detail("* daemon started successfully\n", "  fallback detail  ").as_deref(),
            Some("fallback detail")
        );
        assert_eq!(super::adb_error_detail("", "   \n* daemon not running\n"), None);

        let long_line = "а".repeat(185);
        let clipped = super::adb_error_detail(&long_line, "").unwrap();
        assert_eq!(clipped.chars().count(), 181);
        assert!(clipped.ends_with('…'));
        assert_eq!(
            super::adb_error_detail(&"b".repeat(180), "").as_deref(),
            Some("b".repeat(180).as_str())
        );
    }

    #[test]
    fn rejects_invalid_adb_addresses() {
        for input in [
            "",
            "192.168.1.50:",
            "192.168.1.50:0",
            "192.168.1.50:65536",
            "192.168.1.50:not-a-port",
            "speaker.local:5556",
            "[::1]:5556",
            "ssh://bad user@192.168.1.50:2222",
            "ssh://192.168.1.50:0",
        ] {
            let addr: Address = serde_json::from_value(json!({"ip": input})).unwrap();
            let inst: Install = serde_json::from_value(json!({"ip": input})).unwrap();
            assert!(addr.to_conn().is_err(), "{input}");
            assert!(inst.to_conn().is_err(), "{input}");
        }
    }

    #[test]
    fn scan_keeps_connected_custom_ports_and_only_skips_known_default_ports() {
        let (known_default, connected) = adb_device_targets(concat!(
            "List of devices attached\n",
            "192.168.1.50:5556\tdevice\n",
            "192.168.1.51:5555\tdevice\n",
            "192.168.1.52:5555\toffline\n",
            "192.168.1.53:5556\tunauthorized\n",
            "emulator-5554\tdevice\n",
        ));
        assert_eq!(
            known_default,
            BTreeSet::from([Ipv4Addr::new(192, 168, 1, 51), Ipv4Addr::new(192, 168, 1, 52)])
        );
        assert_eq!(
            connected,
            [
                SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 5556),
                SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 51), DEFAULT_ADB_PORT),
            ]
        );
    }
}

#[cfg(test)]
mod payload_tests {
    use super::*;

    #[test]
    fn offline_bundle_uses_only_the_verified_local_archive() {
        let scratch = Scratch::new().unwrap();
        let dir = &scratch.0;
        let name = "station-arm64.zip";
        assert!(local_payload(dir, name, true).unwrap().is_none());
        let bytes = b"test payload";
        std::fs::write(dir.join(name), bytes).unwrap();
        let error = local_payload(dir, name, true).unwrap_err();
        assert!(error.contains("нет файла SHA256SUMS") && error.contains(&format!("уберите {name}")), "{error}");
        assert_eq!(local_payload(dir, name, false).unwrap().unwrap(), bytes);
        let digest = format!("{:x}", Sha256::digest(bytes));
        std::fs::write(dir.join("SHA256SUMS"), format!("{digest}  {name}\n")).unwrap();
        assert_eq!(local_payload(dir, name, true).unwrap().unwrap(), bytes);
        std::fs::write(dir.join(name), b"corrupt").unwrap();
        assert!(local_payload(dir, name, true).is_err());
    }

    #[test]
    fn footprint_distinguishes_flash_ram_and_existing_models() {
        let mut files = BTreeMap::from([
            ("jarvisd", 6_039_752),
            ("jarvis-supervisor", 441_992),
            ("vqe_tap-arm64.so", 5_600),
            ("vqe_tap-armhf.so", 4_648),
            ("spotcmd", 6_908),
            ("wake.bin", 175_678),
            ("oww.bin", 1_348_172),
            ("wake_oww.bin", 627_900),
            ("jarvisd.sh", 2_750),
            ("S98jarvisd", 355),
        ]);
        let clean = Footprint::from_files(&files, "armhf", &[false; 3], false);
        let update = Footprint::from_files(&files, "armhf", &[true; 3], false);
        assert_eq!(clean.flash_kib.div_ceil(1024), 10);
        assert_eq!(update.flash_kib.div_ceil(1024), 8);
        assert_eq!(clean.temp_kib, update.temp_kib);

        // Unused userland jarvis-vqe / jarvis-bio must not inflate flash or temp footprint
        let mut with_helpers = files.clone();
        with_helpers.insert("jarvis-vqe-armhf", 40_960);
        with_helpers.insert("jarvis-vqe-arm64", 36_864);
        with_helpers.insert("jarvis-bio-armhf", 32_768);
        with_helpers.insert("jarvis-bio-arm64", 28_672);
        let fp_helpers = Footprint::from_files(&with_helpers, "armhf", &[false; 3], false);
        assert_eq!(fp_helpers.flash_kib, clean.flash_kib + 40 + 32);
        assert_eq!(fp_helpers.temp_kib, clean.temp_kib + 40 + 32);

        let mut speaker = Speaker {
            userland: "armhf".into(),
            storage: Storage { flash_kib: clean.flash_kib, temp_kib: clean.temp_kib - 1, ..Default::default() },
            ..Default::default()
        };
        assert!(speaker.check_space(&files).unwrap_err().contains("/tmp"));
        speaker.storage.temp_kib = clean.temp_kib;
        assert!(speaker.check_space(&files).is_ok());
        speaker.mini1_pcm = true;
        assert!(speaker.check_space(&files).unwrap_err().contains("mini1-pcm"));
        files.insert("mini1-pcm", 1024);
        speaker.storage.flash_kib += 4;
        speaker.storage.temp_kib += 4;
        assert!(speaker.check_space(&files).is_ok());

        speaker.mini1_pcm = false;
        speaker.storage.flash_kib = clean.flash_kib - 1;
        let err_default = speaker.check_space(&files).unwrap_err();
        assert!(err_default.contains("На колонке нужно"));
        assert!(!err_default.contains("dropbear"));

        speaker.android_mode = "station1-root".into();
        let err_st1 = speaker.check_space(&files).unwrap_err();
        assert!(err_st1.contains("На колонке нужно"));
        assert!(err_st1.contains("/data/dropbear/freeze.log"));
    }
}

fn package_entries<R: Read + Seek>(
    reader: R,
    mut visit: impl FnMut(&'static str, zip::read::ZipFile<'_, R>) -> Result<(), String>,
) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(reader).map_err(|e| e.to_string())?;
    for name in REQUIRED.iter().copied().chain([
        "spotcmd",
        "mini1-pcm",
        "jarvis-vqe-armhf",
        "jarvis-vqe-arm64",
        "jarvis-bio-armhf",
        "jarvis-bio-arm64",
    ]) {
        let entry = match zip.by_name(name) {
            Ok(e) => e,
            Err(zip::result::ZipError::FileNotFound)
                if matches!(
                    name,
                    "spotcmd"
                        | "mini1-pcm"
                        | "jarvis-vqe-armhf"
                        | "jarvis-vqe-arm64"
                        | "jarvis-bio-armhf"
                        | "jarvis-bio-arm64"
                ) =>
            {
                continue;
            }
            Err(_) => return Err(format!("В пакете отсутствует {name}")),
        };
        if !entry.is_file() || entry.is_symlink() || entry.size() > jarvis_station::MAX_BINARY {
            return Err(format!("Некорректный файл {name}"));
        }
        visit(name, entry)?;
    }
    Ok(())
}

fn package_sizes<R: Read + Seek>(reader: R) -> Result<BTreeMap<&'static str, u64>, String> {
    let mut sizes = BTreeMap::new();
    package_entries(reader, |name, entry| {
        sizes.insert(name, entry.size());
        Ok(())
    })?;
    Ok(sizes)
}

fn unpack(bytes: Vec<u8>, dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut sums = BTreeMap::new();
    package_entries(Cursor::new(bytes), |name, mut entry| {
        let mut data = Vec::new();
        entry
            .by_ref()
            .take(jarvis_station::MAX_BINARY + 1)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.len() as u64 > jarvis_station::MAX_BINARY {
            return Err(format!("Слишком большой файл {name}"));
        }
        let path = dir.join(name);
        std::fs::write(&path, &data).map_err(|e| e.to_string())?;
        sums.insert(name.to_string(), format!("{:x}", Sha256::digest(&data)));
        Ok(())
    })?;
    Ok(sums)
}

fn android_package_entries<R: Read + Seek>(
    reader: R,
    mut visit: impl FnMut(&'static str, zip::read::ZipFile<'_, R>) -> Result<(), String>,
) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(reader).map_err(|e| e.to_string())?;
    for name in ANDROID_REQUIRED.iter().copied().chain(ANDROID_OPTIONAL.iter().copied()) {
        let entry = match zip.by_name(name) {
            Ok(e) => e,
            Err(zip::result::ZipError::FileNotFound) if ANDROID_OPTIONAL.contains(&name) => continue,
            Err(_) => return Err(format!("В Android-пакете отсутствует {name}")),
        };
        if !entry.is_file() || entry.is_symlink() || entry.size() > jarvis_station::MAX_BINARY {
            return Err(format!("Некорректный файл {name}"));
        }
        visit(name, entry)?;
    }
    Ok(())
}

fn android_package_sizes<R: Read + Seek>(reader: R) -> Result<BTreeMap<&'static str, u64>, String> {
    let mut sizes = BTreeMap::new();
    android_package_entries(reader, |name, entry| {
        sizes.insert(name, entry.size());
        Ok(())
    })?;
    Ok(sizes)
}

fn unpack_android(bytes: Vec<u8>, dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut sums = BTreeMap::new();
    android_package_entries(Cursor::new(bytes), |name, mut entry| {
        let mut data = Vec::new();
        entry
            .by_ref()
            .take(jarvis_station::MAX_BINARY + 1)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.len() as u64 > jarvis_station::MAX_BINARY {
            return Err(format!("Слишком большой файл {name}"));
        }
        let path = dir.join(name);
        std::fs::write(&path, &data).map_err(|e| e.to_string())?;
        sums.insert(name.to_string(), format!("{:x}", Sha256::digest(&data)));
        Ok(())
    })?;
    Ok(sums)
}

fn android_files_for_mode(mode: &str, has_aaudio: bool, has_maind: bool) -> Vec<&'static str> {
    match mode {
        "max-root" => vec![
            "jarvisd",
            "wake.bin",
            "oww.bin",
            "wake_oww.bin",
            "aaudio-sink",
            "mini1-pcm",
            "dns-stub",
            "libyandexvqe.so",
            "max-mic.sh",
            "start-max.sh",
            "stop-max.sh",
        ],
        "station1-root" => vec![
            "jarvisd",
            "wake.bin",
            "oww.bin",
            "wake_oww.bin",
            "dns-stub",
            "spotcmd",
            "android-pcm",
            "alice_mute.so",
            "ring_guard.so",
            "vqe_tap.so",
            "jarvisd.sh",
        ],
        "max-rev5" => {
            let mut list = vec![
                "jarvisd", "wake.bin", "oww.bin", "wake_oww.bin",
                "aaudio-sink", "mini1-pcm", "vqe-bridge", "max-rev5.sh",
            ];
            // На прошивках с maind ядро ищет отдельный Bionic-распознаватель команд.
            if has_maind {
                list.push("spotcmd");
            }
            list
        }
        _ => {
            let mut list = vec!["jarvisd", "wake.bin", "oww.bin", "wake_oww.bin", "dns-stub"];
            if has_aaudio {
                list.extend(["aaudio-sink", "mini1-pcm"]);
            }
            list
        }
    }
}

fn android_install_script(
    stage: &str,
    mode: &str,
    mic_on: bool,
    has_aaudio: bool,
    has_backup: bool,
    apply_seed: bool,
) -> String {
    if mode == "max-rev5" {
        let seed_block = if apply_seed {
            "cp -f \"$s/seed.json\" \"$d/seed.json\"\nchmod 600 \"$d/seed.json\""
        } else {
            ""
        };
        return format!(
            r#"set -eu
umask 077
d={ANDROID_REV5_DIR}; s={stage}
if [ -L "$d" ] || [ -L "$d/spotcmd" ] || [ -d "$d/spotcmd" ] || [ -L "$s/spotcmd" ]; then
    echo "Unsafe rev5 preview path" >&2
    exit 1
fi
mkdir -p "$d"
if [ -f "$s/spotcmd" ] && [ -f /system/vendor/quasar/maind ]; then
    chmod 700 "$s/spotcmd"
    mv -f "$s/spotcmd" "$d/spotcmd"
fi
for f in jarvisd vqe-bridge aaudio-sink mini1-pcm max-rev5.sh; do
    cp -f "$s/$f" "$d/$f.new"
    chmod 700 "$d/$f.new"
    mv -f "$d/$f.new" "$d/$f"
done
for m in wake.bin oww.bin wake_oww.bin; do
    if [ -f "$s/$m" ] && [ ! -e "$d/$m" ]; then
        cp -f "$s/$m" "$d/$m"
        chmod 600 "$d/$m"
    fi
done
{seed_block}
rm -f "$s/seed.json"
sh "$d/max-rev5.sh" --check"#
        );
    }
    let backup_block = if has_backup {
        r#"if [ -d "$s/backup" ]; then
    cp -rf "$s/backup/." "$data/"
    chmod 600 "$data/settings.json" "$data/plugins.json" "$data/restore-plugins.json" 2>/dev/null || true
    chmod 600 "$data"/plugins-data/*.json "$data"/plugins/*/data.json 2>/dev/null || true
fi"#
    } else {
        ""
    };
    let seed_block = if apply_seed {
        "cp -f \"$s/seed.json\" \"$data/seed.json\"\nchmod 600 \"$data/seed.json\""
    } else {
        ""
    };
    let audio_block = if mode == "max-root" || has_aaudio {
        r#"for f in aaudio-sink mini1-pcm; do
    if [ -f "$s/$f" ]; then
        cp -f "$s/$f" "$d/$f.new"
        chmod 755 "$d/$f.new"
        mv -f "$d/$f.new" "$d/$f"
        cp -f "$d/$f" "$data/$f.new"
        chmod 755 "$data/$f.new"
        mv -f "$data/$f.new" "$data/$f"
    fi
done"#
    } else {
        ""
    };
    let max_block = if mode == "max-root" {
        r#"cp -f "$s/libyandexvqe.so" "$d/libyandexvqe.so.new"
chmod 644 "$d/libyandexvqe.so.new"
mv -f "$d/libyandexvqe.so.new" "$d/libyandexvqe.so"
for f in max-mic.sh start-max.sh stop-max.sh; do
    cp -f "$s/$f" "$d/$f.new"
    chmod 755 "$d/$f.new"
    mv -f "$d/$f.new" "$d/$f"
done"#
    } else {
        ""
    };
    let station1_block = if mode == "station1-root" {
        r#"if [ -f "$s/spotcmd" ]; then
    cp -f "$s/spotcmd" "$data/spotcmd.new"
    chmod 755 "$data/spotcmd.new"
    mv -f "$data/spotcmd.new" "$data/spotcmd"
fi
# Проигрыватель через OpenSL ES: aplay и AAudio на Android 6 нет, а ядро ищет его под именем mini1-pcm.
if [ -f "$s/android-pcm" ]; then
    cp -f "$s/android-pcm" "$data/mini1-pcm.new"
    chmod 755 "$data/mini1-pcm.new"
    mv -f "$data/mini1-pcm.new" "$data/mini1-pcm"
fi"#
    } else {
        ""
    };
    let quiet_block = if mode == "station1-root" {
        r#"tap_changed=0
old_tap=""
new_tap=""
if [ -f "$s/vqe_tap.so" ]; then
    if [ -x /system/bin/busybox-smp ]; then
        new_tap=$(/system/bin/busybox-smp sha256sum "$s/vqe_tap.so" | /system/bin/busybox-smp awk '{print $1}')
        [ -f "$data/vqe_tap.so" ] && old_tap=$(/system/bin/busybox-smp sha256sum "$data/vqe_tap.so" | /system/bin/busybox-smp awk '{print $1}')
    else
        new_tap=$(sha256sum "$s/vqe_tap.so" | awk '{print $1}')
        [ -f "$data/vqe_tap.so" ] && old_tap=$(sha256sum "$data/vqe_tap.so" | awk '{print $1}')
    fi
    if [ -n "$new_tap" ] && [ "$new_tap" != "$old_tap" ]; then
        tap_changed=1
    fi
fi
for f in alice_mute.so ring_guard.so vqe_tap.so; do
    [ -f "$s/$f" ] || continue
    cp -f "$s/$f" "$data/$f.new"
    chmod 644 "$data/$f.new"
    mv -f "$data/$f.new" "$data/$f"
done
if [ -f "$s/jarvisd.sh" ] && [ -x /system/bin/busybox-smp ]; then
    /system/bin/sh -n "$s/jarvisd.sh"
    cp -f "$s/jarvisd.sh" "$data/jarvisd.sh.new"
    chmod 755 "$data/jarvisd.sh.new"
    mv -f "$data/jarvisd.sh.new" "$data/jarvisd.sh"
    if [ ! -e "$data/jarvisd" ]; then ln -s "$d/jarvisd" "$data/jarvisd"; fi
    touch "$data/.station1"
    rm -f "$data/disabled"
    /system/bin/sh "$data/jarvisd.sh" enable-boot || echo YJ_BOOT_UNAVAILABLE
else
    echo YJ_BOOT_UNAVAILABLE
fi
if [ -x "$data/jarvisd.sh" ] && [ -f "$data/.station1" ]; then
    /system/bin/sh "$data/jarvisd.sh" stop
fi"#
    } else {
        ""
    };
    let mic_block = if mode == "max-root" && mic_on {
        "sh \"$d/max-mic.sh\" on"
    } else {
        ""
    };
    format!(
        r#"set -eu
d={ANDROID_ROOT_DIR}; data="$d/data"; s={stage}
[ ! -L "$d" ] && [ ! -L "$data" ] || exit 1
{ANDROID_PROCESS_SH}
{ANDROID_CHECK_CONFLICT}
mkdir -p "$data"
chmod 755 "$d" "$data"
tap_changed=0
if [ -x /system/bin/busybox-smp ]; then
    awk() {{ /system/bin/busybox-smp awk "$@"; }}
fi
if [ ! -x /system/bin/busybox-smp ]; then
    mkdir -p /tmp/jarvisd
    chmod 755 /tmp/jarvisd
fi
if [ -f "$d/jarvisd" ]; then
    cp -f "$d/jarvisd" "$d/jarvisd.prev"
fi
cp -f "$s/jarvisd" "$d/jarvisd.new"
chmod 755 "$d/jarvisd.new"
mv -f "$d/jarvisd.new" "$d/jarvisd"
cp -f "$s/dns-stub" "$d/dns-stub.new"
chmod 755 "$d/dns-stub.new"
mv -f "$d/dns-stub.new" "$d/dns-stub"
for m in wake.bin oww.bin wake_oww.bin; do
    if [ -f "$s/$m" ] && [ ! -e "$data/$m" ]; then
        cp -f "$s/$m" "$data/$m"
        chmod 644 "$data/$m"
    fi
done
{audio_block}
{max_block}
{station1_block}
{quiet_block}
{backup_block}
{seed_block}
rm -f "$s/seed.json"
stop_jarvis_process dns-stub
dns1=""
for n in 1 2 3 4; do
    v=$(getprop "net.dns$n" 2>/dev/null || true)
    case "$v" in ''|*[!0-9.]*) ;; *.*.*.*) dns1="$v"; break ;; esac
done
if [ -z "$dns1" ]; then
    dns1=$(ip route show default 2>/dev/null | awk '{{for (i=1;i<=NF;i++) if ($i=="via") {{print $(i+1); exit}}}}' || true)
fi
case "$dns1" in ''|*[!0-9.]*) dns1="1.1.1.1" ;; *.*.*.*) ;; *) dns1="1.1.1.1" ;; esac
if [ "$dns1" = "1.1.1.1" ]; then dns2="8.8.8.8"; else dns2="1.1.1.1"; fi
setsid "$d/dns-stub" "$dns1" "$dns2" </dev/null >>"$d/dns-stub.log" 2>&1 &
sleep 1
{mic_block}
stop_jarvis_process jarvisd
if [ -f "$data/.station1" ] && [ -x "$data/jarvisd.sh" ]; then
    /system/bin/sh "$data/jarvisd.sh" mic-on || true
    /system/bin/sh "$data/jarvisd.sh" start
else
    setsid "$d/jarvisd" -data "$data" </dev/null >>"$d/jarvisd.log" 2>&1 &
fi
sync
if [ "${{tap_changed:-0}}" = 1 ]; then
    printf '%s\n' '{TAP_CHANGED}'
fi"#
    )
}

async fn install_on(app: &Setup, input: Install) -> Result<String, String> {
    let conn = input.to_conn()?;
    let backup = if input.backup_id.is_empty() {
        None
    } else {
        Some(get_staged_backup(app, &input.backup_id)?)
    };
    app.log("Подключаюсь к выбранной колонке…");
    let mut sp = app.inspect_conn(&conn).await?;
    if !sp.problems.is_empty() {
        return Err(sp.problems.join(". "));
    }
    let rev5_preview = sp.android && sp.android_mode == "max-rev5";
    if !rev5_preview {
        if backup.is_none()
            && (sp.installed.is_empty() || !input.password.is_empty())
            && !(6..=72).contains(&input.password.len())
        {
            return Err("Пароль панели должен содержать от 6 до 72 байт".into());
        }
        if backup.is_some()
            && !input.password.is_empty()
            && !(6..=72).contains(&input.password.len())
        {
            return Err("Пароль панели должен содержать от 6 до 72 байт".into());
        }
    } else if !input.password.is_empty() && !(6..=72).contains(&input.password.len()) {
        return Err("Пароль панели должен содержать от 6 до 72 байт".into());
    }
    if sp.android {
        app.log(&format!("Обнаружена Android-колонка ({}, режим {})", sp.arch, sp.android_mode));
        let bytes = payload_for(app, &sp).await?;
        let files = android_package_sizes(Cursor::new(&bytes))?;
        sp.check_space(&files)?;
        if let Some(need) = sp.need_mb {
            app.log(&format!("Проверено место на колонке. Пакету нужно до {need} МиБ"));
        }
        let temp = Scratch::new()?;
        let sums = unpack_android(bytes, &temp.0)?;
        let stage = format!("{ANDROID_STAGE}-{}", token()?);
        app.conn_shell(&conn, &format!("umask 077; mkdir -p {stage}"), sp.su_bin.as_deref())
            .await?;
        let result = stage_install_android(app, &conn, input, &sp, &stage, &temp.0, &sums, backup.as_ref()).await;
        let _ = app.conn_shell(&conn, &format!("rm -rf {stage}"), sp.su_bin.as_deref()).await;
        return result;
    }
    let target = conn.addr;
    app.log(&format!("Определена архитектура колонки: {}", sp.arch));
    let bytes = payload_for(app, &sp).await?;
    let files = package_sizes(Cursor::new(&bytes))?;
    sp.check_space(&files)?;
    if let Some(need) = sp.need_mb {
        app.log(&format!("Проверено место на колонке. Пакету нужно до {need} МиБ на флеше"));
    }
    let temp = Scratch::new()?;
    let sums = unpack(bytes, &temp.0)?;
    let stage = format!("{STAGE}-{}", token()?);
    app.shell(target, &format!("umask 077; mkdir {stage}")).await?;
    let result = stage_install(app, input, &sp, &stage, &temp.0, &sums, backup.as_ref()).await;
    let _ = app.shell(target, &format!("rm -rf {stage}")).await;
    result
}

async fn run_script_conn(
    app: &Setup,
    conn: &ConnTarget,
    su_bin: Option<&str>,
    stage: &str,
    temp: &Path,
    name: &str,
    script: &str,
) -> Result<String, String> {
    let unix = normalize_sh_script(script);
    let local = temp.join(name);
    jarvis_station::atomic(&local, unix.as_bytes()).map_err(|e| e.to_string())?;
    let remote = format!("{stage}/{name}");
    app.conn_push(conn, &local, &remote).await?;
    let cmd = script_exec_command(stage, name);
    app.conn_shell(conn, &cmd, su_bin).await
}

async fn stage_install_android(
    app: &Setup,
    conn: &ConnTarget,
    input: Install,
    sp: &Speaker,
    stage: &str,
    temp: &Path,
    sums: &BTreeMap<String, String>,
    backup: Option<&StagedBackup>,
) -> Result<String, String> {
    let wanted = android_files_for_mode(&sp.android_mode, sp.has_aaudio, sp.has_maind);
    if sp.android_mode == "station1-root" && !sums.contains_key("android-pcm") {
        app.log("В пакете нет android-pcm: на Станции 1 не будет голоса и музыки Джарвиса");
    }
    for name in wanted {
        let Some(digest) = sums.get(name) else {
            continue;
        };
        app.log(&format!("Копирую {name}"));
        app.conn_push(conn, &temp.join(name), &format!("{stage}/{name}"))
            .await?;
        // Android 6 (Станция 1): в toolbox нет sha256sum, busybox-smp даёт его без временных /usr/bin.
        let sum = format!(
            "if [ -x /system/bin/busybox-smp ]; then /system/bin/busybox-smp sha256sum {stage}/{name}; else sha256sum {stage}/{name}; fi"
        );
        let actual = app.conn_shell(conn, &sum, sp.su_bin.as_deref()).await?;
        if actual.split_whitespace().next() != Some(digest.as_str()) {
            return Err(format!("Файл {name} повреждён при передаче"));
        }
    }
    app.conn_shell(conn, &format!("chmod 755 {stage}/jarvisd"), sp.su_bin.as_deref())
        .await?;
    let image = app
        .conn_shell(conn, &format!("{stage}/jarvisd core-info"), sp.su_bin.as_deref())
        .await?;
    let image: jarvis_station::Image =
        serde_json::from_str(&image).map_err(|_| "Колонка не запускает Rust-сборку")?;
    if image.format != jarvis_station::IDENTITY || image.arch != "arm64" {
        return Err("Архитектура сборки не совпадает".into());
    }
    let apply_seed = !input.password.is_empty() || !input.timezone.is_empty() || (sp.installed.is_empty() && sp.android_mode != "max-rev5");
    if apply_seed {
        let password_hash = if input.password.is_empty() {
            String::new()
        } else {
            bcrypt::hash(input.password, 10).map_err(|e| e.to_string())?
        };
        let seed = temp.join("seed.json");
        jarvis_station::atomic(
            &seed,
            json!({"password_hash": password_hash, "timezone": input.timezone})
                .to_string()
                .as_bytes(),
        )
        .map_err(|e| e.to_string())?;
        app.conn_push(conn, &seed, &format!("{stage}/seed.json")).await?;
        app.conn_shell(conn, &format!("chmod 600 {stage}/seed.json"), sp.su_bin.as_deref())
            .await?;
    }
    if let Some(backup) = backup
        && sp.android_mode != "max-rev5"
    {
        stage_backup_files_conn(
            app,
            conn,
            sp.su_bin.as_deref(),
            "/data/local/jarvis/data",
            stage,
            temp,
            backup,
        )
        .await?;
    }
    let mic_on = sp.android_mode == "max-root" && sp.android_mic_ready && !input.android_no_mic;
    app.log(if sp.android_mode == "max-rev5" {
        "Размещаю превью-сборку в /data/local/tmp/yj-rev5…"
    } else {
        "Устанавливаю и запускаю YaJarvis на Android…"
    });
    let script = android_install_script(
        stage,
        &sp.android_mode,
        mic_on,
        sp.has_aaudio,
        backup.is_some() && sp.android_mode != "max-rev5",
        apply_seed,
    );
    let output = run_script_conn(
        app,
        conn,
        sp.su_bin.as_deref(),
        stage,
        temp,
        "android-install.sh",
        &script,
    )
    .await?;
    check_android_conflict(&output)?;
    if output.lines().any(|line| line.trim() == "YJ_BOOT_UNAVAILABLE") {
        let msg = "Автозапуск Станции 1 недоступен. Проверьте busybox-smp и /data/dropbear/start.sh. Режим без Алисы не включён.";
        app.log(msg);
        app.job.lock().unwrap().warning = msg.into();
    }
    if sp.android_mode == "max-rev5" {
        app.job.lock().unwrap().warning = format!(
            "Превью без root установлено в {ANDROID_REV5_DIR}. Чтобы открыть панель: adb forward tcp:18081 tcp:8081 и sh {ANDROID_REV5_DIR}/max-rev5.sh --panel (или --voice)."
        );
        app.log("Готово. Превью-файлы проверены на колонке");
        return Ok(String::new());
    }
    if sp.android_mode == "max-root" && !mic_on {
        app.job.lock().unwrap().warning =
            "Панель запущена без перехвата микрофона (режим --no-mic или неподдерживаемая сборка прошивки).".into();
    }
    wait_android_panel(app, conn, sp, &image.version, false).await
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn wrap_shell_v1(script: &str) -> String {
    let unix = normalize_sh_script(script);
    let body = unix.trim_end_matches('\n');
    format!("(\n{body}\n)\nprintf '\\n__YJ_RC__=%s\\n' \"$?\"")
}

fn parse_shell_v1_output(raw: &str) -> Result<String, (i32, String)> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = normalized.lines().collect();
    let Some(pos) = lines.iter().rposition(|l| l.starts_with("__YJ_RC__=")) else {
        return Err((-1, normalized.trim().to_owned()));
    };
    let rc_str = lines[pos].strip_prefix("__YJ_RC__=").unwrap_or("").trim();
    let rc: i32 = rc_str.parse().map_err(|_| (-1, normalized.trim().to_owned()))?;
    lines.remove(pos);
    let body = lines.join("\n").trim().to_owned();
    if rc == 0 {
        Ok(body)
    } else {
        Err((rc, body))
    }
}

fn normalize_sh_script(script: &str) -> String {
    script.replace("\r\n", "\n")
}

fn script_exec_command(stage: &str, name: &str) -> String {
    format!("sh {stage}/{name}")
}

async fn run_script(
    app: &Setup,
    target: SocketAddrV4,
    stage: &str,
    temp: &Path,
    name: &str,
    script: &str,
) -> Result<String, String> {
    let unix = normalize_sh_script(script);
    let local = temp.join(name);
    jarvis_station::atomic(&local, unix.as_bytes()).map_err(|e| e.to_string())?;
    app.push(target, &local, &format!("{stage}/{name}")).await?;
    app.shell(target, &script_exec_command(stage, name)).await
}

async fn stage_backup_files_conn(
    app: &Setup,
    conn: &ConnTarget,
    su_bin: Option<&str>,
    remote_data_dir: &str,
    stage: &str,
    temp: &Path,
    backup: &StagedBackup,
) -> Result<(), String> {
    app.log(&format!(
        "Переношу бэкап ({} файлов, от версии {})…",
        backup.files.len(),
        backup.manifest.app_version
    ));
    let local_root = temp.join("backup");
    let old_root = temp.join("backup-old");
    std::fs::create_dir_all(&local_root).map_err(|e| e.to_string())?;
    let mut dirs = BTreeSet::new();
    let mut files_to_push: Vec<(String, PathBuf)> = Vec::with_capacity(backup.files.len() + 1);
    for (rel, data) in &backup.files {
        let local = local_root.join(rel);
        if let Some(parent) = local.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let data = prepare_restore_bytes_conn(
            app,
            conn,
            remote_data_dir,
            rel,
            data,
            backup.manifest.secrets_included,
            &old_root,
        )
        .await;
        let Some(data) = data else { continue };
        std::fs::write(&local, &data).map_err(|e| e.to_string())?;
        if let Some((parent_rel, _)) = rel.rsplit_once('/') {
            dirs.insert(format!("{stage}/backup/{parent_rel}"));
        }
        files_to_push.push((format!("{stage}/backup/{rel}"), local));
    }
    let pending = pending_rust_plugins(&backup.manifest);
    if !pending.is_empty() {
        let data = serde_json::to_vec_pretty(&pending).map_err(|e| e.to_string())?;
        let local = local_root.join(RESTORE_PLUGINS_FILE);
        std::fs::write(&local, data).map_err(|e| e.to_string())?;
        files_to_push.push((format!("{stage}/backup/{RESTORE_PLUGINS_FILE}"), local));
    }

    let mut mkdir_script = format!("set -eu\numask 077\nmkdir -p {}\n", sh_quote(&format!("{stage}/backup")));
    for dir in dirs {
        mkdir_script.push_str(&format!("mkdir -p {}\n", sh_quote(&dir)));
    }
    run_script_conn(app, conn, su_bin, stage, temp, "mkdir.sh", &mkdir_script).await?;

    for (remote, local) in files_to_push {
        app.conn_push(conn, &local, &remote).await?;
    }
    Ok(())
}

async fn restore_on(
    app: &Setup,
    conn: &ConnTarget,
    backup: StagedBackup,
) -> Result<String, String> {
    app.log("Подключаюсь к выбранной колонке…");
    let speaker = app.inspect_conn(conn).await?;
    if !speaker.root {
        return Err("Для восстановления бэкапа нужен root-доступ".into());
    }
    if speaker.installed.is_empty() {
        return Err("Сначала установите Джарвиса на колонку".into());
    }
    let temp = Scratch::new()?;
    if speaker.android {
        let stage = format!("{ANDROID_STAGE}-{}", token()?);
        app.conn_shell(conn, &format!("umask 077; mkdir -p {stage}"), speaker.su_bin.as_deref())
            .await?;
        let result = stage_restore_android(app, conn, &speaker, &stage, &temp.0, &backup).await;
        let _ = app.conn_shell(conn, &format!("rm -rf {stage}"), speaker.su_bin.as_deref()).await;
        return result;
    }
    let stage = format!("{STAGE}-{}", token()?);
    app.shell(conn.addr, &format!("umask 077; mkdir {stage}")).await?;
    let result = stage_restore(app, conn.addr, &stage, &temp.0, &backup).await;
    let _ = app.shell(conn.addr, &format!("rm -rf {stage}")).await;
    result
}

fn android_restore_script(stage: &str) -> String {
    format!(
        r#"set -eu
{ANDROID_PROCESS_SH}
{ANDROID_CHECK_CONFLICT}
d={ANDROID_ROOT_DIR}; data="$d/data"; s={stage}
if [ -f "$data/.station1" ] && [ -x "$data/jarvisd.sh" ]; then
    /system/bin/sh "$data/jarvisd.sh" stop
fi
stop_jarvis_process jarvisd
cp -rf "$s/backup/." "$data/"
chmod 600 "$data/settings.json" "$data/plugins.json" "$data/restore-plugins.json" 2>/dev/null || true
chmod 600 "$data"/plugins-data/*.json "$data"/plugins/*/data.json 2>/dev/null || true
sync
if [ -f "$data/.station1" ] && [ -x "$data/jarvisd.sh" ]; then
    /system/bin/sh "$data/jarvisd.sh" start
else
    setsid "$d/jarvisd" -data "$data" </dev/null >>"$d/jarvisd.log" 2>&1 &
fi"#
    )
}

async fn stage_restore_android(
    app: &Setup,
    conn: &ConnTarget,
    speaker: &Speaker,
    stage: &str,
    temp: &Path,
    backup: &StagedBackup,
) -> Result<String, String> {
    let su_bin = speaker.su_bin.as_deref();
    stage_backup_files_conn(app, conn, su_bin, "/data/local/jarvis/data", stage, temp, backup).await?;
    app.log("Применяю данные на Android-колонке…");
    let script = android_restore_script(stage);
    let output = run_script_conn(app, conn, su_bin, stage, temp, "restore-android.sh", &script).await?;
    check_android_conflict(&output)?;
    wait_android_panel(app, conn, speaker, &speaker.installed, true).await
}

async fn wait_android_panel(
    app: &Setup,
    conn: &ConnTarget,
    sp: &Speaker,
    version: &str,
    restoring: bool,
) -> Result<String, String> {
    let ip = *conn.addr.ip();
    if app.skip_panel_check {
        app.job.lock().unwrap().panel_check_skipped = true;
        app.log("Готово. Проверка панели с компьютера пропущена");
        return Ok(String::new());
    }
    app.log("Проверяю запуск панели…");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|e| e.to_string())?;
    let limit = Duration::from_secs(if restoring { 25 } else { 35 });
    let start = tokio::time::Instant::now();
    while start.elapsed() < limit {
        if let Some((port, status)) = probe_panel_health(&client, ip, PANEL_PORTS, None, Some(version)).await {
            app.log(&panel_port_log(port, false));
            if let Some(boot_id) = status["boot_id"].as_str().filter(|s| !s.is_empty()) {
                app.job.lock().unwrap().boot_id = boot_id.to_string();
            }
            if !restoring && sp.android_mode == "station1-root" {
                let mut mic_online = status["mic"].as_bool();
                if mic_online != Some(true) {
                    app.log("Проверяю подключение микрофона Станции 1…");
                    for _ in 0..15 {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        if let Ok(resp) = client.get(format!("http://{ip}:{port}/healthz")).send().await
                            && let Ok(next_status) = resp.json::<Value>().await
                        {
                            mic_online = next_status["mic"].as_bool();
                            if mic_online == Some(true) {
                                break;
                            }
                        }
                    }
                }
                let vqe_state = station1_voice_vqe_state(app, conn, sp.su_bin.as_deref()).await;
                if let Some(reason) = station1_reboot_reason(&vqe_state, mic_online) {
                    app.log(&format!("Внимание: {reason}"));
                    let mut job = app.job.lock().unwrap();
                    job.reboot_needed = true;
                    job.reboot_reason = reason.into();
                    job.adb_address = conn.display();
                    job.reboot_conn = Some(conn.clone());
                    job.reboot_su = sp.su_bin.clone();
                }
            }
            app.log(if restoring { "Готово. Бэкап восстановлен" } else { "Готово. Панель Джарвиса отвечает" });
            return Ok(format!("http://{ip}:{port}/"));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Err(format!("Панель YaJarvis {version} не ответила на портах 8080, 8088, 8081 и 8090. Проверьте журнал /dev/jarvisd/jarvisd.log на Станции 1 или /data/local/jarvis/jarvisd.log на Максе."))
}

async fn stage_backup_files(
    app: &Setup,
    target: SocketAddrV4,
    stage: &str,
    temp: &Path,
    backup: &StagedBackup,
) -> Result<(), String> {
    stage_backup_files_conn(
        app,
        &ConnTarget::adb(target),
        None,
        "/data/opt/jarvisd",
        stage,
        temp,
        backup,
    )
    .await
}

fn is_sensitive_restore_json(rel: &str) -> bool {
    matches!(rel, "settings.json" | "plugins.json" | "chatgpt-chat.json")
        || (rel.starts_with("plugins-data/") && rel.ends_with(".json"))
        || (rel.starts_with("plugins/") && rel.ends_with(".json"))
}

async fn prepare_restore_bytes_conn(
    app: &Setup,
    conn: &ConnTarget,
    remote_data_dir: &str,
    rel: &str,
    data: &[u8],
    secrets_included: bool,
    old_root: &Path,
) -> Option<Vec<u8>> {
    let manifest = rel.starts_with("plugins/") && rel.split('/').count() == 3 && rel.ends_with("/plugin.json");
    if !rel.ends_with(".json") || manifest {
        return Some(data.to_vec());
    }
    let mut incoming: Value = match serde_json::from_slice(data) {
        Ok(value) => value,
        Err(_) if is_sensitive_restore_json(rel) => {
            app.log(&format!("Бэкап: {rel} пропущен: не JSON"));
            return None;
        }
        Err(_) => return Some(data.to_vec()),
    };
    let old_local = old_root.join(rel);
    if let Some(parent) = old_local.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let local = if app
        .conn_pull(conn, &format!("{remote_data_dir}/{rel}"), &old_local)
        .await
        .is_ok()
    {
        std::fs::read(&old_local)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    if secrets_included {
        jarvis_station::secrets::keep_local_when_secrets_empty(&local, &mut incoming);
    } else {
        jarvis_station::secrets::preserve_secrets(&local, &mut incoming);
    }
    if rel == "settings.json" {
        jarvis_station::secrets::keep_local_backup_setting(&local, &mut incoming);
    }
    match serde_json::to_vec_pretty(&incoming) {
        Ok(bytes) => Some(bytes),
        Err(error) => {
            app.log(&format!("Бэкап: {rel} пропущен: {error}"));
            None
        }
    }
}

async fn stage_restore(
    app: &Setup,
    target: SocketAddrV4,
    stage: &str,
    temp: &Path,
    backup: &StagedBackup,
) -> Result<String, String> {
    stage_backup_files(app, target, stage, temp, backup).await?;
    app.log("Применяю данные на колонке…");
    let script = format!(
        r#"set -eu
d=/data/opt/jarvisd; s={stage}
{STOP_OLD_JARVIS_SH}
cp -rf "$s/backup/." "$d/"
chmod 600 "$d/settings.json" "$d/plugins.json" "$d/restore-plugins.json" 2>/dev/null || true
chmod 600 "$d"/plugins-data/*.json "$d"/plugins/*/data.json 2>/dev/null || true
sync
"$d/jarvisd.sh" start"#
    );
    run_script(app, target, stage, temp, "restore.sh", &script).await?;
    let mut port = 8080u16;
    let mut url = format!("http://{}:{port}/", target.ip());
    if app.skip_panel_check {
        app.job.lock().unwrap().panel_check_skipped = true;
        app.log("Готово. Бэкап применён (проверка по HTTP пропущена)");
        return Ok(String::new());
    }
    app.log("Проверяю запуск панели…");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()
        .map_err(|e| e.to_string())?;
    for _ in 0..25 {
        if let Some(detected) = read_panel_port(app, target).await
            && detected != port
        {
            port = detected;
            url = format!("http://{}:{port}/", target.ip());
            app.log(&panel_port_log(port, true));
        }
        if let Ok(response) = client.get(format!("{url}healthz")).send().await
            && response
                .json::<Value>()
                .await
                .is_ok_and(|status| status["ready"] == true)
        {
            app.log("Готово. Бэкап восстановлен");
            return Ok(url);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Err("Панель не ответила после восстановления бэкапа".into())
}

async fn stage_install(
    app: &Setup,
    input: Install,
    sp: &Speaker,
    stage: &str,
    temp: &Path,
    sums: &BTreeMap<String, String>,
    backup: Option<&StagedBackup>,
) -> Result<String, String> {
    let target = input.to_conn()?.addr;
    let wanted_vqe = format!("jarvis-vqe-{}", sp.userland);
    let wanted_bio = format!("jarvis-bio-{}", sp.userland);
    for (name, digest) in sums {
        if name == "mini1-pcm" && !sp.mini1_pcm {
            continue;
        }
        if matches!(name.as_str(), "jarvis-vqe-armhf" | "jarvis-vqe-arm64") && name != &wanted_vqe {
            continue;
        }
        if matches!(name.as_str(), "jarvis-bio-armhf" | "jarvis-bio-arm64") && name != &wanted_bio {
            continue;
        }
        app.log(&format!("Копирую {name}"));
        app.push(target, &temp.join(name), &format!("{stage}/{name}"))
            .await?;
        let actual = app.shell(target, &format!("sha256sum {stage}/{name}")).await?;
        if actual.split_whitespace().next() != Some(digest.as_str()) {
            return Err(format!("Файл {name} повреждён при передаче"));
        }
    }
    app.shell(
        target,
        &format!("chmod 700 {stage}/jarvisd {stage}/jarvis-supervisor"),
    )
    .await?;
    let image = app.shell(target, &format!("{stage}/jarvisd core-info")).await?;
    let image: jarvis_station::Image =
        serde_json::from_str(&image).map_err(|_| "Колонка не запускает Rust-сборку")?;
    if image.format != jarvis_station::IDENTITY || image.arch != sp.arch {
        return Err("Архитектура сборки не совпадает".into());
    }
    let mut required = std::collections::BTreeSet::new();
    if !sp.installed.is_empty() {
        let manifests = app.shell(target, r#"printf '['; comma=; for f in /data/opt/jarvisd/plugins/*/plugin.json; do if [ -f "$f" ]; then printf '%s' "$comma"; cat "$f"; comma=,; fi; done; printf ']'"#).await?;
        let manifests: Vec<Value> = serde_json::from_str(&manifests)
            .map_err(|_| "Не удалось проверить установленные модули")?;
        required.extend(
            manifests
                .iter()
                .filter(|m| m["kind"] == "module")
                .filter_map(|m| m["id"].as_str().map(str::to_owned)),
        );
    }
    let shipped: std::collections::BTreeSet<_> = image.modules.iter().cloned().collect();
    if !required.is_subset(&shipped) || (!sp.installed.is_empty() && required != shipped) {
        return Err("Для этого пакета сначала удалите прежнюю версию. Затем поставьте нужные плагины в панели.".into());
    }
    for id in &image.modules {
        if !(2..=32).contains(&id.len())
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err("Неверный идентификатор модуля в пакете".into());
        }
        let manifest = app
            .shell(target, &format!("{stage}/jarvisd module-manifest {id}"))
            .await?;
        let filename = format!("module-{id}.json");
        let path = temp.join(&filename);
        tokio::fs::write(&path, manifest)
            .await
            .map_err(|e| e.to_string())?;
        app.push(target, &path, &format!("{stage}/{filename}")).await?;
    }
    let password_hash = if input.password.is_empty() {
        String::new()
    } else {
        bcrypt::hash(input.password, 10).map_err(|e| e.to_string())?
    };
    let seed = temp.join("seed.json");
    jarvis_station::atomic(&seed, json!({"password_hash":password_hash,"timezone":input.timezone}).to_string().as_bytes()).map_err(|e| e.to_string())?;
    app.push(target, &seed, &format!("{stage}/seed.json")).await?;
    if let Some(backup) = backup {
        stage_backup_files(app, target, stage, temp, backup).await?;
    }
    app.shell(
        target,
        &format!(
            "chmod 700 {stage}/jarvisd {stage}/jarvis-supervisor; chmod 600 {stage}/seed.json"
        ),
    )
    .await?;
    app.log("Добавляю автозапуск…");
    let script = install_script(stage, &sp.userland, &sums["jarvisd"], &image.version, backup.is_some())?;
    let output = run_script(app, target, stage, temp, "install.sh", &script).await?;
    let manual_autostart = output.lines().any(|line| line.trim() == AUTOSTART_MANUAL);
    let tap_changed = output.lines().any(|line| line.trim() == TAP_CHANGED);
    if manual_autostart {
        app.log("Скрипт для ручной настройки автозапуска сохранён в /data/opt/jarvisd/S98jarvisd");
    }
    let mut port = 8080u16;
    let mut url = format!("http://{}:{port}/", target.ip());
    let client = if app.skip_panel_check {
        app.log("Проверяю завершение установки по ADB…");
        None
    } else {
        app.log("Проверяю запуск панели…");
        Some(
            reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .no_proxy()
                .build()
                .map_err(|e| e.to_string())?,
        )
    };
    for _ in 0..35 {
        if let Some(detected) = read_panel_port(app, target).await
            && detected != port
        {
            port = detected;
            url = format!("http://{}:{port}/", target.ip());
            app.log(&panel_port_log(port, false));
        }
        let mut mic_online = None;
        let mut boot_id = String::new();
        let panel_ready = match &client {
            Some(client) => match client.get(format!("{url}healthz")).send().await {
                Ok(response) => response.json::<Value>().await.is_ok_and(|status| {
                    mic_online = status["mic"].as_bool();
                    boot_id = status["boot_id"].as_str().unwrap_or("").to_string();
                    status["version"] == image.version && status["ready"] == true
                }),
                Err(_) => false,
            },
            None => true,
        };
        if panel_ready
            && app
                .shell(
                    target,
                    concat!(
                        "test ! -e /data/opt/jarvisd/update-rust.json",
                        " && test ! -e /data/opt/jarvisd/update-rust.error",
                    ),
                )
                .await
                .is_ok()
        {
            if let Some(client) = &client
                && mic_online == Some(false)
            {
                for _ in 0..4 {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if let Ok(resp) = client.get(format!("{url}healthz")).send().await
                        && let Ok(status) = resp.json::<Value>().await
                    {
                        mic_online = status["mic"].as_bool();
                        if mic_online == Some(true) {
                            break;
                        }
                    }
                }
            }
            let vqe_state = voice_daemon_vqe_state(app, target).await;
            if let Some(reason) = reboot_reason_for_mic(tap_changed, &vqe_state, mic_online) {
                app.log(&format!("Внимание: {reason}"));
                let mut job = app.job.lock().unwrap();
                job.reboot_needed = true;
                job.reboot_reason = reason.into();
                job.adb_address = target.to_string();
            }
            if manual_autostart {
                app.job.lock().unwrap().warning = concat!(
                    "Автозапуск не удалось записать в прошивку. ",
                    "Настройте запуск /data/opt/jarvisd/S98jarvisd start до запуска Quasar ",
                    "и перезагрузите колонку.",
                )
                .into();
            }
            if app.skip_panel_check {
                app.job.lock().unwrap().panel_check_skipped = true;
                app.log("Готово. Проверка панели с компьютера пропущена");
                return Ok(String::new());
            }
            if !boot_id.is_empty() {
                app.job.lock().unwrap().boot_id = boot_id;
            }
            app.log("Готово. Панель Джарвиса отвечает");
            return Ok(url);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if app.skip_panel_check {
        return Err("Колонка не подтвердила завершение установки по ADB".into());
    }
    Err("Панель новой сборки не ответила. Служба вернёт предыдущую версию, если она была установлена".into())
}

fn parse_panel_port(raw: &str) -> Option<u16> {
    raw.trim().parse::<u16>().ok().filter(|&p| p > 0)
}

fn panel_port_log(port: u16, restoring: bool) -> String {
    if port == 8080 {
        if restoring {
            "Проверяю панель на порту 8080…".into()
        } else {
            "Панель открыта на порту 8080".into()
        }
    } else if restoring {
        format!("Порт 8080 занят на колонке, проверяю панель на порту {port}…")
    } else {
        format!("Порт 8080 занят на колонке, панель открыта на порту {port}")
    }
}

async fn read_panel_port(app: &Setup, target: SocketAddrV4) -> Option<u16> {
    app.shell(target, "cat /tmp/jarvisd/port 2>/dev/null || true")
        .await
        .ok()
        .and_then(|s| parse_panel_port(&s))
}

async fn probe_panel_health(
    client: &reqwest::Client,
    ip: Ipv4Addr,
    ports: &[u16],
    old_boot_id: Option<&str>,
    version: Option<&str>,
) -> Option<(u16, Value)> {
    for &port in ports {
        let url = format!("http://{ip}:{port}/healthz");
        let Ok(response) = client.get(url).send().await else {
            continue;
        };
        if !response.status().is_success() {
            continue;
        }
        let Ok(status) = response.json::<Value>().await else {
            continue;
        };
        if status["ready"] != true || !status["version"].is_string()
            || version.is_some_and(|expected| status["version"] != expected)
        {
            continue;
        }
        if let Some(old) = old_boot_id.filter(|s| !s.is_empty())
            && status["boot_id"].as_str().is_some_and(|cur| cur == old)
        {
            continue;
        }
        return Some((port, status));
    }
    None
}

async fn probe_panel_port(
    client: &reqwest::Client,
    ip: Ipv4Addr,
    ports: &[u16],
    old_boot_id: Option<&str>,
    version: Option<&str>,
) -> Option<u16> {
    probe_panel_health(client, ip, ports, old_boot_id, version)
        .await
        .map(|(port, _)| port)
}

async fn station1_voice_vqe_state(app: &Setup, conn: &ConnTarget, su_bin: Option<&str>) -> String {
    let script = r#"if [ -x /system/bin/busybox-smp ]; then
    tr() { /system/bin/busybox-smp tr "$@"; }
    awk() { /system/bin/busybox-smp awk "$@"; }
fi
for p in /proc/[0-9]*; do
    [ -r "$p/cmdline" ] || continue
    if tr '\0' '\n' <"$p/cmdline" 2>/dev/null | awk -F/ '
        NR == 1 { maind = ($NF == "maind"); next }
        maind && /^--(platformd|cucumber)$/ { found = 1 }
        END { exit !found }
    '; then
        if grep -q 'vqe_tap\.so (deleted)' "$p/maps" 2>/dev/null; then echo deleted; exit 0; fi
        if grep -q '/vqe_tap\.so$' "$p/maps" 2>/dev/null; then
            if awk -v expected="/data/local/jarvis/data/vqe_tap.so" '$NF ~ /\/vqe_tap[.]so$/ && $NF != expected { exit 1 }' "$p/maps"; then
                echo loaded
            else
                echo deleted
            fi
            exit 0
        fi
        if grep -q 'vqe_tap\.so' "$p/maps" 2>/dev/null; then echo loaded; exit 0; fi
        echo missing; exit 0
    fi
done
echo none"#;
    app.conn_shell(conn, script, su_bin)
        .await
        .unwrap_or_else(|_| "unknown".into())
}

fn station1_reboot_reason(vqe_state: &str, mic_online: Option<bool>) -> Option<&'static str> {
    match vqe_state {
        "deleted" => Some("Библиотека микрофона обновилась, но Алиса (maind) держит старую версию до перезагрузки колонки."),
        "missing" | "none" => Some("Перехват микрофона установлен, но Алиса работает без него до перезагрузки колонки."),
        _ if mic_online == Some(false) => Some("Перехват микрофона загружен, но звук пока не поступает — перезагрузите колонку."),
        _ => None,
    }
}

async fn voice_daemon_vqe_state(app: &Setup, target: SocketAddrV4) -> String {
    let script = r#"if [ -f /data/opt/jarvisd/no-alice ] && grep -q ' /system/vendor/quasar/launch.json ' /proc/mounts 2>/dev/null && ! pidof maind >/dev/null 2>&1; then
    echo no-alice
    exit 0
fi
for p in /proc/[0-9]*; do
    [ -r "$p/cmdline" ] || continue
    if tr '\0' '\n' <"$p/cmdline" 2>/dev/null | awk -F/ '
        NR == 1 { maind = ($NF == "maind"); next }
        maind && /^--(platformd|cucumber)$/ { found = 1 }
        END { exit !found }
    '; then
        if grep -q 'vqe_tap\.so (deleted)' "$p/maps" 2>/dev/null; then echo deleted; exit 0; fi
        if grep -q 'vqe_tap\.so' "$p/maps" 2>/dev/null; then echo loaded; exit 0; fi
        echo missing; exit 0
    fi
done
echo none"#;
    app.shell(target, script).await.unwrap_or_else(|_| "unknown".into())
}

fn reboot_reason_for_mic(
    tap_changed: bool,
    vqe_state: &str,
    mic_online: Option<bool>,
) -> Option<&'static str> {
    if vqe_state == "no-alice" {
        return (mic_online == Some(false))
            .then_some("Звук с микрофона в режиме без Алисы пока не поступает — перезагрузите колонку.");
    }
    if tap_changed || vqe_state == "deleted" {
        return Some("Библиотека микрофона обновилась, но Алиса (maind) держит старую версию до перезагрузки колонки.");
    }
    if matches!(vqe_state, "missing" | "none") {
        return Some("Перехват микрофона установлен, но Алиса работает без него до перезагрузки колонки.");
    }
    if mic_online == Some(false) {
        return Some("Звук с микрофона пока не поступает — перезагрузите колонку.");
    }
    None
}

fn install_script(
    stage: &str,
    userland: &str,
    digest: &str,
    version: &str,
    has_backup: bool,
) -> Result<String, String> {
    if !matches!(userland, "armhf" | "arm64")
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        || version.is_empty()
    {
        return Err("Повреждён пакет установки".into());
    }
    let pending = json!({"version":version,"sha256":digest});
    let restore_block = if has_backup {
        r#"if [ -d "$s/backup" ]; then
    cp -rf "$s/backup/." "$d/"
    chmod 600 "$d/settings.json" "$d/plugins.json" "$d/restore-plugins.json" 2>/dev/null || true
    chmod 600 "$d"/plugins-data/*.json "$d"/plugins/*/data.json 2>/dev/null || true
fi"#
    } else {
        ""
    };
    Ok(format!(
        r#"set -eu
d=/data/opt/jarvisd; s={stage}
mkdir -p "$d"
test ! -e "$d/update-rust.json"
rm -f "$d/jarvisd.prev-rust"
cp "$s/jarvisd" "$d/jarvisd.next-rust"
chmod 755 "$d/jarvisd.next-rust"
cp "$s/jarvis-supervisor" "$d/jarvis-supervisor.new"
chmod 755 "$d/jarvis-supervisor.new"
for name in wake.bin oww.bin wake_oww.bin; do test -e "$d/$name" || cp "$s/$name" "$d/$name"; done
tap_changed=0
old_tap=""
new_tap="$(sha256sum "$s/vqe_tap-{userland}.so" | awk '{{print $1}}')"
if [ -f "$d/vqe_tap.so" ]; then
    old_tap="$(sha256sum "$d/vqe_tap.so" | awk '{{print $1}}')"
fi
if [ "$new_tap" != "$old_tap" ]; then
    cp "$s/vqe_tap-{userland}.so" "$d/vqe_tap.so.new"
fi
if [ -f "$s/spotcmd" ]; then cp "$s/spotcmd" "$d/spotcmd"; chmod 755 "$d/spotcmd"; fi
if [ -f "$s/mini1-pcm" ]; then
    cp "$s/mini1-pcm" "$d/mini1-pcm.new"
    chmod 755 "$d/mini1-pcm.new"
    mv -f "$d/mini1-pcm.new" "$d/mini1-pcm"
fi
if [ -f "$s/jarvis-vqe-{userland}" ]; then
    cp "$s/jarvis-vqe-{userland}" "$d/jarvis-vqe.new"
    chmod 755 "$d/jarvis-vqe.new"
fi
if [ -f "$s/jarvis-bio-{userland}" ]; then
    cp "$s/jarvis-bio-{userland}" "$d/jarvis-bio.new"
    chmod 755 "$d/jarvis-bio.new"
fi
init=/etc/init.d/S98jarvisd
if [ -e /etc/init.d/S97quasar ]; then
    init=/etc/init.d/S96jarvisd
fi
manual=0
if [ ! -f "$init" ]; then
    if mount -o remount,rw /; then
        tmp=$(dirname "$init")/.jarvisd-init.$$
        if [ -d "$init" ] || ! (cp "$s/S98jarvisd" "$tmp" && chmod 755 "$tmp" && mv -f "$tmp" "$init"); then
            rm -f "$tmp" || true
            manual=1
        fi
        if [ "$init" = /etc/init.d/S96jarvisd ] && [ -f /etc/init.d/S98jarvisd ]; then
            rm -f /etc/init.d/S98jarvisd || true
        fi
        mount -o remount,ro /
    else
        manual=1
    fi
elif [ "$init" = /etc/init.d/S96jarvisd ] && [ -f /etc/init.d/S98jarvisd ]; then
    if mount -o remount,rw /; then
        rm -f /etc/init.d/S98jarvisd || true
        mount -o remount,ro /
    fi
fi
if [ "$manual" = 1 ]; then
    cp "$s/S98jarvisd" "$d/S98jarvisd"
    chmod 755 "$d/S98jarvisd"
fi
if [ -x "$d/jarvisd" ] && "$d/jarvisd" core-info 2>/dev/null | grep -q '"dns_filter":true'; then
    "$d/jarvisd" dns-restore-hook "$d" || true
fi
{STOP_OLD_JARVIS_SH}
for manifest in "$s"/module-*.json; do
    if [ -f "$manifest" ]; then
        id=${{manifest##*/module-}}
        id=${{id%.json}}
        [ ! -e "$d/plugins/$id/plugin.json" ] || continue
        mkdir -p "$d/plugins/$id"
        cp "$manifest" "$d/plugins/$id/plugin.json"
    fi
done
cp "$s/jarvisd.sh" "$d/jarvisd.sh"
chmod 755 "$d/jarvisd.sh"
mv "$d/jarvis-supervisor.new" "$d/jarvis-supervisor"
if [ -f "$d/jarvis-vqe.new" ]; then
    mv -f "$d/jarvis-vqe.new" "$d/jarvis-vqe"
fi
if [ -f "$d/jarvis-bio.new" ]; then
    mv -f "$d/jarvis-bio.new" "$d/jarvis-bio"
fi
if [ -f "$d/vqe_tap.so.new" ]; then
    mv "$d/vqe_tap.so.new" "$d/vqe_tap.so"
    tap_changed=1
fi
{restore_block}
if [ -x "$d/jarvisd" ] && "$d/jarvisd" core-info 2>/dev/null | grep -q '"secrets_open":true'; then
    "$d/jarvisd" secrets-open "$d" || true
fi
cp "$s/seed.json" "$d/seed.json"
chmod 600 "$d/seed.json"
rm -f "$s/seed.json" "$d/disabled" "$d/update-rust.error"
printf '%s' '{pending}' > "$d/update-rust.tmp"
mv "$d/update-rust.tmp" "$d/update-rust.json"
sync
"$d/jarvisd.sh" boot
if [ "$tap_changed" = 1 ]; then
    printf '%s\n' '{TAP_CHANGED}'
fi
if [ "$manual" = 1 ]; then
    printf '%s\n' '{AUTOSTART_MANUAL}'
fi"#
    ))
}

fn parse_elf_userland(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    if trimmed == "elf_armhf" {
        return "armhf";
    }
    if trimmed == "elf_arm64" {
        return "arm64";
    }
    // POSIX `od -t u1` prints octal offsets like `0000000` before decimal bytes; skip tokens > 3 chars.
    let bytes: Vec<u8> = trimmed
        .split_whitespace()
        .filter(|t| t.len() <= 3 && t.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|n| n.parse::<u8>().ok())
        .collect();
    if let Some(pos) = bytes.windows(4).position(|w| w == b"\x7fELF")
        && let Some(hdr) = bytes.get(pos..pos + 20)
        && hdr[5] == 1
    {
        match (hdr[4], u16::from_le_bytes([hdr[18], hdr[19]])) {
            (1, 40) => "armhf",
            (2, 183) => "arm64",
            _ => "",
        }
    } else {
        ""
    }
}

#[cfg(test)]
fn detect_compat_problems(
    arch_raw: &str,
    arch: &str,
    userland: &str,
    sys_check: &str,
    profile: &str,
) -> Vec<String> {
    detect_compat_problems_with(arch_raw, arch, userland, sys_check, profile, false)
}

fn detect_compat_problems_with(
    arch_raw: &str,
    arch: &str,
    userland: &str,
    sys_check: &str,
    profile: &str,
    no_alice_mounted: bool,
) -> Vec<String> {
    let mut problems = Vec::new();
    if arch.is_empty() {
        if arch_raw.is_empty() {
            problems.push("Не удалось определить архитектуру процессора колонки".into());
        } else {
            problems.push(format!(
                "Неподдерживаемая архитектура процессора ({arch_raw}) — нужны armv7 или arm64"
            ));
        }
    }
    if userland.is_empty() {
        problems.push(
            "Не удалось определить ELF-архитектуру /system/vendor/quasar/maind (нужен оригинальный бинарник Алисы и утилита od/hexdump)".into(),
        );
    }
    if sys_check != "ready" {
        match sys_check.strip_prefix("missing:").filter(|s| !s.is_empty()) {
            Some(missing) => problems.push(format!(
                "На колонке не найдены системные компоненты Linux: {missing} (нужны /etc/init.d и start-stop-daemon)"
            )),
            None => problems.push(
                "На колонке не подтверждены системные компоненты Linux (/etc/init.d, start-stop-daemon)".into(),
            ),
        }
    }
    match serde_json::from_str::<Value>(profile) {
        Err(_) => problems.push("Не удалось прочитать профиль запуска Алисы /system/vendor/quasar/launch.json".into()),
        Ok(profile)
            if no_alice_mounted
                && profile.as_object().is_some_and(|obj| obj.is_empty()) => {}
        Ok(profile) if !profile.is_object() || !jarvis_station::quasar::has_voice_task(&profile) => {
            problems.push("В /system/vendor/quasar/launch.json не найден поддерживаемый голосовой процесс maind".into());
        }
        Ok(_) => {}
    }
    problems
}

#[cfg(test)]
mod mic_and_script_tests {
    use super::*;

    const PLATFORMD_PROFILE: &str =
        r#"{"tasks":[{"path":"/system/vendor/quasar/maind","arg":["--platformd"]}]}"#;

    #[test]
    fn no_alice_empty_launch_passes_preflight_and_skips_reboot_warning() {
        assert!(detect_compat_problems_with("aarch64", "arm64", "arm64", "ready", "{}", true).is_empty());
        assert_eq!(detect_compat_problems_with("aarch64", "arm64", "arm64", "ready", "{}", false).len(), 1);
        assert!(reboot_reason_for_mic(true, "no-alice", Some(true)).is_none());
        assert!(reboot_reason_for_mic(false, "no-alice", None).is_none());
        assert!(reboot_reason_for_mic(false, "no-alice", Some(false)).is_some());
    }

    #[test]
    fn midi_factory_profile_passes_preflight() {
        let profile = r#"{"tasks":[
            {"path":"/system/vendor/quasar/maind","arg":["--mediad"]},
            {"path":"/system/vendor/quasar/maind","arg":["--cucumber"]}
        ]}"#;
        assert!(detect_compat_problems("aarch64", "arm64", "arm64", "ready", profile).is_empty());
        let bad_profile = r#"{"notes":"maind --cucumber","tasks":[
            {"path":"/bin/sh","arg":["--cucumber"]},
            {"path":"/system/vendor/quasar/maind","arg":["--cucumber-test"]}
        ]}"#;
        assert_eq!(detect_compat_problems("aarch64", "arm64", "arm64", "ready", bad_profile).len(), 1);
    }

    #[test]
    fn install_script_tracks_tap_changes_and_optional_backup_restore() {
        let hex = "a".repeat(64);
        let plain = install_script("/tmp/s", "arm64", &hex, "0.10.16", false).unwrap();
        assert!(plain.contains("tap_changed=0"));
        assert!(plain.contains("jarvis-tap-changed"));
        assert!(plain.contains("jarvis-vqe-arm64"));
        assert!(plain.contains("jarvis-bio-arm64"));
        assert!(!plain.contains("$s/backup"));
        let hook_cleanup = plain.find("\"$d/jarvisd\" dns-restore-hook \"$d\"").unwrap();
        assert!(hook_cleanup < plain.find("if [ -x \"$d/jarvisd.sh\" ]").unwrap());
        // Ключи открываем, когда старое ядро уже остановлено и копия на месте, но новое ещё не запущено.
        let opened = plain.find("\"$d/jarvisd\" secrets-open \"$d\" || true").unwrap();
        assert!(opened > plain.find("if [ -x \"$d/jarvisd.sh\" ]").unwrap());
        assert!(opened < plain.find("\"$d/jarvisd.sh\" boot").unwrap());

        let with_backup = install_script("/tmp/s", "arm64", &hex, "0.10.16", true).unwrap();
        assert!(with_backup.contains("cp -rf \"$s/backup/.\" \"$d/\""));
        assert!(with_backup.find("$s/backup").unwrap() < with_backup.find("$s/seed.json").unwrap());
    }

    #[test]
    fn script_runner_normalizes_crlf_and_uses_short_adb_command() {
        assert_eq!(normalize_sh_script("a\r\nb\r\n"), "a\nb\n");
        let cmd = script_exec_command("/tmp/jarvis-setup-stage-0123456789abcdef", "install.sh");
        assert_eq!(cmd, "sh /tmp/jarvis-setup-stage-0123456789abcdef/install.sh");
        assert!(cmd.len() < 128);
    }

    #[test]
    fn reboot_reason_flags_updated_or_missing_vqe_tap() {
        assert!(reboot_reason_for_mic(true, "loaded", Some(true)).is_some());
        assert!(reboot_reason_for_mic(false, "deleted", Some(true)).is_some());
        assert!(reboot_reason_for_mic(false, "missing", Some(true)).is_some());
        assert!(reboot_reason_for_mic(false, "loaded", Some(false)).is_some());
        assert!(reboot_reason_for_mic(false, "loaded", Some(true)).is_none());
        assert!(reboot_reason_for_mic(false, "loaded", None).is_none());
    }

    #[test]
    fn parse_elf_userland_handles_valid_and_invalid_headers() {
        let armhf = "127 69 76 70 1 1 1 0 0 0 0 0 0 0 0 0 3 0 40 0";
        let arm64 = "127 69 76 70 2 1 1 0 0 0 0 0 0 0 0 0 3 0 183 0";
        let od_armhf = "0000000 127 69 76 70 1 1 1 0 0 0 0 0 0 0 0 0 0000020 3 0 40 0";
        let od_arm64 = "0000000 127 69 76 70 2 1 1 0 0 0 0 0 0 0 0 0 0000020 3 0 183 0";
        let od_script = "0000000 35 33 47 98 105 110 47 115 104 10";
        let script = "35 33 47 98 105 110 47 115 104 10";
        assert_eq!(parse_elf_userland(armhf), "armhf");
        assert_eq!(parse_elf_userland(arm64), "arm64");
        assert_eq!(parse_elf_userland(od_armhf), "armhf");
        assert_eq!(parse_elf_userland(od_arm64), "arm64");
        assert_eq!(parse_elf_userland("elf_armhf"), "armhf");
        assert_eq!(parse_elf_userland("elf_arm64"), "arm64");
        assert_eq!(parse_elf_userland(od_script), "");
        assert_eq!(parse_elf_userland(script), "");
        assert_eq!(parse_elf_userland(""), "");
    }

    #[test]
    fn detect_compat_problems_separates_causes() {
        assert!(detect_compat_problems("armv7l", "armv7", "armhf", "ready", PLATFORMD_PROFILE).is_empty());

        let only_maind = detect_compat_problems("aarch64", "arm64", "", "ready", PLATFORMD_PROFILE);
        assert_eq!(only_maind.len(), 1);
        assert!(only_maind[0].contains("maind"));

        let missing_tools = detect_compat_problems("armv7l", "armv7", "armhf", "missing:init.d,aplay", PLATFORMD_PROFILE);
        assert_eq!(missing_tools.len(), 1);
        assert!(missing_tools[0].contains("init.d,aplay"));

        let no_profile = detect_compat_problems("aarch64", "arm64", "arm64", "ready", "--mediad");
        assert_eq!(no_profile.len(), 1);
        assert!(no_profile[0].contains("launch.json"));

        let bad_arch = detect_compat_problems("mips", "", "armhf", "ready", PLATFORMD_PROFILE);
        assert_eq!(bad_arch.len(), 1);
        assert!(bad_arch[0].contains("mips"));
    }

    #[test]
    fn install_script_waits_for_stop_and_clears_stale_port() {
        let hex = "b".repeat(64);
        let script = install_script("/tmp/s", "arm64", &hex, "0.10.34", false).unwrap();
        assert!(script.contains("/tmp/jarvisd/jarvisd.pid"));
        assert!(script.contains("kill -0 \"$p\""));
        assert!(script.contains("rm -f /tmp/jarvisd/port /tmp/jarvisd/rust.ready"));
    }

    #[test]
    fn parse_and_format_panel_port_messages() {
        assert_eq!(parse_panel_port("8080\n"), Some(8080));
        assert_eq!(parse_panel_port(" 8088 "), Some(8088));
        assert_eq!(parse_panel_port("0"), None);
        assert_eq!(parse_panel_port(""), None);
        assert_eq!(parse_panel_port("abc"), None);

        let log_8080 = panel_port_log(8080, false);
        assert!(log_8080.contains("8080"));
        assert!(!log_8080.contains("занят"));
        assert!(!panel_port_log(8080, true).contains("занят"));

        let log_8088 = panel_port_log(8088, false);
        assert!(log_8088.contains("занят"));
        assert!(log_8088.contains("8088"));
    }

    #[tokio::test]
    async fn probe_panel_port_skips_non_jarvis_and_pre_reboot_boot_id() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn serve_once(body: &'static str, content_type: &'static str) -> (u16, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 512];
                    let _ = sock.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
            (port, handle)
        }

        let (p_other, h_other) = serve_once("not-json", "text/plain").await;
        let (p_old, h_old) = serve_once(
            r#"{"ready":true,"version":"0.10.34","boot_id":"boot-old"}"#,
            "application/json",
        )
        .await;
        let (p_new, h_new) = serve_once(
            r#"{"ready":true,"version":"0.10.34","boot_id":"boot-new"}"#,
            "application/json",
        )
        .await;

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .no_proxy()
            .build()
            .unwrap();

        let detected = probe_panel_port(
            &client,
            Ipv4Addr::LOCALHOST,
            &[p_other, p_old, p_new],
            Some("boot-old"),
            None,
        )
        .await;
        assert_eq!(detected, Some(p_new));

        let fallback = probe_panel_port(&client, Ipv4Addr::LOCALHOST, &[p_other, p_old], None, None).await;
        assert_eq!(fallback, Some(p_old));

        let (p_updated, h_updated) = serve_once(
            r#"{"ready":true,"version":"0.11.9-max.34"}"#, "application/json",
        ).await;
        let ports = [p_other, p_old, p_updated];
        assert_eq!(probe_panel_port(&client, Ipv4Addr::LOCALHOST, &ports, None, Some("0.11.9-max.34")).await, Some(p_updated));
        assert_eq!(probe_panel_port(&client, Ipv4Addr::LOCALHOST, &ports, None, Some("other")).await, None);
        h_updated.abort();
        h_other.abort();
        h_old.abort();
        h_new.abort();
    }

    #[test]
    fn classify_android_handles_max_station1_duomax_and_rev5() {
        let max_known = classify_android(
            "arm64",
            0,
            "max",
            "yandexstation_2",
            Some(28),
            "5",
            "5000000921",
            false,
            KNOWN_MAX_VQE_SHA256,
            None,
        );
        assert_eq!(max_known.mode, "max-root");
        assert!(max_known.mic_ready);
        assert!(max_known.problems.is_empty());

        let max_mounted = classify_android(
            "arm64", 0, "max", "yandexstation_2", Some(28), "5", "5000000921", false, "mounted", None,
        );
        assert_eq!(max_mounted.mode, "max-root");
        assert!(max_mounted.mic_ready);

        let max_unknown_fw = classify_android(
            "arm64", 0, "max", "yandexstation_2", Some(28), "5", "5000009999", false, "deadbeefcafe0000", None,
        );
        assert_eq!(max_unknown_fw.mode, "max-root");
        assert!(!max_unknown_fw.mic_ready);
        assert!(max_unknown_fw.problems.is_empty());
        assert!(max_unknown_fw.notes.iter().any(|n| n.contains("deadbeefcafe")));

        let st1 = classify_android(
            "arm64", 0, "station1", "yandexstation", Some(23), "", "", true, "unreadable", None,
        );
        assert_eq!(st1.mode, "station1-root");
        assert!(st1.problems.is_empty());
        let other = classify_android(
            "arm64", 0, "duomax", "yandexstation_duo", Some(30), "", "", true, "unreadable", None,
        );
        assert_eq!(other.mode, "duomax-root");

        let duo = classify_android(
            "arm64", 0, "duomax", "yandexstation_duo", Some(30), "", "", false, "unreadable", None,
        );
        assert_eq!(duo.mode, "duomax-root");
        assert!(duo.problems.is_empty());

        let rev5 = classify_android(
            "arm64", 2000, "max", "yandexstation_2", Some(28), "5", "5000000921", false, "unreadable", Some(2222),
        );
        assert_eq!(rev5.mode, "max-rev5");
        assert!(rev5.problems.is_empty());
        assert!(rev5.notes.iter().any(|n| n.contains("2222")));

        let bad_arch = classify_android(
            "armv7", 0, "max", "yandexstation_2", Some(28), "5", "", false, "unreadable", None,
        );
        assert!(!bad_arch.problems.is_empty());
    }

    #[test]
    fn android_scripts_only_stop_binaries_from_the_selected_directory() {
        let stage = "/data/local/tmp/s";
        for script in [
            android_install_script(stage, "station1-root", false, false, false, true),
            android_uninstall_script(false),
            android_uninstall_script(true),
            android_restore_script(stage),
        ] {
            assert!(script.contains(ANDROID_PROCESS_SH));
            assert!(script.contains("stop_jarvis_process jarvisd"));
            assert!(!script.contains("pidof"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn android_process_selection_ignores_other_installs_with_the_same_name() {
        use std::{fs, os::unix::fs::symlink, process::Command};
        let scratch = Scratch::new().unwrap();
        for (i, name, target) in [
            (1, "jarvisd", "/other/jarvisd"),
            (22, "jarvisd", "/app/jarvisd"),
            (33, "jarvisd", "/app/jarvisd (deleted)"),
            (44, "dns-stub", "/app/dns-stub"),
            (55, "jarvisd", "/app/dns/core/jarvisd"),
            (66, "jarvisd", "/app/dns/core/jarvisd (deleted)"),
            (77, "jarvisd", "/other/dns/core/jarvisd"),
            (88, "jarvisd", "/app/dns/other/jarvisd"),
        ] {
            let proc = scratch.0.join(i.to_string());
            fs::create_dir(&proc).unwrap();
            fs::write(proc.join("comm"), format!("{name}\n")).unwrap();
            symlink(target, proc.join("exe")).unwrap();
        }
        let functions = ANDROID_PROCESS_SH.replace("/proc/[0-9]*", "./[0-9]*");
        let out = Command::new("sh").current_dir(&scratch.0).arg("-c")
            .arg(format!("set -eu\nd=/app\n{functions}\njarvis_pids jarvisd"))
            .output().unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"22\n33\n55\n66\n");

        let conflict = ANDROID_CHECK_CONFLICT.replace("/data/dropbear/start.sh", "./start.sh");
        let check = || {
            let out = Command::new("sh").current_dir(&scratch.0).arg("-c")
                .arg(format!("set -eu\nd=/app\n{functions}\n{conflict}\necho proceed"))
                .output().unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(check(), "proceed\n");
        let boot = scratch.0.join("start.sh");
        let old = "[ ! -x /data/opt/jarvisd/jarvisd.sh ] || /system/bin/sh /data/opt/jarvisd/jarvisd.sh boot";
        fs::write(&boot, old).unwrap();
        let blocked = check();
        assert!(!blocked.contains("proceed"));
        assert!(check_android_conflict(&blocked).unwrap_err().contains("автозапуск"));
        fs::write(&boot, format!("  # {old}\n/system/bin/sh /data/local/jarvis/data/jarvisd.sh boot")).unwrap();
        assert_eq!(check(), "proceed\n");
        for exe in ["/data/opt/jarvisd/jarvisd (deleted)", "/data/local/tmp/yj-rev5/dns/core/jarvisd"] {
            let path = scratch.0.join("1/exe");
            fs::remove_file(&path).unwrap();
            symlink(exe, path).unwrap();
            let output = check();
            assert!(!output.contains("proceed"));
            assert!(check_android_conflict(&output).unwrap_err().contains("другая копия"));
        }
    }

    #[test]
    fn android_install_script_never_modifies_system_or_autostart() {
        let with_mic = android_install_script("/data/local/tmp/s", "max-root", true, true, false, true);
        assert!(with_mic.contains("max-mic.sh\" on"));
        assert!(with_mic.contains("/data/local/jarvis"));
        assert!(with_mic.contains("dns-stub\" \"$dns1\" \"$dns2\""));
        assert!(with_mic.contains("stop_jarvis_process dns-stub"), "после обновления нужен новый dns-stub, а не прежний");
        assert!(with_mic.contains("seed.json"));
        assert!(!with_mic.contains("remount,rw"));
        assert!(!with_mic.contains("/etc/init.d"));
        assert!(!with_mic.contains("iptables"));

        let no_mic = android_install_script("/data/local/tmp/s", "max-root", false, true, false, false);
        assert!(!no_mic.contains("max-mic.sh\" on"));
        assert!(!no_mic.contains("$data/seed.json"));

        assert!(!no_mic.contains("android-pcm"));

        // Станция 1: проигрыватель ставится под именем, которое ищет ядро.
        let st1 = android_install_script("/data/local/tmp/s", "station1-root", false, false, false, false);
        assert!(android_files_for_mode("station1-root", false, true).contains(&"android-pcm"));
        for script in [&with_mic, &st1, &android_restore_script("/stage")] {
            assert!(script.contains(ANDROID_CHECK_CONFLICT));
            assert!(!script.contains("-listen 0.0.0.0:8080"));
        }
        assert!(st1.contains("mv -f \"$data/mini1-pcm.new\" \"$data/mini1-pcm\""));
        assert!(!st1.contains("aaudio-sink"));

        let rev5 = android_install_script("/data/local/tmp/s", "max-rev5", false, true, false, false);
        assert!(rev5.contains("/data/local/tmp/yj-rev5"));
        assert!(rev5.contains("max-rev5.sh\" --check"));
        assert!(!rev5.contains("max-mic.sh"));

        let station1 = android_install_script("/data/local/tmp/s", "station1-root", false, true, false, false);
        assert!(station1.contains("/system/bin/sh \"$data/jarvisd.sh\" stop"));
        assert!(station1.contains("rm -f \"$data/disabled\""));
        assert!(station1.contains("chmod 755 \"$d\" \"$data\""));
        assert!(station1.contains("/system/bin/sh \"$data/jarvisd.sh\" mic-on"));
        assert!(station1.contains("/system/bin/sh \"$data/jarvisd.sh\" start"));
        assert!(station1.contains(TAP_CHANGED));
        assert!(!station1.contains("pidof"));
        assert!(station1.contains("enable-boot"));
        assert!(station1.contains("ring_guard.so"));
        assert!(android_uninstall_script(false).contains("detach-android"));
        assert!(!android_uninstall_script(true).contains("detach-android"));
        assert!(android_restore_script("/stage").contains("jarvisd.sh\" start"));
        assert!(!with_mic.contains("jarvisd.sh\" stop"));
    }

    #[test]
    fn station1_reboot_reason_handles_hook_and_mic_states() {
        assert!(station1_reboot_reason("loaded", Some(true)).is_none());
        assert!(station1_reboot_reason("loaded", None).is_none());
        assert!(station1_reboot_reason("deleted", Some(true)).is_some());
        assert!(station1_reboot_reason("missing", Some(false)).is_some());
        assert!(station1_reboot_reason("none", Some(false)).is_some());
        assert!(station1_reboot_reason("loaded", Some(false)).is_some());
    }

    #[test]
    fn rev5_only_stages_optional_spotcmd_for_maind() {
        assert!(ANDROID_OPTIONAL.contains(&"spotcmd"));
        assert!(android_files_for_mode("max-rev5", true, true).contains(&"spotcmd"));
        assert!(!android_files_for_mode("max-rev5", true, false).contains(&"spotcmd"));
        assert!(!android_files_for_mode("max-root", true, true).contains(&"spotcmd"));
    }

    #[cfg(unix)]
    #[test]
    fn rev5_installs_spotcmd_in_preview_data_dir_and_refuses_symlinks() {
        use std::{fs, os::unix::fs::{PermissionsExt, symlink}, process::Command};

        let scratch = Scratch::new().unwrap();
        let stage = scratch.0.join("stage");
        let preview = scratch.0.join("preview");
        fs::create_dir(&stage).unwrap();
        for name in android_files_for_mode("max-rev5", true, false) {
            fs::write(stage.join(name), "").unwrap();
        }
        fs::write(stage.join("max-rev5.sh"), r#"test "$1" = --check"#).unwrap();
        let script = android_install_script("stage", "max-rev5", false, true, false, false)
            .replace(ANDROID_REV5_DIR, "preview")
            .replace("/system/vendor/quasar/maind", "maind");
        let run = || Command::new("sh").current_dir(&scratch.0).arg("-c").arg(&script)
            .output().unwrap().status.success();
        let helper = preview.join("spotcmd");
        let staged = stage.join("spotcmd");
        fs::write(&staged, "Bionic").unwrap();
        assert!(run());
        assert!(!helper.exists());
        fs::write(scratch.0.join("maind"), "").unwrap();
        assert!(run());
        assert_eq!(fs::read_to_string(&helper).unwrap(), "Bionic");
        assert_eq!(fs::metadata(&helper).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(run()); // Обновление из старого пакета без spotcmd.
        assert_eq!(fs::read_to_string(&helper).unwrap(), "Bionic");

        fs::remove_file(&helper).unwrap();
        symlink("../maind", &helper).unwrap();
        fs::write(&staged, "new").unwrap();
        assert!(!run());
        assert_eq!(fs::read(scratch.0.join("maind")).unwrap().len(), 0);
    }

    #[test]
    fn android_payload_unpacks_and_validates_required_entries() {
        use std::io::Write;
        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            for name in ANDROID_REQUIRED.iter().chain(["spotcmd"].iter()) {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(name.as_bytes()).unwrap();
            }
            zw.finish().unwrap();
        }
        let sizes = android_package_sizes(Cursor::new(&buf)).unwrap();
        assert!(sizes.contains_key("jarvisd"));
        assert!(sizes.contains_key("libyandexvqe.so"));
        assert!(sizes.contains_key("spotcmd"));
        let scratch = Scratch::new().unwrap();
        let sums = unpack_android(buf, &scratch.0).unwrap();
        assert_eq!(sums.len(), ANDROID_REQUIRED.len() + 1);
    }

    #[test]
    fn android_station1_payload_unpacks_optional_files() {
        use std::io::Write;
        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            for name in ANDROID_REQUIRED.iter().copied().chain(ANDROID_OPTIONAL.iter().copied()) {
                zw.start_file(name, opts).unwrap();
                zw.write_all(name.as_bytes()).unwrap();
            }
            zw.finish().unwrap();
        }
        let scratch = Scratch::new().unwrap();
        let sums = unpack_android(buf, &scratch.0).unwrap();
        for name in ["alice_mute.so", "ring_guard.so", "vqe_tap.so", "jarvisd.sh"] {
            assert!(sums.contains_key(name), "{name}");
            assert!(scratch.0.join(name).is_file(), "{name}");
        }
        assert_eq!(sums.len(), ANDROID_REQUIRED.len() + ANDROID_OPTIONAL.len());
    }

    #[test]
    fn shell_v1_wrapper_parses_exit_code_and_crlf() {
        let wrapped = wrap_shell_v1("echo ok\r\nexit 0\r\n");
        assert!(wrapped.starts_with("(\necho ok\nexit 0\n)"));
        assert!(wrapped.contains("__YJ_RC__="));
        assert_eq!(parse_shell_v1_output("2000\r\n\r\n__YJ_RC__=0\r\n"), Ok("2000".into()));
        assert_eq!(parse_shell_v1_output("\r\n__YJ_RC__=0\r\n"), Ok(String::new()));
        assert_eq!(
            parse_shell_v1_output("boom\r\n\r\n__YJ_RC__=1\r\n"),
            Err((1, "boom".into()))
        );
        assert_eq!(
            parse_shell_v1_output("partial output without marker"),
            Err((-1, "partial output without marker".into()))
        );
    }
}
