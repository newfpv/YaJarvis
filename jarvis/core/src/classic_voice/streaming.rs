//! One Classic utterance on a pinned plugin process connection.
use jarvis_plugin_sdk::{json, process::rpc::Peer, streaming_stt as sdk};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex, mpsc, oneshot, watch},
    time::{Instant, sleep_until},
};

const QUEUE_BLOCKS: usize = 48;
const BLOCK: usize = sdk::MAX_FRAME_SAMPLES as usize;
const OPEN_TIMEOUT: Duration = Duration::from_secs(2);
const FEED_TIMEOUT: Duration = Duration::from_secs(2);
const END_TIMEOUT: Duration = Duration::from_secs(4);
const CANCEL_TIMEOUT: Duration = Duration::from_millis(500);
const FINAL_BUDGET: Duration = Duration::from_secs(5);
const DEADLINE: &str = "stream_deadline";
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
enum Status {
    Listening,
    Finishing(Instant),
    Stopped(&'static str),
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Outcome {
    Final(String),
    Wav,
}

#[derive(Default)]
struct QueueStats {
    admitted: AtomicU64,
    pending: AtomicU64,
    peak_pending: AtomicU64,
    pending_at_end: AtomicU64,
}

#[derive(Default)]
struct RpcStats {
    sent: u32,
    acknowledged: u32,
    calls: u32,
    first_ack_ms: Option<u128>,
}

pub(super) struct Turn {
    tx: Option<mpsc::Sender<Vec<i16>>>,
    status: watch::Sender<Status>,
    result: oneshot::Receiver<Result<Outcome, &'static str>>,
    queue: Arc<QueueStats>,
}

impl Turn {
    #[cfg(test)]
    fn new(peer: Peer, model: String, language: String) -> Self {
        Self::open(peer, model, language, Arc::default())
    }

    pub(super) fn open(
        peer: Peer,
        model: String,
        language: String,
        serial: Arc<Mutex<()>>,
    ) -> Self {
        let (tx, rx) = mpsc::channel(QUEUE_BLOCKS);
        let (status, mut state) = watch::channel(Status::Listening);
        let (done, result) = oneshot::channel();
        let queue = Arc::new(QueueStats::default());
        let counters = queue.clone();
        let id = NEXT_SESSION.fetch_add(1, Relaxed);
        let started = Instant::now();
        tokio::spawn(async move {
            let mut stats = RpcStats::default();
            // An older turn holds this lock through its bounded Cancel. An
            // aborted waiter never opens a session or sends a Cancel.
            let guard = tokio::select! {
                biased;
                reason = stopped(&mut state) => Err(reason),
                guard = serial.lock() => Ok(guard),
            };
            let outcome = match &guard {
                Ok(_) => {
                    let offer = sdk::Open {
                        session: id,
                        version: sdk::VERSION,
                        format: sdk::Format::PcmS16le,
                        rate: sdk::RATE,
                        channels: 1,
                        max_frame_samples: sdk::MAX_FRAME_SAMPLES,
                        max_samples: sdk::MAX_SAMPLES,
                        model,
                        language,
                    };
                    tokio::select! {
                        biased;
                        reason = stopped(&mut state) => Err(reason),
                        value = run(&peer, offer, rx, &counters, &mut stats, started) => value,
                    }
                }
                Err(reason) => Err(*reason),
            };
            let outcome = if matches!(*state.borrow(), Status::Finishing(deadline) if Instant::now() >= deadline)
            {
                Err(DEADLINE)
            } else {
                outcome
            };
            let status = match &outcome {
                Ok(Outcome::Wav) => "unsupported_before_pcm",
                Ok(Outcome::Final(text)) if text.is_empty() => "silence",
                Ok(Outcome::Final(_)) => "final",
                Err(reason) => reason,
            };
            let cancel = outcome.is_err() && stats.calls > 0 && peer.running();
            let _ = done.send(outcome);
            let cleanup = if cancel {
                // The caller already has its outcome. Stay on the original connection.
                if peer
                    .call(
                        sdk::CANCEL,
                        json!(sdk::Cancel { session: id }),
                        CANCEL_TIMEOUT,
                    )
                    .await
                    .is_ok()
                {
                    "acknowledged"
                } else {
                    "failed"
                }
            } else {
                "none"
            };
            drop(guard);
            let ms = |samples| samples / u64::from(sdk::RATE / 1000);
            log::debug!(
                "Classic streaming STT: outcome={status} admitted_samples={} sent_samples={} ack_samples={} \
                 rpc_calls={} first_ack_ms={:?} peak_unacked_ms={} unacked_at_vad_end_ms={} cleanup={cleanup}",
                counters.admitted.load(Relaxed),
                stats.sent,
                stats.acknowledged,
                stats.calls,
                stats.first_ack_ms,
                ms(counters.peak_pending.load(Relaxed)),
                ms(counters.pending_at_end.load(Relaxed)),
            );
        });
        Self {
            tx: Some(tx),
            status,
            result,
            queue,
        }
    }

    pub(super) fn push(&mut self, pcm: &[i16]) {
        if matches!(*self.status.borrow(), Status::Stopped(_)) {
            return;
        }
        for block in pcm.chunks(BLOCK) {
            // Reserve before allocating. The Classic actor never waits on IPC.
            match self.tx.as_ref().unwrap().try_reserve() {
                Ok(slot) => {
                    let samples = block.len() as u64;
                    self.queue.admitted.fetch_add(samples, Relaxed);
                    let pending = self.queue.pending.fetch_add(samples, Relaxed) + samples;
                    self.queue.peak_pending.fetch_max(pending, Relaxed);
                    slot.send(block.to_vec());
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.status
                        .send_replace(Status::Stopped("stream_queue_overflow"));
                    break;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => break,
            }
        }
    }

    /// Take the timestamp on the capture actor, before the hearing task is scheduled.
    pub(super) fn finish(mut self) -> impl Future<Output = Result<Outcome, String>> {
        let deadline = Instant::now() + FINAL_BUDGET;
        self.queue
            .pending_at_end
            .store(self.queue.pending.load(Relaxed), Relaxed);
        let previous = *self.status.borrow();
        if matches!(previous, Status::Listening) {
            self.status.send_replace(Status::Finishing(deadline));
        }
        // Close the PCM queue without spending a slot or waiting for one.
        drop(self.tx.take());
        async move {
            if let Status::Stopped(reason) = previous {
                return Err(reason.into());
            }
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => {
                    self.status.send_replace(Status::Stopped(DEADLINE));
                    Err(DEADLINE.into())
                }
                result = &mut self.result => result
                    .map_err(|_| "stream_disconnected".to_string())?
                    .map_err(str::to_owned),
            }
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.status.send_if_modified(|status| {
            if matches!(status, Status::Stopped(_)) {
                return false;
            }
            *status = Status::Stopped("stream_cancelled");
            true
        });
    }
}

async fn stopped(state: &mut watch::Receiver<Status>) -> &'static str {
    let status = state
        .wait_for(|s| !matches!(s, Status::Listening))
        .await
        .map(|s| *s);
    match status {
        Ok(Status::Finishing(deadline)) => {
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => DEADLINE,
                _ = state.changed() => match *state.borrow() {
                    Status::Stopped(reason) => reason,
                    _ => "stream_cancelled",
                }
            }
        }
        Ok(Status::Stopped(reason)) => reason,
        _ => "stream_cancelled",
    }
}

async fn run(
    peer: &Peer,
    offer: sdk::Open,
    mut input: mpsc::Receiver<Vec<i16>>,
    queue: &QueueStats,
    stats: &mut RpcStats,
    started: Instant,
) -> Result<Outcome, &'static str> {
    let session = offer.session;
    stats.calls += 1;
    let reply = peer
        .call(sdk::OPEN, json!(offer), OPEN_TIMEOUT)
        .await
        .map_err(|_| "stream_open_failed")?;
    match serde_json::from_value(reply) {
        Ok(sdk::OpenReply::Ready {
            session: id,
            version: sdk::VERSION,
        }) if id == session => {}
        Ok(sdk::OpenReply::Unsupported) => return Ok(Outcome::Wav),
        _ => return Err("stream_invalid_open_reply"),
    }

