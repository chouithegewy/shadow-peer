#!/usr/bin/env bash
# netns_tor.sh -- a lightweight "Tor-only" Linux network namespace for ShadowPeer.
#
#   The lighter alternative to the Whonix VM -> Tor -> VPN chain in
#   shadowpeer_architecture.md. It closes the no-leak gap that tor_smoke_test.sh
#   and tests/README.md call out: instead of *trusting* the bridge to only ever
#   speak socks5h://127.0.0.1:9050, it runs the bridge inside a namespace that
#   has NO route to the internet except a Tor SOCKS endpoint. Anything that is
#   not Tor has nowhere to go, so a stray direct connection fails closed by
#   construction -- not by a firewall rule it might misconfigure.
#
#   Intended host: a Tor-connected box (e.g. chilos.dev). Needs root.
#
# Topology (routeless namespace + host Tor backend):
#
#     host root ns                         namespace  ${SP_NS}
#   +--------------------------+         +-------------------------------+
#   |  Arti or tor             |         |  socks shim  127.0.0.1:9050   |
#   |   SOCKS ${HOST_IP}:9050  | <==veth==>   -> ${HOST_IP}:9050         |
#   |  (full internet)         |  /30    |  bridge      127.0.0.1:8787   |
#   +--------------------------+  no      |  (BRIDGE_SKIP_ARTI_START=1)  |
#         ^ real Tor egress      default  |  NO default route, NO NAT     |
#                                route     +-------------------------------+
#
#   The veth /30 is the ONLY reachable thing from inside; the host does not
#   forward or masquerade it, so the namespace cannot reach anything past the
#   host veth IP. An nftables ruleset narrows that further to just the SOCKS
#   port. On hosts with a default-drop input firewall (for example UFW), the
#   harness adds temporary INPUT accepts for only ${SP_HOST_VETH}, ${NS_IP}, and
#   the SOCKS/DNS ports, then removes them on down. Result: Tor is the sole egress.
#
#   DNS: librqbit resolves target names locally and dials via socks5:// (it
#   rejects socks5h -- src/bridge/torrent.rs:85), so the namespace runs a stub
#   on 127.0.0.1:53 forwarding to the Tor backend's DNS port on ${HOST_IP}:9053. Names
#   resolve over Tor; with no other route, a DNS leak is impossible.
#
# Usage:
#   sudo tests/live/netns_tor.sh up                 # build the namespace + Tor backend
#   sudo tests/live/netns_tor.sh status             # PROVE isolation (see below)
#   sudo tests/live/netns_tor.sh exec -- <cmd...>   # run <cmd> inside it
#   sudo tests/live/netns_tor.sh publish 8787       # expose an in-ns port to host
#   sudo tests/live/netns_tor.sh down               # tear everything down
#
#   # run the real bridge inside, reachable at http://127.0.0.1:8787 on the host:
#   sudo tests/live/netns_tor.sh up
#   sudo tests/live/netns_tor.sh exec -- \
#        env BRIDGE_SKIP_ARTI_START=1 BRIDGE_EGRESS_PROFILE=tor-socks-netns \
#            BRIDGE_BIND=127.0.0.1:8787 \
#            BRIDGE_CACHE_DIR=/var/tmp/sp-cache target/debug/bridge &
#   sudo tests/live/netns_tor.sh publish 8787
#
#   # or run the existing Layer-3 smoke test THROUGH the namespace:
#   sudo tests/live/netns_tor.sh exec -- \
#        env BRIDGE_SKIP_ARTI_START=1 BRIDGE_EGRESS_PROFILE=tor-socks-netns \
#            tests/live/tor_smoke_test.sh
#
# Env knobs (defaults): SP_NS=sp-tor  HOST_IP=10.77.0.1  NS_IP=10.77.0.2
#   SP_SOCKS_PORT=9050  SP_DNS_PORT=9053  SP_TOR_BACKEND=arti
#   ARTI_BIN=arti  TOR_BIN=tor  SP_STATE_DIR=/run/netns-tor/<ns>
set -euo pipefail

