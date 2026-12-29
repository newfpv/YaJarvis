use super::{App, bad, ok, reply};
use crate::settings::MAX_TRAIN_LIMIT_MB;
use crate::training_io::{self, Transfer};
use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::stream::try_unfold;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt};

const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(600);

pub fn routes() -> axum::Router<App> {
    use axum::routing::{get, post, put};
    axum::Router::new()
        .route("/api/train/records", get(list).put(settings).delete(clear))
        .route("/api/train/records/clip", get(clip))
        .route("/api/train/records/move", post(move_clip))
        .route("/api/train/records/compact", post(compact))
        .route("/api/train/records/download", get(download))
        .route(
            "/api/train/wake/diagnostics",
            get(wake_diagnostics).put(wake_sensitivity),
        )
        .route(
            "/api/train/background",
            get(background)
                .post(start_background)
                .delete(stop_background),
        )
        .route(
            "/api/train/background/cloud",
            put(connect).delete(disconnect),
        )
}

async fn wake_diagnostics(State(app): State<App>) -> Response {
    let (base, music, reply_sensitivity) = app.store.with(|s| {
        (
            s.wake_sensitivity,
            s.wake_sensitivity_music,
            s.wake_sensitivity_reply,
        )
    });
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "base": base,
            "music": music,
            "reply": reply_sensitivity,
            "peaks": app.engine.listener.peaks(),
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct WakeSensitivity {
    music: i64,
    reply: i64,
}

async fn wake_sensitivity(State(app): State<App>, Json(input): Json<WakeSensitivity>) -> Response {
    if !(0..=10).contains(&input.music) || !(0..=10).contains(&input.reply) {
        return bad("Укажите чувствительность от 1 до 10 или выберите общую");
    }
    match app.store.update(|s| -> std::io::Result<()> {
        s.wake_sensitivity_music = input.music;
        s.wake_sensitivity_reply = input.reply;
        Ok(())
    }) {
        Ok(()) => wake_diagnostics(State(app)).await,
        Err(error) => bad(error.to_string()),
    }
}

async fn request(app: &App, method: &str, params: Value) -> Result<Value, String> {
    training_io::call(&app.plugins, method, params, Duration::from_secs(35)).await
}

fn result(result: Result<Value, String>) -> Response {
    match result {
        Ok(Value::Null) => ok(),
        Ok(value) => reply(StatusCode::OK, value),
        Err(error) => bad(error),
    }
}

#[derive(Deserialize, Default)]
struct ListQuery {
    profile_id: Option<String>,
    #[serde(default)]
    refresh: Option<u8>,
}

fn selected(app: &App, query: &ListQuery) -> Result<String, String> {
    let active = app.store.with(|s| s.wake_profile.clone());
    if query.profile_id.as_ref().is_some_and(|id| *id != active) {
        return Err("Активная фраза изменилась. Обновите страницу".into());
    }
    Ok(active)
}

async fn list(State(app): State<App>, Query(q): Query<ListQuery>) -> Response {
    let profile_id = match selected(&app, &q) {
        Ok(id) => id,
        Err(e) => return bad(e),
    };
    let (mode, limit, voice_review) =
        app.store.with(|s| (s.train_mode, s.train_limit_mb, s.train_voice_review));
    let refresh = q.refresh.unwrap_or(0) != 0;
    result(
        request(
            &app,
            "training.records",
            json!({"profile_id": profile_id, "mode": mode, "limit": limit, "voice_review": voice_review, "refresh": refresh}),
        )
        .await,
    )
}

async fn compact(State(app): State<App>) -> Response {
    result(request(&app, "training.compact", Value::Null).await)
}

#[derive(Deserialize)]
struct Settings {
    mode: Option<bool>,
    voice_review: Option<bool>,
    limit_mb: Option<i64>,
}

async fn settings(State(app): State<App>, Json(input): Json<Settings>) -> Response {
    match app.store.update(|s| -> std::io::Result<()> {
        if let Some(mode) = input.mode {
            s.train_mode = mode;
        }
        if let Some(voice_review) = input.voice_review {
            s.train_voice_review = voice_review;
        }
        if let Some(limit) = input.limit_mb {
            s.train_limit_mb = limit.clamp(1, MAX_TRAIN_LIMIT_MB);
        }
        Ok(())
    }) {
        Ok(()) => ok(),
        Err(error) => bad(error.to_string()),
    }
}

#[derive(Deserialize)]
struct Clip {
    kind: String,
    name: String,
}

#[derive(Deserialize)]
struct ClipQuery {
    kind: String,
    name: String,
    #[serde(default)]
    download: Option<u8>,
}

fn clip_download_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| matches!(c, '.' | '_'));
    if trimmed.is_empty() {
        "clip.wav".into()
    } else if trimmed.to_ascii_lowercase().ends_with(".wav") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.wav")
    }
}

