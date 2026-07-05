# Tor-only Network-Namespace Isolation — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship `tests/live/netns_tor.sh`, a harness that runs the ShadowPeer bridge inside a Linux network namespace whose only egress is Tor, so a stray direct connection (or DNS query) fails closed by the absence of any other route.

**Architecture:** A routeless veth `/30` joins the namespace to the host; the host runs Arti (SOCKS + DNS) bound to the host end of the veth, and never forwards or masquerades the subnet. In-namespace `socat` shims re-present SOCKS on `127.0.0.1:9050` and DNS on `127.0.0.1:53` (both required because the bridge rejects a non-loopback SOCKS address and librqbit resolves names locally). An nftables ruleset narrows the one reachable veth IP to just those two ports.

**Tech Stack:** Bash, iproute2 (`ip netns`, veth), `socat`, `nftables`, Arti (Tor). No Rust changes.

**Design doc:** `docs/superpowers/specs/2026-07-05-netns-tor-isolation-design.md`.

## Global Constraints

- **Linux only**; every subcommand except `--help` requires **root** at runtime.
- **Tor SOCKS must appear on `127.0.0.1` inside the namespace** — the bridge refuses a non-loopback SOCKS address (`src/bridge/config.rs:44`).
- **The bridge runs inside with `BRIDGE_SKIP_ARTI_START=1`** — Arti is external (on the host), so the bridge must reuse the shim's listener, not spawn its own.
- **DNS must route through Tor.** librqbit dials a locally-resolved `SocketAddr` via `socks5://` and rejects `socks5h` (`src/bridge/torrent.rs:85`); the namespace therefore needs its own resolver, and it must be Arti's DNS port so names resolve over Tor.
- **Fail-closed = absence of route.** No default route, no NAT, no `ip_forward` for the veth subnet. nftables is defense-in-depth, not the primary guarantee.
- **Egress engine is Arti**, invoked with the same flags the bridge uses (`proxy --disable-fs-permission-checks -o proxy.socks_listen=…`; `src/bridge/proxy.rs:57`).
- **No new Rust crates** (offline build sandbox). Host tools (`ip`, `socat`, `arti`, `nft`) are installed on the Tor host, not fetched by cargo.
- **Commits:** conventional-commit style; end each message with `Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>`.
- **Guardrails:** a leak-containment boundary for the operator's own egress — a privacy boundary, not attack infrastructure. Public-domain content only.
- **Host-gated steps** are marked `[HOST]` — they need root + Arti + live Tor and run on chilos.dev, not in the offline sandbox. Steps without that marker run anywhere.

## File Structure

- `tests/live/netns_tor.sh` — the harness (a DNS-less v0 sketch is already in the working tree, uncommitted; Task 1 completes it and commits). Subcommands: `up | down | exec | publish | status`.
- `tests/live/netns_tor_offline_test.sh` — **new**; asserts the no-root contract (syntax, `--help`, root-guard, unknown-command). The only automated tests runnable offline.
- `tests/live/tor_smoke_test.sh` — **modify** header only (point at the harness).
- `tests/README.md` — **modify**: Layer-3 row + a "Hardened Layer-3" runbook, and close the DNS "not proven yet" bullet.

---

### Task 1: Complete the harness — DNS-over-Tor

The working-tree sketch already builds the routeless namespace, host Arti (SOCKS only), the SOCKS shim, nft lockdown, `publish`, and `status` checks 1–4. This task adds the DNS path so real downloads resolve names over Tor, and adds `status` checks 5–6.

**Files:**
- Modify: `tests/live/netns_tor.sh`

**Interfaces:**
- Produces: env knob `SP_DNS_PORT` (default `9053`); a `127.0.0.1:53` resolver inside the namespace; `status` checks `direct DNS blocked` and `in-namespace DNS resolves`.
- Consumes: existing helpers `start_bg`, `nsx`, `check`, `kill_pidfile`, `info`; env vars `SP_NS`, `HOST_IP`, `ARTI_BIN`, `ARTI_HOME`.

