use super::super::Classic;
use crate::{
    journal::Journal,
    plugins::{Hooks, Host},
    session::Session,
    settings::{Profile, Settings, Store},
    tools::Tools,
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

async fn wait_for(path: &Path, predicate: impl Fn(&str) -> bool) -> String {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if predicate(&text) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for the native provider")
}

struct Fixture {
    root: PathBuf,
    host: Arc<Host>,
    tools: Arc<Tools>,
    journal: Arc<Journal>,
    trace: PathBuf,
}

impl Fixture {
    async fn new(streaming: bool) -> Self {
        Self::with_assets(streaming, None, "neutral transcript").await
    }

    async fn with_assets(streaming: bool, assets: Option<&Path>, expected: &str) -> Self {
        let binary = std::env::var_os("JARVIS_STREAM_STT_TEST_PLUGIN")
            .expect("build the SDK classic_stream_probe example");
        let root =
            std::env::temp_dir().join(format!("classic-stt-{}", crate::settings::rand_hex(8)));
        let plug = root.join("plugins/probe");
        std::fs::create_dir_all(&plug).unwrap();
        std::fs::copy(binary, plug.join("probe")).unwrap();
        if let Some(assets) = assets {
            let data = plug.join("data");
            std::fs::create_dir(&data).unwrap();
            for item in std::fs::read_dir(assets.canonicalize().unwrap()).unwrap() {
                let item = item.unwrap();
                if item.path().is_file() {
                    std::os::unix::fs::symlink(item.path(), data.join(item.file_name())).unwrap();
                }
            }
        }
        let provides = if streaming {
            json!(["stt", "stt_stream"])
        } else {
            json!(["stt"])
        };
        std::fs::write(
            plug.join("plugin.json"),
            json!({
                "id":"probe","name":"Probe","version":"1","kind":"rust","main":"probe",
                "arch":crate::plugins::arch(),"api":2,"category":"assistant","provides":provides
            })
            .to_string(),
        )
        .unwrap();
        let expected = serde_json::to_string(expected).unwrap();
        let sink = format!(
            "return {{chat=function(req) assert(req.messages[#req.messages].content=={expected}); return 'local response' end}}"
        );
        for (id, provides, lua) in [
            ("sink", "llm", sink.as_str()),
            (
                "voice",
                "tts",
                "return {speak=function() return {audio='AQABAA==',rate=16000} end}",
            ),
        ] {
            let dir = root.join("plugins").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("plugin.json"),
                json!({
                    "id":id,"name":id,"version":"1","kind":"lua","category":"assistant",
                    "main":"main.lua","provides":[provides]
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(dir.join("main.lua"), lua).unwrap();
        }
        let host = Host::new(root.clone(), Hooks::default());
        host.load().await;
        assert!(host.supports_stt("probe"));
        let tools = Arc::new(Tools::new(
            host.clone(),
            Store::open(root.join("settings.json")).unwrap(),
        ));
        Self {
            root,
            host,
            tools,
            journal: Arc::new(Journal::default()),
            trace: plug.join("data/stream-probe.log"),
        }
    }

    fn session(&self) -> Arc<Classic> {
        self.session_with_model("", false)
    }

    fn session_with_model(&self, model: &str, single_reply: bool) -> Arc<Classic> {
        Classic::open(
            &tokio::runtime::Handle::current(),
            self.host.clone(),
            self.tools.clone(),
            self.journal.clone(),
            Settings::default(),
            Profile {
                mode: "classic".into(),
                engine: "classic".into(),
                stt_engine: "probe".into(),
                stt_model: model.into(),
                stt_silence_s: 0.4,
                llm_engine: "sink".into(),
                tts_engine: "voice".into(),
                single_reply,
                ..Default::default()
            },
            "local diagnostic".into(),
            "Джарвис".into(),
        )
    }

    async fn answer(&self) {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if self
                    .journal
                    .items(30)
                    .iter()
                    .any(|item| item.answer == "local response")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn close(self) {
        self.host.stop_all().await;
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

#[tokio::test]
#[ignore = "set JARVIS_STREAM_STT_TEST_PLUGIN to the compiled classic_stream_probe example"]
async fn classic_native_pcm_is_received_before_end_and_only_one_final_reaches_classic() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.feed(&[0; 320]);
    s.feed(&[3000; 640]);
    let early = wait_for(&f.trace, |log| {
        log.lines().any(|line| line.starts_with("feed "))
    })
    .await;
    assert!(!early.contains("end ") && !early.contains("wav"));
    s.feed(&[3000; 960]);
    s.feed(&[0; 6400]);
    f.answer().await;
    let trace = std::fs::read_to_string(&f.trace).unwrap();
    let mut ends = trace.lines().filter(|l| l.starts_with("end "));
    let end = ends.next().unwrap();
    assert!(ends.next().is_none(), "{trace}");
    assert!(end.ends_with(" 8320 4800000"), "{trace}");
    assert!(!trace.contains("wav"));
    let listed = f.journal.items(30);
    assert_eq!(
        listed
            .iter()
            .filter(|item| item.answer == "local response")
            .count(),
        1
    );
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "set JARVIS_STREAM_STT_TEST_PLUGIN to the compiled classic_stream_probe example"]
async fn classic_native_cancel_and_legacy_wav() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.feed(&[3000; 960]);
    wait_for(&f.trace, |log| log.contains("feed ")).await;
    s.close();
    let cancelled = wait_for(&f.trace, |log| log.contains("cancel ")).await;
    assert!(!cancelled.contains("end "));
    assert_eq!(s.dialog().user_turns(), 0);
    let s = f.session();
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    f.answer().await;
    s.close();
    f.close().await;

    let f = Fixture::new(false).await;
    let s = f.session();
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    f.answer().await;
    assert_eq!(std::fs::read_to_string(&f.trace).unwrap().trim(), "wav");
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "set JARVIS_STREAM_STT_TEST_PLUGIN to the compiled classic_stream_probe example"]
async fn classic_native_empty_final_and_process_restart() {
    let f = Fixture::new(true).await;
    let silent = f.session_with_model("empty", true);
    silent.feed(&[3000; 1600]);
    silent.feed(&[0; 6400]);
    wait_for(&f.trace, |log| log.contains("end ")).await;
    tokio::time::timeout(Duration::from_secs(8), async {
        while !silent.dialog().is_turn_complete() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(silent.dialog().user_turns(), 0);
    silent.close();

    let failed = f.session_with_model("crash", false);
    failed.feed(&[3000; 1600]);
    failed.feed(&[0; 6400]);
    tokio::time::timeout(Duration::from_secs(8), async {
        while !f
            .journal
            .items(30)
            .iter()
            .any(|item| item.error == "stream_feed_failed")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let during_restart = f.session();
        assert!(during_restart.streaming_stt);
        during_restart.close();
        while f.host.stt_stream_peer("probe").is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(failed.dialog().user_turns(), 0);
    failed.close();

    let next = f.session();
    next.feed(&[3000; 1600]);
    next.feed(&[0; 6400]);
    f.answer().await;
    assert_eq!(next.dialog().user_turns(), 1);
    next.close();
    f.close().await;
}

/// Детектор перебивания сообщил о голосе раньше, чем фраза дошла до распознавания: поток всё равно открывается.
#[tokio::test]
#[ignore = "requires the compiled classic_stream_probe example"]
async fn classic_native_speech_onset_keeps_the_next_phrase() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    f.answer().await;
    assert_settled(&s).await;
    s.speech_onset();
    tokio::time::sleep(Duration::from_millis(50)).await;
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    let trace = wait_for(&f.trace, |log| log.lines().filter(|line| line.starts_with("end ")).count() == 2).await;
    assert_eq!(trace.lines().filter(|line| *line == "open_attempt").count(), 2, "{trace}");
    s.close();
    f.close().await;
}

/// Runs a separately supplied provider using synthetic PCM and local sinks.
#[tokio::test]
#[ignore = "external provider test; requires synthetic PCM and fixture settings"]
async fn classic_native_external_provider() {
    let assets = PathBuf::from(std::env::var_os("JARVIS_STT_TEST_ASSETS").unwrap());
    let input = std::fs::read(std::env::var_os("JARVIS_STT_TEST_PCM").unwrap()).unwrap();
    let expected = std::env::var("JARVIS_STT_TEST_EXPECTED").unwrap();
    let repeat = std::env::var("JARVIS_STT_TEST_REPEAT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    assert!((1..=100).contains(&repeat));
    let (samples, remainder) = input.as_chunks::<2>();
    assert!(remainder.is_empty() && (1..=16_000 * 15).contains(&samples.len()));
    let mut pcm: Vec<i16> = samples.iter().copied().map(i16::from_le_bytes).collect();
    // Keep each replay at the same position in the continuous VAD frame grid.
    // Otherwise a partial last frame shifts the next recording's speech boundaries.
    pcm.resize(pcm.len().next_multiple_of(super::VAD_SAMPLES), 0);
    let f = Fixture::with_assets(true, Some(&assets), &expected).await;
    let s = f.session();
    let audio = s.take_audio().unwrap();
    for request in 1..=repeat {
        let start = tokio::time::Instant::now();
        let mut offset = 0;
        for chunk in pcm.chunks(super::VAD_SAMPLES) {
            s.feed(chunk);
            offset += chunk.len();
            tokio::time::sleep_until(
                start + Duration::from_micros(offset as u64 * 1_000_000 / 16_000),
            )
            .await;
        }
        for _ in 0..30 {
            s.feed(&[0; super::VAD_SAMPLES]);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if audio.try_recv().is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Classic did not reach the local audio sink");
        println!(
            "classic_stt_request={request} pcm_samples={offset} local_sink_ms={}",
            start.elapsed().as_millis()
        );
    }
    s.close();
    f.close().await;
}

async fn drained(s: &Classic) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while s.frames.capacity() != s.frames.max_capacity() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

async fn assert_settled(s: &Classic) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while s.dialog().delegations() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("Classic did not release its hearing and reply tasks");
}

async fn false_start_during_final(release_before_rejection: bool) {
    use super::super::Capture;
    let mut vad = Capture::new(0.4, 24.0, 0);
    assert_eq!(vad.feed_chunks(&[3000; 320]), (true, vec![]));
    assert!(vad.in_speech());
    assert_eq!(vad.feed_chunks(&[0; 6400]), (false, vec![]));
    assert!(!vad.in_speech());

    let f = Fixture::new(true).await;
    let s = f.session_with_model("hold_end", false);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    wait_for(&f.trace, |log| log.contains("end_wait")).await;
    s.feed(&[3000; 320]);
    drained(&s).await;
    if !release_before_rejection {
        s.feed(&[0; 6400]);
        drained(&s).await;
    }
    std::fs::write(f.trace.with_file_name("release-end"), []).unwrap();
    f.answer().await;
    if release_before_rejection {
        s.feed(&[0; 6400]);
        drained(&s).await;
    }
    let trace = std::fs::read_to_string(&f.trace).unwrap();
    assert_eq!(
        trace.lines().filter(|line| *line == "open_attempt").count(),
        1,
        "{trace}"
    );
    assert_eq!(
        trace
            .lines()
            .filter(|line| line.starts_with("end "))
            .count(),
        1,
        "{trace}"
    );
    assert_eq!(s.dialog().user_turns(), 1);
    assert_settled(&s).await;
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires the compiled classic_stream_probe example"]
async fn classic_native_false_start_rejected_after_previous_final() {
    false_start_during_final(true).await;
}

#[tokio::test]
#[ignore = "requires the compiled classic_stream_probe example"]
async fn classic_native_false_start_rejected_before_previous_final() {
    false_start_during_final(false).await;
}

#[tokio::test]
#[ignore = "requires the compiled classic_stream_probe example"]
async fn classic_native_single_reply_ignores_input_while_waiting_for_final() {
    let f = Fixture::new(true).await;
    let s = f.session_with_model("hold_end", true);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    wait_for(&f.trace, |log| log.contains("end_wait")).await;
    s.feed(&vec![
        0;
        jarvis_plugin_sdk::streaming_stt::MAX_SAMPLES as usize
            + 1
    ]);
    std::fs::write(f.trace.with_file_name("release-end"), []).unwrap();
    f.answer().await;
    assert_eq!(s.dialog().user_turns(), 1);
    assert_settled(&s).await;
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires the compiled classic_stream_probe example"]
async fn classic_native_confirmed_successor_replaces_pending_final() {
    let f = Fixture::new(true).await;
    let s = f.session_with_model("hold_end", false);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    wait_for(&f.trace, |log| log.contains("end_wait")).await;
    s.feed(&[125; 320]); // pre-roll for the successor
    s.feed(&[4000; 640]);
    let trace = wait_for(&f.trace, |log| {
        let Some(second) = log
            .lines()
            .filter_map(|line| line.strip_prefix("open "))
            .nth(1)
        else {
            return false;
        };
        log.lines()
            .filter_map(|line| line.strip_prefix("feed "))
            .any(|feed| feed.split_whitespace().next() == Some(second))
    })
    .await;
    assert_eq!(
        trace
            .lines()
            .filter(|line| line.starts_with("open "))
            .count(),
        2,
        "{trace}"
    );
    assert!(trace.contains("cancel "));
    assert!(!trace.lines().any(|line| line.starts_with("end ")));
    assert_eq!(s.dialog().user_turns(), 0);

    s.feed(&[0; 6400]);
    std::fs::write(f.trace.with_file_name("release-end"), []).unwrap();
    f.answer().await;
    let trace = std::fs::read_to_string(&f.trace).unwrap();
    assert!(
        trace
            .lines()
            .any(|line| line.starts_with("end ") && line.ends_with(" 7360 2600000")),
        "{trace}"
    );
    assert_eq!(s.dialog().user_turns(), 1);
    assert_settled(&s).await;
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires the compiled classic_stream_probe example"]
async fn classic_native_unsupported_negotiation_uses_one_wav() {
    let f = Fixture::new(true).await;
    let s = f.session_with_model("unsupported", false);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    f.answer().await;
    assert_eq!(std::fs::read_to_string(&f.trace).unwrap().trim(), "wav");
    assert_eq!(s.dialog().user_turns(), 1);
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_new_dialog_waits_for_previous_cancel() {
    let f = Fixture::new(true).await;
    let old = f.session_with_model("slow_cancel", false);
    old.feed(&[3000; 960]);
    wait_for(&f.trace, |log| log.contains("feed ")).await;
    old.close();
    wait_for(&f.trace, |log| log.contains("cancel_wait")).await;
    let next = f.session();
    next.feed(&[3000; 1600]);
    next.feed(&[0; 6400]);
    let log = wait_for(&f.trace, |log| log.matches("open_attempt").count() == 2).await;
    assert!(log.contains("cancel "), "{log}");
    f.answer().await;
    next.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_overflow_recovers_after_silence() {
    let f = Fixture::new(true).await;
    let s = f.session();
    for _ in 0..=s.frames.max_capacity() {
        s.feed(&[3000; 320]);
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        while !f
            .journal
            .items(30)
            .iter()
            .any(|i| i.error == "stream_capture_overflow")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!s.frames.is_closed());
    s.feed(&[3000; 960]);
    s.feed(&[0; 6400]);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    f.answer().await;
    let log = std::fs::read_to_string(&f.trace).unwrap();
    assert_eq!(log.matches("open_attempt").count(), 1, "{log}");
    assert!(log.trim().ends_with(" 4800000"), "{log}");
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_say_discards_queued_speech() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    s.sounding.store(true, std::sync::atomic::Ordering::SeqCst);
    s.say("replacement").unwrap();
    drained(&s).await;
    assert_settled(&s).await;
    assert!(!f.trace.exists());
    assert!(s.interrupted());
    assert_eq!(s.dialog().user_turns(), 0);
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_capture_limits_total_queued_samples() {
    let f = Fixture::new(true).await;
    let s = f.session();
    let longest = vec![0; super::sdk::MAX_SAMPLES as usize];
    s.feed(&longest);
    s.feed(&longest);
    assert!(s.lost_pcm.load(std::sync::atomic::Ordering::Acquire));
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_split_noise_preserves_pending_final() {
    let f = Fixture::new(true).await;
    let s = f.session_with_model("hold_end", false);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    wait_for(&f.trace, |log| log.contains("end_wait")).await;

    // Two callbacks, but only one voiced 20 ms frame.
    s.feed(&[4000; 160]);
    s.feed(&[4000; 160]);
    s.feed(&[0; 6400]);
    drained(&s).await;
    std::fs::write(f.trace.with_file_name("release-end"), []).unwrap();
    f.answer().await;
    let log = std::fs::read_to_string(&f.trace).unwrap();
    assert_eq!(log.matches("open_attempt").count(), 1, "{log}");
    assert!(!log.contains("cancel "), "{log}");
    assert!(log.trim().ends_with(" 8000 4800000"), "{log}");
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_small_callbacks_preserve_quiet_speech() {
    let f = Fixture::new(true).await;
    let s = f.session();
    for block in [180; 1600].chunks(32) {
        s.feed(block);
    }
    s.feed(&[0; 6400]);
    drained(&s).await;
    assert_settled(&s).await;
    let log = std::fs::read_to_string(&f.trace).unwrap_or_default();
    assert!(log.trim().ends_with(" 8000 288000"), "{log}");
    assert_eq!(s.dialog().user_turns(), 1);
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_say_preserves_audio_queued_after_it() {
    let f = Fixture::new(true).await;
    let s = f.session();
    // No yield: both generations are queued when the actor handles say.
    s.feed(&[2000; 1600]);
    s.say("replacement").unwrap();
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    drained(&s).await;
    assert_settled(&s).await;
    let log = std::fs::read_to_string(&f.trace).unwrap_or_default();
    assert_eq!(log.matches("open_attempt").count(), 1, "{log}");
    assert!(log.trim().ends_with(" 8000 4800000"), "{log}");
    assert_eq!(s.dialog().user_turns(), 1);
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_echo_applies_to_the_next_packet_not_queued_silence() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.feed(&[0; 1600]);
    s.expect_reply_echo(1600);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    drained(&s).await;
    assert_settled(&s).await;
    assert_eq!(s.dialog().user_turns(), 0);
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_echo_starting_mid_frame_preserves_previous_final() {
    let f = Fixture::new(true).await;
    let s = f.session_with_model("hold_end", false);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    wait_for(&f.trace, |log| log.contains("end_wait")).await;
    s.feed(&[0; 160]);
    drained(&s).await;
    s.expect_reply_echo(640);
    s.feed(&[3000; 640]);
    s.feed(&[0; 160]);
    // Only one voiced frame after the echo. It cannot replace the first utterance.
    s.feed(&[4000; 320]);
    s.feed(&[0; 6400]);
    drained(&s).await;
    std::fs::write(f.trace.with_file_name("release-end"), []).unwrap();
    f.answer().await;
    let log = std::fs::read_to_string(&f.trace).unwrap();
    assert_eq!(log.matches("open_attempt").count(), 1, "{log}");
    assert!(log.trim().ends_with(" 8000 4800000"), "{log}");
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_say_discards_the_old_echo_with_its_audio() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.expect_reply_echo(1600);
    s.feed(&[2000; 1600]);
    s.say("replacement").unwrap();
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    drained(&s).await;
    assert_settled(&s).await;
    assert_eq!(s.dialog().user_turns(), 1);
    let log = std::fs::read_to_string(&f.trace).unwrap();
    assert!(log.trim().ends_with(" 8000 4800000"), "{log}");
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_recovery_silence_consumes_echo_time() {
    let f = Fixture::new(true).await;
    let s = f.session();
    for _ in 0..=s.frames.max_capacity() {
        s.feed(&[3000; 320]);
    }
    drained(&s).await;
    s.expect_reply_echo(1600);
    s.feed(&[0; 6400]);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    drained(&s).await;
    assert_settled(&s).await;
    assert_eq!(s.dialog().user_turns(), 1);
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_speech_overlapping_echo_keeps_the_full_preroll() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.feed(&[0; 160]);
    s.expect_reply_echo(640);
    s.feed(&[2000; 640]);
    s.feed(&[3000; 1760]);
    s.feed(&[0; 6400]);
    f.answer().await;
    let log = std::fs::read_to_string(&f.trace).unwrap();
    assert_eq!(log.matches("open_attempt").count(), 1, "{log}");
    assert!(log.trim().ends_with(" 8960 6560000"), "{log}");
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_echo_cannot_confirm_noise_during_a_pending_final() {
    let f = Fixture::new(true).await;
    let s = f.session_with_model("hold_end", false);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    wait_for(&f.trace, |log| log.contains("end_wait")).await;

    s.feed(&[4000; 320]); // A single noise frame before the marked echo.
    s.expect_reply_echo(960);
    s.feed(&[3000; 960]);
    s.feed(&[0; 6400]);
    drained(&s).await;
    std::fs::write(f.trace.with_file_name("release-end"), []).unwrap();
    f.answer().await;
    let log = std::fs::read_to_string(&f.trace).unwrap();
    assert_eq!(log.matches("open_attempt").count(), 1, "{log}");
    assert!(log.trim().ends_with(" 8000 4800000"), "{log}");
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_shorter_echo_cannot_expose_an_earlier_tail() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.expect_reply_echo(1600);
    s.feed(&[3000; 320]);
    s.expect_reply_echo(320);
    s.feed(&[3000; 1280]);
    s.feed(&[0; 6400]);
    drained(&s).await;
    assert_settled(&s).await;
    assert_eq!(s.dialog().user_turns(), 0);
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_long_echo_leaves_queue_space_for_speech() {
    let f = Fixture::new(true).await;
    let s = f.session();
    // A delayed handoff can include more marked audio than the entire RPC queue.
    let echo = vec![3000; 5 * super::sdk::RATE as usize];
    s.expect_reply_echo(echo.len());
    s.feed(&echo);
    s.feed(&[4000; 1600]);
    s.feed(&[0; 6400]);
    f.answer().await;
    assert_eq!(s.dialog().user_turns(), 1);
    let log = std::fs::read_to_string(&f.trace).unwrap();
    let end = log.lines().last().expect("missing End");
    let fields: Vec<_> = end.split_whitespace().collect();
    let ["end", _, samples, checksum] = fields.as_slice() else {
        panic!("unexpected probe result: {end}");
    };
    let samples: usize = samples.parse().unwrap();
    let checksum: usize = checksum.parse().unwrap();
    let retained = samples.checked_sub(1600 + 6400).expect("truncated command");
    assert!((super::super::PREROLL..=super::MAX_PREROLL).contains(&retained));
    assert_eq!(checksum, retained * 3000 + 1600 * 4000);
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_echo_after_one_frame_keeps_overlapping_speech() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.feed(&[1000; 320]);
    wait_for(&f.trace, |log| log.contains("feed ")).await;
    s.expect_reply_echo(640);
    s.feed(&[2000; 640]);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    f.answer().await;
    let log = std::fs::read_to_string(&f.trace).unwrap();
    assert_eq!(log.matches("cancel ").count(), 1, "{log}");
    assert!(log.trim().ends_with(" 8960 6400000"), "{log}");
    s.close();
    f.close().await;
}

#[tokio::test]
#[ignore = "requires classic_stream_probe"]
async fn classic_native_echo_during_confirmed_speech_keeps_the_session() {
    let f = Fixture::new(true).await;
    let s = f.session();
    s.feed(&[3000; 640]);
    s.expect_reply_echo(640);
    s.feed(&[2000; 640]);
    s.feed(&[3000; 1600]);
    s.feed(&[0; 6400]);
    f.answer().await;
    let log = std::fs::read_to_string(&f.trace).unwrap();
    assert_eq!(log.matches("open_attempt").count(), 1, "{log}");
    assert!(log.trim().ends_with(" 9280 8000000"), "{log}");
    s.close();
    f.close().await;
}
