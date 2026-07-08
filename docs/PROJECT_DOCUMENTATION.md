# ShadowPeer — Complete Project Documentation

> Auto-generated deep-dive covering every file, module, protocol, tool, and design decision in the `wasm-router` (ShadowPeer) repository.

---

## 1. Project Identity

| Field | Value |
|-------|-------|
| **Crate name** | `shadowpeer` (formerly `wasm-router`) |
| **Version** | `0.1.0` |
| **Rust edition** | 2024 |
| **Branch** | `shadowpeer-impl` (2 commits ahead of `main`) |
| **Total Rust LOC** | ~1,269 lines across 12 source files |
| **Crate types** | `cdylib` (for `.wasm` output) + `rlib` (for tests and the binary) |

### What ShadowPeer Is

A **privacy-shifting media proxy with an optional browser CDN layer**. It provides:

1. **Browser ↔ public-swarm isolation** — browsers never announce to public trackers, DHT, or contact raw BitTorrent peers. Server-side "shadow peers" represent all public swarm participation.
2. **Egress privacy** — shadow peers route through VPN or Tor→VPN chains, hiding the operator's infrastructure from the swarm.
3. **Private browser swarm** (future) — browsers exchange verified torrent pieces over TURN-only WebRTC DataChannels, never touching the public swarm.

### Trust Model

ShadowPeer shifts trust from "the whole internet" to "the operator." The coordinator + shadow peer see exactly what each browser fetches. This is the seedbox / private-tracker model, not full anonymity.

---

## 2. Repository Map

```
wasm-router/
├── Cargo.toml                         # Crate manifest (dual-target)
├── Cargo.lock                         # Locked dependency graph
├── .gitignore                         # Ignores /target only
├── index.html                         # Browser player UI (M1 MVP)
├── shadowpeer_architecture.md         # Foundational architecture note
│
├── src/
│   ├── lib.rs                         # Wasm: race_endpoints(); Native: pub mod bridge
│   ├── bin/
│   │   └── bridge.rs                  # CLI entry point (--check, --sanitize-magnet, server)
│   └── bridge/
│       ├── mod.rs                     # Module re-exports
│       ├── config.rs                  # BridgeConfig (env-based, with safety validation)
│       ├── proxy.rs                   # Arti SOCKS startup & reachability
│       ├── magnet.rs                  # Magnet link sanitization for Tor
│       ├── job.rs                     # JobManager, Job state machine, worker dispatch
│       ├── worker.rs                  # ShadowPeerWorker trait + RqbitWorker impl
│       ├── torrent.rs                 # librqbit download path (DHT/UPnP disabled)
│       ├── http.rs                    # Axum HTTP API + route definitions
│       ├── media.rs                   # HTTP Range streaming (video serving)
│       └── util.rs                    # json_escape helper
│
├── pkg/                               # wasm-bindgen generated artifacts
│   ├── wasm_router.js                 # JS glue code (334 lines)
│   ├── wasm_router.d.ts               # TypeScript type definitions
│   ├── wasm_router_bg.wasm            # Compiled Wasm binary (78 KB)
│   └── wasm_router_bg.wasm.d.ts       # Raw Wasm export types
│
├── docs/
│   ├── shadowpeer_srd.md              # Software Requirements Document (259 lines, 37 FRs)
│   ├── shadowpeer_sdd.md              # Software Design Document (476 lines)
│   ├── shadowpeer_build_log.md        # Chronological implementation log
│   ├── PROJECT_DOCUMENTATION.md       # Previous generated documentation
│   └── superpowers/specs/
│       └── 2026-07-03-shadowpeer-...  # Implementation scope & independent analysis
│
├── scripts/
│   └── generate_docs.py               # Documentation generator script
├── watch_and_update.sh                # File-watching doc regeneration loop
│
├── .claude/                           # Claude agent settings
├── .agents/                           # (empty)
├── .codex/                            # (empty)
└── target/                            # Build artifacts (gitignored)
```

---

## 3. Two Distinct Subsystems

This single crate compiles to **two completely different programs** using `cfg(target_arch)`:

