use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientIpSource {
    XForwardedFor,
    XRealIp,
    Socket,
}

impl ClientIpSource {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            ClientIpSource::XForwardedFor => "x-forwarded-for",
            ClientIpSource::XRealIp => "x-real-ip",
            ClientIpSource::Socket => "socket",
        }
    }
}

/// Resolve the real client IP. When `trust_forwarded` is set (bridge is behind a
/// single trusted, appending reverse proxy), prefer `X-Real-IP` (which nginx sets
/// to `$remote_addr` and is not client-spoofable), then the *rightmost*
/// `X-Forwarded-For` entry (the value the trusted proxy appended — the leftmost
/// entry is attacker-controlled and must never be trusted); otherwise, and on any
/// parse failure, use the socket address.
pub(crate) fn client_ip(
    headers: &HeaderMap,
    socket: SocketAddr,
    trust_forwarded: bool,
) -> (IpAddr, ClientIpSource) {
    if trust_forwarded {
        if let Some(ip) = headers
            .get("x-real-ip")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .and_then(|value| value.parse::<IpAddr>().ok())
        {
            return (ip, ClientIpSource::XRealIp);
        }
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next_back())
            .map(str::trim)
            .and_then(|value| value.parse::<IpAddr>().ok())
        {
            return (ip, ClientIpSource::XForwardedFor);
        }
    }
    (socket.ip(), ClientIpSource::Socket)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        map
    }

    fn socket() -> SocketAddr {
        "127.0.0.1:5000".parse().unwrap()
    }

    #[test]
    fn untrusted_always_uses_socket() {
        let h = headers(&[("x-forwarded-for", "203.0.113.7")]);
        let (ip, source) = client_ip(&h, socket(), false);
        assert_eq!(ip, "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::Socket);
    }

    #[test]
    fn trusted_uses_rightmost_forwarded_for() {
        let h = headers(&[("x-forwarded-for", "203.0.113.7, 10.0.0.1")]);
        let (ip, source) = client_ip(&h, socket(), true);
        assert_eq!(ip, "10.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::XForwardedFor);
    }

    #[test]
    fn trusted_falls_back_to_x_real_ip() {
        let h = headers(&[("x-real-ip", "198.51.100.9")]);
        let (ip, source) = client_ip(&h, socket(), true);
        assert_eq!(ip, "198.51.100.9".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::XRealIp);
    }

    #[test]
    fn trusted_malformed_forwarded_for_falls_back_to_socket() {
        let h = headers(&[("x-forwarded-for", "not-an-ip")]);
        let (ip, source) = client_ip(&h, socket(), true);
        assert_eq!(ip, "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::Socket);
    }

    #[test]
    fn trusted_malformed_forwarded_for_uses_x_real_ip() {
        let h = headers(&[("x-forwarded-for", "not-an-ip"), ("x-real-ip", "198.51.100.9")]);
        let (ip, source) = client_ip(&h, socket(), true);
        assert_eq!(ip, "198.51.100.9".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::XRealIp);
    }

    #[test]
    fn trusted_x_real_ip_wins_over_forwarded_for() {
        let h = headers(&[
            ("x-real-ip", "198.51.100.9"),
            ("x-forwarded-for", "203.0.113.7, 10.0.0.1"),
        ]);
        let (ip, source) = client_ip(&h, socket(), true);
        assert_eq!(ip, "198.51.100.9".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::XRealIp);
    }
}
