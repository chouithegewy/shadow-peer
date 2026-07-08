# IP Visibility in the ShadowPeer UI — Design

**Date:** 2026-07-07
**Status:** Approved (pending spec review)

## Goal

Surface, in the web UI, the four distinct network identities involved in a
ShadowPeer session so a user can see exactly who sees what:

1. **You → coordinator** — the IP the coordinator observes for the browser client.
2. **Shadow peer → public swarm** — the Tor exit IP each server-side shadow peer
   appears as to the public BitTorrent swarm (the "shadow IP").
3. **Browser swarm** — the WebRTC peers the browser is connected to.
4. **What the swarm sees of you** — the reflexive/relay address other WebRTC peers
   actually reach this browser at.

## Background

The bridge is both the coordinator/signaling server and a torrent peer: each job
launches `shadow_peers_per_job` worker(s) (`src/bridge/job.rs`), each a real
BitTorrent client (librqbit `Session`, `src/bridge/torrent.rs`) whose swarm traffic
is forced through the local Tor SOCKS proxy (`socks5h://`, DHT/UPnP disabled). To
the public swarm the server presents as a Tor exit IP, never chilos.dev's real
address. Browsers never touch the public swarm — they exchange pieces over
TURN-relayed WebRTC with the server's shadow peer.

## Design

### Component 1 — Client IP (`GET /api/whoami`)

New auth-gated route returning the coordinator's view of the caller.

**Production nuance (must-fix):** chilos.dev terminates TLS behind a reverse proxy,
so `ConnectInfo<SocketAddr>` at the bridge is the proxy's loopback address, not the
real client. `whoami` must derive the client IP from a trusted header when present,
falling back to `ConnectInfo` otherwise.

**Header precedence (single trusted proxy):** with one appending reverse proxy
(nginx `$proxy_add_x_forwarded_for`), the client can put anything in the *leftmost*
`X-Forwarded-For` entry — only the value the proxy itself appends (the **rightmost**
entry) and `X-Real-IP` (set by the proxy to `$remote_addr`) are trustworthy.
Resolution order is therefore: **`X-Real-IP` → rightmost `X-Forwarded-For` entry →
socket**. Trusting the leftmost entry would let a client spoof its way into a fresh
rate-limit bucket per request, defeating the `/api/auth` brute-force protection — so
it is explicitly avoided.

**Shared helper + rate-limiter fix (folded in):** introduce one
`client_ip(headers, connect_info) -> (IpAddr, Source)` helper. Route both `whoami`
**and the existing rate limiter** (`create_job`, `mint_auth_token`) through it, so
rate limiting buckets by real client IP instead of collapsing every proxied request
into the proxy's single IP. Header trust is controlled by a new
`BRIDGE_TRUST_FORWARDED_FOR` flag (default off; on when behind the known proxy) to
avoid client spoofing when the bridge is directly exposed.

Response shape:
```json
{ "clientIp": "203.0.113.7", "via": "x-forwarded-for" }
```
`via` ∈ {`x-forwarded-for`, `x-real-ip`, `socket`}.

### Component 2 — Shadow/Tor-exit IP (per-worker, periodic)

New module `src/bridge/exit_ip.rs`.

- **Probe:** `GET https://check.torproject.org/api/ip` through the worker's SOCKS
  proxy (reqwest client pinned to `socks5h://<socks_addr>`), parsing the JSON
  `{ "IsTor": bool, "IP": "…" }`.
- **Granularity:** per shadow worker (best-effort — Tor multiplexes circuits, so the
  probe's exit approximates the worker's).
- **Schedule:** probe on worker start, then re-probe every
  `BRIDGE_EXIT_IP_REFRESH_SECS` (**default 300 = 5 min**) while the worker runs.
- **Storage:** `{ exitIp: String, isTor: bool, checkedAt: u64 }` on the worker's
  scheduler record, surfaced per-worker in `worker_status` / the job snapshot JSON.
- **Failure handling:** non-fatal; record stays `None` → UI shows "unknown".
- **Kill switch:** `BRIDGE_DISABLE_EXIT_IP_PROBE=1` disables all probing (no extra
  egress).

### Component 3 — Frontend "Network" panel (`index.html`, `#details`)

A new subsection rendering four groups, gracefully degrading to "unknown/unavailable"
per source:

- **You → coordinator:** value from `/api/whoami`.
- **Shadow peer(s) → public swarm:** exit IP(s) from the job snapshot, each with a
  "Tor ✓ / ✗" badge and a last-checked relative age.
- **Browser swarm:** enumerate the existing `connections` map — `peerId` +
  `RTCPeerConnection.connectionState`.
- **What the swarm sees of you:** from each `RTCPeerConnection.getStats()`, the
  `srflx` (STUN server-reflexive public IP) and `relay` (TURN) candidate addresses.

No new frontend dependencies; uses existing fetch/WebRTC plumbing.

## Data Flow

```
Browser ──GET /api/whoami──────────────▶ bridge: client_ip(headers, conn) ──▶ {clientIp, via}
Browser ──GET /api/jobs/{id}───────────▶ bridge: snapshot incl. per-worker {exitIp,isTor,checkedAt}
worker start/tick ──socks5h──▶ check.torproject.org/api/ip ──▶ stored on worker record
Browser: pc.getStats() (local) ────────▶ srflx/relay candidate addresses
```

## Configuration (new env vars)

| Var | Default | Purpose |
|-----|---------|---------|
| `BRIDGE_TRUST_FORWARDED_FOR` | off | Trust `X-Forwarded-For`/`X-Real-IP` for client IP + rate limiting |
| `BRIDGE_EXIT_IP_REFRESH_SECS` | 300 | Exit-IP re-probe interval |
| `BRIDGE_DISABLE_EXIT_IP_PROBE` | off | Disable exit-IP probing entirely |

## Testing

- **`client_ip` helper:** unit tests for XFF present/absent, X-Real-IP, multiple XFF
  hops (leftmost untrusted vs rightmost), trust flag off → always socket.
- **Rate limiter:** two requests with distinct XFF behind the same socket IP get
  separate buckets when trust is on; share a bucket when off.
- **`exit_ip` parse:** unit test parsing the check.torproject.org JSON, incl.
  `IsTor:false` and malformed bodies → `None`.
- **`whoami` route:** integration test asserting `via`/`clientIp` for XFF and socket
  cases.
- **Frontend:** manual verification via `/run` against a live job (getStats candidate
  enumeration, graceful "unknown" when TURN absent).

## Out of Scope

- Historical/geo enrichment of IPs.
- Displaying other browser peers' real IPs (privacy — only relayed/reflexive
  addresses are shown, which is what the swarm already sees).
- Per-stream (sub-worker) circuit attribution beyond the best-effort per-worker probe.

## Security / Privacy Notes

- Forwarded headers are only trusted when `BRIDGE_TRUST_FORWARDED_FOR` is set, so a
  directly-exposed bridge cannot be spoofed into mis-bucketing rate limits or
  reporting a forged client IP. Even when trusted, only proxy-controlled values are
  used (`X-Real-IP`, then the rightmost `X-Forwarded-For` entry the proxy appended),
  so a client cannot spoof a forwarded header to evade rate limiting.
- Exit-IP probing adds egress to `check.torproject.org` over Tor; disablable.
- The panel never reveals another browser peer's real IP — only `srflx`/`relay`
  addresses, which peers already exchange to connect.
