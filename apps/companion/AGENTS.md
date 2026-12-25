# VANA companion

Run commands here with Git, Bun and rustup. `./exact` prepares the pinned
Exact 3 checkout in `.exact/sdk` on first use. The CLI and the Rust crates
in `data` must use the same revision. To update, change `rev` in `./exact`,
run `./exact --version` and refresh `data/Cargo.lock` if needed.

- `bun run test` checks iOS, runs the Contract scenarios and tests the Rust data layer.
- `bun run build` builds the web preview. `bun run start` serves it locally.
  For the web tools, follow “TypeScript tools” in `.exact/sdk/docs/site/pages/start.md`.
  Bluetooth, sync and FIT sharing need the iPhone app.
- `bun run ios` builds an unsigned device IPA at `.exact/build/ios/device/VANA.ipa`.
  It needs Python 3, zip and LLVM's `llvm-objcopy`. On macOS use Xcode. On this
  Linux host use Swift, LLVM, ImageMagick and the Darwin SDK installed by
  `xtool sdk install`. Check the SDK with `xtool sdk status`. Exact's standalone
  builder compiles the host. `xtool-xcrun` routes its Apple tool calls to the
  SDK and LLVM. The Linux build uses PNG icons and needs a Mach-O capable
  `/usr/bin/nm` (provided here by NixOS envfs). Signing and publishing are separate.

The views live in `app.contract` and `today.contract`. The typed boundary is
`modules/vana/module.contract`. Its Swift provider owns iOS services and drives
the Rust sync state machine in `data/src`. Keep the bundle ID, Keychain service
and Application Support path stable across upgrades. Test pairing, restoration,
background transfers and FIT sharing on an iPhone after native changes.