### 3.1 WebAssembly Browser Module (wasm32)

**Purpose:** Race HEAD requests to multiple CDN endpoints and return the fastest.

**Entry point:** `src/lib.rs` → `race_endpoints()`

**Dependencies:** `wasm-bindgen`, `wasm-bindgen-futures`, `web-sys`, `js-sys`, `futures-util`

**Flow:**
```
race_endpoints()
  → creates HEAD Request for each endpoint (github.io, vercel.app, netlify.app)
  → Box::pin(ping_endpoint(url)) for each
  → futures_util::future::select_all(futures).await
  → returns fastest URL + logs latency to console
```

### 3.2 Native Bridge Server (non-wasm32)

**Purpose:** Accept magnet links, download torrents through Tor/SOCKS, serve media via HTTP range.

**Entry point:** `src/bin/bridge.rs` (requires `--features bridge-bin`)

**Dependencies:** `axum`, `tokio`, `tokio-util`, `librqbit`, `serde`

**Flow:**
```
bridge binary
  → BridgeConfig::from_env()
  → config.validate()
  → ensure_arti_proxy(&config)     # Start Arti SOCKS if needed
  → run_http_server(config)         # Axum/Tokio multi-thread
      → JobManager::new(config)
      → Router: /, /health, /api/jobs, /api/jobs/{id}, /media/{id}
      → POST /api/jobs:
          → sanitize_magnet_for_tor(source)
          → JobManager::start_job()
              → thread::spawn(run_worker_job)
                  → RqbitWorker::run()
                      → download_with_rqbit()  # librqbit, SOCKS proxy, DHT disabled
                          → find_video_file()
      → GET /media/{id}:
          → read_file_response(path, range)  # Streamed with Range support
```

---

## 4. Module-by-Module Documentation

### 4.1 `src/lib.rs` (55 lines)

The crate root. Conditionally compiled:

- **Wasm path:** Exports `race_endpoints()` via `#[wasm_bindgen]`. Uses `futures_util::future::select_all` to race multiple HEAD requests and return the fastest.
- **Native path:** Re-exports `pub mod bridge` which contains the entire server-side system.

**Key functions:**

| Function | Visibility | Description |
|----------|-----------|-------------|
| `race_endpoints()` | `pub` (wasm only) | Races HEAD requests to 3 CDN endpoints, returns fastest URL |
| `ping_endpoint(url)` | private (wasm only) | Single HEAD request with latency measurement via `Date::now()` |

### 4.2 `src/bin/bridge.rs` (61 lines)

CLI entry point for the native bridge binary. Feature-gated behind `bridge-bin`.

**Subcommands:**
- `(none)` — Validate config → start Arti proxy → run HTTP server
- `--check` — Validate config + check that `arti` binary exists on PATH
- `--sanitize-magnet <link>` — Parse/sanitize a magnet link and print result

### 4.3 `src/bridge/config.rs` (98 lines)

Environment-based configuration with safety validation.

**`BridgeConfig` struct:**

| Field | Type | Env Var | Default |
|-------|------|---------|---------|
| `bind` | `SocketAddr` | `BRIDGE_BIND` | `127.0.0.1:8787` |
| `cache_dir` | `PathBuf` | `BRIDGE_CACHE_DIR` | `target/bridge-cache` |
| `socks_addr` | `SocketAddr` | `ARTI_SOCKS_ADDR` | `127.0.0.1:9050` |
| `arti_bin` | `String` | `ARTI_BIN` | `arti` |
| `job_timeout` | `Duration` | `BRIDGE_JOB_TIMEOUT_SECS` | `3600` (1 hour) |
| `allow_remote_bind` | `bool` | `BRIDGE_ALLOW_REMOTE` | `false` |
| `skip_arti_start` | `bool` | `BRIDGE_SKIP_ARTI_START` | `false` |

**Safety rules (validate()):**
- Refuses non-loopback bind without `BRIDGE_ALLOW_REMOTE=1`
- Refuses non-loopback SOCKS address (always)

