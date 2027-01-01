# Native C606 device reference

Follow the [C606 procedure](../../../.agents/skills/c606/SKILL.md) and, for
`CYCLING_DEVICE_HOST`, the [remote procedure](../../../.agents/skills/remote-device/SKILL.md).
Serialize access. Use the [simulator](README.md) for parallel runs. Keep private
data in ignored `.local/`. Run examples from the root in the dev shell.

## Choose an image

**Both ride builds can write to the real journals at boot.**

| [Build](build) flags | `INFO` | Recording and Bluetooth |
| --- | --- | --- |
| Default | `ble=phone mode=bench` | Start in RAM. Select eMMC explicitly. USB approves phone sync. |
| `--ride` | `ble=dual mode=ride` | Recover and record on persistent media when available. Connect a public BLE sensor or sync with a phone. |
| `--ride --sensors` | `ble=sensors mode=ride` | Same recorder. Connect one public BLE heart rate or speed and cadence sensor. No phone sync. |

All builds support passive BLE discovery. Both ride builds preload courses
and workouts and reconnect saved ANT+ sensors. `--sensors` requires `--ride`.

```sh
packages/firmware/blood/check --reference --firmware
nix develop .#blood-s3 -c packages/firmware/blood/build --release --ride
cargo dev stack-frames --blood .local/blood/ride-release/c606-firmware.elf
```

[Check](check) builds and checks all six ELFs with `--firmware`. Add `--stress`
for guards, sanitizers and phone, sensor and flash adapter tests. Neither flag
needs a board. Under `.local/blood/`, look for `dev` or `release` prefixed with
`ride-` or `sensors-` for ride builds. Add `--out "$dir/run"` to the build for
a private copy of the checked image, ELF and map in a new directory.

The [Xtensa port](../../../nix/blood.nix) uses `--opt 1` in dev for literal reach.
The [manifest](../c606/device.toml) caps both slots at the first reservation in B.
The build checks the product, image digest and ELF digest. The generated
partition CSV only constrains the build.

Keep a Rust release in the other slot for `cargo dev rollback`. Use the procedure's
`cargo dev flash-image --image PATH` for the checked `c606-firmware.bin`.
It writes the inactive slot. Confirm slot, revision, mode and role with
`cargo dev terminal INFO`. Restore Rust with `cargo dev flash --release` after tests.

## Check boot and input

[app_main](c606/main/entry.c) checks the ABI and calls [vana_run](c606/main.blood)
once. Only the main task enters Blood. The [stack guard](../../dev/src/stack_frames.rs)
allows 10,400 bytes for `run_device` and 5,520 per other recognized frame.
Indirect calls prevent a whole-task bound. Check minimum free stack after
exercising the main task (CPU0, 45,056 bytes) and NimBLE (CPU1, 8,192 bytes).

Use `cargo dev terminal STATUS` for one command or `cargo dev terminal` for
a session. Close the session before running another device operation.

| [Command](c606/console.blood) | What to check |
| --- | --- |
| `FITTED`, `STATUS` | Manifest, panel, frames, main `stack_free_min`, heap and PSRAM in bytes, frame times in microseconds, USB and storage errors and last fault. |
| `TOUCH` | I²C bus, readiness, transport errors and invalid reports. The [driver](c606/touch.blood) opens the bus once and retries failed probes, reads or acknowledgements after one second. A failed read or acknowledgement cancels the gesture. |
| `COMPANION` | Ports, power, GNSS startup, retries and UART loss. |
| `BATTERY`, `SENSORS` | Level, millivolts, charging, discharge estimate, pressure, temperature, altitude, ambient light and freshness. |
| `ACTIVITY`, `VANA ACT`, `VANA MOVE`, `VANA BACK` | Wake or send a button press. The first press or contact after dimming only wakes the screen. |
| `VANA DOWN x y`, `VANA UP` | Send a tap or drag in display pixels. During a gesture, USB owns the contact for at most one second after each DOWN. A physical touch or bus fault cancels it. |
| `SOUND LIST`, `SOUND PLAY 10`, `SOUND STATUS`, `SOUND STOP` | Check the pattern, submission and elapsed time. Listen on the bike to verify sound. |
| `POWER`, `POWER STATUS` | Read the request sequence, operation, progress, failure, readiness and count of unsaved RAM rides. |
| `POWER SLEEP`, `POWER WAKE` | Request ten seconds of timer sleep at Home, or wake a bike in USB charging standby. The timer wakes on its own. |
| `POWER SHUTDOWN [AFTER 0..30000]` | Request power off immediately or after a delay in milliseconds. Use only if you can turn the bike on again. |
| `RESTART` | Reboot after the reply. Unsynced RAM rides block a normal restart. |

