#!/bin/sh
if [ -z "${XT_DARWIN:-}" ]; then
    XT_DARWIN=$(xtool sdk status | sed -n 's/^ *Path: //p')
    if [ -z "$XT_DARWIN" ] && [ -d "$HOME/.swiftpm/swift-sdks/darwin.artifactbundle" ]; then
        XT_DARWIN="$HOME/.swiftpm/swift-sdks/darwin.artifactbundle"
    fi
fi
export XT_DARWIN
export SDKROOT="${XT_DARWIN:?Run xtool sdk install}/Developer/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk"
