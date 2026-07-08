# ShadowPeer test layers

A privacy claim is only as good as the layer that proves it. These tests are staged from
"provable offline right now" to "needs a live Tor host" to "blocked on unbuilt features",
and each states exactly what it does and does **not** establish.

| Layer | Proves | Where it runs | Status |
|------|--------|---------------|--------|
| **1. Intake isolation** (`free_torrents_sanitize.rs`) | The bridge accepts magnets with supported discovery sources, keeps `udp://` trackers, strips browser-native `wss://` trackers, and prefers an `https` `xs`/webseed when present. | `cargo test` (offline) | ✅ passing |
| **2. Browser isolation** (`browser/`) | At runtime the *browser* only ever contacts the bridge's own origin — never a tracker/DHT/webseed host from the magnet. The client never joins the public swarm. | headless Chrome, offline | ✅ passing |
| **3. Tor-live download** (`live/`) | A real public-domain torrent downloads end-to-end over the Tor-routed webseed, is served over HTTP range, and the bridge makes **zero** direct (non-loopback) connections. | a Tor-connected host | ✍️ written; hardened via netns_tor.sh |
| **4. Shadow-swarm peers** | Browsers exchange verified pieces as peers in the private swarm through the Rust overlay protocol compiled to WASM. | headless Chrome, offline | ✅ browser-runner coverage |

## Running them

```bash
# Layer 1 — pure logic, deterministic, offline
cargo test --test free_torrents_sanitize

# Layer 2 — needs google-chrome/chromium + node >= 22; boots the real bridge + a stub SOCKS
bash tests/browser/run.sh

# Layer 3 — RUN ON A TOR-CONNECTED HOST (e.g. chilos.dev); uses real Arti egress
bash tests/live/tor_smoke_test.sh          # BRIDGE_PORT, TIMEOUT_SECS, ARTI_BIN overridable
```

## Hardened Layer-3 — inside the Tor-only namespace

`tests/live/netns_tor.sh` runs the bridge (or the smoke test) inside a network
namespace whose only egress is Tor, turning Layer-3's happy-path covertness into
an enforced no-leak guarantee. Needs root + a Tor backend + live Tor reachability
(a Tor host, e.g. chilos.dev). Offline contract check (no root):
`bash tests/live/netns_tor_offline_test.sh`.

    sudo tests/live/netns_tor.sh up          # routeless netns + host Tor backend (SOCKS+DNS)
    sudo tests/live/netns_tor.sh status      # asserts: no default route; direct TCP+DNS
                                             # blocked; SOCKS reachable; egress IsTor=true
    sudo tests/live/netns_tor.sh exec -- \
         env BRIDGE_SKIP_ARTI_START=1 BRIDGE_EGRESS_PROFILE=tor-socks-netns \
             tests/live/tor_smoke_test.sh
    sudo tests/live/netns_tor.sh down

The default backend is Arti. On Debian-style hosts without Arti, install `tor` and run
with `SP_TOR_BACKEND=tor`; the harness will expose the same SOCKS and DNS ports on the
host veth.

## Content

All tests use public-domain / Creative Commons torrents from the
[WebTorrent free-torrents list](https://github.com/webtorrent/webtorrent/blob/master/docs/free-torrents.md)
(Sintel, Big Buck Bunny — Blender open movies). Each carries an `https://webtorrent.io`
webseed, which the bridge prefers for metadata/webseed downloads when available; UDP
trackers are retained by policy.

## What is NOT proven yet

- **DNS.** Layer 3's covertness check watches TCP egress, not DNS. With `socks5://`, librqbit
  resolves tracker/webseed hostnames via the system resolver (see `src/bridge/torrent.rs`'s
  `socks_proxy_url` note). A bare `tor_smoke_test.sh` run still has this gap; running it under
  `netns_tor.sh` (see Hardened Layer-3) closes it — DNS is forced through Arti's DNS port, and
  no other route exists — so the covertness claim holds inside the namespace.
- **Runtime peer scoring.** The browser private swarm uses the Rust overlay codec through
  WASM for DataChannel request/block traffic, but invalid-piece scoring and peer bans from
  `src/overlay/score.rs` are still not wired into a runtime peer manager.
