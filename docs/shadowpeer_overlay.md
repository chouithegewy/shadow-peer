# ShadowPeer Overlay Core

Status: implemented (this branch, `shadowpeer-overlay`). Dependency-free, offline-tested.

The overlay core is the security-critical, transport-agnostic heart of the ShadowPeer
**private browser swarm** (SRD §5.3–5.4, SDD §8): the piece-exchange protocol, its
validation, client-side hash verification, sender scoring, the job state machine, and
short-lived TURN credential minting (SRD-FR-019).

It is deliberately **pure logic** — no I/O, no async, no external crates — so it:

- compiles for both the native bridge and a future wasm browser client (`src/overlay/`);
- is exhaustively unit-testable **before** any TURN/WebRTC transport exists (it needs
  none of it to be correct); and
- adds zero dependencies (hand-rolled SHA-1), so it builds in the offline sandbox and
  merges cleanly onto whatever `src/bridge/` refactor lands (the only file it shares is
  one `pub mod overlay;` line in `src/lib.rs`).

Run it: `cargo test --lib overlay` · `cargo clippy --lib` · docs `cargo doc --open`.
Current status: **73 overlay unit tests + 1 integration doctest, all green; 0 clippy warnings.**

## Module map

| Module | Responsibility | Key types | Tests |
|--------|----------------|-----------|-------|
| `overlay::bitfield` | Piece-present bits, BitTorrent MSB-first layout | `Bitfield` | 8 |
| `overlay::layout` | Piece geometry; overflow-safe block-bounds checks | `PieceLayout` | 6 |
| `overlay::sha1` | Hand-rolled SHA-1 (FIPS 180-4) | `sha1()` | 4 |
| `overlay::verify` | Assemble blocks; verify piece against trusted hash | `PieceAssembler`, `PieceVerifier` | 10 |
| `overlay::protocol` | Message model, binary codec, policy validation | `Envelope`, `OverlayMessage`, `PiecePolicy` | 14 |
| `overlay::score` | Sender scoring & banning | `Scoreboard`, `Event` | 7 |
| `overlay::job` | Job lifecycle state machine | `JobState` | 8 |
| `overlay::hmac` | HMAC-SHA1 (RFC 2104) | `hmac_sha1()` | 3 |
| `overlay::base64` | base64 encode/decode (RFC 4648) | `encode`, `decode` | 6 |
| `overlay::turn` | Short-lived TURN credential mint/verify | `mint`, `verify`, `TurnCredential` | 7 |

## Security guarantees (what validation rejects)

A message may be well-formed on the wire yet violate policy. Peers **decode first, then
`PiecePolicy::validate`**. Rejected (SRD-FR-023..027):

- **Wrong job** — envelope `job_id` ≠ the job's id.
- **Unknown piece** — `have`/`want`/block piece index ≥ piece count.
- **Out-of-bounds block** — `[offset, offset+length)` outside the piece (short final
  piece respected; `offset+length` overflow rejected).
- **Oversized block** — length > negotiated `max_block_length`.
- **Empty interest** — a `want` with no pieces.
- **Mismatched bitfield** — length ≠ torrent piece count (and set spare bits are rejected
  at decode, so out-of-range claims cannot be smuggled).

A completed piece is marked present **only** when its SHA-1 matches trusted metadata
(`PieceVerifier`). Peers that deliver invalid pieces or violate the protocol lose score
and are banned past a threshold (`Scoreboard`).

The decoder is bounds-checked and never panics or over-allocates on hostile input:
truncated, unknown-tag, and trailing-byte inputs return typed `DecodeError`s.

## Binary wire format

Chosen over JSON (SDD open decision #4) so block payloads carry no base64 overhead and
framing is unambiguous. All integers big-endian. `str` = `u16` length + UTF-8 bytes.

**Envelope:** `str job_id` · `str message_id` · `u8 type` · type-specific payload.
After a complete message, **any trailing byte is an error.**

| Type | Tag | Payload |
|------|-----|---------|
| `bitfield` | 1 | `u32 num_pieces` · `ceil(num_pieces/8)` bytes (MSB-first; spare bits zero) |
| `have` | 2 | `u32 piece` |
| `want` | 3 | `u32 count` · `count × u32 piece` |
| `request` | 4 | `u32 piece` · `u32 offset` · `u32 length` |
| `block` | 5 | `u32 piece` · `u32 offset` · `u32 data_len` · `data_len` bytes |
| `cancel` | 6 | `u32 piece` · `u32 offset` · `u32 length` |
| `error` | 7 | `str code` · `str message` |

A browser client implements this with a `DataView`; there is no ambiguity or hidden
framing. See the runnable example in the `overlay` module docs (`cargo doc`).

## Job state machine (SDD §5)

```
created → queued → acquiring_metadata → downloading → ready
  ├─ created|queued|acquiring_metadata|downloading → canceled
  ├─ queued|acquiring_metadata|downloading|ready   → expired
  └─ acquiring_metadata|downloading                → failed   (terminal: canceled/failed/expired)
```

`JobState::transition` refuses illegal moves instead of corrupting state. The bridge's
existing four-state manager (`queued/downloading/ready/failed`) is a strict subset.

## TURN credentials (SRD-FR-019)

`overlay::turn` implements the widely-deployed coturn REST-API scheme
(draft-uberti-behave-turn-rest), so the coordinator can hand browsers ephemeral,
self-expiring relay credentials without pushing per-session state to the TURN server:

```text
username = "<unix-expiry>:<session>"
password = base64( HMAC-SHA1( username, shared_secret ) )
```

`mint(secret, session, now, ttl)` produces a `TurnCredential`; `verify(secret, username,
password, now)` recomputes the HMAC, checks the embedded expiry, and compares in
**constant time** (`TurnError::{Expired, BadSignature, Malformed}`). The coordinator and
the TURN deployment share only the secret. Layered on `overlay::hmac` + `overlay::base64`,
both independently vector-tested (RFC 2202 / RFC 4648), so nothing new is downloaded.

## How the bridge/coordinator uses this

The overlay core exposes the *decisions*; the bridge owns *transport and storage*:

- On WebRTC DataChannel bytes → `Envelope::decode` → `PiecePolicy::validate`; on error,
  `Scoreboard::record(peer, Event::Violation, now)`.
- On a `block` for an in-flight request → `PieceAssembler::add_block`; when complete →
  `PieceVerifier::verify_piece`; `Verified` ⇒ store to OPFS + broadcast `have` +
  `Event::ValidPiece`; `HashMismatch` ⇒ `Event::InvalidPiece`.
- Coordinator job lifecycle → `JobState::transition`.
- On browser join / signaling → `turn::mint(secret, session, now, ttl)` to hand out
  relay credentials; the TURN server validates them with `turn::verify`.

Nothing here contacts the public swarm; it only reasons about pieces already bound to
trusted torrent metadata from the coordinator (SRD-CR-001).

## Not in this branch (needs infrastructure, deferred)

Live WebRTC signaling transport, a deployed TURN server, OPFS storage bindings, and wiring
into the bridge HTTP API. Those depend on a running relay / real browser / the concurrent
bridge refactor, none of which is verifiable offline. TURN *credential* logic is done here
(`overlay::turn`); only the relay deployment is external. The overlay core is built so what
remains is integration wiring, not redesign.
