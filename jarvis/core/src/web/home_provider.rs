//! Provider device controls mount in existing authenticated browser API only.
use super::{App, bad, reply};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use jarvis_plugin_sdk::home::Command;
use serde_json::json;

pub async fn providers(State(app): State<App>) -> Response {
    reply(StatusCode::OK, app.plugins.home_providers().await)
}
pub async fn control(
    State(app): State<App>,
    Path((provider, id)): Path<(String, String)>,
    Json(cmd): Json<Command>,
) -> Response {
    match app.plugins.home_control(&provider, &id, cmd).await {
        Ok(result) => reply(StatusCode::OK, json!(result)),
        Err(error) => bad(error),
    }
}

// Empty typed body: explicit user request, existing auth and CSRF middleware.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryRequest {}
pub async fn telemetry(
    State(app): State<App>,
    Path((provider, id)): Path<(String, String)>,
    Json(_): Json<TelemetryRequest>,
) -> Response {
    match app.plugins.home_telemetry(&provider, &id).await {
        Ok(result) => reply(StatusCode::OK, json!(result)),
        Err(error) => bad(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::{Mic, Player, RawMicBuf},
        bio::BioStore,
        engine::Engine,
        journal::Journal,
        led::Leds,
        music::Music,
        plugins::{Hooks, Host},
        settings::{Store, default_led, rand_hex},
        timers::Timers,
        tools::Tools,
        vpn::Proxy,
        wake::Listener,
    };
    use std::{net::SocketAddr, path::Path, sync::Arc};
    #[tokio::test]
    async fn actual_http_home_auth_and_body_validation() {
        let dir = std::env::temp_dir().join(format!("home-http-{}", rand_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let pass = "synthetic-home-test-only";
        store
            .update(|s| -> std::io::Result<()> {
                s.password_hash = bcrypt::hash(pass, 4).unwrap();
                s.session_key = rand_hex(32);
                Ok(())
            })
            .unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        let proxy = Proxy::new(store.clone());
        let mic = Mic::new(dir.join("mic.sock"), Box::new(|| 0));
        let player = Player::new(Path::new(""), Box::new(|| 40), Box::new(|| 1.0));
        let leds = Leds::new(Box::new(default_led));
        let journal = Arc::new(Journal::default());
        let tools = Arc::new(Tools::new(host.clone(), store.clone()));
        let (listener, _) = Listener::new(&dir, &store, false);
        let music = Arc::new(Music::default());
        let timers = Timers::open(dir.join("timers.json"));
        let bio = Arc::new(BioStore::open(&dir));
        let engine = Engine::new(
            tokio::runtime::Handle::current(),
            store.clone(),
            host.clone(),
            proxy.clone(),
            mic,
            player,
            leds,
            journal,
            tools,
            listener,
            dir.clone(),
            music,
            timers.clone(),
            bio.clone(),
            RawMicBuf::new(16000 * 3),
        );
        let app = super::super::Web::new(store, host, proxy, dir.clone(), engine, timers, bio);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                l,
                super::super::router(app).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let c = reqwest::Client::builder().no_proxy().build().unwrap();
        let list = format!("{base}/api/home/providers");
        let control = format!("{base}/api/home/providers/foo/devices/bar/control");
        let telemetry = format!("{base}/api/home/providers/foo/devices/bar/telemetry");
        assert_eq!(
            c.post(&telemetry)
                .header("x-jarvis", "1")
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            c.get(&list).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let cmd = json!({"type":"power","on":true});
        assert_eq!(
            c.post(&control)
                .header("x-jarvis", "1")
                .json(&cmd)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let login = c
            .post(format!("{base}/api/login"))
            .header("x-jarvis", "1")
            .json(&json!({"password":pass}))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        let cookie = login.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let response = c.get(&list).header("cookie", &cookie).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response
                .headers()
                .get("cache-control")
                .is_some_and(|v| v == "no-store")
        );
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            json!({"providers":[]})
        );
        assert_eq!(
            c.post(&control)
                .header("cookie", &cookie)
                .json(&cmd)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            c.post(&control)
                .header("cookie", &cookie)
                .header("x-jarvis", "1")
                .json(&json!({"type":"power","on":true,"cluster":6}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            c.post(&control)
                .header("cookie", &cookie)
                .header("x-jarvis", "1")
                .json(&cmd)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            c.post(&telemetry)
                .header("cookie", &cookie)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            c.post(&telemetry)
                .header("cookie", &cookie)
                .header("x-jarvis", "1")
                .json(&json!({"on":true}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            c.post(&telemetry)
                .header("cookie", &cookie)
                .header("x-jarvis", "1")
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        server.abort();
        let _ = server.await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
