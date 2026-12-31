# Storage

## Recovered SD/MMC interface

Static analysis of stock release 1.956 found a four-bit SD/MMC configuration. The
stock mount path is `/sdcard`, host slot 1 is selected, and the slot configuration
is overwritten with these GPIO numbers immediately before the mount call:

| Signal | GPIO |
| --- | ---: |
| CLK | 13 |
| CMD | 14 |
| D0 | 16 |
| D1 | 17 |
| D2 | 18 |
| D3 | 15 |

Card-detect and write-protect are disabled in that configuration. A bounded native
one-bit probe verified slot 1 with CLK, CMD and D0 on GPIO13, GPIO14 and GPIO16,
and identified the fitted device as high-capacity MMC/eMMC. That probe left D1
through D3 in pulled-up input mode; four-bit reads are in the history below.
EXT_CSD reports 3,959,422,976 bytes in 512-byte sectors. The raw CID, CSD, sector
hashes and read traces remain private.

The original optional probe used `CYCLING_SDMMC_PROBE=1`. The bounded raw
read-only backend is available through ordinary `MMC` commands; its implementation
is in [sdmmc.rs](../../os/src/device/sdmmc.rs).

The probe uses slot 1, one-bit width, 400 kHz and 3.3 V signaling. It issues only
the audited identification, selection and read commands. On this unit SD CMD8 and
CMD55 did not respond; after a separate CMD0, MMC CMD1 did. The probe read EXT_CSD,
sector zero twice and the final reported sector. Both sector-zero reads matched,
and all three bounded reads completed on two boots with the same private hashes.
Every transfer stops or resets IDMAC before its aligned internal buffer leaves
scope. It does not mount, format, repair, erase or write the medium.

