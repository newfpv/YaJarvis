use jarvis_station::{CORE, FAILURE, NEXT, PENDING, PREVIOUS, PROBATION, Pending, atomic, sha256, sync_dir};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let data = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| "/data/opt/jarvisd".into());
    let runtime = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| "/tmp/jarvisd".into());
    fs::create_dir_all(&runtime)?;
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGTERM, signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, signal as *const () as libc::sighandler_t);
    }
    // Полный /tmp или сбой диска — не повод оставить колонку без Джарвиса до перезагрузки.
    loop {
        match supervise(&data, &runtime) {
            Ok(()) => return Ok(()),
            Err(error) => eprintln!("jarvis-supervisor: {error}, пробую снова"),
        }
        sleep_interruptible(Duration::from_secs(10));
        if STOP.load(Ordering::Relaxed) {
            return Ok(());
        }
    }
}

/// Сколько раз за включение перезапускаем ядро из-за памяти. Если ему и вправду нужно больше,
/// бесконечные перезапуски хуже.
const RSS_RESTARTS: u32 = 3;
const CRASHES_ON_PROBATION: u32 = 3;

const DEFAULT_MAX_RSS_KB: u64 = 98_304;
const RSS_CHECK_INTERVAL: Duration = Duration::from_secs(10);
const RSS_EXCEED_LIMIT: u32 = 3;
const FAST_CRASH_UPTIME: Duration = Duration::from_secs(15);
const STABLE_UPTIME: Duration = Duration::from_secs(30);
const BACKOFF_SECS: &[u64] = &[1, 2, 4, 8, 15];

#[derive(Default)]
struct Backoff {
    step: usize,
}

impl Backoff {
    fn next_delay(&mut self, ran_for: Duration) -> Duration {
        if ran_for >= STABLE_UPTIME {
            self.step = 0;
            return Duration::from_secs(BACKOFF_SECS[0]);
        }
        let delay = Duration::from_secs(BACKOFF_SECS[self.step.min(BACKOFF_SECS.len() - 1)]);
        if ran_for < FAST_CRASH_UPTIME && self.step + 1 < BACKOFF_SECS.len() {
            self.step += 1;
        }
        delay
    }
}

fn parse_vm_rss_kb(status: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|num| num.parse::<u64>().ok())
}

fn max_rss_kb() -> Option<u64> {
    match env::var("JARVIS_MAX_RSS_KB") {
        Ok(val) => match val.trim().parse::<u64>() {
            Ok(0) => None,
            Ok(limit) => Some(limit),
            Err(_) => Some(DEFAULT_MAX_RSS_KB),
        },
        Err(_) => Some(DEFAULT_MAX_RSS_KB),
    }
}

fn read_vm_rss_kb(pid: u32) -> Option<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    parse_vm_rss_kb(&status)
}

fn sleep_interruptible(d: Duration) {
    let start = Instant::now();
    while !STOP.load(Ordering::Relaxed) && start.elapsed() < d {
        thread::sleep(Duration::from_millis(100));
    }
}

/// Любой сбой посреди присмотра останавливает и само ядро: иначе через 10 секунд запустилось бы второе.
struct Core(Child);

impl Drop for Core {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            terminate(&mut self.0);
        }
    }
}

fn open_log(runtime: &Path) -> io::Result<fs::File> {
    let active = runtime.join("jarvisd.log");
    let rotated = runtime.join("jarvisd.log.1");
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        if let Err(error) = fs::set_permissions(&rotated, fs::Permissions::from_mode(0o600))
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    let open_private = || {
        let output = options.open(&active)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            output.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        Ok::<_, io::Error>(output)
    };
    let output = open_private()?;
    if output.metadata()?.len() > 1 << 20 && fs::rename(&active, rotated).is_ok() {
        return open_private();
    }
    Ok(output)
}

