use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub bind: SocketAddr,
    pub cache_dir: PathBuf,
    pub socks_addr: SocketAddr,
    pub arti_bin: String,
    pub job_timeout: Duration,
    pub allow_remote_bind: bool,
    pub skip_arti_start: bool,
    pub auth_token: Option<String>,
    pub job_ttl: Duration,
    pub auth_token_ttl: Duration,
    pub rate_limit_per_minute: u32,
    pub max_workers: usize,
    pub shadow_peers_per_job: usize,
    pub max_browser_shadow_peers_per_job: usize,
    pub worker_backend: String,
    pub qbittorrent_url: Option<String>,
    pub qbittorrent_username: Option<String>,
    pub qbittorrent_password: Option<String>,
    pub egress_profile: String,
    pub enforce_egress_policy: bool,
    pub advanced_browser_peer_mode: bool,
    pub require_cache_encryption: bool,
}

impl BridgeConfig {
    pub fn from_env() -> Result<Self, String> {
        let bind = env_socket("BRIDGE_BIND", "127.0.0.1:8787")?;
        let socks_addr = env_socket("ARTI_SOCKS_ADDR", "127.0.0.1:9050")?;
        let cache_dir = env::var_os("BRIDGE_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target/bridge-cache"));
        let auth_token = env::var("BRIDGE_AUTH_TOKEN").ok().filter(|s| !s.is_empty());

        let max_workers = env_usize("BRIDGE_MAX_WORKERS", 1)?;
        let shadow_peers_per_job = env_usize("BRIDGE_SHADOW_PEERS_PER_JOB", 1)?;
        let max_browser_shadow_peers_per_job = env_usize(
            "BRIDGE_MAX_BROWSER_SHADOW_PEERS_PER_JOB",
            max_workers.saturating_sub(shadow_peers_per_job),
        )?;

