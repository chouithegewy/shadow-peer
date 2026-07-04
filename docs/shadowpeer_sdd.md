# ShadowPeer Software Design Document

Status: Draft v0.1

Sources:

- [shadowpeer_architecture.md](../shadowpeer_architecture.md)
- [ShadowPeer SRD](shadowpeer_srd.md)

## 1. Design Goal

ShadowPeer separates public BitTorrent participation from browser playback and browser-to-browser sharing. Server-side shadow peers acquire torrent data through controlled egress. Browsers join only a private overlay where pieces are identified by trusted torrent metadata and accepted only after hash verification.

## 2. Target Architecture

```text
Browser Client
  | HTTPS API
  | WebRTC signaling
  v
Coordinator
  | worker control
  | torrent metadata
  | piece ownership maps
  v
Shadow Peer Worker(s)
  | VPN or Tor/VPN egress
  v
Public BitTorrent Swarm

Browser Client <-> TURN/TURNS relay <-> Browser Client
```

Design boundaries:

- The coordinator is a control plane. It does not perform public swarm traffic.
- Shadow peer workers are the only components that contact public trackers, DHT, or BitTorrent peers.
- Browsers receive metadata and verified data paths, not public swarm permissions.
- TURN is the only browser-to-browser transport path.

## 3. Current Implementation Snapshot

Current code is an M1-style local bridge under the `shadowpeer` crate:

- [src/bin/bridge.rs](../src/bin/bridge.rs): native-only CLI entry point for checks, magnet sanitization, and local HTTP server startup.
- [src/bridge/config.rs](../src/bridge/config.rs): bridge config and safety validation.
- [src/bridge/proxy.rs](../src/bridge/proxy.rs): Arti SOCKS startup and reachability checks.
- [src/bridge/magnet.rs](../src/bridge/magnet.rs): required `xt` validation plus Tor-compatible source sanitization.
- [src/bridge/job.rs](../src/bridge/job.rs): in-memory job state and worker dispatch.
- [src/bridge/worker.rs](../src/bridge/worker.rs): `ShadowPeerWorker` boundary and current `rqbit` worker implementation.
- [src/bridge/torrent.rs](../src/bridge/torrent.rs): `librqbit` download path with DHT/UPnP disabled.
- [src/bridge/http.rs](../src/bridge/http.rs): Axum/Tokio HTTP API and media routing.
- [src/bridge/media.rs](../src/bridge/media.rs): streamed HTTP range media responses.
- [index.html](../index.html): browser player UI for creating a job, polling status, and playing `/media/<job-id>`.
- [src/lib.rs](../src/lib.rs): wasm endpoint race demo plus non-wasm bridge module export.

This implementation is useful as the first playback and proxying slice. It is not yet the full ShadowPeer coordinator, worker fleet, TURN signaling service, or browser private swarm.

## 4. Component Design

### 4.1 Browser Client

Responsibilities:

- Authenticate with coordinator.
- Create or join a job.
- Fetch torrent metadata and media readiness.
- Play media through HTTP range initially.
- Later, maintain verified OPFS/IndexedDB piece cache.
- Later, join TURN-only WebRTC DataChannels with other browser peers.

Major modules:

- Job API client.
- Media player controller.
- Piece store.
- Piece verifier.
- WebRTC signaling client.
- Overlay peer manager.
- Sender scoring and ban list.

### 4.2 Coordinator

Responsibilities:

- Authenticate users and authorize job access.
- Accept and sanitize magnet/torrent inputs.
- Track job lifecycle.
- Persist torrent metadata, piece hashes, file layout, and selected file ranges.
- Track piece ownership across workers and browser peers.
- Allocate shadow peer workers.
- Issue short-lived TURN credentials.
- Relay WebRTC offers, answers, and ICE candidates after scrubbing and authorization.

Suggested internal modules:

- `auth`: session and access policy.
- `jobs`: job state machine and API.
- `metadata`: torrent metadata store.
- `pieces`: ownership map and availability indexes.
- `signaling`: WebRTC signaling sessions.
- `turn`: credential minting.
- `workers`: worker scheduling and health.
- `media`: range/HLS/MSE manifest coordination.
- `retention`: TTL cleanup and cache policy.

### 4.3 Shadow Peer Worker

Responsibilities:

- Run isolated torrent sessions.
- Use unique peer IDs per isolation unit.
- Fetch metadata and pieces from public swarm.
- Verify torrent pieces.
- Report availability and progress to coordinator.
- Write to a dedicated cache directory.
- Stop and clean up on cancellation, TTL expiry, or policy failure.

Initial implementation option:

- Use qBittorrent or libtorrent-rasterbar behind a worker adapter.
- Continue using `librqbit` for local experimentation where its proxy and feature set are sufficient.

Isolation options:

- Process isolation for local development.
- Network namespace or container with VPN-bound routing for performance profile.
- VM or Whonix workstation/gateway chain for hardened profile.

### 4.4 TURN Service

