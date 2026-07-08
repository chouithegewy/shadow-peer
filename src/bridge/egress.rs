use std::fs;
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

        if !matches!(self.profile.as_str(), "tor-socks" | "tor-socks-netns") {
            return Err(format!(
                "unsupported egress profile {}; expected tor-socks or tor-socks-netns",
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

        if self.profile == "tor-socks-netns" {
            match default_route_present() {
                Ok(false) => {}
                Ok(true) => {
                    return Err(
                        "egress policy check failed: tor-socks-netns requires no default route"
                            .to_string(),
                    );
                }
                Err(error) => {
                    return Err(format!(
                        "egress policy check failed: could not inspect route table: {error}"
                    ));
                }
            }
        }

        Ok(())
    }

    pub(crate) fn status(&self) -> EgressStatus {
        let mut checks = Vec::new();
        let supported_profile = matches!(self.profile.as_str(), "tor-socks" | "tor-socks-netns");
        checks.push(EgressCheckStatus {
            name: "profile".to_string(),
            ok: supported_profile,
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

        if self.profile == "tor-socks-netns" {
            match default_route_present() {
                Ok(false) => checks.push(EgressCheckStatus {
                    name: "no_default_route".to_string(),
                    ok: true,
                    detail: "no default route visible".to_string(),
                }),
                Ok(true) => checks.push(EgressCheckStatus {
                    name: "no_default_route".to_string(),
                    ok: false,
                    detail: "default route visible".to_string(),
                }),
                Err(error) => checks.push(EgressCheckStatus {
                    name: "no_default_route".to_string(),
                    ok: false,
                    detail: error.to_string(),
                }),
            }
        }

        EgressStatus {
            profile: self.profile.clone(),
            fail_closed: self.enforce_socks_reachable
                || self.cache_encryption_required
                || self.profile == "tor-socks-netns",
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
        let replacement = if lower.contains("magnet:?") {
            Some("[redacted-magnet]")
        } else if lower.contains("candidate:") {
            Some("[redacted-ice-candidate]")
        } else if lower.contains("ice-ufrag") || lower.contains("ice-pwd") {
            Some("[redacted-ice-credential]")
        } else if lower.contains("turn:") || lower.contains("turns:") {
            Some("[redacted-turn]")
        } else if contains_secret_assignment(&lower) {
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

fn contains_secret_assignment(token: &str) -> bool {
    ["token=", "password=", "credential=", "secret=", "key="]
        .iter()
        .any(|needle| {
            token.starts_with(needle)
                || token.contains(&format!("?{needle}"))
                || token.contains(&format!("&{needle}"))
        })
}

fn default_route_present() -> std::io::Result<bool> {
    let route_table = fs::read_to_string("/proc/net/route")?;
    Ok(route_table_has_default_route(&route_table))
}

fn route_table_has_default_route(route_table: &str) -> bool {
    route_table.lines().skip(1).any(|line| {
        let mut fields = line.split_whitespace();
        let _iface = fields.next();
        let destination = fields.next();
        matches!(destination, Some("00000000"))
    })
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
            "url=https://x/?token=abc magnet:?xt=urn:btih:abc candidate:1 ice-pwd=abc turn:relay.example credential=secret ok",
        );
        assert_eq!(
            scrubbed,
            "[redacted-secret] [redacted-magnet] [redacted-ice-candidate] [redacted-ice-credential] [redacted-turn] [redacted-secret] ok"
        );
    }

    #[test]
    fn route_table_parser_detects_default_route() {
        let table = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
eth0\t00000000\t010012AC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n";
        assert!(route_table_has_default_route(table));

        let table = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
lo\t0000007F\t00000000\t0001\t0\t0\t0\t000000FF\t0\t0\t0\n";
        assert!(!route_table_has_default_route(table));
    }

    #[test]
    fn netns_profile_reports_route_check() {
        let policy = EgressPolicy {
            profile: "tor-socks-netns".to_string(),
            socks_addr: "127.0.0.1:1".parse().unwrap(),
            enforce_socks_reachable: false,
            cache_encryption_required: false,
        };

        let status = policy.status();
        assert!(status.fail_closed);
        assert!(
            status
                .checks
                .iter()
                .any(|check| check.name == "no_default_route")
        );
    }
}