    let mut next_block = None;
    loop {
        let pcm = match next_block.take() {
            Some(block) => Some(block),
            None => input.recv().await,
        };
        let Some(mut pcm) = pcm else { break };
        // Send the first block immediately. After that, combine only PCM
        // that is already queued, including the tail before End.
        if stats.acknowledged != 0 {
            while pcm.len() < BLOCK {
                let Ok(block) = input.try_recv() else { break };
                if pcm.len() + block.len() > BLOCK {
                    next_block = Some(block);
                    break;
                }
                pcm.extend_from_slice(&block);
            }
        }
        let frame = sdk::Audio::from_pcm(session, stats.acknowledged, &pcm)
            .map_err(|_| "stream_invalid_frame")?;
        let next = stats.acknowledged + frame.samples;
        stats.calls += 1;
        stats.sent = next;
        let ack = peer
            .call(sdk::FEED, json!(frame), FEED_TIMEOUT)
            .await
            .map_err(|_| "stream_feed_failed")?;
        let ack: sdk::Ack = serde_json::from_value(ack).map_err(|_| "stream_invalid_ack")?;
        if ack.session != session || ack.received != next {
            return Err("stream_invalid_ack");
        }
        if stats.acknowledged == 0 {
            stats.first_ack_ms = Some(started.elapsed().as_millis());
        }
        queue.pending.fetch_sub(u64::from(frame.samples), Relaxed);
        stats.acknowledged = next;
    }

