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
- [src/bridge/auth.rs](../src/bridge/auth.rs): optional shared-secret bearer-token helper logic for the local bridge.
- [src/bridge/ratelimit.rs](../src/bridge/ratelimit.rs): per-IP sliding-window limiter for job creation.
- [src/bridge/job.rs](../src/bridge/job.rs): in-memory job state, cancellation, TTL expiry, sanitized/acquired metadata views, media-level piece availability, and worker dispatch.
- [src/bridge/worker.rs](../src/bridge/worker.rs): `ShadowPeerWorker` boundary and current `rqbit` worker implementation.
- [src/bridge/torrent.rs](../src/bridge/torrent.rs): `librqbit` download path with DHT/UPnP disabled plus webseed verification helpers.
- [src/bridge/http.rs](../src/bridge/http.rs): Axum/Tokio HTTP API, optional auth middleware, rate-limit hook, and media routing.
- [src/bridge/media.rs](../src/bridge/media.rs): streamed HTTP range media responses.
- [index.html](../index.html): browser player UI for creating a job, polling status, and playing `/media/<job-id>`.
- [src/overlay/](../src/overlay): pure overlay core for bitfields, binary piece protocol, piece verification, sender scoring, job state transitions, and TURN credential mint/verify.
- [src/lib.rs](../src/lib.rs): wasm endpoint race demo, non-wasm bridge export, and overlay module export.

This implementation is useful as the first playback/proxying slice, most of the local
coordinator baseline, and the transport-agnostic overlay core. It is not yet a durable
coordinator, worker fleet, TURN signaling service, deployed TURN relay, browser private
swarm, browser verified cache, or production media pipeline.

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

- Use qBittorrent behind a worker adapter for the production backend.
- Continue using `librqbit` for local experimentation where its proxy and feature set are sufficient.
- Keep libtorrent-rasterbar as a future alternate adapter.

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

Current bridge states are `queued`, `acquiring_metadata`, `downloading`, `ready`,
`failed`, `canceled`, and `expired`. The pure overlay state machine also models
`created`, but the bridge does not persist or expose a `created` state before queueing.

## 6. API Surface Draft

