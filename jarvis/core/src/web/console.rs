//! Интерактивная root-консоль колонки поверх Linux PTY (`/dev/ptmx` + `/bin/sh -i`) и SSE.

use super::{App, bad, ok, reply};
use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Query, State},
    http::{StatusCode, header},
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use futures_util::stream::try_unfold;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;

#[cfg(unix)]
const MAX_SESSIONS: usize = 4;
const MAX_INPUT_BYTES: usize = 64 * 1024;
const RING_CAP: usize = 16 * 1024;
const DEFAULT_COLS: u16 = 100;
const DEFAULT_ROWS: u16 = 28;
#[cfg(unix)]
const DETACH_GRACE: Duration = Duration::from_secs(15);
const PING_EVERY: Duration = Duration::from_secs(15);

// libc 0.2.191 не экспортирует PTY-ioctl'ы TIOCSPTLCK/TIOCGPTN для android
// (TIOCSWINSZ там объявлен отдельно, а этих двух — только в linux-вариантах).
// Числа из asm-generic/ioctls.h. На android `Ioctl = c_int`, поэтому храним
// c_int и приводим на месте вызова через `as _` под фактический тип ioctl.
#[cfg(target_os = "android")]
const TIOCSPTLCK: libc::c_int = 0x4004_5431;
#[cfg(target_os = "android")]
const TIOCGPTN: libc::c_int = 0x8004_5430u32 as libc::c_int;
#[cfg(not(target_os = "android"))]
const TIOCSPTLCK: libc::c_int = libc::TIOCSPTLCK as libc::c_int;
#[cfg(not(target_os = "android"))]
const TIOCGPTN: libc::c_int = libc::TIOCGPTN as libc::c_int;

#[derive(Clone, Debug)]
enum ConsoleEvent {
    Data(Vec<u8>),
    Exit(i32),
}

struct PtyFd(AtomicI32);

impl PtyFd {
    fn new(fd: i32) -> Self {
        Self(AtomicI32::new(fd))
    }

    #[cfg(unix)]
    fn get(&self) -> Option<i32> {
        let fd = self.0.load(Ordering::Acquire);
        (fd >= 0).then_some(fd)
    }

    fn take(&self) -> Option<i32> {
        let fd = self.0.swap(-1, Ordering::AcqRel);
        (fd >= 0).then_some(fd)
    }
}

impl Drop for PtyFd {
    fn drop(&mut self) {
        if let Some(_fd) = self.take() {
            #[cfg(unix)]
            unsafe {
                libc::close(_fd);
            }
        }
    }
}

struct ConsoleSession {
    id: String,
    master: PtyFd,
    pid: Mutex<Option<i32>>,
    terminated: AtomicBool,
    exited: Mutex<Option<i32>>,
    ring: Mutex<VecDeque<u8>>,
    active: Mutex<Option<(u64, mpsc::Sender<ConsoleEvent>)>>,
    next_conn: AtomicU64,
}

impl ConsoleSession {
    #[cfg(unix)]
    fn push_ring(&self, chunk: &[u8]) {
        let mut ring = self.ring.lock().unwrap();
        push_ring_bytes(&mut ring, chunk, RING_CAP);
    }

    fn snapshot_and_attach(&self) -> (u64, Vec<u8>, Option<i32>, mpsc::Receiver<ConsoleEvent>) {
        let conn_id = self.next_conn.fetch_add(1, Ordering::AcqRel) + 1;
        let (tx, rx) = mpsc::channel(512);
        let backlog: Vec<u8> = self.ring.lock().unwrap().iter().copied().collect();
        let exited = *self.exited.lock().unwrap();
        *self.active.lock().unwrap() = Some((conn_id, tx));
        (conn_id, backlog, exited, rx)
    }

    fn detach(&self, conn_id: u64) -> bool {
        let mut guard = self.active.lock().unwrap();
        if guard.as_ref().is_some_and(|(id, _)| *id == conn_id) {
            *guard = None;
            return true;
        }
        false
    }

    #[cfg(unix)]
    fn current_sender(&self) -> Option<(u64, mpsc::Sender<ConsoleEvent>)> {
        self.active
            .lock()
            .unwrap()
            .as_ref()
            .map(|(id, tx)| (*id, tx.clone()))
    }

