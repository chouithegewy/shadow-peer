#!/usr/bin/env bash
# Layer 2 — browser network-isolation test (offline, self-contained).
#
# Boots the real bridge binary (with a stub SOCKS listener so it starts without Tor),
# drives the player page in headless Chrome via the DevTools Protocol, submits the Sintel
# magnet, and asserts the *browser* only ever contacts the bridge's own origin — never any
# public tracker / webseed host from the magnet.
#
# Requires: cargo, python3, node (>= 22), and google-chrome/chromium.
# Exit codes: 0 pass · 1 fail · 2 skipped (missing prerequisite).
set -u

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="$root/target/browser-test"
mkdir -p "$work"

for tool in cargo python3 node; do
  command -v "$tool" >/dev/null 2>&1 || { echo "SKIP: '$tool' not found"; exit 2; }
done
chrome_bin=""
for c in google-chrome google-chrome-stable chromium chromium-browser; do
  command -v "$c" >/dev/null 2>&1 && { chrome_bin="$(command -v "$c")"; break; }
done
[ -n "$chrome_bin" ] || { echo "SKIP: no chrome/chromium found"; exit 2; }

bridge_port=8793
cdp_port=9333
socks_port=19050
bridge_url="http://127.0.0.1:$bridge_port"

# Sintel (public domain, WebTorrent free list) — accepted by the sanitizer via https webseed.
magnet='magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel&tr=udp%3A%2F%2Fexplodie.org%3A6969&tr=udp%3A%2F%2Ftracker.coppersurfer.tk%3A6969&tr=udp%3A%2F%2Ftracker.empire-js.us%3A1337&tr=udp%3A%2F%2Ftracker.leechers-paradise.org%3A6969&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337&tr=wss%3A%2F%2Ftracker.btorrent.xyz&tr=wss%3A%2F%2Ftracker.fastcast.nz&tr=wss%3A%2F%2Ftracker.openwebtorrent.com&ws=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2F&xs=https%3A%2F%2Fwebtorrent.io%2Ftorrents%2Fsintel.torrent'

stub=""; srv=""; chrome=""
cleanup() { for p in "$chrome" "$srv" "$stub"; do [ -n "$p" ] && kill "$p" 2>/dev/null; done; }
trap cleanup EXIT

wait_port() { # host port -> 0 when connectable
  for _ in $(seq 1 80); do
    python3 -c "import socket,sys; sys.exit(0 if socket.socket().connect_ex(('$1',$2))==0 else 1)" && return 0
    sleep 0.1
  done
  return 1
}
wait_http() { # url -> 0 when 2xx
  for _ in $(seq 1 100); do
    python3 -c "import urllib.request,sys; sys.exit(0 if urllib.request.urlopen('$1',timeout=1).status==200 else 1)" 2>/dev/null && return 0
    sleep 0.1
  done
  return 1
}

echo "== building bridge =="
cargo build --offline --quiet --manifest-path "$root/Cargo.toml" --bin bridge --features bridge-bin \
  || { echo "FAIL: build"; exit 1; }

echo "== generating mock video =="
python3 "$here/generate_mock.py"

echo "== stub SOCKS on 127.0.0.1:$socks_port =="
python3 "$here/stub_socks.py" 127.0.0.1 "$socks_port" >"$work/stub_socks.log" 2>&1 & stub=$!
sleep 0.1
if ! kill -0 "$stub" 2>/dev/null; then
  if grep -q "Operation not permitted" "$work/stub_socks.log" 2>/dev/null; then
    echo "SKIP: loopback socket creation is not permitted in this environment"
    sed -n '1,20p' "$work/stub_socks.log"
    exit 2
  fi
  echo "FAIL: stub SOCKS exited"; sed -n '1,20p' "$work/stub_socks.log"; exit 1
fi
if ! wait_port 127.0.0.1 "$socks_port"; then
  if grep -q "Operation not permitted" "$work/stub_socks.log" 2>/dev/null; then
    echo "SKIP: loopback socket creation is not permitted in this environment"
    sed -n '1,20p' "$work/stub_socks.log"
    exit 2
  fi
  echo "FAIL: stub SOCKS did not come up"; sed -n '1,20p' "$work/stub_socks.log"; exit 1
fi

echo "== bridge on $bridge_url =="
BRIDGE_BIND="127.0.0.1:$bridge_port" BRIDGE_SKIP_ARTI_START=1 BRIDGE_JOB_TIMEOUT_SECS=5 \
  BRIDGE_CACHE_DIR="$work/cache" ARTI_SOCKS_ADDR="127.0.0.1:$socks_port" \
  "$root/target/debug/bridge" >"$work/bridge.log" 2>&1 & srv=$!
wait_http "$bridge_url/health" || { echo "FAIL: bridge did not come up"; sed -n '1,20p' "$work/bridge.log"; exit 1; }

echo "== headless chrome, CDP on $cdp_port =="
"$chrome_bin" --headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage \
  --remote-debugging-port="$cdp_port" --user-data-dir="$work/chrome" about:blank \
  >"$work/chrome.log" 2>&1 & chrome=$!
wait_http "http://127.0.0.1:$cdp_port/json/version" || { echo "FAIL: chrome devtools did not come up"; sed -n '1,20p' "$work/chrome.log"; exit 1; }

echo "== driving page & capturing browser network =="
node "$here/network_isolation.mjs" "$bridge_url" "$cdp_port" "$magnet"
status=$?
if [ $status -ne 0 ]; then
  echo "FAIL: network_isolation.mjs failed with status $status"
  echo "== server-side bridge log (for context) =="
  sed -n '1,15p' "$work/bridge.log" 2>/dev/null
  exit $status
fi

echo "== running browser piece cache and mock playback test =="
node "$here/piece_cache.mjs" "$bridge_url" "$cdp_port" "$magnet"
status=$?

echo "== server-side bridge log (for context) =="
sed -n '1,15p' "$work/bridge.log" 2>/dev/null
exit $status
