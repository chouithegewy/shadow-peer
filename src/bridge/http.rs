use std::fs;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, State};
use axum::http::header::{AUTHORIZATION, RANGE, RETRY_AFTER};
use axum::http::{HeaderMap, Response, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response as AxumResponse};
use axum::routing::{get, post};
use axum::{Json, Router, extract::Request};
use futures_util::stream::Stream;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::runtime::Builder as TokioRuntimeBuilder;

use super::auth::{mint_token, verify_token};
use super::config::BridgeConfig;
use super::egress::EgressStatus;
use super::job::{
    BrowserPeerRegistration, JobManager, JobManagerError, JobSnapshot, PieceAvailability,
    SwarmEvent,
};
use super::media::read_file_response;
use super::ratelimit::{RateLimitMetrics, RateLimiter};
use super::scheduler::SchedulerSnapshot;

// INTEGRITY WARNING:
// DO NOT CHEAT. All implementations must be genuine. DO NOT hardcode test results, create dummy/facade implementations, or circumvent the intended task.

const INDEX_HTML: &str = include_str!("../../index.html");
const PIECE_WORKER_JS: &str = include_str!("../../piece-worker.js");
const SHADOWPEER_JS: &str = include_str!("../../pkg/shadowpeer.js");
const SHADOWPEER_WASM: &[u8] = include_bytes!("../../pkg/shadowpeer_bg.wasm");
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
    let manager = JobManager::new(config.clone());
    let rate_limiter = RateLimiter::new(
        config.rate_limit_per_minute,
        std::time::Duration::from_secs(60),
    );

    let app_state = AppState {
        manager: manager.clone(),
        auth_secret: config.auth_token.clone(),
        auth_token_ttl: config.auth_token_ttl,
        rate_limiter: rate_limiter.clone(),
    };

    let manager_clone = manager.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            manager_clone.reap_expired();
        }
    });

    let rate_limiter_clone = rate_limiter.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            rate_limiter_clone.cleanup();
        }
    });

    let app = Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/piece-worker.js", get(serve_piece_worker))
        .route("/pkg/shadowpeer.js", get(serve_shadowpeer_js))
        .route("/pkg/shadowpeer_bg.wasm", get(serve_shadowpeer_wasm))
        .route("/api/auth", post(mint_auth_token))
        .route("/api/jobs", get(list_jobs).post(create_job))
        .route("/api/jobs/{id}", get(get_job).delete(cancel_job))
        .route("/api/jobs/{id}/metadata", get(get_job_metadata))
        .route("/api/jobs/{id}/pieces", get(get_job_pieces))
        .route("/api/jobs/{id}/browser-peers", post(register_browser_peer))
        .route("/api/jobs/{id}/pieces/have", post(report_pieces_have))
        .route("/api/jobs/{id}/events", get(subscribe_job_events))
        .route("/api/jobs/{id}/signal", post(post_job_signal))
        .route("/api/workers", get(list_workers))
        .route("/api/workers/{id}/health", post(worker_health_check))
        .route("/api/workers/{id}/cleanup", post(worker_cleanup))
        .route("/api/workers/{id}/priority", post(worker_set_priority))
        .route("/media/{id}", get(serve_media))
        .layer(middleware::from_fn_with_state(
            app_state.clone(),
            auth_middleware,
        ))
        .layer(DefaultBodyLimit::max(MAX_MAGNET_BYTES))
        .with_state(app_state)
        .into_make_service_with_connect_info::<SocketAddr>();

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

async fn serve_piece_worker() -> impl IntoResponse {
    Response::builder()
        .header("content-type", "application/javascript")
        .body(axum::body::Body::from(PIECE_WORKER_JS))
        .unwrap()
}

async fn serve_shadowpeer_js() -> impl IntoResponse {
    Response::builder()
        .header("content-type", "application/javascript")
        .body(axum::body::Body::from(SHADOWPEER_JS))
        .unwrap()
}

async fn serve_shadowpeer_wasm() -> impl IntoResponse {
    Response::builder()
        .header("content-type", "application/wasm")
        .body(axum::body::Body::from(SHADOWPEER_WASM))
        .unwrap()
}

#[derive(Serialize)]
struct HealthResponse {
    ok: bool,
    transport: &'static str,
    coordinator: &'static str,
    egress: EgressStatus,
    workers: SchedulerSnapshot,
    rate_limit: RateLimitMetrics,
}

