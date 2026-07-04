# ShadowPeer System Requirements Document

Status: Draft v0.1

Source: [shadowpeer_architecture.md](../shadowpeer_architecture.md)

## 1. Purpose

ShadowPeer lets browsers participate in a private verified-piece swarm while server-side shadow peers represent jobs in the public BitTorrent swarm. The system must prevent browsers from announcing to public trackers, exposing raw client IP addresses, or exchanging unverified torrent data.

## 2. Scope

This SRD covers the target ShadowPeer system described in the architecture note and the current MVP boundary in this repository.

In scope:

- Magnet intake, validation, sanitization, and job creation.
- Coordinator-managed auth, signaling, torrent metadata, piece ownership, and job control.
- Server-side shadow peer workers for public swarm traffic.
- TURN-only WebRTC DataChannels for private browser piece exchange.
- Verified piece storage and playback support in browsers.
- Privacy, isolation, cleanup, and operational controls.

Out of scope for the initial MVP:

- Browser participation in the public BitTorrent swarm.
- Public STUN, UDP tracker announcements from browsers, or raw peer IP exposure.
- Guaranteed playback for every torrent media format.
- Full per-browser shadow peer allocation by default.

## 3. System Context

Actors:

- Browser client: authenticated user agent that streams media and exchanges verified pieces with private peers.
- Coordinator: control plane for auth, job state, torrent metadata, signaling, and piece maps.
- Shadow peer worker: isolated server-side torrent session that talks to the public swarm through an approved egress path.
- TURN service: relay-only transport for browser-to-browser WebRTC DataChannels.
- Public swarm: UDP trackers, DHT, BitTorrent peers, and tracker endpoints reachable only by shadow peers.
- Operator: deploys, configures, monitors, and cleans up infrastructure.

Current repository state:

- A native Rust bridge binary accepts magnet links, requires a valid `xt` topic hash, sanitizes non-compatible discovery sources for Tor compatibility, starts or uses an Arti SOCKS proxy, dispatches work through a `ShadowPeerWorker` boundary backed by `librqbit`, and serves streamed HTTP range media from local cache through Axum/Tokio.
- The browser UI is a local bridge player, not yet a private WebRTC swarm client.
- There is no production coordinator, auth layer, TURN integration, or piece exchange protocol implementation yet.

## 4. Core Rule

SRD-CR-001: Browsers must never announce to public trackers, DHT, or public BitTorrent peers. Public swarm visibility is limited to VPN, Tor/VPN, and server-side shadow peer egress identities.

Acceptance:

- Browser code contains no tracker, DHT, or raw BitTorrent swarm client.
- Browser ICE configuration is relay-only and excludes public STUN.
- Coordinator does not provide public tracker announce URLs to browsers.
- Logs do not persist raw ICE candidates or client network identifiers.

## 5. Functional Requirements

### 5.1 Coordinator

SRD-FR-001: The coordinator shall accept magnet links or torrent metadata from authenticated clients.

SRD-FR-002: The coordinator shall sanitize and validate torrent sources before assigning work to any shadow peer.

SRD-FR-003: The coordinator shall maintain job state: queued, acquiring metadata, downloading, ready, failed, canceled, expired.

SRD-FR-004: The coordinator shall store torrent metadata, file layout, piece length, piece hashes, and selected file ranges.

SRD-FR-005: The coordinator shall maintain per-job piece ownership maps for browser overlay peers and shadow peer workers.

SRD-FR-006: The coordinator shall provide WebRTC signaling for authenticated browsers, using short-lived session permissions.

SRD-FR-007: The coordinator shall control shadow peer allocation in practical mode, one or more shadow peers per torrent or job.

SRD-FR-008: The coordinator should support advanced mode, one shadow peer per browser, only when capacity and policy allow it.

SRD-FR-009: The coordinator shall expose job, health, and media readiness APIs.

SRD-FR-010: The coordinator shall enforce per-user, per-job, and per-IP rate limits.

