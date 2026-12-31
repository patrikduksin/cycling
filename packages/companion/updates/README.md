# Update VANA on an iPhone

Run the commands in `packages/companion` on a [Linux build host](../AGENTS.md#linux-iphone-builds).
The standard `bun run ios` build omits the USB reader and signed updates.

## Install VANA Dev

1. Enable Developer Mode on one registered iPhone. Unlock it and connect
   it by USB. Pair it with the computer that has the cable.
2. Authenticate xtool on the build host. Install `uv` on the computer
   with the cable and start `usbmuxd` there if it runs Linux. For remote
   USB, set `VANA_IPHONE_HOST` to its SSH host name. Use an SSH key that
   works in batch mode. Leave the variable unset for local USB.
3. Build and install the development IPA. The build host signs it with
   xtool 2 and sends only the signed IPA to the USB host. The installer
   closes the previous VANA Dev process, installs the update, checks the
   version on the phone and launches the app.

   ```sh
   bun run ios --dev
   bun run ios:install
   ```

   To test a deployed preview, use
   `bun run ios --dev --dev-host <site>.<account>.workers.dev` for the build
   step. Use the Site hostname configured as the preview’s `AUTH_BASE_URL`,
   without the HTTPS prefix. The signed app uses that host for sign-in and
   FIT uploads. Each host has a separate session, sync record and local FIT
   directory. Bluetooth pairing stays with the app. A build without
   `--dev-host` uses cycling.computer.

4. Keep **VANA Dev** in the foreground with any sheets closed.

   ```sh
   bun run ios:watch
   ```

5. Edit a screen, an action, `app.forma`, or a translation in `strings`.
   The watcher reports the elapsed time after the iPhone commits a frame.
   A compile error leaves the current screen in place. Save again to retry.

The watcher replaces the Exact session. It reopens the current route and
resets screen state. The native Bluetooth connection, sync tasks, and
storage stay with the iPhone process. Use `--path /device` to open a
specific route on every save. Use `--once` to send one update and exit.

The first watch builds a Rust compiler for the pinned Exact SDK. Linked
worktrees reuse the compiler and the last confirmed install for that SDK.
Run `bun run ios:watch` directly in a new worktree. If you have several
phones, pass `--baseline /path/to/companion/.exact/build/ios/dev` to select
the matching build. `VANA_IOS_CACHE=0` disables sharing.

Rebuild and install VANA Dev after you change Rust, Swift, a native module
contract, bundled assets, or the Exact revision. Do the same if the compiler
reports a missing native capability, expression, or style. For example, a
screen can switch between two colors that the build already uses. Adding
a new color value in `app.forma` can require a new IPA.

## Test recovery on VANA Dev

Use the development keys that the build creates under
`${XDG_STATE_HOME:-$HOME/.local/state}/vana/updates/dev`. Preserve the
sequence file. The examples assume fresh keys. On later runs, choose
higher numbers and new output directories.

1. Sign the original embedded plan. Then edit the Contract source.

   ```sh
   feeds=$(mktemp -d)
   bun run ios:stage "$feeds/original" --sequence 1 --embedded
   ```

2. Sign the edit against the original. Send it through the paired USB
   connection to Exact's signed update verifier.

   ```sh
   bun run ios:stage "$feeds/edit" --sequence 2 --recovery "$feeds/original/update.json"
   bun run ios:apply "$feeds/edit"
   ```

3. Quit and reopen **VANA Dev**. Check the active sequence with
   `bun run ios:status`. Allow 30 seconds in the foreground for the
   selected release to become healthy.
4. To rehearse a failed launch, run `bun run ios:recover` within those
   30 seconds. Relaunch the app and check the active sequence again.

## Stage a release for a static HTTPS origin

Use a separate key set and URL for each preview or production channel.
The installed app trusts the channel in its native build. Check
[App Review Guideline 2.5.2](https://developer.apple.com/app-store/review/guidelines/#software-requirements)
before publishing. Submit changes to features or functionality through App Review.

1. Follow [Exact's signing instructions](https://github.com/expo/exact/blob/ddef8f036323cf746622f8dbd7ff34c4ea6af8c2/toolchain/guides/app.md)
   to run `./exact keys` with its output outside the checkout. Use domain
   `computer.cycling.vana`, target `ios-arm64`, runtime ABI 1, plan format 7,
   and schema version 1. Set the origin to the full HTTPS URL of `update.json`.
   Keep the root key offline. Store the release keys and their sequence
   file together on the signing machine.
2. Give the builder the public `delivery.json`. Keep a trusted copy of the
   unsigned archive and its receipts before you sign and distribute the IPA.
   Choose a new archive directory for every native release.

   ```sh
   bun run ios --delivery "$PUBLIC/delivery.json" --archive "$ARCHIVE"
   ```

3. On the signing machine, set `KEYS` to the private `release` directory.
   Create an initial snapshot and a candidate in separate directories.
   Use the same Exact revision as the installed build.

   ```sh
   bun run ios:stage "$OUT/base" --baseline "$ARCHIVE" --keys "$KEYS" --sequence 1 --embedded
   bun run ios:stage "$OUT/next" --baseline "$ARCHIVE" --keys "$KEYS" --sequence 2 --recovery "$OUT/base/update.json"
   ```

4. Test the candidate on the preview channel. Stage it separately for
   production. The commands only write local files. When you publish,
   upload the files under `blobs/` first. Replace `update.json` last.
   Preserve older blobs and signed feeds for recovery.

The app checks the origin after the first frame and uses an accepted
update on the next launch. For later updates, pass the current signed
`update.json` as `--recovery`. To restore the original plan across the
channel, add `--embedded` and choose a higher sequence number.
