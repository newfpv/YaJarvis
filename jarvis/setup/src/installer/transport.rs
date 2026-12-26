//! Как установщик выполняет команды на колонке и передаёт ей файлы: ADB (Linux-станции) или SSH (Станция 1).

use super::{adb, platform::Platform, ssh};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
};

const SHELL_SECONDS: u64 = 40;
const PUSH_SECONDS: u64 = 120;

pub enum Transport {
    Adb { bin: PathBuf, serial: String },
    Ssh { ip: Ipv4Addr, key: PathBuf },
}

impl Transport {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Adb { .. } => "adb",
            Self::Ssh { .. } => "ssh",
        }
    }

    pub fn ssh_key(&self) -> Option<&Path> {
        match self {
            Self::Ssh { key, .. } => Some(key),
            Self::Adb { .. } => None,
        }
    }

    /// Что нужно от колонки, чтобы установка могла идти.
    pub fn access_requirement(&self) -> &'static str {
        match self {
            Self::Adb { .. } => "разрешённый ADB и root",
            Self::Ssh { .. } => "root-доступ по SSH",
        }
    }

    pub async fn shell(&self, script: &str) -> Result<String, String> {
        match self {
            Self::Adb { bin, serial } => adb::run(bin, &["-s", serial, "shell", script], SHELL_SECONDS).await,
            Self::Ssh { ip, key } => {
                let output = ssh::run(*ip, key, script, None, SHELL_SECONDS).await?;
                match output.status {
                    0 => Ok(output.stdout),
                    255 => Err(ssh::connection_error(&output.stderr)),
                    code => Err(format!("Команда на колонке завершилась с кодом {code}: {}", failure_tail(&output))),
                }
            }
        }
    }

    pub async fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
        match self {
            Self::Adb { bin, serial } => {
                let local = local.to_str().ok_or("Недопустимый путь к файлу")?;
                adb::run(bin, &["-s", serial, "push", local, remote], PUSH_SECONDS).await?;
            }
            Self::Ssh { ip, key } => {
                let file = std::fs::File::open(local).map_err(|error| format!("Не удалось открыть {}: {error}", local.display()))?;
                let command = format!("umask 077; cat > {}", super::sh_quote(remote));
                let output = ssh::run(*ip, key, &command, Some(file), PUSH_SECONDS).await?;
                match output.status {
                    0 => {}
                    255 => return Err(ssh::connection_error(&output.stderr)),
                    code => return Err(format!("Не удалось передать файл на колонку (код {code}): {}", failure_tail(&output))),
                }
            }
        }
        Ok(())
    }
}

fn failure_tail(output: &ssh::Output) -> String {
    let text = if output.stderr.is_empty() { &output.stdout } else { &output.stderr };
    let tail: Vec<_> = text.lines().rev().take(3).collect();
    tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
}

/// Колонка, с которой работает установщик: адрес, способ связи и профиль платформы.
pub struct Device {
    pub target: SocketAddrV4,
    pub transport: Transport,
    pub platform: &'static Platform,
}

impl Device {
    /// Адрес для интерфейса: у ADB с портом, у SSH только IP.
    pub fn address(&self) -> String {
        match self.transport {
            Transport::Adb { .. } => self.target.to_string(),
            Transport::Ssh { .. } => self.target.ip().to_string(),
        }
    }

    pub async fn shell(&self, script: &str) -> Result<String, String> {
        self.transport.shell(&self.platform.script(script)).await
    }

    pub async fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
        self.transport.push(local, remote).await
    }

    /// Запускает скрипт, который уже лежит на колонке (в нём есть общее начало платформы).
    pub async fn exec_script(&self, stage: &str, name: &str) -> Result<String, String> {
        self.transport.shell(&self.platform.exec_script(stage, name)).await
    }
}