**Tests:** 1 test — rejects remote bind without explicit override.

### 4.4 `src/bridge/proxy.rs` (90 lines)

Manages the Arti SOCKS egress proxy lifecycle.

**Public API:**
- `command_available(cmd) → bool` — Checks PATH for the given command
- `ensure_arti_proxy(config) → Result<Option<Child>>` — Reuses existing SOCKS listener or spawns `arti proxy`

**Startup sequence:**
1. `can_connect(socks_addr)` — try TCP connect with 300ms timeout
2. If reachable → return `Ok(None)` (reuse existing)
3. If `skip_arti_start` → error
4. If `arti` not on PATH → error
5. Spawn: `arti proxy --disable-fs-permission-checks -o proxy.socks_listen="..."` with `HOME` set to `cache_dir/arti-home`
6. Poll up to 30 seconds (60 × 500ms) for SOCKS to become reachable
7. Kill child if timeout → error

### 4.5 `src/bridge/magnet.rs` (246 lines)

Bridge-compatible magnet link sanitization. **Most heavily tested module** (6 unit tests).

**`SanitizedMagnet` struct:**

| Field | Type | Description |
|-------|------|-------------|
| `magnet` | `String` | Reconstructed sanitized magnet URI |
| `info_hash` | `String` | Extracted `btih:` or `btmh:` hash |
| `dropped_udp_trackers` | `usize` | Count of stripped UDP trackers; currently always zero because UDP trackers are retained by policy |
| `dropped_unsupported_sources` | `usize` | Count of stripped non-HTTP sources |
| `tor_compatible_sources` | `usize` | Count of remaining usable sources |

**`sanitize_magnet_for_tor(input)` rules:**
1. Input must start with `magnet:?`
2. Max 8192 bytes
3. `xt` parameter must be `urn:btih:<hash>` or `urn:btmh:<multihash>`
4. btih: 40-char hex OR 32-char base32
5. btmh: prefix `1220` + 64 hex chars (SHA-256 multihash)
6. `tr` (tracker): UDP and HTTP(S) trackers are kept; unsupported tracker schemes are dropped
7. `xs`, `as`, `ws` (sources/seeds): HTTP(S) → kept; others → dropped
8. `x.pe` (peer hints): kept if non-empty
9. Rejects if zero bridge-compatible sources remain after sanitization

**Includes:** Custom `percent_decode_lossy()` and `hex_value()` implementations (no external dependency).

**Tests:** 6 tests covering: UDP tracker retention, base32 btih, v2 btmh, UDP-only acceptance, missing xt rejection, invalid btih rejection.

### 4.6 `src/bridge/job.rs` (226 lines)

In-memory job lifecycle management with worker dispatch.

**`JobManager` (Clone, thread-safe):**
- `jobs: Arc<Mutex<HashMap<String, Job>>>` — concurrent job store
- `worker: Arc<dyn ShadowPeerWorker>` — pluggable worker backend

**Job state machine (current MVP):**
```
Queued → Downloading → Ready
                    → Failed
```

**API:**

| Method | Description |
|--------|-------------|
| `start_job(source)` | Sanitize magnet → create cache dir → spawn worker thread |
| `snapshot(id)` | Read-only view of a single job |
| `snapshots()` | Sorted list of all jobs |
| `media_path(id)` | Path to downloaded video file (if ready) |

**`JobSnapshot` (Serialize, camelCase):**

| Field | Type | Description |
|-------|------|-------------|
| `id` | `String` | Hex timestamp + counter (e.g., `191f4a2bc00-0`) |
| `info_hash` | `String` | btih/btmh hash string |
| `state` | `String` | `queued`, `downloading`, `ready`, `failed` |
| `dropped_udp_trackers` | `usize` | From sanitization |
| `dropped_unsupported_sources` | `usize` | From sanitization |
| `media_path` | `Option<String>` | `/media/{id}` when ready |
| `error` | `Option<String>` | Error message if failed |
| `log` | `Vec<String>` | Rolling log (max 40 entries) |

### 4.7 `src/bridge/worker.rs` (52 lines)

