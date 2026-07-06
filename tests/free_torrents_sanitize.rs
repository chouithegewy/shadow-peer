//! Intake-isolation tests over real public-domain / Creative Commons magnets from the
//! WebTorrent free-torrents list:
//! <https://github.com/webtorrent/webtorrent/blob/master/docs/free-torrents.md>.
//!
//! These exercise ShadowPeer's public-swarm isolation policy at the crate's public
//! boundary. A browser/worker must only ever be handed a magnet whose discovery sources
//! are reachable over the Tor SOCKS egress:
//!
//! - `udp://` trackers cannot traverse Tor -> stripped (counted as dropped UDP trackers);
//! - `wss://` WebSocket trackers are browser<->tracker discovery, not part of the shadow
//!   peer's Tor egress -> stripped (counted as dropped *unsupported* sources);
//! - an `https://` webseed (`ws`) / source (`xs`) is what makes a magnet Tor-routable.
//!
//! Scope (what these prove): the intake/sanitization policy only. They do NOT prove that
//! a download completes through Tor (needs a live Arti egress) or that the browser never
//! announces to a public tracker (needs a headless-browser network capture). Those layers
//! are tracked separately and require a Tor-connected host.

use shadowpeer::bridge::{SanitizedMagnet, sanitize_magnet_for_tor};

// Verbatim from the WebTorrent free-torrents list (public domain).
const SINTEL: &str = "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel&tr=udp%3A%2F%2Fexplodie.org%3A6969&tr=udp%3A%2F%2Ftracker.coppersurfer.tk%3A6969&tr=udp%3A%2F%2Ftracker.empire-js.us%3A1337&tr=udp%3A%2F%2Ftracker.leechers-paradise.org%3A6969&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337&tr=wss%3A%2F%2Ftracker.btorrent.xyz&tr=wss%3A%2F%2Ftracker.fastcast.nz&tr=wss%3A%2F%2Ftracker.openwebtorrent.com&ws=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2F&xs=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2Fsintel.torrent";

const BIG_BUCK_BUNNY: &str = "magnet:?xt=urn:btih:dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c&dn=Big+Buck+Bunny&tr=udp%3A%2F%2Fexplodie.org%3A6969&tr=udp%3A%2F%2Ftracker.coppersurfer.tk%3A6969&tr=udp%3A%2F%2Ftracker.empire-js.us%3A1337&tr=udp%3A%2F%2Ftracker.leechers-paradise.org%3A6969&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337&tr=wss%3A%2F%2Ftracker.btorrent.xyz&tr=wss%3A%2F%2Ftracker.fastcast.nz&tr=wss%3A%2F%2Ftracker.openwebtorrent.com&ws=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2F&xs=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2Fbig-buck-bunny.torrent";

fn accept(magnet: &str) -> SanitizedMagnet {
    sanitize_magnet_for_tor(magnet).expect("expected a Tor-compatible magnet to be accepted")
}

/// Every WebTorrent free-list magnet has 5 `udp://` trackers, 3 `wss://` trackers, and an
/// `https://` webseed + `xs` source. Sanitization must keep exactly the two https sources.
fn assert_webtorrent_shape(s: &SanitizedMagnet) {
    assert_eq!(s.dropped_udp_trackers, 5, "expected 5 udp trackers dropped");
    assert_eq!(
        s.dropped_unsupported_sources, 3,
        "expected 3 wss trackers dropped as unsupported"
    );
    assert_eq!(
        s.tor_compatible_sources, 2,
        "expected ws + xs https sources kept"
    );
    // Isolation invariant: no public-swarm announce endpoint survives sanitization.
    assert!(
        !s.magnet.contains("udp%3A"),
        "udp tracker survived: {}",
        s.magnet
    );
    assert!(
        !s.magnet.contains("wss%3A"),
        "wss tracker survived: {}",
        s.magnet
    );
    assert!(
        s.magnet.contains("ws=https%3A%2F%2Fwebtorrent.io"),
        "https webseed missing: {}",
        s.magnet
    );
}

#[test]
fn sintel_is_accepted_via_https_webseed() {
    let s = accept(SINTEL);
    assert_eq!(s.info_hash, "btih:08ada5a7a6183aae1e09d831df6748d566095a10");
    assert_webtorrent_shape(&s);
    assert_eq!(
        s.download_source,
        "https://webtorrent.io/torrents/sintel.torrent"
    );
    // Full sanitized-magnet snapshot: only xt, dn, and the two https sources remain.
    assert_eq!(
        s.magnet,
        "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel&ws=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2F&xs=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2Fsintel.torrent"
    );
}

#[test]
fn big_buck_bunny_is_accepted_via_https_webseed() {
    let s = accept(BIG_BUCK_BUNNY);
    assert_eq!(s.info_hash, "btih:dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c");
    assert_webtorrent_shape(&s);
    assert_eq!(
        s.download_source,
        "https://webtorrent.io/torrents/big-buck-bunny.torrent"
    );
}

/// Edge case: strip the https webseed/source from a real magnet and it must be refused.
/// A magnet reachable ONLY via `udp://` + `wss://` is not Tor-routable, so the shadow peer
/// must never attempt it — this is the guarantee that keeps browsers off the public swarm.
#[test]
fn same_torrent_without_https_source_is_refused() {
    let udp_and_wss_only = "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel&tr=udp%3A%2F%2Fexplodie.org%3A6969&tr=wss%3A%2F%2Ftracker.openwebtorrent.com";
    let err = sanitize_magnet_for_tor(udp_and_wss_only).unwrap_err();
    assert!(
        err.contains("no Tor-compatible discovery source"),
        "expected refusal, got: {err}"
    );
}
