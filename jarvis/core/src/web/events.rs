//! Текущее состояние панели. Каждый клиент читает последнее значение watch
//! по мере готовности HTTP-соединения. Ни задач, ни очередей на клиента нет.
use super::{App, auth};
use crate::music::panel;
use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::stream::try_unfold;
use serde::Serialize;
use std::{
    convert::Infallible,
    time::{Duration, Instant},
};
use tokio::sync::watch;

const PING: Duration = Duration::from_secs(15);

#[derive(Serialize)]
struct Snapshot {
    v: u8,
    rev: u64,
    volume_pct: Option<i64>,
    music: Option<panel::State>,
    #[serde(skip)]
    at: Instant,
}

impl Snapshot {
    fn change(&self, prev: &Self) -> Option<&'static str> {
        match (&self.music, &prev.music) {
            (Some(cur), Some(old)) => {
                if cur.source != old.source || cur.source_name != old.source_name {
                    return Some("source_changed");
                }
                if cur.track != old.track {
                    return Some("track_changed");
                }
                if cur.playing != old.playing || cur.paused != old.paused || cur.loading != old.loading {
                    return Some("playback_changed");
                }
                // Позицию клиент ведёт сам. Учитываем округление до целых секунд у плагинов.
                let elapsed = if old.playing && !old.loading {
                    self.at.saturating_duration_since(prev.at).as_secs_f64()
                } else {
                    0.0
                };
                let delta = cur.pos - old.pos;
                if cur.seek != old.seek
                    || (cur.dur - old.dur).abs() > 0.5
                    || (delta.abs() > 0.01 && (delta - elapsed).abs() > 1.25)
                {
                    return Some("position_changed");
                }
                if cur.queue_rev != old.queue_rev {
                    return Some("queue_changed");
                }
            }
            (None, None) => {}
            _ => return Some("source_changed"),
        }
        (self.volume_pct != prev.volume_pct).then_some("volume_changed")
    }
}

struct Client<F> {
    app: App,
    valid: F,
    sessions: watch::Receiver<()>,
    volume: watch::Receiver<crate::speakervol::PanelVolume>,
    music: watch::Receiver<()>,
    previous: Option<Snapshot>,
    rev: u64,
    heartbeat: tokio::time::Interval,
}

impl<F: Fn(&App) -> bool> Client<F> {
    async fn next(&mut self) -> Option<Bytes> {
        loop {
            let mut ping = false;
            if self.previous.is_some() {
                tokio::select! {
                    _ = self.heartbeat.tick() => ping = true,
                    _ = self.sessions.changed() => {},
                    _ = self.volume.changed() => {},
                    _ = self.music.changed() => {},
                }
            }
            // Сначала отмечаем уведомления прочитанными, затем читаем общее состояние.
            // Изменение, пришедшее во время чтения, разбудит нас ещё раз.
            self.music.borrow_and_update();
            let current = Snapshot {
                v: 1,
                rev: self.rev + 1,
                volume_pct: self.volume.borrow_and_update().pct,
                music: self.app.engine.music.panel_state(),
                at: Instant::now(),
            };
            if !(self.valid)(&self.app) {
                return None;
            }
            let event = match &self.previous {
                None => Some("snapshot"),
                Some(prev) => current.change(prev),
            };
            self.previous = Some(current);
            if let Some(name) = event {
                self.rev += 1;
                let data = serde_json::to_string(self.previous.as_ref()?).ok()?;
                return Some(Bytes::from(format!("event: {name}\ndata: {data}\n\n")));
            }
            if ping {
                return Some(Bytes::from_static(b": ping\n\n"));
            }
        }
    }
}