[#21](https://github.com/patrikduksin/cycling/issues/21) records the probe and safe
stock-selection/restoration evidence. Selection and checksum verification did
not establish visual stock startup or stock-filesystem behavior.

## Read-only layout and clock validation

Harness-enabled base revision `740b36c83e76` identified 7,733,248 sectors and
completed the bounded layout investigation. Sector zero contains a FAT32
superfloppy volume covering the entire reported medium, with eight sectors per
cluster, 964,608 data clusters, and the data region starting at sector 16,384.
The parser read four distinct sectors and reached the root directory terminator.
That establishes a complete root listing for this traversal; child directories,
allocation consistency and stock resource/update behavior were not exhaustively
inspected. Raw directory names, identifiers, sectors and captures remain private.

Repeated reads of sectors 0, 1 and 2,048 returned matching per-sector CRCs at
400 kHz, 4 MHz and 20 MHz. Representative repeated sector-zero device read times
were 10,934, 1,506 and 670 microseconds, respectively. Each terminal response
returned 256 bytes from a bounded sector read. These samples establish successful
reads at those controller clocks, not sustained filesystem or USB throughput.
GNSS and companion observations continued without new errors during the scenario.
The harness verified restoration of the original controller clock and preferences.

SDK revision `405a4a6` also read 64 sectors at each clock while receiving the
owned laptop HRS fixture, with Wi-Fi connected, GNSS/companion acquisition and
one verified screenshot transfer per clock. All 64 per-sector CRCs agreed across
the three passes. Mean full-sector backend times were 11,065.7, 1,637.7 and 817.1
microseconds, corresponding to about 46.3, 312.6 and 626.6 kB/s of backend read
work. These are bounded 64-read bursts; they exclude USB transport overhead and
do not characterize filesystem workloads or long-duration throughput.
The scenario observed 41 BLE notifications, 720 companion reports and 441 valid
GNSS sentences, with no new notification drops, input loss, CRC, UART, DMA or
parser errors. HRS remained decoded and fresh, and cleanup restored the clock,
original BLE selection/runtime echo and preferences. The host fixture was stopped.

The host investigator `mmc.py` (removed; it is in the git history) validated each sector as
two CRC-checked chunks, limits distinct reads to 128, and bounds FAT root traversal.
It stores findings only in a new ignored `.local/` directory. It does not recurse
through the vendor tree or issue filesystem writes.

Those investigations issued no MMC writes. Read success and apparently empty
sectors did not establish write ownership. The subsequently authorized partition
plan and guarded bulk backend are described below; settings and rides remain in
their existing explicit `ota_1` reservations.

## Stock resource and update use

A bounded static trace of main update N21 1.956 establishes uses beyond the root
listing. The paths below are constants embedded in that firmware, not filenames
copied from this unit's user data. Addresses are recovered call sites; these
routines were not invoked during the read-only investigation.

| Stock use | Recovered path and operation | Evidence |
| --- | --- | --- |
| Audio configuration | `/sdcard/AUDIO/audio_config.json` opened in `r` mode, sized by seek/tell, read into a buffer, closed, then passed to the JSON parser | Entry `0x4216cf34`; open at `0x4216cf40`, read at `0x4216cf8b`, close at `0x4216cf9a` |
| Audio download state | `/sdcard/AUDIO/downloading.json` opened in `w` mode and written; another routine opens the same path in `r` mode and reads it | Write path `0x4216d6b4`–`0x4216d6df`; read entry `0x4216da4c` |
| Fonts | Six `S/sdcard/FONT/SHS_*` font paths are passed to the same font-loader entry `0x4218de0c` with embedded fallback pointers | Initialization sequence beginning `0x420959a1`; this establishes resource references, not a complete audit of the loader's I/O |
| Update source | `GetUpdateDir` uses `/sdcard/APP` as its directory base; `UpdateInit` opens the selected filename in `rb` mode and stores its file handle | Directory setup `0x421b2d13` and open at `0x421b2d5a`; update-file open `0x421b271d`–`0x421b2728` |

The shared file-open wrapper is `0x4200a604`; its underlying open call receives
the original path and mode at `0x4200a62b`–`0x4200a632`. The corresponding read,
write, seek and close wrappers are `0x4200a984`, `0x4200aa48`, `0x4200af4c` and
`0x4200ac1c`. The audio state writer demonstrates that stock treats this mounted
volume as mutable application storage, rather than merely a read-only resource
image. This observation does not authorize cycling writes.

For the main-MCU update, `ReadProgData` at `0x421b29bc` seeks within the opened
update file to payload offset plus 128, reads a chunk and applies a four-byte
repeating XOR transformation recovered from update metadata. The `MidOTAUpgMS`
path calls it at `0x421b37da`, then passes the resulting buffer and length to the
OTA writer at `0x421b37e3`. Error strings identify the begin/write/end operations
as `esp_ota_begin`, `esp_ota_write` and `esp_ota_end`; their call sites are
`0x421b35ce`, `0x421b37e3` and `0x421b3765`. The destination comes from the OTA
partition selector at `0x421b35c4`, not a sector offset in the source FAT volume.
The success path then calls the boot-partition setter at `0x421b3898`. Thus the
recovered main update flow reads a staged filesystem source and writes an
application flash partition. No update, boot selection or source cleanup was run.

These traces establish specific resource, mutable download-state and update-source
roles. They do not enumerate every path, prove the installed stock version uses
every branch, map all live allocations, or establish any unused namespace. In
particular, absence of a directory or an apparently empty FAT cluster does not
make it application-owned. At the time of this investigation, the whole-medium
FAT geometry left no established writable bulk region for cycling.

## Stock on the card: history

From 2026-09-14 to 2026-11-30 the card carried an MBR. Stock FAT32 was primary
partition 1 (sectors 2,048 to 1,955,840, with the 49 files stock kept for its
fonts and settings), and cycling's region was partition 2, type `0xDA`. The
first sector of partition 2 held a `CYCLING-BULK` ownership marker bound to the
MBR's CRC32, and every cycling read and write read the MBR and the marker
again first. A separate maintenance image (`cargo dev flash-maintenance`, a
binary USB protocol) took the full-card capture, which was retained privately,
and wrote the conversion: 87 extents, 38,650 sectors, each read back. Stock
booted normally afterwards. In that image four-bit reads worked at about
2.3 MB/s against 1.28 MB/s one-bit, measured as backup progress over USB.
The code, the planner and the evidence are in the git history.

On 2026-11-30 the owner gave up stock on the card. Cycling owns all 7,733,248
sectors, its volume table is at sector 0, and the marker, the MBR checks and
the maintenance image are gone.

Stock's own card handling still matters in one case. Static analysis of
release 1.956 found that stock mounts `/sdcard` with `format_if_mount_failed`:
when FatFs finds no FAT volume (FatFs errors 13 and 2, call sites `0x42214c43`
and `0x42214c78`), the mount helper calls `f_fdisk` with `{100, 0, 0, 0}` and
then `f_mkfs`, one partition over the whole medium. Stock booted after
`cargo dev stock`, which restores the 16 MiB internal flash only, therefore
finds no FAT32 and formats the whole card, cycling's volumes included. This
path was never run on hardware.

## Owned application storage

Settings and rides use explicit reservations inside slot B. The operative geometry
and protected application limit are owned by `packages/firmware/c606/device.toml`, [packages/dev](../../../dev/src/device/layout.rs)
and [device storage](../../os/src/device/storage.rs), with host boundary tests.
The stock partition table describes the original slots, not the smaller application
extent after those reservations.

Routine safe flashes preserve both journals; images in either slot stop before
them. A tool that writes all of `ota_1` can erase them, and the full stock
restore replaces them after saving a private copy. Settings use alternating committed sectors with CRC validation;
ride compatibility and recovery belong to the SDK. See
[ride recording](../../../../docs/ride-recording.md) for export and explicit reclaim.
Unknown settings content refuses writes rather than initializing over data.

The card holds a volume table in sectors 0 and 1 and the volumes it names
([MMC volumes](../../../../docs/mmc-volumes.md)). The bulk ride log (#105) lives in
the RIDES volume from sector 2,048. Its sectors 0 and 1 are superblocks, 2 to 9
are the checkpoint ring, and records start at its sector 16.

## Bus and transfers

At boot the firmware identifies the card one-bit at 400 kHz, then CMD6
selects POWER_CLASS (the four-bit nibble of PWR_CL_52_360), four-bit SDR
BUS_WIDTH and HS_TIMING, and the host clock goes to 40 MHz (divider 1 off the
80 MHz module clock). EXT_CSD and sector 0 read on the new bus must match the
one-bit reads, or the medium fails until `recover`, which re-identifies the
card one-bit (CMD0 drops all three settings) and switches again. `MMC` reports
`clock_hz=40000000 width=4`.

A run of up to eight contiguous sectors is one command: CMD17 or CMD24 for
one sector, otherwise CMD23 with the count and then CMD18 or CMD25, so the
card stops by itself and never reads past the run. A write waits for
programming and CMD13 TRAN, then reads the run back with one command and
compares it with what was written. The IDMAC moves every run through one
4 KiB bounce buffer in internal RAM.

The original settings bring-up on 2026-09-11 loaded the same committed record
after a second protected flash. Later save/restart/restoration and preserved ride
prefix evidence is in [PR #71](https://github.com/patrikduksin/cycling/pull/71#issuecomment-5647388096).