    #[cfg(unix)]
    fn clear_if_conn(&self, conn_id: u64) {
        let mut guard = self.active.lock().unwrap();
        if guard.as_ref().is_some_and(|(id, _)| *id == conn_id) {
            *guard = None;
        }
    }

    #[cfg(unix)]
    fn send_event(&self, event: ConsoleEvent) {
        let Some((conn_id, tx)) = self.current_sender() else {
            return;
        };
        let mut pending = event;
        for step in 0..25 {
            if self.terminated.load(Ordering::Acquire) {
                return;
            }
            match tx.try_send(pending) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.clear_if_conn(conn_id);
                    return;
                }
                Err(mpsc::error::TrySendError::Full(ev)) => {
                    if step == 24 {
                        return;
                    }
                    pending = ev;
                    std::thread::sleep(Duration::from_millis(8));
                    if self
                        .active
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_none_or(|(id, _)| *id != conn_id)
                    {
                        return;
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    fn reap_child_blocking(&self) -> Option<i32> {
        let pid = self.pid.lock().unwrap().take()?;
        let mut status: libc::c_int = 0;
        let rc = loop {
            let r = unsafe { libc::waitpid(pid, &mut status, 0) };
            if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break r;
        };
        let code = if rc == pid {
            decode_wait_status(status)
        } else {
            -1
        };
        *self.exited.lock().unwrap() = Some(code);
        Some(code)
    }

    #[cfg(unix)]
    fn terminate(&self) {
        self.terminated.store(true, Ordering::Release);
        *self.active.lock().unwrap() = None;
        // Claim the child once. The reader also reaps on EOF.
        let child = self.pid.lock().unwrap().take();
        if let Some(pid) = child {
            unsafe {
                libc::kill(-pid, libc::SIGHUP);
                libc::kill(pid, libc::SIGHUP);
            }
            let mut reaped = false;
            for _ in 0..12 {
                let mut status: libc::c_int = 0;
                let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
                if r == pid || r < 0 {
                    if r == pid {
                        *self.exited.lock().unwrap() = Some(decode_wait_status(status));
                    }
                    reaped = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(18));
            }
            if !reaped {
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                    libc::kill(pid, libc::SIGKILL);
                }
                let mut status = 0;
                while unsafe { libc::waitpid(pid, &mut status, 0) } < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {}
                *self.exited.lock().unwrap() = Some(decode_wait_status(status));
            }
        }
        // PtyFd closes on the last Arc. In-flight reads and writes must never
        // access a descriptor that was already reused by another session.
    }

    #[cfg(not(unix))]
    fn terminate(&self) {
        self.terminated.store(true, Ordering::Release);
        *self.active.lock().unwrap() = None;
    }
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Arc<ConsoleSession>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn clamp_size(cols: Option<u16>, rows: Option<u16>) -> (u16, u16) {
    (
        cols.unwrap_or(DEFAULT_COLS).clamp(20, 300),
        rows.unwrap_or(DEFAULT_ROWS).clamp(6, 120),
    )
}

fn push_ring_bytes(ring: &mut VecDeque<u8>, chunk: &[u8], cap: usize) {
    if cap == 0 {
        ring.clear();
        return;
    }
    if chunk.len() >= cap {
        ring.clear();
        ring.extend(&chunk[chunk.len() - cap..]);
        return;
    }
    let overflow = (ring.len() + chunk.len()).saturating_sub(cap);
    if overflow > 0 {
        ring.drain(..overflow);
    }
    ring.extend(chunk);
}

#[cfg(unix)]
fn decode_wait_status(status: libc::c_int) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        -1
    }
}

fn decode_input_bytes(data: Option<&str>, text: Option<&str>) -> Result<Vec<u8>, String> {
    let bytes = if let Some(encoded) = data {
        B64.decode(encoded.as_bytes())
            .map_err(|_| "Некорректные данные ввода (base64)".to_string())?
    } else if let Some(raw_text) = text {
        raw_text.as_bytes().to_vec()
    } else {
        return Err("Нужно поле data или text".into());
    };
    if bytes.len() > MAX_INPUT_BYTES {
        return Err("Слишком большой блок ввода".into());
    }
    Ok(bytes)
}

fn format_sse_data(chunk: &[u8]) -> String {
    format!("event: data\ndata: {}\n\n", B64.encode(chunk))
}

fn format_sse_exit(code: i32) -> String {
    format!("event: exit\ndata: {code}\n\n")
}

fn lookup_session(id: &str) -> Option<Arc<ConsoleSession>> {
    SESSIONS.lock().unwrap().get(id).cloned()
}

#[cfg(unix)]
fn schedule_detach_reap(session: Arc<ConsoleSession>) {
    tokio::spawn(async move {
        tokio::time::sleep(DETACH_GRACE).await;
        if session.active.lock().unwrap().is_some() {
            return;
        }
        let removed = {
            let mut map = SESSIONS.lock().unwrap();
            if map
                .get(&session.id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &session))
            {
                map.remove(&session.id)
            } else {
                None
            }
        };
        if let Some(sess) = removed {
            let _ = tokio::task::spawn_blocking(move || sess.terminate()).await;
        }
    });
}