/// Файл, который пишет плагин. Страницу могут закрыть раньше ответа: тогда дожидаемся плагина
/// и убираем за ним, иначе он создаст файл заново и тот останется в памяти колонки.
async fn received<F, Fut>(work: F) -> Result<Transfer, String>
where
    F: FnOnce(std::path::PathBuf) -> Fut + Send + 'static,
    Fut: Future<Output = Result<Value, String>> + Send + 'static,
{
    let transfer = Transfer::new()?;
    tokio::spawn(async move {
        work(transfer.path().to_owned()).await?;
        Ok(transfer)
    })
    .await
    .map_err(|error| error.to_string())?
}

async fn clip(State(app): State<App>, Query(input): Query<ClipQuery>) -> Response {
    let (kind, name) = (input.kind, input.name.clone());
    let transfer = match received(move |file| async move {
        let profile_id = app.store.with(|s| s.wake_profile.clone());
        request(&app, "training.clip", json!({"profile_id":profile_id,"kind":kind,"name":name,"file":file})).await
    }).await {
        Ok(transfer) => transfer,
        Err(error) => return bad(error),
    };
    let body = match tokio::fs::read(transfer.path()).await {
        Ok(body) => body,
        Err(error) => return bad(error.to_string()),
    };
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, "audio/wav")
        .header(header::CACHE_CONTROL, "private, max-age=300");
    if input.download.unwrap_or(0) != 0 {
        let filename = clip_download_filename(&input.name);
        response = response.header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        );
    }
    response.body(Body::from(body)).unwrap()
}

#[derive(Deserialize)]
struct Move {
    #[serde(flatten)]
    clip: Clip,
    to: String,
}

async fn move_clip(State(app): State<App>, Json(input): Json<Move>) -> Response {
    result(
        request(
            &app,
            "training.move",
            json!({"profile_id":app.store.with(|s| s.wake_profile.clone()), "kind":input.clip.kind,"name":input.clip.name,"to":input.to}),
        )
        .await,
    )
}

async fn clear(State(app): State<App>, Query(q): Query<ListQuery>) -> Response {
    let profile_id = match selected(&app, &q) {
        Ok(id) => id,
        Err(e) => return bad(e),
    };
    result(request(&app, "training.clear", json!({"profile_id":profile_id})).await)
}

async fn download(State(app): State<App>, Query(q): Query<ListQuery>) -> Response {
    let profile_id = match selected(&app, &q) {
        Ok(id) => id,
        Err(e) => return bad(e),
    };
    let sensitivity = app.store.with(|s| s.wake_sensitivity);
    let (body, length) = match archive(app, sensitivity, profile_id).await {
        Ok(archive) => archive,
        Err(error) => return bad(error),
    };
    let name = format!(
        "attachment; filename=jarvis-train-{}.zip",
        jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S")
    );
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::CONTENT_DISPOSITION, name)
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(length) = length {
        response = response.header(header::CONTENT_LENGTH, length);
    }
    response.body(body).unwrap()
}

async fn archive(app: App, sensitivity: i64, profile_id: String) -> Result<(Body, Option<u64>), String> {
    // Старые версии плагина используют файл и игнорируют путь сокета.
    let transfer = Transfer::new()?;
    let params = json!({"profile_id": profile_id, "sensitivity": sensitivity, "file": transfer.path()});
    #[cfg(unix)]
    if let Ok((socket, listener)) = training_io::ArchiveSocket::bind() {
        let mut params = params;
        params["socket"] = json!(socket.path());
        let mut request = AbortOnDrop::new(tokio::spawn(async move {
            training_io::call(&app.plugins, "training.archive", params, ARCHIVE_TIMEOUT).await
        }));
        return tokio::select! {
            biased;
            accepted = listener.accept() => {
                let (stream, _) = accepted.map_err(|error| error.to_string())?;
                drop(listener);
                drop(socket);
                drop(transfer);
                let body = start_stream(stream, request).await?;
                Ok((body, None))
            }
            result = &mut request => {
                result.map_err(|error| error.to_string())??;
                archive_file(transfer).await
            }
        };
    }
    training_io::call(&app.plugins, "training.archive", params, ARCHIVE_TIMEOUT).await?;
    archive_file(transfer).await
}

