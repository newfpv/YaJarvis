//! Штатная Алиса: команда ей через локальный канал Quasar (127.0.0.1:9875) — как будто сказали голосом;
//! журнал maind — «Алиса» позвали, кнопка пауза; перезапуск Алисы, если она поднялась без нашего vqe_tap.so.
//!
//! Кадр: длина u32 LE + protobuf; Remoting{7:"AliceCapability", 8:AliceCapabilityMethod}, 253=210.
//! AliceCapabilityMethod{1: START_REQUEST(0), 2: VinsRequest{1:id, 2:event_json, 4:is_silent, 18:TEXT_INPUT(1)}}.

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::SocketAddr,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn varint(mut v: u64, b: &mut Vec<u8>) {
    while v >= 0x80 {
        b.push(v as u8 | 0x80);
        v >>= 7;
    }
    b.push(v as u8);
}

fn pb_int(field: u64, v: u64, b: &mut Vec<u8>) {
    varint(field << 3, b);
    varint(v, b);
}

fn pb_bytes(field: u64, v: &[u8], b: &mut Vec<u8>) {
    varint(field << 3 | 2, b);
    varint(v.len() as u64, b);
    b.extend_from_slice(v);
}

fn rpc_frame(field: u64, payload: &[u8]) -> Vec<u8> {
    let mut remote = vec![];
    pb_bytes(7, b"AliceCapability", &mut remote);
    pb_bytes(field, payload, &mut remote);
    let mut env = vec![];
    pb_bytes(252, &remote, &mut env);
    pb_int(253, 210, &mut env);
    let mut out = (env.len() as u32).to_le_bytes().to_vec();
    out.extend(env);
    out
}

fn frame(text: &str, silent: bool) -> Vec<u8> {
    let ev = serde_json::json!({"type": "text_input", "text": text}).to_string();
    let ns = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut vins = vec![];
    pb_bytes(1, format!("jarvis-{ns}").as_bytes(), &mut vins);
    pb_bytes(2, ev.as_bytes(), &mut vins);
    pb_int(4, silent as u64, &mut vins);
    pb_int(18, 1, &mut vins); // TEXT_INPUT
    let mut method = vec![];
    pb_int(1, 0, &mut method); // START_REQUEST
    pb_bytes(2, &vins, &mut method);
    rpc_frame(8, &method)
}

fn subscribe_frame() -> Vec<u8> {
    let mut sub = vec![];
    pb_bytes(1, b"AliceCapability", &mut sub);
    rpc_frame(20, &sub)
}

fn vocalize_frame(text: &str) -> Vec<u8> {
    // START_VOCALIZE=18, events=true, TVocalizeDirective(text, Append=1).
    let mut directive = vec![];
    pb_bytes(1, text.as_bytes(), &mut directive);
    pb_int(2, 1, &mut directive);
    let mut method = vec![];
    pb_int(1, 18, &mut method);
    pb_int(3, 1, &mut method);
    pb_bytes(13, &directive, &mut method);
    rpc_frame(8, &method)
}

/// CANCEL_DIALOG_AND_CLEAR_QUEUE=6. Прошивка при этом очищает все звуковые каналы, и музыка Алисы
/// встаёт на паузу. Годится только для отмены нашей же озвучки.
fn cancel_frame() -> Vec<u8> {
    alice_method(6)
}

/// STOP_CONVERSATION=3: Алиса перестаёт слушать и отвечать, а музыка играет дальше.
fn stop_conversation_frame() -> Vec<u8> {
    alice_method(3)
}

fn alice_method(code: u64) -> Vec<u8> {
    let mut method = vec![];
    pb_int(1, code, &mut method);
    rpc_frame(8, &method)
}

#[derive(Debug)]
enum PbVal<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

fn decode_fields(data: &[u8]) -> Option<BTreeMap<u64, PbVal<'_>>> {
    let mut offset = 0usize;
    let read_varint = |off: &mut usize| -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = *data.get(*off)?;
            *off += 1;
            if shift == 63 && byte > 1 {
                return None;
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    };
    let mut out = BTreeMap::new();
    while offset < data.len() {
        let key = read_varint(&mut offset)?;
        let field = key >> 3;
        if field == 0 {
            return None;
        }
        match key & 7 {
            0 => {
                let v = read_varint(&mut offset)?;
                out.insert(field, PbVal::Varint(v));
            }
            2 => {
                let len = usize::try_from(read_varint(&mut offset)?).ok()?;
                let end = offset.checked_add(len)?;
                let slice = data.get(offset..end)?;
                offset = end;
                out.insert(field, PbVal::Bytes(slice));
            }
            1 => {
                offset = offset.checked_add(8)?;
                if offset > data.len() {
                    return None;
                }
            }
            5 => {
                offset = offset.checked_add(4)?;
                if offset > data.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

fn extract_alice_event(envelope: &[u8]) -> Option<u64> {
    let env = decode_fields(envelope)?;
    let tag = match env.get(&253) {
        Some(PbVal::Varint(v)) => *v,
        _ => return None,
    };
    let remote_bytes = match env.get(&252) {
        Some(PbVal::Bytes(b)) => *b,
        _ => return None,
    };
    let remote = decode_fields(remote_bytes)?;
    let is_alice = tag == 3
        || (tag == 210
            && matches!(remote.get(&7), Some(PbVal::Bytes(b)) if *b == b"AliceCapability"));
    if !is_alice {
        return None;
    }
    let event_bytes = match remote.get(&18) {
        Some(PbVal::Bytes(b)) => *b,
        _ => return None,
    };
    match decode_fields(event_bytes)?.get(&1) {
        Some(PbVal::Varint(code)) => Some(*code),
        _ => None,
    }
}

/// Отправить Алисе текстовый запрос. silent=false — она ответит голосом, как обычно. Блокирует ~0,25 с.
pub fn text(text: &str, silent: bool) -> Result<(), String> {
    let addr: SocketAddr = "127.0.0.1:9875".parse().unwrap();
    text_on(addr, text, silent)
}

fn text_on(addr: SocketAddr, text: &str, silent: bool) -> Result<(), String> {
    if crate::fastcmd::alice_schedule(text) == crate::fastcmd::AliceSchedule::Pending {
        return Err(crate::fastcmd::ALICE_TIME_QUESTION.into());
    }
    let mut c = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1))
        .map_err(|e| format!("Алиса недоступна: {e}"))?;
    let _ = c.set_write_timeout(Some(Duration::from_secs(2)));
    c.write_all(&frame(text, silent)).map_err(|e| e.to_string())?;
    let _ = c.flush();
    // Дать aliced (в т.ч. на Станции 3 / orion) прочитать запрос и слить ответ до close(),
    // чтобы ядро Linux отправило чистый FIN, а не RST (Connection reset by peer).
    let _ = c.set_read_timeout(Some(Duration::from_millis(50)));
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut buf = [0u8; 512];
    let mut got_bytes = false;
    while Instant::now() < deadline {
        match c.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => got_bytes = true,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => {
                if !got_bytes {
                    return Err(format!("Алиса сбросила соединение: {e}"));
                }
                break;
            }
        }
    }
    let _ = c.shutdown(std::net::Shutdown::Write);
    let _ = c.set_read_timeout(Some(Duration::from_millis(20)));
    let _ = c.read(&mut buf);
    Ok(())
}