: "${SP_NS:=sp-tor}"
: "${SP_HOST_VETH:=veth-sp0}"
: "${SP_NS_VETH:=veth-sp1}"
: "${HOST_IP:=10.77.0.1}"
: "${NS_IP:=10.77.0.2}"
: "${SP_PREFIX:=30}"
: "${SP_SOCKS_PORT:=9050}"
: "${SP_DNS_PORT:=9053}"
: "${SP_TOR_BACKEND:=arti}"
: "${ARTI_BIN:=arti}"
: "${TOR_BIN:=tor}"
: "${SP_STATE_DIR:=/run/netns-tor/${SP_NS}}"

ARTI_HOME="${SP_STATE_DIR}/arti-home"
TOR_HOME="${SP_STATE_DIR}/tor-home"

die()  { echo "netns_tor: $*" >&2; exit 1; }
info() { echo "== $*"; }

need_root() { [ "$(id -u)" -eq 0 ] || die "must run as root (try: sudo $0 $*)"; }

need_cmd() {
  command -v "$1" >/dev/null 2>&1 \
    || die "'$1' not found on PATH.${2:+ $2}"
}

ns_exists() { ip netns list 2>/dev/null | awk '{print $1}' | grep -qx "${SP_NS}"; }

# connect-probe a host:port using socat (returns 0 if a TCP connect succeeds).
port_open() { socat -T1 -u OPEN:/dev/null "TCP4:$1:$2" >/dev/null 2>&1; }

wait_port() { # ip port timeout_secs
  local deadline=$((SECONDS + ${3:-30}))
  while [ "$SECONDS" -lt "$deadline" ]; do
    port_open "$1" "$2" && return 0
    sleep 0.5
  done
  return 1
}

nsx() { ip netns exec "${SP_NS}" "$@"; }   # run a command inside the namespace

pidfile() { echo "${SP_STATE_DIR}/$1.pid"; }

start_bg() { # name -- command...
  local name="$1"; shift
  [ "${1:-}" = "--" ] && shift
  setsid "$@" >"${SP_STATE_DIR}/${name}.log" 2>&1 &
  echo $! >"$(pidfile "$name")"
}

kill_pidfile() {
  local f; f="$(pidfile "$1")"
  [ -f "$f" ] || return 0
  local pid; pid="$(cat "$f" 2>/dev/null || true)"
  [ -n "$pid" ] && kill "$pid" 2>/dev/null || true
  rm -f "$f"
}

# --------------------------------------------------------------------------- up
cmd_up() {
  need_root up
  need_cmd ip "Install iproute2."
  need_cmd socat "Install socat (SOCKS + HTTP relays)."
  need_tor_backend
  command -v nft >/dev/null 2>&1 || echo "netns_tor: WARN nft not found; isolation will rest on routing alone." >&2

  if ns_exists; then
    die "namespace '${SP_NS}' already exists. Run 'down' first (or set SP_NS)."
  fi

  mkdir -p "${SP_STATE_DIR}" "${ARTI_HOME}" "${TOR_HOME}"

  # Tear down partial state if anything below fails.
  trap 'echo "netns_tor: up failed, rolling back" >&2; cmd_down >/dev/null 2>&1 || true' ERR

  info "creating namespace ${SP_NS} + veth ${SP_HOST_VETH}<->${SP_NS_VETH}"
  ip netns add "${SP_NS}"
  ip link add "${SP_HOST_VETH}" type veth peer name "${SP_NS_VETH}"
  ip link set "${SP_NS_VETH}" netns "${SP_NS}"

  # Host end of the veth.
  ip addr add "${HOST_IP}/${SP_PREFIX}" dev "${SP_HOST_VETH}"
  ip link set "${SP_HOST_VETH}" up
  add_host_firewall_rules

  # Namespace end. NOTE: we deliberately add NO default route, and the host
  # never enables ip_forward / masquerade for this /30. That absence is the
  # leak guarantee -- packets to the internet have nowhere to go.
  nsx ip link set lo up
  nsx ip addr add "${NS_IP}/${SP_PREFIX}" dev "${SP_NS_VETH}"
  nsx ip link set "${SP_NS_VETH}" up

  if command -v nft >/dev/null 2>&1; then
    info "applying in-namespace nftables lockdown (lo + SOCKS only)"
    nsx nft -f - <<-EOF
	table inet sp {
	  chain input {
	    type filter hook input priority 0; policy drop;
	    iif "lo" accept
	    ct state established,related accept
	  }
	  chain output {
	    type filter hook output priority 0; policy drop;
	    oif "lo" accept
	    ct state established,related accept
	    ip daddr ${HOST_IP} tcp dport ${SP_SOCKS_PORT} accept
	    ip daddr ${HOST_IP} udp dport ${SP_DNS_PORT} accept
	    ip daddr ${HOST_IP} tcp dport ${SP_DNS_PORT} accept
	  }
	}
	EOF
  fi

  start_tor_backend
  wait_port "${HOST_IP}" "${SP_SOCKS_PORT}" 45 \
    || die "Tor backend did not open ${HOST_IP}:${SP_SOCKS_PORT} in time (see ${SP_STATE_DIR}/tor-backend.log)"

  # In-namespace loopback SOCKS shim: the bridge refuses a non-loopback SOCKS
  # address (config.rs), so re-present the host listener on 127.0.0.1.
  info "starting in-namespace SOCKS shim 127.0.0.1:${SP_SOCKS_PORT} -> ${HOST_IP}:${SP_SOCKS_PORT}"
  start_bg socks-shim -- \
    ip netns exec "${SP_NS}" \
      socat "TCP4-LISTEN:${SP_SOCKS_PORT},bind=127.0.0.1,fork,reuseaddr" \
            "TCP4:${HOST_IP}:${SP_SOCKS_PORT}"
  wait_port_ns 127.0.0.1 "${SP_SOCKS_PORT}" 10 \
    || die "SOCKS shim did not come up (see ${SP_STATE_DIR}/socks-shim.log)"

  # DNS: librqbit resolves target names locally (socks5://, not socks5h --
  # src/bridge/torrent.rs:85), so the namespace needs a resolver. Forward a
  # 127.0.0.1:53 stub to the backend DNS port, so names resolve over Tor and cannot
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

  trap - ERR
  info "up. namespace '${SP_NS}' ready; Tor SOCKS reachable inside at 127.0.0.1:${SP_SOCKS_PORT}"
  echo "   verify:  sudo $0 status"
  echo "   run:     sudo $0 exec -- env BRIDGE_SKIP_ARTI_START=1 BRIDGE_EGRESS_PROFILE=tor-socks-netns target/debug/bridge"
}

