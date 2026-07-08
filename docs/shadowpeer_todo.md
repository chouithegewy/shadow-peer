# ShadowPeer TODO From SRD/SDD Validation

Date: 2026-07-06

Scope: validation of `docs/shadowpeer_srd.md` and `docs/shadowpeer_sdd.md`
against the current working tree.

## Immediate Hygiene

- Make `tests/m2_e2e_test.rs` self-contained.
  - Plain `cargo test --test m2_e2e_test --all-features` fails when no SOCKS listener is
    already available on `127.0.0.1:9050`.
  - The test passes if a temporary stub listener is started first.
  - Start the stub inside the test, use a random SOCKS port via `ARTI_SOCKS_ADDR`, or mark
    the test environment-gated.

- Update the live smoke driver for the current create-job status code.
  - `POST /api/jobs` now returns `201 Created`.
  - `tests/live/drive_download.py` still expects `200`, so the live Tor e2e will fail at
    intake until this is updated.

- Update generated/project docs after the SRD/SDD refresh.
  - `docs/PROJECT_DOCUMENTATION.md` is stale relative to current files and still reports
    older module counts/status.

## M1 Bridge Completion

- Add HTTP API integration tests for job create, list, status, cancel, metadata, pieces,
  and range media behavior.

- Add explicit browser-incompatible media handling.
  - Current behavior selects files by extension and serves them directly.
  - Add container/codec detection or return a clear unsupported-media failure before
    playback is attempted.

- Tighten cache cleanup semantics.
  - TTL expiry can remove active job cache dirs.
  - Cancellation does not remove job cache data.
  - Failed/canceled terminal jobs are not reaped.

## M2 Coordinator Baseline

- Add persistent coordinator storage.
  - Persist job records, sanitized source metadata, acquired torrent metadata, and
    per-piece availability state.
  - Current active state is an in-memory `HashMap` and is lost on server restart even
    though downloaded files remain in the cache directory.

- Persist per-piece ownership/availability maps.
  - The bridge can expose acquired torrent metadata, but `/pieces` remains media-level.
  - Durable worker/browser per-piece maps are needed before M3/M4 can schedule from them.

## M3 Browser Verified Cache

- Build the browser ShadowPeer client.
  - Current wasm target is still the endpoint race demo.
  - Add a job API client, metadata client, piece store, piece verifier, and media
    controller.

- Implement OPFS/IndexedDB storage.
  - Store verified pieces and metadata.
  - Add quota handling and graceful degradation.

- Wire `src/overlay/verify.rs` into the browser path.
  - A piece must become `have` only after full-piece hash verification against trusted
    metadata.

- Add playback from verified local data where supported.
  - Start with MSE/fMP4 where feasible after HTTP range remains stable.

## M4 Private Browser Swarm

- Harden TURN credential issuance.
  - `src/overlay/turn.rs` mints/verifies coturn REST credentials and
    `GET /api/jobs/{job_id}/turn` exposes them to authenticated browsers when configured.
  - Add stronger session binding and observability around credential issuance.

- Deploy or configure TURN/TURNS.
  - Add relay-only browser ICE config.
  - Do not configure public STUN or fallback direct ICE.

- Harden browser WebRTC signaling integration.
  - Bridge-side SSE events and `POST /api/jobs/{job_id}/signal` exist, and the browser
    uses relay-only ICE with TURN credentials when configured.
  - Scrub or avoid persisting raw ICE candidates and network identifiers.

- Continue hardening DataChannel transport for the overlay protocol.
  - Browser request/block traffic uses the Rust binary codec and per-job policy validation
    through the `WasmOverlayProtocol` binding.
  - Add broader coverage for malformed overlay messages and partial-block behavior.

- Implement peer scheduling and in-flight request tracking.
  - Enforce per-peer in-flight limits.
  - Reject unsolicited blocks and completed canceled requests.
  - Connect `Scoreboard` penalties to actual peer disconnect/ban behavior.

- Complete browser piece availability integration.
  - `POST /api/jobs/{job_id}/pieces/have` exists.
  - Browser peers still need verified OPFS/IndexedDB pieces before the endpoint can
    drive real browser scheduling.

## M5 Shadow Peer Scaling

- Completed for the in-process bridge:
  - Practical mode supports multiple shadow peers per job with
    `BRIDGE_SHADOW_PEERS_PER_JOB`.
  - Advanced mode is explicitly gated by `BRIDGE_ADVANCED_BROWSER_PEER_MODE=1`,
    requires `BRIDGE_MAX_BROWSER_SHADOW_PEERS_PER_JOB >= 1`, and rejects total
    baseline plus browser shadow capacity above `BRIDGE_MAX_WORKERS`.
  - `POST /api/jobs/{job_id}/browser-peers` registers browser peers and allocates
    at most one shadow worker per registered browser peer while capacity allows.
  - `/api/workers` exposes worker IDs, states, cache paths, backend, egress profile,
    heartbeat timestamps, command/event history, and `peerId` for browser shadow
    workers.
  - Worker control commands exist for health check, cleanup, and priority changes.
  - qBittorrent is available as the production worker backend when
    `BRIDGE_WORKER_BACKEND=qbittorrent` and `QBITTORRENT_URL` are configured.
  - Worker start fails closed on egress policy failures.

- Remaining production hardening is now M6 scope: durable/fleet scheduler state,
  per-worker shutdown independent of job cancellation, network namespace/VM worker
  isolation, VPN or Tor-to-VPN profiles, cache encryption, and metrics/log plumbing.

## M6 Hardened Egress And Ops

- Completed for the in-process bridge:
  - `BRIDGE_EGRESS_PROFILE=tor-socks-netns` is a hardened profile for processes run
    inside `tests/live/netns_tor.sh`; worker start fails when a default route is still
    visible.
  - Worker start still fails closed when SOCKS reachability or cache-encryption policy
    checks fail.
  - Cache directories and persisted source files are created with private Unix
    permissions (`0700` dirs, `0600` files). Real encrypted-at-rest storage remains
    fail-closed behind `BRIDGE_REQUIRE_CACHE_ENCRYPTION`.
  - `/health` now includes egress, TURN health, worker capacity, and rate-limit status.
  - `/metrics` exposes text metrics for bridge health, worker capacity, egress checks,
    TURN checks, and rate limiting.
  - Event/log scrubbing redacts magnets, ICE candidates and credentials, TURN URIs, and
    common secret assignments.

- Remaining deployment hardening:
  - VM/Whonix and VPN/Tor-to-VPN worker profiles are not launched by the bridge.
  - Real encrypted cache storage is not implemented.
  - TURN bandwidth accounting is limited to health/availability metrics until the TURN
    service is integrated with the bridge.

## Validation Commands

Known passing:

```bash
cargo test --all-features
cargo build --release --all-features
bash tests/live/netns_tor_offline_test.sh
```

Environment-dependent:

```bash
bash tests/browser/run.sh
bash tests/live/tor_smoke_test.sh
```

The browser runner requires local Chrome/socket access. The live Tor smoke test requires
the host Tor/network prerequisites documented in `tests/live/tor_smoke_test.sh`.
