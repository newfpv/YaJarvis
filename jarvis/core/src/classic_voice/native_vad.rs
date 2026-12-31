//! Per-utterance verification with the firmware's local speech detector.
//! Unlike the engine's shared barge-in hint, this cannot carry a previous
//! utterance, TTS, or an intonation event into a new recognition request.
use std::{io, path::{Path, PathBuf}, process::Stdio, time::Duration};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, sync::mpsc, task::JoinHandle};

// The firmware detector may miss a short "да" or "нет". Use the existing
// double-talk pitch check only for short, completed utterances. Require both
// persistent voicing and a changing envelope; peaks alone cannot qualify.
fn short_voice(pcm: &[i16]) -> bool {
    if pcm.len() > 16_000 { return false; }
    let mut run = 0;
    let mut longest = 0;
    let mut low = f64::MAX;
    let mut high = 0.0_f64;
    for frame in pcm.chunks_exact(320) {
        if crate::engine::voice_input::voiced(frame) {
            let rms = crate::engine::voice_input::rms(frame);
            low = low.min(rms);
            high = high.max(rms);
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest >= 4 && high >= low * 1.5
}

pub(super) struct Gate {
    helper: Option<PathBuf>,
    probe: Option<Probe>,
    prefix: usize,
    offset: usize,
    decision: Option<bool>,
    pub(super) track_end: bool,
    pending_end: Option<usize>,
}

impl Gate {
    pub fn new(data: &Path, enabled: bool) -> Self {
        let helper = data.join("spotcmd");
        let supported = enabled && helper.is_file()
            && crate::cmdspot::model_ready(Path::new(crate::engine::HUMAN_VAD_MODEL));
        log::info!("Classic VAD: mode={}", if supported { "native" } else if enabled { "unavailable" } else { "off" });
        Self { helper: supported.then_some(helper), probe: None, prefix: 0, offset: 0, decision: None, track_end: false, pending_end: None }
    }

    pub fn enabled(&self) -> bool { self.helper.is_some() }

    pub fn reset(&mut self) {
        self.probe = None;
        self.decision = None;
        self.pending_end = None;
        self.offset = 0;
        self.prefix = 0;
    }

    // The provider gets the original prefix if accepted. The detector starts
    // at the energy onset so an earlier wake cue cannot validate a click.
    pub fn start(&mut self, prefix: usize) {
        self.reset();
        self.offset = prefix;
        self.prefix = prefix;
    }

    // A native end is a hint. Ignore it during speech or a short intra-word
    // gap. Require a local pause and a further 120 ms without renewed speech.
    pub fn should_finish(&mut self, silence: usize, limit: usize) -> bool {
        if !self.track_end || self.decision != Some(true) { return false; }
        let signal = self.probe.as_mut().and_then(|p| {
            let mut signal = None;
            while let Ok(event) = p.events.try_recv() { signal = Some(event); }
            signal
        });
        self.consider_end(signal, silence, limit)
    }

    fn consider_end(&mut self, signal: Option<bool>, silence: usize, limit: usize) -> bool {
        if silence < 160*16 || signal == Some(true) {
            self.pending_end = None;
        } else if signal == Some(false) {
            self.pending_end = Some(silence);
        }
        // Respect deliberately longer user pauses. A shorter configured
        // timeout also wins without waiting for the model.
        limit <= 700*16 && silence >= 420*16 && self.pending_end
            .is_some_and(|at| silence >= at + 120*16)
    }

    pub async fn check(&mut self, pcm: &[i16], trailing_silence: Option<usize>) -> bool {
        let Some(helper) = &self.helper else { return true };
        if let Some(accepted) = self.decision {
            if !self.track_end || !accepted || trailing_silence.is_some() { return accepted; }
        }
        let probe = self.probe.get_or_insert_with(|| Probe::new(helper.clone(),self.track_end));
        if !probe.task.is_finished() && self.offset < pcm.len() {
            let samples = &pcm[self.offset..];
            let bytes: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
            self.offset = pcm.len();
            if let Some(tx) = &probe.tx {
                if let Err(mpsc::error::TrySendError::Full(_)) = tx.try_send(bytes) {
                    probe.task.abort();
                    probe.tx = None;
                }
            }
        }
        if self.decision == Some(true) { return true; }
        if self.track_end && probe.events.try_recv() == Ok(true) {
            self.decision = Some(true);
            log::info!("Classic VAD: result=speech buffered_ms={}",pcm.len()/16);
            return true;
        }
        if trailing_silence.is_none() && !probe.task.is_finished() { return false; }
        probe.tx = None;
        let result = tokio::time::timeout(Duration::from_millis(450), &mut probe.task).await;
        self.probe = None;
        let reason = match result {
            Ok(Ok(Ok(true))) => "speech",
            Ok(Ok(Ok(false))) if trailing_silence.is_some_and(|tail| {
                pcm.get(self.prefix..pcm.len().saturating_sub(tail)).is_some_and(short_voice)
            }) => "short_voice",
            Ok(Ok(Ok(false))) => "noise",
            Ok(Ok(Err(_))) | Ok(Err(_)) => "error",
            Err(_) => "timeout",
        };
        let accepted = matches!(reason, "speech" | "short_voice");
        self.decision = Some(accepted);
        log::info!("Classic VAD: result={reason} buffered_ms={}", pcm.len()/16);
        accepted
    }
}

struct Probe {
    tx: Option<mpsc::Sender<Vec<u8>>>,
    task: JoinHandle<io::Result<bool>>,
    events: mpsc::Receiver<bool>,
}

impl Probe {
    fn new(path: PathBuf, track_end: bool) -> Self {
        let (tx, rx) = mpsc::channel(128);
        let (send,events) = mpsc::channel(16);
        Self { tx: Some(tx), events, task: tokio::spawn(detect(path, rx, track_end.then_some(send))) }
    }
}

impl Drop for Probe {
    fn drop(&mut self) { self.task.abort(); }
}

async fn detect(path: PathBuf, mut rx: mpsc::Receiver<Vec<u8>>, events: Option<mpsc::Sender<bool>>) -> io::Result<bool> {
    let mut child = tokio::process::Command::new(path)
        .arg(crate::engine::HUMAN_VAD_MODEL)
        .env_remove("JARVIS_SPOT_CH3")
        .env("LD_LIBRARY_PATH", crate::cmdspot::runtime_ld_library_path(std::env::var("LD_LIBRARY_PATH").ok().as_deref()))
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .kill_on_drop(true).spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let writer = async move {
        while let Some(bytes) = rx.recv().await {
            input.write_all(&bytes).await?;
        }
        drop(input);
        Ok::<_, io::Error>(())
    };
    tokio::pin!(writer);
    let mut started = false;
    let mut sent = false;
    loop {
        tokio::select! {
            status = &mut writer, if !sent => { status?; sent = true; }
            line = lines.next_line() => match line? {
                Some(line) => {
                    if let Some((word,_)) = crate::cmdspot::parse_hit_line(&line) {
                        if word == "<speech_started>" {
                            started = true;
                            let Some(events) = &events else { return Ok(true) };
                            let _ = events.try_send(true);
                        } else if started && word == "<speech_finished>" && let Some(events) = &events {
                            let _ = events.try_send(false);
                        }
                    }
                }
                None => return if sent && child.wait().await?.success() { Ok(started) }
                    else { Err(io::Error::other("spotcmd unavailable")) },
            },
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mock(body: &str) -> Gate {
        let path = std::env::temp_dir().join(format!("vad-{}", crate::settings::rand_hex(10)));
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        Gate { helper: Some(path), probe: None, prefix: 0, offset: 0, decision: None, track_end: false, pending_end: None }
    }

    #[test]
    fn end_hint_needs_pause_and_is_revoked_by_resumed_speech() {
        let mut g = Gate::new(Path::new("/no/such/station"),false);
        assert!(!g.consider_end(Some(false), 260*16, 700*16));
        assert!(!g.consider_end(None, 0, 700*16));
        assert!(!g.consider_end(None, 500*16, 700*16));
        assert!(!g.consider_end(Some(false), 320*16, 700*16));
        assert!(!g.consider_end(None, 420*16, 700*16));
        assert!(g.consider_end(None, 440*16, 700*16));
        assert!(!g.consider_end(None, 440*16, 1500*16));
        assert!(!g.consider_end(Some(true), 480*16, 700*16));
    }

    #[tokio::test]
    async fn follow_end_after_start_in_same_process() {
        let mut g = mock("echo 'HIT <speech_started>'; echo 'HIT <speech_finished>'; cat >/dev/null");
        g.track_end = true;
        g.start(0);
        tokio::time::timeout(Duration::from_secs(2),async {
            while !g.check(&[1;640], None).await { tokio::time::sleep(Duration::from_millis(5)).await; }
            while g.pending_end.is_none() {
                assert!(!g.should_finish(300*16,700*16));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        assert!(g.should_finish(440*16,700*16));
        g.reset();
        assert!(!g.should_finish(500*16,700*16));
        std::fs::remove_file(g.helper.unwrap()).unwrap();
    }

    #[test]
    fn short_fallback_rejects_clicks_hum_silence_and_long_audio() {
        assert!(!short_voice(&[0; 4800]));
        let clicks: Vec<i16> = (0..6400).map(|i| if i % 800 == 0 { 5000 } else { 0 }).collect();
        assert!(!short_voice(&clicks));
        let hum: Vec<i16> = (0..6400).map(|i| (5000.0 * (i as f64 * 0.08).sin()) as i16).collect();
        assert!(!short_voice(&hum));
        let mut speech = Vec::new();
        for gain in [500.0, 1500.0, 800.0, 2500.0, 1000.0] {
            speech.extend((0..320).map(|i| {
                let x = i as f64 * std::f64::consts::TAU / 80.0;
                (gain * (x.sin() + 0.8 * (2.0*x).sin())) as i16
            }));
        }
        assert!(short_voice(&speech));
        assert!(!short_voice(&speech.repeat(12)));
    }

    #[tokio::test]
    async fn no_helper_keeps_legacy_capture() {
        let g = Gate::new(Path::new("/no/such/station"), true);
        assert!(!g.enabled());
    }

    #[tokio::test]
    async fn each_utterance_needs_its_own_start_and_prefix_cannot_pass() {
        let mut g = mock("n=$(wc -c); if [ \"$n\" -gt 640 ]; then echo 'HIT <speech_started>'; else echo 'HIT <speech_finished>'; fi");
        g.start(0);
        assert!(g.check(&[8; 640], Some(0)).await);
        g.start(320);
        assert!(!g.check(&[8; 640], Some(0)).await);
        std::fs::remove_file(g.helper.unwrap()).unwrap();
    }

    #[tokio::test]
    async fn can_confirm_stream_before_endpoint_and_drop_old_evidence() {
        let mut g = mock("dd bs=1 count=2 >/dev/null 2>&1; echo 'HIT <speech_started>'; cat >/dev/null");
        g.start(0);
        let mut stream = super::super::Candidate::Idle;
        let first = g.check(&[5; 640], None).await;
        assert!(!first && !stream.should_open(true, first, true));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !g.check(&[5; 640], None).await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        assert!(stream.should_open(false, true, true));
        assert!(g.check(&[5; 960], Some(0)).await);
        g.reset();
        assert!(g.decision.is_none() && g.probe.is_none());
        std::fs::remove_file(g.helper.unwrap()).unwrap();
    }

    #[tokio::test]
    async fn helper_failure_does_not_send_unverified_audio() {
        let mut g = mock("exit 3");
        assert!(!g.check(&[5; 640], Some(0)).await);
        std::fs::remove_file(g.helper.unwrap()).unwrap();
    }
}
