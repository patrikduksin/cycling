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

The build reads [device.toml](../c606/device.toml). It caps both slots at
the first owned range and checks the product, image digest, and ELF digest.
The generated partition CSV only constrains the build.

The release experiment produces `.local/blood/release/c606-firmware.bin`.
Use only the C606 procedure's `cargo dev flash-image --image` path for this
application. Keep the known Rust release in the other slot for
`cargo dev rollback`. After tests, use `cargo dev flash --release` to
restore the normal Rust release.

At startup, [app_main](c606/main/entry.c) checks the calling convention
on the target, then calls [vana_run](c606/main.blood) once. Only the main
FreeRTOS task enters Blood. [Board](c606/board.blood) borrows each
buffer until the call returns. ESP-IDF callbacks copy bounded reports into
queues. The display adapter copies each RGB565 band to DMA memory and
waits for completion before reuse. A capture freezes the submitted frame
until the next request.

## USB commands

Use the existing `cargo dev terminal`. These commands apply to the Blood image.

| Command | Result |
| --- | --- |
| `INFO`, `FITTED`, `STATUS` | Slot and revision, manifest, and resource counters. Stack and heap values are bytes. Frame times are microseconds. |
| `SETTINGS`, `TOUCH`, `GPS`, `COMPANION` | Read-only preferences, touch transport, GNSS parser, and companion startup. |
| `SENSORS` | Current pressure, temperature, altitude, and ambient light, with freshness. The recorder smooths altitude and calculates grade from the pressure change over at least 30 m. |
| `ACTIVITY`, `VANA ACT`, `VANA MOVE`, `VANA BACK` | Wake the screen or inject a button event. The first press after dimming wakes the screen. |
| `VANA WHEEL 8540`, `VANA WORKOUT VO2`, `VANA COURSE DEMO` | Inject a speed in mm/s, select a workout, or load a short course. |
| `ANT SCAN`, `BLE SCAN`, `WIFI SCAN` | Start passive discovery. Replace `SCAN` with `STATUS` to read anonymous counts. |
| `RIDE STATUS`, `CARD`, `CARD CHECK` | Show the current recorder, read the RIDES catalog, or check the journal and card write readiness. |
| `FIT CHECK`, `CARD FIT` | Encode the latest complete RAM or eMMC ride on the C606. Return byte and sample counts, the FIT trailer, the CRC32 over the whole file, and elapsed microseconds. |
| `RESTART` | Reboot after the reply. RAM recordings and uncommitted samples are lost. |

Use `cargo dev devices --check` to compare the app with its manifest.
`cargo dev screenshot .local/frame.png` reads pixels submitted to the panel.
It cannot establish physical orientation or switch function.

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

## Before a release

The experiment omits WAMR and the custom hot-reloadable UI. Sensor
notification replay exercises the Blood decoder and recorder. Radio scans
do not establish pairing or Wi-Fi association. The simulator exchanges
framed HTTP with the companion over pipes. Live sync, road tests with paired sensors and a GNSS fix,
power management, sound, and release stack qualification remain open
in [the migration](https://github.com/patrikduksin/cycling/issues/619).
