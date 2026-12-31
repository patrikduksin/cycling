#!/bin/sh
# Local Workers see only loopback, a temporary home and test credentials.
set -eu
cd "$(dirname "$0")/../../.."
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
uv run --project packages/dev/remote/python --locked python -c ''
unshare --net --map-root-user --pid --fork --kill-child sh -eu -c '
  ip link set lo up
  export HOME="$1" ORIGIN=http://localhost:5173 ALCHEMY_TEST_DEV=1
  export SYNC_TOKEN=smoke-sync-token-of-32-characters
  AGENT_TOKEN=smoke-agent-token-of-32-characters bun test packages/web/test/offline.test.ts
  AGENT_TOKEN=short-token bun test packages/web/test/offline.test.ts
' sh "$WORK"
