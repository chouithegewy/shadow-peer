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
        };

        assert!(config.validate().is_err());
    }
}