- [ ] **Step 1 `[HOST]`: Confirm the installed Arti serves a DNS port**

Run: `arti proxy --help 2>&1 | grep -i dns` — or check the config reference for `proxy.dns_listen`.
Expected: a DNS-proxy option is present.
If **absent** (older/feature-trimmed Arti build), use one fallback and set `SP_DNS_PORT` at it: (a) rebuild/obtain an Arti with the DNS proxy feature; (b) run the C `tor` daemon with `DNSPort <HOST_IP>:9053` alongside Arti; (c) install `dns2socks` pointing at the SOCKS port. Record the choice in the runbook (Task 3).

- [ ] **Step 2: Add the `SP_DNS_PORT` knob**

Find:
```bash
: "${SP_SOCKS_PORT:=9050}"
: "${ARTI_BIN:=arti}"
```
Replace with:
```bash
: "${SP_SOCKS_PORT:=9050}"
: "${SP_DNS_PORT:=9053}"
: "${ARTI_BIN:=arti}"
```

- [ ] **Step 3: Give Arti a DNS listener**

Find the Arti launch and add the `dns_listen` override:
```bash
  info "starting host Arti SOCKS ${HOST_IP}:${SP_SOCKS_PORT} + DNS ${HOST_IP}:${SP_DNS_PORT}"
  start_bg arti -- env "HOME=${ARTI_HOME}" \
    "${ARTI_BIN}" proxy --disable-fs-permission-checks \
      -o "proxy.socks_listen=\"${HOST_IP}:${SP_SOCKS_PORT}\"" \
      -o "proxy.dns_listen=\"${HOST_IP}:${SP_DNS_PORT}\""
```
(The `wait_port` line that follows is unchanged — it still waits on the SOCKS port.)

- [ ] **Step 4: Open the DNS ports in the nftables output chain**

In the `nft -f -` heredoc, immediately after the SOCKS accept line, add two lines:
```
	    ip daddr ${HOST_IP} tcp dport ${SP_SOCKS_PORT} accept
	    ip daddr ${HOST_IP} udp dport ${SP_DNS_PORT} accept
	    ip daddr ${HOST_IP} tcp dport ${SP_DNS_PORT} accept
```
(Leading whitespace is a literal tab so the `<<-EOF` still strips it; nft ignores indentation regardless.)

- [ ] **Step 5: Point the namespace resolver at a Tor-backed stub**

