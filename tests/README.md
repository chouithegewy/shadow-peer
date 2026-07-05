# ShadowPeer test layers

A privacy claim is only as good as the layer that proves it. These tests are staged from
"provable offline right now" to "needs a live Tor host" to "blocked on unbuilt features",
and each states exactly what it does and does **not** establish.

| Layer | Proves | Where it runs | Status |
|------|--------|---------------|--------|
| **1. Intake isolation** (`free_torrents_sanitize.rs`) | The bridge only accepts a magnet via a Tor-routable `https` webseed; it strips every `udp://` and `wss://` announce endpoint first, and refuses a magnet with no Tor-compatible source. | `cargo test` (offline) | ✅ passing |
| **2. Browser isolation** (`browser/`) | At runtime the *browser* only ever contacts the bridge's own origin — never a tracker/DHT/webseed host from the magnet. The client never joins the public swarm. | headless Chrome, offline | ✅ passing |
| **3. Tor-live download** (`live/`) | A real public-domain torrent downloads end-to-end over the Tor-routed webseed, is served over HTTP range, and the bridge makes **zero** direct (non-loopback) connections. | a Tor-connected host | ✍️ written, run on host |
| **4. Shadow-swarm peers** | Browsers exchange verified pieces as peers in the private swarm. | — | ⛔ blocked (M4 unbuilt) |

## Running them

```bash
# Layer 1 — pure logic, deterministic, offline
cargo test --test free_torrents_sanitize

# Layer 2 — needs google-chrome/chromium + node >= 22; boots the real bridge + a stub SOCKS
bash tests/browser/run.sh

# Layer 3 — RUN ON A TOR-CONNECTED HOST (e.g. chilos.dev); uses real Arti egress
bash tests/live/tor_smoke_test.sh          # BRIDGE_PORT, TIMEOUT_SECS, ARTI_BIN overridable
```

## Content

All tests use public-domain / Creative Commons torrents from the
[WebTorrent free-torrents list](https://github.com/webtorrent/webtorrent/blob/master/docs/free-torrents.md)
(Sintel, Big Buck Bunny — Blender open movies). Each carries an `https://webtorrent.io`
webseed, which is what survives sanitization and makes the torrent reachable over Tor.

## What is NOT proven yet

- **DNS.** Layer 3's covertness check watches TCP egress, not DNS. With `socks5://`, librqbit
  resolves tracker/webseed hostnames via the system resolver (see `src/bridge/torrent.rs`'s
  `socks_proxy_url` note). Closing this needs a Tor-only network namespace / Whonix, or a
  librqbit patch that accepts `socks5h`. Until then the "server traffic is covert" claim has
  a documented DNS gap.
- **The browser private swarm (layer 4).** The TURN/WebRTC piece exchange is unimplemented —
  only the transport-agnostic core in `src/overlay/` exists, and it is not wired to any
  signaling/transport. There is nothing to drive end-to-end, so no honest test can exist yet.
