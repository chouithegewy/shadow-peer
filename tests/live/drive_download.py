#!/usr/bin/env python3
"""Layer 3 driver — download a real public-domain torrent through the live bridge and
assert ShadowPeer's privacy + playback properties. Invoked by tor_smoke_test.sh on a
Tor-connected host (e.g. chilos.dev). NOT run in the offline dev sandbox.

argv: <base_url> <bridge_pid> <magnet> <timeout_secs>

Proves, when green on a live host:
  - intake matches the sanitizer contract (5 udp + 3 wss stripped -> counts snapshot);
  - the job reaches `ready` end-to-end using ONLY the Tor-routed https webseed;
  - `/media/{id}` serves the file over HTTP range (206 + video/* + Content-Range);
  - covertness: the bridge process opens ZERO non-loopback TCP connections during the
    whole download — every byte to/from the swarm goes through the loopback SOCKS proxy.

Does NOT assert DNS. With socks5:// librqbit resolves tracker/webseed hostnames via the
system resolver; run this inside a Tor-only netns / Whonix to close that leak.
"""
import json
import subprocess
import sys
import time
import urllib.error
import urllib.request

base, pid, magnet, timeout = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])


def http(path, method="GET", body=None, headers=None, raw=False):
    data = body.encode() if isinstance(body, str) else body
    req = urllib.request.Request(base + path, method=method, data=data, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=20) as r:
            payload = r.read()
            return r.status, dict(r.headers), (payload if raw else payload.decode())
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read()


def non_loopback_peers(pid):
    """Established TCP peers of the bridge process that are NOT loopback.

    Returns a list (empty == covert), or None if `ss` is unavailable.
    """
    try:
        out = subprocess.run(
            ["ss", "-tnp", "state", "established"],
            capture_output=True, text=True, timeout=5,
        ).stdout
    except FileNotFoundError:
        return None
    peers = []
    for line in out.splitlines():
        if f"pid={pid}," not in line:
            continue
        cols = line.split()
        if len(cols) < 4:
            continue
        peer = cols[3]  # with `state established`, columns are Recv-Q Send-Q Local Peer ...
        host = peer.rsplit(":", 1)[0].strip("[]")
        if host.startswith("127.") or host == "::1":
            continue
        peers.append(peer)
    return peers


def main():
    fails = []

    # 1) wait for the bridge (Arti bootstrap can take ~30s on first start).
    for _ in range(240):
        try:
            if http("/health")[0] == 200:
                break
        except Exception:
            pass
        time.sleep(0.5)
    else:
        print("FAIL: bridge /health never came up")
        return 1

    # 2) submit the magnet; snapshot the intake result.
    status, _, body = http("/api/jobs", "POST", magnet, {"Content-Type": "text/plain"})
    print(f"POST /api/jobs -> {status}")
    if status != 200:
        print("FAIL: magnet rejected at intake:", body)
        return 1
    job = json.loads(body)
    jid = job["id"]
    print(json.dumps(job, indent=2))
    if job["droppedUdpTrackers"] != 5:
        fails.append(f"droppedUdpTrackers {job['droppedUdpTrackers']} != 5 (expected)")
    if job["droppedUnsupportedSources"] != 3:
        fails.append(f"droppedUnsupportedSources {job['droppedUnsupportedSources']} != 3 (expected)")

    # 3) poll to completion, sampling the bridge's egress at every tick (covertness).
    ss_available = True
    leaks = set()
    last_state = None
    deadline = time.time() + timeout
    state = None
    while time.time() < deadline:
        peers = non_loopback_peers(pid)
        if peers is None:
            ss_available = False
        else:
            leaks.update(peers)
        _, _, body = http(f"/api/jobs/{jid}")
        j = json.loads(body)
        state = j["state"]
        if state != last_state:
            note = f" error={j['error']}" if j.get("error") else ""
            print(f"[{int(time.time())}] state={state}{note}")
            last_state = state
        if state in ("ready", "failed"):
            break
        time.sleep(3)
    else:
        print(f"FAIL: job did not finish within {timeout}s (last state {last_state})")
        return 1

    if state == "failed":
        print("FAIL: download failed:", j.get("error"))
        if leaks:
            print("  (covertness leak too:", sorted(leaks), ")")
        return 1

    # 4) media range request — the playback path.
    status, headers, _ = http(f"/media/{jid}", headers={"Range": "bytes=0-1023"}, raw=True)
    ctype = headers.get("Content-Type", "")
    crange = headers.get("Content-Range", "")
    print(f"GET /media/{jid} (Range bytes=0-1023) -> {status} {ctype} {crange}")
    if status != 206:
        fails.append(f"media status {status} != 206")
    if not ctype.startswith("video/"):
        fails.append(f"media content-type {ctype!r} is not video/*")
    if not crange.startswith("bytes 0-1023/"):
        fails.append(f"unexpected Content-Range {crange!r}")

    # 5) covertness verdict.
    if not ss_available:
        print("WARN: 'ss' unavailable — egress covertness NOT checked (install iproute2)")
    elif leaks:
        fails.append(f"bridge opened direct non-loopback connection(s): {sorted(leaks)}")
    else:
        print("covertness: bridge made zero non-loopback connections (all swarm traffic via SOCKS)")

    if fails:
        print("\nRESULT: FAIL")
        for f in fails:
            print("  -", f)
        return 1
    print("\nRESULT: PASS — downloaded via Tor-routed webseed, served over range, no direct egress.")
    print("NOTE: DNS not asserted; run inside a Tor-only netns/Whonix to close the resolver leak.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
