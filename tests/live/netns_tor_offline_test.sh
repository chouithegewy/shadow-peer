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