On a cold USB start the companion can report charging. The ride image
shows the charge and goes dark in 20 seconds. A touch, button press or
`POWER WAKE` requests one wake. The bridge waits for fresh power and
battery reports and a clean UART before sending. `ACTIVITY` alone leaves
charging standby untouched. A physical startup from the companion needs
no additional wake command. `COMPANION` reports `RunningDegraded` on a
warm boot with partial sensor traffic and allows ANT+ connections.

On the C606, VANA opens Home 400 ms after its first ready frame. Press
any button during the reveal to skip it. The press leaves Home untouched.
The simulator starts ready for input. Its [startup tests](sim/reveal_tests.blood)
exercise the reveal, including wake from charging and the format prompt.

At Home, BACK opens **Turn off** for eight seconds. Only the ACT button
can confirm. During the last 30 seconds of 15 quiet minutes at Home on
battery power, the ride image shows a countdown. Press a button to stay
on. An unconfirmed RAM ride blocks both paths. A failed preference save
keeps the device on and shows **Changes not saved**. A second confirmation
discards that same edit.

Only a healthy idle recorder can start a power transition. Return to Home
and finish active transfers, pairing, scans and GNSS control first. The
device drains accepted work, closes the radios and GNSS stream and stops
sound before sleeping or requesting power off. Check `ready=true` after
a timer wake. Use a fresh `cargo dev terminal 'POWER STATUS'` after
wake. The console can stop answering during sleep, and early attempts to
reopen it can also time out. Once USB returns, verify the same sequence,
`PowerState.Completed` and `ready=true`. Fresh motion,
pressure and GPS traffic must return.
A shutdown request that cannot be confirmed stays uncertain without
a second attempt. Holding physical Back for
ten seconds restarts even during a transfer. Release, a one-second gap
between held reports or UART loss breaks the hold.

Use `cargo dev devices --check` for the manifest. For submitted pixels, run
`cargo dev screenshot .local/frame.png --vana MOVE --settle-ms 500`.
Repeat `--vana` to send events in order. Check orientation and switches physically. Borrowed buffers
last one call. The adapter copies RGB565 bands to DMA memory and waits before
reuse. Blood freezes the submitted frame until the next capture request.

## Protect settings and rides

Check `CARD STATUS` and `FORMAT` first. A verified ride image finishes a
recorded erase before ordinary writes or ride recovery. It clears incompatible
intent metadata without erasing any store. On foreign data the
display names what would be lost. BACK declines, a fresh ACT confirms after
the question has been visible for 250 ms. Touch cannot confirm. A failed
erase leaves ordinary writers blocked.

Both slots can save settings. Ride builds can append to the 1 MiB internal
journal. [The flash adapter](c606/main/flash.c) verifies the partition layout
and checks that both the running image and B end before the journals.
If verification fails, the journals are read-only for this boot.

