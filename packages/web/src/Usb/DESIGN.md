# Remote USB bridge: design

A visitor plugs a device into Chrome on https://cycling.computer/connect. A developer's
agent runs `cycling remote <code>` and gets that device as a local serial port
for console tools and as a flasher for the firmware tasks, so `cargo dev terminal`,
`cargo dev logs`, `cycling backup` and `cycling flash` use the visitor’s device.

## Constraints

- Most devtools open the port with `os.open` plus `termios`
  (`terminal/usb.py` `open_no_reset`), so the agent needs a pty.
- The ROM's and stub's timeouts were written for USB: the 8.4 s bootloader
  watchdog, the 0.2 s wait for the stub's `OHAI`, the 15 ms watchdog-reset
  reply. Python esptool over a 0.35 s relay round trip misses all three
  (#345), so the ROM conversation runs in the page, next to the chip, in
  esptool-js. One relay round trip per `Device` verb crosses the wire.
- The byte stream is fully transparent: JSON lines, `C6VQ` frames, SLIP.
- Every chip reset re-enumerates USB. The browser must reacquire the granted
  port with no gesture, and the agent's endpoints stay up across the gap.
- No MAC or serial number reaches the server, the UI or a log. The C606's USB
  serial string is its MAC. The one exception is the authenticated agent:
  `Entered{chip}` carries the eFuse MAC to it, because devtools checks backups
  against the device's identity. The relay forwards that frame and stores
  nothing of it; the page never puts it in its Model or view.

## Modules

The site and relay share the wire schemas in `protocol/` with the developer
agent in `packages/dev/remote`. Only the site imports the browser flasher.
The flasher owns the ROM session independently of the relay. The agent
exposes a local port and a device socket for the Python flashing operations.

## Wire protocol (packages/web/src/Usb/protocol)

- One WebSocket per role: `/v3/browser/<code>` and `/v3/agent/<code>`. The path
  and the `cycling.v3` subprotocol carry the major version; older clients are
  refused with `unsupportedVersion`.
- Binary message: a channel byte, then its payload, at most 16 KiB in all.
  `0x00 | device bytes` is the console (what the pty sees). `0x01 | id u32 LE |
  offset u32 LE | bytes` is one op's bulk data (a write payload from the agent,
  read data from the browser), in 15 KiB chunks from `opDataFrames`. A frame's
  meaning never depends on a mode the two ends learn at different times. The
  relay checks only the size. Text message: one JSON control object from the
  sender's union, decoded strictly (`onExcessProperty: "error"`).
- One ordered socket per role, relayed in order, so a `PortChanged Lost` is
  never reordered against the bytes around it.
- Coalescing, both clients: flush at 4 KiB or 10 ms (`coalesceBytes`).
- Keepalive: clients send `ping`; the relay answers `pong` by auto-response
  without waking the Durable Object.
- Credentials ride in `Sec-WebSocket-Protocol`, because browsers cannot set
  headers: `cycling.v3, auth.<token>` for the agent and `cycling.v3, own.<key>`
  for the browser. The relay echoes only `cycling.v3`.
- Admission failures are delivered as accept-then-close with an application
  close code (`CloseCode`), because a browser cannot read the HTTP status of a
  refused upgrade.
- Messages. Browser: `DeviceAnnounced`, `PortChanged`, `OpProgress{id, done,
  total}`, `OpResult{id, outcome}`, `Bye`. Agent: `Op{id, op}`. Relay:
  `Welcome{role, snapshot}`, `PeerPresence`. Each client decodes the union of
  what it may receive, so a wrong-direction message fails at the boundary.
- Ops (`ops.ts`) are Device's verbs, each under a `Lease` the agent mints:
  `Enter`, `Read{region}`, `Write{region, md5}`, `Digest{region}`, `Reboot`,
  `Release`. There is no eFuse op, no erase, no register access and no line
  toggling, so none can be asked of a visitor's device. `Region` is checked
  against the 16 MiB flash at decode on every end, and on the page against the
  flash size the chip reports (`pastFlash`). Any family esptool-js detects is
  entered; `unsupportedChip` is left for a flash that does not report its
  size. Outcomes: `Entered{chip}`, `Read{md5}`, `Written{md5}`,
  `Digest{md5}`, `Rebooting`, `Released`, `Failed{reason, detail}`; `detail`
  is esptool-js's words with MAC-shaped text redacted, at most 200
  characters. `chip` is the MAC, the family (`ChipFamily`, esptool-js's
  `CHIP_NAME`s), model, revision, features, crystal MHz, the flash's JEDEC
  manufacturer, device and size, the port's USB ids (or null), and
  `security`: `Known{secureBoot, flashEncryption}` or `Unknown` where the ROM
  has no GET_SECURITY_INFO (ESP8266, ESP32). `PortState` gains `Flashing`: the page's
  flasher holds the port and no console bytes flow.
