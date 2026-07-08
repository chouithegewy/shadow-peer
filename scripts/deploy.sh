#!/usr/bin/env bash
# deploy.sh - Build the ShadowPeer bridge and install it to /opt/shadowpeer/bin/bridge.
#
# Runs on the host that serves the bridge (e.g. chilos.dev). Builds a release
# binary with the bridge-bin feature, runs the test suite as a gate, then
# atomically installs the binary into the deploy prefix. If a systemd unit is
# present it is restarted and a /health check is performed.
#
# Usage:
#   scripts/deploy.sh                 # build, test, install, restart, health-check
#   SKIP_TESTS=1 scripts/deploy.sh    # skip the test gate (not recommended)
#   PREFIX=/opt/shadowpeer scripts/deploy.sh
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${PREFIX:-/opt/shadowpeer}"
BIN_DIR="$PREFIX/bin"
DEST="$BIN_DIR/bridge"
SERVICE="${SERVICE:-shadowpeer}"
HEALTH_URL="${HEALTH_URL:-http://127.0.0.1:8787/health}"
BUILD_ARTIFACT="$REPO_ROOT/target/release/bridge"

log() { printf '\033[1;34m[deploy]\033[0m %s\n' "$*"; }
die() { printf '\033[1;31m[deploy] error:\033[0m %s\n' "$*" >&2; exit 1; }

# Elevate for filesystem writes under $PREFIX only when needed.
maybe_sudo() {
  if [ -w "$BIN_DIR" ] 2>/dev/null || { [ ! -e "$BIN_DIR" ] && [ -w "$PREFIX" ] 2>/dev/null; }; then
    "$@"
  else
    sudo "$@"
  fi
}

cd "$REPO_ROOT"

command -v cargo >/dev/null 2>&1 || die "cargo not found on PATH"

log "Building release binary (feature: bridge-bin)"
cargo build --release --features bridge-bin

[ -f "$BUILD_ARTIFACT" ] || die "expected build artifact not found at $BUILD_ARTIFACT"

if [ "${SKIP_TESTS:-0}" != "1" ]; then
  log "Running test suite (gate before install)"
  cargo test --release --features bridge-bin
else
  log "SKIP_TESTS=1 set — skipping test gate"
fi

log "Installing to $DEST"
maybe_sudo install -d -m 0755 "$BIN_DIR"
# install(1) writes to a temp inode then renames, so the swap is atomic and
# never leaves a half-written binary in place for a running/restarting service.
maybe_sudo install -m 0755 "$BUILD_ARTIFACT" "$DEST.new"
maybe_sudo mv -f "$DEST.new" "$DEST"
log "Installed $($DEST --version 2>/dev/null || echo 'bridge') at $DEST"

if command -v systemctl >/dev/null 2>&1 && systemctl list-unit-files "$SERVICE.service" >/dev/null 2>&1 \
   && systemctl cat "$SERVICE.service" >/dev/null 2>&1; then
  log "Restarting systemd service: $SERVICE"
  sudo systemctl restart "$SERVICE"
  sleep 2
  systemctl is-active --quiet "$SERVICE" || die "$SERVICE failed to become active after restart"
else
  log "No systemd unit '$SERVICE' found — install complete; start/restart the bridge manually"
fi

log "Health check: $HEALTH_URL"
if command -v curl >/dev/null 2>&1; then
  for attempt in 1 2 3 4 5; do
    if curl -fsS -m 10 "$HEALTH_URL" >/tmp/shadowpeer-health.json 2>/dev/null; then
      log "Health OK: $(cat /tmp/shadowpeer-health.json)"
      exit 0
    fi
    log "health not ready (attempt $attempt), retrying..."
    sleep 2
  done
  die "health check did not pass at $HEALTH_URL"
else
  log "curl not available — skipping health check"
fi