Immediately after the in-namespace SOCKS shim block (before `trap - ERR`), insert:
```bash
  # DNS: librqbit resolves target names locally (socks5://, not socks5h --
  # src/bridge/torrent.rs:85), so the namespace needs a resolver. Forward a
  # 127.0.0.1:53 stub to Arti's DNS port, so names resolve over Tor and cannot
  # leak -- no route to any other resolver exists.
  mkdir -p "/etc/netns/${SP_NS}"
  printf 'nameserver 127.0.0.1\noptions timeout:5 attempts:2\n' >"/etc/netns/${SP_NS}/resolv.conf"
  info "starting in-namespace DNS stub 127.0.0.1:53 -> ${HOST_IP}:${SP_DNS_PORT} (UDP+TCP)"
  start_bg dns-shim-udp -- \
    ip netns exec "${SP_NS}" \
      socat "UDP4-LISTEN:53,bind=127.0.0.1,fork,reuseaddr" "UDP4:${HOST_IP}:${SP_DNS_PORT}"
  start_bg dns-shim-tcp -- \
    ip netns exec "${SP_NS}" \
      socat "TCP4-LISTEN:53,bind=127.0.0.1,fork,reuseaddr" "TCP4:${HOST_IP}:${SP_DNS_PORT}"
```
(`ip netns exec` bind-mounts `/etc/netns/${SP_NS}/resolv.conf` over `/etc/resolv.conf` for processes it starts, so `exec`'d workloads pick up the stub automatically.)

- [ ] **Step 6: Add DNS assertions to `status`**

In `cmd_status`, after check #3 (SOCKS reachable) and before check #4 (Tor), insert:
```bash
  # 5. A direct connection to a public DNS resolver MUST fail closed.
  check "direct DNS to 1.1.1.1:53 is blocked" blocked \
    nsx timeout 5 socat -u OPEN:/dev/null TCP4:1.1.1.1:53
  # 6. Live: in-namespace name resolution works (through Arti DNS, over Tor).
  if nsx timeout 15 getent hosts check.torproject.org >/dev/null 2>&1; then
    printf '  [PASS] in-namespace DNS resolves via Arti (over Tor)\n'; ok=$((ok+1))
  else
    printf '  [WARN] in-namespace DNS did not resolve (Arti DNS unsupported? bootstrapping? see arti.log)\n'
  fi
```

- [ ] **Step 7: Tear the DNS path down in `cmd_down`**

After the `kill_pidfile socks-shim` line add:
```bash
  kill_pidfile dns-shim-udp
  kill_pidfile dns-shim-tcp
```
And after the namespace is deleted (near the existing `rm -rf "${SP_STATE_DIR}"`), add:
```bash
  rm -rf "/etc/netns/${SP_NS}"
```

- [ ] **Step 8: Update the header comment**

After the topology paragraph in the header, add:
```
#   DNS: librqbit resolves target names locally and dials via socks5:// (it
#   rejects socks5h -- src/bridge/torrent.rs:85), so the namespace runs a stub
#   on 127.0.0.1:53 forwarding to Arti's DNS port on ${HOST_IP}:9053. Names
#   resolve over Tor; with no other route, a DNS leak is impossible.
```
And append `SP_DNS_PORT=9053` to the "Env knobs" line.

- [ ] **Step 9: Syntax check**

Run: `bash -n tests/live/netns_tor.sh`
Expected: no output, exit 0.

- [ ] **Step 10 `[HOST]`: Acceptance — `status` shows the DNS checks green**

Run:
```bash
sudo tests/live/netns_tor.sh up
sudo tests/live/netns_tor.sh status
```
Expected: `status` prints `[PASS] direct DNS to 1.1.1.1:53 is blocked` and (after Tor bootstrap) `[PASS] in-namespace DNS resolves via Arti (over Tor)`, and ends `summary : N passed, 0 failed`. Then `sudo tests/live/netns_tor.sh down`.

- [ ] **Step 11: Commit**

```bash
git add tests/live/netns_tor.sh
git commit -m "feat(test): Tor-only netns harness with DNS-over-Tor

Runs the bridge inside a routeless network namespace whose only egress
is Arti (SOCKS + DNS). librqbit resolves locally (socks5://), so DNS is
forced through Arti's DNS port -- closing the leak tests/README.md notes.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>"
```

---

### Task 2: Offline contract tests

Lock the externally-observable behaviour that CAN be checked without root, so future edits can't silently regress the dispatcher or the safety guards.

**Files:**
- Create: `tests/live/netns_tor_offline_test.sh`

**Interfaces:**
- Consumes: `tests/live/netns_tor.sh`'s CLI surface (`--help`, `up|down|status|exec|publish`, unknown command) and its root-guard message `must run as root`.

- [ ] **Step 1: Write the test**

Create `tests/live/netns_tor_offline_test.sh`:
```bash
#!/usr/bin/env bash
# Offline contract tests for netns_tor.sh -- the paths that need no root.
# The namespace runtime (up/status/exec/publish) is verified on a Tor host;
# see tests/README.md "Hardened Layer-3". Exit: 0 all pass, 1 any fail.
set -u
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
S="$here/netns_tor.sh"
pass=0; fail=0
ok()  { printf '  [PASS] %s\n' "$1"; pass=$((pass+1)); }
bad() { printf '  [FAIL] %s\n' "$1"; fail=$((fail+1)); }
run() { out="$("$S" "$@" 2>&1)"; st=$?; }   # sets $out, $st

bash -n "$S" && ok "bash -n clean" || bad "bash -n clean"
[ -x "$S" ] && ok "script is executable" || bad "script is executable"

run --help
{ [ "$st" -eq 0 ] && printf '%s' "$out" | grep -q "Tor-only"; } \
  && ok "--help works" || bad "--help works"

if [ "$(id -u)" -ne 0 ]; then
  for cmd in up down status exec publish; do
    run "$cmd"
    { [ "$st" -eq 1 ] && printf '%s' "$out" | grep -q "must run as root"; } \
      && ok "root guard: $cmd" || bad "root guard: $cmd"
  done
else
  printf '  [SKIP] root-guard checks (running as root)\n'
fi

run frobnicate
{ [ "$st" -eq 1 ] && printf '%s' "$out" | grep -q "unknown command"; } \
  && ok "unknown command rejected" || bad "unknown command rejected"

echo; echo "offline: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
```

- [ ] **Step 2: Make it executable and run it**

Run: `chmod +x tests/live/netns_tor_offline_test.sh && bash tests/live/netns_tor_offline_test.sh`
Expected: every line `[PASS]`, final line `offline: 9 passed, 0 failed`, exit 0.

- [ ] **Step 3: Prove the tests have teeth (red check)**

Temporarily break the dispatcher: in `netns_tor.sh` change `  up)      shift; cmd_up "$@" ;;` to `  upX)     shift; cmd_up "$@" ;;`.
Run: `bash tests/live/netns_tor_offline_test.sh`
Expected: `[FAIL] root guard: up` (now `up` hits the unknown-command path, not the root guard), non-zero exit.
Revert the change and re-run — expected: back to all green.

- [ ] **Step 4: Commit**

```bash
git add tests/live/netns_tor_offline_test.sh
git commit -m "test(live): offline contract tests for netns_tor.sh

Locks the dispatcher + root/unknown-command guards (the no-root surface).
Namespace runtime stays host-verified via status/runbook.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>"
```

---

### Task 3: Integrate into the test ladder

Point the existing Layer-3 assets at the harness and record that it closes the leak gaps the docs flag as open.

**Files:**
- Modify: `tests/live/tor_smoke_test.sh` (header comment)
- Modify: `tests/README.md`

- [ ] **Step 1: Name the harness in the smoke-test header**

In `tests/live/tor_smoke_test.sh`, find:
```bash
# What a green run proves and the DNS caveat it does NOT close are documented in
# drive_download.py. For a real no-leak guarantee, run this whole script inside a Tor-only
# network namespace or a Whonix workstation.
```
Replace with:
```bash
# What a green run proves and the DNS caveat it does NOT close are documented in
# drive_download.py. For a real no-leak guarantee, run this whole script inside the
# Tor-only namespace built by tests/live/netns_tor.sh (or a Whonix workstation):
#     sudo tests/live/netns_tor.sh up
#     sudo tests/live/netns_tor.sh exec -- env BRIDGE_SKIP_ARTI_START=1 tests/live/tor_smoke_test.sh
```

- [ ] **Step 2: `bash -n` the smoke test**

Run: `bash -n tests/live/tor_smoke_test.sh`
Expected: no output, exit 0.

- [ ] **Step 3: Add a "Hardened Layer-3" runbook to `tests/README.md`**

After the `## Running them` code block, add:
```markdown
## Hardened Layer-3 — inside the Tor-only namespace

`tests/live/netns_tor.sh` runs the bridge (or the smoke test) inside a network
namespace whose only egress is Tor, turning Layer-3's happy-path covertness into
an enforced no-leak guarantee. Needs root + Arti + live Tor (a Tor host, e.g.
chilos.dev). Offline contract check (no root): `bash tests/live/netns_tor_offline_test.sh`.

    sudo tests/live/netns_tor.sh up          # routeless netns + host Arti (SOCKS+DNS)
    sudo tests/live/netns_tor.sh status      # asserts: no default route; direct TCP+DNS
                                             # blocked; SOCKS reachable; egress IsTor=true
    sudo tests/live/netns_tor.sh exec -- \
         env BRIDGE_SKIP_ARTI_START=1 tests/live/tor_smoke_test.sh
    sudo tests/live/netns_tor.sh down

If your Arti build lacks a DNS proxy (`proxy.dns_listen`), set `SP_DNS_PORT` at a
`tor` `DNSPort` or a `dns2socks` forwarder instead (see the implementation plan).
```

- [ ] **Step 4: Close the DNS "not proven yet" bullet**

In `tests/README.md`, find the bullet starting `- **DNS.** Layer 3's covertness check watches TCP egress…` through `…a documented DNS gap.` and replace its final two sentences:
```markdown
  `socks_proxy_url` note). Closing this needs a Tor-only network namespace / Whonix, or a
  librqbit patch that accepts `socks5h`. Until then the "server traffic is covert" claim has
  a documented DNS gap.
```
with:
```markdown
  `socks_proxy_url` note). A bare `tor_smoke_test.sh` run still has this gap; running it under
  `netns_tor.sh` (see Hardened Layer-3) closes it — DNS is forced through Arti's DNS port, and
  no other route exists — so the covertness claim holds inside the namespace.
```

- [ ] **Step 5: Update the Layer-3 status cell**

In the layers table, find the Layer-3 row's Status cell `✍️ written, run on host` and replace with:
```
✍️ written; hardened via netns_tor.sh
```

- [ ] **Step 6: Verify the doc edits**

Run: `grep -n "netns_tor.sh" tests/README.md tests/live/tor_smoke_test.sh`
Expected: matches in the smoke-test header, the Hardened Layer-3 section, the DNS bullet, and the offline-check line.

- [ ] **Step 7: Commit**

```bash
git add tests/live/tor_smoke_test.sh tests/README.md
git commit -m "docs(test): wire Layer-3 to the Tor-only netns harness

Point the smoke test + README at netns_tor.sh, add a Hardened Layer-3
runbook, and close the DNS gap now that the namespace routes DNS over Tor.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>"
```

---

## Self-Review

**Spec coverage:**
- §3 routeless netns + host Arti + SOCKS shim + nft → the existing sketch (Task 1 baseline) + Task 1 edits. ✅
- §5 DNS-over-Tor → Task 1 Steps 2–8. ✅
- §6 fail-closed (no route; nft incl. DNS) → Task 1 Steps 4–5; asserted in `status` (checks 1,2,5). ✅
- §7 security properties → asserted by `status`; runbook in Task 3. ✅
- §8 verification: offline tier → Task 2; host tier (checks 1–6) → Task 1 Step 10 + Task 3 runbook; strengthened Layer-3 → Task 3 Step 1/runbook. ✅
- §9 scope (new harness, new offline test, smoke-test + README edits) → Tasks 1–3. ✅

**Placeholder scan:** No TBD/TODO; every code step shows complete code; the one branch requiring host judgement (Arti DNS availability, Task 1 Step 1) lists concrete fallbacks. ✅

**Type/name consistency:** `SP_DNS_PORT`, `dns-shim-udp`, `dns-shim-tcp`, `SP_NS`, `HOST_IP` used identically across Tasks 1–3; `kill_pidfile`/`start_bg`/`check`/`nsx` match the existing sketch's helpers; root-guard string `must run as root` matches what Task 2 greps for. ✅

## Execution Handoff

Plan complete and saved to `docs/superpowers/plans/2026-07-05-netns-tor-isolation.md`. Note that Tasks 1 and 3 include `[HOST]` steps that only run on a root Tor host (chilos.dev); the offline steps (syntax, contract tests, doc-edit greps) run anywhere.
