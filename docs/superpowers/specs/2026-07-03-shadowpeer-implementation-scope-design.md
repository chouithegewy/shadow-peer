# ShadowPeer — Implementation Scope & Independent Analysis

Date: 2026-07-03
Author: implementation agent (Claude)
Inputs: `shadowpeer_architecture.md`, `docs/shadowpeer_srd.md`, `docs/shadowpeer_sdd.md`, current `src/`.

## 1. What ShadowPeer actually is (my read)

A **privacy-shifting media proxy with an optional browser CDN layer**. Three trust claims,
ranked by how real they are:

1. **Browser ↔ public swarm isolation (real, valuable).** Browsers never announce to trackers/DHT
   and never contact raw peers. Server-side "shadow peers" do all public swarm traffic through
   VPN/Tor egress. This is the genuine, shippable value — "watch a torrent in a browser without
   exposing your IP to the swarm."
2. **Egress privacy (real, standard).** Shadow peers route through VPN or Whonix→Tor→VPN. Well-understood;
   the hardened profile trades ~everything for anonymity and is slow/fragile (architecture note agrees).
3. **Browser-to-browser private swarm over TURN-only WebRTC (novel, weakest ROI).** See §2.

**Trust reality:** this does not make the user anonymous to *themselves-as-operator*. The coordinator +
shadow peer see exactly what each browser fetches. ShadowPeer shifts trust from "the whole internet"
to "the operator" — the seedbox / private-tracker model. That's legitimate but must be stated, not oversold.

## 2. Critical assessment of the private browser swarm

The TURN-only browser swarm is the most complex and least cost-effective piece:

- **Relay-only means you pay for the bandwidth anyway.** Every browser↔browser byte transits your TURN
  server (in + out). The usual P2P win (offload egress to clients) is largely cancelled: you still pay
  relay egress. Both the architecture note and SDD §15 flag this ("TURN relay bandwidth can dominate cost").
- **Remaining real benefit is narrow:** *caching/redundancy* among browsers watching the same content in
  the same window, reducing re-fetch from the shadow peer. Marginal unless many concurrent viewers overlap.
- **Complexity is high:** ICE/TURN, credential minting, signaling relay, piece scheduling, sender scoring,
  OPFS storage, plus the codec problem for MSE.

**Conclusion:** the private swarm is correctly placed *last* in the build order. The pieces of it that are
worth building *early* are the ones that are pure logic and reusable regardless of transport — the **piece
protocol, hash verification, and sender scoring**. Those are security-critical, hard to get right, and
fully unit-testable offline. Building them now de-risks M4 without standing up any TURN/WebRTC infra.

## 3. Highest-value increment nobody has scheduled yet

Current M1 downloads the **entire** file (`wait_until_completed`) before serving a single byte. For media
this is the worst UX. **Sequential-priority streaming (serve-while-downloading)** is a bigger real-world
win than any later phase and belongs early. Feasibility depends on the librqbit 8.1 streaming API; treated
as a candidate this session, deferred with a written note if it proves involved to verify (no live torrent
in CI).

## 4. Scope for THIS autonomous session

Constraint: user is not watching; work must be **compiling + unit-verifiable offline**. TURN, real WebRTC,
live VPN torrents, and a browser fleet cannot be stood up or verified here. So I build the parts that are
load-bearing for the target architecture AND provable now, following SRD milestones M1–M4 and SDD Phases 1–2 + core of 4:

| # | Increment | Serves | Verifiable offline? |
|---|-----------|--------|---------------------|
| 0 | Baseline commit (build+test green) | foundation | yes |
| 1 | Refactor `bridge/mod.rs` god-file into focused modules (`config`, `magnet`, `http`, `job`, `torrent`, `server`) | SDD §4.2, NFR-008; Phase 2 start | yes (build+tests) |
| 2 | Real job state machine: full state set + validated transitions + cancel | SDD §5, SRD-FR-003 | yes (unit) |
| 3 | Overlay **piece protocol** core: message envelope encode/decode + validation rules | SRD-FR-023..027, SDD §8 | yes (unit) |
| 4 | **Piece hash verification** (SHA-1 piece hashing) | SRD-FR-025 | yes (unit) |
| 5 | **Sender scoring / ban** logic | SRD-FR-022, SDD §8 | yes (unit) |
| 6 | Wire endpoints: `DELETE /api/jobs/{id}` (cancel), `/api/jobs/{id}/metadata`, `/api/jobs/{id}/pieces` | SDD §6 | yes (build; manual curl) |
| 7 | Operator README + compact build log | Phase 1 docs, NFR-009/010 | n/a |

**Explicitly OUT of scope this session** (documented, not built): standing up TURN, live WebRTC signaling
transport, real VPN/Whonix egress chain, qBittorrent/libtorrent adapter, durable DB, MSE/transcode pipeline,
per-browser shadow peers. These need infrastructure I cannot verify autonomously; building them blind would
violate "report outcomes faithfully."

## 5. Method

- TDD (superpowers:test-driven-development) for pure-logic pieces (2–5): red → green → refactor.
- Every step + every failed try logged compactly to `docs/shadowpeer_build_log.md`.
- Small commits per increment on a feature branch; verify (`cargo test`) before each claim of done.
- Do not break the unrelated `race_endpoints` wasm demo in `lib.rs`.

## 6. Non-goals / guardrails

Legitimate privacy/media software, user-owned repo, authorized development. No detection-evasion-for-attack,
no DoS, no mass targeting. The Tor/VPN egress is a privacy boundary, not attack infrastructure.
