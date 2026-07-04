use std::collections::HashMap;
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use librqbit::{AddTorrent, AddTorrentOptions, Session, SessionOptions};
use tokio::runtime::Builder as TokioRuntimeBuilder;
use tokio::time;

static JOB_COUNTER: AtomicU64 = AtomicU64::new(0);

const INDEX_HTML: &str = include_str!("../../index.html");
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "m4v", "mov", "mkv", "ogv"];
const VIDEO_ONLY_REGEX: &str = r"(?i)\.(mp4|webm|m4v|mov|mkv|ogv)$";

#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub bind: SocketAddr,
    pub cache_dir: PathBuf,
    pub socks_addr: SocketAddr,
    pub arti_bin: String,
    pub job_timeout: Duration,
    pub allow_remote_bind: bool,
    pub skip_arti_start: bool,
}

impl BridgeConfig {
    pub fn from_env() -> Result<Self, String> {
        let bind = env_socket("BRIDGE_BIND", "127.0.0.1:8787")?;
        let socks_addr = env_socket("ARTI_SOCKS_ADDR", "127.0.0.1:9050")?;
        let cache_dir = env::var_os("BRIDGE_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target/bridge-cache"));

        Ok(Self {
            bind,
            cache_dir,
            socks_addr,
            arti_bin: env::var("ARTI_BIN").unwrap_or_else(|_| "arti".to_string()),
            job_timeout: Duration::from_secs(env_u64("BRIDGE_JOB_TIMEOUT_SECS", 60 * 60)?),
            allow_remote_bind: env_flag("BRIDGE_ALLOW_REMOTE"),
            skip_arti_start: env_flag("BRIDGE_SKIP_ARTI_START"),
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.bind.ip().is_loopback() && !self.allow_remote_bind {
            return Err(format!(
                "refusing to bind {0}; use BRIDGE_BIND=127.0.0.1:PORT or set BRIDGE_ALLOW_REMOTE=1 intentionally",
                self.bind
            ));
        }

        if !self.socks_addr.ip().is_loopback() {
            return Err(format!(
                "refusing non-loopback Tor SOCKS address {}; use a local Arti listener",
                self.socks_addr
            ));
        }

        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SanitizedMagnet {
    pub magnet: String,
    pub dropped_udp_trackers: usize,
    pub tor_compatible_sources: usize,
}

pub fn sanitize_magnet_for_tor(input: &str) -> Result<SanitizedMagnet, String> {
    let input = input.trim();
    let query = input
        .strip_prefix("magnet:?")
        .ok_or_else(|| "only magnet:? links are accepted by this bridge".to_string())?;

    let mut kept = Vec::new();
    let mut dropped_udp_trackers = 0usize;
    let mut tor_compatible_sources = 0usize;

    for part in query.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        let key_decoded = percent_decode_lossy(key).to_ascii_lowercase();
        let value_decoded = percent_decode_lossy(value).to_ascii_lowercase();

        if key_decoded == "tr" && value_decoded.starts_with("udp:") {
            dropped_udp_trackers += 1;
            continue;
        }

        if is_tor_compatible_source(&key_decoded, &value_decoded) {
            tor_compatible_sources += 1;
        }

        kept.push(part.to_string());
    }

    if kept.is_empty() {
        return Err("magnet link became empty after Tor sanitization".to_string());
    }

    if tor_compatible_sources == 0 {
        return Err(
            "magnet has no Tor-compatible discovery source after stripping UDP trackers; add an http(s) tracker, x.pe peer, or xs/as/ws web seed"
                .to_string(),
        );
    }

    Ok(SanitizedMagnet {
        magnet: format!("magnet:?{}", kept.join("&")),
        dropped_udp_trackers,
        tor_compatible_sources,
    })
}

fn is_tor_compatible_source(key: &str, value: &str) -> bool {
    match key {
        "tr" => value.starts_with("http://") || value.starts_with("https://"),
        "xs" | "as" | "ws" => value.starts_with("http://") || value.starts_with("https://"),
        "x.pe" => true,
        _ => false,
    }
}

pub fn command_available(command: &str) -> bool {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return is_executable_file(path);
    }

    let Some(paths) = env::var_os("PATH") else {
        return false;
    };

    env::split_paths(&paths).any(|dir| is_executable_file(&dir.join(command)))
}

pub fn ensure_arti_proxy(config: &BridgeConfig) -> Result<Option<Child>, String> {
    if can_connect(config.socks_addr) {
        return Ok(None);
    }

    if config.skip_arti_start {
        return Err(format!(
            "Tor SOCKS listener is not reachable at {} and BRIDGE_SKIP_ARTI_START=1 is set",
            config.socks_addr
        ));
    }

    if !command_available(&config.arti_bin) {
        return Err(format!(
            "Tor SOCKS listener is not reachable at {} and {} was not found on PATH",
            config.socks_addr, config.arti_bin
        ));
    }

    let arti_home = config.cache_dir.join("arti-home");
    fs::create_dir_all(&arti_home).map_err(|error| {
        format!(
            "failed to create Arti runtime directory {}: {error}",
            arti_home.display()
        )
    })?;

    let mut child = Command::new(&config.arti_bin)
        .arg("proxy")
        .arg("--disable-fs-permission-checks")
        .arg("-o")
        .arg(format!("proxy.socks_listen=\"{}\"", config.socks_addr))
        .env("HOME", &arti_home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| format!("failed to start {}: {error}", config.arti_bin))?;

    for _ in 0..60 {
        if can_connect(config.socks_addr) {
            return Ok(Some(child));
        }
        thread::sleep(Duration::from_millis(500));
    }

    let _ = child.kill();
    Err(format!(
        "{} started but did not open SOCKS listener {} within 30 seconds",
        config.arti_bin, config.socks_addr
    ))
}

pub fn run_http_server(config: BridgeConfig) -> Result<(), String> {
    fs::create_dir_all(&config.cache_dir).map_err(|error| {
        format!(
            "failed to create cache dir {}: {error}",
            config.cache_dir.display()
        )
    })?;

    let listener = TcpListener::bind(config.bind)
        .map_err(|error| format!("failed to bind {}: {error}", config.bind))?;
    let manager = JobManager::new(config.clone());

    println!("bridge listening on http://{}", config.bind);
    println!("cache dir: {}", config.cache_dir.display());

    for stream in listener.incoming() {
        let manager = manager.clone();
        match stream {
            Ok(stream) => {
                thread::spawn(move || {
                    if let Err(error) = handle_connection(stream, manager) {
                        eprintln!("request failed: {error}");
                    }
                });
            }
            Err(error) => eprintln!("accept failed: {error}"),
        }
    }

    Ok(())
}

#[derive(Clone)]
struct JobManager {
    config: BridgeConfig,
    jobs: Arc<Mutex<HashMap<String, Job>>>,
}

impl JobManager {
    fn new(config: BridgeConfig) -> Self {
        Self {
            config,
            jobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn start_job(&self, source: &str) -> Result<JobSnapshot, String> {
        let sanitized = sanitize_magnet_for_tor(source)?;
        let id = new_job_id();
        let dir = self.config.cache_dir.join(&id);
        fs::create_dir_all(&dir).map_err(|error| {
            format!("failed to create job cache dir {}: {error}", dir.display())
        })?;
        fs::write(dir.join("source.magnet"), &sanitized.magnet)
            .map_err(|error| format!("failed to write sanitized magnet: {error}"))?;

        let mut job = Job {
            id: id.clone(),
            state: JobState::Queued,
            dropped_udp_trackers: sanitized.dropped_udp_trackers,
            video_path: None,
            error: None,
            log: Vec::new(),
        };
        job.log(format!(
            "queued; dropped {} udp tracker(s)",
            sanitized.dropped_udp_trackers
        ));

        {
            let mut jobs = self.jobs.lock().expect("job mutex poisoned");
            jobs.insert(id.clone(), job);
        }

        let manager = self.clone();
        let source = sanitized.magnet;
        thread::spawn(move || run_torrent_job(manager, id, dir, source));

        self.snapshot_latest()
            .ok_or_else(|| "job was not recorded".to_string())
    }

    fn snapshot_latest(&self) -> Option<JobSnapshot> {
        let jobs = self.jobs.lock().expect("job mutex poisoned");
        jobs.values()
            .max_by_key(|job| job.id.as_str())
            .map(Job::snapshot)
    }

    fn snapshot(&self, id: &str) -> Option<JobSnapshot> {
        let jobs = self.jobs.lock().expect("job mutex poisoned");
        jobs.get(id).map(Job::snapshot)
    }

    fn snapshots(&self) -> Vec<JobSnapshot> {
        let jobs = self.jobs.lock().expect("job mutex poisoned");
        let mut snapshots = jobs.values().map(Job::snapshot).collect::<Vec<_>>();
        snapshots.sort_by(|left, right| left.id.cmp(&right.id));
        snapshots
    }

    fn update<F>(&self, id: &str, update: F)
    where
        F: FnOnce(&mut Job),
    {
        let mut jobs = self.jobs.lock().expect("job mutex poisoned");
        if let Some(job) = jobs.get_mut(id) {
            update(job);
        }
    }
}

#[derive(Clone, Debug)]
struct Job {
    id: String,
    state: JobState,
    dropped_udp_trackers: usize,
    video_path: Option<PathBuf>,
    error: Option<String>,
    log: Vec<String>,
}

impl Job {
    fn log(&mut self, message: impl Into<String>) {
        self.log.push(message.into());
        if self.log.len() > 40 {
            self.log.remove(0);
        }
    }

    fn snapshot(&self) -> JobSnapshot {
        JobSnapshot {
            id: self.id.clone(),
            state: self.state.as_str().to_string(),
            dropped_udp_trackers: self.dropped_udp_trackers,
            media_path: self
                .video_path
                .as_ref()
                .map(|_| format!("/media/{}", self.id)),
            error: self.error.clone(),
            log: self.log.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum JobState {
    Queued,
    Downloading,
    Ready,
    Failed,
}

impl JobState {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug)]
struct JobSnapshot {
    id: String,
    state: String,
    dropped_udp_trackers: usize,
    media_path: Option<String>,
    error: Option<String>,
    log: Vec<String>,
}

impl JobSnapshot {
    fn to_json(&self) -> String {
        let media_path = self
            .media_path
            .as_ref()
            .map(|path| format!("\"{}\"", json_escape(path)))
            .unwrap_or_else(|| "null".to_string());
        let error = self
            .error
            .as_ref()
            .map(|error| format!("\"{}\"", json_escape(error)))
            .unwrap_or_else(|| "null".to_string());
        let log = self
            .log
            .iter()
            .map(|line| format!("\"{}\"", json_escape(line)))
            .collect::<Vec<_>>()
            .join(",");

        format!(
            "{{\"id\":\"{}\",\"state\":\"{}\",\"droppedUdpTrackers\":{},\"mediaPath\":{},\"error\":{},\"log\":[{}]}}",
            json_escape(&self.id),
            json_escape(&self.state),
            self.dropped_udp_trackers,
            media_path,
            error,
            log
        )
    }
}

fn run_torrent_job(manager: JobManager, id: String, dir: PathBuf, source: String) {
    manager.update(&id, |job| {
        job.state = JobState::Downloading;
        job.log("starting rqbit through Arti SOCKS");
    });

    match download_with_rqbit(
        &source,
        &dir,
        manager.config.socks_addr,
        manager.config.job_timeout,
    ) {
        Ok(()) => {
            let video = find_video_file(&dir);
            manager.update(&id, |job| match video {
                Some(path) => {
                    job.video_path = Some(path);
                    job.state = JobState::Ready;
                    job.log("download complete; media ready");
                }
                None => {
                    job.state = JobState::Failed;
                    job.error =
                        Some("download completed but no playable video file was found".to_string());
                    job.log("no video file found");
                }
            });
        }
        Err(error) => {
            manager.update(&id, |job| {
                job.state = JobState::Failed;
                job.error = Some(error);
                job.log("rqbit job failed");
            });
        }
    }
}

fn download_with_rqbit(
    source: &str,
    dir: &Path,
    socks_addr: SocketAddr,
    timeout: Duration,
) -> Result<(), String> {
    let runtime = TokioRuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("failed to create tokio runtime: {error}"))?;
    let source = source.to_string();
    let output_dir = dir.to_path_buf();
    let proxy_url = format!("socks5h://{socks_addr}");

    runtime.block_on(async move {
        let session_options = SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            listen_port_range: None,
            enable_upnp_port_forwarding: false,
            socks_proxy_url: Some(proxy_url),
            ..Default::default()
        };

        let session = Session::new_with_opts(output_dir.clone(), session_options)
            .await
            .map_err(|error| format!("failed to create rqbit session: {error:#}"))?;

        let torrent_options = AddTorrentOptions {
            only_files_regex: Some(VIDEO_ONLY_REGEX.to_string()),
            overwrite: true,
            output_folder: Some(output_dir.display().to_string()),
            ..Default::default()
        };

        let response = session
            .add_torrent(AddTorrent::from_url(&source), Some(torrent_options))
            .await
            .map_err(|error| format!("failed to add torrent: {error:#}"))?;

        let torrent = response
            .into_handle()
            .ok_or_else(|| "rqbit did not return a managed torrent handle".to_string())?;

        time::timeout(timeout, async {
            torrent
                .wait_until_initialized()
                .await
                .map_err(|error| format!("torrent did not initialize: {error:#}"))?;
            torrent
                .wait_until_completed()
                .await
                .map_err(|error| format!("torrent did not complete: {error:#}"))
        })
        .await
        .map_err(|_| {
            format!(
                "torrent did not complete within {} seconds",
                timeout.as_secs()
            )
        })??;

        session.stop().await;
        Ok(())
    })
}

fn handle_connection(mut stream: TcpStream, manager: JobManager) -> io::Result<()> {
    let request = HttpRequest::read_from(&mut stream)?;
    let response = route_request(request, manager);
    response.write_to(&mut stream)
}

fn route_request(request: HttpRequest, manager: JobManager) -> HttpResponse {
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") => {
            HttpResponse::ok("text/html; charset=utf-8", INDEX_HTML.as_bytes().to_vec())
        }
        ("GET", "/health") => HttpResponse::ok(
            "application/json",
            b"{\"ok\":true,\"transport\":\"tor-socks\"}".to_vec(),
        ),
        ("GET", "/api/jobs") => {
            let json = format!(
                "[{}]",
                manager
                    .snapshots()
                    .iter()
                    .map(JobSnapshot::to_json)
                    .collect::<Vec<_>>()
                    .join(",")
            );
            HttpResponse::ok("application/json", json.into_bytes())
        }
        ("POST", "/api/jobs") => {
            let body = String::from_utf8_lossy(&request.body);
            match manager.start_job(body.trim()) {
                Ok(snapshot) => {
                    HttpResponse::ok("application/json", snapshot.to_json().into_bytes())
                }
                Err(error) => HttpResponse::status(
                    400,
                    "Bad Request",
                    "application/json",
                    format!("{{\"error\":\"{}\"}}", json_escape(&error)).into_bytes(),
                ),
            }
        }
        _ if request.method == "GET" && request.path.starts_with("/api/jobs/") => {
            let id = request.path.trim_start_matches("/api/jobs/");
            match manager.snapshot(id) {
                Some(snapshot) => {
                    HttpResponse::ok("application/json", snapshot.to_json().into_bytes())
                }
                None => HttpResponse::not_found(),
            }
        }
        _ if request.method == "GET" && request.path.starts_with("/media/") => {
            let id = request.path.trim_start_matches("/media/");
            match manager.snapshot(id) {
                Some(snapshot) if snapshot.state == "ready" => {
                    serve_job_media(id, &request, &manager)
                }
                Some(_) => HttpResponse::status(
                    409,
                    "Conflict",
                    "application/json",
                    b"{\"error\":\"media is not ready\"}".to_vec(),
                ),
                None => HttpResponse::not_found(),
            }
        }
        _ => HttpResponse::not_found(),
    }
}

fn serve_job_media(id: &str, request: &HttpRequest, manager: &JobManager) -> HttpResponse {
    let video_path = {
        let jobs = manager.jobs.lock().expect("job mutex poisoned");
        jobs.get(id).and_then(|job| job.video_path.clone())
    };

    let Some(path) = video_path else {
        return HttpResponse::not_found();
    };

    match read_file_response(&path, request.headers.get("range").map(String::as_str)) {
        Ok(response) => response,
        Err(error) => HttpResponse::status(
            500,
            "Internal Server Error",
            "text/plain; charset=utf-8",
            format!("failed to read media file: {error}").into_bytes(),
        ),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

pub fn parse_range_header(header: &str, len: u64) -> Option<ByteRange> {
    if len == 0 {
        return None;
    }

    let range = header.trim().strip_prefix("bytes=")?;
    let first = range.split(',').next()?.trim();
    let (start, end) = first.split_once('-')?;

    if start.is_empty() {
        let suffix_len = end.parse::<u64>().ok()?;
        if suffix_len == 0 {
            return None;
        }
        let start = len.saturating_sub(suffix_len);
        return Some(ByteRange {
            start,
            end: len - 1,
        });
    }

    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        len - 1
    } else {
        end.parse::<u64>().ok()?.min(len - 1)
    };

    if start > end || start >= len {
        return None;
    }

    Some(ByteRange { start, end })
}

fn read_file_response(path: &Path, range: Option<&str>) -> io::Result<HttpResponse> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mime = content_type_for(path);

    if let Some(range) = range.and_then(|header| parse_range_header(header, len)) {
        file.seek(SeekFrom::Start(range.start))?;
        let byte_len = range.end - range.start + 1;
        let body = read_exact_len(file, byte_len)?;
        let mut response = HttpResponse::status(206, "Partial Content", mime, body);
        response.headers.push((
            "Content-Range".to_string(),
            format!("bytes {}-{}/{}", range.start, range.end, len),
        ));
        response
            .headers
            .push(("Accept-Ranges".to_string(), "bytes".to_string()));
        Ok(response)
    } else {
        let mut body = Vec::new();
        file.read_to_end(&mut body)?;
        let mut response = HttpResponse::ok(mime, body);
        response
            .headers
            .push(("Accept-Ranges".to_string(), "bytes".to_string()));
        Ok(response)
    }
}

fn read_exact_len(mut file: File, len: u64) -> io::Result<Vec<u8>> {
    let mut body = Vec::with_capacity(len.min(8 * 1024 * 1024) as usize);
    let mut limited = Read::by_ref(&mut file).take(len);
    limited.read_to_end(&mut body)?;
    Ok(body)
}

#[derive(Debug)]
struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpRequest {
    fn read_from(stream: &mut TcpStream) -> io::Result<Self> {
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line)?;

        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let raw_path = parts.next().unwrap_or("/").to_string();
        let path = raw_path.split('?').next().unwrap_or("/").to_string();

        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            let bytes = reader.read_line(&mut line)?;
            if bytes == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }

        let len = headers
            .get("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        if len > 0 {
            reader.read_exact(&mut body)?;
        }

        Ok(Self {
            method,
            path,
            headers,
            body,
        })
    }
}

struct HttpResponse {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn ok(content_type: &'static str, body: Vec<u8>) -> Self {
        Self::status(200, "OK", content_type, body)
    }

    fn status(
        status: u16,
        reason: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    ) -> Self {
        Self {
            status,
            reason,
            content_type,
            headers: Vec::new(),
            body,
        }
    }

    fn not_found() -> Self {
        Self::status(
            404,
            "Not Found",
            "application/json",
            b"{\"error\":\"not found\"}".to_vec(),
        )
    }

    fn write_to(self, stream: &mut TcpStream) -> io::Result<()> {
        write!(
            stream,
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.status,
            self.reason,
            self.content_type,
            self.body.len()
        )?;
        for (name, value) in self.headers {
            write!(stream, "{name}: {value}\r\n")?;
        }
        stream.write_all(b"\r\n")?;
        stream.write_all(&self.body)
    }
}

fn find_video_file(dir: &Path) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];

    while let Some(path) = stack.pop() {
        let entries = fs::read_dir(path).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if is_video_path(&path) {
                return Some(path);
            }
        }
    }

    None
}

fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            let extension = extension.to_ascii_lowercase();
            VIDEO_EXTENSIONS.contains(&extension.as_str())
        })
        .unwrap_or(false)
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        _ => "application/octet-stream",
    }
}