// Only the IPC owner writes this state. A complete short reply between engine
// polls must still be observable. Wait cues suppress echo but never count as answers.
#[derive(Default, Clone, Copy)]
pub(crate) struct Playback {
    pub start: Option<Instant>,
    pub end: Option<Instant>,
    wait: bool,
    wait_end: Option<Instant>,
}
impl Playback {
    pub(crate) fn wait_playing(self) -> bool { self.wait }
    pub fn active(self) -> bool { self.start.is_some() && self.end.is_none() }
    pub fn protected(self, now: Instant) -> bool {
        self.active() || self.wait || [self.end, self.wait_end].into_iter().flatten()
            .any(|t| now.saturating_duration_since(t) < crate::engine::PLAYBACK_TAIL_GRACE)
    }
}
#[derive(Default)]
pub(crate) struct Native(std::sync::Mutex<Playback>);
impl Native {
    pub fn snapshot(&self) -> Playback { *self.0.lock().unwrap() }
    fn begin(&self, wait: bool) -> Playing<'_> {
        let mut p = self.0.lock().unwrap();
        if wait { p.wait = true; } else { p.start = Some(Instant::now()); p.end = None; }
        Playing(self, wait)
    }
}
struct Playing<'a>(&'a Native, bool);
impl Drop for Playing<'_> {
    fn drop(&mut self) {
        let mut p = self.0.0.lock().unwrap();
        if self.1 { p.wait = false; p.wait_end = Some(Instant::now()); }
        else { p.end = Some(Instant::now()); }
    }
}

/// Дословно озвучить фразу штатным голосом Алисы через `AliceCapability.START_VOCALIZE`.
/// Не трактует текст как команду и не зависит от ключей AI / VPN.
pub fn vocalize(text: &str, timeout: Duration, cancelled: impl Fn() -> bool) -> Result<(), String> {
    vocalize_tracked(text, timeout, cancelled, None)
}

pub(crate) fn vocalize_tracked(text: &str, timeout: Duration, cancelled: impl Fn() -> bool, native: Option<&Native>) -> Result<(), String> {
    // A late CANCEL from a filler must never clear the actual reply.
    let queued = native.is_some_and(|n| n.snapshot().wait_playing()).then(Instant::now);
    VOICE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let _owner = VOICE_OWNER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = queued {
        log::info!("Тайминг Алиса: queued_behind_wait_ms={}", at.elapsed().as_millis());
    }
    let addr: SocketAddr = "127.0.0.1:9875".parse().unwrap();
    vocalize_on(addr, text, timeout, cancelled, native.map(|n| (n, false)))
}