    stats.calls += 1;
    let reply = peer
        .call(
            sdk::END,
            json!(sdk::End {
                session,
                samples: stats.acknowledged
            }),
            END_TIMEOUT,
        )
        .await
        .map_err(|_| "stream_end_failed")?;
    let result: sdk::Final = serde_json::from_value(reply).map_err(|_| "stream_invalid_final")?;
    if result.session != session
        || result.samples != stats.acknowledged
        || result.text.len() > sdk::MAX_TEXT_BYTES
    {
        return Err("stream_invalid_final");
    }
    Ok(Outcome::Final(result.text.trim().to_owned()))
}

#[cfg(all(test, feature = "lua", target_os = "linux"))]
mod process_tests;

#[cfg(test)]
mod fault_tests {
    use super::*;
    use tokio::io::{duplex, split};

    fn pair(handler: jarvis_plugin_sdk::process::rpc::Handler) -> Peer {
        let (h, p) = duplex(32 * 1024);
        let (hr, hw) = split(h);
        let (pr, pw) = split(p);
        let _ = Peer::open(pr, pw, handler);
        Peer::open(
            hr,
            hw,
            Box::new(|_, _, _| Box::pin(async { Err("no callbacks".into()) })),
        )
    }

    #[tokio::test]
    async fn unsupported_before_pcm_selects_wav() {
        let peer = pair(Box::new(|_, method, _| {
            Box::pin(async move {
                assert_eq!(method, sdk::OPEN);
                Ok(json!(sdk::OpenReply::Unsupported))
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[22; 17]);
        assert_eq!(turn.finish().await.unwrap(), Outcome::Wav);
    }

    #[tokio::test]
    async fn old_final_is_discarded_and_cancelled() {
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new(move |_, method, params| {
            let events = events.clone();
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                let reply = match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED => json!(sdk::Ack {
                        session,
                        received: 1
                    }),
                    sdk::END => json!(sdk::Final {
                        session: session + 1,
                        samples: 1,
                        text: "obsolete".into()
                    }),
                    sdk::CANCEL => {
                        let _ = events.send(session);
                        json!(null)
                    }
                    _ => unreachable!(),
                };
                Ok(reply)
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[22]);
        assert_eq!(turn.finish().await.unwrap_err(), "stream_invalid_final");
        assert!(
            tokio::time::timeout(CANCEL_TIMEOUT, observed.recv())
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn final_after_cancel_cannot_complete_the_next_turn() {
        let release_final = std::sync::Arc::new(tokio::sync::Notify::new());
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new({
            let release_final = release_final.clone();
            move |_, method, params| {
                let release_final = release_final.clone();
                let events = events.clone();
                Box::pin(async move {
                    let session = params["session"].as_u64().unwrap();
                    let reply = match method.as_str() {
                        sdk::OPEN => json!(sdk::OpenReply::Ready {
                            session,
                            version: sdk::VERSION,
                        }),
                        sdk::FEED => json!(sdk::Ack {
                            session,
                            received: params["samples"].as_u64().unwrap() as u32,
                        }),
                        sdk::END => {
                            let samples = params["samples"].as_u64().unwrap() as u32;
                            if samples == 1 {
                                events.send(sdk::END).unwrap();
                                release_final.notified().await;
                                events.send("late_final").unwrap();
                            }
                            json!(sdk::Final {
                                session,
                                samples,
                                text: if samples == 1 { "obsolete" } else { "current" }.into(),
                            })
                        }
                        sdk::CANCEL => {
                            events.send(sdk::CANCEL).unwrap();
                            json!(null)
                        }
                        _ => unreachable!(),
                    };
                    Ok(reply)
                })
            }
        }));

        tokio::time::timeout(Duration::from_secs(8), async {
            let mut first = Turn::new(peer.clone(), String::new(), String::new());
            first.push(&[1]);
            let finalizing = tokio::spawn(first.finish());
            assert_eq!(observed.recv().await, Some(sdk::END));
            finalizing.abort();
            assert!(finalizing.await.unwrap_err().is_cancelled());
            assert_eq!(observed.recv().await, Some(sdk::CANCEL));

            let mut next = Turn::new(peer, String::new(), String::new());
            next.push(&[2, 3]);
            release_final.notify_one();
            assert_eq!(observed.recv().await, Some("late_final"));
            assert_eq!(
                next.finish().await.unwrap(),
                Outcome::Final("current".into())
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn finalization_has_one_budget_including_queued_feed_and_end() {
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new(move |_, method, params| {
            let events = events.clone();
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                Ok(match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED => {
                        events.send(sdk::FEED).unwrap();
                        tokio::time::sleep(Duration::from_millis(1900)).await;
                        json!(sdk::Ack {
                            session,
                            received: (params["offset"].as_u64().unwrap()
                                + params["samples"].as_u64().unwrap())
                                as u32,
                        })
                    }
                    sdk::END => {
                        tokio::time::sleep(Duration::from_millis(3800)).await;
                        json!(sdk::Final {
                            session,
                            samples: params["samples"].as_u64().unwrap() as u32,
                            text: "too late".into(),
                        })
                    }
                    sdk::CANCEL => {
                        events.send(sdk::CANCEL).unwrap();
                        std::future::pending().await
                    }
                    _ => unreachable!(),
                })
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[1; 2 * BLOCK]);
        assert_eq!(observed.recv().await, Some(sdk::FEED));
        let ended = tokio::time::Instant::now();
        assert_eq!(turn.finish().await.unwrap_err(), "stream_deadline");
        assert_eq!(ended.elapsed(), Duration::from_secs(5));
        assert_eq!(observed.recv().await, Some(sdk::FEED));
        assert_eq!(observed.recv().await, Some(sdk::CANCEL));
    }

    #[tokio::test(start_paused = true)]
    async fn full_queue_at_end_times_out_and_failed_cleanup_releases_next_turn() {
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new(move |_, method, params| {
            let events = events.clone();
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                let reply = match method.as_str() {
                    sdk::OPEN => {
                        events.send(sdk::OPEN).unwrap();
                        if params["model"] == "slow" {
                            tokio::time::sleep(Duration::from_millis(1900)).await;
                        }
                        json!(sdk::OpenReply::Ready {
                            session,
                            version: sdk::VERSION
                        })
                    }
                    sdk::FEED => {
                        let samples = params["samples"].as_u64().unwrap() as u32;
                        let offset = params["offset"].as_u64().unwrap() as u32;
                        if samples == BLOCK as u32 {
                            tokio::time::sleep(Duration::from_millis(1900)).await;
                        }
                        json!(sdk::Ack {
                            session,
                            received: offset + samples
                        })
                    }
                    sdk::END => json!(sdk::Final {
                        session,
                        samples: params["samples"].as_u64().unwrap() as u32,
                        text: "current".into(),
                    }),
                    sdk::CANCEL => {
                        events.send(sdk::CANCEL).unwrap();
                        std::future::pending().await
                    }
                    _ => unreachable!(),
                };
                Ok(reply)
            })
        }));
        let serial = Arc::default();
        let mut turn = Turn::open(
            peer.clone(),
            "slow".into(),
            String::new(),
            Arc::clone(&serial),
        );
        turn.push(&vec![1; QUEUE_BLOCKS * BLOCK]);
        assert_eq!(observed.recv().await, Some(sdk::OPEN));
        assert_eq!(turn.finish().await.unwrap_err(), DEADLINE);

        let started = Instant::now();
        let mut next = Turn::open(peer, String::new(), String::new(), serial);
        next.push(&[1, 2]);
        let result = next.finish();
        assert_eq!(observed.recv().await, Some(sdk::CANCEL));
        assert_eq!(observed.recv().await, Some(sdk::OPEN));
        assert!(started.elapsed() >= CANCEL_TIMEOUT);
        assert_eq!(result.await.unwrap(), Outcome::Final("current".into()));
    }

    #[tokio::test]
    async fn old_ack_fails_without_end_or_wav() {
        let (events, mut observed) = mpsc::unbounded_channel();
        let peer = pair(Box::new(move |_, method, params| {
            let events = events.clone();
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                events.send(method.clone()).unwrap();
                Ok(match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED => json!(sdk::Ack {
                        session: session + 1,
                        received: 1
                    }),
                    sdk::CANCEL => json!(null),
                    _ => unreachable!(),
                })
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        turn.push(&[1]);
        assert_eq!(turn.finish().await.unwrap_err(), "stream_invalid_ack");
        for method in [sdk::OPEN, sdk::FEED, sdk::CANCEL] {
            assert_eq!(
                tokio::time::timeout(CANCEL_TIMEOUT, observed.recv())
                    .await
                    .unwrap()
                    .as_deref(),
                Some(method)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn queued_pcm_can_keep_up_with_moderately_delayed_acks() {
        let feeds = Arc::new(AtomicU64::new(0));
        let received_feeds = Arc::clone(&feeds);
        let peer = pair(Box::new(move |_, method, params| {
            let feeds = Arc::clone(&received_feeds);
            Box::pin(async move {
                let session = params["session"].as_u64().unwrap();
                Ok(match method.as_str() {
                    sdk::OPEN => json!(sdk::OpenReply::Ready {
                        session,
                        version: sdk::VERSION
                    }),
                    sdk::FEED => {
                        feeds.fetch_add(1, Relaxed);
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        let size = params["samples"].as_u64().unwrap() as u32;
                        let offset = params["offset"].as_u64().unwrap() as u32;
                        json!(sdk::Ack {
                            session,
                            received: offset + size
                        })
                    }
                    sdk::END => {
                        assert_eq!(params["samples"], 80_000);
                        json!(sdk::Final {
                            session,
                            samples: 80_000,
                            text: "neutral".into()
                        })
                    }
                    sdk::CANCEL => json!(null),
                    _ => unreachable!(),
                })
            })
        }));
        let mut turn = Turn::new(peer, String::new(), String::new());
        for _ in 0..250 {
            turn.push(&[1; 320]);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            turn.finish().await.unwrap(),
            Outcome::Final("neutral".into())
        );
        assert!(feeds.load(Relaxed) < 200);
    }

    #[tokio::test]
    async fn producer_never_waits_for_a_saturated_queue() {
        let peer = pair(Box::new(|_, _, _| Box::pin(std::future::pending())));
        let mut turn = Turn::new(peer, String::new(), String::new());
        for _ in 0..=QUEUE_BLOCKS {
            turn.push(&[1]);
        }
        assert_eq!(turn.finish().await.unwrap_err(), "stream_queue_overflow");
    }
}