### 5.2 Shadow Peer Workers

SRD-FR-011: Each shadow peer worker shall run an isolated torrent session with a unique peer ID.

SRD-FR-012: Each shadow peer worker shall use a dedicated cache directory per job or isolation unit.

SRD-FR-013: Each shadow peer worker shall route public swarm traffic only through the configured VPN or hardened Tor-to-VPN profile.

SRD-FR-014: Each shadow peer worker shall fail closed when the egress route or kill switch is unavailable.

SRD-FR-015: Shadow peer workers shall download and verify torrent pieces before making them available to browsers or playback.

SRD-FR-016: The system shall support a libtorrent-rasterbar or qBittorrent-backed worker first, with a custom adapter as a later option.

Current MVP mapping:

- `src/bridge/worker.rs` and `src/bridge/torrent.rs` implement a single local worker path with `librqbit`, Arti SOCKS, DHT disabled, UPnP disabled, and HTTP/HTTPS-compatible source validation.

### 5.3 Browser Private Swarm

SRD-FR-017: Browser peers shall communicate over WebRTC RTCDataChannels.

SRD-FR-018: Browser WebRTC shall use `iceTransportPolicy: "relay"` with TURN/TURNS servers only.

SRD-FR-019: TURN credentials shall be short lived and scoped to an authenticated job/session.

SRD-FR-020: Browser peers shall exchange only verified torrent pieces or blocks that are bound to known torrent metadata.

SRD-FR-021: Browsers shall store verified pieces in OPFS or IndexedDB.

SRD-FR-022: Browsers shall score or ban peers that provide invalid, malformed, or abusive data.

### 5.4 Piece Protocol

SRD-FR-023: The browser overlay protocol shall support at least these messages: `bitfield`, `have`, `want`, `request`, `block`, and `cancel`.

SRD-FR-024: Each requested block shall identify torrent/job ID, piece index, offset, and length.

SRD-FR-025: A browser shall not mark a piece complete until its full piece hash verifies against trusted metadata.

SRD-FR-026: The protocol shall bound block size and in-flight requests per peer.

SRD-FR-027: The protocol shall reject data for unknown jobs, unknown pieces, invalid offsets, oversized blocks, or completed canceled requests.

### 5.5 Playback

SRD-FR-028: The initial playback path shall support HTTP range streaming from server-held verified media.

SRD-FR-029: The browser player should add MSE playback from verified local pieces after the HTTP range baseline is stable.

SRD-FR-030: The system shall detect browser-incompatible media formats and either fail clearly or route through server-side remux/transcode when enabled.

SRD-FR-031: Playback must not assume arbitrary magnet video is directly browser playable.

Current MVP mapping:

- `index.html` uses a standard `video` element.
- `src/bridge/mod.rs` serves media with HTTP byte-range support.
- Remux, transcode, MSE, and browser piece-backed playback are not yet implemented.

### 5.6 Cleanup And Retention

SRD-FR-032: Jobs shall have configurable TTL cleanup for metadata, logs, cached pieces, and media files.

SRD-FR-033: Cache directories shall be encrypted or ephemeral in deployments that handle sensitive workloads.

SRD-FR-034: The system shall support cancellation that stops workers, closes signaling sessions, and removes temporary data.

### 5.7 Observability

SRD-FR-035: The system shall expose health status for coordinator, TURN reachability, worker capacity, and egress profile status.

SRD-FR-036: The system shall emit structured job events without leaking raw client IPs, full ICE candidates, credentials, or unsanitized magnets.

SRD-FR-037: Operators shall be able to inspect job state, worker state, and failure reasons.

## 6. Non-Functional Requirements

SRD-NFR-001 Privacy: Browser network identity must be protected from public swarm participants.

SRD-NFR-002 Isolation: Torrent workers must not reach the internet except through the configured egress chain.

SRD-NFR-003 Security: Auth is required for job creation, signaling, media access, and piece participation.