async fn health(State(app_state): State<AppState>) -> Json<HealthResponse> {
    let egress = app_state.manager.egress_status();
    let workers = app_state.manager.worker_status();
    let rate_limit = app_state.rate_limiter.metrics();
    let ok = egress.checks.iter().all(|check| check.ok);

    Json(HealthResponse {
        ok,
        transport: "tor-socks",
        coordinator: "in-memory",
        egress,
        workers,
        rate_limit,
    })
}

#[derive(Clone)]
struct AppState {
    manager: JobManager,
    auth_secret: Option<String>,
    auth_token_ttl: std::time::Duration,
    rate_limiter: RateLimiter,
}

async fn auth_middleware(
    State(app_state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<AxumResponse, ApiError> {
    let path = req.uri().path();
    if path == "/health"
        || path == "/"
        || path == "/api/auth"
        || path == "/piece-worker.js"
        || path == "/pkg/shadowpeer.js"
        || path == "/pkg/shadowpeer_bg.wasm"
    {
        return Ok(next.run(req).await);
    }

    if let Some(ref secret) = app_state.auth_secret {
        let auth_header = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("");

        let token = if auth_header.starts_with("Bearer ") {
            &auth_header["Bearer ".len()..]
        } else {
            let query = req.uri().query().unwrap_or("");
            let mut found_token = None;
            for pair in query.split('&') {
                let mut parts = pair.splitn(2, '=');
                if let (Some(k), Some(v)) = (parts.next(), parts.next()) {
                    if k == "token" {
                        found_token = Some(v);
                        break;
                    }
                }
            }
            match found_token {
                Some(tok) => tok,
                None => {
                    return Err(ApiError::new(
                        StatusCode::UNAUTHORIZED,
                        "missing or malformed bearer token".to_string(),
                    ));
                }
            }
        };

        if verify_token(secret, token).is_err() {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid or expired token".to_string(),
            ));
        }
    }
    Ok(next.run(req).await)
}

#[derive(Deserialize)]
struct AuthRequest {
    secret: String,
}

#[derive(Serialize)]
struct AuthResponse {
    token: String,
}

async fn mint_auth_token(
    State(app_state): State<AppState>,
    Json(payload): Json<AuthRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    if let Some(ref secret) = app_state.auth_secret {
        if super::auth::constant_time_eq(payload.secret.as_bytes(), secret.as_bytes()) {
            let token = mint_token(secret, app_state.auth_token_ttl);
            return Ok(Json(AuthResponse { token }));
        }
    }
    Err(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "invalid secret".to_string(),
    ))
}

async fn list_jobs(State(app_state): State<AppState>) -> Json<Vec<JobSnapshot>> {
    Json(app_state.manager.snapshots())
}

async fn create_job(
    State(app_state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Result<(StatusCode, Json<JobSnapshot>), ApiError> {
    if let Err(retry_after) = app_state.rate_limiter.check(addr.ip()) {
        let mut err = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit exceeded".to_string(),
        );
        err.headers
            .push((RETRY_AFTER, retry_after.as_secs().to_string()));
        return Err(err);
    }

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

    app_state
        .manager
        .start_job(source.trim())
        .map(|snapshot| (StatusCode::CREATED, Json(snapshot)))
        .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error))
}

