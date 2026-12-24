---
name: c606
description: Flash, access serial, debug or measure the connected Magene C606 safely, preserving the stock backup, boot metadata and persisted data.
---

# C606

The device-safety rules in [AGENTS.md](../../../AGENTS.md) always apply. This
skill adds the procedure for flashing, device access, testing and reporting.
When the device is on another machine (`CYCLING_DEVICE_HOST`), run these tasks
through the [remote device skill](../remote-device/SKILL.md).

## Firmware: backup, A/B flash, rollback, stock

| Task | Does |
| --- | --- |
| `cargo dev backup` | One-time full-flash backup into private `.local/device`. With a backup there, it verifies it against the device instead and never overwrites it. |
| `cargo dev flash` | Builds the firmware, writes the slot that is not selected, verifies it, checks the stub's MD5 of every `[owned]` range is unchanged, selects and boots it, and returns once its console admits work. |
| `cargo dev rollback` | Validates the cycling image in the other slot and boots it. No slot writes. |
| `cargo dev stock` | Full restore of the verified 16 MiB backup. The eMMC is not in it. Asks for confirmation (`--confirm-restore` skips it). |
| `cargo dev stock-select` (alias `boot-stock`) | Boots slot A without rewriting flash, only while it still holds the verified stock image. |
| `cargo dev flash-image` | `flash` for an image built elsewhere: writes the existing `.local/cycling.bin` (or `--image PATH`) without building. |
| `cargo dev monitor` | Reads USB output without resetting (`--seconds N`, default 15). |

These tasks run [tools/device](../../../tools/device/src/firmware.rs) on the
flash geometry of [device.toml](../../../devices/c606/device.toml). It verifies
the device and baseline, validates the image and ranges, and reads back
changes. The write types in
[layout.rs](../../../tools/device/src/layout.rs) allow three writes only: a
validated cycling image into the slot that is not running, below the owned
ranges; one OTA selection sector; and, for `stock`, a run of the verified
backup at its own address. The tool never calls espflash's eFuse writer, and
a test in `tools/device` fails if any source names it.

Stock lives in the backup, as [AGENTS.md](../../../AGENTS.md) requires. The
backup is `.local/device/flash.bin` with its `manifest.json`.