Responsibilities:

- Relay browser-to-browser WebRTC traffic.
- Accept short-lived credentials only.
- Disable or avoid public STUN exposure for browser clients.
- Emit bandwidth and health metrics without persisting sensitive identifiers.

### 4.5 Media Pipeline

Responsibilities:

- Serve verified media through HTTP range in the baseline path.
- Generate HLS or fragmented MP4 only when needed.
- Remux browser-compatible codecs without full transcode when possible.
- Transcode unsupported formats only when enabled by policy.
- Feed MSE from verified browser pieces in later phases.

## 5. Job State Machine

```text
created
  -> queued
  -> acquiring_metadata
  -> downloading
  -> ready

created|queued|acquiring_metadata|downloading
  -> canceled

queued|acquiring_metadata|downloading|ready
  -> expired

acquiring_metadata|downloading
  -> failed
```

State notes:

- `created`: request accepted, auth complete, source not yet assigned.
- `queued`: waiting for worker capacity.
- `acquiring_metadata`: worker is resolving torrent metadata.
- `downloading`: worker is acquiring selected pieces/files.
- `ready`: media or pieces are available to authorized browsers.
- `failed`: unrecoverable worker, validation, or media failure.
- `canceled`: user or operator stopped the job.
- `expired`: TTL cleanup has started or completed.

Current MVP states are `queued`, `downloading`, `ready`, and `failed`.

## 6. API Surface Draft