static VOICE_OWNER: std::sync::Mutex<()> = std::sync::Mutex::new(());
static VOICE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) struct ShortCue(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for ShortCue {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

impl ShortCue {
    // The owner mutex queues the reply. Only preempt a cue before TTS_STARTED.
    fn preempt(stop: bool, superseded: bool, audible_wait: bool) -> bool {
        stop || (superseded && !audible_wait)
    }
    pub fn start(lines: &str, kind: &'static str, native: std::sync::Arc<Native>) -> Option<Self> {
        use std::sync::atomic::Ordering;
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let choices: Vec<_> = lines.lines().map(str::trim).filter(|s| !s.is_empty()).collect();
        if choices.is_empty() || !present() { return None; }
        let text = choices[NEXT.fetch_add(1, Ordering::Relaxed) % choices.len()].to_owned();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let token = stop.clone();
        let epoch = VOICE_EPOCH.load(Ordering::SeqCst);
        std::thread::Builder::new().name("short-cue".into()).spawn(move || {
            let Ok(_owner) = VOICE_OWNER.try_lock() else {
                log::info!("Тайминг: отклик Алисы kind={kind} status=busy");
                return;
            };
            let start = Instant::now();
            let interrupted = std::cell::Cell::new(false);
            let cancelled = || {
                let cancel = Self::preempt(token.load(Ordering::Acquire),
                    VOICE_EPOCH.load(Ordering::SeqCst) != epoch,
                    kind == "wait" && native.snapshot().wait_playing());
                if cancel { interrupted.set(true); }
                cancel
            };
            let result = vocalize_on("127.0.0.1:9875".parse().unwrap(), &text, Duration::from_secs(5),
                || cancelled() || start.elapsed() >= Duration::from_secs(4), (kind == "wait").then_some((&*native, true)));
            let status = if interrupted.get() { "cancelled" } else if result.is_err() { "error" }
                else if start.elapsed() >= Duration::from_secs(4) { "timeout" } else { "finished" };
            log::info!("Тайминг: отклик Алисы kind={kind} status={status} elapsed_ms={}", start.elapsed().as_millis());
        }).ok()?;
        Some(Self(stop))
    }
}

/// Закрыть разговор Алисы, когда позвали Джарвиса. Её музыку не трогает.
pub fn stop_conversation() {
    send_frame(&stop_conversation_frame());
}

fn send_frame(frame: &[u8]) {
    let addr: SocketAddr = "127.0.0.1:9875".parse().unwrap();
    if let Ok(mut c) = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(400)) {
        let _ = c.set_write_timeout(Some(Duration::from_millis(500)));
        let _ = c.write_all(frame);
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn vocalize_on(
    addr: SocketAddr,
    text: &str,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
    observer: Option<(&Native, bool)>,
) -> Result<(), String> {
    let mut _playing = None;
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    if cancelled() {
        return Ok(());
    }
    let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1))
        .map_err(|e| format!("Алиса недоступна: {e}"))?;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
    if cancelled() { return Ok(()); }
    let mut payload = subscribe_frame();
    payload.extend_from_slice(&vocalize_frame(text));
    stream
        .write_all(&payload)
        .map_err(|e| format!("не удалось отправить фразу Алисе: {e}"))?;

    let started_at = Instant::now();
    // Если прошивка не шлёт события поля 18, не блокируем поток на весь таймаут.
    let no_event_grace = Duration::from_secs(3).min(timeout);
    let mut tts_started = false;
    let mut len_buf = [0u8; 4];
    let mut len_got = 0usize;

    while started_at.elapsed() < timeout {
        if cancelled() {
            let _ = stream.write_all(&cancel_frame());
            std::thread::sleep(Duration::from_millis(50));
            return Ok(());
        }
        match stream.read(&mut len_buf[len_got..]) {
            Ok(0) => {
                return if tts_started {
                    Err("Алиса закрыла соединение до конца озвучки".into())
                } else {
                    Err("Алиса закрыла соединение до начала озвучки".into())
                };
            }
            Ok(n) => {
                len_got += n;
                if len_got < 4 {
                    continue;
                }
                len_got = 0;
                let size = u32::from_le_bytes(len_buf) as usize;
                if size == 0 || size > 512 * 1024 {
                    return Err("некорректный ответ Quasar IPC".into());
                }
                let mut body = vec![0u8; size];
                let mut got = 0usize;
                while got < size {
                    if cancelled() {
                        let _ = stream.write_all(&cancel_frame());
                        std::thread::sleep(Duration::from_millis(50));
                        return Ok(());
                    }
                    if started_at.elapsed() >= timeout {
                        break;
                    }
                    match stream.read(&mut body[got..]) {
                        Ok(0) => return Err("Quasar IPC оборвал кадр".into()),
                        Ok(k) => got += k,
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(e) => return Err(format!("ошибка чтения Quasar IPC: {e}")),
                    }
                }
                if got < size {
                    break;
                }
                if let Some(code) = extract_alice_event(&body) {
                    match code {
                        6 => {
                            if !tts_started {
                                _playing = observer.map(|(n, wait)| n.begin(wait));
                                crate::lat::mark("Тайминг Алиса: начало озвучки");
                                log::info!("Тайминг Алиса: tts_start_ms={} chars={}", started_at.elapsed().as_millis(), text.chars().count());
                            }
                            tts_started = true;
                        }
                        1 if tts_started => return Ok(()),  // TTS_COMPLETED
                        4 => return Err("штатный TTS Алисы сообщил об ошибке".into()), // ON_ALICE_ERROR
                        _ => {}
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if !tts_started && started_at.elapsed() >= no_event_grace {
                    return Err("Алиса не подтвердила начало озвучки".into());
                }
            }
            Err(e) => return Err(format!("ошибка канала Алисы: {e}")),
        }
    }
    Err("Истекло время ожидания озвучки Алисы".into())
}

/// Что Алиса показывает на дисплее: Some(true) — свой таймер (отсчёт или звонок), Some(false) — ничего важного.
/// None — строка не про это.
pub(crate) fn display_timer(line: &str) -> Option<bool> {
    // Play animations: [ кольцо ] [ дисплей ] [ кнопка ] source=…
    let mut parts = line.split_once("Play animations:")?.1.split(']');
    let display = parts.nth(1)?;
    parts.next()?;
    Some(["timer_countdown", "ringing"].iter().any(|name| display.contains(name)))
}

/// Рисует ли Алиса на кольце: ответ, звонок, уведомление. Отсчёт таймера идёт долго, лампе он не мешает.
/// None — строка не про это.
pub(crate) fn ring_busy(line: &str) -> Option<bool> {
    let ring = line.split_once("Play animations: [")?.1.split_once(']')?.0.trim();
    Some(!matches!(ring.rsplit('/').next()?, "" | "idle.led" | "standby.led" | "deep_standby.led" | "timer_countdown"))
}

/// Что Алиса показывала на дисплее последним: после перезапуска Джарвиса её таймер уже идёт.
pub(crate) fn last_display_timer() -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let tail = || {
        let mut file = std::fs::File::open(MAIND_LOG).ok()?;
        let size = file.metadata().ok()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(64 * 1024))).ok()?;
        let mut raw = Vec::new();
        file.take(64 * 1024).read_to_end(&mut raw).ok()?;
        String::from_utf8_lossy(&raw).lines().rev().find_map(display_timer)
    };
    present() && tail().unwrap_or(false)
}

pub const MAIND_LOG: &str = "/data/quasar/daemons_logs/maind.log";

/// Читать новые строки журнала (переживает ротацию): каждая строка — в on_line. Общий поток.
pub fn follow_log(path: &'static str, on_line: impl Fn(&str) + Send + 'static) {
    follow_logs(vec![(path, Box::new(on_line))]);
}

pub fn follow_logs(watches: Vec<(&'static str, Box<dyn Fn(&str) + Send + 'static>)>) {
    if watches.is_empty() {
        return;
    }
    std::thread::Builder::new()
        .name("maind-log".into())
        .stack_size(128 * 1024)
        .spawn(move || follow_logs_loop(watches))
        .expect("поток журнала maind");
}