- Liveness instead of timeouts: the page sends `OpProgress` at least once a
  second while an op runs; the agent fails an op `stalled` after 20 s with
  neither progress nor a result. No constant is tuned to a round trip.
- A session's end is its close code: `visitorDisconnected` 4000,
  `visitorGone` 4001, `expired` 4408, named after the `EndReason`.
  `closeMeaning(code)` is the one reading of every code for both clients:
  `Transient | Ended | Replaced | Refused | Remint`.
- `Device` is `serial{vendorId, productId}` or `usb{descriptor}`. No schema has
  a serial-number field, and strict decoding refuses one instead of dropping it.

## Session (packages/web/src/Usb/relay)

- Codes are 8 Crockford characters (40 bits) minted by the browser, together
  with a 128-bit owner key. The code addresses one Durable Object and pairs two
  humans; it authorizes nothing. The first claim stores `sha256(ownerKey)`; a
  claimant with another key gets `codeInUse` and the browser mints a new code.
- The Worker checks the path, the code, the version, the browser's Origin and
  per-IP rate limit, and the agent token (constant-time compare), before the
  Durable Object is touched. Agents cannot create sessions.
- Durable state is one record (`Open | Paired`, owner-key hash, times, device,
  port), the alarm and the WebSocket tags. Presence is derived from the tagged
  sockets. Nothing lives in memory, so a hibernation wake needs no rehydration.
- A second socket of the same role closes the older one with `replaced`, so an
  agent restart or a page reload is idempotent.
- TTLs: open 15 min, paired sliding 2 h, hard cap 6 h, browser grace 5 min.
  Expiry is one idempotent alarm.
- The decision logic is a pure `decide` function; the Durable Object
  interprets its effects.

## Agent (packages/dev/remote)

```
RelayClient (socket, token, capped redial)
  -> Remote.attach(code): RemotePort     epochs, port up/down, op ids and their answers
       -> pty door       Bun.Terminal, CYCLING_PORT = <dir>/<CODE>/port
       -> device socket  CYCLING_FLASHER = <dir>/<CODE>/device.sock -> leaseFlasher
```

- The pty is `Bun.Terminal` in-process. The bridge holds the slave open, so a
  tool closing the pty never hangs it up. The backlog toward the pty is a
  bounded dropping queue, so a pty with no reader never stalls the relay.
- While the port is down or `Flashing`, writes are dropped and counted; a pty
  cannot report EIO on demand, and the tools already tolerate gaps. The pty
  never sees SLIP.
- The device socket speaks JSON lines, one request then one reply:
  `enter`, `read{address, size, path}`, `write{address, path}`,
  `verify{address, path}`, `digest{address, size}`, `reboot{seconds, path}`. Paths are absolute files
  on this machine; the socket lives in the 0700 session directory. One
  connection is one lease, released (`Op Release`) when the connection closes,
  so a Python process that exits, crashes or is killed gives the device back.
  A second connection while one is open is answered `busy`; one that arrives
  while a closed connection's lease is still being released waits for it.
- `leaseFlasher` owns integrity and retries. A write announces the file's MD5
  before its bytes and accepts only the chip's matching digest; a read is
  accepted only when its frames are contiguous and the file's MD5 is the
  chip's. Every op but Reboot is idempotent under one lease and is tried up
  to three more times, each once the visitor is reachable again (at most
  30 s). An op whose answer never came (a relay drop, 20 s of silence) is
  resent under its own request id, which the page joins while the op runs or
  answers again once it is done, so a long write is never run twice or
  queued behind itself. One whose answer was unusable (broken read data,
  `transferGap`, `payloadMismatch`, `digestMismatch`) is tried again under a
  new id. One stderr line per op, never the MAC.
- Reboot subscribes to the console before it asks, waits up to 10 s for the
  port to be Open again, then copies `seconds` of console output into the
  file Python named, which is how `Device.reboot`'s boot capture works here.
- `cycling remote <code> -- <cmd>` runs one command with both variables set,
  mirrors its exit code and tears everything down.

## Site (packages/web/src/Usb/site)

- One `Page` union: `Unsupported | Idle | Choosing | Live | Ended`, with `Relay`
  and `Port` sub-unions inside `Live`.
