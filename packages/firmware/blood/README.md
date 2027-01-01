# Work on VANA in Blood

The [C606 experiment](https://github.com/patrikduksin/cycling/issues/619)
runs the same VANA application in a headless simulator and on the board.
Rust remains the release firmware.

## Replay a ride

Start at the repository root on Linux. Use a separate worktree for each
edit and a fresh output directory for each run. Each simulator process
owns its clock, display, radios and storage.

```sh
nix develop .#blood
cd packages/firmware/blood
out=$(mktemp -d)
blood pkg fetch
blood build sim.main -o "$out/sim"
"$out/sim" --help
"$out/sim" scenarios/ride-boot.trace --ride --card @demo \
  --frames "$out/boot" --save-card "$out/card.img" --fit "$out/latest.fit" \
  > "$out/boot.jsonl"
```

Open [ride-boot.trace](scenarios/ride-boot.trace) beside the JSON lines.
The demo card starts with two rides. The first `BOOT` closes ride 3.
Check `medium` for `emmc` and `startup.recovered` for `3`, then `null`
after the next boot. The last row shows `phase` as `done` and four rides.
The FIT contains ride 4.

Each `SHOW` or `PROFILE` emits one row. If the last command emits no row,
the simulator adds a final one. Compare `labels` and `rgb565_crc32` with the numbered PNGs in
`$out/boot`, starting at `1.png`. Give `--frames` a new directory each time.
Use `--png "$out/done.png"` for just the final frame.

`./check --reference` runs every scenario with and without frames, compares
the JSON and verifies each PNG against its RGB565 checksum. Add new scenarios
under [scenarios](scenarios). If one needs startup flags, add them to
[`flags`](../../dev/simulator/tests/blood/frames.rs).

Keep this shell for the host examples. Rebuild the simulator after edits.
Put the trace first, or use `-` for stdin.

```sh
printf '0 ACT\n100 WHEEL 8540\n1000 SHOW\n4000 SHOW\n' | "$out/sim" -
"$out/sim" scenarios/ride.trace --frames "$out/ride" \
  --save "$out/ride.bin" --fit "$out/ride.fit"
```

## Compare a C606 recording

The [Rust trace tool](../../dev/simulator/src/trace/blood.rs) can pipe a
binary C606 trace to the same host build. Run this from the Blood directory
after building `$out/sim`. The first run records a synthetic ride, the
second checks it, and the third checks a public Rust recording.

```sh
"$out/sim" scenarios/ride.trace --ride --write-trace "$out/ride.trace" > "$out/ride.jsonl"
(
  cd ../../..
  BLOOD_SIM="$out/sim" nix develop -c cargo dev trace blood "$out/ride.trace" --json
  BLOOD_SIM="$out/sim" nix develop -c cargo dev trace blood \
    packages/dev/simulator/tests/traces/laps-and-a-menu.trace --json
)
```

The adapter keeps input order, receipt times and the original application
ticks. It compares each recorded ride state and the displayed time, speed,
three-second power, heart rate, cadence, distance and grade. Blood uses the
ride page’s formatters. `differences` gives counts and the first mismatch per field.
Missing input, lost blocks, no comparable fields or a mismatch fail the
command. The two public [recordings](../../dev/simulator/tests/traces) run
in `check --reference`.

The [ride firmware](DEVICE.md#inspect-a-recording) records from boot. On the host,
use a new output path and a single boot for `--write-trace`. To start a
fresh capture after boot, add a timed `TRACE START` at Home. The binary
format is v10. The simulator rejects captures over 64 MiB. On a raw card
image with STORE, add `--ride --card input.img --save-card copy.img --store-trace`
to publish the same bytes in the copy. Add `--rotate-traces` to allow a
full directory to replace its oldest canonical trace.

Inspect `coverage` before drawing conclusions. The simulator starts with a
fresh profile and RAM journal. It accepts a [short list of bench inputs](../../dev/simulator/src/trace/blood/telemetry.rs)
and skips other console commands, settings, BLE and media operations.
Older observations keep their original age.
Receipts ahead of the pass clock are capped at that pass and counted.
Only the selected readings and transitions are compared. Keep private
traces and reports under the repository’s ignored `.local/` directory.

## Choose a recording mode

- **Bench** is the default. Start in RAM or mount raw RIDE slots with
  `--load "$out/ride.bin"`. With a card, issue `CARD RECORD` before `ACT`.
  [card.trace](scenarios/card.trace) uses `--card @demo` and calls
  `CARD RECOVER` after a power cut.
- **Ride** uses `--ride`. Each boot checks persistent storage and recovers
  interrupted rides automatically. Try eMMC with `--card @empty` or
  `--card @demo`. Add `--internal @blank` for a 1 MiB NOR fallback.
  Without usable persistent storage the ride stays in RAM and `BOOT`
  loses it. Inspect `startup`, `internal`, `medium` and `fault`.
  Manual card commands, `--load` and `--phone` require bench mode.

Keep personal files in ignored `.local/` at the repository root. Work on
copies. Give every output a new path, especially when replaying private
settings, ride exports or card images. Keep traces and frames private too.

```sh
"$out/sim" /dev/null --ride --card "$out/card.img" --png "$out/reopened.png"
"$out/sim" scenarios/ride-boot.trace --ride --internal @blank \
  --save-internal "$out/nor.bin" --save "$out/used.bin"
"$out/sim" scenarios/settings.trace --save-settings "$out/settings.bin"
"$out/sim" /dev/null --ride --internal "$out/nor.bin" --settings "$out/settings.bin"
```

| Input | What to keep |
| --- | --- |
| `--card FILE` up to 128 MiB | `--save-card FILE` writes the whole simulated card. |
| `--internal FILE` or `@blank` | `--ride` records to internal flash when needed. `--save-internal FILE` writes a 1 MiB image. `--phone` reads a closed image. |
| `--load FILE` with up to 32,768 raw slots, exclusive with `--card` | `--save FILE` writes used RIDE slots. `--fit FILE` exports a finished ride with intact samples and UTC. |
| `--settings FILE` for 8 KiB of configuration flash | `SETTINGS SAVE` commits edits. `--save-settings FILE` exports the flash image. |
| `--intent FILE` for the 8 KiB Rust wipe journal | `--save-intent FILE` exports the two sectors. Replay a power cut by passing all saved images to a new `--ride` run. |

With `--ride`, `SHOW` reports `format.health`, `format.state` and the selected
scope. `FORMAT FOREIGN` clears incompatible stores and `FORMAT CONFIRM`
clears all writable stores. Interrupt either with `BOOT` or end the script
before the wipe finishes. [Format tests](tools/format.test.js) cover both
cases and verify that normal recovery waits for the recorded wipe.

## Pick a scenario

Use [scenarios](scenarios) as trace templates. Pass the flags in the
last column after the trace path.

| Exercise | Trace | Flags |
| --- | --- | --- |
| Settings sheet and saved edits | [controls](scenarios/controls.trace) | `--ride --card @demo` |
| Zones, three-second power and sensor expiry | [stats](scenarios/stats.trace) | `--ride --card @empty` |
| GNSS pause and automatic reopen during Wi-Fi work | [gnss](scenarios/gnss.trace) | none |
| Saved workout with time and distance steps | [today](scenarios/today.trace) | `--ride --card @training` |
| ANT+ selection, reconnect and forget | [pairing](scenarios/pairing.trace) | `--ride` |
| Turn arrows, missed junctions, return and GPS expiry | [map-course](scenarios/map-course.trace) | `--ride` |
| Approaching traffic and link faults | [radar](scenarios/radar.trace) | `--ride` |
| Phone approval and disconnect | [phone](scenarios/phone.trace) | `--ride --card @demo` |
| Resume a saved phone across boot, ride, save and shutdown | [reconnect](scenarios/reconnect.trace) | `--ride --card @demo` |
| Power meter zero and companion packets | [zero](scenarios/zero.trace), [companion](scenarios/companion.trace) | Bench |
| BLE heart rate and speed/cadence reconnect | [sensor](scenarios/sensor.trace) | Bench |
| Wi-Fi association and network clock replies | [wifi](scenarios/wifi.trace), [time](scenarios/time.trace) | Bench |
| ANT+ power through Wi-Fi and BLE outages | [coexistence](scenarios/coexistence.trace) | Bench |
| Button wake during USB charging | [standby](scenarios/standby.trace) | `--ride` |
| Sound | [sounds](scenarios/sounds.trace) | Bench |
| Idle warning and shutdown on battery power | [auto-standby](scenarios/auto-standby.trace) | `--ride` |
| Lap distance and return to the start | [laps](scenarios/laps.trace), [loop](scenarios/loop.trace) | Bench |
| Climb detection, alerts and route cues | [climb](scenarios/climb.trace), [alerts](scenarios/alerts.trace), [guidance](scenarios/guidance.trace) | Bench |

For streets and climb predictions, use the [Farellones fixture](../terrain/tests/data/README.md).
`--terrain` adds a regional pack to a demo card and takes the place of
`--card`. Inspect `map` and `terrain` alongside the frames.

```sh
pack=../terrain/tests/data/farellones.terrain
"$out/sim" scenarios/map.trace --ride --terrain "$pack" --frames "$out/map"
"$out/sim" scenarios/terrain.trace --ride --terrain "$pack" --save-card "$out/hills.img"
```

Supply a VCRS v2 route with 2 to 2,048 points via `--course FILE` or a VW v2
plan via `--workout FILE`. At Home, `COURSE LOAD` and `WORKOUT LOAD` read
`course.dat` and `workouts/today.vw` from the card's FILES volume.
With a saved workout, MOVE cycles through Today, Just Ride and Sensors.
ACT opens the focused item. Taps select the card or sensor widget directly.
Replay `scenarios/today.trace --ride --card @training` to exercise the plan.

## Control time, inputs and failures

Write elapsed milliseconds and an [event](vana/app/script.blood) per line.
Advance by 0 to 86,400,000 ms per line. Ties run in trace order.
The simulator ticks every 10 ms between events. `SHOW` reports the latest
scheduled state at `at_ms` without adding a sample. Use `TICK` at the last
running instant before a power cut. `BOOT` skips the intervening downtime.

- Set Unix milliseconds with `UTC 1700000000000`. Use `ZONE CHILE` or
  `ZONE UTC+2` for local display. Recorded times stay in UTC.
- Set rider inputs with `PROFILE WEIGHT 70`, `PROFILE AGE 35` and
  `PROFILE SEX F`. Request `PROFILE` explicitly before `SHOW` to inspect
  them. Ordinary rows give `metrics`, `kcal`, `watts_per_kg_tenths` and
  `avg_watts_per_kg_tenths` where readings support them.
- Send a live receiver chunk as `GPS UART <hex>`. Include sentence
  terminators. `FAIL GNSS` makes the next stream command uncertain.
  Console `NMEA` injection cannot establish live reception.
- Use `ACT`, `MOVE` and `BACK` for button roles. Replay [raw switches](scenarios/switches.trace)
  for debounce and holds. Use [touch](scenarios/touch.trace) for contact loss.
  The [MOVE hold tests](tools/move.test.js) show how to generate a 1.5 s
  hold. `OPTION DISPLAY SAVER` slows routine ride redraws to once a second.
  Inspect `frames` at fixed times or restore `OPTION DISPLAY NORMAL`.
- Set FTP and threshold heart rate with `PROFILE 200 164`. Set wheel
  circumference in millimetres with `WHEEL_MM 2105`. `WHEEL 8540` supplies
  speed in mm/s. `NMEA` takes a full sentence with its checksum.
- Feed companion UART chunks with `RX <hex>`. `RX LOSS` resets framing and
  drops ANT+ channels. Bench mode with empty settings and no `--settings`
  supplies five synthetic ANT+ peers. Ride mode reconnects saved sensors.
  Use `BLE SCAN` and `BLE CANCEL` for passive discovery, `PEER` for a BLE
  sensor, `AIR PHONE` for the phone and `AIR TIME` for a network clock reply.
- Arm `FAIL BODY`, `FAIL COMMIT` or `FAIL ACK` before a RAM write as in
  [recovery](scenarios/recovery.trace). Use `FAIL INTERNAL COMMIT` for NOR
  or `FAIL SETTINGS COMMIT` for [configuration flash](scenarios/settings.trace).
  An ACK failure loses the reply after the write. Trigger the fault before
  `BOOT` or the end of the trace. Reboot before arming another ride fault or another settings fault.

## Check phone sync

[phone.js](tools/phone.js) adds `--phone` and lists activities. Give it a
trace file. After replay, stdin and stdout carry the [framed HTTP session](../../companion/data/src/link.rs)
over an assumed paired link. Use [phone.trace](scenarios/phone.trace)
to exercise the pairing UI. Tap **Phone** at (85, 166) on the sheet.
The six digits stay on screen after **Match** while `phone_link.state`
is `Proving`. In the simulator, `AIR PHONE OPEN` supplies the proof. A
successful save shows `Paired` for three seconds while sync continues.
After `AIR PHONE OPEN`, `AIR PHONE RX <hex>`
delivers one packet of up to 256 bytes. See [pairing.test.js](tools/pairing.test.js)
for split uploads and link loss.

The [reconnection scenario](scenarios/reconnect.trace) stores a synthetic
phone in the simulated settings journal. After `BOOT`, `AIR PHONE RESUME`
models proof of that saved identity. `phone` describes the visible menu.
`phone_link` describes the active session even when the menu is closed.
Its revision stays stable on reconnect and changes when a ride is added.
Use `AIR PHONE DROP` to test interruption. Keep raw settings images private.

To exercise the browser, open a session with `PHONE START` or, after the
station has an address, `PHONE START HOME`. Send an authenticated request
with `AIR HTTP GET /api/activities`. Insert `GUEST` after `HTTP` to omit the
session header. Use `SHOW` to inspect `browser`, `http_status` and any
`lose_rides` prompt, then `PHONE STOP`. The [browser tests](tools/browser.test.js)
drive the device parser and connection lifecycle in memory. Each process owns
its radio and TCP peer. No host port or credentials are needed.

```sh
bun tools/phone.js "$out/sim" scenarios/ride.trace
bun tools/phone.js "$out/sim" scenarios/recent.trace --card @demo \
  --save "$out/slots.bin" --activity recent
bun tools/phone.js "$out/sim" --load "$out/slots.bin" --internal "$out/nor.bin" --activity recent
"$out/sim" /dev/null --load "$out/slots.bin" --activity b7-3 --fit "$out/third.fit"
BLOOD_SIM="$out/sim" bun test tools/simulator.test.js -t phone
BLOOD_SIM="$out/sim" bun test tools/plans.test.js
```

To test plan changes, start `"$out/sim" --card @training --phone --save-card "$out/after.img"`
or pass the same arguments without `--phone` to `withPhone` in
[plans.test.js](tools/plans.test.js). Use GET or DELETE on `/api/course` and
`/api/workouts`. PUT and POST accept GPX (up to 4 MiB) for a course and binary
VW v2 (up to 475 bytes) for a workout. The simulator reads the GPX as fragments arrive.
Only a complete request can replace a file. Replay `--ride --card "$out/after.img"`
to check the next boot. `--save-card` writes a private copy even when the last
request ends early. The source image stays unchanged.

The paired phone can also read `GET /api/wifi`, start a scan with
`POST /api/wifi/scan`, join with `PUT /api/wifi` or forget with DELETE.
Each accepted change returns a sequence number. Poll GET until that
operation settles. In `--phone`, the simulated network **Workshop** accepts
the test password `correct horse`. Use `--save-settings` and `--settings` to
test a reboot. Trace tests control association, DHCP and loss separately
with `AIR` events. [pairing.test.js](tools/pairing.test.js) covers live
provisioning and interrupted flash writes. This flow never contacts a real
network. Keep the settings image private.

The default offer is the latest ride. `--activity recent` offers up to
32 closed card rides, newest first, from `--card` or unchanged `--load`
slots. The example lists `b11-4`, `b7-3`, `b3-2` and `b0-1`. Only the first
two have UTC. For one download or FIT export, use the exact
`b<start_slot>-<ride_id>`. Stale IDs fail. The phone tests also check
corrupt downloads, retries and acknowledgement of volatile rides.

With `--internal`, the phone sees up to 32 completed rides per medium, merged
by start time. A card ride wins a tie. Rides with no time come last.
IDs start with `i` for internal flash and `b` for the card. Both are durable.
Only a RAM ride needs a receipt. The host refuses an open internal journal.
Use `--ride` on a copy to test recovery first.

## Check an edit

Start with [App.pass](vana/app/app.blood) for input and recording or
[App.render](vana/app/display.blood) for drawing. Keep policy in [vana](vana)
and bind services in [sim](sim) or [c606](c606/board.blood).

```sh
blood test vana.ride
blood test vana/phone/recent_tests.blood -k 'card lookup'
BLOOD_SIM="$out/sim" bun test tools/map.test.js
./check --reference
```

[Blood verify](https://github.com/anomalyco/blood/tree/v0.0.28/pkg/verify)
runs inside `blood test`. Model production transitions and check the verdict
and graph size. Include a broken case that yields a counterexample.
See [ride control safety and progress](vana/ride/control_tests.blood),
[recovery across boots](vana/card/startup_tests.blood),
[the 32-ride lookup bound](vana/phone/recent_tests.blood) and
[crash-safe map replacement](vana/card/terrain_writer_model_tests.blood).
Use `blood map --sig` and `blood guide` to check the pinned APIs.

From the repository root, `packages/firmware/blood/check` enters the Nix
shell as needed. It fetches locked packages, checks and lints Blood, runs
the tests, builds a private simulator and runs the Bun suites.
On a shared Linux host, limit the run to available CPUs, for example
`taskset -c 0-3 env CARGO_BUILD_JOBS=4 packages/firmware/blood/check --reference`
when CPUs 0 through 3 are available.

| Add to `check` | Coverage |
| --- | --- |
| `--reference` | Compare samples, FIT, laps, climbs, terrain, settings, ANT+ cadence and kept files. The [Rust volume client](../../dev/src/device/volumes/blood.rs) drives FILES and resumes an interrupted map upload over binary stdio. |
| `--companion` | Run the Rust phone client against simulated RAM, NOR and card journals, including recent rides. Fetches the pinned Exact SDK. |
| `--export=DIR` | Compare simulated recent rides against a private export with `ride-slots.bin`, `fit.json` and the reference FIT files. |
| `--internal-export=DIR` | Add an internal USB export to `--export` or a [live recent-ride check](DEVICE.md#check-a-companion-sync-on-the-bench). Validates both manifests and compares the merged list with the Rust encoder. |
| `--rider-file=PATH` | With both exports, use the three stored rider bytes for heart-rate calorie estimates. Omit for a blank profile. |
| `--stress` | Run `blood test --release --guard`, ASan, UBSan, C adapter tests and [1,000 generated rides](tools/verify-rides.py) against Rust. |
| `--firmware` | Build all three variants in dev and release and check Xtensa stack frames for each. |

## Build without a board

In a new shell at the repository root, choose the firmware role.
The default bench build starts in RAM. Both ride builds enable persistent
recording and ANT+ reconnect. `--ride` switches between authenticated
phone sync and a public BLE sensor. The pinned SDK uses a host-wide
security level, so the two roles cannot run at once. `--ride --sensors`
builds the sensor host alone for comparison. Only the firmware builder
accepts `--sensors`.

```sh
nix develop .#blood-s3
cd packages/firmware/blood
out=$(mktemp -d)
./build --out "$out/bench"
./build --release --ride --out "$out/ride"
./build --release --ride --sensors --out "$out/sensors"
```

Each `--out` directory must be new. It keeps the checked image, ELF and
linker map together across parallel builds. Use `./tools/bench` in the same
shell to compare incremental builds with full rebuilds. From the repository
root, check one ELF with
`nix develop -c cargo dev stack-frames --blood "$out/ride/c606-firmware.elf"`.
See [DEVICE.md](DEVICE.md)
for board tools and the [C606 procedure](../../../.agents/skills/c606/SKILL.md)
before any hardware work.
