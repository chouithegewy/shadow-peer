const MAX_MAGNET_LEN: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SanitizedMagnet {
    pub magnet: String,
    pub download_source: String,
    pub web_seed_base: Option<String>,
    pub info_hash: String,
    pub dropped_udp_trackers: usize,
    pub dropped_unsupported_sources: usize,
    pub tor_compatible_sources: usize,
}

pub fn sanitize_magnet_for_tor(input: &str) -> Result<SanitizedMagnet, String> {
    let input = input.trim();
    if input.len() > MAX_MAGNET_LEN {
        return Err(format!(
            "magnet link is too large; maximum accepted length is {MAX_MAGNET_LEN} bytes"
        ));
    }

    let query = input
        .strip_prefix("magnet:?")
        .ok_or_else(|| "only magnet:? links are accepted by this bridge".to_string())?;

    let mut kept = Vec::new();
    let mut info_hash = None;
    let mut dropped_udp_trackers = 0usize;
    let mut dropped_unsupported_sources = 0usize;
    let mut tor_compatible_sources = 0usize;
    let mut exact_torrent_source = None;
    let mut web_seed_base = None;

    for part in query.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        let key_decoded = percent_decode_lossy(key).to_ascii_lowercase();
        let value_decoded = percent_decode_lossy(value);
        let value_lower = value_decoded.to_ascii_lowercase();

        match key_decoded.as_str() {
            "xt" => {
                let hash = validate_exact_topic(&value_lower)?;
                info_hash.get_or_insert(hash);
                kept.push(part.to_string());
            }
            "tr" => {
                if value_lower.starts_with("udp:") {
                    dropped_udp_trackers += 1;
                } else if is_http_url(&value_lower) {
                    tor_compatible_sources += 1;
                    kept.push(part.to_string());
                } else {
                    dropped_unsupported_sources += 1;
                }
            }
            "xs" | "as" => {
                if is_http_url(&value_lower) {
                    tor_compatible_sources += 1;
                    if exact_torrent_source.is_none() && is_torrent_metadata_url(&value_lower) {
                        exact_torrent_source = Some(value_decoded.clone());
                    }
                    kept.push(part.to_string());
                } else {
                    dropped_unsupported_sources += 1;
                }
            }
            "ws" => {
                if is_http_url(&value_lower) {
                    tor_compatible_sources += 1;
                    web_seed_base.get_or_insert(value_decoded.clone());
                    kept.push(part.to_string());
                } else {
                    dropped_unsupported_sources += 1;
                }
            }
            "x.pe" => {
                if value_decoded.trim().is_empty() {
                    dropped_unsupported_sources += 1;
                } else {
                    tor_compatible_sources += 1;
                    kept.push(part.to_string());
                }
            }
            _ => kept.push(part.to_string()),
        }
    }

    let info_hash = info_hash.ok_or_else(|| {
        "magnet is missing a valid xt=urn:btih:<hash> or xt=urn:btmh:<multihash> topic".to_string()
    })?;

    if tor_compatible_sources == 0 {
        return Err(
            "magnet has no Tor-compatible discovery source after sanitization; add an http(s) tracker, x.pe peer, or xs/as/ws web seed"
                .to_string(),
        );
    }

    let magnet = format!("magnet:?{}", kept.join("&"));
    let download_source = exact_torrent_source.unwrap_or_else(|| magnet.clone());

    Ok(SanitizedMagnet {
        magnet,
        download_source,
        web_seed_base,
        info_hash,
        dropped_udp_trackers,
        dropped_unsupported_sources,
        tor_compatible_sources,
    })
}

fn validate_exact_topic(value: &str) -> Result<String, String> {
    if let Some(hash) = value.strip_prefix("urn:btih:") {
        if is_btih_hash(hash) {
            return Ok(format!("btih:{}", hash.to_ascii_lowercase()));
        }

        return Err(
            "magnet xt=urn:btih value must be a 40-character hex hash or 32-character base32 hash"
                .to_string(),
        );
    }

    if let Some(hash) = value.strip_prefix("urn:btmh:") {
        if is_btmh_hash(hash) {
            return Ok(format!("btmh:{}", hash.to_ascii_lowercase()));
        }

        return Err("magnet xt=urn:btmh value must be a sha2-256 multihash encoded as 1220 followed by 64 hex characters".to_string());
    }

    Err("magnet xt topic must use urn:btih or urn:btmh".to_string())
}

