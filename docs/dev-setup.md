# Development machines

Any x86_64 or aarch64 Linux machine with Nix becomes a cycling development
machine. [flake.nix](../flake.nix) and its lock own every tool version. Three
cargo aliases ([.cargo/config.toml](../.cargo/config.toml)) run everything:

- `cargo t`: the Rust tests the branch can affect, through nextest
  ([below](#the-pr-gate)); `cargo t --all` runs every test.
- `cargo ci`: the PR gate ([below](#the-pr-gate)).
- `cargo dev <op>`: the device ops ([packages/dev/src/device](../packages/dev/src/device/lib.rs))
  and the host ops: build, trace, replay, fuzz
  ([packages/dev](../packages/dev/src/main.rs)). `cargo dev` alone lists them.

The default shell provides Python only to the USB bridge. Use
the Python shell for the [hand-run generators](#hand-run-generators) and web tests.

Agents work on a fast remote machine (fleet-hub) while the C606 stays
plugged into another one; only the image and text cross the network.

## Set up a machine

The machine needs Nix with flakes; the repository provides everything else.

```sh
git clone https://github.com/patrikduksin/cycling && cd cycling
nix develop
```

`nix develop` enters the dev shell; `nix develop -c <command>` runs one command
in it. The first shell downloads about 1 GB (about 4 GB in the Nix store, most
of it the two Rust toolchains); later ones start in about 2 s.
`cargo ci` once fills the compiler cache. Claude Code sessions
enter the shell through the [SessionStart hook](../.claude/hooks/dev-shell.sh),
which also keeps it from Nix garbage collection (`.local/dev-shell`).

What differs between machines belongs to the machine, not the repository: set
it in the environment, from the machine's own configuration. When the C606 is
on another machine, `CYCLING_DEVICE_HOST` names it as `user@<tailnet name>`;
fleet-hub sets `CYCLING_DEVICE_HOST=patrikduksin@patrikduksin` in its NixOS
configuration.

Claude Code installs the pstack plugin the first time it opens a trusted
checkout: [.claude/settings.json](../.claude/settings.json) names its
marketplace and enables it.

## What the shell provides

- Host Rust 1.100.0 with clippy, rustfmt and rust-src (rust-overlay).
- The Xtensa toolchain ([nix/esp-rust.nix](../nix/esp-rust.nix)): esp-rs Rust
  1.100.0.0 with rust-src and Espressif's xtensa-esp-elf GCC, pinned by upstream
  release digests in place of espup. `CYCLING_ESP_TOOLCHAIN` points at it;
  `cargo dev build` puts it first on `PATH` for the firmware build only.
- bun, espflash, sccache, cargo-nextest, ffmpeg, gh, rsync and ssh. On
  NixOS, `LD_LIBRARY_PATH` carries what the live simulator window and
  manylinux wheels load.
- `cycling`: the tasks of the `cycling remote` USB bridge only
  ([cli.py](../packages/dev/remote/python/src/cycling_devtools/cli.py)), which provide the remote flasher. Behind the bridge, `backup`, `flash`, `rollback`,
  `stock` and `stock-select` reach the chip through the visitor's page in
  Python. Use `cargo dev` directly for console and local device tasks.

`nix develop .#python` is the same shell plus Python 3.14 and uv (`UV_PYTHON`,
downloads off). `nix flake check` builds both environments; `nix flake update` moves every
pin at once and belongs in its own PR with `cargo ci` results.

## Fast builds

- `RUSTC_WRAPPER=sccache` with one cache per machine (`~/.cache/sccache`,
  50 GB), shared by every worktree. Override `SCCACHE_DIR` or
  `SCCACHE_CACHE_SIZE` in the environment. It caches library dependencies
  only: it keys a compile on the working directory, so it never hits for a
  workspace crate, build script, proc macro or test binary of another
  worktree.
- A new linked worktree starts with the primary checkout's build dirs
  instead. The dev shell sets `core.hooksPath` to `.githooks` so each checkout
  runs its own hooks. Its `post-checkout` runs [seed](../.githooks/seed) after `git worktree
  add`. It reflink copies `target/`, `vendor/trouble-host/target/` and
  `.local/firmware` (btrfs or XFS; elsewhere it copies nothing), then gives
  every tracked file and directory whose content matches the primary's
  working copy the primary's mtime. Files the branch changed keep their
  checkout mtime, so cargo rebuilds what they feed and nothing else. A unit
  whose dep-info shows it baked in a path of the primary checkout
  (`env!("CARGO_MANIFEST_DIR")`, `CARGO_BIN_EXE_*`) loses its fingerprint and
  builds again, about 12 s for the simulator's tests. Build scripts print
  `rerun-if-changed` paths relative to their package, so a seeded worktree
  watches its own files. `.githooks/seed SOURCE DEST`
  seeds from any checkout by hand.
- sccache keys each compile on the working directory and on every `CARGO_*`
  variable. Pass `--target-dir` to cargo: an exported absolute
  `CARGO_TARGET_DIR` stops every other worktree from reusing those builds.
- Target dirs stay per worktree, so parallel agents never queue on one cargo
  lock. `CYCLING_FW_TARGET_ROOT` moves the firmware target dirs elsewhere.
- On Linux, the [iPhone companion](../packages/companion/AGENTS.md#linux-iphone-builds)
  shares Exact's generated project across worktrees with matching inputs.
  Each checkout keeps its own SwiftBuild products and unsigned IPA. A fresh
  worktree can reuse Apple modules in `~/.cache/vana/ios-modules`.
  [ios-cache.sh](../packages/companion/ios-cache.sh) also shares the Exact tools
  and Rust dependencies when Bubblewrap and reflinks are available. Private
  copies see stable build paths, even when two worktrees build concurrently.
  To reclaim space between builds, remove old snapshots under
  `$(git rev-parse --git-common-dir)/vana-ios/v1/`.
- Firmware builds in one of two profiles; see
  [Dev and release firmware](#dev-and-release-firmware).
- The firmware compiles with a placeholder commit and build hash, which
  `cargo dev build` writes over in the linked ELF, so a commit that changes
  no firmware input rebuilds nothing.
- `cargo dev build [--variant NAME]`
  ([packages/dev](../packages/dev/src/firmware.rs)) builds the firmware with
  cargo alone: it reads `packages/firmware/<name>/device.toml` through
  [packages/firmware/firmware-build](../packages/firmware/firmware-build/src/lib.rs), names the
  build by its content and archives its listing in `.local/builds`, links,
  stamps, checks the main stack region and each frame against
  `packages/firmware/<name>/stack-frames.toml`, then saves the image with espflash.
  The image, its ELF and `stack-frames.md` land in `.local`
  (`CYCLING_IMAGE_DIR` moves them),
  and each ELF is archived in the primary checkout's `.local/elf`.
  `cargo dev stack-frames <ELF> --suggest` prints new budgets
  for a deliberate frame change.
- The tables generated from the manifests (the drivers' `fitted`
  constants, `vana_draw::limits`, the simulator's `models`) and the
  gzipped phone web client are build script outputs in `OUT_DIR`; nothing
  generated is committed.

## Dev and release firmware

| | dev (default) | release (`--release`) |
| --- | --- | --- |
| Cargo profile | `firmware-dev`: thin LTO, 16 codegen units, incremental, line tables only, linked without relaxation | `firmware`: fat LTO, one codegen unit, full debug info |
| Built by | `cargo dev build`, `cargo dev flash`, `cargo ci` | `cargo dev build --release`, `cargo dev flash --release`, the post-merge release check |
| Relink after a VANA edit | about 10 s at load 8, 11 to 16 s at load 20 | 35 to 75 s, on one core |
| Archived ELF | `.local/elf/<commit>[-dirty]-dev.elf` | `.local/elf/<commit>[-dirty].elf` |

- Ride on a release image: `cargo dev flash --release`. A dev image works on
  the C606 but is larger and inlines differently.
- Both builds check the main stack region against `[build].stack_budget` and
  every frame against the one table, and refuse to save an image that
  fails: a refused build leaves no `cycling.bin` behind to flash.
- A PR's `cargo ci` builds only the dev image. **A frame or main stack region
  that only the release image exceeds is caught after merge, not in the
  PR.** The primary checkout's
  [post-merge hook](../.githooks/post-merge) runs
  `cargo dev release-check` in the background after each pull of main: it
  builds the release image with its checks into `.local/release` and posts
  commit status `release` on that commit. Checks queue on cargo's lock, and a
  check whose commit is no longer HEAD when it ends posts nothing, so after a
  burst of merges only the newest gets a status. Its log is `.local/release/<commit>.log`. Run it by
  hand on a clean checkout of main the same way.
- The boot log's `build` line and a crash record's `elf=` say `dev=1` and
  `-dev`, so a backtrace decodes against the image that crashed.

## The PR gate

The [verify skill](../.agents/skills/verify/SKILL.md) says when to run
`cargo ci` and what comes after it. This section says how it works.

- `cargo ci` ([packages/dev](../packages/dev/src/main.rs)) refuses a tree with
  any change or untracked file. It checks a commit and runs up to five jobs
  in parallel. Each job writes its output to `target/ci/<job>.log`.
  - `firmware`: `cargo dev build` (the dev image) with the image in `.local/ci`, so it never
    replaces the `.local/cycling.bin` that `cargo dev flash` writes. The build
    fails a main stack region or a frame past its budget.
  - `test`: `cargo t`. The workspace has no doc tests; a check goes in a unit test.
    It runs the tests of the packages that own or read a file changed against
    the merge-base with `origin/main`, and of every package that depends on
    one (nextest `rdeps()`, dev-dependencies included), plus xtask's boundary
    tests. A shared path (`Cargo.lock`, a `Cargo.toml`, `packages/dev` and the
    rest of `EVERYTHING` in [affected.rs](../packages/dev/src/affected.rs)) or
    a path on no list there runs every test. `cargo ci` prints the selection
    and why; `cargo ci --all` runs everything, as CI on main does. A test
    fails when a source reads another package's path the lists miss. The
    replay of your private `.local/fixtures` runs only when the selection
    includes `shell-simulator`: run `cargo t --all` after adding one.
  - `lint`: clippy with `-D warnings` over every target, in
    `target/clippy` so it does not wait on the test build's lock, then
    `cargo dev check-format`: rustfmt over the workspace's Rust files that
    differ from where the branch left `origin/main`, which is formatted. On
    main, or when a manifest, rustfmt config or the toolchain changed, it runs
    `cargo fmt --all --check`.
  - `blood` runs the [host check](../packages/firmware/blood/README.md)
    with `--reference` when every Rust test runs or the diff touches the
    Blood tree, its Rust comparisons, the volume client or the phone page. The simulator
    comparisons are marked ignored in ordinary Rust runs. This job builds
    the simulator and runs them explicitly. No C606 or cross-build is needed.
  - `trouble-host`, only when every test runs: the vendored BLE host's tests with
    `security,peripheral,central,gatt`, which hold its ATT MTU 23 regression.
- It prints each job's wall time and the total, and the last lines of each
  failed job's log. Then it posts the `ci` commit status on HEAD, success or
  failure, with `gh api`. A commit GitHub has not seen gets no status, and
  `cargo ci` fails saying so: push first.
- Branch protection on main requires `ci` on a branch that is up to date with
  main; `gh pr merge <n> --squash` merges.
- The boundary rules are tests in `cargo t`
  ([packages/dev/tests/boundaries.rs](../packages/dev/tests/boundaries.rs)):
  dependency directions between packages, no `#[path]` or `include!` but the
  three generated modules' one `OUT_DIR` file each, no
  board name in portable code, the C606 composition's reach, VANA's domain
  layers, the network stack's one waiter, the device-api capability marks,
  the console, laid-out screens, a 2,000-line limit per Rust file, and
  document links and paths that exist. Each file is parsed once with syn.
- Web (`bun run check`) runs from the repository root in
  `nix develop .#python`, for the Python bridge and Chromium. The stack stories need port 5173 free.

## Checks you can run on your own work

`cargo ci` certifies a PR. These checks find bugs earlier, or find the ones
it does not reach. Run any of them at any time; none of them posts anything.

- `cargo t -E 'package(<crate>)'` runs one crate's tests, and
  `-E 'test(/name/)'` some of them. The alias always builds the whole
  workspace with one feature set, so `-p` would only rebuild it another way. `cargo dev check-firmware` is a firmware `cargo check`
  without the link. Run them after every edit.
- An `explore` search (`packages/firmware/vana-domain/src/testing.rs`) runs a state machine's real
  code breadth first from every starting state within small bounds, checks
  every named rule on every state and edge, and prints the shortest path to
  each broken rule. It catches an ordering or an interleaving that no
  hand-written test tried. Three machines have one: the ride recorder
  (`packages/firmware/vana-domain/src/ride/recorder/explore.rs`), the ANT sensor scan
  (`packages/firmware/vana-domain/src/sensors/scan/explore.rs`) and the course Follower
  (`packages/firmware/vana-domain/src/ride/course/follow/tests/explore/`). The small searches run
  with the tests. After any change to `packages/firmware/vana-domain/src/ride/recorder.rs`, its
  directory or `packages/firmware/vana-domain/src/ride/journal.rs`, also run the recorder's
  ignored wide search. Its `#[ignore]` reason gives its time and memory.

  ```sh
  cargo nextest run --locked --no-default-features -p vana-domain --lib --run-ignored only -E 'test(/^ride::recorder::explore::/)'
  ```

- The invariants are rules that must hold after every pass, such as "both
  journals riding" or "ride done shown while riding". VANA states them in
  `packages/firmware/vana/src/app/invariants.rs` and
  `packages/firmware/vana-domain/src/ride/recorder/invariants.rs`, compiled for tests and for the
  `invariants` feature and never for a device. The simulator checks them
  after every pass and panics on the first broken one, so every simulator
  test and every fuzz session checks them.
- `cargo dev fuzz` runs random sessions in the twin: courses, sensors, button
  presses, power cuts, torn writes and card refusals, judged after each step.
  It catches crashes, lost rides and broken invariants in combinations nobody
  wrote down. Run `cargo dev fuzz --minutes N` after a change to recording,
  storage, power or page flow. A finding prints its seed and the command that
  reproduces it. The [simulator README](../packages/dev/simulator/README.md) gives
  the flags and what each check judges.
- `cargo dev trace corpus` replays the 10 newest real rides of the primary
  checkout's `.local/ride-trace/` and `.local/traces/` under this build
  (`--all` for every one, `--list` to name them):
  it prints each stop, where the build asks something the ride holds no
  answer for, and fails only on a panic or a broken invariant. The corpus is
  private, so no gate runs it. Run it after a change to recording, storage
  or course following.
- The course Follower's large `explore` searches are `#[ignore]`d in
  `packages/firmware/vana-domain/src/ride/course/follow/tests/explore/deep.rs`; run them with
  `--run-ignored only` after a change to course following.
- Every night at 03:00 a systemd user timer (`cargo dev trace nightly
  --install`) pulls the day's rides from the C606 when it answers on USB and
  replays them. It presses no button, and it opens one GitHub issue per ride
  for a faithfulness divergence or a broken invariant, never for a stop.

## Hand-run generators

These run by hand when their inputs change, outside every gate, in
`nix develop .#python`:

| Generator | Writes | Run |
| --- | --- | --- |
| [Icons](../packages/firmware/vana-draw/icons/generate.py) | `packages/firmware/vana-draw/src/icons/art*.rs` | `uv run packages/firmware/vana-draw/icons/generate.py` ([ui](ui.md)) |
| [Fonts](../packages/firmware/shell/fonts/generate.py) | `packages/firmware/shell/src/rendering/font/faces*.rs` | `uv run packages/firmware/shell/fonts/generate.py` ([ui](ui.md)) |
| [Terrain packs](../packages/dev/terrain/README.md) | `.local/terrain/*.terrain`, test packs | `uv run --project packages/dev/terrain --locked cycling-terrain <command>` ([terrain](terrain.md)) |
| [Stock unpacker](../packages/firmware/c606/research/unpack.py) | `.local/stock` analysis files | `uv run --script packages/firmware/c606/research/unpack.py` ([research](../packages/firmware/c606/research/README.md)) |
| [Trouble Host config](../vendor/trouble-host/gen_config.py) | the config features in `vendor/trouble-host/Cargo.toml` and `build.rs` | `python3 vendor/trouble-host/gen_config.py` |

The bridge's own Python tests and the terrain builder's run there too:
`uv run --project packages/dev/remote/python --locked pytest -q packages/dev/remote/python` and
`uv run --project packages/dev/terrain --locked pytest -q packages/dev/terrain`.

## A device on another machine

The device host needs this repository's primary checkout at
`~/projects/cycling` (override with `CYCLING_DEVICE_CHECKOUT`), set up as above,
and `ssh <user>@<tailnet name>` working without prompts. Machines reach each
other over Tailscale SSH, set up fleet-wide in
[fleet-nix](https://github.com/patrikduksin/fleet-nix): no keys, no ssh aliases.

With `CYCLING_DEVICE_HOST` set, each `cargo dev` device op
([packages/dev/src/device](../packages/dev/src/device/remote.rs)) snapshots this checkout
(uncommitted and untracked files included) into a worktree of the host's
primary checkout under `.local/remote/`, so the host's USB lock, backup and
safety checks apply as usual. One ssh round trip runs the op: the snapshot is
pushed only when the host lacks it, `flash` builds here and sends only the
image to `flash-image` on stdin, and the `.local` evidence the op wrote comes
back to the same paths here. It comes back over a direct TCP connection on the
tailnet, not ssh: Tailscale SSH carries about 15 KB/s from a far host. This
machine listens on its tailnet address for the op, and the host connects back
with a one-time token. The
[remote device skill](../.agents/skills/remote-device/SKILL.md) owns the
procedure for agents.
