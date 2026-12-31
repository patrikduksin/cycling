---
name: park-protocol
description: Model-check the C606 two-core park protocol (cores.rs park, the answer handlers, the panic stop and reset, boot) with TLA+ after any change to it or its callers. Use when a diff touches packages/firmware/c606/src/cores.rs, the panic handler in drivers/crash_rtc.rs, a park() call site, the boot order in board.rs or main.rs, or the pinned esp-hal, esp-rtos, esp-sync or esp-storage versions.
---

# Park protocol model check

The radio core and the app core stop each other with `cores::park` around
flash writes, light sleep and the SD clock gate, and a panic on either core
stops the other before it resets. A hand review of interleavings missed a bug
the device then found: a stalled core that survived a reset. The TLA+ model in
`packages/firmware/c606/formal/` checks every interleaving within its bounds. Its
README lists the properties, the findings, what is left out and which code
line each model action stands for.

A hold masks the held core's scheduler, so nothing in esp-rtos that only the
held core can retire may keep the timer armed meanwhile; for time slices the
fork commit `de7e7d80` guarantees it (`docs/esp-hal.md`).

## Does this change need it

Run the check when the diff touches any file named in
`packages/firmware/c606/formal/anchors`, any `park()` caller, `start_app` or its
caller in `main.rs`, or the esp crate versions in `Cargo.toml`. Run it too
when a change adds a `park()` caller, a thread that calls `park`, or a lock
that masks below level 5.

```sh
git diff --stat b1dcee776 -- packages/firmware/c606/src/cores.rs packages/firmware/c606/src/cores \
  packages/firmware/c606/src/drivers/crash_rtc.rs packages/firmware/c606/src/drivers/storage.rs \
  packages/firmware/c606/src/drivers/sdmmc.rs packages/firmware/c606/src/drivers/sleep.rs \
  packages/firmware/c606/src/drivers/boot_watch.rs \
  packages/firmware/c606/src/capabilities/power.rs packages/firmware/c606/src/board.rs \
  packages/firmware/c606/src/main.rs Cargo.toml packages/firmware/c606/Cargo.toml
```

`b1dcee776` is the sync commit: the last commit at which the model was
confirmed to describe the code. Anything in that diff that changes behaviour
needs the model reviewed, not only rerun.

## Run

```sh
packages/firmware/c606/formal/check            # about 4 min
packages/firmware/c606/formal/check --mutants  # about 4 min; each mutant must be FOUND
packages/firmware/c606/formal/check --drift    # seconds; drift and its eight code breaks
```

The script needs `nix` and pins TLC through this repository's `flake.lock`.
It never touches the device.

- `PASS`: the property holds within the bounds in the README.
- `FOUND name`: a known finding (README, Findings) still reproduces. The
  next line is its shortest path, as model action names.
- `GONE name`: a known finding no longer reproduces. If a fix landed, update
  the model to the fixed code (see below), then move the finding's config out
  of `findings/` and its invariant into `faults.cfg` or `live.cfg`.
- `FAIL`: a property that held now breaks, with its path.
- `DRIFT`: a statement the model depends on is gone from the code. The model
  may describe old code. Do not trust any other line until this one is
  resolved.

Read a failing path with the pstack `/statechart` skill. It runs TLC on a
spec and config and tells the shortest path to each broken rule as plain
steps. Give it `packages/firmware/c606/formal/ParkProtocol.tla` and the config that
failed, and work in a scratch copy.

## Real bug or model error

Replay the path against the code, one action per step, using the README's
"Action to code" table. Then decide:

- Each step is something the code and the chip can do, in that order: it is
  a bug. Report it with the path in the code's words and the file:line to
  fix. Do not weaken the property, and do not change firmware unless asked.
- A step cannot happen on the chip: the model is too loose. Check the pinned
  crate source before deciding. The sources are in
  `~/.cargo/registry/src/*/esp-rtos-0.4.0`, `esp-sync-0.3.0` and
  `esp-storage-0.10.0`, and esp-hal is at
  `~/.cargo/git/checkouts/esp-hal-*/de7e7d8`. Tighten the action, cite
  the source line in a comment, and rerun with `--mutants`. Every mutant must
  still be `FOUND`.
- A liveness failure whose loop needs one core to do something infinitely
  often (park, take a lock) is a starvation claim. It is real only if the
  code can repeat that step without end. Say what bounds it.

## Update the model for an intended change

1. Edit the action or actions that stand for the changed code. Keep one
   indivisible step of code (one atomic access, one register write, one
   interrupt entry) as one action, and keep the code's names.
2. Update `anchors` with the new statements, each a whole trimmed line, in
   the file's line order, once per occurrence, and `PARK_CALLS` in `check`
   when the `park()` call sites change. Update the README's "Action to code"
   table with the new lines.
3. Run `check --mutants`. A new property gets a mutant that breaks it.
4. Move the sync commit in this file and in the README to the commit you
   checked, but only after the model describes the code at that commit.

## Coverage

| Code | Model |
| --- | --- |
| cores.rs `start_app`, `park`, `Parked::drop`, `stop_other_for_panic`, `reset_after_panic`, `clear_stalls`, `answer` | every action |
| crash_rtc.rs `panic` | `Panic*`, `Stop*` |
| boot_watch.rs `reset_chip_within`, `disarm`; esp-hal `Rwdt`, `esp_hal::init` | `StopArm`, `PanicDisarm`, `WatchdogReset`, `Reboot` |
| storage.rs `read`, `program`, `erase`; power.rs light sleep; sdmmc.rs `sdio_host_gate`; probe.rs `holding` | `CallPark`, `EndHold` |
| board.rs `init` (clear, crash copy); main.rs `start_app` call | boot actions |
| esp-rtos 0.4.0 `start_second_core`; esp-hal de7e7d8 `start_app_core`, `park_core`; esp-sync 0.3.0 `rsil 5` | `StartCore`, `WaitSched`, `AppScheduler`, `StopFreeze`, lock actions |

Sync commit: `b1dcee776` (PR 595).
