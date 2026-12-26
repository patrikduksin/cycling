#!/usr/bin/env bash
# Exact embeds the SDK path in both its tools and its iOS build inputs.
# Use the same path in a private mount namespace for every checkout.
set -euo pipefail
cd "$(dirname "$0")"
[[ $(uname -s) == Linux && ${VANA_IOS_CACHE:-1} != 0 ]] || exec ./ios.sh
common=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || exec ./ios.sh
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
seed="$cache/seed-$(printf %s "$work" | sha256sum | cut -d" " -f1)"
mkdir -p "$work" || exec ./ios.sh
tmp=$(mktemp -d "$cache/build.XXXXXXXX") || exec ./ios.sh
trap 'rm -rf "$tmp"' EXIT
fallback() {
    echo 'iOS cache unavailable, building in this checkout' >&2
    ./ios.sh
    exit 0
}

# Clone only complete snapshots. No build ever writes into the seed.
if [[ -d $seed ]]; then
    cp -a --reflink=always "$seed" "$tmp/tree" || fallback
    echo 'Reusing iOS build cache' >&2
else
    cp --reflink=always exact-rev "$tmp/probe" || fallback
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
"${build[@]}" ./ios.sh

if [[ ! -d $seed ]]; then
    # Another checkout's source may predate this build. Always regenerate
    # the app's Rust code and Contract bindings, even with older mtimes.
    "${build[@]}" cargo clean --manifest-path data/Cargo.toml --release \
        --target aarch64-apple-ios -p vana-data
    # Keep the tools and compiler caches. Drop the SDK's incremental
    # state and the app-specific Swift products, archives and link map.
    target="$tmp/tree/.exact/sdk/target"
    device="$target/skelios/device-companion-core-release"
    rm -rf "$target/debug/incremental" "$device/VANA.app"
    find "$device" -maxdepth 1 -type f ! -name core-links.rs -delete
    # If two first builds finish together, keep the first successful one.
    mv -nT "$tmp/tree" "$seed"
fi