#[cfg(not(unix))]
fn schedule_detach_reap(_session: Arc<ConsoleSession>) {}

#[cfg(unix)]
fn evict_stale_or_oldest() -> Vec<Arc<ConsoleSession>> {
    let mut map = SESSIONS.lock().unwrap();
    let mut drop_ids: Vec<String> = map
        .iter()
        .filter(|(_, s)| {
            s.terminated.load(Ordering::Acquire)
                || (s.exited.lock().unwrap().is_some() && s.active.lock().unwrap().is_none())
        })
        .map(|(k, _)| k.clone())
        .collect();
    let mut evicted = Vec::new();
    for id in drop_ids.drain(..) {
        if let Some(sess) = map.remove(&id) {
            evicted.push(sess);
        }
    }
    while map.len() >= MAX_SESSIONS {
        let pick = map
            .iter()
            .find(|(_, s)| s.active.lock().unwrap().is_none())
            .or_else(|| map.iter().next())
            .map(|(k, _)| k.clone());
        let Some(key) = pick else { break };
        if let Some(sess) = map.remove(&key) {
            evicted.push(sess);
        }
    }
    evicted
}

#[cfg(unix)]
fn ssh_client() -> Option<&'static str> {
    ["/usr/bin/ssh", "/bin/ssh", "/opt/bin/ssh", "/usr/bin/dbclient", "/opt/bin/dbclient"]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file())
}

#[cfg(unix)]
fn pick_shell() -> &'static str {
    for path in ["/bin/sh", "/system/bin/sh", "/bin/ash"] {
        if std::path::Path::new(path).exists() {
            return path;
        }
    }
    "sh"
}

#[cfg(unix)]
fn station_hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::hardware::station_model().name.to_string())
}

#[cfg(unix)]
fn set_pty_winsize(fd: i32, cols: u16, rows: u16) -> Result<(), String> {
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &ws) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("TIOCSWINSZ: {}", std::io::Error::last_os_error()))
    }
}

#[cfg(unix)]
fn write_fd_all(fd: i32, mut data: &[u8]) -> Result<(), String> {
    while !data.is_empty() {
        let written = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if written < 0 {
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                _ => return Err(format!("Ошибка записи в терминал: {err}")),
            }
        }
        if written == 0 {
            return Err("Терминал закрыт".into());
        }
        data = &data[written as usize..];
    }
    Ok(())
}

