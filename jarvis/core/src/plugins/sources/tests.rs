use super::*;
use crate::plugins::Hooks;
use jarvis_plugin_sdk::process::rpc::Handler;
use tokio::{
    io::{duplex, split},
    sync::Notify,
};

fn manifest(id: &str) -> Manifest {
    Manifest {
        id: id.to_owned(),
        name: id.to_owned(),
        kind: "rust".into(),
        api: 2,
        permissions: vec![PERMISSION.into()],
        provides: vec!["music".into()],
        ..Default::default()
    }
}

fn host() -> Arc<Host> {
    Host::new(std::env::temp_dir(), Hooks::default())
}

struct Player {
    host: Arc<Host>,
    m: Manifest,
    run: Lifetime,
    remote: Peer,
}
impl Player {
    fn new(host: &Arc<Host>, id: &str, handler: Handler) -> Self {
        let m = manifest(id);
        let run = Lifetime::new(&m, Arc::downgrade(host)).unwrap();
        let (a, b) = duplex(8192);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        run.bind(Peer::open(
            ar,
            aw,
            Box::new(|_, _, _| Box::pin(async { Err("unexpected callback".into()) })),
        ));
        Self {
            host: host.clone(),
            m,
            run,
            remote: Peer::open(br, bw, handler),
        }
    }
    fn silent(host: &Arc<Host>, id: &str) -> Self {
        Self::new(host, id, Box::new(|_, _, _| panic!("unexpected command")))
    }
    async fn call(&self, op: &str, params: Value) -> Result<Value, String> {
        self.host
            .source_rpc(
                &self.m,
                &self.run.session,
                &format!("system.source.{op}"),
                params,
            )
            .await
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.remote.close();
    }
}

#[test]
fn permissions_and_priority() {
    for m in [
        Manifest {
            api: 1,
            ..manifest("first")
        },
        Manifest {
            kind: "lua".into(),
            ..manifest("second")
        },
        Manifest {
            permissions: vec!["system.volume".into()],
            ..manifest("third")
        },
    ] {
        assert!(Lifetime::new(&m, Weak::new()).is_none());
    }
    let mut status = json!({"local_music":true});
    assert_eq!(priority(&status, false), (1, None));
    assert_eq!(priority(&status, true), (2, None));
    for (field, rank, reason) in [
        ("alarm", 3, "timer"),
        ("timers_ringing", 3, "timer"),
        ("dialog", 4, "voice"),
        ("house_call", 5, "call"),
    ] {
        status[field] = json!(true);
        assert_eq!(priority(&status, true), (rank, Some(reason)));
    }
}

#[tokio::test]
async fn metadata_validation_ownership_and_reregistration() {
    let h = host();
    let a = Player::silent(&h, "a");
    let b = Player::silent(&h, "b");
    for p in [
        json!({}),
        json!({"kind":"bad"}),
        json!({"id":"Bad ID","kind":"dlna"}),
        json!({"kind":"dlna","capabilities":["unknown"]}),
        json!({"kind":"dlna","duration":-1}),
        json!({"kind":"dlna","metadata":"bad"}),
        json!({"kind":"dlna","name":"a\nb"}),
    ] {
        assert!(a.call("register", p).await.is_err());
    }
    let p = json!({"id":"room","kind":"dlna","state":"playing","duration":10,"position":15,
        "metadata":{"title":"First","artist":"A"},"title":"Track","capabilities":["stop"]});
    let source = a.call("register", p.clone()).await.unwrap()["source"].clone();
    assert_eq!(source["position"], 10.0);
    assert_eq!(source["title"], "Track");
    assert_eq!(source["metadata"]["artist"], "A");
    assert!(!h.source_allows_pause("a"));
    a.call("claim", Value::Null).await.unwrap();
    a.call("register", p.clone()).await.unwrap();
    let before = h.source_status();
    assert_eq!(before["claimed"], "room");
    assert_eq!(before["active_source"]["claimed"], true);
    for method in ["register", "update", "release", "claim"] {
        assert!(b.call(method, p.clone()).await.is_err());
    }
    for p in [
        json!({"title":"New","volume":101}),
        json!({"title":"New","kind":"airplay"}),
        json!({"state":"wrong"}),
        json!({"title":"New","capabilities":["no"]}),
        json!({"playing":2}),
    ] {
        assert!(a.call("update", p).await.is_err());
        assert_eq!(h.source_status(), before);
    }
    a.call(
        "update",
        json!({"capabilities":["pause"],"metadata":{"album":"Test"}}),
    )
    .await
    .unwrap();
    assert!(h.source_allows_pause("a"));
    assert_eq!(h.source_status()["active_source"]["title"], "Track");
    assert_eq!(
        a.call("release", Value::Null).await.unwrap()["source"]["claimed"],
        false
    );
    assert!(h.source_status()["claimed"].is_null());
}