add_host_firewall_rules() {
  if ! command -v iptables >/dev/null 2>&1; then
    echo "netns_tor: WARN iptables not found; host input firewall may block namespace access to Tor." >&2
    return 0
  fi

  info "adding temporary host firewall accepts for ${SP_HOST_VETH} -> Tor ports"
  iptables -I INPUT 1 -i "${SP_HOST_VETH}" -s "${NS_IP}" -d "${HOST_IP}" \
    -p tcp --dport "${SP_SOCKS_PORT}" -j ACCEPT
  iptables -I INPUT 1 -i "${SP_HOST_VETH}" -s "${NS_IP}" -d "${HOST_IP}" \
    -p udp --dport "${SP_DNS_PORT}" -j ACCEPT
  iptables -I INPUT 1 -i "${SP_HOST_VETH}" -s "${NS_IP}" -d "${HOST_IP}" \
    -p tcp --dport "${SP_DNS_PORT}" -j ACCEPT
}

delete_host_firewall_rules() {
  command -v iptables >/dev/null 2>&1 || return 0

  while iptables -D INPUT -i "${SP_HOST_VETH}" -s "${NS_IP}" -d "${HOST_IP}" \
    -p tcp --dport "${SP_SOCKS_PORT}" -j ACCEPT 2>/dev/null; do :; done
  while iptables -D INPUT -i "${SP_HOST_VETH}" -s "${NS_IP}" -d "${HOST_IP}" \
    -p udp --dport "${SP_DNS_PORT}" -j ACCEPT 2>/dev/null; do :; done
  while iptables -D INPUT -i "${SP_HOST_VETH}" -s "${NS_IP}" -d "${HOST_IP}" \
    -p tcp --dport "${SP_DNS_PORT}" -j ACCEPT 2>/dev/null; do :; done
}

need_tor_backend() {
  case "${SP_TOR_BACKEND}" in
    arti) need_cmd "${ARTI_BIN}" "Install Arti, set ARTI_BIN to its path, or set SP_TOR_BACKEND=tor." ;;
    tor)  need_cmd "${TOR_BIN}" "Install tor, or set TOR_BIN to its path." ;;
    *)    die "SP_TOR_BACKEND must be 'arti' or 'tor' (got '${SP_TOR_BACKEND}')" ;;
  esac
}