| Command | Effect |
| --- | --- |
| `SETTINGS`, `OPTION` | Source, capacity, `writable`, live values, edits and last save. |
| `BRIGHTNESS 70`, `IDLE 30 10`, `OPTION AUTO_PAUSE OFF`, `OPTION AUTO_LAP 5`, `OPTION SOUNDS ON` | Set brightness, dim delay and level, pause, lap distance in km and sounds. |
| `OPTION DISPLAY NORMAL`, `OPTION DISPLAY SAVER` | Schedule routine ride updates after 250 or 1,000 ms. Controls and alerts can redraw sooner. Use the `frames` counter in `STATUS` to check cadence. |
| `VANA PROFILE 200 164`, `VANA WHEEL_MM 2105` | Set FTP in watts, threshold heart rate in bpm and wheel circumference in mm. |
| `PROFILE FTP 220`, `PROFILE LTHR 165`, `PROFILE WEIGHT 70`, `PROFILE AGE 35`, `PROFILE SEX F` | Edit one field. Zero clears weight or age. Sex accepts `M`, `F` or `-`. Keep profile replies private. |
| `RIDE METRICS` | Inspect moving time, average and normalized power, work, heart rate, cadence and time in zones. While recording, the [main page](scenarios/stats.trace) shows eight live fields. MOVE opens Climb. |
| `SETTINGS SAVE` | Persist USB edits. Save awake at Home or Done with a healthy recorder and idle USB volume, phone, BLE and Wi-Fi services. Restart and inspect after an uncertain save. |
| `CARD STATUS` | Boot mode, intent, selected medium, recovered card ride ID, fallback reason and FILES preload results. |
| `FORMAT` | Read storage health. This command alone erases nothing. |
| `FORMAT FOREIGN`, `FORMAT CONFIRM` | Destructive. The first targets incompatible stores. The second clears settings, internal rides and all supported card volumes on a writable card. Both refuse open rides and unsynced RAM. The device restarts on completion. |
| `CARD` or `RIDE BULK STATUS` | RIDES catalog, open ride, slots and capacity. |
| `CARD CHECK` | Check the append journal, next ride ID and card write readiness. `readonly` reports whether the recorder is off the card. |
| `RIDE INTERNAL STATUS` | Ride builds report flash usage, invalid slots, recovery, issue and whether flash is active. |
| `RIDE STATUS` | Phase, medium, motion source, speed, heart rate, cadence, distance, laps and times. |
| `FIT CHECK`, `CARD FIT` | Encode the latest complete internal or RAM ride, or the latest card ride. Check size, samples, laps, FIT trailer, whole-file CRC32 and export time in microseconds. |
| `CARD RECOVER`, `CARD RECORD` | On a fresh bench boot at Home, close an interrupted ride using committed samples or attach RIDES for recording. Both need an unused RAM journal and no phone session. An open ride blocks attachment. |

Ride builds can autosave on-bike brightness, theme, ANT+ roster and learned
wheel size after two seconds without another edit. Verify after reboot.

Either slot can write eMMC. The writer checks geometry, replicas, checkpoints
and disabled write cache. It waits for readiness and reads each journal sector
back. Remount after an ambiguous write.

[Ride startup](vana/app/startup.blood) tries RIDES first and scans internal
flash even with a healthy card. Both can recover interrupted rides. A persistent
ride needs four free slots to start. At boot, fallback goes to verified flash
in A, then RAM if PSRAM permits.

If eMMC fails or fills during recording, check `medium` again. The ride
can continue on verified internal flash. The display keeps the totals,
track and pause state. Export the two segments separately. An interrupted
card segment needs recovery at boot. The recorder never moves an open
ride to RAM. If a sample batch no longer fits, the recorder writes
`Full` in the last slot and stops unless it can continue on flash.

For a dated bench ride, check `TIME` and use `TIME SET 1798761600` if
needed. At Home send `ACTIVITY`, `VANA ACT`, then `VANA WHEEL 8540` for
8,540 mm/s. Check `RIDE STATUS`. From recording, press ACT to pause,
BACK for confirmation and ACT to finish. Export at Home or Done.
`cargo dev files get internal/rides/ .local/trial` reads the bench RAM
journal or the scanned internal journal on a ride build. A RAM fallback
with records takes precedence until reboot. Use `rides/` for eMMC.