async fn check_switch(
    initial: &str,
    claim: bool,
    op: &str,
    cap: &'static str,
    result: &'static str,
) {
    let h = host();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let a = Player::new(
        &h,
        "a",
        Box::new(move |_, method, params| {
            seen.lock().unwrap().push((method, params));
            Box::pin(async move {
                match result {
                    "refuse" => Err("refused".into()),
                    "playing" => Ok(json!({"ok":true,"state":{"playing":true}})),
                    _ => Ok(
                        json!({"state":{"playing":false,"active":cap=="pause","paused":cap=="pause"}}),
                    ),
                }
            })
        }),
    );
    let b = Player::silent(&h, "b");
    let caps = if cap.is_empty() { vec![] } else { vec![cap] };
    a.call(
        "register",
        json!({"kind":"dlna","state":initial,"capabilities":caps}),
    )
    .await
    .unwrap();
    if claim {
        a.call("claim", Value::Null).await.unwrap();
    }
    if op != "register" {
        b.call("register", json!({"kind":"airplay"})).await.unwrap();
    }
    let before = h.source_status();
    let reply = b
        .call(
            op,
            if op == "claim" {
                Value::Null
            } else {
                json!({"kind":"airplay","state":"playing"})
            },
        )
        .await;
    let allowed = matches!(cap, "pause" | "stop");
    let ok = allowed && result == "ack";
    assert_eq!(reply.is_ok(), ok, "{initial} {claim} {op} {cap} {result}");
    let seen = calls.lock().unwrap();
    if allowed {
        assert_eq!(
            *seen,
            vec![("music".into(), json!({"op":cap,"args":{"source_id":"a"}}))]
        );
    } else {
        assert!(seen.is_empty());
    }
    let after = h.source_status();
    if ok {
        assert_eq!(after["active_source"]["id"], "b");
        assert_eq!(after["sources"][0]["active"], false);
        assert_eq!(after["sources"][0]["playing"], false);
        assert_eq!(after["sources"][0]["paused"], cap == "pause");
        assert_eq!(
            after["claimed"],
            if op == "claim" {
                json!("b")
            } else {
                Value::Null
            }
        );
    } else {
        assert_eq!(after, before);
    }
}

