use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use reqwest::header::{COOKIE, SET_COOKIE};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::config::BridgeConfig;
use super::torrent::{
    download_with_rqbit, download_with_webseed, find_video_file, video_path_from_metadata,
};

#[derive(Clone, Debug)]
pub(crate) struct WorkerJob {
    pub id: String,
    pub worker_id: String,
    pub replica_index: usize,
    pub info_hash: String,
    pub source: String,
    pub web_seed_base: Option<String>,
    pub cache_dir: PathBuf,
    pub cancel_flag: Arc<AtomicBool>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileInfo {
    pub path: String,
    pub length: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct WorkerOutput {
    pub video_path: Option<PathBuf>,
    pub metadata: Option<crate::bridge::job::JobTorrentMetadata>,
}

pub(crate) trait ShadowPeerWorker: Send + Sync {
    fn name(&self) -> &'static str;
    fn backend(&self) -> &'static str;
    fn run(&self, job: WorkerJob) -> Result<WorkerOutput, String>;
}

pub(crate) fn worker_from_config(config: &BridgeConfig) -> Arc<dyn ShadowPeerWorker> {
    match config.worker_backend.as_str() {
        "librqbit" => Arc::new(RqbitWorker::new(config.socks_addr, config.job_timeout)),
        "qbittorrent" => Arc::new(QbittorrentWorker::new(
            config.qbittorrent_url.clone(),
            config.qbittorrent_username.clone(),
            config.qbittorrent_password.clone(),
            config.job_timeout,
        )),
        "libtorrent-rasterbar" => Arc::new(UnavailableBackendWorker::new(
            "libtorrent-rasterbar",
            "libtorrent-rasterbar adapter is selected but not configured in this build",
        )),
        _ => Arc::new(UnavailableBackendWorker::new(
            "unknown",
            "unknown worker backend",
        )),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RqbitWorker {
    socks_addr: SocketAddr,
    timeout: Duration,
}

impl RqbitWorker {
    pub fn new(socks_addr: SocketAddr, timeout: Duration) -> Self {
        Self {
            socks_addr,
            timeout,
        }
    }
}

impl ShadowPeerWorker for RqbitWorker {
    fn name(&self) -> &'static str {
        "rqbit-shadow-peer"
    }

    fn backend(&self) -> &'static str {
        "librqbit"
    }

    fn run(&self, job: WorkerJob) -> Result<WorkerOutput, String> {
        let metadata = if let Some(web_seed_base) = job.web_seed_base.as_deref() {
            download_with_webseed(
                &job.source,
                web_seed_base,
                &job.cache_dir,
                self.socks_addr,
                self.timeout,
                job.cancel_flag.clone(),
            )
            .map_err(|error| format!("job {} failed: {error}", job.id))?
        } else {
            download_with_rqbit(
                &job.id,
                &job.source,
                &job.cache_dir,
                self.socks_addr,
                self.timeout,
                job.cancel_flag.clone(),
            )
            .map_err(|error| format!("job {} failed: {error}", job.id))?
        };
        let video_path = find_video_file(&job.cache_dir)
            .or_else(|| video_path_from_metadata(&job.cache_dir, &metadata));
        Ok(WorkerOutput {
            video_path,
            metadata: Some(metadata),
        })
    }
}

#[derive(Clone, Debug)]
struct QbittorrentWorker {
    base_url: Option<String>,
    username: Option<String>,
    password: Option<String>,
    timeout: Duration,
}

impl QbittorrentWorker {
    fn new(
        base_url: Option<String>,
        username: Option<String>,
        password: Option<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            base_url,
            username,
            password,
            timeout,
        }
    }

    fn endpoint(&self, path: &str) -> Result<String, String> {
        let Some(base_url) = self.base_url.as_deref() else {
            return Err("qBittorrent backend selected but QBITTORRENT_URL is not set".to_string());
        };
        Ok(format!(
            "{}/{}",
            base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        ))
    }
}

impl ShadowPeerWorker for QbittorrentWorker {
    fn name(&self) -> &'static str {
        "qbittorrent-shadow-peer"
    }