#[cfg(unix)]
fn spawn_pty_session(
    data_dir: &std::path::Path,
    cols: u16,
    rows: u16,
    ssh: bool,
) -> Result<(Arc<ConsoleSession>, &'static str, String, String), String> {
    use std::ffi::CString;
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let master_raw = unsafe {
        libc::open(
            c"/dev/ptmx".as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if master_raw < 0 {
        return Err(format!(
            "Не удалось открыть /dev/ptmx: {}",
            std::io::Error::last_os_error()
        ));
    }
    let master = PtyFd::new(master_raw);

    let mut unlock: libc::c_int = 0;
    if unsafe { libc::ioctl(master_raw, TIOCSPTLCK as _, &mut unlock) } != 0 {
        return Err(format!(
            "TIOCSPTLCK: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut ptn: libc::c_uint = 0;
    if unsafe { libc::ioctl(master_raw, TIOCGPTN as _, &mut ptn) } != 0 {
        return Err(format!(
            "TIOCGPTN: {}",
            std::io::Error::last_os_error()
        ));
    }
    let _ = set_pty_winsize(master_raw, cols, rows);

    let slave_path = format!("/dev/pts/{ptn}");
    let slave_cstr = CString::new(slave_path.as_str()).map_err(|_| "Неверный путь PTY".to_string())?;
    let slave_fd = unsafe {
        libc::open(
            slave_cstr.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if slave_fd < 0 {
        return Err(format!(
            "Не удалось открыть {slave_path}: {}",
            std::io::Error::last_os_error()
        ));
    }
    let slave_file = unsafe { std::fs::File::from_raw_fd(slave_fd) };
    let stdout_file = slave_file
        .try_clone()
        .map_err(|e| format!("dup stdout: {e}"))?;
    let stderr_file = slave_file
        .try_clone()
        .map_err(|e| format!("dup stderr: {e}"))?;

    let shell = if ssh {
        ssh_client().ok_or("На колонке нет SSH-клиента")?
    } else {
        pick_shell()
    };
    let cwd = if data_dir.is_dir() {
        data_dir.to_path_buf()
    } else {
        std::path::PathBuf::from("/")
    };
    let cwd_str = cwd.to_string_lossy().into_owned();
    let host = station_hostname();

    let mut cmd = Command::new(shell);
    if ssh {
        // The panel is a console for this station only. Use normal interactive
        // host key verification and authentication, with no supplied credentials.
        cmd.args(["-t", "127.0.0.1"]);
    } else {
        cmd.arg("-i");
    }
    let android = crate::hardware::is_android();
    let home_dir = if android { cwd_str.as_str() } else { "/root" };
    let path_env = if android {
        let cur = std::env::var("PATH").unwrap_or_default();
        if cur.is_empty() {
            "/system/bin:/vendor/bin:/bin".to_string()
        } else {
            format!("/system/bin:/vendor/bin:/bin:{cur}")
        }
    } else {
        std::env::var("PATH").unwrap_or_default()
    };
    cmd.current_dir(&cwd)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("HOME", home_dir)
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("PS1", "\\[\\033[1;32m\\]\\u@\\h\\[\\033[0m\\]:\\[\\033[1;34m\\]\\w\\[\\033[0m\\]\\$ ")
        .stdin(Stdio::from(slave_file))
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    if !path_env.is_empty() {
        cmd.env("PATH", path_env);
    }
    if android {
        cmd.env("ANDROID_ROOT", "/system")
            .env("ANDROID_DATA", "/data");
    }

    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGHUP);
            Ok(())
        });
    }

    let child = cmd.spawn().map_err(|e| format!("Не удалось запустить {shell}: {e}"))?;
    let child_pid = child.id() as i32;
    // Мы сами управляем процессом через waitpid внутри ConsoleSession.
    drop(child);

    let session = Arc::new(ConsoleSession {
        id: crate::settings::rand_hex(12),
        master,
        pid: Mutex::new(Some(child_pid)),
        terminated: AtomicBool::new(false),
        exited: Mutex::new(None),
        ring: Mutex::new(VecDeque::with_capacity(RING_CAP)),
        active: Mutex::new(None),
        next_conn: AtomicU64::new(0),
    });

    let reader_sess = session.clone();
    std::thread::Builder::new()
        .name("console-pty-read".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                let Some(fd) = reader_sess.master.get() else {
                    break;
                };
                if reader_sess.terminated.load(Ordering::Acquire) {
                    break;
                }
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    break;
                }
                if n == 0 {
                    break;
                }
                let slice = &buf[..n as usize];
                reader_sess.push_ring(slice);
                reader_sess.send_event(ConsoleEvent::Data(slice.to_vec()));
            }
            let code = reader_sess.reap_child_blocking().unwrap_or(-1);
            reader_sess.send_event(ConsoleEvent::Exit(code));
        })
        .map_err(|e| format!("Не удалось запустить поток чтения PTY: {e}"))?;

    Ok((session, shell, cwd_str, host))
}

#[derive(Default, Deserialize)]
pub struct CreateReq {
    ssh: Option<bool>,
    cols: Option<u16>,
    rows: Option<u16>,
}

