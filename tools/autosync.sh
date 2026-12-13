#!/usr/bin/env bash
# Automatically mirror the project into a git clone and push every change.
#
#   tools/autosync.sh [SOURCE_DIR] [CLONE_DIR] [INTERVAL_SECONDS]
#
# Defaults: SOURCE = this project, CLONE = /home/user/opc-project, every 5 s.
# Each detected change becomes a commit on the clone's current branch,
# which is pushed to origin. Stop with Ctrl+C or `kill <pid>`.
set -euo pipefail

SRC="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
DST="${2:-/home/user/opc-project}"
INTERVAL="${3:-5}"
BRANCH="$(git -C "$DST" branch --show-current)"

# Files that belong in the repository (build output and job data are excluded).
FILES=(Cargo.toml Cargo.lock README.md src tools .gitignore)

log() { echo "[autosync $(date +%H:%M:%S)] $*"; }

mirror() {
  for f in "${FILES[@]}"; do
    [ -e "$SRC/$f" ] || continue
    if [ -d "$SRC/$f" ]; then
      mkdir -p "$DST/$f"
      cp -r "$SRC/$f/." "$DST/$f/"
    else
      cp "$SRC/$f" "$DST/$f"
    fi
  done
}

sync_once() {
  mirror
  git -C "$DST" add -A
  if git -C "$DST" diff --cached --quiet; then
    return 0
  fi
  local changed
  changed="$(git -C "$DST" diff --cached --name-only | tr '\n' ' ')"
  git -C "$DST" \
    -c user.name="Claude" -c user.email="noreply@anthropic.com" \
    commit -q -m "Auto-sync: update ${changed}

Claude-Session: https://claude.ai/code/session_01G4M7uZUp19kWEWfyNusPv1"
  log "commit: ${changed}"
  # Retry network errors a few times before giving up for this round.
  for attempt in 1 2 3 4; do
    if git -C "$DST" push -q origin "$BRANCH" 2>/tmp/autosync_push.err; then
      log "pushed to origin/$BRANCH"
      return 0
    fi
    log "push failed (attempt $attempt): $(tail -1 /tmp/autosync_push.err)"
    sleep $((attempt * 5))
  done
  return 1
}

log "watching $SRC -> $DST (branch $BRANCH, every ${INTERVAL}s)"
while true; do
  sync_once || log "will retry on the next round"
  sleep "$INTERVAL"
done