Trait abstraction for torrent workers with the `librqbit` implementation.

**`ShadowPeerWorker` trait:**
```rust
pub(crate) trait ShadowPeerWorker: Send + Sync {
    fn name(&self) -> &'static str;
    fn run(&self, job: WorkerJob) -> Result<WorkerOutput, String>;
}
```

**`RqbitWorker`:** Holds `socks_addr` and `timeout`. Calls `download_with_rqbit()` then `find_video_file()`.

### 4.8 `src/bridge/torrent.rs` (123 lines)

Core download engine using `librqbit`.

**`download_with_rqbit()` configuration:**
- Creates a single-threaded Tokio runtime
- `SessionOptions`: `disable_dht: true`, `disable_dht_persistence: true`, `listen_port_range: None`, `enable_upnp_port_forwarding: false`, `socks_proxy_url: Some("socks5h://...")`
- `AddTorrentOptions`: `only_files_regex: "(?i)\.(mp4|webm|m4v|mov|mkv|ogv)$"`, `overwrite: true`
- Timeout enforced via `tokio::time::timeout`
- Session stopped cleanly after download

**`find_video_file(dir)`:** Recursive directory walk, returns first file matching video extensions.

**VIDEO_EXTENSIONS:** `mp4`, `webm`, `m4v`, `mov`, `mkv`, `ogv`

**Tests:** 1 test — recognizes video extensions case-insensitively.

### 4.9 `src/bridge/http.rs` (165 lines)

Axum HTTP server and route definitions.

**Routes:**

| Method | Path | Handler | Description |
|--------|------|---------|-------------|
| `GET` | `/` | `index` | Serves `index.html` (embedded via `include_str!`) |
| `GET` | `/health` | `health` | `{ "ok": true, "transport": "tor-socks" }` |
| `GET` | `/api/jobs` | `list_jobs` | All job snapshots |
| `POST` | `/api/jobs` | `create_job` | Raw text body (magnet link) → new job |
| `GET` | `/api/jobs/{id}` | `get_job` | Single job snapshot |
| `GET` | `/media/{id}` | `serve_media` | Streamed video with Range support |

**Error handling:** Custom `ApiError` struct implementing `IntoResponse` → `{ "error": "..." }` JSON.

**Body limit:** 8192 bytes max (via `DefaultBodyLimit`).

### 4.10 `src/bridge/media.rs` (120 lines)

HTTP Range request parsing and streamed file responses.

**`ByteRange` struct:** `{ start: u64, end: u64 }`

**`parse_range_header(header, len)`** supports:
- `bytes=10-19` → explicit range
- `bytes=90-` → from offset to end
- `bytes=-5` → last 5 bytes (suffix)
- Returns `None` for out-of-range or invalid

**`read_file_response(path, range)`:**
- Opens file with `tokio::fs::File`
- If Range header present: seek + take → `206 Partial Content` with `Content-Range`
- Otherwise: full stream → `200 OK`
- Both use `ReaderStream` for zero-copy streaming
- Sets `Accept-Ranges: bytes` and `Content-Type` based on extension

**MIME types:** `mp4/m4v→video/mp4`, `webm→video/webm`, `ogv→video/ogg`, `mov→video/quicktime`, `mkv→video/x-matroska`

**Tests:** 1 test — parses various byte range formats.

### 4.11 `src/bridge/util.rs` (31 lines)

