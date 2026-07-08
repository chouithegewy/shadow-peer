# Project: ShadowPeer Browser Verified Cache & Swarm (M3 & M4)

## Architecture
The system consists of the Rust Bridge, the client main thread (`index.html`), the Web Worker (`piece-worker.js`), and other browser peers forming a swarm.

### M3: Browser Verified Cache
The browser downloads pieces from the bridge, verifies them via WASM, caches them in OPFS, and plays them via MSE.

### M4: Private Browser Swarm
P2P WebRTC DataChannel piece exchange using relay-only TURN connections orchestrated by coordinator SSE signaling.

```
                  ┌────────────────────────────────────────┐
                  │              Rust Bridge               │
                  │  (SSE /events & POST /signal Router)   │
                  └──────────▲──────────────────▲──────────┘
                             │ (Signaling/SSE)  │
             GET /events &   │                  │ GET /events &
             POST /signal    │                  │ POST /signal
                             ▼                  ▼
                     ┌───────────────┐  WebRTC  ┌───────────────┐
                     │    Browser    │◄────────►│    Browser    │
                     │    Peer A     │  (Data   │    Peer B     │
                     │ (OPFS Cache)  │ Channel) │ (OPFS Cache)  │
                     └───────────────┘          └───────────────┘
```

## Code Layout
- `index.html` — User interface and main thread coordination logic. Handles Media Source Extensions, OPFS reading, WebRTC connection establishment, and worker dispatching.
- `piece-worker.js` — Web Worker script. Downloads pieces (from coordinator or WebRTC inputs), runs WASM verifier, and writes to OPFS.
- `pkg/` — Wasm bindings for the verifier.
- `src/bridge/http.rs` — Axum HTTP server routing and handlers (includes jobs, events, signals).
- `src/bridge/job.rs` — Job structures, coordinator state, and SSE client registration/broadcast.
- `tests/browser/piece_cache.mjs` — CDP E2E test verifying OPFS caching and MSE playback.
- `tests/browser/swarm_test.mjs` — CDP E2E test verifying dual-browser context WebRTC swarming.
- `tests/browser/run.sh` — Test runner script starting coturn, bridge, and browser tests.

## Milestones
| # | Name | Scope | Dependencies | Status |
|---|---|---|---|---|
| 1 | M3.1: Architecture & Contracts | Design overall layout, create scope docs. | None | DONE |
| 2 | M3.2: E2E Test Suite Development | Create `piece_cache.mjs` and update `run.sh`. | M3.1 | DONE |
| 3 | M3.3: Web Worker OPFS Storage | Implement `piece-worker.js` for range fetch and WASM verifier. | M3.2 | DONE |
| 4 | M3.4: MSE Playback & Transmuxing | Update `index.html` for MSE and worker integration. | M3.3 | DONE |
| 5 | M3.5: Integration & Verification | Run all tests and audit integrity. | M3.4 | DONE |
| 6 | M4.1: Architecture & Interface Contracts | Design WebRTC signaling, SSE events, and update `PROJECT.md`. | M3.5 | DONE |
| 7 | M4.2: E2E Test Suite & Coturn Setup | Update `run.sh` to start coturn; create `swarm_test.mjs`. | M4.1 | DONE |
| 8 | M4.3: Bridge Signaling Endpoints | Implement `GET /events` and `POST /signal` in coordinator. | M4.2 | DONE |
| 9 | M4.4: WebRTC Peer Connections | Implement client WebRTC relay connections and binary piece transfer. | M4.3 | DONE |
| 10| M4.5: Integration & Verification | Verify E2E swarm test, audit integrity, ensure zero regressions. | M4.4 | DONE |
| 11| M5.1: Practical Shadow Peer Scaling | Multiple shadow workers per job with scheduler capacity tracking. | M2 | DONE |
| 12| M5.2: Advanced Browser Shadow Mode | Explicit browser peer registration and one shadow worker per registered browser peer when capacity allows. | M5.1 | DONE |
| 13| M5.3: Production Worker Backend Gate | qBittorrent backend requires production config at startup; unimplemented libtorrent backend is rejected. | M5.1 | DONE |
| 14| M6.1: Netns Egress Profile | `tor-socks-netns` profile fails closed when a default route is visible. | M5.1 | DONE |
| 15| M6.2: Ops Health & Metrics | `/health` includes egress/TURN/workers/rate limits; `/metrics` exposes text metrics. | M6.1 | DONE |
| 16| M6.3: Cache & Log Hardening | Private cache permissions and expanded sensitive event scrubbing. | M6.1 | DONE |

## Interface Contracts
### Main Thread ↔ Web Worker (`piece-worker.js`)
- **Main → Worker**:
  - `INIT` message: `{ type: "INIT", jobId, totalLength, pieceLength, pieceHashes }`
  - `FETCH_PIECE` message: `{ type: "FETCH_PIECE", index, start, end }`
  - `WRITE_PIECE` message: `{ type: "WRITE_PIECE", index, data }` (data is Uint8Array)
  - `CLOSE` message: `{ type: "CLOSE" }`
- **Worker → Main**:
  - `READY` message: `{ type: "READY" }`
  - `PIECE_SUCCESS` message: `{ type: "PIECE_SUCCESS", index }`
  - `PIECE_ERROR` message: `{ type: "PIECE_ERROR", index, error }`
  - `CLOSED` message: `{ type: "CLOSED" }`

### SSE Events (`GET /api/jobs/{job_id}/events`)
Sent with standard event stream format:
- `event: state-changed`, `data: { type: "stateChanged", data: { state: "..." } }`
- `event: peer-update`, `data: { type: "peerUpdate", data: { peerId: "...", pieces: [number] } }`
- `event: peer-left`, `data: { type: "peerLeft", data: { peerId: "..." } }`
- `event: signal`, `data: { type: "signal", data: { sender: "...", target: "...", signal: {...} } }`

### Signaling Endpoint (`POST /api/jobs/{job_id}/signal`)
Request body:
```json
{
  "sender": "string",
  "target": "string",
  "signal": {}
}
```

### Browser Peer Registration (`POST /api/jobs/{job_id}/browser-peers`)
Request body:
```json
{
  "peerId": "browser-peer-id"
}
```

First registration returns `201 Created`; re-registering the same peer returns `200 OK`.
The response includes `jobId`, `peerId`, `advancedMode`, `allocationState`,
`shadowWorkerId`, `browserShadowPeerCount`, and `maxBrowserShadowPeersPerJob`.

### Ops Endpoints
- `GET /health` returns coordinator, egress, TURN, worker-capacity, and rate-limit status.
- `GET /metrics` returns Prometheus-style text metrics for bridge health, egress checks,
  TURN checks, worker capacity, and rate limiting. When `BRIDGE_AUTH_TOKEN` is set,
  `/metrics` requires the same bearer token as other protected endpoints.

### DataChannel Protocol
- DataChannel payloads are binary `Envelope` messages encoded by
  `src/overlay/protocol.rs` and exposed to the browser through the WASM
  `WasmOverlayProtocol` binding.
- Piece requests use `OverlayMessage::Request { piece, offset, length }`.
- Piece responses use `OverlayMessage::Block { piece, offset, data }`.
- Incoming messages are decoded and validated against the job `PiecePolicy` before the
  browser reads from or writes to OPFS.
