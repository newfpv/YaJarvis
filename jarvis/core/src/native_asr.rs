use super::*;
use crate::flow::Event;
use std::process::Stdio;
use tokio::{io::AsyncWriteExt, sync::mpsc};

pub(super) type Channel = std::sync::Mutex<Option<mpsc::Sender<Signal>>>;
// Храним только клиент команд. Сеанс распознавания, текст и канал событий
// всегда создаются заново. Без следующей активации команда s не отправляется.
pub(super) type Idle = Arc<std::sync::Mutex<Option<(Instant, tokio::process::Child)>>>;
const IDLE_TTL: Duration = Duration::from_secs(3600);

fn take_idle(slot: &Idle) -> Option<tokio::process::Child> {
    let (at, mut child) = slot.lock().unwrap().take()?;
    (at.elapsed() < IDLE_TTL && matches!(child.try_wait(), Ok(None))).then_some(child)
}

fn park_idle(slot: &Idle, child: tokio::process::Child) {
    let at = Instant::now();
    *slot.lock().unwrap() = Some((at, child));
}
pub(super) enum Signal {
    Short(Option<Hit>),
    Input(String),
    Text(String, String),
    Cancelled(String),
    NoSpeech(String),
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
        .or_else(|| rest.split_once("] [speechkit] [info] ["))
        .or_else(|| rest.split_once("] [sdk] [warning] ["))?;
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
    if body.contains("onRecognitionError") && body.contains("NoSpeechDetectedError") {
        return Some(Signal::NoSpeech(pid.into()));
    }
    // maind сначала пишет пустой заголовок, затем причину в warning.
    if body.trim_end().ends_with("] onRecognitionError") {
        return None;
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
    cancelling: Option<Hit>,
    pid: Option<String>,
    text: Option<String>,
}
enum Step {
    Local(Hit),
    NoSpeech,
    Listen,
    Cancel,
    Done(String),
    Abort,
    Ignore,
}
impl Turn {
    fn next(&mut self, sig: Signal) -> Step {
        match sig {
            Signal::Short(_) => Step::Ignore,
            // При смене реплики maind может подтвердить закрытие прошлого
            // входа до onStartVoiceInput. Это не подтверждение новой отмены.
            Signal::Cancelled(_) if self.pid.is_none() => Step::Ignore,
            Signal::NoSpeech(pid) if self.pid.as_ref() == Some(&pid) => Step::NoSpeech,
            Signal::Input(pid) if self.pid.is_none() => {
                self.pid = Some(pid);
                Step::Listen
            }
            Signal::Text(pid, text) if self.pid.as_ref() == Some(&pid) => {
                if self.text.is_some() {
                    return Step::Ignore;
                }
                self.text = Some(text);
                if self.cancelling.take().is_some() { return Step::Ignore; }
                Step::Cancel
            }
            Signal::Cancelled(pid) if self.pid.as_ref() == Some(&pid) => {
                if let Some(hit) = self.cancelling.take() { return Step::Local(hit); }
                self.text.take().map_or(Step::Abort, Step::Done)
            }
            _ => Step::Abort,
        }
    }
}

impl Engine {
    pub(super) fn maintain_native_client(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.rt.spawn(async move {
            loop {
                {
                    let Some(e) = weak.upgrade() else { break };
                    let enabled = e.store.wake_enabled() && !e.mic.is_muted()
                        && e.store.with(|s| !s.standalone_no_alice && s.profiles.iter().any(|p| p.native_stt()));
                    // Не пишем в stdin. Даже при двух одновременных активациях
                    // только владелец native_gate может открыть распознавание.
                    let gate = e.native_gate.lock().unwrap();
                    if !enabled {
                        e.native_idle.lock().unwrap().take();
                    } else if gate.is_none() {
                        let mut slot = e.native_idle.lock().unwrap();
                        if !slot.as_mut().is_some_and(|(at,c)| at.elapsed() < IDLE_TTL && matches!(c.try_wait(), Ok(None))) {
                            slot.take();
                            if let Ok(child) = spawn_client() {
                                *slot = Some((Instant::now(), child));
                                log::info!("Alice STT: client prepared");
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
    }
    pub(super) fn native_short(&self, phrase: &str, score: Option<f32>) -> bool {
        let gate = self.native_gate.lock().unwrap();
        let Some(tx) = gate.as_ref() else { return false; };
        if tx.capacity() > 4 {
            let _ = tx.try_send(Signal::Short(score.and_then(|s| short_command(phrase,s))));
        }
        true
    }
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
    pub(super) fn factory_input_enabled(&self) -> bool {
        self.factory_input && self.factory_wake()=="alice" && self.store.with(|s|
            !s.standalone_no_alice && s.hybrid_alice && s.active_profile_ref().is_some_and(|p|p.native_stt()))
    }

    // Attach only to a fresh factory wake. CLI starts have no wake event.
    pub(super) fn adopt_alice(self: &Arc<Self>, line: &str) {
        if !self.factory_input_enabled() || !self.store.wake_enabled() || self.mic.is_muted()
            || self.recording_word.load(Ordering::Acquire) || crate::multiroom::house::in_call()
            || self.alarm_blocks_voice() || self.st.lock().unwrap().busy
            || self.native_gate.lock().unwrap().is_some() { return; }
        let Some(pid)=factory_trigger(line,jiff::Timestamp::now().as_millisecond()) else { return };
        if alice::factory_wake()!="alice" {return;}
        let id=self.store.with(|s|s.active.clone());
        let ok=self.start_voice_turn("factory-alice","Алиса".into(),1.,None,Some(id),None,None,Some(pid)).is_ok();
        log::info!("Alice STT: factory_alice started={ok}");
    }

    pub(super) fn prepare_factory_input(self:&Arc<Self>,id:String,started:Instant,pid:String)->Pending {
        self.prepare_input(id,started,Duration::from_secs(18),true,Some(pid))
    }
    pub(super) fn prepare_native(
        self: &Arc<Self>, id:String, started:Instant, window:Duration, initial:bool,
    ) -> Pending {
        self.prepare_input(id,started,window,initial,None)
    }
    fn prepare_input(
        self: &Arc<Self>,
        id: String,
        started: Instant,
        window: Duration,
        initial: bool,
        factory_pid: Option<String>,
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
            let replay = initial && e.music_playing() && !e.alarm_blocks_voice()
                && e.command_mode() == crate::settings::CommandModel::Recognizer;
            let result = listen(rx, &mut times, started, window, &e, valid, replay, factory_pid.as_deref()).await;
            if factory_pid.is_some() { log::info!("Alice STT: factory_alice confirmed={}",result.is_ok()); }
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
                owned = self.prepare_native(id.clone(), started, window, !follow);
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
                Err("local_command") if valid && !follow && times.short.is_some()
                    && e.music_playing() && !e.alarm_blocks_voice()
                    && e.command_mode() == crate::settings::CommandModel::Recognizer => {
                    let (op, score) = times.short.unwrap();
                    let accepted = match op {
                        "down" | "up" => {
                            let d = if op == "down" { -1 } else { 1 };
                            let ok = crate::speakervol::claim_step(d);
                            if ok { e.apply_volume_step(d); }
                            ok
                        }
                        _ => {
                            let ok = e.claim_voice_music_transport(op);
                            if ok { e.run_music_transport(op, "локальная команда", "буфер"); }
                            ok
                        }
                    };
                    log::info!("Alice STT: local_buffer accepted={accepted} score={score:.3} follow=false");
                    x.dialog().request_close();
                }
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
    short: Option<(&'static str, f32)>,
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
    replay: bool,
    factory_pid: Option<&str>,
) -> Result<String, &'static str> {
    if !valid() {
        return Err("busy");
    }
    let preparing = Instant::now();
    let idle = take_idle(&engine.native_idle);
    let reused = idle.is_some();
    let mut child = match idle {
        Some(child) => child,
        None => spawn_client()?,
    };
    let mut input = child.stdin.take().ok_or("stdin")?;
    if (factory_pid.is_none() && !rx.is_empty()) || !valid() {
        return Err("conflict");
    }
    // Одна запись, без повторной отправки при неопределённом результате.
    if factory_pid.is_none() {
        input.write_all(b"s\n").await.map_err(|_| "start")?;
    } else {
        log::info!("Alice STT: factory_alice using_existing_input=true");
    }
    let sent = Instant::now();
    log::info!("Alice STT: reused={reused} prepare_ms={} start_sent_ms={}", preparing.duration_since(started).as_millis(), sent.duration_since(started).as_millis());
    let mut input_at = Instant::now();
    let mut turn = Turn::default();
    let mut deadline = Instant::now() + Duration::from_secs(2);
    let mut live_hit: Option<(Hit, Instant)> = None;
    let mut blocked = !replay;
    let mut checked = false;
    let buffered = async {
        tokio::time::sleep(Duration::from_millis(1250).saturating_sub(started.elapsed())).await;
        let pcm = {
            let st = engine.st.lock().unwrap();
            let n = (started.elapsed().as_millis() as usize + 850) * RATE / 1000;
            if n > st.ring.len() || n > 3 * RATE { return None; }
            st.ring.iter().skip(st.ring.len()-n).copied().collect::<Vec<_>>()
        };
        tokio::time::timeout(Duration::from_secs(1), replay_short(engine, pcm)).await.ok().flatten()
    };
    tokio::pin!(buffered);
    let result = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || (!valid() && turn.pid.is_some()) {
            if factory_pid.is_none() && turn.pid.is_some() && turn.text.is_none() && turn.cancelling.is_none() && rx.is_empty() {
                // При перебивании тоже дождаться подтверждения. Сохраняем
                // лишь клиент команд, а не предыдущий голосовой сеанс.
                if input.write_all(b"c\n").await.is_ok() {
                    if let Ok(Some(Signal::Cancelled(pid))) =
                        tokio::time::timeout(Duration::from_millis(250), rx.recv()).await
                        && turn.pid.as_ref() == Some(&pid) {
                        break Err("idle_cancelled");
                    }
                }
            }
            break Err("expired");
        }
        let active = !blocked && turn.pid.is_some() && turn.text.is_none() && turn.cancelling.is_none();
        if active && rx.is_empty() && !rx.is_closed() && let Some((hit, at)) = live_hit
            && at.elapsed() >= Duration::from_millis(80) {
            let tail = tail_ms(engine.st.lock().unwrap().ring.make_contiguous());
            if short_pause(started.elapsed(), at.elapsed(), tail)
                && valid() && engine.music_playing() && !engine.alarm_blocks_voice()
                && engine.command_mode() == crate::settings::CommandModel::Recognizer
                && rx.is_empty() {
                input.write_all(b"c\n").await.map_err(|_| "cancel")?;
                turn.cancelling = Some(hit);
                deadline = Instant::now() + Duration::from_secs(1);
                log::info!("Alice STT: short_cancel_ms={} tail_ms={}", started.elapsed().as_millis(),tail.unwrap_or_default());
                continue;
            }
        }
        let sig = tokio::select! {
            biased;
            ev = rx.recv() => match ev {
                Some(Signal::Short(hit)) => {
                    if active && started.elapsed() >= Duration::from_millis(220) {
                        if let Some(h) = hit && live_hit.is_none() {
                            log::info!("Alice STT: short_live_ms={}",started.elapsed().as_millis());
                            live_hit = Some((h,Instant::now()));
                        } else if !checked || hit.map(|h|h.0) != live_hit.map(|v|v.0.0) {
                            blocked = true;
                        }
                    }
                    continue;
                }
                Some(ev) => ev,
                None => break Err("closed"),
            },
            hit = &mut buffered, if active && !checked && live_hit.is_none() => {
                checked = true;
                log::info!("Alice STT: buffer_hit={} checked_ms={}",hit.is_some(),started.elapsed().as_millis());
                live_hit = hit.map(|h| (h,Instant::now()));
                continue;
            },
            _ = tokio::time::sleep(left.min(Duration::from_millis(20))) => continue,
        };
        if let Some(pid) = factory_pid && !factory_event(pid,&sig,started.elapsed()) {
            break Err("factory_mismatch");
        }
        match turn.next(sig) {
            Step::Listen => {
                times.input = Some(Instant::now());
                input_at = Instant::now();
                log::info!("Alice STT: listening_ms={}", started.elapsed().as_millis());
                log::info!("Alice STT: client_wait_ms={}", sent.elapsed().as_millis());
                deadline = Instant::now() + window;
            }
            Step::Cancel => {
                if factory_pid.is_some() && (!valid() || !rx.is_empty()) { break Err("factory_conflict"); }
                input.write_all(b"c\n").await.map_err(|_| "cancel")?;
                let at = Instant::now();
                times.done = Some(at);
                let elapsed = at.duration_since(input_at);
                let estimate = {
                    let mut st = engine.st.lock().unwrap();
                    let buf = st.ring.make_contiguous();
                    let from = buf.len().saturating_sub((elapsed.as_millis() * 16) as usize);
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
                log::info!("Alice STT: cancelled_ms={} chars={}", started.elapsed().as_millis(), text.chars().count());
                break Ok(text);
            }
            Step::Local(hit) => {
                if !valid() || !rx.is_empty() { break Err("conflict"); }
                times.short = Some(hit);
                times.done = Some(Instant::now());
                log::info!("Alice STT: short_ack_ms={}",started.elapsed().as_millis());
                break Err("local_command");
            }
            Step::NoSpeech => break Err("no_speech"),
            Step::Abort => break Err("unexpected_event"),
            Step::Ignore => {}
        }
    };
    if matches!(&result, Ok(_) | Err("no_speech" | "idle_cancelled" | "local_command")) && rx.is_empty() {
        child.stdin = Some(input);
        park_idle(&engine.native_idle, child);
    } else {
        let _ = input.write_all(b"x\n").await;
        drop(input);
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        });
    }
    result
}

pub(super) fn wanted_name(standalone:bool,hybrid:bool,enabled:bool,native:bool)->&'static str {
    if standalone {"unknown"} else if hybrid && !(enabled && native) {"yandex"} else {"alice"}
}

fn factory_trigger(line:&str, now:i64)->Option<String> {
    if !matches!(parse(line,now),Some(Signal::Abort)) {return None;}
    let (prefix,rest)=line.split_once("] [sdk] [info] [alice_capability.cpp:")?;
    let (number,phrase)=rest.split_once("] onPhraseSpotted: ")?;
    number.parse::<u32>().ok()?;
    if phrase.split_whitespace().next()? != "алиса" {return None;}
    let pid=prefix.strip_prefix('[')?.split_once(':')?.0;
    pid.parse::<u32>().ok()?;
    Some(pid.into())
}

fn factory_event(expected:&str, sig:&Signal, age:Duration)->bool {
    match sig {
        Signal::Input(pid) => pid==expected && age < Duration::from_millis(550),
        Signal::Text(pid,_) | Signal::Cancelled(pid) | Signal::NoSpeech(pid) => pid==expected,
        _ => false,
    }
}
#[test]
fn factory_route_keeps_other_modes_and_checks_pid() {
    assert_eq!(wanted_name(true,true,true,true),"unknown");
    assert_eq!(wanted_name(false,false,true,true),"alice");
    assert_eq!(wanted_name(false,true,false,true),"yandex");
    assert_eq!(wanted_name(false,true,true,false),"yandex");
    assert_eq!(wanted_name(false,true,true,true),"alice");
    let ok=|s|factory_event("12",&s,Duration::from_millis(55));
    assert!(ok(Signal::Input("12".into())));
    assert!(!ok(Signal::Input("99".into())));
    assert!(!factory_event("12",&Signal::Input("12".into()),Duration::from_secs(1)));
    assert!(ok(Signal::Text("12".into(),"Какая сегодня погода".into())));
    assert!(!ok(Signal::Text("99".into(),"Дальше".into())));
    assert!(!ok(Signal::Cancelled("99".into())));
    assert!(!ok(Signal::Abort));
}
#[test]
fn factory_wake_requires_recent_activation() {
    let line="[12:37] [2026-12-31 09:55:39.277] [sdk] [info] [alice_capability.cpp:604] onPhraseSpotted: алиса {}";
    let now="2026-12-31T09:55:39.300Z".parse::<jiff::Timestamp>().unwrap().as_millisecond();
    assert_eq!(factory_trigger(line,now).as_deref(),Some("12"));
    assert!(factory_trigger(line,now+1000).is_none());
    assert!(factory_trigger(&line.replace("алиса","яндекс"),now).is_none());
    assert!(factory_trigger(&line.replace("алиса","стоп"),now).is_none());
    assert!(factory_trigger(&line.replace("onPhraseSpotted","onStartVoiceInput"),now).is_none());
}

fn short_pause(age: Duration, since_hit: Duration, tail: Option<u64>) -> bool {
    (450..=2200).contains(&age.as_millis()) && since_hit.as_millis() <= 500
        && tail.is_some_and(|ms| (200..=950).contains(&ms) && ms as u128 + 120 < age.as_millis())
}

#[test]
fn short_race_needs_ack_and_yields_to_text() {
    let begin = || Turn { pid:Some("1".into()), cancelling:Some(("next",0.4)), text:None };
    let cancel = || Signal::Cancelled("1".into());
    assert!(matches!(begin().next(cancel()), Step::Local(("next",_))));
    assert!(matches!(begin().next(Signal::Cancelled("2".into())),Step::Abort));
    assert!(matches!(begin().next(Signal::Abort),Step::Abort));
    let mut t = begin();
    assert!(matches!(t.next(Signal::Text("1".into(),"full".into())),Step::Ignore));
    assert!(matches!(t.next(cancel()),Step::Done(v) if v=="full"));
    assert!(matches!(t.next(cancel()),Step::Abort));
}
#[test]
fn short_requires_pause_in_current_turn() {
    let ms=Duration::from_millis;
    assert!(short_pause(ms(900),ms(100),Some(240)));
    assert!(!short_pause(ms(900),ms(100),Some(80)));
    assert!(!short_pause(ms(900),ms(100),None));
    assert!(!short_pause(ms(900),ms(100),Some(860)));
    assert!(!short_pause(ms(1700),ms(600),Some(250)));
}

fn short_hit(output: &str) -> Option<(&'static str, f32)> {
    let mut lines = output.lines().filter(|s| !s.trim().is_empty());
    let (word, score) = crate::cmdspot::parse_hit_line(lines.next()?)?;
    let score = score?;
    if lines.next().is_some() { return None; }
    short_command(&word, score)
}
type Hit = (&'static str, f32);
fn short_command(word: &str, score: f32) -> Option<Hit> {
    if !(0.30..=1.0).contains(&score) { return None; }
    let op = match word {
        "дальше" | "следующий" => "next",
        "назад" | "предыдущий" => "prev",
        "стоп" | "пауза" => "pause",
        "тише" => "down",
        "громче" => "up",
        _ => return None,
    };
    Some((op, score))
}

async fn replay_short(e: &Engine, pcm: Vec<i16>) -> Option<(&'static str, f32)> {
    let mut child = tokio::process::Command::new(e.data.join("spotcmd"))
        .arg("/system/vendor/quasar/spotter_models/spotterRecognizer")
        .env("JARVIS_SPOT_CH3","0")
        .env("LD_LIBRARY_PATH", crate::cmdspot::runtime_ld_library_path(std::env::var("LD_LIBRARY_PATH").ok().as_deref()))
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .kill_on_drop(true).spawn().ok()?;
    let mut input = child.stdin.take()?;
    let mut bytes = vec![0u8; RATE*2];
    bytes.extend(pcm.into_iter().flat_map(i16::to_le_bytes));
    bytes.resize(bytes.len()+RATE*3,0);
    input.write_all(&bytes).await.ok()?;
    drop(input);
    let out = child.wait_with_output().await.ok()?;
    if !out.status.success() { return None; }
    short_hit(std::str::from_utf8(&out.stdout).ok()?)
}

#[test]
fn short_buffer_only_one_clear_music_hit() {
    assert_eq!(short_hit("HIT дальше\t0.3600\n"), Some(("next",0.36)));
    assert_eq!(short_hit("HIT стоп\t0.3684").unwrap().0,"pause");
    assert_eq!(short_hit("HIT тише\t0.3108").unwrap().0,"down");
    for s in ["","HIT стоп","HIT стоп\tNaN","HIT стоп\t0.2","HIT включи свет\t0.99",
              "HIT дальше\t0.4\nHIT стоп\t0.5"] { assert!(short_hit(s).is_none()); }
}

fn spawn_client() -> Result<tokio::process::Child, &'static str> {
    let dir = "/system/vendor/quasar";
    tokio::process::Command::new("/system/vendor/quasar/maind")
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
        .map_err(|_| "cli")
}
#[cfg(unix)]
#[tokio::test]
async fn idle_cli_is_single_use_and_expires() {
    let slot = Idle::default();
    let child = tokio::process::Command::new("cat")
        .stdin(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
    let id = child.id();
    park_idle(&slot, child);
    let child = take_idle(&slot).unwrap();
    assert_eq!(child.id(), id);
    assert!(take_idle(&slot).is_none());
    *slot.lock().unwrap() = Some((Instant::now() - IDLE_TTL, child));
    assert!(take_idle(&slot).is_none());
}

#[test]
fn native_requires_single_input_and_cancel() {
    let mut t = Turn::default();
    let _ = t.next(Signal::Input("1".into()));
    assert!(matches!(t.next(Signal::NoSpeech("1".into())), Step::NoSpeech));
    let mut t = Turn::default();
    let input = || Signal::Input("1".into());
    let text = || Signal::Text("1".into(), "test".into());
    let cancel = || Signal::Cancelled("1".into());
    assert!(matches!(t.next(cancel()), Step::Ignore));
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
    assert!(matches!(parse(&format!("{voice}[VoiceServiceState.cpp:1] onRecognitionError: error=NoSpeechDetectedError"), now), Some(Signal::NoSpeech(_))));
    let warning = header.replace("[info]", "[warning]");
    assert!(parse(&format!("{header}[alice_capability.cpp:1696] onRecognitionError"), now).is_none());
    assert!(matches!(parse(&format!("{warning}[alice_capability.cpp:1709] onRecognitionError: error=NoSpeechDetectedError"), now), Some(Signal::NoSpeech(_))));
    for event in [
        "onTtsStarted",
        "onPhraseSpotted",
        "onRecognitionError: error=NetworkError",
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
