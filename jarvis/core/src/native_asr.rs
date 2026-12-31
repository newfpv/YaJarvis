use super::*;
use crate::flow::Event;
use std::process::Stdio;
use tokio::{io::AsyncWriteExt, sync::mpsc};

pub(super) type Channel = std::sync::Mutex<Option<mpsc::Sender<Signal>>>;
pub(super) enum Signal {
    Input(String),
    Text(String, String),
    Cancelled(String),
    Abort,
}

fn parse(line: &str, now: i64) -> Option<Signal> {
    if !line.contains("onResponse")
        && !line.contains("onStartVoiceInput")
        && !line.contains("onRequestStateChanged")
        && !line.contains("CancelInternal")
        && !line.contains("onPhraseSpotted")
        && !line.contains("onTtsStarted")
        && !line.contains("onRecognitionError")
        && !line.contains("onVoiceInteractionFinished")
    {
        return None;
    }
    let (pid, rest) = line.strip_prefix('[')?.split_once("] [")?;
    let pid = pid.split_once(':')?.0;
    let (stamp, body) = rest
        .split_once("] [sdk] [info] [")
        .or_else(|| rest.split_once("] [speechkit] [info] ["))?;
    let ms = format!("{stamp}Z")
        .parse::<jiff::Timestamp>()
        .ok()?
        .as_millisecond();
    if !(-150..=800).contains(&(now - ms)) {
        return None;
    }
    if body.starts_with("VoiceServiceState.cpp:") && body.contains("onResponse") {
        return Some(Signal::Abort);
    }
    if body.starts_with("VoiceServiceState.cpp:") && body.contains("onStartVoiceInput") {
        return Some(Signal::Input(pid.into()));
    }
    if body.starts_with("VoiceServiceState.cpp:") && body.contains("CancelInternal") {
        return Some(Signal::Cancelled(pid.into()));
    }
    if body.starts_with("alice_state_machine.cpp:") && body.contains("onRequestStateChanged") {
        let (_, tail) = body.split_once("recognizedPhrase='")?;
        let text = tail.trim_end().strip_suffix('\'')?.trim();
        if text.is_empty() {
            return None;
        }
        if text.len() > 2048
            || text.chars().any(char::is_control)
            || text.starts_with("***")
            || text.starts_with("<redacted")
        {
            return Some(Signal::Abort);
        }
        return Some(Signal::Text(pid.into(), text.into()));
    }
    if body.contains("onPhraseSpotted")
        || body.contains("onTtsStarted")
        || body.contains("onRecognitionError")
        || body.contains("onVoiceInteractionFinished")
    {
        return Some(Signal::Abort);
    }
    None
}

#[derive(Default)]
struct Turn {
    pid: Option<String>,
    text: Option<String>,
}
enum Step {
    Listen,
    Cancel,
    Done(String),
    Abort,
    Ignore,
}
impl Turn {
    fn next(&mut self, sig: Signal) -> Step {
        match sig {
            Signal::Input(pid) if self.pid.is_none() => {
                self.pid = Some(pid);
                Step::Listen
            }
            Signal::Text(pid, text) if self.pid.as_ref() == Some(&pid) => {
                if self.text.is_some() {
                    return Step::Ignore;
                }
                self.text = Some(text);
                Step::Cancel
            }
            Signal::Cancelled(pid) if self.pid.as_ref() == Some(&pid) => {
                self.text.take().map_or(Step::Abort, Step::Done)
            }
            _ => Step::Abort,
        }
    }
}

impl Engine {
    pub(super) fn native_event(&self, line: &str) {
        let mut gate = self.native_gate.lock().unwrap();
        if let Some(tx) = gate.as_ref()
            && let Some(sig) = parse(line, jiff::Timestamp::now().as_millisecond())
        {
            if tx.try_send(sig).is_err() {
                *gate = None;
            }
        }
    }
    pub(super) fn prepare_native(
        self: &Arc<Self>,
        id: String,
        started: Instant,
        window: Duration,
    ) -> Pending {
        let (send, recv) = tokio::sync::oneshot::channel();
        let pending = Pending(std::sync::Mutex::new(Some(recv)));
        let (tx, rx) = mpsc::channel(12);
        {
            let mut gate = self.native_gate.lock().unwrap();
            if gate.is_some() {
                return pending;
            }
            *gate = Some(tx);
        }
        let e = self.clone();
        self.rt.spawn(async move {
            let valid = || {
                if send.is_closed()
                    || !e.store.wake_enabled()
                    || e.mic.is_muted()
                    || e.recording_word.load(Ordering::Acquire)
                {
                    return false;
                }
                let live = {
                    let st = e.st.lock().unwrap();
                    !st.aborted
                        && st.busy
                        && st.last_wake.is_some_and(|t| t <= started)
                        && st.dialog_profile_id.as_deref() == Some(&id)
                        && st.live.as_ref().is_none_or(|x| {
                            !x.dialog().muted()
                                && !x.dialog().close_requested()
                                && !x.dialog().stop_requested()
                        })
                };
                live && e.store.with(|s| {
                    !s.standalone_no_alice
                        && s.profiles.iter().any(|a| a.id == id && a.native_stt())
                })
            };
            let mut times = Timing::default();
            let result = listen(rx, &mut times, started, window, &e, valid).await;
            e.native_gate.lock().unwrap().take();
            let _ = send.send((result, times));
        });
        pending
    }

