#!/bin/sh
set -eu

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/home"

cd "$ROOT"
unshare --net --map-root-user --pid --fork --kill-child sh -eu -c '
  ip link set lo up
  export HOME="$1/home" SYNC_TOKEN=smoke-sync-token-of-32-characters
  bun node_modules/.bin/alchemy dev -c web/sync/dev.run.ts --stage dev_sync_smoke >"$1/dev.log" 2>&1 &
  until grep -q "ready at" "$1/dev.log"; do
    kill -0 $! 2>/dev/null || { cat "$1/dev.log"; exit 1; }
    sleep 0.5
  done
  URL=$(sed -n "s/.*ready at \(http[^ ]*\).*/\1/p" "$1/dev.log" | head -n 1)
  echo "sync at $URL (offline, loopback only)"
  SYNC_URL="$URL" bun test web/sync/test/sync.test.ts
  grep -h "ride stored" "$1/dev.log" | head -n 3
' sh "$WORK"
