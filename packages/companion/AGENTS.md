# VANA companion

Run commands here with Git, Bun and rustup. `./exact` prepares the pinned
Exact 3 checkout in `.exact/sdk` on first use. The CLI, `data`, and the
Contract compiler in `updates` must use the same revision. To update,
change `exact-rev`, run `./exact --version`, and refresh both Cargo locks.
Check the compiler against a fresh iOS archive.

- `bun run test` checks iOS, runs the Contract scenarios and tests the Rust data layer.
- `bun run build` builds the web preview. `bun run start` serves it locally
  with live reload for Contract edits.
  For the web tools, follow “TypeScript tools” in `.exact/sdk/docs/site/pages/start.md`.
  Bluetooth, sync and FIT sharing need the iPhone app.
- `bun run ios` builds an unsigned device IPA at `.exact/build/ios/device/VANA.ipa`.
  It needs Python 3.10+, rustup, and LLVM's `llvm-objcopy`. On macOS use
  Xcode and zip. Signing, installation and AppDrop publishing are separate.
- To [refresh Contract on an iPhone or stage a signed update](updates/README.md),
  build VANA Dev on Linux with `bun run ios --dev`.
- `bun run test:updates` tests the USB protocol and runs signed release
  checks against Exact. Build VANA Dev first for the real archive case.

### Linux iPhone builds

Use the host shell with Swift, LLVM (including LLD 23 and a Mach-O
capable `/usr/bin/nm`) and ImageMagick. On NixOS the build uses the repo's
pinned xtool 2 beta. Install Xcode once from the repo root with
`nix run .#xtool -- xcode install --slim /path/to/Xcode.xip`. Check with
`nix run .#xtool -- xcode status`. Elsewhere install xtool 2 on PATH or set
`XTOOL` to its absolute path.

Run `bun run ios` to test on a physical iPhone. The standalone app includes
the Contract plan and statically links the Rust sync code in `VanaCore`.
Exact regenerates the host when the Contract or assets change. Swift-only
edits skip Cargo. Rust edits rebuild `VanaCore` and relink the executable.
Keep `.exact/build/ios` for incremental builds. Use `VANA_IOS_CACHE=0 bun run ios`
to regenerate with this checkout's own Exact SDK, including local SDK edits.

Linked worktrees [share build inputs](../../docs/dev-setup.md#fast-builds).
Run `./test-ios-cache.sh` on Linux with Bubblewrap and reflinks to exercise
the dependency cache without an iPhone. Run `python3 test-ios-build.py` to
check that real Swift and Rust edits reach the IPA in an isolated copy.

The views live in `app.contract` and `today.contract`. The typed boundary is
`modules/vana/module.contract`. Its Swift provider owns iOS services and drives
the Rust sync state machine in `data/src`. Keep presentation and foreground
interactions in Contract. Keep the bundle ID, Keychain service
and Application Support path stable across upgrades. Test pairing, restoration,
background transfers and FIT sharing on an iPhone after native changes.
