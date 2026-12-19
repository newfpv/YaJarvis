use super::{Manifest, valid_tool_name};
use jarvis_plugin_sdk::process::{API, read_frame, write_frame};
use serde_json::{Map, Value, json};
use std::{path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot, watch},
    time::Instant,
};

const CALL_QUEUE: usize = 16;
const MAX_RESTARTS: u32 = 3;

struct Call {
    method: String,
    params: Value,
    deadline: Instant,
    reply: Option<oneshot::Sender<Result<Value, String>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProcessState {
    Running,
    Restarting,
    Stopped,
}

enum Exit {
    Stop,
    Cancelled,
    Failed(String),
}

struct ChildProcess {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
}

impl ChildProcess {
    async fn launch(
        exe: &Path,
        data: &Path,
        info: Value,
        settings: Map<String, Value>,
    ) -> Result<(Self, Value), String> {
        let mut child = Command::new(exe)
            .current_dir(data)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Не удалось запустить Rust-плагин: {e}"))?;
        let mut input = child.stdin.take().ok_or("Нет stdin плагина")?;
        let mut output = child.stdout.take().ok_or("Нет stdout плагина")?;
        let init = tokio::time::timeout(
            Duration::from_secs(5),
            exchange(
                &mut input,
                &mut output,
                "init",
                json!({"api":API,"info":info,"settings":settings}),
            ),
        )
        .await
        .map_err(|_| "Rust-плагин не подтвердил запуск")???;
        if init["api"] != API {
            return Err("Rust-плагин подтвердил другую версию протокола".into());
        }
        Ok((
            Self {
                child,
                input,
                output,
            },
            init,
        ))
    }