pub async fn create(State(app): State<App>, body: Option<Json<CreateReq>>) -> Response {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let (cols, rows) = clamp_size(req.cols, req.rows);

    #[cfg(unix)]
    {
        let evicted = evict_stale_or_oldest();
        if !evicted.is_empty() {
            let _ = tokio::task::spawn_blocking(move || {
                for sess in evicted {
                    sess.terminate();
                }
            })
            .await;
        }
        let data_dir = app.data_dir.clone();
        match tokio::task::spawn_blocking(move || spawn_pty_session(&data_dir, cols, rows, req.ssh.unwrap_or(false))).await {
            Ok(Ok((session, shell, cwd, host))) => {
                let id = session.id.clone();
                SESSIONS.lock().unwrap().insert(id.clone(), session.clone());
                schedule_detach_reap(session);
                log::info!("консоль: открыта сессия ({shell}, {cols}x{rows})");
                reply(
                    StatusCode::OK,
                    json!({
                        "id": id,
                        "shell": shell,
                        "ssh_available": ssh_client().is_some(),
                        "cwd": cwd,
                        "host": host,
                    }),
                )
            }
            Ok(Err(err)) => reply(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": err})),
            Err(err) => reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": format!("Ошибка запуска консоли: {err}")}),
            ),
        }
    }

    #[cfg(not(unix))]
    {
        let _ = (app, cols, rows, req.ssh);
        reply(
            StatusCode::NOT_IMPLEMENTED,
            json!({"error": "Консоль доступна только на колонке (Linux)."}),
        )
    }
}

struct StreamState {
    session: Arc<ConsoleSession>,
    conn_id: u64,
    sent_open: bool,
    backlog: Option<Vec<u8>>,
    rx: mpsc::Receiver<ConsoleEvent>,
    exited: Option<i32>,
    sent_exit: bool,
}

impl Drop for StreamState {
    fn drop(&mut self) {
        if self.session.detach(self.conn_id) {
            schedule_detach_reap(self.session.clone());
        }
    }
}

pub async fn stream(Query(query): Query<HashMap<String, String>>) -> Response {
    let Some(id) = query.get("id").map(String::as_str).filter(|s| !s.is_empty()) else {
        return bad("Не передан id сессии");
    };
    let Some(session) = lookup_session(id) else {
        return reply(StatusCode::NOT_FOUND, json!({"error": "Сессия консоли не найдена"}));
    };

    let (conn_id, backlog, exited, rx) = session.snapshot_and_attach();
    let state = StreamState {
        session,
        conn_id,
        sent_open: false,
        backlog: (!backlog.is_empty()).then_some(backlog),
        rx,
        exited,
        sent_exit: false,
    };

    let body = Body::from_stream(try_unfold(state, |mut st| async move {
        if !st.sent_open {
            st.sent_open = true;
            return Ok::<_, Infallible>(Some((Bytes::from_static(b": open\n\n"), st)));
        }
        if let Some(chunk) = st.backlog.take() {
            return Ok::<_, Infallible>(Some((Bytes::from(format_sse_data(&chunk)), st)));
        }
        if let Some(code) = st.exited.take()
            && !st.sent_exit
        {
            st.sent_exit = true;
            return Ok(Some((Bytes::from(format_sse_exit(code)), st)));
        }
        loop {
            match tokio::time::timeout(PING_EVERY, st.rx.recv()).await {
                Ok(Some(ConsoleEvent::Data(chunk))) => {
                    return Ok(Some((Bytes::from(format_sse_data(&chunk)), st)));
                }
                Ok(Some(ConsoleEvent::Exit(code))) => {
                    if !st.sent_exit {
                        st.sent_exit = true;
                        return Ok(Some((Bytes::from(format_sse_exit(code)), st)));
                    }
                    return Ok(None);
                }
                Ok(None) => return Ok(None),
                Err(_) => return Ok(Some((Bytes::from_static(b": ping\n\n"), st))),
            }
        }
    }));

    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache, no-store")
        .header("x-accel-buffering", "no")
        .body(body)
        .unwrap()
}

#[derive(Deserialize)]
pub struct InputReq {
    id: String,
    data: Option<String>,
    text: Option<String>,
}