pub(super) async fn stream(State(app): State<App>, req: Request) -> Response {
    let Some(valid) = auth::stream_session(&app, &req) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + PING, PING);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let client = Client {
        sessions: app.sessions.changes(),
        volume: crate::speakervol::volume_changes(),
        music: app.engine.music.panel_changes(),
        app,
        valid,
        heartbeat,
        previous: None,
        rev: 0,
    };
    let body = Body::from_stream(try_unfold(client, |mut client| async move {
        Ok::<_, Infallible>(client.next().await.map(|frame| (frame, client)))
    }));
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache, no-store")
        .header("x-accel-buffering", "no")
        .body(body)
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::{router, sale_prep::tests::test_app, tls::IsHttps};
    use axum::{Router, body::BodyDataStream, extract::ConnectInfo, http::Method};
    use futures_util::StreamExt;
    use serde_json::{Value, json};
    use std::net::SocketAddr;
    use tower::Service;

    async fn request(router: &mut Router, cookie: &str, https: bool, logout: bool) -> Response {
        let req = Request::builder()
            .uri(if logout { "/api/logout" } else { "/api/events" })
            .method(if logout { Method::POST } else { Method::GET })
            .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1234))))
            .extension(IsHttps(https))
            .header(header::COOKIE, cookie)
            .header(header::AUTHORIZATION, "Bearer test-bridge")
            .header("X-Jarvis", "1")
            .body(Body::empty())
            .unwrap();
        router.call(req).await.unwrap()
    }

    async fn connect(router: &mut Router, cookie: &str) -> BodyDataStream {
        let resp = request(router, cookie, false, false).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            resp.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        assert!(!resp.headers().contains_key(header::SET_COOKIE));
        resp.into_body().into_data_stream()
    }

    async fn frame(body: &mut BodyDataStream, name: &str, rev: u64) -> Value {
        let bytes = tokio::time::timeout(Duration::from_secs(2), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let data = std::str::from_utf8(&bytes).unwrap().strip_suffix("\n\n").unwrap();
        let (event, data) = data.split_once("\ndata: ").unwrap();
        assert_eq!(event, format!("event: {name}"));
        let data: Value = serde_json::from_str(data).unwrap();
        assert_eq!(data["rev"], rev);
        assert_eq!(data["v"], 1);
        data
    }

    #[tokio::test]
    async fn requires_panel_session_and_stops_on_logout() {
        let (app, _dir) = test_app("configured".into());
        app.store
            .update(|s| -> std::io::Result<()> {
                s.ha_bridge_token = "test-bridge".into();
                Ok(())
            })
            .unwrap();
        let mut router = router(app.clone());
        let expired = auth::test_cookie(&app, 31 * 86400, false);
        let secure = auth::test_cookie(&app, 0, true);
        for bad in ["", "jarvis_session=invalid", &expired, &secure] {
            assert_eq!(
                request(&mut router, bad, false, false).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            request(&mut router, &secure, true, false).await.status(),
            StatusCode::OK
        );
        let cookie = auth::test_cookie(&app, 2 * 86400, false);
        let mut stream = connect(&mut router, &cookie).await;
        frame(&mut stream, "snapshot", 1).await;
        assert_eq!(
            request(&mut router, &cookie, false, true).await.status(),
            StatusCode::OK
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            request(&mut router, &cookie, false, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn snapshots_changes_slow_reader_and_reconnect() {
        let (app, _dir) = test_app("configured".into());
        let mut router = router(app.clone());
        let cookie = auth::test_cookie(&app, 0, false);
        let music = &app.engine.music;
        let before = music.panel_subscribers();
        crate::speakervol::publish_volume(5);
        let mut fast = connect(&mut router, &cookie).await;
        let mut slow = connect(&mut router, &cookie).await;
        assert!(frame(&mut fast, "snapshot", 1).await["music"].is_null());
        frame(&mut slow, "snapshot", 1).await;
        let started = Instant::now();
        music.event_from(
            "alpha",
            "music.state",
            json!({
                "playing":true, "cur":{"id":12, "title":"One", "artist":"A", "durationMs":180000,
                "Url":"private", "Art":"private"}, "history":["private"], "next":[{"ID":"a"},{"ID":"b"}]
            }),
        );
        let state = frame(&mut fast, "source_changed", 2).await;
        let source_time = started.elapsed();
        assert_eq!(state["music"]["track"], json!({"ID":"12","Title":"One","Author":"A"}));
        assert_eq!(state["music"]["dur"], 180.0);
        assert!(!state.to_string().contains("private"));
        let changed = Instant::now();
        let mut value = json!({"active":true,"playing":true,"cur":{"ID":"13","Title":"Two"},"pos":0});
        music.event_from("alpha", "music.state", value.clone());
        frame(&mut fast, "track_changed", 3).await;
        let track_time = changed.elapsed();
        value["pos"] = json!(1);
        music.event_from("alpha", "music.state", value.clone());
        assert!(
            tokio::time::timeout(Duration::from_millis(15), fast.next())
                .await
                .is_err()
        );
        value["pos"] = json!(42);
        let seek = Instant::now();
        music.event_from("alpha", "music.state", value.clone());
        frame(&mut fast, "position_changed", 4).await;
        let seek_time = seek.elapsed();
        value["next"] = json!([{"ID":"b"},{"ID":"a"}]);
        music.event_from("alpha", "music.state", value.clone());
        assert_eq!(frame(&mut fast, "queue_changed", 5).await["music"]["queue_rev"], 1);
        value["playing"] = json!(false);
        value["paused"] = json!(true);
        let pause = Instant::now();
        music.event_from("alpha", "music.state", value);
        frame(&mut fast, "playback_changed", 6).await;
        let pause_time = pause.elapsed();
        let volume = Instant::now();
        for pct in 10..=45 {
            crate::speakervol::publish_volume(pct);
        }
        assert_eq!(frame(&mut fast, "volume_changed", 7).await["volume_pct"], 45);
        let volume_time = volume.elapsed();
        eprintln!(
            "In-process SSE: source={source_time:?} track={track_time:?} seek={seek_time:?} pause={pause_time:?} volume={volume_time:?}"
        );
        let latest = frame(&mut slow, "source_changed", 2).await;
        assert_eq!(latest["volume_pct"], 45);
        assert_eq!(latest["music"]["pos"], 42.0);
        assert_eq!(latest["music"]["paused"], true);
        assert_eq!(music.panel_subscribers(), before + 2);
        drop(fast);
        assert_eq!(music.panel_subscribers(), before + 1);
        let mut again = connect(&mut router, &cookie).await;
        assert_eq!(frame(&mut again, "snapshot", 1).await["music"], latest["music"]);
        music.event_from("beta", "music.state", json!({"playing":true,"cur":{"ID":"13"}}));
        assert_eq!(frame(&mut again, "source_changed", 2).await["music"]["source"], "beta");
        music.event_from("beta", "exit", Value::Null);
        assert!(frame(&mut again, "source_changed", 3).await["music"].is_null());
        tokio::time::pause();
        tokio::time::advance(PING).await;
        assert_eq!(again.next().await.unwrap().unwrap(), ": ping\n\n");
        app.store
            .update(|s| -> std::io::Result<()> {
                s.session_key = "rotated".into();
                Ok(())
            })
            .unwrap();
        music.event_from("beta", "music.state", json!({"active":true}));
        assert!(again.next().await.is_none());
    }
}

#[cfg(test)]
mod browser;
