#!/usr/bin/env bash
# Layer 3 — Tor-live download smoke test.
#
#   RUN ON A TOR-CONNECTED HOST (e.g. chilos.dev). It is NOT run in the offline dev sandbox,
#   so its assertions are written but UNVERIFIED there. It boots the bridge with a REAL Arti
#   egress and downloads Sintel (public domain) end-to-end, then hands off to drive_download.py
#   for the snapshots + assertions (intake counts, ready, range playback, egress covertness).
#
# What a green run proves and the DNS caveat it does NOT close are documented in
# drive_download.py. For a real no-leak guarantee, run this whole script inside the
# Tor-only namespace built by tests/live/netns_tor.sh (or a Whonix workstation):
#     sudo tests/live/netns_tor.sh up
#     sudo tests/live/netns_tor.sh exec -- env BRIDGE_SKIP_ARTI_START=1 \
#         BRIDGE_EGRESS_PROFILE=tor-socks-netns tests/live/tor_smoke_test.sh
#
# Env knobs: BRIDGE_PORT (8787), TIMEOUT_SECS (1200), BRIDGE_BIN, ARTI_BIN,
# BRIDGE_SKIP_ARTI_START (set =1 if you run Tor/Arti yourself). Exit: 0 pass ·
# 1 fail · 2 skipped.
set -u

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="$root/target/live-test"
mkdir -p "$work"

: "${BRIDGE_PORT:=8787}"
: "${TIMEOUT_SECS:=1200}"
bridge_url="http://127.0.0.1:${BRIDGE_PORT}"

# Sintel (public domain, WebTorrent free list). All discovery is udp/wss except the https
# webseed + xs source, so the download must succeed over Tor-routed HTTPS alone.
magnet='magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel&tr=udp%3A%2F%2Fexplodie.org%3A6969&tr=udp%3A%2F%2Ftracker.coppersurfer.tk%3A6969&tr=udp%3A%2F%2Ftracker.empire-js.us%3A1337&tr=udp%3A%2F%2Ftracker.leechers-paradise.org%3A6969&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337&tr=wss%3A%2F%2Ftracker.btorrent.xyz&tr=wss%3A%2F%2Ftracker.fastcast.nz&tr=wss%3A%2F%2Ftracker.openwebtorrent.com&ws=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2F&xs=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2Fsintel.torrent'

command -v python3 >/dev/null 2>&1 || { echo "SKIP: 'python3' not found"; exit 2; }
if ! python3 - <<'PY' >/dev/null 2>&1
import socket
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.bind(("127.0.0.1", 0))
s.close()
PY
then
  echo "SKIP: loopback socket creation is not permitted in this environment"
  exit 2
fi
if [ "${BRIDGE_SKIP_ARTI_START:-0}" != "1" ] && ! command -v "${ARTI_BIN:-arti}" >/dev/null 2>&1; then
  echo "SKIP: '${ARTI_BIN:-arti}' not on PATH. Install Arti, or run it yourself and re-run with BRIDGE_SKIP_ARTI_START=1."
  exit 2
fi

srv=""
trap '[ -n "$srv" ] && kill "$srv" 2>/dev/null' EXIT

if [ -n "${BRIDGE_BIN:-}" ]; then
  bridge_bin="$BRIDGE_BIN"
  [ -x "$bridge_bin" ] || { echo "FAIL: BRIDGE_BIN is not executable: $bridge_bin"; exit 1; }
else
  command -v cargo >/dev/null 2>&1 || { echo "SKIP: 'cargo' not found"; exit 2; }
  echo "== building bridge =="
  cargo build --offline --quiet --manifest-path "$root/Cargo.toml" --bin bridge --features bridge-bin \
    || { echo "FAIL: build"; exit 1; }
  bridge_bin="$root/target/debug/bridge"
fi

echo "== starting bridge WITH REAL TOR EGRESS on $bridge_url =="
BRIDGE_BIND="127.0.0.1:${BRIDGE_PORT}" BRIDGE_CACHE_DIR="$work/cache" BRIDGE_JOB_TIMEOUT_SECS="$TIMEOUT_SECS" \
  "$bridge_bin" >"$work/bridge.log" 2>&1 & srv=$!
echo "bridge pid=$srv  (Arti bootstrap can take ~30s; log: $work/bridge.log)"

python3 "$here/drive_download.py" "$bridge_url" "$srv" "$magnet" "$TIMEOUT_SECS"
status=$?

echo "== last 20 lines of the bridge log =="
tail -n 20 "$work/bridge.log" 2>/dev/null
exit $status
