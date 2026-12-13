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
    broken: Option<Instant>, // последний неудачный запуск: не перезапускать с нарастающей задержкой
    fail_streak: u32,
}

const QUASAR_LIBS: &str = "/system/vendor/quasar/libs";

pub(crate) fn quasar_ld_library_path(existing: Option<&str>) -> String {
    let Some(existing) = existing.map(str::trim).filter(|s| !s.is_empty()) else {
        return QUASAR_LIBS.into();
    };
    if existing.split(':').any(|p| p == QUASAR_LIBS) {
        existing.into()
    } else {
        format!("{QUASAR_LIBS}:{existing}")
    }
}

fn retry_delay(fail_streak: u32) -> Duration {
    match fail_streak {
        0 | 1 => Duration::from_secs(60),
        2 => Duration::from_secs(300),
        _ => Duration::from_secs(1800),
    }
}

fn format_spotcmd_stderr(raw: &str) -> String {
    let joined = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    let mut out: String = joined.chars().take(400).collect();
    if joined.chars().count() > 400 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_elf_abi_instead_of_kernel_architecture() {
        let path = std::env::temp_dir().join(format!("jarvis-spot-elf-{}", crate::settings::rand_hex(6)));
        let mut header = [0; 20];
        header[..6].copy_from_slice(b"\x7fELF\x01\x01");
        header[18] = 40;
        std::fs::write(&path, header).unwrap();
        assert_eq!(elf_arch(&path), Some((1, 40)));
        header[4] = 2;
        header[18] = 183;
        std::fs::write(&path, header).unwrap();
        assert_eq!(elf_arch(&path), Some((2, 183)));
        std::fs::write(&path, b"not ELF").unwrap();
        assert_eq!(elf_arch(&path), None);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn ld_library_path_backoff_and_stderr_formatting() {
        assert_eq!(quasar_ld_library_path(None), "/system/vendor/quasar/libs");
        assert_eq!(quasar_ld_library_path(Some("")), "/system/vendor/quasar/libs");
        assert_eq!(
            quasar_ld_library_path(Some("/vendor/lib")),
            "/system/vendor/quasar/libs:/vendor/lib"
        );
        assert_eq!(
            quasar_ld_library_path(Some("/system/vendor/quasar/libs:/vendor/lib")),
            "/system/vendor/quasar/libs:/vendor/lib"
        );

        assert_eq!(retry_delay(0), Duration::from_secs(60));
        assert_eq!(retry_delay(1), Duration::from_secs(60));
        assert_eq!(retry_delay(2), Duration::from_secs(300));
        assert_eq!(retry_delay(3), Duration::from_secs(1800));
        assert_eq!(retry_delay(10), Duration::from_secs(1800));

        assert_eq!(format_spotcmd_stderr("\n  spotcmd: err1 \n\n  err2  \n"), "spotcmd: err1 | err2");
        let long = "x".repeat(450);
        let clipped = format_spotcmd_stderr(&long);
        assert_eq!(clipped.chars().count(), 401);
        assert!(clipped.ends_with('…'));

        let sample = serde_json::json!({
            "models": [
                {"type": "activation/alisa", "path": "/data/quasar/spotter_model/alisa"},
                {"type": "command", "path": "/data/quasar/spotter_model/cmd"}
            ]
        });
        assert_eq!(
            model_by_type(&sample, "activation/alisa"),
            Some(Path::new("/data/quasar/spotter_model/alisa"))
        );
        assert_eq!(
            model_by_type(&sample, "command"),
            Some(Path::new("/data/quasar/spotter_model/cmd"))
        );
        assert_eq!(model_by_type(&sample, "unknown"), None);
    }
}

const IDLE_STOP: Duration = Duration::from_secs(120);

pub struct CmdSpotter {
    path: PathBuf,
    model: Option<PathBuf>,
    max_audio_bridge: bool,
    words: Option<std::collections::BTreeSet<String>>,
    on_hit: OnHit,
    st: Arc<Mutex<St>>,
    active: Arc<AtomicBool>,
}

#[cfg(any(target_os = "linux", test))]
fn elf_arch(path: &Path) -> Option<(u8, u16)> {
    use std::io::Read;
    let mut header = [0; 20];
    std::fs::File::open(path).ok()?.read_exact(&mut header).ok()?;
    (header.starts_with(b"\x7fELF") && header[5] == 1)
        .then(|| (header[4], u16::from_le_bytes([header[18], header[19]])))
}

#[cfg(target_os = "linux")]
fn prepare_spotcmd(path: &Path) -> Result<(), &'static str> {
    let library = Path::new("/system/vendor/quasar/libs/libyandex_evil.so");
    let arch = elf_arch(library).ok_or("штатная библиотека команд недоступна")?;
    let loader = match arch {
        (1, 40) => "/lib/ld-linux-armhf.so.3",
        (2, 183) => "/lib/ld-linux-aarch64.so.1",
        _ => return Err("архитектура штатной библиотеки команд не поддерживается"),
    };
    if !Path::new(loader).is_file() {
        return Err("на прошивке нет загрузчика для распознавателя");
    }
    // ARM64 ships with the core so that updating from an older release can fix
    // the existing ARMHF helper without a full reinstall.
    #[cfg(bundled_spotcmd_arm64)]
    if arch == (2, 183) {
        let bundled = include_bytes!(env!("JARVIS_SPOTCMD_ARM64_PATH"));
        if std::fs::read(path).as_deref().is_ok_and(|bytes| bytes == bundled) {
            return Ok(());
        }
        crate::settings::write_atomic(path, bundled, 0o755)
            .map_err(|_| "не удалось обновить распознаватель")?;
    }
    if elf_arch(path) != Some(arch) {
        return Err("архитектура распознавателя не совпадает с библиотекой прошивки");
    }
    Ok(())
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
        #[cfg(target_os = "linux")]
        if let Err(reason) = prepare_spotcmd(&path) {
            log::info!("команды: распознаватель недоступен: {reason}");
            return None;
        }
        path.exists().then(|| CmdSpotter {
            path,
            model: None,
            max_audio_bridge: false,
            words: station_words(),
            on_hit,
            st: Arc::default(),
            active: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn new_with_model(data: &Path, model: PathBuf, on_hit: OnHit) -> Option<CmdSpotter> {
        let is_max_model = max_alisa_model().as_deref() == Some(model.as_path());
        let path = data.join(if is_max_model { "max-alisa-spot" } else { "spotcmd" });
        #[cfg(target_os = "linux")]
        if !is_max_model {
            if let Err(reason) = prepare_spotcmd(&path) {
                log::info!("активация: распознаватель недоступен: {reason}");
                return None;
            }
        }
        (path.is_file() && model.join("flags.txt").is_file()).then(|| CmdSpotter {
            path,
            model: Some(model),
            max_audio_bridge: is_max_model,
            words: None,
            on_hit,
            st: Arc::default(),
            active: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn uses_max_audio_bridge(&self) -> bool {
        self.max_audio_bridge
    }

    pub fn stop_now(&self) {
        if !self.active.load(Ordering::Acquire) && self.st.lock().unwrap().child.is_none() {
            return;
        }
        let mut st = self.st.lock().unwrap();
        st.child = None;
        st.feed = None;
        self.active.store(false, Ordering::Release);
    }

    pub fn recognizes(&self, phrase: &str) -> Option<bool> {
        self.words.as_ref().map(|words| words.contains(phrase))
    }

    /// Кадр микрофона, пока Джарвис занят. Запускает распознаватель, если он ещё не работает.
    pub fn feed(&self, pcm: &[i16]) {
        let mut st = self.st.lock().unwrap();
        st.last_on = Some(Instant::now());
        if st.child.is_none()
            && st.broken.is_none_or(|t| t.elapsed() > retry_delay(st.fail_streak))
        {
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
        if let Some(model) = &self.model {
            cmd.arg(model);
        }
        cmd.env(
            "LD_LIBRARY_PATH",
            quasar_ld_library_path(std::env::var("LD_LIBRARY_PATH").ok().as_deref()),
        );
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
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
                st.fail_streak = st.fail_streak.saturating_add(1);
                let next_s = retry_delay(st.fail_streak).as_secs();
                log::info!("команды: распознаватель не запустился: {e} — попробую через {next_s} с");
                st.broken = Some(Instant::now());
                return;
            }
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            st.fail_streak = st.fail_streak.saturating_add(1);
            st.broken = Some(Instant::now());
            return;
        };
        let err_thread = child.stderr.take().map(|stderr| {
            std::thread::Builder::new()
                .name("spotcmd-err".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    let mut lines = std::collections::VecDeque::<String>::new();
                    let mut total_bytes = 0usize;
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let owned = trimmed.to_string();
                        total_bytes += owned.len() + 1;
                        lines.push_back(owned);
                        while total_bytes > 2048 {
                            if let Some(old) = lines.pop_front() {
                                total_bytes = total_bytes.saturating_sub(old.len() + 1);
                            } else {
                                break;
                            }
                        }
                    }
                    lines.into_iter().collect::<Vec<_>>().join("\n")
                })
                .ok()
        }).flatten();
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
            let err_raw = err_thread.and_then(|h| h.join().ok()).unwrap_or_default();
            let detail = format_spotcmd_stderr(&err_raw);
            let mut st = shared.lock().unwrap();
            if st.child == Some(pid) {
                st.child = None;
                st.feed = None;
                active.store(false, Ordering::Release);
                if started.elapsed() < Duration::from_secs(5) {
                    st.fail_streak = st.fail_streak.saturating_add(1);
                    let next_s = retry_delay(st.fail_streak).as_secs();
                    if detail.is_empty() {
                        log::info!("команды: распознаватель сразу завершился ({status:?}) — попробую через {next_s} с");
                    } else {
                        log::info!("команды: распознаватель сразу завершился ({status:?}): {detail} — попробую через {next_s} с");
                    }
                    st.broken = Some(Instant::now());
                } else {
                    st.fail_streak = 0;
                }
            }
        });
    }
}


