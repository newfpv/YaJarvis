//! SSH-транспорт для Станции 1 (Android): системный `ssh`, вход под root по ключу.
//! На колонке нет ни scp, ни sftp, поэтому файл передаётся как `ssh host 'cat > file' < local`.

use std::{
    env,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

const PORT: u16 = 22;
const PORT_TIMEOUT: Duration = Duration::from_millis(1500);
pub const KEY_ENV: &str = "JARVIS_SETUP_SSH_KEY";
const DEFAULT_KEYS: &[&str] = &["id_ed25519", "id_ecdsa", "id_rsa"];
/// Признаки Станции 1: bionic-линкер и busybox, который AliceBridge кладёт в прошивку.
pub const ANDROID_PROBE: &str = "[ -x /system/bin/linker64 ] && [ -x /system/bin/busybox-smp ]";

pub struct Output {
    /// Код выхода команды на колонке; 255 означает сбой самого ssh.
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

pub enum Probe {
    /// Порт 22 закрыт или ssh не запускается.
    Unavailable,
    /// SSH отвечает, но ни один ключ не подошёл.
    Denied(String),
    NotAndroid,
    Android(PathBuf),
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// Ключи в порядке проверки: указанный явно, из `JARVIS_SETUP_SSH_KEY` или стандартные из `~/.ssh`.
pub fn key_candidates(explicit: Option<&Path>) -> Vec<PathBuf> {
    let from_env = env::var_os(KEY_ENV).filter(|path| !path.is_empty()).map(PathBuf::from);
    let keys = match explicit.map(Path::to_path_buf).or(from_env) {
        Some(key) => vec![key],
        None => home()
            .map(|home| DEFAULT_KEYS.iter().map(|name| home.join(".ssh").join(name)).collect())
            .unwrap_or_default(),
    };
    keys.into_iter().filter(|key| key.is_file()).collect()
}

pub async fn port_open(ip: Ipv4Addr) -> bool {
    tokio::time::timeout(PORT_TIMEOUT, tokio::net::TcpStream::connect((ip, PORT)))
        .await
        .is_ok_and(|result| result.is_ok())
}

fn command(ip: Ipv4Addr, key: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(if cfg!(windows) { "ssh.exe" } else { "ssh" });
    cmd.args([
        "-T",
        "-o", "BatchMode=yes",
        "-o", "IdentitiesOnly=yes",
        "-o", "StrictHostKeyChecking=accept-new",
        "-o", "ConnectTimeout=8",
        "-o", "ServerAliveInterval=10",
        "-o", "LogLevel=ERROR",
        "-i",
    ])
    .arg(key)
    .arg(format!("root@{ip}"))
    .kill_on_drop(true);
    cmd
}

/// Выполняет команду на колонке. `stdin` отдаётся ей на вход (передача файла).
pub async fn run(
    ip: Ipv4Addr,
    key: &Path,
    remote: &str,
    stdin: Option<std::fs::File>,
    seconds: u64,
) -> Result<Output, String> {
    let mut cmd = command(ip, key);
    cmd.arg(remote).stdin(stdin.map_or_else(Stdio::null, Stdio::from));
    let output = tokio::time::timeout(Duration::from_secs(seconds), cmd.output())
        .await
        .map_err(|_| "SSH не ответил вовремя".to_owned())?
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => "Не найден клиент SSH (ssh). Установите OpenSSH.".to_owned(),
            _ => format!("Не удалось запустить ssh: {error}"),
        })?;
    Ok(Output {
        status: output.status.code().unwrap_or(255),
        stdout: strip_noise(&String::from_utf8_lossy(&output.stdout)),
        stderr: strip_noise(&String::from_utf8_lossy(&output.stderr)),
    })
}

/// Android 6 пишет в stderr предупреждения линкера и bionic о незаданных переменных окружения.
pub fn strip_noise(text: &str) -> String {
    text.lines()
        .filter(|line| {
            let line = line.trim_start();
            !line.starts_with("WARNING: linker:") && !line.starts_with("__bionic_open_tzdata_path:")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

/// Понятное объяснение, почему ssh не смог подключиться (код 255).
pub fn connection_error(stderr: &str) -> String {
    let text = stderr.to_ascii_lowercase();
    let reason = if text.contains("permission denied") {
        "колонка не приняла SSH-ключ"
    } else if text.contains("host key verification failed") || text.contains("remote host identification has changed") {
        "ключ хоста колонки изменился: удалите её старую запись командой ssh-keygen -R <IP>"
    } else if text.contains("connection refused") {
        "колонка отклонила подключение к порту 22"
    } else if text.contains("timed out") {
        "порт 22 не ответил вовремя"
    } else if text.contains("no route to host") || text.contains("unreachable") {
        "компьютер не видит колонку по сети"
    } else {
        return match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
            Some(line) => format!("SSH не подключился: {line}"),
            None => "SSH не подключился".into(),
        };
    };
    format!("SSH не подключился: {reason}")
}

/// Проверяет, что по SSH доступна именно Станция 1, и выбирает ключ, который подошёл.
pub async fn probe(ip: Ipv4Addr, explicit_key: Option<&Path>) -> Probe {
    if !port_open(ip).await {
        return Probe::Unavailable;
    }
    let keys = key_candidates(explicit_key);
    if keys.is_empty() {
        return Probe::Denied(format!(
            "ключ SSH не найден (искал в ~/.ssh: {}; можно задать {KEY_ENV})",
            DEFAULT_KEYS.join(", ")
        ));
    }
    let mut denied = String::new();
    for key in keys {
        match run(ip, &key, ANDROID_PROBE, None, 15).await {
            Ok(output) if output.status == 0 => return Probe::Android(key),
            Ok(output) if output.status == 255 => {
                if denied.is_empty() {
                    denied = connection_error(&output.stderr);
                }
            }
            Ok(_) => return Probe::NotAndroid,
            Err(_) => return Probe::Unavailable,
        }
    }
    Probe::Denied(denied.trim_start_matches("SSH не подключился: ").to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linker_and_bionic_noise_is_removed_from_output() {
        let raw = "WARNING: linker: /system/bin/x: unused DT entry: DT_FLAGS_1\n__bionic_open_tzdata_path: ANDROID_DATA not set!\nresult\n  WARNING: linker: y\n";
        assert_eq!(strip_noise(raw), "result");
        assert_eq!(strip_noise("a\nb\n"), "a\nb");
    }

    #[test]
    fn connection_errors_are_explained() {
        assert!(connection_error("root@x: Permission denied (publickey).").contains("не приняла SSH-ключ"));
        assert!(connection_error("ssh: connect to host x port 22: Connection refused").contains("отклонила"));
        assert!(connection_error("ssh: connect to host x port 22: Operation timed out").contains("не ответил"));
        assert!(connection_error("Host key verification failed.").contains("ssh-keygen -R"));
        assert!(connection_error("ssh: connect to host x port 22: No route to host").contains("не видит"));
        assert_eq!(connection_error("weird failure\nmore"), "SSH не подключился: weird failure");
        assert_eq!(connection_error(""), "SSH не подключился");
    }

    #[test]
    fn explicit_key_replaces_the_defaults_and_must_exist() {
        let scratch = super::super::Scratch::new().unwrap();
        let key = scratch.0.join("key");
        assert!(key_candidates(Some(&key)).is_empty());
        std::fs::write(&key, b"k").unwrap();
        assert_eq!(key_candidates(Some(&key)), vec![key]);
    }
}