#[cfg(any(unix, test))]
struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

#[cfg(any(unix, test))]
impl<T> AbortOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(Some(handle))
    }
}

#[cfg(any(unix, test))]
impl<T> Future for AbortOnDrop<T> {
    type Output = Result<T, tokio::task::JoinError>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let ready =
            std::pin::Pin::new(self.0.as_mut().expect("polled after completion")).poll(cx);
        if ready.is_ready() {
            self.0 = None;
        }
        ready
    }
}

#[cfg(any(unix, test))]
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

#[cfg(any(unix, test))]
async fn start_stream(
    mut stream: impl AsyncRead + Send + Unpin + 'static,
    mut request: AbortOnDrop<Result<Value, String>>,
) -> Result<Body, String> {
    let mut first = vec![0; 64 * 1024];
    let (len, pending) = tokio::select! {
        biased;
        read = stream.read(&mut first) => {
            (read.map_err(|error| error.to_string())?, Some(request))
        }
        result = &mut request => {
            result.map_err(|error| error.to_string())??;
            let len = stream.read(&mut first).await.map_err(|error| error.to_string())?;
            (len, None)
        }
    };
    if len == 0 {
        if let Some(request) = pending {
            request.await.map_err(|error| error.to_string())??;
        }
        return Err("Пустой архив".into());
    }
    first.truncate(len);
    Ok(download_stream_from(Some(Bytes::from(first)), stream, async move {
        if let Some(request) = pending {
            request.await.map_err(io::Error::other)?.map_err(io::Error::other)?;
        }
        Ok(())
    }))
}

async fn archive_file(transfer: Transfer) -> Result<(Body, Option<u64>), String> {
    let file = tokio::fs::File::open(transfer.path())
        .await
        .map_err(|error| error.to_string())?;
    let length = file.metadata().await.map_err(|error| error.to_string())?.len();
    let body = download_stream(file, async move {
        drop(transfer);
        Ok(())
    });
    Ok((body, Some(length)))
}

fn download_stream(
    reader: impl AsyncRead + Send + Unpin + 'static,
    finish: impl Future<Output = io::Result<()>> + Send + 'static,
) -> Body {
    download_stream_from(None, reader, finish)
}

fn download_stream_from(
    first: Option<Bytes>,
    reader: impl AsyncRead + Send + Unpin + 'static,
    finish: impl Future<Output = io::Result<()>> + Send + 'static,
) -> Body {
    Body::from_stream(try_unfold(
        (first, reader, finish),
        |(mut first, mut reader, finish)| async move {
            if let Some(chunk) = first.take() {
                return Ok(Some((chunk, (None, reader, finish))));
            }
            let mut chunk = vec![0; 64 * 1024];
            let len = reader.read(&mut chunk).await?;
            if len == 0 {
                drop(reader);
                finish.await?;
                return Ok::<_, io::Error>(None);
            }
            chunk.truncate(len);
            Ok(Some((Bytes::from(chunk), (None, reader, finish))))
        },
    ))
}

async fn background(State(app): State<App>) -> Response {
    result(request(&app, "training.background.status", Value::Null).await)
}

#[derive(Deserialize)]
struct Background {
    minutes: u32,
}

async fn start_background(State(app): State<App>, Json(input): Json<Background>) -> Response {
    if !app.engine.mic.online()
        || !app
            .engine
            .listener
            .ready
            .load(std::sync::atomic::Ordering::Acquire)
        || !app.store.with(|s| s.wake_enabled)
    {
        return bad("Для записи фона включите микрофон и распознавание фразы активации");
    }
    let started = request(
        &app,
        "training.background.start",
        json!({"minutes":input.minutes}),
    )
    .await;
    if started.is_ok() {
        app.engine.set_background_training(Some(input.minutes));
    }
    result(started)
}

async fn stop_background(State(app): State<App>) -> Response {
    app.engine.set_background_training(None);
    result(request(&app, "training.background.stop", Value::Null).await)
}

async fn connect(State(app): State<App>, body: Option<Json<Value>>) -> Response {
    let input = body.map(|Json(v)| v).unwrap_or(Value::Null);
    result(request(&app, "training.background.connect", input).await)
}

