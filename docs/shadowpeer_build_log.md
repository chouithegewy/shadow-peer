# ShadowPeer Build Log

Compact, append-only record of every implementation step and every try (incl. failures).
Format: `R#.# | action | result | note`. Result: ✅ pass · ❌ fail · ⚠️ partial · 📝 doc/decision.
Scope & rationale: [specs/2026-07-03-shadowpeer-implementation-scope-design.md](superpowers/specs/2026-07-03-shadowpeer-implementation-scope-design.md).

## Round 0 — Analysis & baseline

| Step | Action | Result | Note |
|------|--------|--------|------|
| 0.1 | Read architecture note, SRD, SDD, all `src/`, `index.html`, `Cargo.toml` | ✅ | M1 bridge exists: magnet→Arti SOCKS→librqbit→HTTP range. Coordinator/worker conflated in one binary. |
| 0.2 | Env probe: rustc/cargo 1.96.1, `arti` at ~/.cargo/bin, repo has **0 commits** | ✅ | Fresh repo, unborn `master`. |
| 0.3 | Independent analysis → scope doc | 📝 | Private TURN swarm = weakest ROI, build last; extract its pure-logic core (protocol/verify/score) now. Streaming playback = biggest unscheduled win. |
| 0.4 | `cargo test --no-run` (baseline compile) | ✅ | exit 0. |
| 0.5 | `cargo test` | ✅ | 4 passed (magnet sanitize x2, range parse, bind guard); 0 failed. |

## Round 1 — Axum split and ShadowPeer rename

| Step | Action | Result | Note |
|------|--------|--------|------|
| 1.1 | Rename crate `wasm-router` → `shadowpeer`; gate `bridge` binary behind `bridge-bin` feature | ⚠️ partial | Source and lockfile updated; full verification blocked by missing downloaded Axum crate. |
| 1.2 | Split bridge into `config`, `proxy`, `magnet`, `job`, `worker`, `torrent`, `http`, `media` modules | ⚠️ partial | Formatted source complete; compile blocked before Rust analysis by dependency fetch. |
| 1.3 | Replace hand-rolled HTTP parser/router with Axum/Tokio handlers | ⚠️ partial | Added typed JSON API and streamed media responses. |
| 1.4 | Add `ShadowPeerWorker` boundary around current `rqbit` worker | ⚠️ partial | Worker dispatch is isolated from job state; no scaling/fleet adapter yet. |
| 1.5 | Strengthen magnet validation | ⚠️ partial | Requires valid `xt=urn:btih` or `xt=urn:btmh`; retains UDP trackers, strips unsupported discovery sources, and requires at least one compatible source. |
| 1.6 | `cargo fmt --check` | ✅ | exit 0. |
| 1.7 | `cargo check --features bridge-bin` and wasm check | ❌ fail | Sandbox DNS blocked `index.crates.io`; escalation request rejected by automatic reviewer due usage limit; offline mode confirmed `axum v0.8.9` is not cached. |