Single utility: `json_escape(input)` — escapes `"`, `\`, `\n`, `\r`, `\t`, and control characters. Has 1 test.

### 4.12 `src/bridge/mod.rs` (14 lines)

Module declarations and public re-exports:
```rust
pub use config::BridgeConfig;
pub use http::run_http_server;
pub use magnet::{SanitizedMagnet, sanitize_magnet_for_tor};
pub use proxy::{command_available, ensure_arti_proxy};
```

---

## 5. Frontend: `index.html` (267 lines)

Single-page browser UI titled "ShadowPeer Bridge Player."

**Layout:** Clean, minimal design with light theme (#f6f4ef), Inter font, responsive CSS Grid. Components:
- **Header:** Title + state badge
- **Video player:** 16:9 aspect ratio HTML5 `<video>`
- **Magnet input:** Textarea + "Start" button
- **Metrics:** Job ID, UDP Trackers Dropped, Media readiness
- **Log:** Monospace `<pre>` block

**JavaScript behavior:**
1. Form submit → `POST /api/jobs` with magnet text as `text/plain`
2. Poll `GET /api/jobs/{id}` every 1200ms
3. Update UI with `renderJob(job)` — state badge, metrics, log, video source
4. When `job.mediaPath` appears, set `<video src>` to `/media/{id}` and `load()`

**No WASM integration** — this page is separate from the `race_endpoints()` demo.

---

## 6. Technology Deep-Dive

### 6.1 wasm-bindgen (v0.2.126)

The foundational Rust↔JavaScript bridge for WebAssembly. Generates serialization/deserialization glue at compile time via the `#[wasm_bindgen]` proc macro.

- **Rust → JS:** Annotate functions/structs with `#[wasm_bindgen]`
- **JS → Rust:** Use `#[wasm_bindgen] extern "C" { ... }` blocks
- **Key types:** `JsValue` (universal JS handle), `JsCast` (downcasting), `Closure<T>` (callback wrapping)
- Generates TypeScript `.d.ts` definitions automatically

### 6.2 wasm-bindgen-futures (v0.4.76)

Bridges Rust `Future`s and JavaScript `Promise`s:
- `JsFuture::from(promise)` → converts JS Promise to Rust Future
- `#[wasm_bindgen] pub async fn` → auto-wraps return in `future_to_promise`
- `spawn_local(future)` → schedules on browser microtask queue

### 6.3 web-sys (v0.3.103)

Auto-generated Rust bindings to all browser Web APIs (from WebIDL specs). Feature-gated per-API to minimize binary size.

**Enabled features in this project:** `console`, `Request`, `RequestInit`, `RequestMode`, `Response`, `Window`

### 6.4 js-sys (v0.3.103)

Bindings to ECMAScript standard built-ins (`Date`, `Array`, `Promise`, `Object`, etc.). Used here for `Date::now()` timing.

### 6.5 futures-util (v0.3.32) — `select_all`

Races multiple futures, returns the first to complete: `(result, index, remaining_futures)`. Requires `Unpin` (solved with `Box::pin()`). Panics on empty input.

### 6.6 axum (v0.8)

Rust web framework on `tokio` + `tower`. Macro-free, type-safe, composable.

**Key patterns used:**
- `Router::new().route(path, get(handler).post(handler))`
- Path params: `/api/jobs/{id}` → `Path<String>` extractor (note: `{}` syntax in v0.8, not `:id`)
- State: `State<JobManager>` extractor
- Body: `Bytes` for raw body, `Json<T>` for JSON
- `DefaultBodyLimit::max()` middleware
- Custom `IntoResponse` for error types

### 6.7 librqbit (v8.1.1)

Modular async Rust BitTorrent client library:
- **`Session`** — Central manager with `SessionOptions` (DHT, UPnP, SOCKS proxy, listen ports)
- **`AddTorrent::from_url`** — Load from magnet link
- **`AddTorrentOptions`** — File filtering via regex, output folder, overwrite
- **`ManagedTorrentHandle`** — `wait_until_initialized()`, `wait_until_completed()`

### 6.8 tokio (v1)

Async runtime with features: `fs` (async file I/O), `io-util` (AsyncRead/Write/Seek extensions), `net` (TcpListener), `rt` (single-thread runtime), `rt-multi-thread` (work-stealing runtime), `time` (timeout, sleep).

Two runtime patterns:
- **Multi-thread** for HTTP server (`new_multi_thread()`)
- **Single-thread** for isolated torrent downloads (`new_current_thread()`)

### 6.9 tokio-util (v0.7) — `io` feature

Provides `ReaderStream` — adapts `AsyncRead` into `Stream<Item = Result<Bytes>>` for zero-copy HTTP streaming.

