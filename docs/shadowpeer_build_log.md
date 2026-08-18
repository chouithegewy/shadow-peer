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
| 0.6 | Baseline commit on `main`; branch `shadowpeer-impl`; commit scope+log | ✅ | Clean diff base for my work. |

> **Two tracks ran in parallel from here.** Two agents shared one working tree, collided,
> and split: the **bridge track** continued in the main tree (axum split, M2–M4, egress,
> IP visibility, throughput), the **overlay track** moved to the `shadowpeer-overlay`
> worktree (dependency-free `src/overlay/` core). Both number their rounds from 1.
> Round 6 reconciles the two and merges the branch.

## Bridge track, Round 1 — Axum split and ShadowPeer rename

| Step | Action | Result | Note |
|------|--------|--------|------|
| 1.1 | Rename crate `wasm-router` → `shadowpeer`; gate `bridge` binary behind `bridge-bin` feature | ⚠️ partial | Source and lockfile updated; full verification blocked by missing downloaded Axum crate. |
| 1.2 | Split bridge into `config`, `proxy`, `magnet`, `job`, `worker`, `torrent`, `http`, `media` modules | ⚠️ partial | Formatted source complete; compile blocked before Rust analysis by dependency fetch. |
| 1.3 | Replace hand-rolled HTTP parser/router with Axum/Tokio handlers | ⚠️ partial | Added typed JSON API and streamed media responses. |
| 1.4 | Add `ShadowPeerWorker` boundary around current `rqbit` worker | ⚠️ partial | Worker dispatch is isolated from job state; no scaling/fleet adapter yet. |
| 1.5 | Strengthen magnet validation | ⚠️ partial | Requires valid `xt=urn:btih` or `xt=urn:btmh`; retains UDP trackers, strips unsupported discovery sources, and requires at least one compatible source. |
| 1.6 | `cargo fmt --check` | ✅ | exit 0. |
| 1.7 | `cargo check --features bridge-bin` and wasm check | ❌ fail | Sandbox DNS blocked `index.crates.io`; escalation request rejected by automatic reviewer due usage limit; offline mode confirmed `axum v0.8.9` is not cached. |

## Overlay track, Round 1 — Collision detected → isolate + re-scope

| Step | Action | Result | Note |
|------|--------|--------|------|
| 1.1 | Began splitting `bridge/mod.rs` → wrote config/magnet/http/proxy/torrent/util | ✅ | Leaf modules authored. |
| 1.2 | Harness reports `config.rs`, `magnet.rs`, `http.rs` modified externally; tracked files `bin/bridge.rs`, `mod.rs`, `Cargo.toml` show `M` though **I never touched them** | ❌ | **Concurrent agent** is refactoring the *same* files (its magnet.rs adds info-hash/btmh/base32; its http.rs swaps hand-rolled server for **axum**). Two agents, one working tree = clobbering. |
| 1.3 | Decision: **cede the `src/bridge/` M1/M2 refactor to the other agent**; isolate my work | 📝 | Continuing in the shared tree is destructive. |
| 1.4 | `git worktree add ../wasm-router-wt-overlay -b shadowpeer-overlay shadowpeer-impl` | ✅ | Isolated workspace; clean checkout of my baseline (original god-file only). |
| 1.5 | Re-scope to **complementary** work: the forward-looking ShadowPeer **overlay core** (M4) — piece protocol + hash verification + sender scoring + job state machine — as a **new `src/overlay/` tree**, dependency-free (hand-rolled SHA-1), so it merges cleanly onto whichever `bridge` wins. Drop R6 bridge-endpoint wiring (moving target). | 📝 | Additive, offline-unit-testable, zero file overlap except one `pub mod overlay;` line. |
| 1.6 | Warm worktree build / re-verify baseline (`cargo test --lib`) | ✅ | 4/4 baseline pass, 18s cold compile. Confirms my dep-free plan builds where the other agent's axum rewrite can't. |
| 1.7 | Observed: other agent's own log entry in main tree reports its axum build **fails** — offline sandbox can't fetch `axum v0.8.9` | 📝 | Vindicates dependency-free overlay: adds zero downloads. |

## Overlay track, Round 2 — Overlay core (TDD: each module red → green)

Method: write tests + minimal stub, run to watch it fail for the right reason, implement, watch pass. `cargo test --lib overlay::<mod>`.