pub async fn input(Json(req): Json<InputReq>) -> Response {
    let bytes = match decode_input_bytes(req.data.as_deref(), req.text.as_deref()) {
        Ok(b) => b,
        Err(msg) => return bad(msg),
    };
    let Some(session) = lookup_session(req.id.trim()) else {
        return reply(StatusCode::NOT_FOUND, json!({"error": "Сессия консоли не найдена"}));
    };

    #[cfg(unix)]
    {
        if bytes.is_empty() {
            return ok();
        }
        match tokio::task::spawn_blocking(move || {
            let Some(fd) = session.master.get() else {
                return Err("Сессия консоли уже закрыта".to_string());
            };
            write_fd_all(fd, &bytes)
        })
        .await
        {
            Ok(Ok(())) => ok(),
            Ok(Err(err)) => bad(err),
            Err(err) => reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": format!("Ошибка записи: {err}")}),
            ),
        }
    }

    #[cfg(not(unix))]
    {
        let _ = (session, bytes);
        reply(
            StatusCode::NOT_IMPLEMENTED,
            json!({"error": "Консоль доступна только на колонке (Linux)."}),
        )
    }
}

#[derive(Deserialize)]
pub struct ResizeReq {
    id: String,
    cols: Option<u16>,
    rows: Option<u16>,
}

pub async fn resize(Json(req): Json<ResizeReq>) -> Response {
    let Some(session) = lookup_session(req.id.trim()) else {
        return reply(StatusCode::NOT_FOUND, json!({"error": "Сессия консоли не найдена"}));
    };
    let (cols, rows) = clamp_size(req.cols, req.rows);

    #[cfg(unix)]
    {
        let Some(fd) = session.master.get() else {
            return bad("Сессия консоли уже закрыта");
        };
        match set_pty_winsize(fd, cols, rows) {
            Ok(()) => ok(),
            Err(err) => bad(err),
        }
    }

    #[cfg(not(unix))]
    {
        let _ = (session, cols, rows);
        ok()
    }
}

#[derive(Deserialize)]
pub struct CloseReq {
    id: String,
}

pub async fn close(Json(req): Json<CloseReq>) -> Response {
    let removed = SESSIONS.lock().unwrap().remove(req.id.trim());
    if let Some(session) = removed {
        let _ = tokio::task::spawn_blocking(move || session.terminate()).await;
    }
    ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_size_enforces_sane_terminal_bounds() {
        assert_eq!(clamp_size(None, None), (DEFAULT_COLS, DEFAULT_ROWS));
        assert_eq!(clamp_size(Some(5), Some(1)), (20, 6));
        assert_eq!(clamp_size(Some(999), Some(999)), (300, 120));
        assert_eq!(clamp_size(Some(120), Some(36)), (120, 36));
    }

    #[test]
    fn decode_input_supports_base64_and_text_and_rejects_oversized() {
        assert_eq!(
            decode_input_bytes(Some("bHMgLWxhCg=="), None).unwrap(),
            b"ls -la\n"
        );
        assert_eq!(decode_input_bytes(None, Some("uname -a\n")).unwrap(), b"uname -a\n");
        assert!(decode_input_bytes(None, None).is_err());
        assert!(decode_input_bytes(Some("not-valid-base64!!!"), None).is_err());
        let big = "a".repeat(MAX_INPUT_BYTES + 1);
        assert!(decode_input_bytes(None, Some(&big)).is_err());
    }

    #[test]
    fn push_ring_caps_capacity_and_preserves_tail() {
        let mut ring = VecDeque::new();
        push_ring_bytes(&mut ring, b"hello ", 8);
        push_ring_bytes(&mut ring, b"world!", 8);
        assert_eq!(ring.iter().copied().collect::<Vec<_>>(), b"o world!");
        push_ring_bytes(&mut ring, b"0123456789", 8);
        assert_eq!(ring.iter().copied().collect::<Vec<_>>(), b"23456789");
    }

    #[test]
    fn sse_frames_encode_payload_cleanly() {
        assert_eq!(format_sse_data(b"ok\n"), "event: data\ndata: b2sK\n\n");
        assert_eq!(format_sse_exit(0), "event: exit\ndata: 0\n\n");
    }
}