- Bytes never pass through `update`. Two scoped subscriptions (serial port, relay
  socket) are keyed on the Model, and an `attempt` counter in the key re-keys
  them for reacquire and redial. Two Subscriptions carry bytes: device to relay
  (needs both up) and relay to device plus control (needs the relay only).
  The monitor receives one `Traffic` message per 100 ms batch.
- `requestPort` is the first action of the click's Command (user activation).
- A reload resumes from `sessionStorage` with no gesture, because the port
  grant persists.
- One port subscription, one owner. Its requirement is
  `Console{identity, baud, attempt}` or `Flasher{identity, attempt, entry}`;
  switching is a re-key, and Effect UI closes the old resource's scope before it
  acquires the new one, so the console's reader is gone and the port closed
  before esptool-js's Transport opens it. Acquiring the flasher is
  `serial.granted` (the picked SerialPort, closed, waiting like reacquire)
  then `flasher.open`, then the device's own partition table and otadata.
- The hold is a port phase: `Entering{lease, entry}` and `Flashing{lease,
  entry, layout, answered}` sit beside `Open`, `Reacquiring` and `Failed`, so
  a hold on a failed port cannot be represented. `holder.ts` is the op table
  as pure functions, and it is the only place that answers an op, so every op
  gets exactly one `OpResult` (a resend of it joins it or gets that answer
  again from `answered`). The table is its doc comment. `headState` is the one
  reading of the hold (Entering, Running, AwaitingConsent, Idle) for the
  runner, the heartbeats, the hold's expiry, the update panel and the
  visitor's buttons.
- One exit path. The flasher session's scope finalizer (in
  `flasher/Flasher.ts`) is the only way from the flasher back to the console:
  unless a Reboot already reset the chip, it waits for the abandoned
  esptool-js call to settle (a write stops at its next block, a read piece
  takes about 2 s), then sends python esptool's watchdog reset, and closes
  the port. The session runs one esptool-js call at a time, so the reset
  never interleaves with the abandoned call; if that call has not settled in
  30 s the reset is skipped, not raced. Release, the visitor's Restart
  device, a failed op and an expired hold are all "back to the console" in
  the Model; the re-key does the rest, so a stranger's device is not left in
  download mode.
- The op runner (`flasher/run.ts`) is a Subscription keyed on the head op. It
  puts `OpData` and progress on the relay itself and hands `update` redacted
  Messages. `Entered{chip}` is sent by a Command that reads `session.chip`
  from the port handle, so the MAC never passes through `update` or the
  Model. Write payloads wait in an inbox outside `update`, checked for holes
  (`transferGap`) and against the announced MD5 (`payloadMismatch`) before
  flash is touched.
- A hold never ends under a running op. `holdExpiry` gives the device back
  30 s after the agent left (or the page lost the relay) once nothing runs,
  and after 2 min of an idle hold with the agent present, which is how a
  Release lost on the way still returns the device to its app. Meanwhile an
  `Enter` with the same lease re-answers without a reset.
- The visitor sees an update-mode panel in the device's own partition names,
  the last 20 ops, Restart device while update mode is idle, a Disconnect
  that asks first during a write (worded by what the write overlaps), and one
  consent card before the first write of the session. Allow lasts the
  session (`StoredSession.writesAllowed`).

## Tradeoffs accepted

- A custom framing (channel-byte binary plus JSON text) instead of base64
  envelopes.
- No replay across a relay drop: bytes in flight are lost, and presence and
  `Lost` tell both sides. A stale queue written into a device after a reset is
  worse than a gap.
- esptool-js, not python esptool, talks to the chip through the page. Only
  Device's five verbs exist there: `python -m esptool <anything>` (chip-id,
  read-mac, erase-region, eFuse reads) does not work through the page, by
  design. Adding a verb is a union member, a runner case and a Python method.
- The page holds a whole write payload (at most 16 MiB) before it writes, so
  the relay needs no flow control and a damaged payload never reaches flash.
- The agent token is in `Sec-WebSocket-Protocol`, visible to Cloudflare like
  any header.
- The MAC crosses the relay to the authenticated agent inside `Entered`.
- A 40-bit code; secrecy is the token and the owner key, and rate limits guard
  enumeration.

Rejected: a `socket://` leg (no modem lines, `--before usb-reset` silently does
nothing), python esptool over RFC 2217 through the relay (#345: the ROM's
timeouts cannot survive the round trip; that door is deleted), raw ROM
commands across the relay (a round trip per register), whole jobs on the page
(the policy in firmware.py would need a second copy), a stateful relay with an
in-memory peer map (breaks on hibernation), base64 envelopes, bytes through
`update`, two sockets per role (reordering).
