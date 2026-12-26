#!/usr/bin/env bash
# Exercise the real mount and copy operations with a tiny stand-in for ios.sh.
set -euo pipefail
cd "$(dirname "$0")"
tmp=$(mktemp -d "$(git rev-parse --path-format=absolute --git-common-dir)/vana-ios-test.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
git init -q "$tmp/a"
git -C "$tmp/a" worktree add -q --orphan "$tmp/b"
cp ios-cache.sh exact-rev rust-toolchain.toml "$tmp/a/"
export SDKROOT="$tmp/sdk"
mkdir "$SDKROOT"
touch "$SDKROOT/SDKSettings.json"
mkdir -p "$tmp/a/data/src"
echo '[workspace]
[package]
name = "vana-data"
version = "0.1.0"
edition = "2021"' > "$tmp/a/data/Cargo.toml"
touch "$tmp/a/data/src/lib.rs"
cargo generate-lockfile --offline --manifest-path "$tmp/a/data/Cargo.toml"
cat > "$tmp/a/ios.sh" <<'EOF'
#!/bin/sh
set -eu
mkdir -p .exact/sdk .exact/build data/target
# Exact names its device output after the directory containing app.contract.
product=".exact/sdk/target/skelios/device-${PWD##*/}-core-release/VANA.app"
if [ -e .exact/sdk/source ]; then
    test "$(cat .exact/sdk/root)" = "$PWD"
    test "$(cat .exact/sdk/source)" = first
    test "$(cat data/target/source)" = first
    test ! -e "$product"
    test ! -f .exact/build/output
    echo warm > .exact/build/output
else
    echo cold > .exact/build/output
fi
if [ "${VANA_CORE_ONLY:-}" != 1 ]; then mkdir -p "$product"; fi
echo "$PWD" > .exact/sdk/root
cp source .exact/sdk/
cp source data/target/
test "$(cat source)" != fail
EOF
chmod +x "$tmp/a/ios.sh"
cp -r "$tmp/a/"{ios.sh,ios-cache.sh,exact-rev,rust-toolchain.toml,data} "$tmp/b/"
build() {
    echo "$2" > "$tmp/$1/source"
    "$tmp/$1/ios-cache.sh"
    test "$(cat "$tmp/$1/.exact/build/output")" = "$3"
    rm "$tmp/$1/.exact/build/output"
}
echo fail > "$tmp/a/source"
if "$tmp/a/ios-cache.sh"; then exit 1; fi
build a first cold
build b second warm
build a third warm
echo '# lockfile change' >> "$tmp/b/data/Cargo.lock"
VANA_CORE_ONLY=1 build b first cold
VANA_CORE_ONLY=1 build b second warm
build b first warm
build b second warm
echo 'new SDK' > "$SDKROOT/SDKSettings.json"
build b first cold
build b second warm
printf '%040d\n' 1 > "$tmp/b/exact-rev"
build b fourth cold
: > "$SDKROOT/SDKSettings.json"
mv "$tmp/a" "$tmp/moved"
build moved first cold
build moved second warm
VANA_IOS_CACHE=0 build moved local cold