    fn backend(&self) -> &'static str {
        "qbittorrent"
    }

    fn run(&self, job: WorkerJob) -> Result<WorkerOutput, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| format!("failed to build qBittorrent HTTP client: {error}"))?;

        let mut cookie = None;
        if let (Some(username), Some(password)) =
            (self.username.as_deref(), self.password.as_deref())
        {
            let login = self.endpoint("/api/v2/auth/login")?;
            let response = client
                .post(login)
                .form(&[("username", username), ("password", password)])
                .send()
                .map_err(|error| format!("qBittorrent login failed: {error}"))?;
            if !response.status().is_success() {
                return Err(format!("qBittorrent login returned {}", response.status()));
            }
            cookie = response
                .headers()
                .get(SET_COOKIE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .map(str::to_string);
        }

        let add = self.endpoint("/api/v2/torrents/add")?;
        let savepath = job.cache_dir.display().to_string();
        let mut request = client.post(add).form(&[
            ("urls", job.source.as_str()),
            ("savepath", savepath.as_str()),
            ("paused", "false"),
        ]);
        if let Some(cookie) = cookie.as_deref() {
            request = request.header(COOKIE, cookie);
        }
        let response = request
            .send()
            .map_err(|error| format!("qBittorrent add torrent failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "qBittorrent add torrent returned {}",
                response.status()
            ));
        }

        let hash = job
            .info_hash
            .strip_prefix("btih:")
            .ok_or_else(|| {
                format!(
                    "qBittorrent adapter only supports btih jobs, got {}",
                    job.info_hash
                )
            })?
            .to_ascii_lowercase();
        let deadline = std::time::Instant::now() + self.timeout;
        loop {
            if job.cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("canceled".to_string());
            }
            if std::time::Instant::now() >= deadline {
                return Err("qBittorrent download timed out".to_string());
            }

            let info = self.endpoint(&format!("/api/v2/torrents/info?hashes={hash}"))?;
            let mut request = client.get(info);
            if let Some(cookie) = cookie.as_deref() {
                request = request.header(COOKIE, cookie);
            }
            let body = request
                .send()
                .map_err(|error| format!("qBittorrent status request failed: {error}"))?
                .text()
                .map_err(|error| format!("qBittorrent status body failed: {error}"))?;
            let torrents = serde_json::from_str::<Vec<QbittorrentTorrent>>(&body)
                .map_err(|error| format!("qBittorrent status response was invalid: {error}"))?;

            if let Some(torrent) = torrents
                .iter()
                .find(|torrent| torrent.hash.eq_ignore_ascii_case(&hash))
            {
                if torrent.progress >= 1.0 {
                    return Ok(WorkerOutput {
                        video_path: find_video_file(&job.cache_dir),
                        metadata: None,
                    });
                }
                if matches!(
                    torrent.state.as_str(),
                    "error" | "missingFiles" | "unknown" | "allocating"
                ) && torrent.progress <= 0.0
                {
                    return Err(format!(
                        "qBittorrent torrent {} entered {}",
                        torrent.hash, torrent.state
                    ));
                }
            }

            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
struct QbittorrentTorrent {
    hash: String,
    progress: f64,
    state: String,
}

#[derive(Clone, Debug)]
struct UnavailableBackendWorker {
    backend: &'static str,
    message: &'static str,
}

impl UnavailableBackendWorker {
    fn new(backend: &'static str, message: &'static str) -> Self {
        Self { backend, message }
    }
}

impl ShadowPeerWorker for UnavailableBackendWorker {
    fn name(&self) -> &'static str {
        self.backend
    }

    fn backend(&self) -> &'static str {
        self.backend
    }

    fn run(&self, _job: WorkerJob) -> Result<WorkerOutput, String> {
        Err(self.message.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn selects_qbittorrent_adapter_and_fails_closed_when_unconfigured() {
        let mut config = test_config();
        config.worker_backend = "qbittorrent".to_string();
        let worker = worker_from_config(&config);

        assert_eq!(worker.backend(), "qbittorrent");
        let error = worker.run(test_job()).unwrap_err();
        assert!(error.contains("qBittorrent"));
    }

    #[test]
    fn selects_libtorrent_adapter_and_fails_closed_when_unconfigured() {
        let mut config = test_config();
        config.worker_backend = "libtorrent-rasterbar".to_string();
        let worker = worker_from_config(&config);

        assert_eq!(worker.backend(), "libtorrent-rasterbar");
        let error = worker.run(test_job()).unwrap_err();
        assert!(error.contains("libtorrent-rasterbar"));
    }

    fn test_job() -> WorkerJob {
        WorkerJob {
            id: "job1".to_string(),
            worker_id: "worker1".to_string(),
            replica_index: 0,
            info_hash: "btih:0123456789abcdef0123456789abcdef01234567".to_string(),
            source: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
            web_seed_base: None,
            cache_dir: PathBuf::from("target/test-cache/worker"),
            cancel_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    fn test_config() -> BridgeConfig {
        BridgeConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            cache_dir: PathBuf::from("target/test-cache/worker"),
            socks_addr: "127.0.0.1:9050".parse().unwrap(),
            arti_bin: "arti".to_string(),
            job_timeout: Duration::from_secs(1),
            allow_remote_bind: false,
            skip_arti_start: true,
            auth_token: None,
            job_ttl: Duration::from_secs(24 * 60 * 60),
            auth_token_ttl: Duration::from_secs(60 * 60),
            rate_limit_per_minute: 10,
            max_workers: 1,
            shadow_peers_per_job: 1,
            max_browser_shadow_peers_per_job: 0,
            worker_backend: "librqbit".to_string(),
            qbittorrent_url: None,
            qbittorrent_username: None,
            qbittorrent_password: None,
            egress_profile: "tor-socks".to_string(),
            enforce_egress_policy: false,
            turn_health_addr: None,
            require_turn: false,
            turn_secret: None,
            turn_uris: vec![],
            advanced_browser_peer_mode: false,
            require_cache_encryption: false,
            trust_forwarded_for: false,
            exit_ip_refresh: Duration::from_secs(300),
            disable_exit_ip_probe: false,
        }
    }
}
