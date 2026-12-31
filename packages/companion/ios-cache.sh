#!/usr/bin/env bash
# Exact embeds the SDK path in both its tools and its iOS build inputs.
# Use the same path in a private mount namespace for every checkout.
set -euo pipefail
cd "$(dirname "$0")"
[[ $(uname -s) == Linux && ${VANA_IOS_CACHE:-1} != 0 ]] || exec ./ios.sh
common=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || exec ./ios.sh
command -v setsid >/dev/null || exec ./ios.sh
if command -v bwrap >/dev/null; then
    wrap=(bwrap)
elif [[ -e /etc/NIXOS ]]; then
    wrap=(nix shell nixpkgs#bubblewrap -c bwrap)
else
    exec ./ios.sh
fi

rev=$(cat exact-rev)
[[ $rev =~ ^[0-9a-f]{40}$ ]]
cache="$common/vana-ios/v1/$rev"
work="$cache/companion"
# Nix binaries can refer to store paths that disappear after an upgrade.
identity() {
    printf '%s\n' "$work"
    sha256sum rust-toolchain.toml data/Cargo.lock "$SDKROOT/SDKSettings.json"
    for tool in cc rustc swiftc clang; do
        if path=$(command -v "$tool"); then
            readlink -f "$path"
            "$tool" --version
        fi
    done
}
seed="$cache/seed-$(identity | sha256sum | cut -d' ' -f1)"
# A Rust edit can be the first build after a dependency change. Keep those
# tools for the next edit and let the next full build add the Apple products.
base=$seed
if [[ ! -d $seed ]]; then
    base="$seed-core"
    if [[ ${VANA_CORE_ONLY:-} == 1 ]]; then seed=$base; fi
fi
if [[ ${VANA_SWIFT_ONLY:-} == 1 ]]; then
    sdk="$base/.exact/sdk"
    [[ -x "$sdk/target/debug/exact" ]] || exec ./ios.sh
    export EXACT_TOOLCHAIN_ROOT="$sdk"
    exec ./ios.sh "$sdk/target/debug/exact"
fi
mkdir -p "$work" || exec ./ios.sh
tmp=$(mktemp -d "$cache/build.XXXXXXXX") || exec ./ios.sh
trap 'rm -rf "$tmp"' EXIT
trap 'exit 143' INT TERM HUP
fallback() {
    echo 'iOS cache unavailable, building in this checkout' >&2
    ./ios.sh
    exit 0
}

# Clone only complete snapshots. No build ever writes into the seed.
if [[ -d $base ]]; then
    cp -a --reflink=always "$base" "$tmp/tree" || fallback
    echo 'Reusing iOS build cache' >&2
else
    printf %s "$rev" > "$tmp/source"
    cp --reflink=always "$tmp/source" "$tmp/probe" || fallback
    mkdir -p "$tmp/tree"/{.exact,target}
fi
mkdir -p .exact/build data/target
build=("${wrap[@]}" --die-with-parent --dev-bind / / --bind "$PWD" "$work"
    --unsetenv CARGO_TARGET_DIR --unsetenv CARGO_BUILD_TARGET_DIR --unsetenv CARGO_BUILD_BUILD_DIR
    --bind "$tmp/tree/.exact" "$work/.exact"
    --bind "$PWD/.exact/build" "$work/.exact/build"
    --bind "$tmp/tree/target" "$work/data/target"
    --chdir "$work")
"${build[@]}" true || fallback
# Stop the whole build before the EXIT trap removes its writable copy.
cancel() {
    kill -TERM -- "-$child" 2>/dev/null || true
    wait "$child" || true
    exit 143
}
setsid "${build[@]}" ./ios.sh &
child=$!
trap cancel INT TERM HUP
wait "$child"
trap 'exit 143' INT TERM HUP

if [[ ! -d $seed ]]; then
    # Another checkout's source may predate this build. Always regenerate
    # the app's Rust code and Contract bindings, even with older mtimes.
    "${build[@]}" cargo clean --locked --manifest-path data/Cargo.toml --release \
        --target aarch64-apple-ios -p vana-data
    # Keep the tools and compiler caches. Drop the SDK's incremental
    # state and the app-specific Swift products, archives and link map.
    target="$tmp/tree/.exact/sdk/target"
    device="$target/skelios/device-companion-core-release"
    rm -rf "$target/debug/incremental" "$device/VANA.app"
    if [[ -d $device ]]; then
        find "$device" -maxdepth 1 -type f ! -name core-links.rs -delete
    fi
    # If two first builds finish together, keep the first successful one.
    mv -nT "$tmp/tree" "$seed" || [[ -d $seed ]]
fi