### 6.10 serde (v1) with `derive`

Standard serialization framework. Used with `#[derive(Serialize)]` and `#[serde(rename_all = "camelCase")]` for JSON API responses.

### 6.11 Arti — Tor in Rust

Official Tor Project Rust implementation. Used as a SOCKS5 proxy (`arti proxy`) on `127.0.0.1:9050`. The `socks5h://` scheme ensures DNS lookups also route through Tor (preventing DNS leak deanonymization).

---

## 7. Protocols

### 7.1 BitTorrent Magnet URI Scheme

```
magnet:?xt=urn:btih:<SHA1-hash>&dn=<name>&tr=<tracker>&xs=<source>&ws=<webseed>&x.pe=<peer>
```

| Parameter | Name | Purpose | Tor-compatible? |
|-----------|------|---------|----------------|
| `xt` | Exact Topic | Content identifier (required) | N/A |
| `dn` | Display Name | Human-readable name | N/A |
| `tr` | Tracker | Peer discovery | HTTP(S) yes, UDP yes |
| `xs` | Exact Source | Direct download URL | HTTP(S) yes |
| `as` | Acceptable Source | Alternative download URL | HTTP(S) yes |
| `ws` | Web Seed | HTTP-based piece download | HTTP(S) yes |
| `x.pe` | Peer | Direct peer address hint | Yes |

**Hash formats:**
- **v1 (btih):** `urn:btih:<40-hex-chars>` or `urn:btih:<32-base32-chars>` (SHA-1 of info dict)
- **v2 (btmh):** `urn:btmh:1220<64-hex-chars>` (SHA-256 multihash)

### 7.2 SOCKS5h Protocol (Tor Egress)

All BitTorrent traffic exits through `socks5h://127.0.0.1:9050`. The `h` suffix means DNS resolution happens at the proxy (through Tor), preventing DNS leaks that could deanonymize the operator.

### 7.3 HTTP Range Requests (RFC 7233)

The media module supports:
- `Range: bytes=10-19` → `206 Partial Content` with `Content-Range: bytes 10-19/total`
- `Range: bytes=90-` → from offset to end
- `Range: bytes=-5` → last N bytes (suffix)
- No range → `200 OK` with full content
- Always includes `Accept-Ranges: bytes`

### 7.4 Browser Overlay Piece Protocol (Future — SDD §8)

Designed but not yet implemented:
```json
{ "type": "request", "jobId": "job_123", "messageId": "msg_456", "payload": {} }
```

Messages: `bitfield`, `have`, `want`, `request`, `block`, `cancel`, `error`

### 7.5 Worker Control Protocol (Future — SDD §9)

Commands: `start_job`, `pause_job`, `resume_job`, `cancel_job`, `set_priority`, `cleanup_job`, `health_check`
Events: `worker_ready`, `metadata_acquired`, `piece_verified`, `file_ready`, `progress`, `warning`, `failed`, `stopped`

---

## 8. HTTP API Reference

### Current (MVP)

| Method | Path | Request | Response | Notes |
|--------|------|---------|----------|-------|
| `GET` | `/` | — | HTML | Embedded `index.html` |
| `GET` | `/health` | — | `{ "ok": true, "transport": "tor-socks" }` | |
| `POST` | `/api/jobs` | `text/plain` magnet link (≤8192 bytes) | `JobSnapshot` JSON | Creates job + starts worker |
| `GET` | `/api/jobs` | — | `JobSnapshot[]` JSON | All jobs, sorted by ID |
| `GET` | `/api/jobs/{id}` | — | `JobSnapshot` JSON | 404 if not found |
| `DELETE` | `/api/jobs/{id}` | — | `JobSnapshot` JSON | Cancels active jobs; 409 for terminal jobs |
| `GET` | `/api/jobs/{id}/metadata` | — | `JobMetadata` JSON | Sanitized source metadata; per-piece torrent metadata not wired yet |
| `GET` | `/api/jobs/{id}/pieces` | — | `PieceAvailability` JSON | Media-level availability until coordinator piece maps exist |
| `GET` | `/media/{id}` | `Range` header (optional) | Video stream (200/206) | 409 if not ready, 404 if not found |

