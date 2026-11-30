# Local Trouble Host patch

This directory contains the published `trouble-host` 0.7.0 crate, sourced from
crates.io (upstream commit `e1aff18291e466474752a3beea75004325e6e0ad`).
It remains under the upstream Apache-2.0 OR MIT license.

The local change prevents Read By Type and Read By Group Type responses from
adding a later attribute when that complete entry does not fit in the negotiated
ATT response. Trouble Host truncates the value before comparing entry lengths.
At ATT MTU 23, two short characteristic declarations followed by a 128-bit
declaration could therefore expose the first two bytes of the long UUID as a
false short UUID. The tests in `src/attribute_server.rs` cover the minimum MTU
response and pagination to the complete long declaration.

Upstream status, checked 2026-11-14: releases 0.7.0 and 0.8.0 and `main` at
`042bd1c3bdc5980f66d28e0e698b6e579b15da4e` still compare truncated lengths.
Neither embassy-rs/trouble#546 (closed, the outer `process_accept` truncation)
nor the open embassy-rs/trouble#616 (a response size cap for Windows) changes
that comparison. 0.7.0 is the newest release on bt-hci 0.9, the version
esp-radio 1.0.0-beta.1 implements.

The change lives in `src/attribute_server.rs` only: `full_value_len` gives the
complete value length, reading a per-client value from the client attribute
tables, and both handlers stop before an entry whose complete length differs
from the first entry's or does not fit. The manifest replaces `resolver = "2"`
with an empty `[workspace]`, so the crate builds outside the cycling workspace.

A second change, in `src/gap.rs`, gives the GATT service its Service Changed
characteristic (indicate, with its CCCD); upstream adds the service empty.
Without that characteristic a client may cache the attribute table for good
(Core Vol 3 Part G 7.1), and iOS does: after a firmware added the sync
service's revision and ack characteristics, an iPhone that had connected
before kept discovering only the PSM. `GAP_SERVICE_ATTRIBUTE_COUNT` counts its
three attributes, and the `gap` test checks the service carries it.

A third change, in `src/security_manager/pairing/peripheral.rs`, closes two
ways a central could bond with the device without the rider. Upstream a
peripheral answers every pairing request, and stores the bond before it
reports `PairingComplete`, replacing any bond with the same identity; a
central that claims the phone's identity would overwrite the phone's keys
before the application could object. With the patch the peripheral refuses
a pairing request with Pairing Not Supported while it is not pairable
(`Stack::set_pairable`, true by default, in `src/lib.rs`, kept in
`SecurityManagerData` and read through `PairingOps::pairable`), and with
Authentication Requirements when its IO capability can display and confirm
digits (DisplayYesNo, the firmware's, or KeyboardDisplay) and the chosen
method is not Numeric Comparison. Just Works, passkey entry in either
direction and OOB all end there: the SMP reason is the one for a method
that cannot meet the required authentication, and the rider confirms only
digits. Other IO capabilities keep upstream method selection. Bonded
peers still encrypt with their stored keys either way. Tests in that
file cover each refusal and the method that remains:
`a_peripheral_that_is_not_pairable_refuses_the_request`,
`a_peripheral_with_a_display_refuses_just_works`,
`a_peripheral_with_a_display_refuses_a_passkey_and_oob` and
`a_peripheral_with_a_display_answers_numeric_comparison`; the
`cycling test-trouble-host` task runs the crate's tests with the
firmware's features so they run.

A fourth change, in `src/attribute.rs`, makes `cccd_permission` set the
CCCD's read permission as well as its write permission. The
`#[characteristic(permissions(authenticated))]` macro calls it with the
characteristic's level, so upstream an unencrypted central could still read
the sync revision's CCCD and learn whether the bonded phone subscribed. The
`attribute_server` test
`an_unencrypted_central_cannot_read_a_protected_cccd` covers the refusal.

A fifth change, in `src/host.rs` and `src/command.rs`, keeps the control
runner alive across a resolving list sync. Upstream the runner starts the
sync once advertising, scanning and connecting are all idle, but holds none
of them while it runs. An advertise that starts meanwhile enables
advertising, and the controller refuses the sync's next command with
Command Disallowed (Core Vol 4 Part E 7.8.44). The runner returns that
error and the stack stops for the rest of the boot. On the C606 the bond
loaded at boot queues a sync that waits behind the phone's fast
advertising, and the switch to slow advertising 30 s later started the
race every time a bonded phone stayed away that long. With the patch
`poll_cancelled` holds the three commands when it hands out the sync and
the runner releases them when the sync ends, so an advertise, scan or
connect requested during the sync waits for it. The `host` test
`a_command_requested_during_a_resolving_list_sync_waits_for_its_end`
covers the wait. Upstream `main`, checked 2026-11-29, still runs the sync
without holding them.

A sixth change, in `src/connection_manager.rs`, answers a Long Term Key
request the host has no key for with HCI LE Long Term Key Request Negative
Reply (Core Vol 4 Part E 7.8.26). Upstream the host disconnects with
Authentication Failure when it knows the peer but holds no bond for it,
and sends nothing at all for a connection it does not know, which leaves
the controller waiting. A disconnect tells the central nothing about the
keys, so a central that still holds a bond reconnects and tries again: an
iPhone the C606 forgot did that 337 times in 5.5 minutes, and its app saw
none of it. With the negative reply the central's encryption fails with
PIN or Key Missing, which is how a central learns the peripheral removed
the pairing (Core Vol 3 Part H 2.4.4.2; iOS reports
`CBError.peerRemovedPairingInformation`). The host leaves the unencrypted
link to the central and the application; the C606 ends it at its proof
deadline. `SecurityCmds` in `src/lib.rs` requires the command, which
bt-hci's `ExternalController` implements like every synchronous command.
The `host` test
`a_key_request_the_host_cannot_answer_gets_the_negative_reply` covers
both requests; `MockController` records the opcodes it executes for it.