    pub(super) fn start_native(
        self: &Arc<Self>,
        x: Arc<dyn Session>,
        id: String,
        started: Instant,
        follow: bool,
        early: Option<&Pending>,
    ) {
        let window = if follow {
            Duration::from_secs_f64(self.store.with(|s| {
                s.profiles
                    .iter()
                    .find(|a| a.id == id)
                    .map_or(3., |a| a.effective_idle_s())
            }))
        } else {
            Duration::from_secs(18)
        };
        let owned;
        let ticket = match early {
            Some(v) => v,
            None => {
                owned = self.prepare_native(id.clone(), started, window);
                &owned
            }
        };
        let Some(rx) = ticket.0.lock().unwrap().take() else {
            x.dialog().request_close();
            return;
        };
        let e = self.clone();
        x.dialog().working(1);
        self.rt.spawn(async move {
            let (result, times) = rx.await.unwrap_or((Err("busy"), Timing::default()));
            if !follow {
                if let Some(at) = times.input {
                    x.dialog().flow.hit_at(Event::Stream, at);
                }
                if let Some(at) = times.done {
                    x.dialog().flow.hit_at(Event::Recognized, at);
                }
                if let Some(ms) = times.tail {
                    x.dialog().flow.estimated_end(ms);
                }
            }
            let live = {
                let st = e.st.lock().unwrap();
                !st.aborted && st.live.as_ref().is_some_and(|v| same(v, &x))
            };
            let valid = live
                && !x.dialog().muted()
                && !x.dialog().stop_requested()
                && !x.dialog().close_requested()
                && e.store.wake_enabled()
                && !e.mic.is_muted()
                && e.store.with(|s| {
                    !s.standalone_no_alice
                        && s.profiles.iter().any(|a| a.id == id && a.native_stt())
                });
            match result {
                Ok(text) if valid && x.submit_native(text.clone()) => {
                    log::info!("Alice STT: classic=true follow={follow}")
                }
                other => {
                    if !follow {
                        x.dialog().flow.hit(Event::Error);
                    }
                    log::info!(
                        "Alice STT: ended reason={}",
                        other.err().unwrap_or("cancelled")
                    );
                    x.dialog().request_close();
                }
            }
            x.dialog().working(-1);
        });
    }
}
#[derive(Default)]
struct Timing {
    input: Option<Instant>,
    done: Option<Instant>,
    tail: Option<u64>,
}
type Reply = (Result<String, &'static str>, Timing);
pub(super) struct Pending(std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<Reply>>>);

async fn listen(
    mut rx: mpsc::Receiver<Signal>,
    times: &mut Timing,
    started: Instant,
    window: Duration,
    engine: &Engine,
    valid: impl Fn() -> bool,
) -> Result<String, &'static str> {
    if !valid() {
        return Err("busy");
    }
    let dir = "/system/vendor/quasar";
    let mut child = tokio::process::Command::new("/system/vendor/quasar/maind")
        .current_dir(dir)
        .arg("--cli")
        .env(
            "LD_LIBRARY_PATH",
            format!(
                "{dir}/libs:{dir}/lib:{}",
                std::env::var("LD_LIBRARY_PATH").unwrap_or_default()
            ),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "cli")?;
    let mut input = child.stdin.take().ok_or("stdin")?;
    if !rx.is_empty() || !valid() {
        return Err("conflict");
    }
    input.write_all(b"s\n").await.map_err(|_| "start")?;
    let mut input_at = Instant::now();
    let mut turn = Turn::default();
    let mut deadline = Instant::now() + Duration::from_secs(2);
    let result = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !valid() {
            if turn.pid.is_some() && turn.text.is_none() && rx.is_empty() {
                let _ = input.write_all(b"c\n").await;
            }
            break Err("expired");
        }
        let sig = match tokio::time::timeout(left.min(Duration::from_millis(100)), rx.recv()).await
        {
            Ok(Some(ev)) => ev,
            Ok(None) => break Err("closed"),
            Err(_) => continue,
        };
        match turn.next(sig) {
            Step::Listen => {
                times.input = Some(Instant::now());
                input_at = Instant::now();
                log::info!("Alice STT: listening_ms={}", started.elapsed().as_millis());
                deadline = Instant::now() + window;
            }
            Step::Cancel => {
                input.write_all(b"c\n").await.map_err(|_| "cancel")?;
                let at = Instant::now();
                times.done = Some(at);
                let elapsed = at.duration_since(input_at);
                let estimate = {
                    let mut st = engine.st.lock().unwrap();
                    let buf = st.ring.make_contiguous();
                    let from = buf
                        .len()
                        .saturating_sub((elapsed.as_millis() * 16) as usize);
                    tail_ms(&buf[from..])
                };
                if let Some(ms) = estimate {
                    times.tail = Some(ms);
                    log::info!("Alice STT: estimated_tail_ms={ms}");
                }
                log::info!("Alice STT: final_ms={}", started.elapsed().as_millis());
                deadline = Instant::now() + Duration::from_millis(1000);
            }
            Step::Done(text) => {
                log::info!(
                    "Alice STT: cancelled_ms={} chars={}",
                    started.elapsed().as_millis(),
                    text.chars().count()
                );
                break Ok(text);
            }
            Step::Abort => break Err("unexpected_event"),
            Step::Ignore => {}
        }
    };
    let _ = input.write_all(b"x\n").await;
    drop(input);
    tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    });
    result
}
#[test]
fn native_requires_single_input_and_cancel() {
    let mut t = Turn::default();
    let input = || Signal::Input("1".into());
    let text = || Signal::Text("1".into(), "test".into());
    let cancel = || Signal::Cancelled("1".into());
    assert!(matches!(t.next(text()), Step::Abort));
    assert!(matches!(t.next(input()), Step::Listen));
    assert!(matches!(t.next(input()), Step::Abort));
    assert!(matches!(t.next(cancel()), Step::Abort));
    assert!(matches!(
        t.next(Signal::Text("2".into(), "other".into())),
        Step::Abort
    ));
    assert!(matches!(t.next(text()), Step::Cancel));
    assert!(matches!(t.next(text()), Step::Ignore));
    assert!(matches!(t.next(cancel()),Step::Done(x) if x=="test"));
    assert!(matches!(t.next(cancel()), Step::Abort));
}
#[test]
fn native_log_rejects_stale_or_wrong_events() {
    let now = "2026-12-30T22:07:38.989Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_millisecond();
    let header = "[1:2] [2026-12-30 22:07:38.989] [sdk] [info] ";
    let voice = header.replace("[sdk]", "[speechkit]");
    let line = format!(
        "{header}[alice_state_machine.cpp:416] onRequestStateChanged recognizedPhrase='пример'"
    );
    assert!(matches!(parse(&line,now),Some(Signal::Text(_,s)) if s=="пример"));
    assert!(parse(&line, now + 1000).is_none());
    assert!(parse(&line.replace("onRequest", "onAlice"), now).is_none());
    assert!(matches!(
        parse(
            &format!("{voice}[VoiceServiceState.cpp:740] onStartVoiceInput"),
            now
        ),
        Some(Signal::Input(_))
    ));
    assert!(matches!(
        parse(
            &format!("{voice}[VoiceServiceState.cpp:1011] CancelInternal"),
            now
        ),
        Some(Signal::Cancelled(_))
    ));
    assert!(matches!(
        parse(
            &format!("{voice}[VoiceServiceState.cpp:1910] onResponse"),
            now
        ),
        Some(Signal::Abort)
    ));
    for event in [
        "onTtsStarted",
        "onPhraseSpotted",
        "onRecognitionError",
        "onVoiceInteractionFinished",
    ] {
        assert!(matches!(
            parse(&format!("{header}[alice_capability.cpp:604] {event}"), now),
            Some(Signal::Abort)
        ));
    }
}

// Последний устойчивый участок голоса в существующем буфере VQE.
// Это оценка расстояния до финального текста, включая сеть и обработку.
pub(super) fn tail_ms(samples: &[i16]) -> Option<u64> {
    let levels: Vec<_> = samples
        .rchunks_exact(320)
        .take(120)
        .map(|chunk| (chunk.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / 320.).sqrt())
        .collect();
    if levels.len() < 12 {
        return None;
    }
    let mut sorted = levels.clone();
    sorted.sort_by(f64::total_cmp);
    let floor = sorted[sorted.len() / 10];
    let threshold = (floor * 2.8).max(floor + 35.);
    let last = levels
        .windows(5)
        .position(|w| w[0] > threshold && w.iter().filter(|v| **v > threshold).count() >= 4)?;
    if last < 3 || last > 90 {
        return None;
    }
    Some(last as u64 * 20)
}

#[test]
fn estimate_rejects_stationary_sound_and_clicks() {
    let mut pcm = vec![15i16; 16000];
    assert_eq!(tail_ms(&pcm), None);
    pcm[12000] = 20000;
    assert_eq!(tail_ms(&pcm), None);
    pcm[0..9600].fill(500);
    assert_eq!(tail_ms(&pcm), Some(400));
}