#[cfg(target_os = "linux")]
fn follow_logs_loop(watches: Vec<(&'static str, Box<dyn Fn(&str) + Send + 'static>)>) {
    use std::ffi::CString;
    use std::io::{BufRead, BufReader, Seek, SeekFrom};

    struct Item {
        path: &'static str,
        dir: Option<CString>,
        file_cstr: Option<CString>,
        on_line: Box<dyn Fn(&str) + Send + 'static>,
        cur: Option<(u64, BufReader<std::fs::File>)>,
        first: bool,
        part: String,
        dir_wd: i32,
        file_wd: i32,
    }

    let ifd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    let mut items: Vec<Item> = watches
        .into_iter()
        .map(|(path, on_line)| {
            let p = std::path::Path::new(path);
            let dir = p
                .parent()
                .and_then(|d| d.to_str())
                .and_then(|s| CString::new(s).ok());
            let file_cstr = CString::new(path).ok();
            Item {
                path,
                dir,
                file_cstr,
                on_line,
                cur: None,
                first: true,
                part: String::new(),
                dir_wd: -1,
                file_wd: -1,
            }
        })
        .collect();
    let mut ev_buf = [0u8; 2048];
    loop {
        let mut need_poll_fallback = ifd < 0;
        for it in &mut items {
            if ifd >= 0 && it.dir_wd < 0
                && let Some(dir) = &it.dir
            {
                let wd = unsafe {
                    libc::inotify_add_watch(
                        ifd,
                        dir.as_ptr(),
                        libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_DELETE,
                    )
                };
                if wd >= 0 {
                    it.dir_wd = wd;
                } else {
                    need_poll_fallback = true;
                }
            }
            let Ok(st) = std::fs::metadata(it.path) else {
                if it.file_wd >= 0 && ifd >= 0 {
                    unsafe { libc::inotify_rm_watch(ifd, it.file_wd) };
                    it.file_wd = -1;
                }
                it.cur = None;
                continue;
            };
            let ino = inode(&st);
            if it.cur.as_ref().is_none_or(|(i, _)| *i != ino) {
                if let Ok(mut f) = std::fs::File::open(it.path) {
                    if it.first {
                        let _ = f.seek(SeekFrom::End(0)); // старые активации не переигрываем
                        it.first = false;
                    }
                    it.part.clear();
                    it.cur = Some((ino, BufReader::with_capacity(8192, f)));
                    if ifd >= 0 {
                        if it.file_wd >= 0 {
                            unsafe { libc::inotify_rm_watch(ifd, it.file_wd) };
                            it.file_wd = -1;
                        }
                        if let Some(fc) = &it.file_cstr {
                            let wd = unsafe {
                                libc::inotify_add_watch(
                                    ifd,
                                    fc.as_ptr(),
                                    libc::IN_MODIFY | libc::IN_ATTRIB | libc::IN_MOVE_SELF | libc::IN_DELETE_SELF,
                                )
                            };
                            if wd >= 0 {
                                it.file_wd = wd;
                            }
                        }
                    }
                }
            }
            if it.cur.is_some() && it.file_wd < 0 {
                need_poll_fallback = true;
            }
            if let Some((_, rd)) = it.cur.as_mut() {
                loop {
                    match rd.read_line(&mut it.part) {
                        Ok(0) | Err(_) => break,
                        Ok(_) if it.part.ends_with('\n') => {
                            (it.on_line)(&it.part);
                            it.part.clear();
                        }
                        Ok(_) => {} // строка ещё дописывается — ждём продолжения
                    }
                }
            }
        }
        if ifd < 0 {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        let timeout_ms = if need_poll_fallback { 1000 } else { -1 };
        let mut pfd = libc::pollfd {
            fd: ifd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            while unsafe { libc::read(ifd, ev_buf.as_mut_ptr().cast(), ev_buf.len()) } > 0 {}
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn follow_logs_loop(watches: Vec<(&'static str, Box<dyn Fn(&str) + Send + 'static>)>) {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    struct Item {
        path: &'static str,
        on_line: Box<dyn Fn(&str) + Send + 'static>,
        cur: Option<(u64, BufReader<std::fs::File>)>,
        first: bool,
        part: String,
    }
    let mut items: Vec<Item> = watches
        .into_iter()
        .map(|(path, on_line)| Item {
            path,
            on_line,
            cur: None,
            first: true,
            part: String::new(),
        })
        .collect();
    loop {
        std::thread::sleep(Duration::from_millis(250));
        for it in &mut items {
            let Ok(st) = std::fs::metadata(it.path) else { continue };
            let ino = inode(&st);
            if it.cur.as_ref().is_none_or(|(i, _)| *i != ino) {
                let Ok(mut f) = std::fs::File::open(it.path) else { continue };
                if it.first {
                    let _ = f.seek(SeekFrom::End(0));
                    it.first = false;
                }
                it.part.clear();
                it.cur = Some((ino, BufReader::with_capacity(8192, f)));
            }
            let (_, rd) = it.cur.as_mut().unwrap();
            loop {
                match rd.read_line(&mut it.part) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if it.part.ends_with('\n') => {
                        (it.on_line)(&it.part);
                        it.part.clear();
                    }
                    Ok(_) => {}
                }
            }
        }
    }
}

#[cfg(unix)]
fn inode(m: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    m.ino()
}

#[cfg(not(unix))]
fn inode(_: &std::fs::Metadata) -> u64 {
    1
}

const LAUNCH: &str = "/system/vendor/quasar/launch.json";
const RESTART_MARK: &str = "/tmp/jarvisd/alice-mic-restarted"; // /tmp в памяти: не больше раза за загрузку
const RUN_SCRIPT: &str = "/system/vendor/quasar/run.sh";
const RESTART_SHELL: &str = "killall quasar_launcher2; i=0; while pidof maind >/dev/null && [ $i -lt 20 ]; do sleep 0.5; i=$((i+1)); done; \
killall -9 maind 2>/dev/null; sleep 1; start-stop-daemon -S -b -x /system/vendor/quasar/run.sh";

/// Профиль с vqe_tap.so подложен, Алиса работает, но библиотеки в ней нет — она запустилась раньше нас.
fn misses_tap(mounts: &str, maps: &[String]) -> bool {
    mounts.contains(&format!(" {LAUNCH} ")) && !maps.is_empty() && !maps.iter().any(|m| m.contains("vqe_tap"))
}

fn is_voice_daemon(cmdline: &[u8]) -> bool {
    let mut args = cmdline.split(|&byte| byte == 0);
    args.next().is_some_and(jarvis_station::quasar::is_voice_daemon)
        && args.any(jarvis_station::quasar::is_voice_role)
}

fn voice_daemon_processes() -> impl Iterator<Item = (std::path::PathBuf, bool)> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|entry| {
        let path = entry.path();
        if !path.file_name().is_some_and(|name| name.to_string_lossy().bytes().all(|c| c.is_ascii_digit())) {
            return None;
        }
        let cmd = std::fs::read(path.join("cmdline")).ok()?;
        if !is_voice_daemon(&cmd) {
            return None;
        }
        let factory_midi = cmd.split(|&byte| byte == 0).skip(1).any(|arg| arg == b"--cucumber");
        Some((path, factory_midi))
    })
}

pub(crate) fn voice_daemon_running() -> bool {
    voice_daemon_processes().next().is_some()
}

/// Запущена ли Алиса. Список процессов читаем не чаще раза в две секунды.
pub(crate) fn present() -> bool {
    static CACHE: std::sync::Mutex<Option<(Instant, bool)>> = std::sync::Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    if let Some((at, running)) = *cache && at.elapsed() < Duration::from_secs(2) {
        return running;
    }
    let running = voice_daemon_running();
    *cache = Some((Instant::now(), running));
    running
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn is_factory_midi_running() -> bool {
    voice_daemon_processes().any(|(_, factory)| factory)
}

const CLOCK_SETTINGS: &str = "/data/quasar/data/clock_display_settings.dat";

/// Настройки часов прошивки: рисует ли Алиса время сама.
fn firmware_clock_on(raw: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else { return true };
    ["isClockOn", "clockEnabled"].iter().all(|k| v.get(*k).and_then(|x| x.as_bool()) != Some(false))
}

/// Есть ли запущенная Алиса, чьи часы ещё активны по настройкам прошивки.
pub(crate) fn alice_owns_clock() -> bool {
    present() && std::fs::read_to_string(CLOCK_SETTINGS).map_or(true, |raw| firmware_clock_on(&raw))
}

/// Кольцо рисует сама Алиса (настройка «Стандартные анимации»). Читает подсветка музыки.
static DRAWS_RING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn draws_ring() -> bool {
    DRAWS_RING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Кому рисовать: настройка включена и Алиса запущена. Блокирует на чтение /proc.
pub(crate) fn ring_owner(wanted: bool) -> bool {
    let draws = wanted && voice_daemon_running();
    DRAWS_RING.store(draws, std::sync::atomic::Ordering::Relaxed);
    draws
}

/// Дисплей занят часами Алисы. На Миди Джарвис один раз тихо выключает их и рисует свои,
/// чтобы работали его настройки. Пока прошивка не записала, что её часы выключены, дисплей остаётся
/// за ней: два источника не должны мигать поверх друг друга.
pub(crate) fn clock_belongs_to_alice(take_over: bool) -> bool {
    static CACHE: std::sync::Mutex<Option<(Instant, bool)>> = std::sync::Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    if let Some((at, alice)) = *cache && at.elapsed() < Duration::from_secs(2) {
        return alice;
    }
    let alice = if take_over { alice_owns_clock() } else { present() };
    *cache = Some((Instant::now(), alice));
    drop(cache);
    if alice && take_over {
        request_clock_off();
    }
    alice
}

/// Пора ли просить снова: принятую просьбу не повторяем 5 минут, а неудачную (Алиса ещё
/// поднимается и порт закрыт) повторяем через 15 секунд. Иначе часы 5 минут рисовались дважды.
fn clock_request_due(last: Option<(Instant, bool)>, now: Instant) -> bool {
    last.is_none_or(|(at, accepted)| {
        now.saturating_duration_since(at) >= Duration::from_secs(if accepted { 300 } else { 15 })
    })
}

fn request_clock_off() {
    /// Когда просили и приняла ли просьбу Алиса.
    static LAST: std::sync::Mutex<Option<(Instant, bool)>> = std::sync::Mutex::new(None);
    let now = Instant::now();
    {
        let mut last = LAST.lock().unwrap();
        if !clock_request_due(*last, now) {
            return;
        }
        *last = Some((now, false));
    }
    std::thread::spawn(|| match text("выключи часы", true) {
        Ok(()) => {
            if let Some(last) = LAST.lock().unwrap().as_mut() {
                last.1 = true;
            }
            log::info!("Часы Алисы: попросил выключить, дисплей рисует Джарвис");
        }
        Err(e) => log::warn!("Часы Алисы не выключены, повторю через 15 с: {e}"),
    });
}

// A second wake owner is safe only when the voice service has a single,
 // unambiguous Yandex activation model. Unknown layouts stay disabled.
fn mapped_wake(maps: &str) -> &'static str {
    let mut found = "unknown";
    for line in maps.lines() {
        let Some((_,path)) = line.split_once("/spotter_models/activation/") else { continue };
        let name = match path.split('/').next() {
            Some("alisa") => "alice",
            Some("yandex") => "yandex",
            _ => return "unknown",
        };
        if found != "unknown" && found != name { return "unknown"; }
        found = name;
    }
    found
}

fn configured_wake(raw: &[u8], mapped: &'static str) -> &'static str {
    // The Station 2 cache wraps JSON in binary data. A device override may
    // differ from the account default. Require a matching live model too.
    #[derive(serde::Deserialize)]
    struct WakeConfig<'a> {
        #[serde(borrow)]
        spotter: &'a str,
    }
    let marker = br#""device_config":"#;
    let mut offsets = raw.windows(marker.len()).enumerate()
        .filter_map(|(i, w)| (w == marker).then_some(i + marker.len()));
    if let Some(start) = offsets.next() {
        if offsets.next().is_some() { return "unknown"; }
        let mut de = serde_json::Deserializer::from_slice(&raw[start..]);
        let Ok(WakeConfig { spotter }) = serde::Deserialize::deserialize(&mut de) else {
            return "unknown";
        };
        return match (mapped, spotter) {
            ("alice", "alisa") | ("yandex", "yandex") => mapped,
            _ => "unknown",
        };
    }
    // Older caches have only a single setting.
    let has = |key: &[u8]| raw.windows(key.len()).any(|w| w == key);
    match (mapped, has(br#""spotter":"alisa""#), has(br#""spotter":"yandex""#)) {
        ("alice",true,false) => "alice",
        ("yandex",false,true) => "yandex",
        _ => "unknown",
    }
}

#[path = "local_wake.rs"]
pub(crate) mod local_wake;

pub(crate) fn factory_wake() -> &'static str {
    let mut roles = voice_daemon_processes();
    let Some((path,_)) = roles.next() else { return "unknown" };
    if roles.next().is_some() { return "unknown"; }
    if local_wake::enabled() { return local_wake::current(&path); }
    let mapped = std::fs::read_to_string(path.join("maps")).map(|m| mapped_wake(&m)).unwrap_or("unknown");
    let Ok(config) = std::fs::read("/data/quasar/data/user_config.dat") else { return "unknown" };
    configured_wake(&config,mapped)
}

#[test]
fn hybrid_requires_unambiguous_native_name() {
    let y = "/system/vendor/quasar/spotter_models/activation/yandex/acoustic_model.nnet";
    let a = "/system/vendor/quasar/spotter_models/activation/alisa/acoustic_model.nnet";
    assert_eq!(mapped_wake(y),"yandex");
    assert_eq!(mapped_wake(a),"alice");
    assert_eq!(mapped_wake(&format!("{y}\n{a}")),"unknown");
    assert_eq!(mapped_wake(""),"unknown");
    let scoped = br#"prefix{"account_config":{"spotter":"alisa"},"device_config":{"spotter":"yandex","extra":1}}suffix"#;
    assert_eq!(configured_wake(scoped, "yandex"), "yandex");
    assert_eq!(configured_wake(scoped, "alice"), "unknown");
    assert_eq!(configured_wake(br#"{"device_config":{"spotter":"yandex""#, "yandex"), "unknown");
    assert_eq!(configured_wake(br#"{"device_config":{},"account_config":{"spotter":"yandex"}}"#, "yandex"), "unknown");
    assert_eq!(configured_wake(br#"{"device_config":{"spotter":"alisa","spotter":"yandex"}}"#, "yandex"), "unknown");
    let cfg = br#"{"spotter":"yandex"}"#;
    assert_eq!(configured_wake(cfg, "yandex"),"yandex");
    assert_eq!(configured_wake(cfg, "alice"),"unknown");
    assert_eq!(configured_wake(br#"["spotter":"yandex","spotter":"alisa"]"#, "yandex"),"unknown");
}

pub(crate) fn voice_daemon_maps() -> Vec<String> {
    voice_daemon_processes()
        .filter_map(|(path, _)| std::fs::read_to_string(path.join("maps")).ok())
        .collect()
}

fn skip_mic_restart(model_id: &str) -> bool {
    model_id == "street"
}

#[cfg(target_os = "linux")]
fn stalled_capture_daemon(mic: &crate::audio::Mic, model_id: &str) -> Option<i32> {
    use std::{fs, path::Path};
    if !matches!(model_id, "lite" | "mini2") || mic.is_muted() || !mic.received_frames() {
        return None;
    }
    let uptime = fs::read_to_string("/proc/uptime").ok()?;
    if uptime.split_whitespace().next()?.parse::<f64>().ok()? > 180.0 {
        return None;
    }
    if fs::read_to_string("/proc/asound/card0/pcm1c/sub0/status").ok()?.trim() != "closed" {
        return None;
    }
    voice_daemon_processes().find_map(|(path, factory_midi)| {
        let cmdline = fs::read(path.join("cmdline")).ok()?;
        if factory_midi || !fs::read_to_string(path.join("maps")).ok()?.lines()
            .any(|line| line.ends_with("/vqe_tap.so"))
            || !cmdline.split(|byte| *byte == 0).any(|arg| arg == b"--platformd")
        {
            return None;
        }
        let status = fs::read_to_string(path.join("status")).ok()?;
        let parent = status.lines().find_map(|line| line.strip_prefix("PPid:"))?.trim();
        let launcher = fs::read_link(Path::new("/proc").join(parent).join("exe")).ok()?;
        if !launcher.starts_with("/system") || launcher.file_name()?.to_str()? != "quasar_launcher2" {
            return None;
        }
        path.file_name()?.to_str()?.parse().ok()
    })
}

/// На Midi/Mini Алиса стартует раньше нас со штатным профилем — микрофона нет, пока её не перезапустить.
pub fn watch_mic(mic: std::sync::Arc<crate::audio::Mic>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(25));
        if mic.online() || mic.is_muted() || std::path::Path::new("/data/opt/jarvisd/no-alice").exists()
            || std::path::Path::new("/data/opt/jarvisd/no-mic").exists()
        {
            return;
        }
        let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        let model_id = crate::hardware::station_model().id;
        #[cfg(target_os = "linux")]
        let stalled = stalled_capture_daemon(&mic, model_id);
        #[cfg(not(target_os = "linux"))]
        let stalled: Option<i32> = None;
        if stalled.is_none() && !misses_tap(&mounts, &voice_daemon_maps()) {
            return;
        }
        // The restart sequence below is for the current Quasar launcher.
        if voice_daemon_processes().any(|(_, factory_midi)| factory_midi) {
            log::info!("микрофон: на заводской прошивке Миди подключение завершится после перезагрузки колонки");
            return;
        }
        if skip_mic_restart(model_id) {
            log::info!(
                "микрофон: на Станции Стрит автоперезапуск Алисы отключён, чтобы не нарушать работу dsp_service"
            );
            return;
        }
        if std::path::Path::new(RESTART_MARK).exists() {
            log::info!("микрофон: Алиса снова без vqe_tap.so — второй раз не перезапускаю, нужна перезагрузка колонки");
            return;
        }
        if stalled.is_none() && !std::path::Path::new(RUN_SCRIPT).exists() {
            log::info!("микрофон: Алиса запустилась раньше Джарвиса, а {RUN_SCRIPT} нет — перезапускать не рискую, перезагрузите колонку");
            return;
        }
        if std::fs::OpenOptions::new().create_new(true).write(true).open(RESTART_MARK).is_err() {
            return;
        }
        if let Some(pid) = stalled {
            #[cfg(target_os = "linux")]
            {
                if mic.online() || mic.is_muted() || stalled_capture_daemon(&mic, model_id) != Some(pid) {
                    return;
                }
                log::info!("микрофон: штатный захват закрылся после первых кадров, перезапускаю только platformd");
                if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
                    return log::info!("микрофон: platformd не перезапустился: {}", std::io::Error::last_os_error());
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = pid;
        } else {
            log::info!("микрофон: Алиса запустилась раньше Джарвиса (без vqe_tap.so) — перезапускаю Алису");
            match std::process::Command::new("/bin/sh").args(["-c", RESTART_SHELL]).output() {
                Ok(o) if o.status.success() => {}
                Ok(o) => return log::info!("микрофон: перезапуск Алисы не удался: {}", String::from_utf8_lossy(&o.stderr).trim()),
                Err(e) => return log::info!("микрофон: перезапуск Алисы не удался: {e}"),
            }
        }
        for i in 1..=60 {
            std::thread::sleep(Duration::from_secs(1));
            if mic.online() {
                return log::info!("микрофон: после перезапуска Алисы на связи ({i} с)");
            }
        }
        log::info!("микрофон: после перезапуска Алисы звука всё ещё нет");
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[test]
    fn alices_own_timer_on_the_display_is_seen_in_her_log() {
        // Строки настоящего журнала Миди (прошивка 4923786594).
        let counting = "Play animations: [ timer_countdown ] [ timer_countdown ] [ idle.led ] source=onSDKState";
        let ringing = "Play animations: [ /system/vendor/quasar/ledpatterns/ring//timer.led ] \
            [ /system/vendor/quasar/ledpatterns/clock/ringing.binscled.zst ] [ /system/vendor/quasar/ledpatterns/logo/idle.led ]";
        let idle = "Play animations: [ idle.led ] [ idle.scled ] [ idle.led ] source=onSDKState";
        assert_eq!(display_timer(counting), Some(true));
        assert_eq!(display_timer(ringing), Some(true));
        assert_eq!(display_timer(idle), Some(false));
        // Таймер только на кольце, дисплей свободен.
        assert_eq!(display_timer("Play animations: [ timer_countdown ] [ idle.scled ] [ idle.led ]"), Some(false));
        assert_eq!(display_timer("Toggle play/pause"), None);
        assert_eq!(display_timer("Play animations: [ timer_countdown"), None);
        // Мини 2: своё «слушаю» и конец ответа.
        let listening = "[device_state_handler.cpp:743] Play animations: [ /system/vendor/quasar/ledpatterns/oknix/alice_listening.led ] \
            [ /system/vendor/quasar/ledpatterns/clock/alice_listening.binscled.zst ] source=onSDKState";
        assert_eq!([listening, ringing, counting, idle, "Toggle play/pause"].map(ring_busy),
            [Some(true), Some(true), Some(false), Some(false), None]);
    }

    #[test]
    fn firmware_clock_state_follows_both_flags() {
        let on = r#"{"brightness":0.6,"clockEnabled":true,"isClockOn":true,"showClockDuringDnd":true}"#;
        assert!(firmware_clock_on(on));
        assert!(!firmware_clock_on(&on.replace(r#""isClockOn":true"#, r#""isClockOn":false"#)));
        assert!(!firmware_clock_on(&on.replace(r#""clockEnabled":true"#, r#""clockEnabled":false"#)));
        assert!(firmware_clock_on("not json"));
    }

    #[test]
    fn voice_daemon_match_requires_the_stock_daemon_and_exact_argument() {
        assert!(is_voice_daemon(b"/system/vendor/quasar/maind\0--platformd\0"));
        assert!(is_voice_daemon(b"/system/vendor/quasar/maind\0--cucumber\0"));
        assert!(!is_voice_daemon(b"/system/vendor/quasar/maind\0--cucumber-test\0"));
        assert!(!is_voice_daemon(b"/system/vendor/quasar/maind\0--mediad\0"));
        assert!(!is_voice_daemon(b"/bin/sh\0-c\0maind --platformd\0"));
        assert!(!is_voice_daemon(b"/bin/sh\0--cucumber\0"));
    }

    fn make_event_frame(tag: u64, event_code: u64) -> Vec<u8> {
        let mut ev = vec![];
        pb_int(1, event_code, &mut ev);
        let mut remote = vec![];
        pb_bytes(7, b"AliceCapability", &mut remote);
        pb_bytes(18, &ev, &mut remote);
        let mut env = vec![];
        pb_bytes(252, &remote, &mut env);
        pb_int(253, tag, &mut env);
        let mut out = (env.len() as u32).to_le_bytes().to_vec();
        out.extend(env);
        out
    }

    #[test]
    fn frame_layout() {
        let f = super::frame("пауза", true);
        let n = u32::from_le_bytes(f[..4].try_into().unwrap()) as usize;
        assert_eq!(n, f.len() - 4);
        assert_eq!(&f[4..6], &[0xe2, 0x0f]); // поле 252, длина следом
        assert!(f.ends_with(&[0xe8, 0x0f, 0xd2, 0x01])); // 253=210
        assert!(super::misses_tap(" /system/vendor/quasar/launch.json ", &["libc.so".into()]));

        // Проверка START_VOCALIZE (метод 18, events=1, TVocalizeDirective) и CANCEL (6).
        let vf = super::vocalize_frame("Проверка связи");
        let vn = u32::from_le_bytes(vf[..4].try_into().unwrap()) as usize;
        assert_eq!(vn, vf.len() - 4);
        let env = decode_fields(&vf[4..]).unwrap();
        let PbVal::Bytes(remote_bytes) = env.get(&252).unwrap() else { panic!() };
        let remote = decode_fields(remote_bytes).unwrap();
        let PbVal::Bytes(method_bytes) = remote.get(&8).unwrap() else { panic!() };
        let method = decode_fields(method_bytes).unwrap();
        assert!(matches!(method.get(&1), Some(PbVal::Varint(18))));
        assert!(matches!(method.get(&3), Some(PbVal::Varint(1))));
        let PbVal::Bytes(dir_bytes) = method.get(&13).unwrap() else { panic!() };
        let dir = decode_fields(dir_bytes).unwrap();
        assert!(matches!(dir.get(&1), Some(PbVal::Bytes(b)) if *b == "Проверка связи".as_bytes()));
        assert!(matches!(dir.get(&2), Some(PbVal::Varint(1))));

        let cf = super::cancel_frame();
        let env = decode_fields(&cf[4..]).unwrap();
        let PbVal::Bytes(remote_bytes) = env.get(&252).unwrap() else { panic!() };
        let remote = decode_fields(remote_bytes).unwrap();
        let PbVal::Bytes(method_bytes) = remote.get(&8).unwrap() else { panic!() };
        assert!(matches!(decode_fields(method_bytes).unwrap().get(&1), Some(PbVal::Varint(6))));

        // На «Джарвис» уходит именно STOP_CONVERSATION: код 6 ставил музыку Алисы на паузу.
        let sf = super::stop_conversation_frame();
        let env = decode_fields(&sf[4..]).unwrap();
        let PbVal::Bytes(remote_bytes) = env.get(&252).unwrap() else { panic!() };
        let remote = decode_fields(remote_bytes).unwrap();
        let PbVal::Bytes(method_bytes) = remote.get(&8).unwrap() else { panic!() };
        assert!(matches!(decode_fields(method_bytes).unwrap().get(&1), Some(PbVal::Varint(3))));
    }

    #[test]
    fn failed_clock_request_is_retried_soon() {
        let t0 = Instant::now();
        assert!(super::clock_request_due(None, t0));
        // Алиса ещё поднимается: порт закрыт, повторяем через 15 секунд, а не через 5 минут.
        assert!(!super::clock_request_due(Some((t0, false)), t0 + Duration::from_secs(5)));
        assert!(super::clock_request_due(Some((t0, false)), t0 + Duration::from_secs(16)));
        assert!(!super::clock_request_due(Some((t0, true)), t0 + Duration::from_secs(16)));
        assert!(super::clock_request_due(Some((t0, true)), t0 + Duration::from_secs(301)));
    }

    #[test]
    fn wait_cue_yields_before_start_but_finishes_after_start() {
        use super::ShortCue;
        assert!(ShortCue::preempt(false,true,false));
        assert!(!ShortCue::preempt(false,true,true));
        assert!(ShortCue::preempt(true,true,true));
        assert!(ShortCue::preempt(true,false,true));
        let n = super::Native::default();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut request = subscribe_frame();
            request.extend_from_slice(&vocalize_frame("Секунду"));
            let mut buf = vec![0; request.len()];
            sock.read_exact(&mut buf).unwrap();
            assert_eq!(buf,request);
            sock.write_all(&make_event_frame(3,6)).unwrap();
            sock.set_read_timeout(Some(Duration::from_millis(220))).unwrap();
            let err = sock.read(&mut [0;1]).unwrap_err();
            assert!(matches!(err.kind(),std::io::ErrorKind::WouldBlock|std::io::ErrorKind::TimedOut));
            sock.write_all(&make_event_frame(3,1)).unwrap();
        });
        let ready = std::cell::Cell::new(false);
        vocalize_on(addr,"Секунду",Duration::from_secs(3),|| {
            let audible = n.snapshot().wait_playing();
            if audible { ready.set(true); }
            ShortCue::preempt(false,ready.get(),audible)
        },Some((&n,true))).unwrap();
        server.join().unwrap();
        assert!(ready.get() && !n.snapshot().wait_playing());
    }

    #[test]
    fn native_echo_window_distinguishes_wait_and_reply() {
        let n = super::Native::default();
        let now = std::time::Instant::now;
        assert!(!n.snapshot().protected(now()));
        let cue = n.begin(true);
        assert!(n.snapshot().protected(now()) && !n.snapshot().active());
        drop(cue);
        assert!(n.snapshot().start.is_none() && n.snapshot().protected(now()));
        let reply = n.begin(false);
        assert!(n.snapshot().active() && n.snapshot().protected(now()));
        drop(reply);
        let p = n.snapshot();
        let end = p.end.unwrap();
        assert!(p.protected(end) && !p.active());
        assert!(!p.protected(end + crate::engine::PLAYBACK_TAIL_GRACE));
        let _second = n.begin(false);
        assert!(n.snapshot().active() && n.snapshot().end.is_none());
    }

    #[test]
    fn native_disconnect_after_start_is_a_failure_and_releases_mic() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf);
            sock.write_all(&make_event_frame(3, 6)).unwrap();
        });
        let n = super::Native::default();
        assert!(vocalize_on(addr, "Тест", Duration::from_secs(3), || false, Some((&n, false))).is_err());
        server.join().unwrap();
        assert!(n.snapshot().end.is_some() && !n.snapshot().active());
    }

    #[test]
    fn vocalize_handles_completion_error_and_cancel() {
        // 1. Успешный цикл TTS_STARTED(6) -> TTS_COMPLETED(1).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf);
            sock.write_all(&make_event_frame(3, 6)).unwrap();
            sock.write_all(&make_event_frame(210, 1)).unwrap();
        });
        let native = super::Native::default();
        vocalize_on(addr, "Привет", Duration::from_secs(3), || false, Some((&native, false))).unwrap();
        let p = native.snapshot();
        assert!(p.start.is_some() && p.end >= p.start && !p.active());
        server.join().unwrap();

        // 2. ON_ALICE_ERROR(4) возвращает Err для локального earcon-фоллбека.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf);
            sock.write_all(&make_event_frame(210, 4)).unwrap();
        });
        assert!(vocalize_on(addr, "Ошибка", Duration::from_secs(3), || false, None).is_err());
        server.join().unwrap();

        // 3. Отмена во время озвучки отправляет CANCEL_DIALOG_AND_CLEAR_QUEUE(6).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let c_srv = cancelled.clone();
        let got_cancel = Arc::new(AtomicBool::new(false));
        let gc_srv = got_cancel.clone();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf);
            sock.write_all(&make_event_frame(3, 6)).unwrap();
            std::thread::sleep(Duration::from_millis(80));
            c_srv.store(true, Ordering::SeqCst);
            let mut cancel_buf = [0u8; 256];
            if let Ok(n) = sock.read(&mut cancel_buf)
                && n > 4
                && cancel_buf[..n].windows(cancel_frame().len()).any(|w| w == cancel_frame().as_slice())
            {
                gc_srv.store(true, Ordering::SeqCst);
            }
        });
        vocalize_on(addr, "Длинная фраза", Duration::from_secs(3), || cancelled.load(Ordering::SeqCst), None).unwrap();
        server.join().unwrap();
        assert!(got_cancel.load(Ordering::SeqCst));
    }

    #[test]
    fn skip_mic_restart_only_protects_street() {
        assert!(super::skip_mic_restart("street"));
        assert!(!super::skip_mic_restart("midi"));
        assert!(!super::skip_mic_restart("lite"));
        assert!(!super::skip_mic_restart("mini2"));
        assert!(!super::skip_mic_restart("unknown"));
    }

    #[test]
    fn text_on_delivers_frame_without_rst_when_server_writes_back() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let mut len_buf = [0u8; 4];
            sock.read_exact(&mut len_buf).unwrap();
            let size = u32::from_le_bytes(len_buf) as usize;
            let mut body = vec![0u8; size];
            sock.read_exact(&mut body).unwrap();
            sock.write_all(&make_event_frame(210, 6)).unwrap();
            let _ = sock.flush();
            let mut extra = [0u8; 16];
            sock.read(&mut extra)
        });
        super::text_on(addr, "привет", false).unwrap();
        let eof = server.join().unwrap().unwrap();
        assert_eq!(eof, 0);
    }

    #[test]
    fn text_on_returns_err_when_peer_resets_before_reply() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            // Не читаем входящий кадр клиента и ждём его отправки: закрытие сокета
            // с непрочитанными данными в буфере даёт TCP RST (Connection reset by peer).
            std::thread::sleep(Duration::from_millis(30));
            drop(sock);
        });
        let err = super::text_on(addr, "привет", false).unwrap_err();
        server.join().unwrap();
        assert!(err.contains("Алиса сбросила соединение"), "unexpected err: {err}");
    }
}