## Inspect volumes and maintain FILES

`cargo dev files ls` reports the layout, both ride journals and storage use.
Use `cargo dev files ls terrain` for the installed pack or
`cargo dev files ls traces/` for the paged STORE directory. Use
`cargo dev files get traces/NAME.trace .local/trial.trace` to copy a recording.

Use [named paths](../../dev/src/device/tree.rs) at Home or Done with phone sync
closed. Transfers need a readable RIDES catalog and suppress buttons and touch.
Bench permits reads. Put and remove need a ride build, clear intent and writable
eMMC. Choose an unused name and remove only your test file.

```sh
cargo dev files ls workouts/
cargo dev files put workouts/test.vw .local/test.vw &&
	cargo dev files get workouts/test.vw .local/readback.vw &&
	cmp .local/test.vw .local/readback.vw &&
	cargo dev files rm workouts/test.vw
```

FILES holds 128 entries up to 1 MiB each. Replacements need separate free
space. The writer checks length, CRC and readback before publishing. After
a lost reply, list and read again. Both volume table copies must agree before every
write. Lost framing, a bad CRC, overlapping requests or a five-second partial
frame timeout revoke writes for the session. Idle sessions expire after 30 seconds.

At Home, `COURSE LOAD` opens `course.dat` (VCRS v2, up to 2,048 points).
`COURSE STATUS` reports the number of turns and whether the scan is complete.
A matching VTRN v2 `course-turns.dat` supplies all turns (`Stored`) or the
first part (`Prefix`). Without it the bike inspects the route in bounded
steps (`Scan`). The simulator reports the same fields under `turns`.
Use `NAVIGATION` for current guidance (`navigation` in the simulator).
The map shows the upcoming turn or the way back to a missed junction.
GPS expiry hides directional cues until a fresh fix arrives.
`WORKOUT LOAD` reloads `workouts/today.vw` (VW v2) after a host upload.
Home offers Today and Just Ride with Today selected. A failed manual load
keeps the previous plan. Home retries card I/O errors after five seconds,
one file per pass. Use `VANA COURSE DEMO` or `VANA WORKOUT VO2` for RAM previews.

Finishing a planned ride saves its workout history and removes the loaded
version of Today in one FILES directory update. Just Ride, interrupted rides
and a new upload to the same path leave Today intact. If the device loses
the final write acknowledgement, remount to check which update took effect.
Read the saved summary with `WORKOUT HISTORY BULK <id>` or
`WORKOUT HISTORY INTERNAL <id>` according to the ride journal.

## Inspect a recording

Ride builds start a v10 trace at boot when the card is writable. `TRACE STATUS`
shows the automatic recorder under `trace` and the manual capture under `state`.
Use `file` with `cargo dev files get` to copy the committed prefix of a live
recording. The recorder seals a block every five seconds and drains to STORE
in small steps. It finishes pending writes before USB transfers, sleep or a
requested restart. A full directory can rotate its oldest canonical trace.

The 256 KiB PSRAM ring holds complete blocks. After a warm reset the recorder
checks the retained cursor, block checksums and the previous file before
appending a missing tail. `salvaged` counts newly acknowledged bytes. Check
`pending`, `refused`, `recovery` and `why` for backlog or errors. A cold boot
discards the ring. Ride recording uses a separate journal.

### Capture a short diagnostic trace

