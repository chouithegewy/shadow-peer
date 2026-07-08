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
use std::net::{SocketAddr, TcpStream};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::runtime::Builder as TokioRuntimeBuilder;

use super::auth::{mint_token, verify_token};
use super::cache::create_private_dir;
use super::client_ip::client_ip;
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
    create_private_dir(&config.cache_dir).map_err(|error| {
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
    // Auth minting gets its own bucket so brute-force throttling on /api/auth
    // never consumes a client's job-creation budget (and vice versa).
    let auth_rate_limiter = RateLimiter::new(
        config.rate_limit_per_minute,
        std::time::Duration::from_secs(60),
    );

    let app_state = AppState {
        manager: manager.clone(),
        auth_secret: config.auth_token.clone(),
        auth_token_ttl: config.auth_token_ttl,
        rate_limiter: rate_limiter.clone(),
        auth_rate_limiter: auth_rate_limiter.clone(),
        turn_health_addr: config.turn_health_addr,
        require_turn: config.require_turn,
        turn_secret: config.turn_secret.clone(),
        turn_uris: config.turn_uris.clone(),
        trust_forwarded_for: config.trust_forwarded_for,
    };

    let manager_clone = manager.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            manager_clone.reap_expired();
        }
    });

    let rate_limiter_clone = rate_limiter.clone();
    let auth_rate_limiter_clone = auth_rate_limiter.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            rate_limiter_clone.cleanup();
            auth_rate_limiter_clone.cleanup();
        }
    });

    let app = Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/metrics", get(metrics))
        .route("/piece-worker.js", get(serve_piece_worker))
        .route("/pkg/shadowpeer.js", get(serve_shadowpeer_js))
        .route("/pkg/shadowpeer_bg.wasm", get(serve_shadowpeer_wasm))
        .route("/api/auth", post(mint_auth_token))
        .route("/api/whoami", get(whoami))
        .route("/api/jobs", get(list_jobs).post(create_job))
        .route("/api/jobs/{id}", get(get_job).delete(cancel_job))
        .route("/api/jobs/{id}/metadata", get(get_job_metadata))
        .route("/api/jobs/{id}/pieces", get(get_job_pieces))
        .route("/api/jobs/{id}/browser-peers", post(register_browser_peer))
        .route("/api/jobs/{id}/pieces/have", post(report_pieces_have))
        .route("/api/jobs/{id}/events", get(subscribe_job_events))
        .route("/api/jobs/{id}/signal", post(post_job_signal))
        .route("/api/jobs/{id}/turn", get(get_turn_credentials))
        .route("/api/workers", get(list_workers))
        .route("/api/workers/{id}/health", post(worker_health_check))
        .route("/api/workers/{id}/cleanup", post(worker_cleanup))
        .route("/api/workers/{id}/priority", post(worker_set_priority))
        .route("/media/{id}", get(serve_media))
        .route("/media/{id}/stream", get(stream_media))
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
    transport: String,
    coordinator: &'static str,
    egress: EgressStatus,
    turn: TurnStatus,
    workers: SchedulerSnapshot,
    rate_limit: RateLimitMetrics,
}

async fn health(State(app_state): State<AppState>) -> Json<HealthResponse> {
    let egress = app_state.manager.egress_status();
    let turn = turn_status(app_state.turn_health_addr, app_state.require_turn);
    let workers = app_state.manager.worker_status();
    let rate_limit = app_state.rate_limiter.metrics();
    let ok = egress.checks.iter().all(|check| check.ok) && turn.checks.iter().all(|check| check.ok);

    Json(HealthResponse {
        ok,
        transport: egress.profile.clone(),
        coordinator: "in-memory",
        egress,
        turn,
        workers,
        rate_limit,
    })
}

