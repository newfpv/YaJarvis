use crate::plugins::Host;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub const SAMPLES: usize = 16_000 * 16 / 5;
pub const BODY_BYTES: usize = 13 * SAMPLES * 2;

// Preserve the legacy protocol for the built-in model. A plugin that predates
// named datasets must reject these requests rather than mix up recordings.
fn scoped(method: &str, mut params: Value) -> (&str, Value) {
    if params["profile_id"].as_str().is_some_and(|id| !id.is_empty()) {
        params["operation"] = json!(method);
        ("training.profile", params)
    } else {
        (method, params)
    }
}

pub struct WakeEvent {
    pub id: String,
    pub profile_id: String,
}

pub async fn call(
    host: &Host,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let (method, params) = scoped(method, params);
    host.provider("training")
        .map_err(|_| "Включите плагин «Обучение слова»")?
        .request(method, params, timeout)
        .await
        .map_err(|error| {
            if method == "training.profile" && error.contains("не поддерживает метод training.profile") {
                "Для обучения выбранной фразы обновите плагин «Обучение слова»".into()
            } else {
                error
            }
        })
}

pub struct Transfer(PathBuf);

impl Transfer {
    pub fn new() -> Result<Self, String> {
        let path =
            std::env::temp_dir().join(format!("jarvis-transfer-{}", crate::settings::rand_hex(12)));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&path).map_err(|error| error.to_string())?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
pub struct ArchiveSocket(PathBuf);

#[cfg(unix)]
impl ArchiveSocket {
    pub fn bind() -> std::io::Result<(Self, tokio::net::UnixListener)> {
        use std::os::unix::fs::DirBuilderExt;

        let directory = std::env::temp_dir()
            .join(format!("jarvis-archive-{}", crate::settings::rand_hex(12)));
        fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let socket = Self(directory.join("zip.sock"));
        let listener = tokio::net::UnixListener::bind(socket.path())?;
        Ok((socket, listener))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(unix)]
impl Drop for ArchiveSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.path());
        if let Some(directory) = self.path().parent() {
            let _ = fs::remove_dir(directory);
        }
    }
}

#[derive(Default)]
pub struct AudioBatch {
    pcm: Vec<i16>,
    hit: bool,
    wake_id: Option<String>,
    discard: bool,
    prob: f32,
    peak_tail: usize,
}

impl AudioBatch {
    pub fn reset(&mut self) {
        self.pcm.clear();
        self.hit = false;
        self.wake_id = None;
        self.discard = false;
        self.prob = 0.0;
        self.peak_tail = 0;
    }

    pub fn push(
        &mut self,
        pcm: &[i16],
        hit: bool,
        wake_id: Option<&str>,
        discard: bool,
        prob: f32,
        profile_id: &str,
        collect: bool,
        limit: i64,
    ) -> Option<Value> {
        if hit {
            self.prob = self.prob.max(prob);
            self.peak_tail = 0;
            if let Some(id) = wake_id {
                self.wake_id = Some(id.to_owned());
            }
        } else if !self.hit && prob > self.prob {
            self.prob = prob;
            self.peak_tail = 0;
        } else {
            self.peak_tail = self.peak_tail.saturating_add(pcm.len());
        }
        self.hit |= hit;
        self.discard |= discard;
        self.pcm.extend_from_slice(pcm);
        if self.pcm.len() < 3_200 && !hit {
            return None;
        }
        let pcm = B64.encode(
            self.pcm
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        let value = json!({
            "pcm": pcm,
            "hit": self.hit,
            "wake_id": self.wake_id,
            "discard": self.discard,
            "prob": self.prob,
            "trigger_tail": self.peak_tail,
            "profile_id": profile_id,
            "collect": collect,
            "limit": limit,
        });
        self.reset();
        Some(value)
    }

    pub fn channel(
        rt: &tokio::runtime::Handle,
        host: Arc<Host>,
    ) -> tokio::sync::mpsc::Sender<Value> {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        rt.spawn(async move {
            while let Some(frame) = rx.recv().await {
                let _ = call(&host, "training.observe", frame, Duration::from_secs(2)).await;
            }
        });
        tx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_events_cannot_reach_a_legacy_dataset() {
        let mut batch = AudioBatch::default();
        let profile = "ab".repeat(16);
        let frame = batch.push(&[1; 160], true, Some("w1"), false, 0.9, &profile, true, 10).unwrap();
        let (method, params) = scoped("training.observe", frame);
        assert_eq!(method, "training.profile");
        assert_eq!(params["operation"], "training.observe");
        assert_eq!(params["profile_id"], profile);
        assert_eq!(params["wake_id"], "w1");
        assert_eq!(scoped("training.clear", json!({"profile_id": ""})).0, "training.clear");
    }
}