On a ride image, use `cargo dev terminal`. At Home send `ACTIVITY`, then
`TRACE START`. Exercise the ride, finish it and send `TRACE STOP` at Done.
Check `TRACE STATUS` for `state=saved` with the STORE path, `state=full` or an error.
Exit the terminal and copy the file with `cargo dev files get`. Compare it
with the [host simulator](README.md#compare-a-c606-recording).

Starting a manual capture closes the automatic trace for this boot.
The manual recorder reserves 512 KiB of PSRAM. `sealed` counts complete blocks.
A full buffer discards the capture and reports `reason=capacity`. Use
`TRACE CANCEL` to discard an active capture. Restart, phone sync and USB
volume transfers are blocked through publication. A power cut loses the
unpublished manual capture.

The default stop needs a free directory slot and free chunks. When the
directory is full, `state=full` holds the frozen trace in RAM without writing.
Use `TRACE CANCEL` to discard it or `TRACE STOP ROLL` to allow the oldest canonical
trace to be replaced after the new data is written. Other files stay in
place. A failed stop discards the buffer. After an uncertain write, check the
directory before trying again.

Keep the trace private. It can contain locations, timestamps and readings.
It records selected, typed inputs and display values. It omits network and
pairing credentials, raw console lines, BLE measurements and storage traffic.

## Replace the terrain pack

The same write guards apply to TERRAIN. Check an existing pack with
`cargo dev files put terrain .local/chile.terrain --verify`. To replace it,
pass `--tag CHILE-TERRAIN-V1` instead. Use a version 3 map. The volume
container itself is version 2. A new upload hides the old map before
overwriting its data. Run the same command with the same file and tag
to resume. The host checks complete 256-sector runs and sends the remaining
data in order. Only a complete CRC-checked pack becomes readable.

## Check GPS, map and climbs

At Home, wait for `GNSS STATUS` to report `Receiving`. Send
`GNSS PAUSE 4000` for a 4 s stream pause (range 2,000–10,000 ms).
`SilenceObserved` means no bytes for 1.5 s. The stream reopens at the
deadline, on `GNSS RESUME` or when a ride starts. A complete valid sentence
from the UART must arrive within 5 s to confirm the reopen. Retry
`GNSS RESUME` after `OpenUncertain` or `TimedOut`. Neither silence nor a
successful write measures electrical power.

USB charging standby closes the GNSS stream during preparation. Check
`SilenceObserved` with `resume_at_ms=None`. After `POWER WAKE`, a fresh
valid sentence confirms `Receiving`. A failed close during timer sleep
preparation cancels sleep and reopens the stream.

`GPS` reports UART bytes, loss, flags, accepted sentences, replay and motion
source. UART0 ignores break events at startup and when the receiver reopens.
Loss still invalidates the live fix on a full event queue or a framing,
buffer or FIFO error. Live sentences use the current application pass time.
Quote the whole command to preserve the dollar sign and checksum.

```sh
cargo dev terminal 'VANA NMEA $GNRMC,120000.00,A,3322.033980,S,07029.967780,W,012.0,084.4,010127,,,A*48'
```

Each accepted injection owns GPS for two seconds. UART bytes and loss still
count but cannot change the fix. Live input after expiry clears replay state.
Invalid sentences never extend the window. Fresh wheel speed takes precedence.
`VANA LOST` clears GPS, wheel baselines and the sentence count.

While recording, use MOVE to reach Climb, Course if loaded, then Map once
the trail has a point. Map needs a 256 KiB free PSRAM block at boot. The
trail works without a pack. Lookahead pauses during volume and phone transfers.

Tap a turn sign to open Map. Hold still there for one second or hold
MOVE for 1.5 s to stop directions and keep the route and trail. On the
workout page a MOVE hold extends the current timed step by one minute
or a distance step by 500 m. Outside these actions a hold marks the ride
and plays three notes. It leaves the lap count alone.

| Command | What to check |
| --- | --- |
| `MAP STATUS` | Crumbs, view distance, return guidance and direct and trail distances. Check street segments while Map is visible and **GPS LOST** on the last view when the pose expires. |
| `TERRAIN STATUS` | Pack errors, tile loads, confidence, current and upcoming climbs, pinned span and progress in thousandths. Ride builds can pin a predicted climb to the odometer. |
| `SENSORS` | Climb uses smoothed barometric altitude over at least 30 m for grade. Check pressure freshness on the measured profile. |

## Check radios and time

Start Wi-Fi and BLE operations one at a time while awake. A connected
strap can coexist with a station that has an address. ANT+ runs through
the companion UART.

The ride image shares one Bluetooth controller between two NimBLE hosts.
The phone requires authenticated level 4 pairing. The sensor host accepts
public measurements. They take turns. Opening Phone from the controls or
finishing a ride with a saved phone releases the strap. The other host can
start only after the previous host has stopped and released the controller.
On return, the strap reconnects unless explicitly disconnected. A failed
teardown blocks further handoffs until reboot. Use `BLE DISCONNECT` before
a USB pairing test.

`OPTION SOUNDS OFF` mutes ride chimes and the radar all-clear. During recording,
approaching vehicles still trigger proximity tones. Once queued, an alarm
takes priority over ordinary chimes.

| Commands | What to check |
| --- | --- |
| `WIFI SCAN`, `WIFI STATUS`, `WIFI CANCEL` | Anonymous scan counts and station state. |
| `WIFI CONNECT`, `WIFI DISCONNECT` | Ride builds connect to the saved network at boot. Disconnect keeps those settings. Wait for an address before time sync or BLE sensor discovery. |
| `WIFI JOIN WPA2 <ssid_hex> <password_hex>` | Use temporary UTF-8 credentials with `WPA2` or `WPA3`. Keep even hex values out of shell history and shared logs. |
| `TIME SYNC`, `TIME STATUS`, `TIME CANCEL` | SNTP uses `time.cloudflare.com` on UDP 123. Check `result=synced`, source, stratum and round trip. Link loss cancels the request. |
| `TIME`, `TIME SET <unix_seconds>` | Read UTC or set a date in 2026 through 2099. GNSS defers to a successful SNTP sample for six hours. |
| `VANA ZONE CHILE`, `VANA ZONE UTC-4` | Home time. Commands accept whole hours from UTC-12 to UTC+14. Stored offsets can use quarter hours. |
| `ANT SCAN`, `ANT STATUS` | Passive discovery. Wait for companion readiness and settled channels. |
| `ANT CONNECT POWER`, `ANT STATUS POWER`, `ANT DISCONNECT POWER` | Check `channel=connected`. Other profiles are `HR`, `SPEED`, `CADENCE`, `CSC` and `RADAR`. Disconnect suspends automatic reconnection for that channel. |
| `BLE SCAN`, `BLE STATUS`, `BLE CANCEL` | Passive discovery omits names and addresses. `seen` requires one advertisement matching the saved fields. A name in a scan response can be missed. |
| `BLE SELECT HRS 50756c7365 -`, `BLE FORGET` | Save a heart-rate strap named Pulse or clear the saved peer at Home or Done. Use HRS or CSC, followed by the name and six-byte address in hex. Either field can be `-`. Keep actual peer details private. |
| `BLE CONNECT`, `BLE RECONNECT`, `BLE DISCONNECT` | Connect or disconnect the selected peer. Both ride builds connect automatically on boot. |
| `BLE SENSOR CONNECT HR`, `BLE SENSOR CONNECT CSC` | Ride builds only. Use the saved selection or append the complete advertised name for this session. Active discovery matches the peer and service. |
| `BLE SENSOR STATUS`, `BLE SENSOR DISCONNECT` | Wait for `sensor=connected`, then check `RIDE STATUS`. The client makes up to three attempts. Active BLE blocks injected `VANA BLE` events. |

On either ride image, `cargo dev ble-sensor hr --battery 17` serves a temporary
heart-rate peripheral with a readable Battery Level. The check confirms the
level via `BLE SENSOR STATUS`, verifies two heart rates and disconnects.
Use `csc` for cadence, or omit `--battery` to test a sensor without the
service. One valid byte from 0 to 100 enables `battery_percent` until
disconnect. A missing or invalid level leaves measurements available.

On a shared BlueZ adapter, run the phone checks before advertising a test
sensor. On the bench Mac, pairing sometimes failed after numeric comparison
following a sensor advertisement. It recovered twice after about 15 minutes.
Restarting the bike did not clear the first failure. With the Mac acting
as a phone throughout, pairing succeeded before and after the C606 scanned
for a sensor at both receive MTUs (23 and 512).

Pull down and open **Sensors** to add or forget ANT+ peers.
With no saved sensor the bike opens Nearby directly. Tap a result or
press ACT to pair. Keep adding from the same search, then press BACK to see
the saved sensors. Tap the search line to scan again, or press ACT when no
unpaired results remain.
**Zero meter** needs fresh readings from the preferred meter outside a ride.
Bench needs manual connection. After silence, ride builds can switch to
another saved peer of the same type. Autosave keeps that preference across
boots. Acknowledgements must match the profile,
low byte of the number, transmission type and any high byte the bridge
supplies. Losing the channel clears its readings.

## Open a browser session

At Home or Done, send `PHONE START` to start the bike's Wi-Fi access point.
Alternatively, wait for `WIFI STATUS` to show an address on a trusted network
and send `PHONE START HOME`. Read `PHONE` for the current state and URL.
On the access point, join the reported network first. A pending URL means
the address is still being assigned. Keep the password, link and pairing
details private. The page uses plain HTTP on the selected interface.

The access point serves one connection at a time. `PHONE STOP`, starting
a ride or ten minutes without requests closes the session. Losing the
station address closes a home session. The page can clear a listed RAM
journal. If rides are unsaved, wait for the confirmation on the bike.
Back keeps the rides. Durable rides on the card or internal flash cannot
be cleared through the page.

## Check a companion sync on the bench

Use a phone image and a Linux BlueZ adapter on the USB host. The
[companion check](../../companion/data/src/sync_tests/blood.rs) uses the app's
Rust client with local files and an upload queue. Export a closed card journal
to a new private directory. Keep the journal unchanged during the check.

```sh
cargo dev files get rides/ .local/bulk
env -u CYCLING_DEVICE_HOST cargo dev files get rides/ --from .local/bulk
packages/firmware/blood/check --c606-card=.local/bulk --activity=recent
```

This checks the newest 32 rides or fewer, comparing dated FIT bytes and
checking refusals for undated rides. A slow journal can return a partial
list after six seconds. The client keeps the verified prefix and waits for
the next revision notification before reopening the channel. It acknowledges
only the complete list. For one ride use
`--c606-card=.local/bulk/ride-3.fit --activity=b7-3`.
Substitute `start_slot` and `ride_id` from the export. Omit `--activity` for
the latest ride. For RAM, stay at Done, export `internal/rides/` in both
commands and use `--c606=FILE.fit`. For the same mixed list the on-bike menu serves, run
`cargo dev ble-http --usb-pair --library GET /api/activities` on the ride image.
This selects `PHONE OPEN LIBRARY`. The two journals contribute up to 32 rides
each. A ride stored in internal flash keeps its own `i<slot>-<ride>` ID and
does not require the RAM receipt.

To compare both journals, export `internal/rides/` with the same two
`files get` commands to a separate directory, then run

```sh
packages/firmware/blood/check --c606-card=.local/bulk --activity=recent \
  --internal-export=.local/internal
```

For a saved profile, pass `--rider-file=PATH` with the three private bytes
used by [ride-fit](../vana/src/bin/ride-fit.rs), in order of weight in kg,
age in years and sex (0 unset, 1 male, 2 female). Heart-rate calories can
change the FIT bytes. Keep profiles and raw exports in ignored storage.

The check runs `cargo dev ble-http --usb-pair --companion`. It sends
`PHONE OPEN` for RAM, `PHONE OPEN CARD` with an optional ID or `RECENT`,
or `PHONE OPEN LIBRARY` for the two journals.
USB confirms the peer's number. GATT revision and acknowledgement, clock
update and framed L2CAP traffic cross Bluetooth. The tool removes the
temporary pairing on exit. The USB session uses a fresh identity, leaves
the rider's saved phone alone and cannot forget it.

On the `--ride` image, a paired peer can change plans while the bike
is at Home with a writable card. To inspect both plans on the bench, run

```sh
cargo dev ble-http --usb-pair --card GET /api/course GET /api/workouts
```

In the same command, `PUT /api/course @route.gpx` replaces the course and
`PUT /api/workouts @today.vw` replaces today's workout. POST also replaces
the file. DELETE removes it. At Done the plans are read-only. Verify writes
with `cargo dev files get course.dat .local/course.dat` or
`cargo dev files get workouts/today.vw .local/today.vw`. The app refreshes
the changed plan immediately. A disconnect after commit can lose the reply,
so read the plan before retrying.

A GPX upload computes the turn list before thinning the route. Losing its
optional `course-turns.dat` file leaves the course usable. A matching route
checksum is required before the bike uses a saved turn list.

The authenticated phone reads saved network names and signal strength
with GET on `/api/wifi`. POST to `/api/wifi/scan` returns the sequence
number to poll. PUT and DELETE on `/api/wifi` change settings on the ride
image in either slot. The phone waits for the journal commit before changing
the radio. A scan can run while connected.
Use `WIFI STATUS` for anonymous counts. Keep phone replies with names private.

For local approval on `--ride`, pull down at Home and tap **Phone**.
Open VANA on the iPhone. Compare all six digits. Wait one second after
the digits appear, then tap **Match** or press ACT if they agree.
Tap **Cancel** or press BACK or MOVE to cancel. The digits stay visible
until the driver authenticates the phone. The screen blocks `VANA` and
`HARNESS` input. USB cannot confirm a local comparison or read the peer.

The first comparison saves one authenticated phone on writable flash. A failed
commit ends the session before the phone can access data. Read-only flash
allows reconnection to a saved phone or one session if no phone was saved.
Foreign settings prevent a new pairing. After a successful save, **iPhone
paired** appears for three seconds. A tap or any key dismisses the tick
and keeps the connection. The bike offers up to 32 recent rides from each
readable journal.

The sheet shows **Paired** for a saved phone and a green dot when connected.
Open **Phone** to check the connection or choose **FORGET**. Wait one second
and confirm, or press MOVE or BACK to keep the pairing. After removal, also
forget VANA in iOS Settings. Rides stay on the bike. The remembered phone can
also remove itself with `DELETE /api/phone`.

At Home and Done the bike advertises to the saved phone automatically.
Starting a ride, entering standby or starting radio discovery suspends
the listener. `PHONE CLOSE` stops it until the rider reopens the menu or
the bike reboots. `PHONE STATUS` shows `paired`, `automatic`, received
bytes, revision notifications, minimum free host stack and `poll_gap_ms`.
The longest gap between active polls survives disconnect.

Approve a new pairing within 60 seconds. Sessions end within four minutes
of opening. Between attempts the board stops advertising, waits for link
teardown and clears the SDK's temporary keys and queues. Failed cleanup
requires a reboot.

NimBLE queues 16 received packets and accepts one outgoing packet at a
time. [Blood](vana/phone/stream.blood) fragments frames to fit one credit.
Listing and FIT encoding advance by at most four journal slots per pass.
The check prints both MTUs. `BLOOD_C606_MTU=23` requests and checks a 23-byte
L2CAP receive MTU. To exercise minimum ATT, build a disposable image with
`CONFIG_BT_NIMBLE_ATT_PREFERRED_MTU=23` in [sdkconfig.defaults](c606/sdkconfig.defaults).
Set `BLOOD_C606_EXPECT_ATT=23` on the check to assert the negotiated value.