        Ok(Self {
            bind,
            cache_dir,
            socks_addr,
            arti_bin: env::var("ARTI_BIN").unwrap_or_else(|_| "arti".to_string()),
            job_timeout: Duration::from_secs(env_u64("BRIDGE_JOB_TIMEOUT_SECS", 60 * 60)?),
            allow_remote_bind: env_flag("BRIDGE_ALLOW_REMOTE"),
            skip_arti_start: env_flag("BRIDGE_SKIP_ARTI_START"),
            auth_token,
            job_ttl: Duration::from_secs(env_u64("BRIDGE_JOB_TTL_SECS", 24 * 60 * 60)?),
            auth_token_ttl: Duration::from_secs(env_u64("BRIDGE_AUTH_TOKEN_TTL_SECS", 60 * 60)?),
            rate_limit_per_minute: env_u64("BRIDGE_RATE_LIMIT", 10)? as u32,
            max_workers,
            shadow_peers_per_job,
            max_browser_shadow_peers_per_job,
            worker_backend: env::var("BRIDGE_WORKER_BACKEND")
                .unwrap_or_else(|_| "librqbit".to_string()),
            qbittorrent_url: env::var("QBITTORRENT_URL").ok().filter(|s| !s.is_empty()),
            qbittorrent_username: env::var("QBITTORRENT_USERNAME")
                .ok()
                .filter(|s| !s.is_empty()),
            qbittorrent_password: env::var("QBITTORRENT_PASSWORD")
                .ok()
                .filter(|s| !s.is_empty()),
            egress_profile: env::var("BRIDGE_EGRESS_PROFILE")
                .unwrap_or_else(|_| "tor-socks".to_string()),
            enforce_egress_policy: !env_flag("BRIDGE_DISABLE_EGRESS_CHECK"),
            advanced_browser_peer_mode: env_flag("BRIDGE_ADVANCED_BROWSER_PEER_MODE"),
            require_cache_encryption: env_flag("BRIDGE_REQUIRE_CACHE_ENCRYPTION"),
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

        if self.max_workers == 0 {
            return Err("BRIDGE_MAX_WORKERS must be at least 1".to_string());
        }

        if self.shadow_peers_per_job == 0 {
            return Err("BRIDGE_SHADOW_PEERS_PER_JOB must be at least 1".to_string());
        }

        if self.shadow_peers_per_job > self.max_workers {
            return Err(format!(
                "BRIDGE_SHADOW_PEERS_PER_JOB ({}) cannot exceed BRIDGE_MAX_WORKERS ({}) in practical mode",
                self.shadow_peers_per_job, self.max_workers
            ));
        }

        if !matches!(
            self.worker_backend.as_str(),
            "librqbit" | "qbittorrent" | "libtorrent-rasterbar"
        ) {
            return Err(format!(
                "unsupported BRIDGE_WORKER_BACKEND {}; expected librqbit, qbittorrent, or libtorrent-rasterbar",
                self.worker_backend
            ));
        }

        if self.egress_profile != "tor-socks" {
            return Err(format!(
                "unsupported BRIDGE_EGRESS_PROFILE {}; only tor-socks is currently implemented",
                self.egress_profile
            ));
        }

        if self.advanced_browser_peer_mode && self.max_browser_shadow_peers_per_job == 0 {
            return Err(
                "BRIDGE_MAX_BROWSER_SHADOW_PEERS_PER_JOB must be at least 1 when BRIDGE_ADVANCED_BROWSER_PEER_MODE is enabled"
                    .to_string(),
            );
        }

        let total_requested_workers = self
            .shadow_peers_per_job
            .checked_add(self.max_browser_shadow_peers_per_job)
            .ok_or_else(|| {
                "BRIDGE_SHADOW_PEERS_PER_JOB + BRIDGE_MAX_BROWSER_SHADOW_PEERS_PER_JOB overflowed"
                    .to_string()
            })?;
        if total_requested_workers > self.max_workers {
            return Err(format!(
                "BRIDGE_SHADOW_PEERS_PER_JOB ({}) + BRIDGE_MAX_BROWSER_SHADOW_PEERS_PER_JOB ({}) cannot exceed BRIDGE_MAX_WORKERS ({})",
                self.shadow_peers_per_job, self.max_browser_shadow_peers_per_job, self.max_workers
            ));
        }

        if self.require_cache_encryption {
            return Err(
                "BRIDGE_REQUIRE_CACHE_ENCRYPTION is set, but encrypted cache storage is not implemented"
                    .to_string(),
            );
        }

        Ok(())
    }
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

fn env_usize(name: &str, default: usize) -> Result<usize, String> {
    env::var(name)
        .map(|value| {
            value
                .parse::<usize>()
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

#[cfg(test)]
mod tests {
    use super::*;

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
            enforce_egress_policy: true,
            advanced_browser_peer_mode: false,
            require_cache_encryption: false,
        };

        assert!(config.validate().is_err());
    }

    #[test]
    fn accepts_advanced_browser_peer_mode_when_capacity_allows() {
        let mut config = valid_config();
        config.max_workers = 2;
        config.advanced_browser_peer_mode = true;
        config.max_browser_shadow_peers_per_job = 1;

        assert!(config.validate().is_ok());
    }

    #[test]
    fn rejects_advanced_browser_peer_mode_without_browser_shadow_capacity() {
        let mut config = valid_config();
        config.advanced_browser_peer_mode = true;
        config.max_browser_shadow_peers_per_job = 0;

        assert!(config.validate().unwrap_err().contains("at least 1"));
    }

    #[test]
    fn rejects_browser_shadow_cap_above_total_capacity() {
        let mut config = valid_config();
        config.max_workers = 2;
        config.shadow_peers_per_job = 1;
        config.max_browser_shadow_peers_per_job = 2;

        assert!(config.validate().unwrap_err().contains("cannot exceed"));
    }

    #[test]
    fn rejects_required_cache_encryption_without_backend() {
        let mut config = valid_config();
        config.require_cache_encryption = true;

        assert!(config.validate().unwrap_err().contains("encrypted cache"));
    }

    #[test]
    fn rejects_shadow_peers_per_job_above_capacity() {
        let mut config = valid_config();
        config.max_workers = 1;
        config.shadow_peers_per_job = 2;

        assert!(config.validate().unwrap_err().contains("cannot exceed"));
    }

    #[test]
    fn accepts_named_worker_backends() {
        for backend in ["librqbit", "qbittorrent", "libtorrent-rasterbar"] {
            let mut config = valid_config();
            config.worker_backend = backend.to_string();
            assert!(config.validate().is_ok(), "{backend}");
        }
    }

    fn valid_config() -> BridgeConfig {
        BridgeConfig {
            bind: "127.0.0.1:8787".parse().unwrap(),
            cache_dir: PathBuf::from("target/bridge-cache"),
            socks_addr: "127.0.0.1:9050".parse().unwrap(),
            arti_bin: "arti".to_string(),
            job_timeout: Duration::from_secs(60),
            allow_remote_bind: false,
            skip_arti_start: false,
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
            enforce_egress_policy: true,
            advanced_browser_peer_mode: false,
            require_cache_encryption: false,
        }
    }
}
