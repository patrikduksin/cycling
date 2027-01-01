# Native C606 device reference

The [C606 procedure](../../../.agents/skills/c606/SKILL.md) applies to every
hardware operation. For a remote board, also read the
[remote device procedure](../../../.agents/skills/remote-device/SKILL.md).
Only one caller can own the board. Use the [simulator](README.md) for parallel runs.

## Image and boot

The [build](build) uses the [community Xtensa port](https://github.com/adonm/blood/tree/61ec1b7604b6f75bbda4e15e846700a5d94242ac)
of Blood 0.0.28. [Nix](../../../nix/blood-esp.nix) pins ESP-IDF 5.5.6,
Espressif Clang 19.1.2, and GCC 14.2.0. Both profiles use Espressif's
stock linker. Dev uses Blood `--opt 1` for Xtensa literal reach.
ESP-IDF remaps build paths and omits compile timestamps. The image
still identifies the Git revision and whether tracked files changed.

The build reads [device.toml](../c606/device.toml). It caps both slots at
the first owned range and checks the product, image digest, and ELF digest.
The generated partition CSV only constrains the build.

For parallel work, pass `--out "$dir/run"` to [build](build). It copies
the checked image, ELF and map together before another build can replace
them. Each run gets a private directory. An existing run is never
overwritten. The firmware check uses a private copy for each stack report.

The release experiment produces `.local/blood/release/c606-firmware.bin`.
Use only the C606 procedure's `cargo dev flash-image --image` path for this
application. Keep the known Rust release in the other slot for
`cargo dev rollback`. After tests, use `cargo dev flash --release` to
restore the normal Rust release.

At startup, [app_main](c606/main/entry.c) checks the calling convention
on the target, then calls [vana_run](c606/main.blood) once. Only the main
FreeRTOS task enters Blood. It runs on CPU0 with the Bluetooth controller.
The NimBLE host runs on CPU1 so VANA can keep handling input and
drawing during pairing. [Board](c606/board.blood) binds fixed-width SDK calls
directly. The remaining C adapters translate SDK structs, own
DMA and radio buffers, synchronize callbacks, and check authentication
while NimBLE holds the connection. Blood owns the panel sequence,
brightness, touch events, storage policy, pairing window, notifications
and transfer progress. No callback runs Blood.

The touch driver opens the I²C bus once. A failed controller probe,
read or acknowledgment schedules another probe one second later.
`TOUCH` reports bus availability, readiness and cumulative transport
errors. An unacknowledged contact or a USB volume transfer cancels the
gesture. The backlight can dim while the controller is offline.

Borrowed buffers last one call. The display adapter copies RGB565 bands
into DMA memory and waits for completion before reuse. Blood freezes
the submitted frame until the next capture request. On Bluetooth the
host queues up to 16 received packets and takes one outbound packet at
a time. [Blood](vana/phone/stream.blood) owns the frame queue and sends
each fragment within a single credit. Listing and FIT encoding advance
by at most four journal slots per app pass.

## USB commands

Use the existing `cargo dev terminal`. These commands apply to the Blood image.

| Command | Result |
| --- | --- |
| `INFO`, `FITTED`, `STATUS` | Slot and revision, manifest, and resource counters. Stack and heap values are bytes. Frame times are microseconds. |
| `SETTINGS`, `TOUCH`, `GPS`, `COMPANION` | Live settings and their boot source, touch transport, GNSS parser, and companion startup. |
| `BATTERY` | Level, millivolts, power and charging state, freshness, and estimated minutes left after sustained discharge. |
| `SENSORS` | Current pressure, temperature, altitude, and ambient light, with freshness. The recorder smooths altitude and calculates grade from the pressure change over at least 30 m. |
| `ACTIVITY`, `VANA ACT`, `VANA MOVE`, `VANA BACK` | Wake the screen or inject a button event. The first press after dimming wakes the screen. |
| `TIME SET <unix_seconds>` | Set the clock for a dated test ride when GNSS has no fix. |
| `VANA ZONE CHILE`, `VANA ZONE UTC-4` | Override the Home time zone until reboot. Use a whole number of hours from UTC-12 to UTC+14. The saved setting also accepts quarter hours. |
| `VANA WHEEL 8540`, `VANA WORKOUT VO2`, `VANA COURSE DEMO` | Inject a speed in mm/s, select a workout, or load a short course. |
| `VANA PROFILE 200 164`, `VANA WHEEL_MM 2105` | Override training thresholds and wheel circumference in RAM until reboot. |
| `COURSE LOAD`, `WORKOUT LOAD` | At Home, read `course.dat` (VCRS v2, up to 2,048 points) or `workouts/today.vw` (VW v2) from the existing FILES volume and open its preview. |
| `ANT SCAN`, `BLE SCAN`, `WIFI SCAN` | Start passive discovery. Replace `SCAN` with `STATUS` to read anonymous counts. |
| `ANT CONNECT POWER`, `ANT STATUS POWER`, `ANT DISCONNECT POWER` | Use the preferred saved sensor for that profile. Replace `POWER` with `HR`, `SPEED`, `CADENCE` or `CSC`. |
| `RIDE STATUS`, `CARD`, `CARD CHECK` | Show the current recorder, read the RIDES catalog, or check the journal and card write readiness. |
| `FIT CHECK`, `CARD FIT` | Encode the latest complete RAM or eMMC ride on the C606. Return byte and sample counts, the FIT trailer, the CRC32 over the whole file, and elapsed microseconds. |
| `RESTART` | Reboot after the reply. RAM recordings and uncommitted samples are lost. |

Holding the physical Back button for ten seconds also restarts the board.
A release, a one-second gap between held reports or a UART loss interrupts the hold.

Use `cargo dev devices --check` to compare the app with its manifest.
`cargo dev screenshot .local/frame.png` reads pixels submitted to the panel.
It cannot establish physical orientation or switch function.

An ANT+ connection is opt-in after boot. The command queues a request
once the companion is ready. Check for `channel=connected` before riding.
The installed bridge gives only the low byte of a sensor number in its
acknowledgement. Blood follows Rust's selection rule and requires the
profile, low byte and transmission type to agree. A lost link discards
its readings. The console cannot pair a new sensor or change the saved order.

`BLE STATUS` reports `saved` for a selected heart rate or cadence sensor
and `seen` if one advertisement matched all its saved fields during the
last scan. A passive scan can miss a name carried only in a scan response.
Scan reports omit names and addresses. The C606 accepts simulated BLE
readings over USB. Connecting to a live BLE ride sensor remains open.

## Storage

Every boot starts with a volatile PSRAM journal. The display says
`RAM ONLY`. `cargo dev files get internal/rides/ .local/trial` exports this
journal. `cargo dev files get rides/ .local/bulk` reads the real eMMC
journal when there is no ride in progress. Keep exports private.

**Persistent recording changes the real card.** On an idle, freshly booted
device, `CARD RECORD` selects the existing RIDES volume. The next ride
appends records and checkpoints. The writer requires matching geometry,
valid replicas, a consistent checkpoint ring, and a disabled write cache.
It waits for card readiness and reads each sector back. After an ambiguous
write, use a fresh mount to determine what the card kept.

An open ride blocks `CARD RECORD`. On a fresh boot, `CARD RECOVER` writes
a terminal record for that ride and checkpoints it. It keeps only committed
samples. No command formats a volume. The app reads settings without
writing the internal flash reservations.

The FILES volume is read-only in Blood. Use the Rust release to put
courses and workouts on the card. Loading one in Blood never switches
the recorder from RAM to eMMC.

## Check a companion sync on the bench

Use a Linux Bluetooth adapter with BlueZ next to the C606. When using
`CYCLING_DEVICE_HOST`, the adapter and the USB cable go to that host.
The test uses the [companion app's Rust code](../../companion/data/src/sync_tests/blood.rs).
It substitutes the test phone's local files and upload queue for Swift
and cloud access. GATT revision, acknowledgement, the clock update and
the framed L2CAP exchanges all cross the live link.

First export the closed ride over USB. Generate the expected FIT locally
with the Rust reader. Run from the repository root in the normal dev shell.
Use a fresh private destination each time.

```sh
cargo dev files get rides/ .local/bulk
env -u CYCLING_DEVICE_HOST cargo dev files get rides/ --from .local/bulk
packages/firmware/blood/check --c606-card=.local/bulk/ride-3.fit --activity=b7-3
```

Replace the example ride number and starting slot with `ride_id` and
`start_slot` from the exported ride JSON. Omit `--activity` for the latest
closed ride. For a finished RAM ride use `internal/rides/` in both export
commands and `--c606=FILE.fit` in the check.

The check prints the ATT MTU from the BlueZ notification subscription
and the L2CAP receive MTU from the socket. Set `BLOOD_C606_MTU=23` to
request and check a 23-byte receive MTU. To exercise the minimum ATT MTU
too, add `CONFIG_BT_NIMBLE_ATT_PREFERRED_MTU=23` to
[`c606/sdkconfig.defaults`](c606/sdkconfig.defaults) in a disposable
checkout. Build and flash that image using the same procedure. Set
`BLOOD_C606_EXPECT_ATT=23` on the live check to fail if the negotiated
ATT MTU differs. This assertion leaves the connection settings alone.

The check invokes `cargo dev ble-http --usb-pair --companion`. It uses USB
to select one ride and approve numeric comparison for the temporary peer.
File bytes cross the authenticated Bluetooth link. The tool removes the
pairing when the process finishes. The device accepts one
attempt per boot. Approval expires after 60 seconds. The approved session
closes within four minutes of opening. `PHONE STATUS` reports state,
bytes received, revision notifications and minimum free host stack.
`poll_gap_ms` is the longest time between polls of the active sync
session. It includes delays between frames and survives disconnect.
`PHONE CLOSE` stops a session early. Export RAM data before `RESTART`.

## Before a release

The experiment omits WAMR and the custom hot-reloadable UI. It offers
one saved ride at a time and does not persist Bluetooth bonds. The
bench sync covers the Rust companion client. A full iPhone sync, paired
ride sensors, outdoor GNSS, physical switch and touch tests, Wi-Fi
association, power management, sound and release qualification remain
open in [the migration](https://github.com/patrikduksin/cycling/issues/619).
