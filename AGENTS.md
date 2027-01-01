# cycling

Code and tools own implementation and verification mechanics; GitHub issues and
PRs own requirements, decisions and history. Read
[architecture](docs/architecture.md) before changing ownership or interfaces.

## Where to look

| Path | Owns |
| --- | --- |
| [`packages/firmware/blood`](packages/firmware/blood/README.md) | Native Blood C606 experiment and headless simulator. Rust remains the release path. |
| `packages/firmware/vana` | Cycling app: runtime, tile composition and screens |
| `packages/firmware/vana-domain` | Rides, courses, workouts, sensors and kept files |
| `packages/firmware/vana-draw` | Drawing primitives: canvas, chrome, themes, icons, cues |
| `packages/firmware/c606` | Hardware and firmware composition; sanitized research in `research/` |
| `packages/firmware/device-api` | Capability contracts |
| `packages/firmware/shell` | Shared UI policy |
| `packages/firmware/services` | Portable mechanisms |
| `packages/firmware/console` | Device command sessions |
| `packages/dev/simulator` | Host simulation |
| `packages/dev/src/device` | Device operations behind `cargo dev`: backup, A/B flash, console, logs |
| `packages/dev` | `cargo t`, `cargo ci` and the host ops of `cargo dev` |
| `packages/dev/remote` | Developer-side USB agent and Python firmware operations |
| `packages/companion` | Exact phone app, native code and signed updates |
| `packages/web` | Alchemy Domain, rider API, Effect UI, sync, relay and the `cycling remote` USB bridge ([README](packages/web/src/Usb/README.md)) |
| `flake.nix`, `nix/` | Development environment and tool versions |

Keep package interfaces small and internals private. Split packages by
meaningful ownership, not file count.

## Checks

Run checks in the flake dev shell
([dev-setup](docs/dev-setup.md)). Commit `Cargo.lock` and `bun.lock`.