async fn get_job(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<JobSnapshot>, ApiError> {
    app_state
        .manager
        .snapshot(&id)
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn cancel_job(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<JobSnapshot>, ApiError> {
    app_state
        .manager
        .cancel_job(&id)
        .map(Json)
        .map_err(ApiError::from_job_error)
}

async fn get_job_metadata(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    app_state
        .manager
        .metadata(&id)
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn get_job_pieces(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    app_state
        .manager
        .piece_availability(&id)
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterBrowserPeerRequest {
    peer_id: String,
}

async fn register_browser_peer(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<RegisterBrowserPeerRequest>,
) -> Result<(StatusCode, Json<BrowserPeerRegistration>), ApiError> {
    let registration = app_state
        .manager
        .register_browser_peer(&id, &payload.peer_id)
        .map_err(ApiError::from_job_error)?;
    let status = if registration.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(registration)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HavePiecesRequest {
    peer_id: String,
    pieces: Vec<u32>,
}

async fn report_pieces_have(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<HavePiecesRequest>,
) -> Result<Json<PieceAvailability>, ApiError> {
    app_state
        .manager
        .record_browser_have(&id, &payload.peer_id, &payload.pieces)
        .map(Json)
        .map_err(ApiError::from_job_error)
}

struct SseStream {
    job_id: String,
    peer_id: String,
    manager: JobManager,
    rx: tokio::sync::mpsc::Receiver<SwarmEvent>,
}

impl Stream for SseStream {
    type Item = Result<SseEvent, std::convert::Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        match this.rx.poll_recv(cx) {
            Poll::Ready(Some(event)) => {
                let serialized = serde_json::to_string(&event).unwrap_or_default();
                let event_type = match event {
                    SwarmEvent::StateChanged { .. } => "state-changed",
                    SwarmEvent::PeerUpdate { .. } => "peer-update",
                    SwarmEvent::PeerLeft { .. } => "peer-left",
                    SwarmEvent::Signal { .. } => "signal",
                };
                let sse_event = SseEvent::default().event(event_type).data(serialized);
                Poll::Ready(Some(Ok(sse_event)))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for SseStream {
    fn drop(&mut self) {
        self.manager.remove_sse_client(&self.job_id, &self.peer_id);
    }
}

#[derive(Deserialize)]
struct SseParams {
    #[serde(alias = "peerId")]
    peer_id: String,
}

async fn subscribe_job_events(
    State(app_state): State<AppState>,
    Path(job_id): Path<String>,
    axum::extract::Query(params): axum::extract::Query<SseParams>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, std::convert::Infallible>>>, ApiError> {
    let (tx, rx) = tokio::sync::mpsc::channel(100);

    let initial_peers = app_state
        .manager
        .add_sse_client(&job_id, &params.peer_id, tx.clone())
        .ok_or_else(ApiError::not_found)?;

    for peer_evt in initial_peers {
        let _ = tx.try_send(peer_evt);
    }

    let stream = SseStream {
        job_id,
        peer_id: params.peer_id,
        manager: app_state.manager.clone(),
        rx,
    };

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SignalRequest {
    sender: String,
    target: String,
    signal: serde_json::Value,
}

async fn post_job_signal(
    State(app_state): State<AppState>,
    Path(job_id): Path<String>,
    Json(payload): Json<SignalRequest>,
) -> Result<StatusCode, ApiError> {
    if app_state.manager.snapshot(&job_id).is_none() {
        return Err(ApiError::not_found());
    }

    app_state.manager.broadcast_event(
        &job_id,
        SwarmEvent::Signal {
            sender: payload.sender,
            target: payload.target,
            signal: payload.signal,
        },
    );

    Ok(StatusCode::NO_CONTENT)
}

async fn list_workers(State(app_state): State<AppState>) -> Json<SchedulerSnapshot> {
    Json(app_state.manager.worker_status())
}

async fn worker_health_check(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SchedulerSnapshot>, ApiError> {
    app_state
        .manager
        .worker_health_check(&id)
        .map(Json)
        .map_err(ApiError::from_job_error)
}

async fn worker_cleanup(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SchedulerSnapshot>, ApiError> {
    app_state
        .manager
        .worker_cleanup(&id)
        .map(Json)
        .map_err(ApiError::from_job_error)
}

#[derive(Deserialize)]
struct WorkerPriorityRequest {
    priority: i32,
}

async fn worker_set_priority(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<WorkerPriorityRequest>,
) -> Result<Json<SchedulerSnapshot>, ApiError> {
    app_state
        .manager
        .worker_set_priority(&id, payload.priority)
        .map(Json)
        .map_err(ApiError::from_job_error)
}

async fn serve_media(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response<axum::body::Body>, ApiError> {
    let snapshot = app_state
        .manager
        .snapshot(&id)
        .ok_or_else(ApiError::not_found)?;
    if !snapshot.is_ready() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "media is not ready".to_string(),
        ));
    }

    let path = app_state
        .manager
        .media_path(&id)
        .ok_or_else(ApiError::not_found)?;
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
    headers: Vec<(axum::http::header::HeaderName, String)>,
}

impl ApiError {
    fn new(status: StatusCode, error: String) -> Self {
        Self {
            status,
            error,
            headers: vec![],
        }
    }

    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not found".to_string())
    }

    fn from_job_error(error: JobManagerError) -> Self {
        match error {
            JobManagerError::NotFound => Self::not_found(),
            JobManagerError::InvalidInput(message) => Self::new(StatusCode::BAD_REQUEST, message),
            JobManagerError::Conflict(message) => Self::new(StatusCode::CONFLICT, message),
        }
    }
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        let mut res = (self.status, Json(ErrorResponse { error: self.error })).into_response();
        for (name, val) in self.headers {
            if let Ok(value) = axum::http::HeaderValue::from_str(&val) {
                res.headers_mut().insert(name, value);
            }
        }
        res
    }
}