async fn disconnect(State(app): State<App>) -> Response {
    let disconnected = request(&app, "training.background.disconnect", Value::Null).await;
    if disconnected.is_ok() {
        app.engine.set_background_training(None);
    }
    result(disconnected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[tokio::test]
    async fn sends_archive_bytes_before_completion_and_reports_producer_errors() {
        let (complete, result) = tokio::sync::oneshot::channel();
        let body = download_stream(&b"ZIP chunk"[..], async move { result.await.unwrap() });
        let mut chunks = body.into_data_stream();

        assert_eq!(chunks.next().await.unwrap().unwrap(), "ZIP chunk");
        complete.send(Err(io::Error::other("archive failed"))).unwrap();
        let error = chunks.next().await.unwrap().unwrap_err();
        assert_eq!(error.to_string(), "archive failed");
    }

    /// На Миди 27.12 осталось четыре образца в /tmp: страницу закрыли, пока плагин их писал.
    #[tokio::test]
    async fn clip_written_after_the_page_is_closed_is_removed() {
        let (path_tx, path_rx) = tokio::sync::oneshot::channel();
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let (written_tx, written) = tokio::sync::oneshot::channel::<()>();
        let page = tokio::spawn(received(move |file| async move {
            path_tx.send(file.clone()).unwrap();
            // Плагин — отдельный процесс: он допишет файл, даже если ответ уже никому не нужен.
            let plugin = tokio::spawn(async move {
                wait.await.unwrap();
                tokio::fs::write(&file, b"RIFF").await.unwrap();
                written_tx.send(()).unwrap();
            });
            plugin.await.map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }));
        let path = path_rx.await.unwrap();
        page.abort();
        assert!(page.await.is_err());
        go.send(()).unwrap();
        written.await.unwrap();
        for _ in 0..100 {
            if !path.exists() { return; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let _ = std::fs::remove_file(&path);
        panic!("копия образца осталась в памяти колонки");
    }

    #[tokio::test]
    async fn removes_archive_file_if_download_is_dropped() {
        let transfer = Transfer::new().unwrap();
        let path = transfer.path().to_owned();
        let data = vec![42; 100 * 1024];
        tokio::fs::write(&path, &data).await.unwrap();
        let (body, length) = archive_file(transfer).await.unwrap();
        assert_eq!(length, Some(data.len() as u64));

        let mut chunks = body.into_data_stream();
        let chunk = chunks.next().await.unwrap().unwrap();
        assert_eq!(&chunk[..], &data[..chunk.len()]);
        assert!(chunk.len() < data.len());
        drop(chunks);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn start_stream_returns_producer_error_before_sending_body() {
        let (client, server) = tokio::io::duplex(64);
        let request = AbortOnDrop::new(tokio::spawn(async move {
            drop(server);
            Err::<Value, String>("missing wake.bin".into())
        }));
        let Err(error) = start_stream(client, request).await else {
            panic!("expected producer error");
        };
        assert_eq!(error, "missing wake.bin");
    }

    #[tokio::test]
    async fn start_stream_succeeds_when_producer_finishes_before_first_read() {
        use tokio::io::AsyncWriteExt;

        let (client, mut server) = tokio::io::duplex(64);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let request = AbortOnDrop::new(tokio::spawn(async move {
            server.write_all(b"tiny zip").await.unwrap();
            drop(server);
            let _ = done_tx.send(());
            Ok::<Value, String>(Value::Null)
        }));
        done_rx.await.unwrap();
        tokio::task::yield_now().await;

        let body = start_stream(client, request).await.unwrap();
        let mut chunks = body.into_data_stream();
        let mut collected = Vec::new();
        while let Some(chunk) = chunks.next().await {
            collected.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(&collected, b"tiny zip");
    }

    #[tokio::test]
    async fn abort_on_drop_cancels_spawned_task() {
        struct Notify(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for Notify {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        let guard = AbortOnDrop::new(tokio::spawn(async move {
            let _notify = Notify(Some(dropped_tx));
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        }));
        started_rx.await.unwrap();
        drop(guard);
        tokio::time::timeout(Duration::from_secs(2), dropped_rx)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn clip_download_filename_sanitizes_and_keeps_wav() {
        assert_eq!(
            clip_download_filename("20261208_203210_p81_t3000.wav"),
            "20261208_203210_p81_t3000.wav"
        );
        let sanitized = clip_download_filename("../dir/bad\"\r\nname.wav");
        assert!(sanitized.is_ascii());
        assert!(!sanitized.contains(['"', '\r', '\n', '/', '\\']));
        assert!(sanitized.ends_with(".wav"));
        assert_eq!(sanitized, "bad___name.wav");
        assert_eq!(clip_download_filename("sample_1"), "sample_1.wav");
        assert_eq!(clip_download_filename("..."), "clip.wav");
        assert_eq!(clip_download_filename(""), "clip.wav");
    }
}