| Step | Module | red | green | Note |
|------|--------|-----|-------|------|
| 2.1 | `overlay::bitfield` — piece-present bits, BT MSB-first layout, spare-bit rejection | 7 fail /1 | 8/8 ✅ | `from_bytes` rejects wrong length + set spare bits (BEP 3) so peers can't smuggle out-of-range claims. |
| 2.2 | `overlay::layout` — piece geometry (count, short final piece, block bounds) | 4 fail /2 | 6/6 ✅ | `block_in_bounds` uses `checked_add` → rejects offset+len overflow. Shared by protocol + verify. |
| 2.3 | `overlay::sha1` — hand-rolled SHA-1 (FIPS 180-4) | 4 fail /0 | 4/4 ✅ | Verified vs NIST vectors incl. million-'a' multi-block. Dep-free, wasm-safe. |
| 2.4 | `overlay::verify` — `PieceVerifier` (hash check) + `PieceAssembler` (out-of-order/duplicate blocks) | 8 fail /2 | 10/10 ✅ | Compile-fix: derive `Debug` on `PieceVerifier` for `unwrap_err`. Piece marked good only on full-hash match (SRD-FR-025). |
| 2.5 | `overlay::protocol` — messages + compact **binary** codec + `PiecePolicy::validate` | 13 fail /1 | 14/14 ✅ | Resolves SDD open decision #4 → binary (no base64 on block payloads). Bounds-checked `Reader` → truncated/unknown-tag/trailing-bytes rejected, never panics. Validates job/piece/offset/size (SRD-FR-023..027). |
| 2.6 | `overlay::score` — `Scoreboard` sender scoring + ban | 7 fail /0 | 7/7 ✅ | `now` passed in (deterministic, no clock). Invalid pieces/violations → ban with TTL expiry (SRD-FR-022). |
| 2.7 | `overlay::job` — full `JobState` machine + guarded transitions | 6 fail /2 | 8/8 ✅ | 8 states, legal-transition table (SDD §5); terminal states reject moves; bridge's 4-state manager is a subset. |

## Overlay track, Round 3 — Integration & verification

| Step | Action | Result | Note |
|------|--------|--------|------|
| 3.1 | Wire `pub mod overlay` into `lib.rs`; add executable doctest (decode→validate→assemble→verify→score) | ✅ | Doctest doubles as the integration test + usage docs. |
| 3.2 | `cargo test` (full: lib + bin + doc) | ✅ | **61 unit + 1 doctest pass, 0 fail.** (4 pre-existing bridge + 57 new overlay.) |
| 3.3 | `cargo clippy --lib` | ✅ | Zero warnings across overlay. |
| 3.4 | Operator/overlay README + finish branch | 📝 | See `docs/shadowpeer_overlay.md`. Overlay is additive; merges onto whichever `bridge` the other agent lands (only overlap: one `pub mod overlay;` line in `lib.rs`). |
| 3.5 | Kept branch (Option 3) rather than merge | 📝 | Merge would clobber other agent's uncommitted bridge; no remote for PR. Handed off. |

## Overlay track, Round 4 — TURN credentials (SRD-FR-019)

Continuation. Next-highest offline-verifiable, non-colliding requirement: short-lived TURN
credentials — central to the privacy model, uncovered by anyone else, reuses my SHA-1.

| Step | Module | red | green | Note |
|------|--------|-----|-------|------|
| 4.1 | Re-confirm branch after concurrent agent (main tree: crate renamed `shadowpeer`, bridge split — all **uncommitted**, stalled 12h) | ✅ | My branch untouched, 57 tests green. Continue isolated. |
| 4.2 | `overlay::hmac` — HMAC-SHA1 (RFC 2104) over my SHA-1 | 3 fail /0 | 3/3 ✅ | Verified vs RFC 2202 TC1 + TC7 (key>block) + Wikipedia vector. |
| 4.3 | `overlay::base64` — RFC 4648 encode/decode | 5 fail /1 | 6/6 ✅ | RFC 4648 §10 vectors + binary round-trip; rejects bad length/char/mid-padding. |
| 4.4 | `overlay::turn` — coturn REST-API creds: `mint` + `verify` | 5 fail /2 | 7/7 ✅ | `username=<expiry>:<session>`, `password=base64(HMAC(username,secret))`; expiry check + **constant-time** compare; rejects expired/wrong-secret/tampered/malformed. |
| 4.5 | `cargo test` (full) + `cargo clippy --lib` | ✅ | **77 unit + 1 doctest pass.** Clippy: fixed 1 lint (`is_multiple_of`) → **0 warnings**. |
| 4.6 | Verified release too: `cargo test --release` (my branch) | ✅ | 77 unit + 1 doctest green in release; debug+release both clean. |