fn supervise(data: &Path, runtime: &Path) -> io::Result<()> {
    let binary = data.join(CORE);
    let marker = data.join(PENDING);
    let next = data.join(NEXT);
    let previous = data.join(PREVIOUS);
    let ready = runtime.join("rust.ready");
    let port_file = runtime.join("port");
    let rss_limit = max_rss_kb();
    let mut backoff = Backoff::default();
    let mut memory_restarts = 0;
    // Когда подтвердили обновление и сколько раз новая сборка с тех пор упала сама.
    let mut probation: Option<(Instant, u32)> = None;
    while !STOP.load(Ordering::Relaxed) && !data.join("disabled").exists() {
        let update = if marker.exists() {
            match prepare(data) {
                Ok(update) => Some(update),
                Err(error) => {
                    if !binary.exists() || !next.exists() {
                        restore(data)?;
                    }
                    record_failure(data, &error.to_string());
                    remove(&marker)?;
                    remove(&next)?;
                    None
                }
            }
        } else {
            None
        };
        remove(&ready)?;
        remove(&port_file)?;
        let output = open_log(runtime)?;
        let mut command = Command::new(&binary);
        command
            .arg("-data")
            .arg(data)
            .arg("-mic")
            .arg(runtime.join("mic.sock"))
            .env("JARVIS_READY_PATH", &ready)
            .env_remove("JARVIS_INSTALL_MODULE")
            .stdout(Stdio::from(output.try_clone()?))
            .stderr(Stdio::from(output));
        if let Some(module) = update.as_ref().and_then(|p| p.module.as_deref()) {
            command.env("JARVIS_INSTALL_MODULE", module);
        }
        #[cfg(unix)]
        unsafe {
            use std::os::unix::process::CommandExt;
            let parent_pid = std::process::id() as libc::pid_t;
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
        let child_started = Instant::now();
        let mut stopped_by_us = false;
        match command.spawn() {
            Ok(child) => {
                let mut core = Core(child);
                let child = &mut core.0;
                fs::write(runtime.join("jarvisd.pid"), child.id().to_string())?;
                if let Some(pending) = update {
                    if wait_ready(child, &ready, &pending.version)? {
                        // Не стёрлась отметка — не повод останавливать здоровое ядро: проверим его ещё раз
                        // при следующем запуске.
                        if let Err(error) = remove(&marker).and_then(|()| sync_dir(data)) {
                            eprintln!("jarvis-supervisor: отметка обновления осталась ({error})");
                        }
                        probation = Some((Instant::now(), 0));
                    } else {
                        terminate(child);
                        rollback(data, "Новая сборка не прошла проверку запуска")?;
                        remove(&runtime.join("jarvisd.pid"))?;
                        remove(&port_file)?;
                        continue;
                    }
                }
                let mut last_rss_check = Instant::now();
                let mut high_rss_hits = 0u32;
                while child.try_wait()?.is_none() {
                    if STOP.load(Ordering::Relaxed) || data.join("disabled").exists() {
                        stopped_by_us = true;
                        terminate(child);
                        break;
                    }
                    if let Some(limit) = rss_limit.filter(|_| memory_restarts < RSS_RESTARTS)
                        && last_rss_check.elapsed() >= RSS_CHECK_INTERVAL
                    {
                        last_rss_check = Instant::now();
                        if read_vm_rss_kb(child.id()).is_some_and(|rss| {
                            if rss > limit {
                                high_rss_hits += 1;
                                if high_rss_hits >= RSS_EXCEED_LIMIT {
                                    eprintln!("jarvis-supervisor: VmRSS {rss} кБ > лимита {limit} кБ — мягкий перезапуск");
                                    return true;
                                }
                            } else {
                                high_rss_hits = 0;
                            }
                            false
                        }) {
                            memory_restarts += 1;
                            stopped_by_us = true;
                            terminate(child);
                            break;
                        }
                    }
                    thread::sleep(Duration::from_millis(200));
                }
                // Обычный выход с кодом 0 — перезапуск из панели или обновление, а не падение.
                if !stopped_by_us && !child.wait()?.success()
                    && let Some((_, crashes)) = probation.as_mut().filter(|(since, _)| since.elapsed() < PROBATION)
                {
                    *crashes += 1;
                    if *crashes >= CRASHES_ON_PROBATION && previous.is_file() && !marker.exists() {
                        eprintln!("jarvis-supervisor: новая сборка падает, возвращаю прежнюю");
                        rollback(data, "Новая сборка падала после запуска, вернул прежнюю")?;
                        probation = None;
                    }
                }
            }
            Err(error) if update.is_some() => {
                rollback(data, &format!("Новая сборка не запустилась: {error}"))?;
            }
            Err(error) => {
                if !binary.exists() && previous.exists() {
                    restore(data)?;
                }
                eprintln!("jarvis: {error}");
            }
        }
        remove(&runtime.join("jarvisd.pid"))?;
        remove(&port_file)?;
        if STOP.load(Ordering::Relaxed) {
            break;
        }
        sleep_interruptible(backoff.next_delay(child_started.elapsed()));
    }
    Ok(())
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn prepare(dir: &Path) -> io::Result<Pending> {
    let update: Pending =
        serde_json::from_slice(&fs::read(dir.join(PENDING))?).map_err(io::Error::other)?;
    let current = dir.join(CORE);
    let previous = dir.join(PREVIOUS);
    let next = dir.join(NEXT);
    let candidate = if next.exists() { &next } else { &current };
    if sha256(candidate)? != update.sha256 {
        return Err(io::Error::other("SHA-256 обновления не совпал"));
    }
    if candidate == &next {
        if current.exists() {
            if previous.exists() {
                return Err(io::Error::other("Занят файл отката"));
            }
            fs::rename(&current, &previous)?;
            sync_dir(dir)?;
        }
        fs::rename(&next, &current)?;
        sync_dir(dir)?;
    }
    Ok(update)
}

fn restore(dir: &Path) -> io::Result<()> {
    let backup = dir.join(PREVIOUS);
    if backup.is_file() {
        fs::rename(backup, dir.join(CORE))?;
        sync_dir(dir)?;
    }
    Ok(())
}

fn record_failure(dir: &Path, text: &str) {
    let _ = atomic(&dir.join(FAILURE), text.as_bytes());
}

fn rollback(dir: &Path, text: &str) -> io::Result<()> {
    restore(dir)?;
    record_failure(dir, text);
    remove(&dir.join(PENDING))?;
    sync_dir(dir)
}

fn wait_ready(child: &mut Child, ready: &Path, version: &str) -> io::Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(25);
    let expected = format!("{} {version}", child.id());
    while Instant::now() < deadline && !STOP.load(Ordering::Relaxed) {
        if child.try_wait()?.is_some() {
            return Ok(false);
        }
        if fs::read_to_string(ready).is_ok_and(|s| s == expected) {
            thread::sleep(Duration::from_secs(1));
            return Ok(child.try_wait()?.is_none());
        }
        thread::sleep(Duration::from_millis(200));
    }
    Ok(false)
}

fn terminate(child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    // Плагины ядро останавливает по одному, на каждый уходит до двух секунд.
    for _ in 0..45 {
        if child.try_wait().is_ok_and(|status| status.is_some()) {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vm_rss_kb_from_proc_status() {
        let sample = "Name:\tjarvisd\nVmPeak:\t  120000 kB\nVmRSS:\t   45678 kB\nThreads:\t6\n";
        assert_eq!(parse_vm_rss_kb(sample), Some(45_678));
        assert_eq!(parse_vm_rss_kb("Name:\tjarvisd\n"), None);
    }

    #[test]
    fn backoff_scales_on_fast_crashes_and_resets_after_stability() {
        let mut b = Backoff::default();
        assert_eq!(b.next_delay(Duration::from_secs(2)), Duration::from_secs(1));
        assert_eq!(b.next_delay(Duration::from_secs(2)), Duration::from_secs(2));
        assert_eq!(b.next_delay(Duration::from_secs(2)), Duration::from_secs(4));
        assert_eq!(b.next_delay(Duration::from_secs(2)), Duration::from_secs(8));
        assert_eq!(b.next_delay(Duration::from_secs(2)), Duration::from_secs(15));
        assert_eq!(b.next_delay(Duration::from_secs(2)), Duration::from_secs(15));
        assert_eq!(b.next_delay(Duration::from_secs(30)), Duration::from_secs(1));
        assert_eq!(b.next_delay(Duration::from_secs(1)), Duration::from_secs(1));
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_does_not_leave_the_core_running() {
        let child = Command::new("sleep").arg("60").spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        drop(Core(child));
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "ядро осталось без присмотра");
    }

    #[cfg(unix)]
    #[test]
    fn log_permissions_are_private_on_creation_upgrade_and_rotation() {
        use std::{io::Write, os::unix::fs::PermissionsExt};

        let dir = env::temp_dir().join(format!("jarvis-sup-log-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let active = dir.join("jarvisd.log");
        let rotated = dir.join("jarvisd.log.1");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        open_log(&dir).unwrap().write_all(b"first\n").unwrap();
        assert_eq!(mode(&active), 0o600);
        fs::write(&rotated, b"older\n").unwrap();
        for path in [&active, &rotated] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        drop(open_log(&dir).unwrap());
        assert_eq!(mode(&active), 0o600);
        assert_eq!(mode(&rotated), 0o600);
        assert_eq!(fs::read(&rotated).unwrap(), b"older\n");

        let oversized = vec![b'x'; (1 << 20) + 1];
        fs::write(&active, &oversized).unwrap();
        open_log(&dir).unwrap().write_all(b"next\n").unwrap();
        assert_eq!(mode(&active), 0o600);
        assert_eq!(mode(&rotated), 0o600);
        assert_eq!(fs::read(&active).unwrap(), b"next\n");
        assert_eq!(fs::read(&rotated).unwrap(), oversized);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn remove_clears_existing_port_file_and_ignores_missing() {
        let dir = env::temp_dir().join(format!("jarvis-sup-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let port = dir.join("port");
        assert!(remove(&port).is_ok());
        fs::write(&port, b"8088").unwrap();
        assert!(port.exists());
        assert!(remove(&port).is_ok());
        assert!(!port.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
