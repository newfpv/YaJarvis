//! Merged into the authenticated API router (not the public UI router).
use crate::ambilight::{Runtime, runtime};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path},
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};

pub(super) fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/api/ambilight", get(values))
        .route(
            "/api/ambilight/settings",
            post(settings).layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/api/ambilight/actions/{action}",
            post(action).layer(DefaultBodyLimit::max(8192)),
        )
}

type Error = (StatusCode, Json<Value>);
fn active() -> Result<&'static Runtime, Error> {
    runtime().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"Подсветка недоступна на этой станции"})),
        )
    })
}
async fn values() -> Result<Json<Value>, Error> {
    Ok(Json(active()?.values()))
}

// Settings and preset operations may sync to flash. Keep them off the async executor.
async fn apply(
    f: impl FnOnce(&Runtime) -> Result<Value, String> + Send + 'static,
) -> Result<Json<Value>, Error> {
    let app = active()?;
    tokio::task::spawn_blocking(move || f(app))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":"Ошибка подсветки"})),
            )
        })?
        .map(Json)
        .map_err(|error| (StatusCode::BAD_REQUEST, Json(json!({"error":error}))))
}
async fn settings(Json(patch): Json<Value>) -> Result<Json<Value>, Error> {
    apply(move |app| app.update(&patch)).await
}
async fn action(Path(op): Path<String>, Json(data): Json<Value>) -> Result<Json<Value>, Error> {
    apply(move |app| app.action(&op, &data)).await
}