## Overlay track, Round 5 — Merge into the (now-compiling) main tree + verify

User confirmed the other agent's bridge now builds (`axum` fetched) and chose "merge modules + verify".

| Step | Action | Result | Note |
|------|--------|--------|------|
| 5.1 | `cargo check` on main tree | ✅ | Other agent's `shadowpeer` bridge now compiles (axum available). Integration unblocked. |
| 5.2 | Copy `src/overlay/` + `docs/shadowpeer_overlay.md` into main tree; add `pub mod overlay;` to its `lib.rs` | ✅ | No bridge behavior changed; additive. |
| 5.3 | Fix doctest crate path | ❌→✅ | First guessed `bridge` (misread grep: `[[bin]] name="bridge"`); `[lib]` has no name ⇒ lib crate = package `shadowpeer`. Corrected doctest to `shadowpeer::overlay`. |
| 5.4 | `cargo test --features bridge-bin` (lib + bin + doctests) | ✅ | **82 unit + 1 doctest pass** (73 overlay + 9 bridge coexist); feature-gated `bridge` bin builds with overlay present. |
| 5.5 | Left main-tree merge **uncommitted** | 📝 | Additions (`src/overlay/`, `src/lib.rs +3`, `docs/shadowpeer_overlay.md`) sit beside the other agent's uncommitted bridge; user commits the combined state. Overlay also remains safe on branch `shadowpeer-overlay`. |

## Round 6 — Reconcile the two overlay copies, then merge the branch

Round 5 copied the overlay into the main tree **by content**, so `main` grew its own
`src/overlay/` (landed as `801b5d5`) that then evolved independently, while branch
`shadowpeer-overlay` kept the granular history. Two copies, drifted. Reconciled file by
file before merging; `main` won every code difference.

| Step | Difference | Winner | Note |
|------|-----------|--------|------|
| 6.1 | Formatting throughout (`bitfield`, `protocol`, `sha1`, `turn`, `verify`, `job`) | main | Branch predates the `cargo fmt` pass. Layout only, no semantics. |
| 6.2 | Doctest crate path: `wasm_router::overlay` (branch) vs `shadowpeer::overlay` (main) | main | Crate renamed in `4042951`; the branch path no longer compiles. |
| 6.3 | 5 tests only on `main` — `decode_rejects_bad_utf8_string`, `decode_rejects_bitfield_with_set_spare_bits`, `rejects_zero_length_request`, `rejects_cancel_past_piece_end`, `overlapping_blocks_fill_only_new_positions` | main | Added by `00733f1`; main is a strict superset. |
| 6.4 | `JobState` fail rule: `(AcquiringMetadata\|Downloading, Failed)` (branch) vs `(Queued\|AcquiringMetadata\|Downloading, Failed)` (main) | main | **Not staleness.** `801b5d5` landed the strict rule; `00733f1` loosened it deliberately. `src/bridge/job.rs` fails a job while it is still `Queued` when the scheduler launches no workers (at-capacity path); the strict rule would silently drop that transition and strand the job with no error. |
| 6.5 | `lib.rs` overlay doc comment | main | Main's also credits TURN credential minting; `turn.rs` is present on both. |
| 6.6 | `docs/shadowpeer_sdd.md`, `docs/shadowpeer_srd.md` | main | Branch lines describe the pre-refactor M1 tree ("no coordinator, auth layer, TURN integration yet"); main's describe what now exists. Auto-resolved to main. |
| 6.7 | `docs/shadowpeer_build_log.md` | union | Two parallel Round 1s. Relabelled bridge/overlay tracks; both kept in full. |
| 6.8 | `git merge --no-ff shadowpeer-overlay` into `main`; 8 code conflicts resolved to main | ✅ | Merged `src/` is byte-identical to pre-merge `main` — the branch contributed history, not content. |
| 6.9 | `cargo test --features bridge-bin` on the merged result | ✅ | **156 unit + 3 + 1 + 1 integration + 1 doctest = 162 pass, 0 fail.** |