### Planned (SDD §6)

| Method | Path | Purpose |
|--------|------|---------|
| `POST` | `/api/jobs/{job_id}/pieces/have` | Report verified browser pieces |
| `POST` | `/api/jobs/{job_id}/signal` | WebRTC offer/answer/candidate |

---

## 9. Architecture Milestones

| Milestone | Description | Status |
|-----------|-------------|--------|
| **M1** | Server HTTP range MVP (sanitized magnet, proxy download, HTTP range streaming) | ✅ Local build/tests pass |
| **M2** | Coordinator baseline (auth, job APIs, metadata persistence, worker lifecycle) | ⚠️ Partial (basic job APIs; auth and persistence not wired) |
| **M3** | Browser verified cache (OPFS/IndexedDB, client-side piece hash verification) | Not started |
| **M4** | Private browser swarm (TURN-only WebRTC, piece exchange, sender scoring) | Not started |
| **M5** | Shadow peer scaling (multiple workers per job, per-browser mode) | ✅ In-process production control plane implemented |
| **M6** | Hardened egress (network namespaces/VMs/Whonix, kill switch, scrubbed logs) | ⚠️ In-process netns/ops hardening implemented; VM/VPN/encrypted cache remain deployment work |

---

## 10. Test Coverage

| Module | Tests | What They Cover |
|--------|-------|-----------------|
| `config.rs` | 1 | Rejects remote bind without override |
| `magnet.rs` | 6 | UDP retention, base32 btih, v2 btmh, UDP-only acceptance, missing xt, invalid btih |
| `media.rs` | 1 | Byte range parsing (explicit, suffix, open-ended, out-of-range) |
| `torrent.rs` | 1 | Video extension recognition (case-insensitive) |
| `util.rs` | 1 | JSON escape for control chars and quotes |
| **Total** | **10** | |

---

## 11. Dependency Graph

```
shadowpeer (crate)
├── [wasm32] wasm-bindgen 0.2.126
│   └── wasm-bindgen-futures 0.4.76
├── [wasm32] web-sys 0.3.103
├── [wasm32] js-sys 0.3.103
├── [wasm32] futures-util 0.3.32
├── [native] axum 0.8
│   └── tower, hyper, tokio
├── [native] tokio 1 (fs, io-util, net, rt, rt-multi-thread, time)
├── [native] tokio-util 0.7 (io)
├── [native] librqbit 8.1.1
│   └── (torrent protocol, DHT, peer exchange, SOCKS proxy)
├── [native] serde 1 (derive)
└── [external] arti (runtime dependency, not a Cargo dep)
```

---

## 12. Configuration Reference

| Env Variable | Default | Description |
|-------------|---------|-------------|
| `BRIDGE_BIND` | `127.0.0.1:8787` | HTTP server bind address |
| `BRIDGE_CACHE_DIR` | `target/bridge-cache` | Cache directory for jobs and downloads |
| `ARTI_SOCKS_ADDR` | `127.0.0.1:9050` | Arti SOCKS5 proxy listen address |
| `ARTI_BIN` | `arti` | Path to Arti binary |
| `BRIDGE_JOB_TIMEOUT_SECS` | `3600` | Max seconds per torrent download |
| `BRIDGE_ALLOW_REMOTE` | `false` | Allow non-loopback bind address |
| `BRIDGE_SKIP_ARTI_START` | `false` | Skip automatic Arti proxy startup |

---

## 13. Git History

| Commit | Branch | Description |
|--------|--------|-------------|
| `e432c99` | `shadowpeer-impl` (HEAD) | docs: implementation scope analysis + build log |
| `6f70cc2` | `main` | chore: baseline import — M1 Tor bridge + SRD/SDD |

Branches: `main`, `shadowpeer-impl` (current), `shadowpeer-overlay` (worktree)

---

*Generated 2026-07-03. Covers every file, module, protocol, and tool in the repository.*
