use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde::Serialize;

#[derive(Clone, Debug)]
pub(crate) struct EgressPolicy {
    pub profile: String,
    pub socks_addr: SocketAddr,
    pub enforce_socks_reachable: bool,
    pub cache_encryption_required: bool,
}

impl EgressPolicy {
    pub(crate) fn check_before_worker_start(&self) -> Result<(), String> {
        if self.cache_encryption_required {
            return Err(
                "cache encryption at rest is required but no encrypted cache backend is configured"
                    .to_string(),
            );
        }

        if self.profile != "tor-socks" {
            return Err(format!(
                "unsupported egress profile {}; only tor-socks is currently implemented",
                self.profile
            ));
        }

        if self.enforce_socks_reachable {
            TcpStream::connect_timeout(&self.socks_addr, Duration::from_secs(1)).map_err(
                |error| {
                    format!(
                        "egress policy check failed: SOCKS listener {} is not reachable: {error}",
                        self.socks_addr
                    )
                },
            )?;
        }

        Ok(())
    }

    pub(crate) fn status(&self) -> EgressStatus {
        let mut checks = Vec::new();
        checks.push(EgressCheckStatus {
            name: "profile".to_string(),
            ok: self.profile == "tor-socks",
            detail: self.profile.clone(),
        });
        checks.push(EgressCheckStatus {
            name: "cache_encryption".to_string(),
            ok: !self.cache_encryption_required,
            detail: if self.cache_encryption_required {
                "required but not configured".to_string()
            } else {
                "not required".to_string()
            },
        });

        if self.enforce_socks_reachable {
            let reachable =
                TcpStream::connect_timeout(&self.socks_addr, Duration::from_millis(200)).is_ok();
            checks.push(EgressCheckStatus {
                name: "socks_reachable".to_string(),
                ok: reachable,
                detail: self.socks_addr.to_string(),
            });
        } else {
            checks.push(EgressCheckStatus {
                name: "socks_reachable".to_string(),
                ok: true,
                detail: "disabled".to_string(),
            });
        }

        EgressStatus {
            profile: self.profile.clone(),
            fail_closed: self.enforce_socks_reachable || self.cache_encryption_required,
            checks,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EgressStatus {
    pub profile: String,
    pub fail_closed: bool,
    pub checks: Vec<EgressCheckStatus>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EgressCheckStatus {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

pub(crate) fn scrub_event(message: impl AsRef<str>) -> String {
    let message = message.as_ref();
    let mut scrubbed = String::with_capacity(message.len());
    for token in message.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        let replacement = if lower.starts_with("magnet:?") {
            Some("[redacted-magnet]")
        } else if lower.contains("candidate:") {
            Some("[redacted-ice-candidate]")
        } else if lower.contains("turn:") || lower.contains("turns:") {
            Some("[redacted-turn]")
        } else if lower.starts_with("token=") || lower.starts_with("password=") {
            Some("[redacted-secret]")
        } else {
            None
        };

        if !scrubbed.is_empty() {
            scrubbed.push(' ');
        }
        scrubbed.push_str(replacement.unwrap_or(token));
    }
    scrubbed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsupported_profiles() {
        let policy = EgressPolicy {
            profile: "direct".to_string(),
            socks_addr: "127.0.0.1:1".parse().unwrap(),
            enforce_socks_reachable: false,
            cache_encryption_required: false,
        };

        assert!(
            policy
                .check_before_worker_start()
                .unwrap_err()
                .contains("unsupported")
        );
    }

    #[test]
    fn rejects_required_cache_encryption_without_backend() {
        let policy = EgressPolicy {
            profile: "tor-socks".to_string(),
            socks_addr: "127.0.0.1:1".parse().unwrap(),
            enforce_socks_reachable: false,
            cache_encryption_required: true,
        };

        assert!(
            policy
                .check_before_worker_start()
                .unwrap_err()
                .contains("cache encryption")
        );
    }

    #[test]
    fn scrub_event_removes_sensitive_tokens() {
        let scrubbed = scrub_event(
            "magnet:?xt=urn:btih:abc candidate:1 token=abc turn:relay.example password=secret ok",
        );
        assert_eq!(
            scrubbed,
            "[redacted-magnet] [redacted-ice-candidate] [redacted-secret] [redacted-turn] [redacted-secret] ok"
        );
    }
}
