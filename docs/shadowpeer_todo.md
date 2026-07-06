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

- Add TURN credential issuance endpoint.
  - `src/overlay/turn.rs` mints/verifies coturn REST credentials, but nothing exposes
    credentials to authenticated browsers yet.

- Deploy or configure TURN/TURNS.
  - Add relay-only browser ICE config.
  - Do not configure public STUN or fallback direct ICE.

- Implement WebRTC signaling.
  - Add `POST /api/jobs/{job_id}/signal` or equivalent authenticated signaling transport.
  - Scrub or avoid persisting raw ICE candidates and network identifiers.

- Implement DataChannel transport for the overlay protocol.
  - Use the binary codec in `src/overlay/protocol.rs`.
  - Add browser encode/decode and policy validation.

- Implement peer scheduling and in-flight request tracking.
  - Enforce per-peer in-flight limits.
  - Reject unsolicited blocks and completed canceled requests.
  - Connect `Scoreboard` penalties to actual peer disconnect/ban behavior.

- Add `POST /api/jobs/{job_id}/pieces/have`.
  - Browser peers need a way to report verified local pieces to the coordinator.

## M5 Shadow Peer Scaling

- Support multiple shadow peers per torrent/job in practical mode.

- Feature-gate advanced one-shadow-peer-per-browser mode.
  - Add policy checks and capacity limits before enabling it.

- Add a real worker scheduler.
  - Track worker IDs, state, heartbeat, capacity, cache path, egress profile, and last
    heartbeat time.

- Implement worker control events/commands beyond local `run()`.
  - Needed: progress, metadata acquired, piece verified, file ready, failed, stopped,
    health check, cleanup, priority changes.

- Add qBittorrent or libtorrent-rasterbar adapter.
  - Current implementation is `librqbit` only, which is acceptable for local
    experimentation but not the target first production worker adapter.

- Add egress policy checks before worker start.
  - Workers should fail closed when the approved route or kill switch is unavailable.

## M6 Hardened Egress And Ops

- Integrate the network namespace harness into runtime/deployment workflows.
  - `tests/live/netns_tor.sh` exists, but the bridge does not allocate workers inside
    network namespaces.

- Add VPN-bound and hardened Tor-to-VPN profiles.
  - The current bridge uses local Arti SOCKS only.

- Add kill-switch tests that are part of normal verification.
  - Demonstrate fail-closed behavior when egress is unavailable.

- Add cache encryption at rest for sensitive deployments.
  - Current cache directories persist plaintext downloaded media and metadata.

- Add production observability.
  - Health should include coordinator dependencies, TURN reachability, worker capacity,
    and egress profile status.
  - Add metrics for TURN bandwidth and rate-limit activity.

- Add structured log/event scrubbing.
  - Avoid raw ICE candidates, TURN credentials, unsanitized magnets, and client network
    identifiers.

## Validation Commands

Known passing:

```bash
cargo test --lib --all-features
cargo test --test free_torrents_sanitize --all-features
cargo test --bin bridge --all-features
bash tests/live/netns_tor_offline_test.sh
bash tests/browser/run.sh   # requires local socket/Chrome access
```

Environment-dependent:

```bash
cargo test --all-features
```

This passes when a local SOCKS listener is available for `tests/m2_e2e_test.rs`, and fails
from a clean environment without that listener. The live Tor smoke test also needs the
`201 Created` expectation update noted above.
