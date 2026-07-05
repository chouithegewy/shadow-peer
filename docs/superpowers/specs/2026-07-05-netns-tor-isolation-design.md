# ShadowPeer — Tor-only Network-Namespace Isolation (`netns_tor.sh`)

Date: 2026-07-05
Author: implementation agent (Claude)
Inputs: `tests/live/tor_smoke_test.sh`, `tests/README.md`, `shadowpeer_architecture.md`,
`src/bridge/config.rs`, `src/bridge/proxy.rs`, `docs/superpowers/specs/2026-07-03-shadowpeer-implementation-scope-design.md`.

## 1. Problem — the no-leak gap

The Layer-3 smoke test (`tests/live/tor_smoke_test.sh`) proves a download completes over Tor and
that the bridge makes **zero** non-loopback connections *in the happy path*. But its own header
(lines 10–11) and `tests/README.md` (Layer-3 row + line 38) concede that a **real** no-leak
guarantee needs the workload running "inside a Tor-only network namespace or a Whonix workstation."

The bridge honoring `socks5h://127.0.0.1:9050` is a **convention enforced only by the code path**,
not a boundary. A librqbit regression, a misparsed magnet, or a future config change could open a
direct socket and deanonymize the operator's infrastructure to the public swarm. We want that
boundary enforced by the OS, and we want it **lighter** than the full Whonix→Tor→VPN VM chain the
SDD describes as the "hardened" profile ("slow and fragile").

## 2. Goals / non-goals

**Goals**
- A **reusable primitive**: build a namespace whose only egress is Tor; run anything inside it.
- **Fail-closed by construction** — a stray direct connection must be *impossible*, not merely
  *disallowed by a rule*.
- Keep Tor SOCKS on **loopback inside the namespace**, because the bridge refuses a non-loopback
  SOCKS address (`config.rs:44`).
- **Prove** the isolation, not just assert it.
- Serve two workloads unchanged: the real `bridge` binary and the existing smoke test.

**Non-goals**
- Not the VPN exit hop. This is the Tor-only middle tier; it *composes* with a VPN/Whonix outer
  layer but does not implement one.
- Not per-browser namespaces (SDD "advanced mode").
- Does not change the trust reality: the operator still sees what each browser fetches
  (2026-07-03 spec §1). This contains *network leaks*, not operator visibility.
- Linux `netns` only; no Windows/macOS path.

## 3. Approach chosen, and alternatives

**Chosen: routeless namespace + host Arti + loopback SOCKS shim + nftables lockdown.**
The namespace is joined to the host by a veth `/30` and given **no default route**; the host does
**not** forward or masquerade it. So every destination except the directly-connected host veth IP is
simply *unreachable* — for every uid, every protocol. The guarantee is the **absence of a route**,
which is the strongest and simplest-to-reason property available. Arti runs on the host (full
internet) with SOCKS bound to the host end of the veth; an in-namespace `socat` shim re-presents it
on `127.0.0.1:9050` for the bridge. An in-namespace nftables ruleset narrows the one reachable veth
IP down to just the SOCKS port (defense-in-depth over the routing guarantee).

**Alternatives considered**
- **(A) Tor-in-namespace + uid-owner firewall (Whonix-lite).** The namespace gets NAT'd internet
  access, Tor runs inside on loopback, and an nftables owner rule permits only Tor's uid to egress.
  *Lighter to wire, SOCKS naturally on loopback* — but the fail-closed property rests entirely on a
  correct owner rule. One rule mistake is a silent leak. Rejected: routing-based containment is a
  stronger guarantee for the same purpose.
- **(B) Full Whonix→Tor→VPN VM chain** (SDD hardened profile). Adds a VPN exit hop and VM isolation;
  strongest anonymity but heavy, slow, fragile. This script is the deliberately lighter tier and
  **composes** with (B) — run it *inside* a Whonix workstation later for the full chain.

**Tor implementation: Arti**, matching the project's existing egress (`proxy.rs`), invoked on the
host with the same flags the bridge already uses (`proxy --disable-fs-permission-checks -o
proxy.socks_listen=…`).

## 4. Architecture

```
   host root ns                         namespace  ${SP_NS}
 +--------------------------+         +-------------------------------+
 |  arti proxy              |         |  socks shim  127.0.0.1:9050   |
 |   SOCKS ${HOST_IP}:9050  | <==veth==>   -> ${HOST_IP}:9050         |
 |  (full internet)         |  /30    |  bridge      127.0.0.1:8787   |
 +--------------------------+  no      |  (BRIDGE_SKIP_ARTI_START=1)  |
       ^ real Tor egress      default  |  NO default route, NO NAT     |
                              route     +-------------------------------+
```

Components: the namespace; the veth `/30` (no default route, no NAT — the guarantee); host Arti
bound to the host veth IP; the in-namespace loopback SOCKS shim; the in-namespace nftables lockdown;
the `publish` relay that re-exposes an in-namespace loopback service to host loopback for the browser.