start_tor_backend() {
  case "${SP_TOR_BACKEND}" in
    arti)
      # Host Arti: real Tor egress, SOCKS bound to the host end of the veth so the
      # namespace can reach it. Invocation mirrors src/bridge/proxy.rs.
      info "starting host Arti SOCKS ${HOST_IP}:${SP_SOCKS_PORT} + DNS ${HOST_IP}:${SP_DNS_PORT}"
      start_bg tor-backend -- env "HOME=${ARTI_HOME}" \
        "${ARTI_BIN}" proxy --disable-fs-permission-checks \
          -o "proxy.socks_listen=\"${HOST_IP}:${SP_SOCKS_PORT}\"" \
          -o "proxy.dns_listen=\"${HOST_IP}:${SP_DNS_PORT}\""
      ;;
    tor)
      # Debian/Ubuntu hosts often package tor but not Arti. Keep the same
      # external contract: SOCKS and DNS listen on the host veth address only.
      info "starting host tor SOCKS ${HOST_IP}:${SP_SOCKS_PORT} + DNS ${HOST_IP}:${SP_DNS_PORT}"
      local tor_user_args=()
      if id -u debian-tor >/dev/null 2>&1; then
        chown -R debian-tor:debian-tor "${TOR_HOME}"
        tor_user_args=(--User debian-tor)
      fi
      start_bg tor-backend -- \
        "${TOR_BIN}" \
          --RunAsDaemon 0 \
          --DataDirectory "${TOR_HOME}" \
          "${tor_user_args[@]}" \
          --SocksPort "${HOST_IP}:${SP_SOCKS_PORT}" \
          --DNSPort "${HOST_IP}:${SP_DNS_PORT}" \
          --ClientOnly 1 \
          --AvoidDiskWrites 1 \
          --Log "notice stdout"
      ;;
  esac
}

wait_port_ns() { # ip port timeout -- probe from inside the namespace
  local deadline=$((SECONDS + ${3:-10}))
  while [ "$SECONDS" -lt "$deadline" ]; do
    nsx socat -T1 -u OPEN:/dev/null "TCP4:$1:$2" >/dev/null 2>&1 && return 0
    sleep 0.5
  done
  return 1
}

# ------------------------------------------------------------------------- down
cmd_down() {
  need_root down
  info "tearing down ${SP_NS}"
  # Kill relays first, then Arti, then the namespace (which drops SP_NS_VETH).
  for f in "${SP_STATE_DIR}"/publish-*.pid; do
    [ -e "$f" ] || continue
    local pid; pid="$(cat "$f" 2>/dev/null || true)"
    [ -n "$pid" ] && kill "$pid" 2>/dev/null || true
    rm -f "$f"
  done
  kill_pidfile socks-shim
  kill_pidfile dns-shim-udp
  kill_pidfile dns-shim-tcp
  kill_pidfile tor-backend
  delete_host_firewall_rules
  ns_exists && ip netns del "${SP_NS}" || true
  ip link show "${SP_HOST_VETH}" >/dev/null 2>&1 && ip link del "${SP_HOST_VETH}" || true
  rm -rf "${SP_STATE_DIR}"
  rm -rf "/etc/netns/${SP_NS}"
  info "down."
}

# ------------------------------------------------------------------------- exec
cmd_exec() {
  need_root exec
  ns_exists || die "namespace '${SP_NS}' is not up. Run 'up' first."
  [ "${1:-}" = "--" ] && shift
  [ "$#" -gt 0 ] || die "nothing to exec. Usage: $0 exec -- <cmd...>"
  # Drop back to the invoking user when run via sudo, so the bridge is not root.
  if [ -n "${SUDO_USER:-}" ] && command -v runuser >/dev/null 2>&1; then
    exec ip netns exec "${SP_NS}" runuser -u "${SUDO_USER}" -- "$@"
  fi
  exec ip netns exec "${SP_NS}" "$@"
}