fn new_job_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let counter = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{now:x}-{counter:x}")
}

fn env_socket(name: &str, default: &str) -> Result<SocketAddr, String> {
    env::var(name)
        .unwrap_or_else(|_| default.to_string())
        .parse::<SocketAddr>()
        .map_err(|error| format!("{name} must be host:port: {error}"))
}

fn env_u64(name: &str, default: u64) -> Result<u64, String> {
    env::var(name)
        .map(|value| {
            value
                .parse::<u64>()
                .map_err(|error| format!("{name} must be an unsigned integer: {error}"))
        })
        .unwrap_or(Ok(default))
}

fn env_flag(name: &str) -> bool {
    matches!(
        env::var(name).ok().as_deref(),
        Some("1") | Some("true") | Some("TRUE") | Some("yes") | Some("YES")
    )
}

fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

fn can_connect(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) =
                    (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
                {
                    output.push((hi << 4) | lo);
                    index += 3;
                } else {
                    output.push(bytes[index]);
                    index += 1;
                }
            }
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }

    String::from_utf8_lossy(&output).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn json_escape(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if ch.is_control() => output.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => output.push(ch),
        }
    }
    output
}

#[allow(dead_code)]
fn is_loopback_ip(ip: IpAddr) -> bool {
    ip.is_loopback()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_udp_trackers_and_keeps_http_sources() {
        let magnet = "magnet:?xt=urn:btih:abc&tr=udp%3A%2F%2Ftracker.example%3A1337&tr=https%3A%2F%2Ftracker.example%2Fannounce";

        let sanitized = sanitize_magnet_for_tor(magnet).unwrap();

        assert_eq!(sanitized.dropped_udp_trackers, 1);
        assert!(
            sanitized
                .magnet
                .contains("https%3A%2F%2Ftracker.example%2Fannounce")
        );
        assert!(!sanitized.magnet.contains("udp%3A"));
    }

    #[test]
    fn rejects_magnets_with_only_udp_discovery() {
        let magnet = "magnet:?xt=urn:btih:abc&tr=udp%3A%2F%2Ftracker.example%3A1337";

        let error = sanitize_magnet_for_tor(magnet).unwrap_err();

        assert!(error.contains("no Tor-compatible discovery"));
    }

    #[test]
    fn parses_byte_ranges() {
        assert_eq!(
            parse_range_header("bytes=10-19", 100),
            Some(ByteRange { start: 10, end: 19 })
        );
        assert_eq!(
            parse_range_header("bytes=90-", 100),
            Some(ByteRange { start: 90, end: 99 })
        );
        assert_eq!(
            parse_range_header("bytes=-5", 100),
            Some(ByteRange { start: 95, end: 99 })
        );
        assert_eq!(parse_range_header("bytes=120-130", 100), None);
    }

    #[test]
    fn rejects_remote_bind_without_explicit_override() {
        let config = BridgeConfig {
            bind: "0.0.0.0:8787".parse().unwrap(),
            cache_dir: PathBuf::from("target/bridge-cache"),
            socks_addr: "127.0.0.1:9050".parse().unwrap(),
            arti_bin: "arti".to_string(),
            job_timeout: Duration::from_secs(60),
            allow_remote_bind: false,
            skip_arti_start: false,
        };

        assert!(config.validate().is_err());
    }
}
