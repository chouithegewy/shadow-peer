use std::net::SocketAddr;
use std::time::Duration;

use serde::Serialize;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExitIpInfo {
    pub exit_ip: String,
    pub is_tor: bool,
    pub checked_at: u64,
}

#[derive(serde::Deserialize)]
struct CheckResponse {
    #[serde(rename = "IsTor")]
    is_tor: bool,
    #[serde(rename = "IP")]
    ip: String,
}

pub(crate) fn parse_check_response(body: &str, now: u64) -> Result<ExitIpInfo, String> {
    let parsed: CheckResponse = serde_json::from_str(body)
        .map_err(|error| format!("invalid check.torproject.org response: {error}"))?;
    if parsed.ip.is_empty() {
        return Err("check.torproject.org response had empty IP".to_string());
    }
    Ok(ExitIpInfo {
        exit_ip: parsed.ip,
        is_tor: parsed.is_tor,
        checked_at: now,
    })
}

/// Query check.torproject.org through the SOCKS proxy to learn the exit IP the
/// current circuit presents. Best-effort — the returned exit approximates the
/// worker's, since Tor multiplexes circuits per stream.
pub(crate) async fn probe_exit_ip(socks_addr: SocketAddr) -> Result<ExitIpInfo, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .proxy(
            reqwest::Proxy::all(format!("socks5h://{socks_addr}"))
                .map_err(|error| format!("failed to configure SOCKS proxy: {error}"))?,
        )
        .build()
        .map_err(|error| format!("failed to build exit-ip client: {error}"))?;

    let body = client
        .get("https://check.torproject.org/api/ip")
        .send()
        .await
        .map_err(|error| format!("exit-ip probe request failed: {error}"))?
        .error_for_status()
        .map_err(|error| format!("exit-ip probe returned error: {error}"))?
        .text()
        .await
        .map_err(|error| format!("failed to read exit-ip response: {error}"))?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    parse_check_response(&body, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tor_check_response() {
        let body = r#"{"IsTor":true,"IP":"185.220.101.4"}"#;
        let info = parse_check_response(body, 1_700_000_000).unwrap();
        assert_eq!(info.exit_ip, "185.220.101.4");
        assert!(info.is_tor);
        assert_eq!(info.checked_at, 1_700_000_000);
    }

    #[test]
    fn parses_non_tor_response() {
        let body = r#"{"IsTor":false,"IP":"203.0.113.9"}"#;
        let info = parse_check_response(body, 1).unwrap();
        assert!(!info.is_tor);
        assert_eq!(info.exit_ip, "203.0.113.9");
    }

    #[test]
    fn rejects_malformed_body() {
        assert!(parse_check_response("not json", 1).is_err());
        assert!(parse_check_response("{}", 1).is_err());
    }

    #[test]
    fn serializes_camel_case() {
        let info = ExitIpInfo {
            exit_ip: "1.2.3.4".to_string(),
            is_tor: true,
            checked_at: 5,
        };
        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(value.get("exitIp").unwrap(), "1.2.3.4");
        assert_eq!(value.get("isTor").unwrap(), true);
        assert_eq!(value.get("checkedAt").unwrap(), 5);
    }
}