- A/B: slot A is `0x20000` (stock's ota_0), slot B `0x760000`. Slot B ends with
  the 1 MiB ride journal and the settings, so images in both slots are capped
  below them; `device.toml`'s `[owned]` ranges set the cap. `flash` writes the
  slot that is not selected; after a full restore that is slot B, and the next
  flash replaces stock in slot A.
- After the watchdog reset, `flash` and `rollback` wait up to 25 s for the
  console to answer `INFO`, whose `slot=` field reports the booted slot, then
  until read-only `SETTINGS` stops answering `BUSY starting`. A device in
  charging standby is woken once with `POWER WAKE`. Silence or a different
  slot reselects the previous slot and fails with the reason. A reset
  failure after the selection was written (for example ROM download mode) also
  reselects the previous slot from freshly read metadata.
- A check that fails in download mode before anything is selected (another
  device, a changed bootloader or partition table, an invalid image in the
  other slot) resets the device into the slot it was running, so a refused
  task leaves the firmware up.
- `stock` checks every backup hash and the device identity before writing,
  writes only differing sectors (boot metadata last, identical bootloader
  sectors never), reads the whole flash back, and resets. It reads 16 MiB
  twice, so allow about five minutes. Cycling rides and settings are lost. The
  reservations then hold the backup's bytes. The next cycling firmware refuses
  them as foreign, never overwrites them, and offers FORMAT on its screen at
  boot. `cargo dev format` reports each store and `cargo dev format --confirm`
  wipes them all; there is no other way to bring old rides or settings back
  into use ([volumes](../../../docs/mmc-volumes.md#format)).
- `stock` restores the internal flash only. The eMMC holds cycling's volumes
  from sector 0 and no stock data. Stock booted on it finds no FAT32, and
  static analysis says it then formats the whole card, rides, traces and
  terrain pack included (never run on hardware). `stock-select` boots stock
  too, so the same applies.
- Never use generic flashing tools or write the backup by hand. The recovered
  layout assumes secure boot and flash encryption are disabled.
- The first backup needs an explicit `--port` or `CYCLING_PORT`, because port
  discovery relies on its manifest. `backup` refuses when slot A holds cycling:
  on a new host, copy the existing verified backup instead. Keep a separate copy of the backup. Never
  overwrite an existing baseline backup.
- The tool resets with the watchdog, because an RTS hard reset leaves this
  device in ROM download mode even with stock selected.
- Stock can remove the USB port during startup. After reset the tool captures
  briefly with DTR/RTS released, reports unavailable USB and rejects captured ROM
  download mode. Observe physical startup, and record it separately from
  successful attachment.
- If an operation is interrupted, download mode can stay active: inspect the
  private logs and reconnect. ROM download mode stays reachable, so rerun the
  interrupted task, `cargo dev rollback`, or `cargo dev stock` for a full restore.
- Stop `cargo dev monitor` before opening a no-reset reader.

## Device access

- Assign one device owner, including across agents. Terminal, collectors,
  exports, tests and flash share the exclusive `.local/usb.lock`; never run
  simultaneous readers. A task that finds the lock held prints the holder's
  pid and command and waits up to 180 s for it (`CYCLING_LOCK_WAIT=<seconds>`,
  0 fails at once).
- Port selection: `--port`, then `CYCLING_PORT`, then the single connected C606
  matching the backup manifest. `cargo dev device-port` prints that path without
  opening it. Missing or ambiguous devices fail. Resolve again after flashing,
  reconnecting or renumbering.
- If permissions require sudo, recheck `sudo -n true`; do not assume an old
  authorization window or change security configuration. Reconnection may
  remove a temporary device ACL.
- Use `cargo dev` for the task list and device `HELP` for current commands and arguments.
- Ordinary terminal and collector opens do not reset, change DTR/RTS or flush input.
- One pending request is correlated with its reply and sent once. Reconnect never
  replays commands, and a reply from an earlier boot never completes a new request.
- Every task ends by itself, so it needs no `timeout` around it and no
  `sleep` after it; needing one means the tool has a defect to fix. `cargo dev terminal CMD` exits when the reply arrives, and fails
  after 8 s (`--timeout SECONDS`) saying what it waited for. `RESTART`,
  `TEST 11`, `TEST 12` and `TEST 43` return once the new boot admits work.
- `TEST n` diagnostics (`devices/c606/src/commands.rs`):
  - `0`-`4`: set the Wi-Fi probe fault; 1 fails DNS, 2 fails the request, 0 clears.
  - `10`: logs 64 warnings at once, to saturate the log path.
  - `11`: panic reboot after syncing the trace; `12` skips the sync.
  - `20`: stalls the app executor for 6 s.
  - `31`: tile compose bench; `32`: script bench with the app stack depth.
  - `40`-`43`: radio-core probe: idle, stress, stress with a 1 ms park every
    50 loops, or a second of stress then a panic; each prints the probe report.
  - `44`: parks the app core for 1 ms once and prints the probe report.
  - `45`: the radio core masks interrupts and spins; `50` does it while holding
    the app core parked. Both hang the chip until the 15 s run watchdog resets it.
  - `46`: the app pass spins 2 s after the reply; `47` spins with interrupts
    masked. The radio core's watch panics after 10 s without an app pass.
- `ACCEPTED` means queued; poll completion where the command requires it. A
  timeout after a mutation is uncertain completion, not permission to retry.
- `cargo dev screenshot out.png [--scale 2] [--press BUTTON ...]` saves the
  next frame submitted to the panel. It is PR proof of rendered
  pixels, not of panel output. A `BUSY power transition` reply after flashing
  means charging standby; `POWER` shows it and `POWER WAKE` leaves it.
- After boot or `RESTART`, `INFO` answers at once but other work is refused
  with `BUSY starting companion=<phase>` until the companion startup check
  ends (3 s, longer after transport faults). It ran nothing, so ask again;
  the device tasks above already wait for it, as do the harness runner,
  screenshot and cleanup.
- `cargo dev latency --press BUTTON` times synthetic presses to the end of the
  next frame submission and reports idle frame rate and time.
  It does not observe the panel or physical switches.
- The MMC is one tree: `cargo dev files [ls|get|put|rm] [PATH]`
  ([volumes](../../../docs/mmc-volumes.md#host-tools)). `rides/` is the ride
  log, `terrain` the terrain pack, `traces/` STORE, and other names FILES.
  It runs the binary transfer session, which pauses VANA and ends after 30 s
  without a request. Each request has a 15 s reply deadline. `get rides/`
  exports the log, and `rm rides/ --export DIR` clears it
  ([ride recording](../../../docs/ride-recording.md)) only after the device
  proved, on the same console, that it holds exactly that export.
  `cargo dev workout-load FILE` puts today's workout and has VANA read it.
  It replaces the workout that was there, so pull that one first
  (`cargo dev files get workouts/today.vw`) when it matters.
- `cargo dev devices --check` compares the unit's `FITTED` reply with its
  manifest.
- The interactive terminal reads only while awaiting replies. Use
  `cargo dev logs --seconds N` for continuous collection; `--until REGEX` ends
  it at the first matching line (exit 1 if none matched), and `--command CMD`
  sends a command once. Keep raw bytes and decoded records under `.local/`.

## Firmware build

`cargo dev build` makes the dev image and `cargo dev build --release` the one
riders flash ([dev and release firmware](../../../docs/dev-setup.md#dev-and-release-firmware)).
Before a ride, leave a release image on the device: `cargo dev flash --release`.
VANA and the diagnostic
harness are always compiled into it. The `[build].variants` of
[device.toml](../../../devices/c606/device.toml) add other images through
`cargo dev build --variant NAME`: `scripted-gnss` (positioning reads scripted
NMEA sentences in place of the GPS receiver).

- Record firmware revision, device timestamps, collection state and traffic
  with results.
- After testing, flash back the ordinary firmware if a variant is on the
  device, so its terminal and logs are available, and stop readers and owned
  BLE fixtures.

## Test rules

- Settings mutation tests snapshot and restore original preferences. Report a failed restoration for inspection; do
  not retry an ambiguous save blindly.
- Preserve existing rides. Never run mutation tests against a ride that must stay
  active. Reclaim only explicitly identified disposable data, after the export
  verification in [ride recording](../../../docs/ride-recording.md).
- A transport starvation test requires VANA idle on Home with no ride
  recording, and refuses otherwise. It sends a six-second executor stall once;
  allow more than six seconds for acknowledgment. The reply timestamp precedes the
  stall, so judge recovery from later POSITION/INPUT timestamps. Loss is expected
  only when the test establishes it and then observes resumed parser/companion progress.
- GNSS: check transport, parser progress, freshness and recovery. Valid sentences
  without a fix indoors are not a regression by themselves.
- BLE: `cargo dev ble-security pair` bonds the host by Numeric Comparison
  while the device's pairing window is open (while it holds no bond and
  is not recording; Forget on the Phone page clears the bond); a bonded device advertises whenever it is
  on and not recording, and `cargo dev ble-http GET /api/status` opens the
  encrypted sync channel from a Linux host and prints each response; it
  drops the link afterwards, which ends the session until the device opens
  it again. `cargo dev ble-security refused|served|notified` checks the link's
  protection. One Linux adapter reuses
  one link per peer, so it cannot be the phone while it is also a sensor
  fixture for the device. A reported MTU is observed, not forced; keep the
  separate MTU-23 regression. Both run on the machine whose adapter reaches
  the device (the device host while `CYCLING_DEVICE_HOST` is set), hold the
  device lock, and print one JSON line per step.

## What this does not prove

- Reset completion does not prove boot. A silent or missing port proves neither
  boot failure nor success.
- Logs are bounded and may drop; check sequence gaps and loss counters. ROM and
  panic text may be unstructured. Boot metadata does not prove receipt of earlier
  events, and records lost before attachment cannot be recovered.
- Instrumentation has overhead. Enqueue time excludes facade message formatting;
  USB pump time includes reply traffic. Samples are not worst-case latency, and an
  idle harness is not measured free CPU or power.
- The transport recovery test does not prove every physical overflow path.
- Serial replies and completed LCD transfers prove neither panel output, switch
  behavior nor touch accuracy.
- Battery reports do not establish calibrated capacity or charging behavior.
- Sampled heap minima are not peak memory; reserved stack sizes are not measured
  stack use; event timing is not a power measurement.
- User-reported outdoor success and historical measurements are separate from
  new evidence.

## Reporting

State what was observed and leave unobserved requirements unresolved. Keep raw
coordinates, readings, identifiers, credentials and captures private; publish
sanitized findings with commit-specific provenance in GitHub issues and PRs.
For hardware identity and protocol facts, read the relevant
[C606 research](../../../devices/c606/research) and preserve fitted-part uncertainty.

## Serial console protocol (empirical findings)

When `cargo dev` cannot build (macOS `libdbus-sys` block), the device console
is reachable directly over the serial port. Confirmed on this machine:

- **Device path:** `/dev/cu.usbmodem21301` (Espressif USB JTAG/serial debug unit,
  vendor 0x303a, serial `30:30:F9:52:10:B4`), 115200 baud, 8N1
- **Protocol:** Send a resync of 257 `#` bytes + `\n`, then `CMD {id} {command}\n`.
  Replies are JSON: `{"type":"reply","id":N,"status":"OK|INVALID","data":"..."}`.
- **Commands verified:** `STATUS`, `INFO`, `FITTED`, `PRESSURE`
  - `INFO`: `board=c606 slot=A commit=359754ba dev=0 logging=INFO recording=false protocol=1 max_line=256 log_slots=8 log_bytes=384`
  - `FITTED`: `device=c606 width=240 height=320 touch=ready buttons=0:back,1:move,2:act shutdown=supported barometer=fitted light=fitted ...`
  - `PRESSURE`: `reports=7738 invalid=0 losses=0 state=unavailable`
- **Barometer / grade finding:** `barometer=fitted` (hardware present) but
  `pressure state=unavailable` (readings stale). 7,738 valid pressure reports
  have been received (`invalid=0, losses=0`), but the most recent is outside the
  freshness window. Gradient/climb computation requires fresh pressure
  (`apps/vana/src/app/readings.rs` requires `Observation::Fresh`), so grade reads
  `--%` and climb reads `0 m` even though GPS works. This is a
  companion-reporting-interval or device-side sensor-timeout issue, not missing
  hardware.
- **GPS:** Confirmed working (`gps_valid` in the 11,000s range).
- **Device health:** `crash=none`, `reset=power`, `heap_min_sampled=56356`,
  `stack_untouched=10312`, `app_stack_untouched=18480`.

## Firmware build on non-macOS hosts

`cargo dev build` for the C606 target requires a little-endian xtensa
cross-compiler. The `xtensa-esp-elf-gcc` from Espressif's crosstool-NG produces
big-endian output; ESP32-S3 is little-endian. All ESP-IDF prebuilt libs are
little-endian. Linking fails with "cross-endian linking" errors. A little-endian
xtensa cross-compiler (or fixed flake.lock hashes for the nix dev shell) is
needed before `cargo dev flash` can work on this host.
