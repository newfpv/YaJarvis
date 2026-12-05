//! Мгновенные команды во время разговора: «стоп», «хватит», «пауза», «громче», «тише». Их слышит
//! штатный распознаватель команд Станции (программа spotcmd рядом с ядром) прямо на колонке,
//! без интернета и без расшифровки. Запущен он только пока Джарвис занят: в остальное время
//! процессор не тратится.

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};

pub type OnHit = Arc<dyn Fn(String) + Send + Sync>;

#[derive(Default)]
struct St {
    child: Option<u32>,
    feed: Option<SyncSender<Vec<i16>>>,
    last_on: Option<Instant>,
    broken: Option<Instant>, // последний неудачный запуск: не перезапускать чаще раза в минуту
}

const IDLE_STOP: Duration = Duration::from_secs(120);

pub struct CmdSpotter {
    path: PathBuf,
    words: Option<std::collections::BTreeSet<String>>,
    on_hit: OnHit,
    st: Arc<Mutex<St>>,
    active: Arc<AtomicBool>,
}

impl Drop for CmdSpotter {
    fn drop(&mut self) {
        if let Ok(mut st) = self.st.lock() {
            st.child = None;
            st.feed = None;
            self.active.store(false, Ordering::Release);
        }
    }
}

impl CmdSpotter {
    /// None — программы spotcmd рядом нет (не та колонка или старая установка).
    pub fn new(data: &Path, on_hit: OnHit) -> Option<CmdSpotter> {
        let path = data.join("spotcmd");
        path.exists().then(|| CmdSpotter { path, words: station_words(), on_hit, st: Arc::default(), active: Arc::new(AtomicBool::new(false)) })
    }

    pub fn recognizes(&self, phrase: &str) -> Option<bool> {
        self.words.as_ref().map(|words| words.contains(phrase))
    }

    /// Кадр микрофона, пока Джарвис занят. Запускает распознаватель, если он ещё не работает.
    pub fn feed(&self, pcm: &[i16]) {
        let mut st = self.st.lock().unwrap();
        st.last_on = Some(Instant::now());
        if st.child.is_none() && st.broken.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            self.start(&mut st);
        }
        if let Some(f) = &st.feed
            && let Err(TrySendError::Disconnected(_)) = f.try_send(pcm.to_vec())
        {
            st.feed = None; // не успевает — кадр пропускаем, Джарвис не ждёт
        }
    }

    /// Джарвис свободен: через 120 с распознаватель выключается (закрытый вход — он завершится сам).
    pub fn idle(&self) {
        if !self.active.load(Ordering::Relaxed) {
            return;
        }
        let mut st = self.st.lock().unwrap();
        if st.child.is_some() && st.last_on.is_some_and(|t| t.elapsed() > IDLE_STOP) {
            st.child = None;
            st.feed = None;
            self.active.store(false, Ordering::Release);
        }
    }

    fn start(&self, st: &mut St) {
        let mut cmd = Command::new(&self.path);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(unix)]
        unsafe {
            use std::os::unix::process::CommandExt;
            let parent_pid = std::process::id() as libc::pid_t;
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
        let mut child: Child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                log::info!("команды: распознаватель не запустился: {e}");
                st.broken = Some(Instant::now());
                return;
            }
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            st.broken = Some(Instant::now());
            return;
        };
        let (tx, rx) = sync_channel::<Vec<i16>>(64);
        let pid = child.id();
        st.child = Some(pid);
        st.feed = Some(tx);
        self.active.store(true, Ordering::Release);
        let started = Instant::now();
        let _ = std::thread::Builder::new().name("spotcmd-in".into()).stack_size(128 * 1024).spawn(move || {
            let mut stdin: ChildStdin = stdin;
            for pcm in rx {
                let mut buf = Vec::with_capacity(pcm.len() * 2);
                for v in pcm {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                if stdin.write_all(&buf).is_err() {
                    break;
                }
            }
        });
        let (on_hit, shared, active) = (self.on_hit.clone(), self.st.clone(), self.active.clone());
        let _ = std::thread::Builder::new().name("spotcmd-out".into()).stack_size(128 * 1024).spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(p) = line.strip_prefix("HIT ") {
                    on_hit(p.trim().to_string());
                }
            }
            let status = child.wait();
            let mut st = shared.lock().unwrap();
            if st.child == Some(pid) {
                st.child = None;
                st.feed = None;
                active.store(false, Ordering::Release);
                if started.elapsed() < Duration::from_secs(5) {
                    log::info!("команды: распознаватель сразу завершился ({status:?}) — попробую через минуту");
                    st.broken = Some(Instant::now());
                }
            }
        });
    }
}


// Use the same updated model or firmware fallback as station/spotcmd.c.
fn command_model(v: &serde_json::Value) -> Option<&Path> {
    match v {
        serde_json::Value::Object(o) => {
            if o.get("type").and_then(|v| v.as_str()) == Some("command") {
                return o.get("path")?.as_str().map(Path::new);
            }
            o.values().find_map(command_model)
        }
        serde_json::Value::Array(items) => items.iter().find_map(command_model),
        _ => None,
    }
}

fn station_words() -> Option<std::collections::BTreeSet<String>> {
    let config = std::fs::read("/data/quasar/data/spotter.json").ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let dir = config.as_ref().and_then(command_model)
        .filter(|p| p.join("flags.txt").is_file())
        .unwrap_or(Path::new("/system/vendor/quasar/spotter_models/command"));
    let text = std::fs::read_to_string(dir.join("words.txt")).ok()?;
    let words: std::collections::BTreeSet<_> = text.lines().filter_map(|line| {
        let (word, index) = line.trim().rsplit_once(char::is_whitespace)?;
        index.parse::<u32>().ok()?;
        (word != "SIL").then(|| crate::fastcmd::norm_text(word))
    }).collect();
    (!words.is_empty()).then_some(words)
}
