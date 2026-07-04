#!/usr/bin/env bash
# watch_and_update.sh - Continuously monitor the repository and regenerate documentation.
# Simple implementation: regenerate every 60 seconds. Adjust as needed.

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$REPO_ROOT/scripts/generate_docs.py"

while true; do
  echo "[$(date)] Regenerating documentation..."
  python3 "$SCRIPT"
  sleep 60
done