# ---------------------------------------------------------------------- publish
cmd_publish() {
  need_root publish
  ns_exists || die "namespace '${SP_NS}' is not up. Run 'up' first."
  local port="${1:?usage: $0 publish <port>}"
  info "publishing ns 127.0.0.1:${port} to host 127.0.0.1:${port}"
  # Host socat accepts on loopback and pipes each connection through a socat
  # that runs *inside* the namespace, reaching the in-ns loopback service.
  setsid socat \
    "TCP4-LISTEN:${port},bind=127.0.0.1,fork,reuseaddr" \
    "EXEC:ip netns exec ${SP_NS} socat STDIO TCP4:127.0.0.1:${port}" \
    >"${SP_STATE_DIR}/publish-${port}.log" 2>&1 &
  echo $! >"${SP_STATE_DIR}/publish-${port}.pid"
  echo "   browse:  http://127.0.0.1:${port}"
}

# ----------------------------------------------------------------------- status
cmd_status() {
  need_root status
  ns_exists || die "namespace '${SP_NS}' is not up."

  echo "namespace : ${SP_NS}"
  echo "routes    :"; nsx ip route show | sed 's/^/            /'
  echo

  local ok=0 fail=0
  check() { # label  expected(pass|fail-expected)  command...
    local label="$1" mode="$2"; shift 2
    if "$@" >/dev/null 2>&1; then got=ok; else got=err; fi
    if { [ "$mode" = pass ] && [ "$got" = ok ]; } \
    || { [ "$mode" = blocked ] && [ "$got" = err ]; }; then
      printf '  [PASS] %s\n' "$label"; ok=$((ok+1))
    else
      printf '  [FAIL] %s\n' "$label"; fail=$((fail+1))
    fi
  }

  # 1. No default route inside the namespace (the core leak guarantee).
  if [ -z "$(nsx ip route show default 2>/dev/null)" ]; then
    printf '  [PASS] %s\n' "namespace has no default route"; ok=$((ok+1))
  else
    printf '  [FAIL] %s\n' "namespace has no default route"; fail=$((fail+1))
  fi
  # 2. A direct (non-Tor) connection to the internet MUST fail closed.
  check "direct egress to 1.1.1.1:443 is blocked" blocked \
    nsx timeout 5 socat -u OPEN:/dev/null TCP4:1.1.1.1:443
  # 3. The Tor SOCKS endpoint IS reachable inside.
  check "SOCKS reachable at 127.0.0.1:${SP_SOCKS_PORT}" pass \
    nsx socat -T2 -u OPEN:/dev/null "TCP4:127.0.0.1:${SP_SOCKS_PORT}"
  # 5. A direct connection to a public DNS resolver MUST fail closed.
  check "direct DNS to 1.1.1.1:53 is blocked" blocked \
    nsx timeout 5 socat -u OPEN:/dev/null TCP4:1.1.1.1:53
  # 6. Live: in-namespace name resolution works (through Arti DNS, over Tor).
  if nsx timeout 15 getent hosts check.torproject.org >/dev/null 2>&1; then
    printf '  [PASS] in-namespace DNS resolves via Tor backend\n'; ok=$((ok+1))
  else
    printf '  [WARN] in-namespace DNS did not resolve (backend DNS unsupported? bootstrapping? see tor-backend.log)\n'
  fi
  # 4. Live: egress through Tor actually works and is seen as Tor.
  if command -v curl >/dev/null 2>&1; then
    if nsx timeout 30 curl -fsS --socks5-hostname "127.0.0.1:${SP_SOCKS_PORT}" \
         https://check.torproject.org/api/ip 2>/dev/null | grep -q '"IsTor":true'; then
      printf '  [PASS] egress via Tor works (check.torproject.org: IsTor=true)\n'; ok=$((ok+1))
    else
      printf '  [WARN] Tor egress check inconclusive (offline? bootstrapping? see tor-backend.log)\n'
    fi
  fi

  echo
  echo "summary   : ${ok} passed, ${fail} failed"
  [ "$fail" -eq 0 ] || return 1
}

usage() {
  # Print the header comment block (everything after the shebang, up to the
  # first non-comment line) so it never truncates when the header grows.
  awk 'NR==1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
}

case "${1:-}" in
  up)      shift; cmd_up "$@" ;;
  down)    shift; cmd_down "$@" ;;
  exec)    shift; cmd_exec "$@" ;;
  publish) shift; cmd_publish "$@" ;;
  status)  shift; cmd_status "$@" ;;
  ""|-h|--help|help) usage ;;
  *)       die "unknown command '$1' (try: up | down | exec | publish | status)" ;;
esac
