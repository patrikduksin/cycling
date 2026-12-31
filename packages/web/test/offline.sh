#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
uv run --project packages/dev/remote/python --locked python -c ''
unshare --net --map-root-user --pid --fork --kill-child sh -eu -c '
  ip link set lo up
  export HOME="$1" CYCLING_TEST_CLOUD=0
  bun test packages/web/test/integ.test.ts
  bun test packages/web/test/misconfigured.test.ts
' sh "$WORK"