SRD-NFR-004 Reliability: Worker failure must transition jobs to failed or retryable states without orphaning active browser sessions.

SRD-NFR-005 Performance: Practical mode should prioritize one or more shadow peers per job before per-browser shadow peers.

SRD-NFR-006 Cost control: TURN relay bandwidth must be measurable and rate limited.

SRD-NFR-007 Compatibility: Browser playback must support progressive enhancement from HTTP range to MSE-backed piece playback.

SRD-NFR-008 Maintainability: Torrent, signaling, media, and storage concerns should remain separately replaceable.

SRD-NFR-009 Operational safety: Remote bind, public exposure, and egress profile changes require explicit configuration.

SRD-NFR-010 Auditability: Security-sensitive defaults must be visible in config and covered by tests.

## 7. Deployment Profiles

SRD-DP-001 Performance profile:

```text
shadow peer -> P2P VPN -> public swarm
```

SRD-DP-002 Hardened privacy profile:

```text
shadow peer in Whonix -> Tor -> OpenVPN/TCP -> VPN exit -> public swarm
```

Notes:

- The hardened profile is expected to be slower and less reliable for streaming.
- The MVP bridge currently uses Arti SOCKS as a local Tor-compatible bridge path, not the full Whonix-to-VPN chain.

## 8. Acceptance Milestones

M1 - Server HTTP range MVP:

- A local job can accept a sanitized magnet.
- UDP trackers are stripped or rejected when no compatible source remains.
- The server downloads selected video files through the configured proxy path.
- The browser streams ready media through HTTP range requests.

M2 - Coordinator baseline:

- Authenticated job creation and status APIs exist.
- Torrent metadata and piece maps are persisted.
- Shadow peer worker lifecycle is managed by the coordinator.

M3 - Browser verified cache:

- Browser stores verified pieces in OPFS or IndexedDB.
- Piece hash verification is performed client-side.
- Playback can use verified cached data where supported.

M4 - Private browser swarm:

- TURN-only WebRTC signaling works between authenticated browsers.
- Browser peers exchange `bitfield`, `have`, `want`, `request`, `block`, and `cancel`.
- Invalid piece data is rejected and sender scoring is enforced.

M5 - Shadow peer scaling:

- Practical mode supports multiple workers per torrent/job.
- Advanced per-browser shadow peer mode is feature-gated and capacity limited.

M6 - Hardened egress:

- Worker isolation supports network namespaces, VMs, or Whonix-based routing.
- Kill switch tests demonstrate fail-closed behavior.
- Logs and metrics remain scrubbed of sensitive network identifiers.

## 9. Architecture Traceability

| Architecture item | SRD mapping |
| --- | --- |
| Public swarm plane via shadow torrent peers | SRD-FR-011 through SRD-FR-016, SRD-DP-001, SRD-DP-002 |
| Private browser swarm via TURN-only WebRTC | SRD-FR-017 through SRD-FR-022 |
| Coordinator responsibilities | SRD-FR-001 through SRD-FR-010 |
| Never let browsers announce to public trackers | SRD-CR-001 |
| Piece protocol and hash verification | SRD-FR-023 through SRD-FR-027 |
| HTTP range/HLS fallback and MSE later | SRD-FR-028 through SRD-FR-031 |
| Security hardening | SRD-NFR-001 through SRD-NFR-010 |
| Recommended build order | SRD acceptance milestones M1 through M6 |

## 10. Open Questions

- What auth model should the coordinator use: local token, OAuth/OIDC, invite codes, or another mechanism?
- Which TURN provider or self-hosted TURN stack should be the initial deployment target?
- Should qBittorrent/libtorrent run as a sidecar process, local library binding, or remote worker service?
- What is the target maximum job size, concurrent jobs, and TURN relay bandwidth budget?
- Which media formats require remux-only support versus full transcode support?
- What retention defaults are acceptable for cached media and piece data?