HTTP API:

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/health` | Coordinator health and dependency status |
| `POST` | `/api/jobs` | Create job from magnet or torrent metadata |
| `GET` | `/api/jobs` | List authorized jobs |
| `GET` | `/api/jobs/{job_id}` | Read job state |
| `DELETE` | `/api/jobs/{job_id}` | Cancel job and schedule cleanup |
| `GET` | `/api/jobs/{job_id}/metadata` | Fetch sanitized torrent metadata |
| `GET` | `/api/jobs/{job_id}/pieces` | Fetch piece availability summary |
| `POST` | `/api/jobs/{job_id}/pieces/have` | Report verified browser pieces |
| `POST` | `/api/jobs/{job_id}/signal` | Submit WebRTC offer/answer/candidate |
| `GET` | `/media/{job_id}` | HTTP range playback for selected media |

Current MVP implements `GET /`, `GET /health`, `POST /api/jobs`, `GET /api/jobs`, `GET /api/jobs/{job_id}`, and `GET /media/{job_id}`.

## 7. Data Model Draft

`Job`:

- `id`
- `owner_id`
- `source_hash`
- `state`
- `created_at`
- `updated_at`
- `expires_at`
- `selected_files`
- `egress_profile`
- `error_code`
- `error_message`

`TorrentMetadata`:

- `job_id`
- `info_hash`
- `name`
- `piece_length`
- `piece_hashes`
- `files`
- `trackers_sanitized`
- `web_seeds`

`PieceAvailability`:

- `job_id`
- `piece_index`
- `verified_by_worker`
- `browser_peer_count`
- `last_seen_at`

`BrowserPeer`:

- `overlay_peer_id`
- `user_id`
- `job_id`
- `session_id`
- `piece_bitfield`
- `score`
- `banned_until`

`ShadowPeerWorker`:

- `worker_id`
- `job_id`
- `peer_id`
- `state`
- `egress_profile`
- `cache_path`
- `last_heartbeat_at`

## 8. Browser Overlay Protocol

Transport:

- WebRTC RTCDataChannel.
- ICE policy is relay-only.
- TURN credentials are short lived.
- Public STUN is not configured.

Message envelope:

```json
{
  "type": "request",
  "jobId": "job_123",
  "messageId": "msg_456",
  "payload": {}
}
```

Messages:

| Type | Payload | Notes |
| --- | --- | --- |
| `bitfield` | `{ "pieces": "<encoded-bitset>" }` | Sent after channel open and on resync |
| `have` | `{ "piece": 42 }` | Sent after local hash verification |
| `want` | `{ "pieces": [40, 41, 42] }` | Advisory interest message |
| `request` | `{ "piece": 42, "offset": 0, "length": 16384 }` | Must fit policy limits |
| `block` | `{ "piece": 42, "offset": 0, "bytes": "<binary-or-reference>" }` | Accepted only for requested ranges |
| `cancel` | `{ "piece": 42, "offset": 0, "length": 16384 }` | Cancels in-flight request |
| `error` | `{ "code": "invalid_piece", "message": "..." }` | Must avoid sensitive detail |

Verification rules:

- Blocks are assembled into a piece buffer.
- A piece is marked `have` only after its hash matches trusted torrent metadata.
- Invalid pieces reduce sender score and may trigger a ban.
- Oversized, unsolicited, unknown, or out-of-range blocks are dropped.

## 9. Worker Control Protocol

Coordinator-to-worker commands:

- `start_job`
- `pause_job`
- `resume_job`
- `cancel_job`
- `set_priority`
- `cleanup_job`
- `health_check`

Worker-to-coordinator events:

- `worker_ready`
- `metadata_acquired`
- `piece_verified`
- `file_ready`
- `progress`
- `warning`
- `failed`
- `stopped`

Transport options:

- Local process API for M1/M2.
- HTTP or gRPC over a private network for worker fleets.
- Queue-backed command channel if worker provisioning becomes asynchronous.

## 10. Storage Design

Development:

- Local cache directory under `target/bridge-cache`.
- In-memory job state.
- Local browser storage as implementation evolves.

Production target:

- Durable database for job, metadata, worker, and peer state.
- Object or filesystem cache for verified pieces/media.
- Ephemeral or encrypted worker cache directories.
- TTL cleanup process for expired jobs and orphaned worker data.

Browser:

- OPFS preferred for larger piece storage.
- IndexedDB fallback for metadata and smaller data.
- Quota handling must degrade gracefully.

## 11. Security Design

Controls:

- Auth required for all job, media, signaling, and piece APIs.
- No browser public tracker or DHT access.
- Relay-only ICE with no public STUN.
- Short-lived TURN credentials.
- Worker egress constrained by VPN or hardened Tor/VPN routing.
- Kill switch required for worker egress profiles.
- Sanitized logs for magnets, ICE candidates, TURN credentials, and client network identifiers.
- Cache TTL cleanup and optional encryption.
- Rate limits on job creation, signaling, media reads, and piece messages.

Failure behavior:

- If worker egress policy cannot be verified, workers do not start.
- If TURN credentials cannot be issued, private swarm join fails without falling back to direct ICE.
- If metadata cannot be trusted, browsers do not exchange pieces for that job.

## 12. Deployment Profiles

Performance profile:

```text
shadow peer worker -> VPN-bound route -> public swarm
browser peers -> TURN/TURNS -> browser peers
```

Hardened profile:

```text
shadow peer worker VM -> Whonix -> Tor -> OpenVPN/TCP -> VPN exit -> public swarm
browser peers -> TURN/TURNS -> browser peers
```

Local MVP profile:

```text
bridge binary -> Arti SOCKS -> compatible torrent sources
browser -> localhost HTTP range media
```

## 13. Implementation Phases

Phase 1 - Local bridge hardening:

- Keep magnet sanitization and HTTP range playback.
- Add clearer bridge README or operator docs.
- Add tests for range serving, magnet validation, and config safety.
- Consider replacing the hand-rolled HTTP server before remote deployment.

Phase 2 - Coordinator extraction:

- Split job state, API routing, torrent control, and media serving into explicit modules.
- Add durable job and metadata storage.
- Add auth and rate limits.

Phase 3 - Worker adapter:

- Introduce a worker trait or service boundary.
- Add qBittorrent/libtorrent-rasterbar adapter.
- Add worker heartbeat and progress events.
- Add egress policy checks.

Phase 4 - Browser verified cache:

- Add torrent metadata endpoint.
- Implement browser piece store.
- Verify pieces in browser before marking availability.

Phase 5 - Private swarm:

- Add TURN credential issuance.
- Add WebRTC signaling.
- Implement DataChannel protocol and peer scoring.
- Connect piece availability maps to browser scheduling.

Phase 6 - Media pipeline:

- Add HLS or MSE playback from verified pieces.
- Add remux/transcode pipeline for unsupported media.

Phase 7 - Hardened deployment:

- Add network namespace, VM, or Whonix worker profile.
- Add kill switch validation tests.
- Add production observability and cleanup automation.

## 14. Test Strategy

Unit tests:

- Magnet sanitization.
- Range parsing and response behavior.
- Job state transitions.
- Piece request validation.
- Piece hash verification.
- Sender scoring and ban thresholds.

Integration tests:

- Job creation through media readiness.
- Worker failure and retry behavior.
- HTTP range playback.
- TURN-only signaling without host or srflx candidates.
- Cache TTL cleanup.

Security tests:

- Browser bundle contains no public tracker/DHT client.
- Coordinator rejects public ICE fallback.
- Worker fails closed when egress route is unavailable.
- Logs exclude raw ICE candidates, TURN credentials, and unsanitized magnets.

## 15. Design Risks

- TURN-only relay bandwidth can dominate operating cost.
- Whonix plus Tor plus VPN will be slow and fragile for streaming.
- Per-browser shadow peers are expensive and may appear as duplicate swarm identities.
- Browser codec support will cause playback failures unless remux/transcode is available.
- Coordinating ICE, TURN, piece scheduling, worker priority, and playback buffering is complex.

## 16. Open Design Decisions

- Coordinator web framework and persistence backend.
- Worker adapter choice for the first non-MVP implementation.
- TURN deployment target and credential API.
- Binary versus JSON encoding for DataChannel piece messages.
- OPFS-only versus OPFS with IndexedDB fallback.
- Default retention and cache encryption policy.
- Exact policy for shadow-peer-per-browser mode.
