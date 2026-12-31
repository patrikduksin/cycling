# Work on VANA in Blood

This is the [C606 experiment](https://github.com/patrikduksin/cycling/issues/619).
Rust remains the release firmware. Start at the repository root on Linux
with Nix available.

```sh
packages/firmware/blood/check --reference
```

The check fetches the locked packages, runs Blood tests and model checks,
then exercises the simulator and the existing phone page's FIT reader.
`--reference` compares the recorded samples and complete FIT bytes from
the same ride in Rust and Blood. It also checks ANT+ cadence across
counter wraps and reads a card made by Rust's course and workout writers.
Add `--companion` to run a sync pass with the iPhone app's
Rust code against both RAM and card journals. This fetches the pinned
Exact SDK on first use. Add `--firmware` to build both C606 profiles
and check Xtensa stack frames. Omit all flags for a Blood-only edit.
These checks run locally and require no board, radio, or cloud account.

`cargo ci` runs `--reference` for changes to Blood, its Rust comparisons
or the phone page and for full test runs. A plain `cargo t` runs the Rust
trace alone and marks the three comparisons ignored.

Add `--stress` for a guarded release run, ASan and UBSan, and 47 cases
that drive the C phone adapter with [mock SDK callbacks](tools/phone-test).
It also runs [1,000 generated rides](tools/verify-rides.py), decodes the
journals and FIT sessions independently and compares every FIT byte with
Rust's exporter. Failures print the seed and the trace for replay.

## Replay an edit

Enter the host shell. Give each parallel run its own output directory.

```sh
nix develop .#blood
cd packages/firmware/blood
blood test vana.ride
out=$(mktemp -d)
blood build sim.main -o "$out/sim"
"$out/sim" scenarios/ride.trace --frames "$out/ride" --save "$out/ride.bin" --fit "$out/ride.fit"
printf '0 ACT\n100 WHEEL 8540\n1000 SHOW\n4000 SHOW\n' | "$out/sim" -
```

Each process owns its clock, display, and storage. It reads a trace file
or standard input. Each `SHOW` and the final event produce a JSON line
with ride state, sensor values, text positions, and an RGB565 checksum.
`--frames` creates a fresh directory with one PNG per JSON line, starting
at `1.png`. Two snapshots at the same time keep separate files. Use
`--png "$out/done.png"` for only the final frame. Rebuild after an edit.

Use elapsed milliseconds and an [event](vana/app/script.blood) on each line.
The simulator advances in 10 ms steps between events. `SHOW` reports the
latest scheduled state and its time in `at_ms`. Observing a ride does not
change its samples. Events with the same timestamp run in trace order.
Use `TICK` for the last running instant before a power cut. `BOOT` skips
the intervening downtime.

| What to check | Starting point |
| --- | --- |
| Ride controls and samples | [Rust comparison](scenarios/reference.trace) and [recorder](vana/record/writer.blood) |
| A torn body, commit, or lost reply | [Recovery](scenarios/recovery.trace) with `FAIL BODY`, `FAIL COMMIT`, or `FAIL ACK` |
| An interrupted eMMC ride | [Card](scenarios/card.trace) with `--card @demo --save-card "$out/card.img"` |
| Touch, interrupted contacts and wake | [Touch](scenarios/touch.trace) with `DOWN`, `TOUCH LOSS` and `UP` |
| Local time, midnight and zone changes | [Home clock](scenarios/clock.trace) |
| Physical buttons, holds and debounce | [Companion switches](scenarios/switches.trace) |
| Charging, low battery and discharge estimates | [Battery](scenarios/battery.trace) |
| GPS, course cues, and workouts | [Course](scenarios/course.trace) and [workout](scenarios/workout.trace) |
| Turns, off-course warnings, stale fixes and rejoining on ride data pages | [Guidance](scenarios/guidance.trace) |
| Companion UART loss, ANT+ connection, and wheel rollover | [Synthetic packets](scenarios/companion.trace) |
| BLE heart rate and wheel counters | [Notifications at ATT MTU 23](scenarios/ble.trace) |
| Climbing, descending, and stale pressure | [Barometer and altitude](scenarios/altitude.trace) |

For parser tests, `RX <hex>` feeds one chunk to the companion link.
Split a packet across lines or use `RX LOSS` to interrupt it. Use
`NMEA <sentence>` for a GNSS line including its checksum. Simulate
buttons by role with `ACT`, `MOVE`, or `BACK`. Use raw switch packets to
exercise the hardware debounce and emergency hold. Ten seconds of continuous
held reports for Back have the same effect as `BOOT` in the simulator.

For ANT+ tests, replay the startup packets in [companion.trace](scenarios/companion.trace).
The simulator has one synthetic sensor per supported profile, each with
number `0x1234` and transmission type `5`. It accepts the same
`ANT CONNECT POWER` command as the board. Send the channel acknowledgement
with `RX` before sending readings. `RX LOSS` drops all channels.

To match a rider's settings, add `0 PROFILE 200 164` for FTP in watts
and lactate threshold heart rate in beats per minute. Use `0 WHEEL_MM 2105`
for wheel circumference in millimetres. `UTC` takes Unix milliseconds.
Use `ZONE CHILE` for VANA's summer time rules or `ZONE UTC+2` for a
fixed offset. Zones change the time shown on Home. Recorded times stay
in UTC. Overrides last until reboot.

Use `--load "$out/ride.bin"` to replay raw RIDE slots. Use
`--card "$out/card.img"` to reopen a small card image. Only `--save-card`
writes a card image. Use `--fit` on a finished ride with dated samples.
Export checks the latest ride's sequence and timing. It skips unfinished
NOR writes when all committed records still form a complete sequence.
Use `--course` for a VCRS v2 file with 2 to 2,048 points and `--workout`
for a VW v2 file. On a card image with a FILES volume, `COURSE LOAD` and
`WORKOUT LOAD` load `course.dat` and `workouts/today.vw` at Home. The map
preview uses up to 256 dots. Navigation uses the full route.

## Exercise a phone download

```sh
bun tools/phone.js "$out/sim" scenarios/ride.trace
BLOOD_SIM="$out/sim" bun test tools/simulator.test.js -t phone
```

The [client](tools/phone.js) starts the simulator with `--phone`. After
replay, stdin and stdout carry the [companion's framed HTTP](../../companion/data/src/link.rs).
This assumes an already paired link and opens no sockets. List the latest
finished ride, download its FIT or acknowledge a volatile ride. The
[phone test](tools/simulator.test.js) runs the existing page against that
session, corrupts a download, retries and checks the acknowledgement.

For a historical card ride, use its existing `b<start_slot>-<ride_id>`
identifier. This example offers the second ride after recording a third.

```sh
bun tools/phone.js "$out/sim" scenarios/card.trace --card @demo --activity b3-2
```

Use the same `--activity` with `--fit` on a card image or with
`--load /private/path/ride-slots.bin` on a raw card export. Stale IDs
fail. The [live companion check](DEVICE.md#check-a-companion-sync-on-the-bench)
requires an explicit USB reference file.

## Change the application

Start with [App.pass](vana/app/app.blood) for input and recording or
[App.render](vana/app/display.blood) for the display. Keep product policy in
`vana`. Bind services in [sim](sim) or [c606](c606/board.blood). Keep the C
adapter limited to ESP-IDF and board operations.

Use `blood test <namespace>` for focused checks or `blood test --release --guard`
for the optimized suite. [Blood verify](https://github.com/anomalyco/blood/tree/v0.0.28/pkg/verify)
runs inside these tests. Check the verdict and graph size on the production
transitions, as in [ride controls](vana/ride/control_tests.blood). Include a
broken case. The [storage model](vana/app/reserve_tests.blood) shows how
counting one unavailable slot can strand a ride.

Use the [Blood skill](https://github.com/anomalyco/blood/tree/dev/skills/blood)
for language guidance. Check APIs against the pinned compiler with
`blood map --sig` and `blood guide`.

## Build a C606 image

Start another shell at the repository root. The first build compiles ESP-IDF.

```sh
nix develop .#blood-s3
cd packages/firmware/blood
./build
./build --release
./tools/bench
```

Find the application image, ELF, and map in `.local/blood/dev` or
`.local/blood/release` at the repository root. The shell shares compiled
ESP-IDF objects between profiles and worktrees through local `ccache`.
The default cache is `cycling/blood-s3` under the XDG cache directory
and holds up to 512 MiB. The shell respects an existing `CCACHE_DIR`,
`CCACHE_CONFIGPATH` or `CCACHE_MAXSIZE`. Set `CCACHE_DISABLE=1` to
configure ESP-IDF with caching off. The benchmark uses
a temporary copy. It compares each warm archive and image with a full
rebuild using an empty Blood cache. It times five no-ops, five single-file
edits and five two-file edits. It also checks that reverting a linker flag
restores the original image. These commands run offline
once the toolchain and packages are cached. They never access a device.

To check an existing image, run the frame guard from the repository root.

```sh
nix develop -c cargo dev stack-frames --blood .local/blood/release/c606-firmware.elf
```

It checks each recognized Xtensa function against a size budget. Indirect
calls prevent a whole-task bound. Check minimum free stack on the C606 too.

Read the [device notes](DEVICE.md) and the [C606 procedure](../../../.agents/skills/c606/SKILL.md)
before a hardware run.