#[tokio::test]
async fn switching_requires_both_permission_and_an_acknowledged_state() {
    let mut cases = 0;
    for initial in ["playing", "active", "buffering", "paused"] {
        for claim in [false, true] {
            for op in ["register", "update", "claim"] {
                for cap in ["seek", "pause", "stop", ""] {
                    for result in ["refuse", "playing", "ack"] {
                        check_switch(initial, claim, op, cap, result).await;
                        cases += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cases, 288);
}

#[test]
fn command_delivery_does_not_prove_playback_stopped() {
    for reply in [
        Value::Null,
        json!(true),
        json!({}),
        json!({"active":false,"error":"refused"}),
        json!({"active":false,"playing":"yes"}),
        json!({"paused":true,"playing":1}),
        json!({"paused":true,"ok":"no"}),
        json!({"active":false,"pcm_released":"false"}),
        json!({"ok":false,"state":{"paused":true}}),
        json!({"active":false,"pcm_released":false}),
        json!({"value":{"pcm_released":false},"state":{"paused":true}}),
    ] {
        for action in ["pause", "stop"] {
            assert!(!confirmed(&reply, action));
        }
    }
    assert!(confirmed(&json!({"paused":true,"playing":false}), "pause"));
    assert!(confirmed(&json!({"active":false,"playing":false}), "stop"));
}

#[tokio::test]
async fn late_reply_does_not_replace_a_new_session_or_undo_a_release() {
    let h = host();
    let started = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let (begin, end) = (started.clone(), finish.clone());
    let a = Player::new(
        &h,
        "a",
        Box::new(move |_, _, _| {
            let end = end.clone();
            begin.notify_one();
            Box::pin(async move {
                end.notified().await;
                Ok(json!({"active":false}))
            })
        }),
    );
    let b = Player::silent(&h, "b");
    a.call(
        "register",
        json!({"kind":"dlna","playing":true,"capabilities":["stop"]}),
    )
    .await
    .unwrap();
    b.call("register", json!({"kind":"airplay"})).await.unwrap();
    let (reply, ()) = tokio::join!(b.call("claim", Value::Null), async {
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        assert!(b.call("claim", Value::Null).await.is_err());
        a.call("release", Value::Null).await.unwrap();
        a.call(
            "register",
            json!({"kind":"dlna","playing":true,"title":"New"}),
        )
        .await
        .unwrap();
        finish.notify_one();
    });
    assert_eq!(reply.unwrap_err(), STALE);
    assert_eq!(h.source_status()["active_source"]["title"], "New");
    assert!(h.source_status()["claimed"].is_null());
}

#[tokio::test]
async fn interruption_scope_and_cleanup_are_bound_to_the_process() {
    let h = host();
    let a = Player::silent(&h, "a");
    let info = json!({"kind":"dlna","playing":true,"capabilities":["pause"]});
    a.call("register", info.clone()).await.unwrap();
    a.call("claim", Value::Null).await.unwrap();
    let stale = a.run.session.clone();
    let guard = h.source_interruption(Some("a")).unwrap();
    assert_eq!(h.source_status()["active_source"]["preempted"], "voice");
    drop(a);
    assert_eq!(h.source_status()["sources"], json!([]));
    let a = Player::silent(&h, "a");
    a.call("register", info.clone()).await.unwrap();
    let call = h.source_interruption(None).unwrap();
    drop(guard);
    assert_eq!(h.source_status()["active_source"]["preempted"], "call");
    assert!(
        h.source_rpc(&a.m, &stale, "system.source.release", Value::Null)
            .await
            .is_err()
    );
    drop(call);
    assert!(h.source_status()["active_source"]["preempted"].is_null());
    for i in 1..8 {
        a.call("register", json!({"kind":"dlna","id":format!("s{i}")}))
            .await
            .unwrap();
    }
    assert!(
        a.call("register", json!({"kind":"dlna","id":"extra"}))
            .await
            .is_err()
    );
    drop(a);
    assert_eq!(h.source_status()["sources"], json!([]));
}

#[tokio::test]
async fn alarm_while_waiting_for_a_pause_blocks_handoff() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let alarm = Arc::new(AtomicBool::new(false));
    let check = alarm.clone();
    let h = Host::new(
        std::env::temp_dir(),
        Hooks {
            source_status: Box::new(move || json!({"alarm":check.load(Ordering::Acquire)})),
            ..Default::default()
        },
    );
    let signal = alarm.clone();
    let a = Player::new(
        &h,
        "a",
        Box::new(move |_, _, _| {
            signal.store(true, Ordering::Release);
            Box::pin(async { Ok(json!({"playing":false,"paused":true})) })
        }),
    );
    let b = Player::silent(&h, "b");
    a.call(
        "register",
        json!({"kind":"dlna","playing":true,"capabilities":["pause"]}),
    )
    .await
    .unwrap();
    a.call("claim", Value::Null).await.unwrap();
    b.call("register", json!({"kind":"airplay"})).await.unwrap();
    assert!(b.call("claim", Value::Null).await.is_err());
    let status = h.source_status();
    assert_eq!(status["claimed"], "a");
    assert_eq!(status["preempted"], "timer");
    assert!(status["sources"][0]["preempted"].is_null());
}

#[tokio::test]
async fn unresponsive_player_keeps_its_claim() {
    let h = host();
    let a = Player::new(
        &h,
        "a",
        Box::new(|_, _, _| Box::pin(std::future::pending())),
    );
    let b = Player::silent(&h, "b");
    a.call(
        "register",
        json!({"kind":"dlna","playing":true,"capabilities":["stop"]}),
    )
    .await
    .unwrap();
    a.call("claim", Value::Null).await.unwrap();
    let before = h.source_status();
    let answer = b
        .call("register", json!({"kind":"airplay","playing":true}))
        .await;
    assert_eq!(answer.unwrap_err(), "Плеер не подтвердил остановку");
    assert_eq!(h.source_status(), before);
}