Delivered as a `netns_tor.sh` harness with subcommands: **`up`** (build), **`down`** (idempotent
teardown), **`exec -- <cmd>`** (run inside; drops back to `$SUDO_USER`), **`publish <port>`** (expose
a service), **`status`** (prove isolation).

## 5. Data flow

- **Egress (TCP):** `bridge` (ns) → `127.0.0.1:9050` SOCKS shim → `${HOST_IP}:9050` Arti (root ns)
  → Tor → internet.
- **DNS:** librqbit dials a **locally-resolved** `SocketAddr` through `socks5://` — it does *not* use
  `socks5h` proxy-side DNS (`src/bridge/torrent.rs:85`), so the namespace needs its own resolver.
  Arti also serves a DNS port on `${HOST_IP}:9053`; an in-namespace stub at `127.0.0.1:53` (netns
  `resolv.conf` → `nameserver 127.0.0.1`) forwards to it, so names resolve **over Tor** and a resolver
  leak is impossible — there is no route to any other DNS server. This closes the DNS gap
  `tests/README.md` records as still-open.
- **Ingress (browser):** host `127.0.0.1:PORT` → `publish` relay → nested `socat` into the namespace
  → `bridge` `127.0.0.1:PORT`. The relay rides loopback on both ends, so it needs no veth-inbound
  firewall opening.

## 6. Fail-closed semantics & error handling

- No default route + no NAT ⇒ any non-SOCKS destination returns *network unreachable* immediately,
  for every process regardless of uid. This is the acceptance-critical property.
- The nftables ruleset (policy `drop`) permits only `lo`, established/related, new TCP to
  `${HOST_IP}:${SOCKS_PORT}` (SOCKS), and new UDP/TCP to `${HOST_IP}:${SP_DNS_PORT}` (Arti DNS). If
  `nft` is absent, isolation degrades gracefully to routing-only (a warning is printed).
- `up` installs an `ERR` trap that runs `down` on any failure, so a partial build never lingers.
- Arti and the shim are waited on with bounded timeouts; `up` hard-fails (and rolls back) if either
  does not open its port.
- `down` is idempotent (missing namespace / links / pidfiles are non-errors).

## 7. Security properties & threat-model alignment

- **Closes** the operator-deanonymization gap the smoke test explicitly leaves open.
- **Also closes the DNS gap:** name resolution is forced through Arti's DNS port and no other DNS
  route exists, so the `socks5://`/local-resolver DNS leak `tests/README.md` flags is eliminated
  inside the namespace.
- **Trust reality unchanged:** this is a leak-containment boundary, not anonymity-from-self. Consistent
  with 2026-07-03 spec §1 and the guardrails in §10.
- **Residual risks (out of scope):** trust in the chosen Tor exit; a compromised-root host defeats any
  netns; traffic-analysis at the Tor layer; the `publish` relay widens the bridge's exposure to host
  *loopback only* (not the network).

## 8. Verification / testing

| Tier | Where | Checks |
|------|-------|--------|
| Offline (CI/sandbox) | this repo, no root | `bash -n`; dispatcher + guards (root-guard message, unknown-command, `--help`); optional `shellcheck` gate |
| Host acceptance | chilos.dev, root | `status`: **(1)** namespace has no default route, **(2)** a direct `curl`/connect to a public IP is **blocked**, **(3)** SOCKS reachable at `127.0.0.1:9050`, **(4, live)** egress seen as Tor (`check.torproject.org` → `IsTor:true`), **(5)** a direct connection to a public resolver (`1.1.1.1:53`) is **blocked**, **(6, live)** in-namespace resolution works via Arti DNS (`getent hosts check.torproject.org`) |
| Strengthened Layer-3 | chilos.dev, root | run `tor_smoke_test.sh` **through** the namespace: `netns_tor.sh exec -- env BRIDGE_SKIP_ARTI_START=1 tests/live/tor_smoke_test.sh` |

`status` **is** the acceptance test — assertions (1)–(2) are precisely the guarantee the Layer-3 note
says it cannot make on its own.

## 9. Scope of the change

- **New:** `tests/live/netns_tor.sh` — the harness (namespace, veth, host Arti with SOCKS **and DNS**
  ports, in-namespace SOCKS + DNS shims, nftables lockdown, publish relay). A DNS-less v0 sketch is
  already in the working tree; the plan's first task brings it up to this spec.
- **New:** `tests/live/netns_tor_offline_test.sh` — offline contract tests (dispatcher + guards).
- **Edits (planned):** a pointer from `tor_smoke_test.sh`'s header and the `tests/README.md` Layer-3
  row to this harness; and, because the namespace now routes DNS over Tor, close the `tests/README.md`
  "DNS … NOT proven yet" bullet.

## 10. Non-goals / guardrails

Legitimate privacy/media software, user-owned repo, authorized development. This is a leak-containment
boundary for the operator's own egress — **a privacy boundary, not attack infrastructure**. No
detection-evasion-for-attack, no DoS, no mass targeting, tested against public-domain content only.