async fn metrics(State(app_state): State<AppState>) -> impl IntoResponse {
    let egress = app_state.manager.egress_status();
    let turn = turn_status(app_state.turn_health_addr, app_state.require_turn);
    let workers = app_state.manager.worker_status();
    let rate_limit = app_state.rate_limiter.metrics();
    let body = render_metrics(&egress, &turn, &workers, &rate_limit);

    Response::builder()
        .header("content-type", "text/plain; version=0.0.4")
        .body(axum::body::Body::from(body))
        .unwrap()
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnStatus {
    required: bool,
    configured: bool,
    checks: Vec<TurnCheckStatus>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnCheckStatus {
    name: String,
    ok: bool,
    detail: String,
}

fn turn_status(turn_health_addr: Option<SocketAddr>, required: bool) -> TurnStatus {
    let mut checks = Vec::new();
    match turn_health_addr {
        Some(addr) => {
            let reachable = TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok();
            checks.push(TurnCheckStatus {
                name: "tcp_reachable".to_string(),
                ok: reachable,
                detail: addr.to_string(),
            });
        }
        None => {
            checks.push(TurnCheckStatus {
                name: "configured".to_string(),
                ok: !required,
                detail: if required {
                    "BRIDGE_TURN_HEALTH_ADDR is required".to_string()
                } else {
                    "not configured".to_string()
                },
            });
        }
    }

    TurnStatus {
        required,
        configured: turn_health_addr.is_some(),
        checks,
    }
}

fn render_metrics(
    egress: &EgressStatus,
    turn: &TurnStatus,
    workers: &SchedulerSnapshot,
    rate_limit: &RateLimitMetrics,
) -> String {
    let health_ok =
        egress.checks.iter().all(|check| check.ok) && turn.checks.iter().all(|check| check.ok);
    let mut out = String::new();
    out.push_str("# TYPE shadowpeer_health_ok gauge\n");
    out.push_str(&format!(
        "shadowpeer_health_ok {}\n",
        bool_metric(health_ok)
    ));
    out.push_str("# TYPE shadowpeer_workers gauge\n");
    out.push_str(&format!(
        "shadowpeer_workers{{state=\"max\"}} {}\n",
        workers.max_workers
    ));
    out.push_str(&format!(
        "shadowpeer_workers{{state=\"active\"}} {}\n",
        workers.active_workers
    ));
    out.push_str(&format!(
        "shadowpeer_workers{{state=\"available\"}} {}\n",
        workers.available_workers
    ));
    out.push_str("# TYPE shadowpeer_rate_limit_total counter\n");
    out.push_str(&format!(
        "shadowpeer_rate_limit_total{{result=\"allowed\"}} {}\n",
        rate_limit.allowed_total
    ));
    out.push_str(&format!(
        "shadowpeer_rate_limit_total{{result=\"rejected\"}} {}\n",
        rate_limit.rejected_total
    ));
    out.push_str("# TYPE shadowpeer_rate_limit_active gauge\n");
    out.push_str(&format!(
        "shadowpeer_rate_limit_active{{kind=\"clients\"}} {}\n",
        rate_limit.tracked_clients
    ));
    out.push_str(&format!(
        "shadowpeer_rate_limit_active{{kind=\"requests\"}} {}\n",
        rate_limit.active_requests
    ));
    out.push_str("# TYPE shadowpeer_egress_check_ok gauge\n");
    for check in &egress.checks {
        out.push_str(&format!(
            "shadowpeer_egress_check_ok{{check=\"{}\"}} {}\n",
            metric_label(&check.name),
            bool_metric(check.ok)
        ));
    }
    out.push_str("# TYPE shadowpeer_turn_check_ok gauge\n");
    for check in &turn.checks {
        out.push_str(&format!(
            "shadowpeer_turn_check_ok{{check=\"{}\"}} {}\n",
            metric_label(&check.name),
            bool_metric(check.ok)
        ));
    }
    out
}

fn bool_metric(value: bool) -> u8 {
    if value { 1 } else { 0 }
}

fn metric_label(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[derive(Clone)]
struct AppState {
    manager: JobManager,
    auth_secret: Option<String>,
    auth_token_ttl: std::time::Duration,
    rate_limiter: RateLimiter,
    auth_rate_limiter: RateLimiter,
    turn_health_addr: Option<SocketAddr>,
    require_turn: bool,
    turn_secret: Option<String>,
    turn_uris: Vec<String>,
    trust_forwarded_for: bool,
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WhoamiResponse {
    client_ip: String,
    via: String,
}

async fn whoami(
    State(app_state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Json<WhoamiResponse> {
    let (ip, source) = client_ip(&headers, addr, app_state.trust_forwarded_for);
    Json(WhoamiResponse {
        client_ip: ip.to_string(),
        via: source.as_str().to_string(),
    })
}

async fn mint_auth_token(
    State(app_state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(payload): Json<AuthRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    let (client, _source) = client_ip(&headers, addr, app_state.trust_forwarded_for);
    if let Err(retry_after) = app_state.auth_rate_limiter.check(client) {
        let mut err = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit exceeded".to_string(),
        );
        err.headers
            .push((RETRY_AFTER, retry_after.as_secs().to_string()));
        return Err(err);
    }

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
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<JobSnapshot>), ApiError> {
    let (client, _source) = client_ip(&headers, addr, app_state.trust_forwarded_for);
    if let Err(retry_after) = app_state.rate_limiter.check(client) {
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnCredentialsResponse {
    uris: Vec<String>,
    username: String,
    password: String,
    expires_at: u64,
}

#[derive(Deserialize)]
struct TurnCredentialsParams {
    #[serde(alias = "peerId")]
    peer_id: String,
}

async fn get_turn_credentials(
    State(app_state): State<AppState>,
    Path(job_id): Path<String>,
    axum::extract::Query(params): axum::extract::Query<TurnCredentialsParams>,
) -> Result<Json<TurnCredentialsResponse>, ApiError> {
    match app_state
        .manager
        .browser_peer_registered(&job_id, &params.peer_id)
    {
        Ok(true) => {}
        Ok(false) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "browser peer must register before requesting TURN credentials".to_string(),
            ));
        }
        Err(error) => return Err(ApiError::from_job_error(error)),
    }

    let secret = app_state.turn_secret.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "TURN secret not configured".to_string(),
        )
    })?;

    if app_state.turn_uris.is_empty() {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "TURN URIs not configured".to_string(),
        ));
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let ttl = 600;

    let cred = crate::overlay::turn::mint(secret.as_bytes(), &params.peer_id, now, ttl);

    Ok(Json(TurnCredentialsResponse {
        uris: app_state.turn_uris.clone(),
        username: cred.username,
        password: cred.password,
        expires_at: cred.expires_at,
    }))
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

async fn stream_media(
    State(_app_state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response<axum::body::Body>, ApiError> {
    let active_session = {
        let sessions = crate::bridge::torrent::get_sessions().lock().map_err(|_| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to lock active sessions map".to_string(),
            )
        })?;

        sessions
            .get(&id)
            .map(|s| (s.torrent.clone(), s.video_file_id))
    };

    let (torrent, video_file_id) = match active_session {
        Some(val) => val,
        None => {
            let uri = format!("/media/{}", id);
            return Ok(Response::builder()
                .status(StatusCode::SEE_OTHER)
                .header("Location", uri)
                .body(axum::body::Body::empty())
                .unwrap());
        }
    };

    let mut stream = torrent.stream(video_file_id).map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to stream file from rqbit: {error}"),
        )
    })?;

    use axum::http::HeaderValue;
    use std::io::SeekFrom;
    use tokio::io::AsyncSeekExt;

    let mut status = StatusCode::OK;
    let mut output_headers = HeaderMap::new();
    output_headers.insert("Accept-Ranges", HeaderValue::from_static("bytes"));
    output_headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("video/mp4"),
    );

    let range_header = headers.get(RANGE);
    if let Some(range) = range_header {
        let offset: Option<u64> = range
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix("bytes="))
            .and_then(|s| s.split('-').next().and_then(|p| p.parse().ok()));

        if let Some(offset) = offset {
            if offset >= stream.len() {
                let mut err = ApiError::new(
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    "requested range is not satisfiable".to_string(),
                );
                err.headers.push((
                    axum::http::header::CONTENT_RANGE,
                    format!("bytes */{}", stream.len()),
                ));
                return Err(err);
            }

            status = StatusCode::PARTIAL_CONTENT;
            stream
                .seek(SeekFrom::Start(offset))
                .await
                .map_err(|error| {
                    ApiError::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("failed to seek stream: {error}"),
                    )
                })?;

            let content_len = stream.len().saturating_sub(stream.position());
            output_headers.insert(
                axum::http::header::CONTENT_LENGTH,
                HeaderValue::from_str(&content_len.to_string()).unwrap(),
            );
            output_headers.insert(
                axum::http::header::CONTENT_RANGE,
                HeaderValue::from_str(&format!(
                    "bytes {}-{}/{}",
                    stream.position(),
                    stream.len().saturating_sub(1),
                    stream.len()
                ))
                .unwrap(),
            );
        }
    } else {
        output_headers.insert(
            axum::http::header::CONTENT_LENGTH,
            HeaderValue::from_str(&stream.len().to_string()).unwrap(),
        );
    }

    let s = tokio_util::io::ReaderStream::with_capacity(stream, 65536);
    let mut res = Response::builder()
        .status(status)
        .body(axum::body::Body::from_stream(s))
        .unwrap();

    *res.headers_mut() = output_headers;
    Ok(res)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_include_workers_rate_limit_egress_and_turn() {
        let egress = EgressStatus {
            profile: "tor-socks".to_string(),
            fail_closed: true,
            checks: vec![super::super::egress::EgressCheckStatus {
                name: "profile".to_string(),
                ok: true,
                detail: "tor-socks".to_string(),
            }],
        };
        let turn = TurnStatus {
            required: true,
            configured: true,
            checks: vec![TurnCheckStatus {
                name: "tcp_reachable".to_string(),
                ok: false,
                detail: "127.0.0.1:3478".to_string(),
            }],
        };
        let workers = SchedulerSnapshot {
            max_workers: 4,
            active_workers: 1,
            available_workers: 3,
            workers: Vec::new(),
        };
        let rate_limit = RateLimitMetrics {
            max_requests: 10,
            window_secs: 60,
            tracked_clients: 2,
            active_requests: 3,
            allowed_total: 5,
            rejected_total: 1,
        };

        let metrics = render_metrics(&egress, &turn, &workers, &rate_limit);

        assert!(metrics.contains("shadowpeer_workers{state=\"max\"} 4"));
        assert!(metrics.contains("shadowpeer_rate_limit_total{result=\"rejected\"} 1"));
        assert!(metrics.contains("shadowpeer_egress_check_ok{check=\"profile\"} 1"));
        assert!(metrics.contains("shadowpeer_turn_check_ok{check=\"tcp_reachable\"} 0"));
        assert!(metrics.contains("shadowpeer_health_ok 0"));
    }

    #[test]
    fn whoami_prefers_trusted_forwarded_for() {
        use axum::http::HeaderMap;
        use super::super::client_ip::{client_ip, ClientIpSource};

        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.7".parse().unwrap());
        let socket = "127.0.0.1:9".parse().unwrap();

        let (ip, source) = client_ip(&headers, socket, true);
        assert_eq!(ip.to_string(), "203.0.113.7");
        assert_eq!(source.as_str(), "x-forwarded-for");

        let (ip, source) = client_ip(&headers, socket, false);
        assert_eq!(ip.to_string(), "127.0.0.1");
        assert_eq!(source.as_str(), "socket");
    }
}