- In `nix develop .#python`, use `bun install --frozen-lockfile` and `bun run check`.
  Write [TypeScript stories](packages/web/README.md#verify-the-app) through the
  model, the UI or the deployed stack. Run Alchemy directly with `bun alchemy`.

- For the Blood experiment, run `packages/firmware/blood/check --reference`.
  Add `--companion` for phone sync and `--firmware` for dev and release stack
  checks on the bench, ride and BLE sensor images. Use `--stress` for guards,
  sanitizer runs and generated rides.
  Use the [simulator](packages/firmware/blood/README.md) for parallel work.
  Model new protocols with Blood's `verify` package. `cargo ci` runs the host
  check with `--reference` for Blood and comparison changes and full test runs.

- `cargo t`: the Rust tests your changes against `origin/main` can affect
  (the packages that own or read a changed file and their dependents, boundary
  rules always), through nextest; `cargo t --all` runs every test. Inner loop:
  `cargo t -E 'package(<crate>)'` after every edit, and `cargo t` before you commit.
- `cargo ci`: the one PR gate. It refuses a dirty tree, then runs the
  firmware build with its stack budgets (`cargo dev build`), `cargo t`'s
  selection (`cargo ci --all` for every test),
  clippy with rustfmt and the Trouble Host tests at once, prints each job's
  wall time, and posts the
  `ci` commit status on HEAD. Push first. It takes under a minute on a warm
  tree.
- `cargo t` and `cargo ci` bound themselves: nextest kills a test stuck
  past 180 s, so they need no `timeout` around them and no `sleep` loop to
  poll them.
- `cargo dev <op>`: device and host operations (backup, flash, rollback,
  stock, terminal, logs, files, store, screenshot, trace, replay, fuzz and the
  rest; `cargo dev` alone lists them). Each returns once the device is ready
  for work and ends by itself, so it needs no `timeout` around it and no
  `sleep` after it.
- The tools are built to answer the moment they can, so an agent never has
  to wait or poll. `timeout` and `sleep` are not banned: use them when
  they are the right instrument. When you reach for one to work around a
  cycling tool that is slow, hangs or returns too early, that is a defect in
  the tool: fix the tool, or report it.
- The dev shell has no Python. `cycling <task>` is only the `cycling remote`
  USB bridge ([packages/web/src/Usb/README](packages/web/src/Usb/README.md)).
  The hand-run generators and web's Python-backed tests run in
  `nix develop .#python` ([dev-setup](docs/dev-setup.md#hand-run-generators)).
- Verify, review and merge with the [verify skill](.agents/skills/verify/SKILL.md)
  before you open or update a PR. GitHub CI runs only on pushes to main.
- `cargo dev build` after a VANA edit takes about 10 s on a quiet machine,
  and about 2 s after a commit that changes no firmware input. It builds the
  dev image; `--release` builds the one riders flash (35 to 75 s), and only
  the post-merge release check proves its stack budgets
  ([dev-setup](docs/dev-setup.md#dev-and-release-firmware)).
  [Checks you can run on your own work](docs/dev-setup.md#checks-you-can-run-on-your-own-work)
  lists the deeper ones and when each is worth its time.
- Disk: a worktree carries up to 10 GB of target dirs (`target/`,
  `vendor/trouble-host/target/`, `.local/firmware`). A new worktree starts
  them as reflink copies of the primary checkout's
  ([seeding](docs/dev-setup.md#fast-builds)), which share blocks until they
  are rebuilt. Remove a merged worktree with `git worktree remove`.
- Preserve the licensed [Trouble Host patch](vendor/trouble-host/CYCLING-PATCH.md)
  and its minimum-MTU (ATT MTU 23) regression coverage.

## Device safety

Read the [C606 skill](.agents/skills/c606/SKILL.md) before flashing, serial
access or device tests. It owns the procedure; these rules always apply:

- Change device firmware only through `cargo dev backup`, `cargo dev flash`,
  `cargo dev rollback`, `cargo dev stock` and `cargo dev stock-select`.
- Stock lives in the verified private backup, not on the device: cycling may
  occupy both A/B application slots, and `cargo dev stock` restores the complete
  backup of the 16 MiB internal flash. Never touch eFuses. Preserve the
  bootloader and partition table.
- The whole eMMC belongs to cycling: its volume table is at sector 0, and no
  tool restores stock's card data. Stock booted after a restore finds no
  FAT32; static analysis says it then formats the whole card (never run on
  hardware).
- A flash keeps settings and rides while their formats are unchanged:
  `cargo dev flash` compares the stub's MD5 of the owned reservations before and
  after the write. Each persisted format has one version byte. A format change
  bumps it and wipes the data. Firmware refuses data with another version as
  foreign and never overwrites it.
- Serialize all device access. Linked worktrees share the primary checkout's
  `.local` device lock and backup. When `CYCLING_DEVICE_HOST` is set the device
  is on that machine: `cargo dev <op>` runs there by itself, and the
  [remote device skill](.agents/skills/remote-device/SKILL.md) owns the rest.
- Validate changed hardware access or display timing on hardware, and report
  what was actually observed.
- Leave cycling firmware running on the development device after tests: a
  release image (`cargo dev flash --release`), since Patrik may ride it.
- Publish code, tools and sanitized findings. Keep vendor firmware, disassembly,
  flash dumps, credentials, identifiers and raw captures in ignored `.local/`.

## Workflows

- A cycling.computer connect code, or a new device to check for cycling
  firmware: [new-device](.agents/skills/new-device/SKILL.md).
- Autonomous issue or queue delivery: [deliver](.agents/skills/deliver/SKILL.md).
- A rider's account of a ride problem, a battery that drains too fast, or a
  `.trace` file: [ride-trace](.agents/skills/ride-trace/SKILL.md).
- A change to `cores.rs`, the panic handler, a `park()` caller or the boot
  order: model-check it with [park-protocol](.agents/skills/park-protocol/SKILL.md).

## Spending tokens

Every tool call sends the whole conversation again, so a session costs its
number of calls times its size.

- Batch lookups. Send related searches and reads as parallel calls in one
  message, or chain them in one command when one feeds the next. Do not spend
  a turn on each `grep`.
- Keep an agent to one slice: a unit a fresh agent finishes in about 100 tool
  calls. Past that, commit, and hand the rest to a fresh agent with the
  brief, the branch and what is left.
- A long hunt through code you will not edit goes to an explore agent. Keep
  its answer, not its output.
- An owner that only waits on its workers reports and returns. Wait on a
  build with a background command, not a `sleep` loop.
- Merge what other streams build on first: a shared kit, and deletions. Then
  fan out, four streams at most. A stream that needs an open PR stacks on its
  branch.
- New simulator scenarios go in a file per screen. The boundary tests
  (`packages/dev/tests/boundaries.rs`) hold the large files at their size.