HTTP API:

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/health` | Coordinator health and dependency status |
| `GET` | `/metrics` | Prometheus-style bridge metrics |
| `POST` | `/api/jobs` | Create job from magnet or torrent metadata |
| `GET` | `/api/jobs` | List authorized jobs |
| `GET` | `/api/jobs/{job_id}` | Read job state |
| `DELETE` | `/api/jobs/{job_id}` | Cancel job and schedule cleanup |
| `GET` | `/api/jobs/{job_id}/metadata` | Fetch sanitized torrent metadata |
| `GET` | `/api/jobs/{job_id}/pieces` | Fetch piece availability summary |
| `POST` | `/api/jobs/{job_id}/browser-peers` | Register a browser peer |
| `POST` | `/api/jobs/{job_id}/pieces/have` | Report verified browser pieces |
| `GET` | `/api/jobs/{job_id}/events` | Subscribe to job and signaling events |
| `POST` | `/api/jobs/{job_id}/signal` | Submit WebRTC offer/answer/candidate |
| `GET` | `/api/workers` | Inspect worker scheduler snapshots |
| `GET` | `/media/{job_id}` | HTTP range playback for selected media |

Current MVP implements `GET /`, `GET /health`, `POST /api/auth`, `POST /api/jobs`,
`GET /api/jobs`, `GET /api/jobs/{job_id}`, `DELETE /api/jobs/{job_id}`,
`GET /api/jobs/{job_id}/metadata`, `GET /api/jobs/{job_id}/pieces`,
`POST /api/jobs/{job_id}/browser-peers`, `POST /api/jobs/{job_id}/pieces/have`,
`GET /api/jobs/{job_id}/events`, `POST /api/jobs/{job_id}/signal`,
`GET /api/workers`, worker control endpoints, `GET /metrics`, and `GET /media/{job_id}`.
`POST /api/jobs` returns `201 Created` on accepted jobs.
The metadata endpoint exposes sanitized source metadata and can expose acquired torrent
name, piece length, piece hashes, and files after worker completion. The pieces endpoint
reports media-level worker availability and browser peer records; durable per-piece ownership
maps are still future work. `POST /api/auth` is a local bridge helper for shared-secret
token minting. The signaling endpoints are bridge control-plane endpoints; full browser
relay-only ICE and DataChannel exchange remain future work.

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

The current pure implementation uses a compact binary envelope instead of the earlier JSON
sketch. This resolves the binary-versus-JSON open decision for the wire core while leaving
browser API ergonomics open. The envelope is:

```text
str job_id | str message_id | u8 message_type | type-specific payload
```

Strings are `u16` length-prefixed UTF-8. Integers are big-endian. `block` payloads carry
raw bytes, avoiding base64 overhead.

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

Current implementation status:

- `src/overlay/protocol.rs` defines the message model, binary codec, and per-job policy validation.
- `src/overlay/verify.rs` assembles blocks and verifies complete pieces against trusted SHA-1 hashes.
- `src/overlay/score.rs` tracks peer score and ban windows.
- Runtime WebRTC transport, signaling, in-flight request tracking, completed-cancel rejection,
  browser storage, and coordinator piece ownership wiring are not implemented.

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

Current implementation status:

- The bridge has only a local in-process trait, `ShadowPeerWorker::run`.
- `start_job` is represented by spawning a local worker thread.
- `cancel_job` is represented by setting a cancellation flag.
- `pause_job`, `resume_job`, `set_priority`, `cleanup_job`, heartbeat, progress events, worker IDs,
  and fleet transport are not implemented.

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

Current implementation status:

- The bridge creates a dedicated cache directory per job and writes the sanitized source magnet.
- Job state, logs, metadata summaries, acquired torrent metadata, and piece availability are in memory only.
- TTL expiry can remove active job cache directories, but cancellation does not remove cache data.
- No durable database, OPFS/IndexedDB store, quota handling, cache encryption, or ephemeral
  deployment cache policy is implemented.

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

Current implementation status:

- Browser code contains no BitTorrent tracker, DHT, peer, WebRTC, or STUN client.
- Optional bridge auth and per-IP job creation limits exist, but richer user/session policy
  and endpoint-scoped rate limiting are not implemented.
- TURN credential mint/verify logic exists in `src/overlay/turn.rs`, but no credential endpoint
  or deployed relay is integrated.
- Signaling endpoints exist for the local bridge path. Job logs are scrubbed before storage,
  including magnets, ICE candidates and credentials, TURN URIs, and common secret assignments.
  A production structured log sink is still future work.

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

Current status: mostly implemented for the local bridge. Axum replaced the hand-rolled HTTP path,
sanitization/range/config tests exist, and the remaining hardening items are documented in
`docs/shadowpeer_todo.md`.

Phase 2 - Coordinator extraction:

- Split job state, API routing, torrent control, and media serving into explicit modules.
- Add durable job and metadata storage.
- Add auth and rate limits.

Current status: mostly complete for the local bridge baseline. Modules are split, token auth and
rate-limit helpers exist, job/status/cancel APIs are present, and acquired torrent metadata can be
returned. Remaining M2 work is durable job/metadata/piece state so active coordinator state survives
restart. M5 now provides in-process worker scheduling and heartbeat snapshots; durable remote fleet
state remains future work.

Phase 3 - Worker adapter:

- Introduce a worker trait or service boundary.
- Add a qBittorrent worker adapter and keep libtorrent-rasterbar as a future adapter.
- Add worker heartbeat and progress events.
- Add egress policy checks.

Current status: implemented for in-process production use. The trait boundary supports `librqbit`
and qBittorrent, worker IDs and snapshots track state/heartbeats/events, worker control commands
cover health check, cleanup, and priority, and workers fail closed on configured egress policy
checks. `libtorrent-rasterbar` remains unconfigured in this build.

Phase 4 - Browser verified cache:

- Add torrent metadata endpoint.
- Implement browser piece store.
- Verify pieces in browser before marking availability.

Current status: not started in the browser. The bridge can expose acquired torrent metadata and
the pure Rust overlay can verify pieces, but there are no wasm bindings, OPFS/IndexedDB storage,
or MSE playback from local verified pieces.

Phase 5 - Private swarm:

- Add TURN credential issuance.
- Add WebRTC signaling.
- Implement DataChannel protocol and peer scoring.
- Connect piece availability maps to browser scheduling.

Current status: pure core only. TURN credential minting, protocol validation, and peer scoring
exist in `src/overlay/`; bridge HTTP/SSE signaling endpoints exist, while HTTP credential
issuance, browser relay-only ICE, DataChannels, and scheduler wiring are not implemented.

Phase 6 - Media pipeline:

- Add HLS or MSE playback from verified pieces.
- Add remux/transcode pipeline for unsupported media.

Current status: not implemented beyond HTTP range playback and extension-based media selection.

Phase 7 - Hardened deployment:

- Add network namespace, VM, or Whonix worker profile.
- Add kill switch validation tests.
- Add cache encryption at rest for sensitive deployments.
- Add production observability and cleanup automation.

Current status: implemented for the in-process bridge plus Linux netns harness path.
`BRIDGE_EGRESS_PROFILE=tor-socks-netns` is designed for workloads launched through
`tests/live/netns_tor.sh`; worker start fails if a default route is still visible. `/health`
includes egress, TURN, worker capacity, and rate-limit status, and `/metrics` exposes text
metrics for production scraping. Cache directories and source files are private-permission by
default. Real encrypted cache storage, VM/Whonix launch profiles, and VPN/Tor-to-VPN worker
orchestration remain deployment work.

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

Current verification note:

- `cargo test --all-features`, `cargo build --release --all-features`, and
  `bash tests/live/netns_tor_offline_test.sh` pass.
- Browser and live Tor smoke tests remain environment-gated because they require local
  Chrome/socket, Tor, and network prerequisites.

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
- Browser-facing API ergonomics around the binary DataChannel message codec.
- OPFS-only versus OPFS with IndexedDB fallback.
- Default retention and cache encryption policy.
- Exact policy for shadow-peer-per-browser mode.
