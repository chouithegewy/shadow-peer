# Project: ShadowPeer Browser Verified Cache (M3)

## Architecture
The Browser Verified Cache (Milestone 3) introduces client-side torrent piece download, hash verification, Origin Private File System (OPFS) storage, and playback via Media Source Extensions (MSE).

```
[Main Thread (index.html)]
  │
  ├── 1. POST /api/jobs (magnet) ────► [Bridge API]
  ├── 2. Poll job status until ready
  ├── 3. GET /api/jobs/{id}/metadata ◄─── (piece length, piece hashes)
  │
  ├── 4. Spawn Web Worker (piece-worker.js)
  │      │
  │      ├── postMessage(INIT, metadata) ──► [piece-worker.js]
  │      │                                    │
  │      │                                    ├── 5. Instantiate WasmPieceVerifier
  │      │                                    ├── 6. Create OPFS SyncAccessHandle
  │      │                                    │
  │      ◄── postMessage(READY) ──────────────┤
  │                                           │
  ├── 7. Direct Worker to Fetch Pieces ───────► (For each piece index: FETCH_PIECE)
  │                                           │
  │                                           ├── 8. GET /media/{id} (Range: bytes=X-Y)
  │                                           ├── 9. verify_piece() via WASM
  │                                           ├── 10. Write synchronously to OPFS
  │                                           │
  │      ◄── postMessage(PIECE_SUCCESS) ──────┤
  │
  ├── 11. Read verified pieces from OPFS
  ├── 12. Transmux to fragmented MP4 (using mp4box.js if available)
  └── 13. Feed into MSE SourceBuffer / play video
```

## Code Layout
- `index.html` — User interface and main thread coordination logic. Handles Media Source Extensions, OPFS reading, and worker dispatching.
- `piece-worker.js` — Web Worker script. Downloads pieces, runs WASM verifier, and writes to OPFS using synchronous sync access handles.
- `pkg/shadowpeer.js` & `pkg/shadowpeer_bg.wasm` — Wasm bindings for the verifier, compiled from `src/wasm.rs` and `src/overlay/verify.rs`. Served by the bridge.
- `src/bridge/http.rs` — Rust bridge HTTP server. Serves index.html, static worker/wasm files, job APIs, and media endpoints.
- `tests/browser/piece_cache.mjs` — Puppeteer E2E test verifying OPFS caching and MSE playback.
- `tests/browser/run.sh` — Test runner script.

## Milestones
| # | Name | Scope | Dependencies | Status |
|---|---|---|---|---|
| 1 | M3.1: Architecture & Interface Contracts | Design overall layout, create scope docs. | None | DONE |
| 2 | M3.2: E2E Test Suite Development | Create `piece_cache.mjs` and update `run.sh` to run it. | M3.1 | DONE |
| 3 | M3.3: Web Worker OPFS Storage | Implement `piece-worker.js` for range fetch, WASM verification, and OPFS sync write. | M3.2 | DONE |
| 4 | M3.4: MSE Playback & Transmuxing | Update `index.html` to integrate with the worker, read from OPFS, and feed MSE. | M3.3 | DONE |
| 5 | M3.5: Integration & Verification | Run all tests (browser, Cargo), audit integrity, check zero regressions. | M3.4 | DONE |

## Interface Contracts
### Main Thread ↔ Web Worker (`piece-worker.js`)
- **Main → Worker**:
  - `INIT` message:
    ```json
    {
      "type": "INIT",
      "jobId": "string",
      "totalLength": number,
      "pieceLength": number,
      "pieceHashes": ["string"]
    }
    ```
  - `FETCH_PIECE` message:
    ```json
    {
      "type": "FETCH_PIECE",
      "index": number,
      "start": number,
      "end": number
    }
    ```
  - `CLOSE` message:
    ```json
    {
      "type": "CLOSE"
    }
    ```
- **Worker → Main**:
  - `READY` message: `{ "type": "READY" }`
  - `PIECE_SUCCESS` message: `{ "type": "PIECE_SUCCESS", "index": number }`
  - `PIECE_ERROR` message: `{ "type": "PIECE_ERROR", "index": number, "error": "string" }`
  - `CLOSED` message: `{ "type": "CLOSED" }`

### OPFS File Naming
- Reconstructed video file name in OPFS: `media-[jobId]` (e.g. `media-mock-job-999`).

### Media Endpoint Interface
- `GET /media/{id}` returns standard partial content status `206 Partial Content` when called with `Range: bytes=start-end`.
- `GET /api/jobs/{id}/metadata` returns:
  ```json
  {
    "id": "string",
    "pieceLength": number,
    "pieceHashes": ["string"],
    "files": [{ "path": "string", "length": number }]
  }
  ```
