#!/bin/sh
# The page flasher end to end with no device and no network: builds the
# simulator's browser bundle and the site against the offline relay, then
# runs e2e-page.ts inside offline.sh's loopback-only namespace.
# Screenshots go to $1 (default: a temporary directory that is printed).
#
#   sh packages/dev/remote/test/e2e-page.sh [shots-dir]
set -eu

ROOT=$(cd "$(dirname "$0")/../../../.." && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
SHOTS=${1:-$(mktemp -d)}
mkdir -p "$SHOTS"

cd "$ROOT"
bun build packages/web/src/Usb/flasher/test/sim/browser.ts --target=browser --format=iife --outfile="$WORK/sim.js" >/dev/null

E2E_DIST="$WORK/dist" E2E_SIM="$WORK/sim.js" E2E_SHOTS="$SHOTS" \
  sh packages/web/test/offline.sh
echo "screenshots in $SHOTS"
