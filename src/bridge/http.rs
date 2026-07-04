use std::fs;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::header::RANGE;
use axum::http::{HeaderMap, Response, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tokio::runtime::Builder as TokioRuntimeBuilder;

use super::config::BridgeConfig;
use super::job::{JobManager, JobSnapshot};
use super::media::read_file_response;

const INDEX_HTML: &str = include_str!("../../index.html");
const MAX_MAGNET_BYTES: usize = 8192;

pub fn run_http_server(config: BridgeConfig) -> Result<(), String> {
    let runtime = TokioRuntimeBuilder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("failed to create tokio runtime: {error}"))?;

    runtime.block_on(run_http_server_async(config))
}

async fn run_http_server_async(config: BridgeConfig) -> Result<(), String> {
    fs::create_dir_all(&config.cache_dir).map_err(|error| {
        format!(
            "failed to create cache dir {}: {error}",
            config.cache_dir.display()
        )
    })?;

    let bind = config.bind;
    let cache_dir = config.cache_dir.clone();
    let manager = JobManager::new(config);
    let app = Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/api/jobs", get(list_jobs).post(create_job))
        .route("/api/jobs/{id}", get(get_job))
        .route("/media/{id}", get(serve_media))
        .layer(DefaultBodyLimit::max(MAX_MAGNET_BYTES))
        .with_state(manager);

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|error| format!("failed to bind {bind}: {error}"))?;

    println!("bridge listening on http://{bind}");
    println!("cache dir: {}", cache_dir.display());

    axum::serve(listener, app)
        .await
        .map_err(|error| format!("server failed: {error}"))
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

#[derive(Serialize)]
struct HealthResponse {
    ok: bool,
    transport: &'static str,
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        transport: "tor-socks",
    })
}

async fn list_jobs(State(manager): State<JobManager>) -> Json<Vec<JobSnapshot>> {
    Json(manager.snapshots())
}

async fn create_job(
    State(manager): State<JobManager>,
    body: Bytes,
) -> Result<Json<JobSnapshot>, ApiError> {
    if body.len() > MAX_MAGNET_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("magnet body must be at most {MAX_MAGNET_BYTES} bytes"),
        ));
    }

    let source = std::str::from_utf8(&body).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "magnet body must be valid UTF-8".to_string(),
        )
    })?;

    manager
        .start_job(source.trim())
        .map(Json)
        .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error))
}

async fn get_job(
    State(manager): State<JobManager>,
    Path(id): Path<String>,
) -> Result<Json<JobSnapshot>, ApiError> {
    manager
        .snapshot(&id)
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn serve_media(
    State(manager): State<JobManager>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response<axum::body::Body>, ApiError> {
    let snapshot = manager.snapshot(&id).ok_or_else(ApiError::not_found)?;
    if !snapshot.is_ready() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "media is not ready".to_string(),
        ));
    }

    let path = manager.media_path(&id).ok_or_else(ApiError::not_found)?;
    let range = headers.get(RANGE).and_then(|value| value.to_str().ok());
    read_file_response(&path, range).await.map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to read media file: {error}"),
        )
    })
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    error: String,
}

impl ApiError {
    fn new(status: StatusCode, error: String) -> Self {
        Self { status, error }
    }

    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not found".to_string())
    }
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (self.status, Json(ErrorResponse { error: self.error })).into_response()
    }
}