// Use the same updated model or firmware fallback as station/spotcmd.c.
fn model_by_type<'a>(v: &'a serde_json::Value, kind: &str) -> Option<&'a Path> {
    match v {
        serde_json::Value::Object(o) => {
            if o.get("type").and_then(|v| v.as_str()) == Some(kind) {
                return o.get("path")?.as_str().map(Path::new);
            }
            o.values().find_map(|child| model_by_type(child, kind))
        }
        serde_json::Value::Array(items) => items.iter().find_map(|item| model_by_type(item, kind)),
        _ => None,
    }
}

fn valid_model_by_type<'a>(v: &'a serde_json::Value, kind: &str) -> Option<&'a Path> {
    match v {
        serde_json::Value::Object(o) => {
            if o.get("type").and_then(|v| v.as_str()) == Some(kind)
                && let Some(path) = o.get("path").and_then(|v| v.as_str()).map(Path::new)
                && path.join("flags.txt").is_file()
            {
                return Some(path);
            }
            o.values().find_map(|child| valid_model_by_type(child, kind))
        }
        serde_json::Value::Array(items) => items.iter().find_map(|item| valid_model_by_type(item, kind)),
        _ => None,
    }
}

fn max_alisa_model() -> Option<PathBuf> {
    let path = std::env::var_os("JARVIS_MAX_MODEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/local/yajarvis-alisa-model"));
    (path.join("flags.txt").is_file() && path.join("model.tflite").is_file()).then_some(path)
}

pub fn activation_model_dir_for(kind: &str) -> Option<PathBuf> {
    if kind == "alisa" && let Some(model) = max_alisa_model() {
        return Some(model);
    }
    let model_type = format!("activation/{kind}");
    let config = std::fs::read("/data/quasar/data/spotter.json")
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    if let Some(dir) = config.as_ref().and_then(|v| valid_model_by_type(v, &model_type)) {
        return Some(dir.to_path_buf());
    }
    let fallback = Path::new("/system/vendor/quasar/spotter_models/activation").join(kind);
    fallback.join("flags.txt").is_file().then_some(fallback)
}

pub fn activation_model_dir() -> Option<PathBuf> {
    activation_model_dir_for("alisa")
}

fn station_words() -> Option<std::collections::BTreeSet<String>> {
    let config = std::fs::read("/data/quasar/data/spotter.json").ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let dir = config.as_ref().and_then(|v| model_by_type(v, "command"))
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
