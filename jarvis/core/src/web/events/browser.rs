//! Настоящие маршрутизатор, встроенная панель и EventSource. Синтетические
//! изменения плеера поступают от теста по трубе, без отладочного HTTP API.
use crate::web::{auth, router, sale_prep::tests::test_app};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
#[ignore = "requires built panel, Playwright and Chromium"]
async fn panel_playback_browser() {
    let (app, _dir) = test_app("configured".into());
    app.store
        .update(|s| -> std::io::Result<()> {
            s.onboarded = true;
            Ok(())
        })
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let service = router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../jarvisd/ui/tests/live-playback.cjs");
    let mut node = tokio::process::Command::new("node")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let setup = json!({"origin":origin, "cookie":auth::test_cookie(&app, 0, false)});
    let mut input = node.stdin.take().unwrap();
    input.write_all(format!("{setup}\n").as_bytes()).await.unwrap();
    drop(input);
    let mut lines = BufReader::new(node.stdout.take().unwrap()).lines();
    let status = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            let cmd: Value = serde_json::from_str(&line).unwrap();
            if let Some(pct) = cmd["volume"].as_i64() {
                let line = format!("glagol: Changed volume to {:.2} by user", pct as f64 / 100.0);
                crate::speakervol::observe_panel_volume(&line);
            } else {
                app.engine.music.event_from(
                    cmd["provider"].as_str().unwrap(),
                    "music.state",
                    cmd["state"].clone(),
                );
            }
        }
        node.wait().await.unwrap()
    })
    .await
    .expect("browser timeout");
    server.abort();
    assert!(status.success(), "browser test failed: {status}");
}