fn is_btih_hash(hash: &str) -> bool {
    (hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        || (hash.len() == 32 && hash.bytes().all(is_base32_byte))
}

fn is_btmh_hash(hash: &str) -> bool {
    hash.len() == 68
        && hash.starts_with("1220")
        && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_base32_byte(byte: u8) -> bool {
    matches!(byte, b'a'..=b'z' | b'A'..=b'Z' | b'2'..=b'7')
}

fn is_http_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

fn is_torrent_metadata_url(value: &str) -> bool {
    value
        .split(['?', '#'])
        .next()
        .unwrap_or(value)
        .ends_with(".torrent")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_udp_trackers_and_keeps_http_sources() {
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=udp%3A%2F%2Ftracker.example%3A1337&tr=https%3A%2F%2Ftracker.example%2Fannounce";

        let sanitized = sanitize_magnet_for_tor(magnet).unwrap();

        assert_eq!(sanitized.dropped_udp_trackers, 1);
        assert_eq!(
            sanitized.info_hash,
            "btih:0123456789abcdef0123456789abcdef01234567"
        );
        assert!(
            sanitized
                .magnet
                .contains("https%3A%2F%2Ftracker.example%2Fannounce")
        );
        assert_eq!(sanitized.download_source, sanitized.magnet);
        assert!(sanitized.web_seed_base.is_none());
        assert!(!sanitized.magnet.contains("udp%3A"));
    }

    #[test]
    fn prefers_exact_https_torrent_source_for_worker_downloads() {
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&ws=https%3A%2F%2Fcdn.example%2Ftorrents%2F&xs=https%3A%2F%2Fcdn.example%2Ftorrents%2Fmovie.torrent";

        let sanitized = sanitize_magnet_for_tor(magnet).unwrap();

        assert_eq!(
            sanitized.download_source,
            "https://cdn.example/torrents/movie.torrent"
        );
        assert_eq!(
            sanitized.web_seed_base.as_deref(),
            Some("https://cdn.example/torrents/")
        );
        assert!(sanitized.magnet.contains("xs=https%3A%2F%2Fcdn.example"));
    }

    #[test]
    fn accepts_base32_btih_topics() {
        let magnet = "magnet:?xt=urn:btih:ABCDEFGHIJKLMNOPQRSTUVWXYZ234567&tr=https%3A%2F%2Ftracker.example%2Fannounce";

        let sanitized = sanitize_magnet_for_tor(magnet).unwrap();

        assert_eq!(sanitized.info_hash, "btih:abcdefghijklmnopqrstuvwxyz234567");
    }

    #[test]
    fn accepts_v2_btmh_topics() {
        let magnet = "magnet:?xt=urn:btmh:12200123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef&tr=https%3A%2F%2Ftracker.example%2Fannounce";

        let sanitized = sanitize_magnet_for_tor(magnet).unwrap();

        assert_eq!(
            sanitized.info_hash,
            "btmh:12200123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
    }

    #[test]
    fn rejects_magnets_with_only_udp_discovery() {
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=udp%3A%2F%2Ftracker.example%3A1337";

        let error = sanitize_magnet_for_tor(magnet).unwrap_err();

        assert!(error.contains("no Tor-compatible discovery"));
    }

    #[test]
    fn rejects_magnets_without_exact_topic() {
        let magnet = "magnet:?tr=https%3A%2F%2Ftracker.example%2Fannounce";

        let error = sanitize_magnet_for_tor(magnet).unwrap_err();

        assert!(error.contains("missing a valid xt"));
    }

    #[test]
    fn rejects_invalid_btih_topics() {
        let magnet = "magnet:?xt=urn:btih:not-a-hash&tr=https%3A%2F%2Ftracker.example%2Fannounce";

        let error = sanitize_magnet_for_tor(magnet).unwrap_err();

        assert!(error.contains("xt=urn:btih"));
    }
}