    async fn serve(
        &mut self,
        calls: &mut mpsc::Receiver<Call>,
        stop: &mut watch::Receiver<bool>,
    ) -> Exit {
        loop {
            let call = tokio::select! {
                biased;
                _ = stop.changed() => {
                    let _ = tokio::time::timeout(Duration::from_secs(1), async {
                        let _ = write_frame(&mut self.input, &json!({"method":"shutdown"})).await;
                        let _ = self.child.wait().await;
                    }).await;
                    return Exit::Stop;
                }
                status = self.child.wait() => return Exit::Failed(format!("Плагин завершился: {status:?}")),
                call = calls.recv() => match call { Some(call) => call, None => return Exit::Stop },
            };
            if call.deadline <= Instant::now()
                || call.reply.as_ref().is_some_and(oneshot::Sender::is_closed)
            {
                continue;
            }
            let Call {
                method,
                params,
                deadline,
                mut reply,
            } = call;
            let cancellable = method == "music"
                && crate::music::call_timeout_secs(params["op"].as_str().unwrap_or_default()).1
                && params["op"] != "enqueue";
            let abandoned = async {
                match &mut reply {
                    Some(reply) => reply.closed().await,
                    None => std::future::pending::<()>().await,
                }
            };
            let result = tokio::select! {
                biased;
                _ = stop.changed() => return Exit::Stop,
                _ = tokio::time::sleep_until(deadline) => Err("Rust-плагин не ответил вовремя".into()),
                _ = abandoned, if cancellable => return Exit::Cancelled,
                result = exchange(&mut self.input, &mut self.output, &method, params) => result,
            };
            let failure = result.as_ref().err().cloned();
            if let Some(reply) = reply {
                let _ = reply.send(result.and_then(|value| value));
            }
            if let Some(reason) = failure {
                return Exit::Failed(reason);
            }
        }
    }
}

async fn exchange(
    input: &mut ChildStdin,
    output: &mut ChildStdout,
    method: &str,
    params: Value,
) -> Result<Result<Value, String>, String> {
    write_frame(input, &json!({"method": method, "params": params}))
        .await
        .map_err(|e| e.to_string())?;
    let reply = read_frame(output).await.map_err(|e| e.to_string())?;
    if let Some(error) = reply["error"].as_str() {
        return Ok(Err(super::clip(error, 300)));
    }
    reply
        .get("result")
        .cloned()
        .map(Ok)
        .ok_or("Неверный ответ Rust-плагина".into())
}

pub fn check_binary(bytes: &[u8], arch: &str) -> Result<(), String> {
    let elf = match arch {
        "arm64" | "android-arm64" => (2, 183),
        "armv7" => (1, 40),
        "x86_64" => (2, 62),
        _ => return Err("Архитектура Rust-плагина не поддерживается".into()),
    };
    if bytes.len() < 20
        || !bytes.starts_with(b"\x7fELF")
        || bytes[5] != 1
        || (bytes[4], u16::from_le_bytes([bytes[18], bytes[19]])) != elf
    {
        return Err("Исполняемый файл Rust-плагина не подходит для этой архитектуры".into());
    }
    Ok(())
}

pub struct Process {
    tx: mpsc::Sender<Call>,
    stop: watch::Sender<bool>,
    running: watch::Receiver<ProcessState>,
    tools: Vec<Value>,
    chat: bool,
    stt: bool,
    tts: bool,
    music: bool,
    events: bool,
}

impl Process {
    pub async fn start(
        manifest: &Manifest,
        dir: &Path,
        host: std::sync::Weak<super::Host>,
        info: Value,
        settings: Map<String, Value>,
    ) -> Result<Arc<Self>, String> {
        let exe = dir.join(&manifest.main);
        if !exe.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            return Err("Исполняемый файл Rust-плагина отсутствует".into());
        }
        let exe = exe.canonicalize().map_err(|e| e.to_string())?;
        let data = dir.join("data");
        tokio::fs::create_dir_all(&data)
            .await
            .map_err(|e| e.to_string())?;
        let (mut child, init) = ChildProcess::launch(&exe, &data, info, settings).await?;
        let tools = init["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|tool| {
                tool["type"] == "function"
                    && tool["name"].as_str().is_some_and(valid_tool_name)
                    && tool["parameters"].is_object()
            })
            .take(64)
            .cloned()
            .collect();
        let (tx, mut calls) = mpsc::channel::<Call>(CALL_QUEUE);
        let (stop, mut stopped) = watch::channel(false);
        let (alive, running) = watch::channel(ProcessState::Running);
        let exit_manifest = manifest.clone();
        tokio::spawn(async move {
            let id = &exit_manifest.id;
            let mut attempts = 0;
            'supervise: loop {
                let started = Instant::now();
                let exit = child.serve(&mut calls, &mut stopped).await;
                let _ = child.child.kill().await;
                if matches!(exit, Exit::Stop) {
                    break;
                }
                if let Some(host) = host.upgrade()
                    && (exit_manifest.provides("music") || exit_manifest.provides("youtube"))
                {
                    (host.hooks.event)(&exit_manifest, "exit", Value::Null);
                }
                let mut delay = Duration::ZERO;
                if started.elapsed() >= Duration::from_secs(60) {
                    attempts = 0;
                }
                if let Exit::Failed(reason) = exit {
                    log::warn!("плагины: {id}: {reason}");
                    delay = Duration::from_secs(1 << attempts);
                }
                alive.send_replace(ProcessState::Restarting);
                loop {
                    if *stopped.borrow() || attempts >= MAX_RESTARTS {
                        break 'supervise;
                    }
                    tokio::select! {
                        biased;
                        _ = stopped.changed() => break 'supervise,
                        _ = tokio::time::sleep(delay) => {}
                    }
                    let Some(owner) = host.upgrade() else {
                        break 'supervise;
                    };
                    let settings = owner.inner.lock().unwrap().settings_of(id);
                    let info = (owner.hooks.info)();
                    drop(owner);
                    match tokio::select! {
                        biased;
                        _ = stopped.changed() => break 'supervise,
                        result = ChildProcess::launch(&exe, &data, info, settings) => result,
                    } {
                        Ok((next, _)) => {
                            if !delay.is_zero() {
                                attempts += 1;
                            }
                            child = next;
                            alive.send_replace(ProcessState::Running);
                            break;
                        }
                        Err(error) => {
                            log::warn!("плагины: {id}: перезапуск не удался: {error}");
                            attempts += 1;
                            delay = Duration::from_secs(1 << attempts);
                        }
                    }
                }
            }
            alive.send_replace(ProcessState::Stopped);
        });
        Ok(Arc::new(Self {
            tx,
            stop,
            running,
            tools,
            chat: manifest.provides("llm"),
            stt: manifest.provides("stt"),
            tts: manifest.provides("tts"),
            music: manifest.provides("music"),
            events: manifest.provides("events")
                || manifest.permissions.iter().any(|p| p == "events"),
        }))
    }

    pub fn running(&self) -> bool {
        *self.running.borrow() == ProcessState::Running
    }
    pub fn supports_chat(&self) -> bool {
        self.chat && self.running()
    }
    pub fn supports_stt(&self) -> bool {
        self.stt && self.running()
    }
    pub fn supports_tts(&self) -> bool {
        self.tts && self.running()
    }
    pub fn supports_music(&self) -> bool {
        self.music && self.running()
    }
    pub fn tools(&self) -> Vec<Value> {
        if self.running() {
            self.tools.clone()
        } else {
            vec![]
        }
    }
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let (reply, result) = oneshot::channel();
        self.tx
            .try_send(Call {
                method: method.into(),
                params,
                deadline: Instant::now() + timeout,
                reply: Some(reply),
            })
            .map_err(|_| "Rust-плагин занят или остановлен")?;
        tokio::time::timeout(timeout, result)
            .await
            .map_err(|_| "Rust-плагин не ответил вовремя")?
            .map_err(|_| "Rust-плагин остановлен")?
    }
    pub async fn call_tool(&self, name: &str, args: &str) -> Option<String> {
        if !self.running() || !self.tools.iter().any(|tool| tool["name"] == name) {
            return None;
        }
        let arguments = match serde_json::from_str::<Value>(args) {
            Ok(value) => value,
            Err(_) => return Some("Неверные аргументы инструмента".into()),
        };
        Some(
            match self
                .request(
                    "tool",
                    json!({"name":name,"arguments":arguments}),
                    Duration::from_secs(15),
                )
                .await
            {
                Ok(Value::String(answer)) => answer,
                Ok(value) => value.to_string(),
                Err(err) => err,
            },
        )
    }
    /// Отправить событие жизненного цикла диалога без ожидания ответа.
    pub fn emit_event(&self, payload: Value) {
        if !self.events || !self.running() {
            return;
        }
        let _ = self.tx.try_send(Call {
            method: "event".into(),
            params: payload,
            deadline: Instant::now() + Duration::from_secs(2),
            reply: None,
        });
    }
    pub fn configure(&self, values: Map<String, Value>) {
        let _ = self.tx.try_send(Call {
            method: "configure".into(),
            params: values.into(),
            deadline: Instant::now() + Duration::from_secs(5),
            reply: None,
        });
    }
    pub async fn stop(&self) {
        self.stop.send_replace(true);
        let mut running = self.running.clone();
        let _ = running
            .wait_for(|state| *state == ProcessState::Stopped)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_arm64_plugins_use_the_aarch64_elf_check() {
        let mut elf = vec![0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[18..20].copy_from_slice(&183u16.to_le_bytes());
        assert!(check_binary(&elf, "android-arm64").is_ok());
        assert!(check_binary(&elf, "arm64").is_ok());
        assert!(check_binary(&elf, "armv7").is_err());
        assert!(check_binary(&elf, "android-mips").is_err());
    }

    #[tokio::test]
    async fn cancels_blocked_play_and_recovers_after_a_timeout() {
        let dir = std::env::temp_dir().join(format!("jarvis-rpc-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("fixture.rs");
        let exe = dir.join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&source, r##"
use std::io::{self, Read, Write};
fn main() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    loop {
        let mut len = [0; 4];
        if input.read_exact(&mut len).is_err() { return Ok(()); }
        let mut body = vec![0; u32::from_le_bytes(len) as usize];
        input.read_exact(&mut body)?;
        let request = String::from_utf8_lossy(&body);
        let result = if request.contains("\"method\":\"init\"") {
            std::fs::OpenOptions::new().create(true).append(true).open("launches")?.write_all(b"x")?;
            r#"{"result":{"api":1}}"#
        } else if request.contains("\"method\":\"shutdown\"") {
            return Ok(());
        } else if request.contains("\"op\":\"play\"") || request.contains("\"method\":\"slow\"") {
            std::fs::write("blocked", b"x")?;
            std::thread::sleep(std::time::Duration::from_secs(30));
            r#"{"result":false}"#
        } else {
            r#"{"result":true}"#
        };
        out.write_all(&(result.len() as u32).to_le_bytes())?;
        out.write_all(result.as_bytes())?;
        out.flush()?;
    }
}
"##).unwrap();
        assert!(
            std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg(&source)
                .arg("-o")
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        let host = super::super::Host::new(dir.clone(), super::super::Hooks::default());
        let manifest = Manifest {
            id: "fixture".into(),
            main: exe.file_name().unwrap().to_string_lossy().into(),
            provides: vec!["music".into()],
            ..Default::default()
        };
        let process = Process::start(
            &manifest,
            &dir,
            Arc::downgrade(&host),
            Value::Null,
            Map::new(),
        )
        .await
        .unwrap();
        let play = tokio::spawn({
            let process = process.clone();
            async move {
                process
                    .request("music", json!({"op":"play"}), Duration::from_secs(25))
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            while !dir.join("data/blocked").is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        play.abort();
        assert_eq!(
            process
                .request("music", json!({"op":"stop"}), Duration::from_secs(5))
                .await
                .unwrap(),
            true
        );
        assert_eq!(std::fs::read(dir.join("data/launches")).unwrap(), b"xx");

        assert!(
            process
                .request("slow", Value::Null, Duration::from_millis(150))
                .await
                .is_err()
        );
        assert_eq!(
            process
                .request("ping", Value::Null, Duration::from_secs(5))
                .await
                .unwrap(),
            true
        );
        assert_eq!(std::fs::read(dir.join("data/launches")).unwrap(), b"xxx");
        process.stop().await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
