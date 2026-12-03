---
name: remote-device
description: Flash, test, read logs from or debug crashes on the C606 when it is plugged into another machine (CYCLING_DEVICE_HOST), and decode backtraces against the image built here.
---

# Remote device

Read the [C606 skill](../c606/SKILL.md) first: its rules and the device-safety
rules in [AGENTS.md](../../../AGENTS.md) apply unchanged. This skill adds how to
reach the device from a machine without it. [dev-setup](../../../docs/dev-setup.md)
explains the mechanism.

## Simulator first

Most behavior needs no hardware. Reproduce in a host test or a simulator
ride scenario first. Go to
the device for what the simulator cannot show: drivers, timing, radio, power,
storage and real sensors.

## Device tasks

`CYCLING_DEVICE_HOST` set means the device is elsewhere. Every device op in
`cargo dev`'s list then runs on that host by itself: `cargo dev flash` builds
here and flashes there. The files an op reads (a workout JSON, a `files put`
source, a terrain pack, the export an `rm rides/ --export` names, a `--scenario`)
travel with it to the host's
`.local/remote-input/`. `cargo dev device <op> [args]` runs any other op there.
Never ssh to the host to run tools there by hand. An explicit `--port` or
`CYCLING_PORT` runs the op on this machine instead.

| Goal | Command |
| --- | --- |
| Is the device there? | `cargo dev device-port` |
| One command | `cargo dev terminal STATUS` (or `INFO`) |
| Flash this checkout | `cargo dev flash` (builds here, then the host's A/B flash) |
| Logs | `cargo dev logs --seconds 30`, or `--until REGEX` to stop at a line |
| Back to the previous slot | `cargo dev rollback` |
| Pull a ride trace | `cargo dev trace pull [FILE] [--json]` (copies there, judges here) |
| Screenshot | `cargo dev screenshot .local/shot.png` (the PNG comes back to the same path) |

- One ssh round trip runs an op. The snapshot of this checkout is pushed only
  when the host lacks it, over one shared ssh connection with the op. The files
  the op wrote come back over a direct tailnet TCP connection to this machine,
  opened with a one-time token: Tailscale SSH carries about 15 KB/s back from a
  far host. A one-shot `INFO` takes about 1.7 s, an 800 KB trace pull about 8 s.
  A host that cannot connect back says so and leaves the files in its worktree.
- Every op returns once the device is ready for work and ends by itself, so
  it needs no `timeout` around it and no `sleep` after it, here or on the host.
- The host holds the one USB lock. A held lock prints the holder's pid and
  command, and the op waits up to 180 s for it, then fails: another agent has
  the device, so never work around it.
- Evidence (logs, reports, exports) comes back to the same `.local/` path the
  task printed. Read it here. An output path outside `.local/` (`files get`,
  `screenshot`, `--output`) is written to the host's
  `.local/remote-output/` and moved here to the path you gave (`saved PATH`).
- `cargo dev trace pull` only copies the trace on the host. Its marks
  and faithful check run here, after the copy comes back, against this
  machine's archived builds and TERRAIN packs.
- `CYCLING_*` task settings travel with the command.
- `stock`, `stock-select` and `backup` need the owner's
  go-ahead in the task; ask rather than run them.
- `cargo dev flash` (`--release` before a ride) is how you leave cycling firmware running after
  device tests.

## Crashes

`STATUS` reports `reset=` and `crash=` after a panic; `CYCLING_RESET` in the
boot log says why the device restarted. A panic also keeps a record in RTC
memory that outlives its reset: `CRASH` reads it back with the build commit
and archived ELF name, uptime, the core that panicked (`core=0` radio, `core=1` app),
file and line, the start of the message and up
to 24 return addresses, and `this_boot=true` when it caused this boot's reset.
The next boot also copies it to flash, so it stays until the next panic or
`CRASH CLEAR`, even after the device is switched off; no logs need to have
been running at the time. `source=rtc` means RTC memory still held it,
`source=flash` that a power-off cleared RTC memory and the flash copy answered.

`TEST 11` and `TEST 12` both reset with a controlled panic about a second
after `ACCEPTED` (pipe one ahead of a command to reset in the middle of it).
`TEST 11` syncs the ride trace to the card first. `TEST 12` does not, so the
trace's last blocks are only in PSRAM: the next boot's trace summary says how
many it salvaged into the trace before (`blocks salvaged into it after the
crash`), and that trace ends with the pass of the `TEST 12` command.

Decode with `cargo dev terminal CRASH | cargo dev backtrace`, or
`cargo dev backtrace <log>` for a captured panic print. `cargo dev build` keeps the
newest 24 builds' ELFs as `.local/elf/<commit>[-dirty][-dev].elf` in the
primary checkout (and the last as `.local/cycling.elf`); the record's `elf=`
picks its own, and decoding refuses an ELF without the record's commit. Post the decoded frames, not raw addresses,
in the issue or PR. Watchdog and brownout resets leave no record.
