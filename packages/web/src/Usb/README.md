# Remote USB

cycling.computer and the `cycling remote` USB bridge. A visitor plugs a device
into Chrome or Edge at https://cycling.computer and reads a code to a
developer. The developer's agent runs `cycling remote <code>` and gets that
device as a local serial port for console tools and as a flasher for the
firmware tasks, so `cargo dev terminal`, `cargo dev logs`, `cycling backup` and
`cycling flash` run as if it were plugged in here. The page runs the chip's
ROM conversation itself (esptool-js), one relay round trip per device verb.
The design and its decisions are in [DESIGN.md](DESIGN.md).

| Path                  | Owns                                                                               |
| --------------------- | ---------------------------------------------------------------------------------- |
| `protocol`            | The wire contract: codes, keys, messages, device ops, frame codecs                 |
| `relay`               | Cloudflare Worker and Session Durable Object at relay.cycling.computer             |
| `site`                | The visitor page (Effect UI): Web Serial bridge, update mode, WebUSB describe-only |
| `flasher`             | esptool-js as Effect, and the ROM simulator its tests and the e2e run against      |
| `packages/dev/remote` | The bridge `cycling remote` runs: pty, device socket, lease flasher                |
| `../Sync`             | Cloudflare Worker and R2 bucket at sync.cycling.computer: rides, traces, workout   |
| `alchemy.run.ts`      | The one Alchemy stack that deploys relay, site and sync                            |

## Use a visitor's device

```console
$ cycling remote 7KQM-4XP2
$ cycling remote 7KQM-4XP2 -- cargo dev terminal INFO
$ cycling remote 7KQM-4XP2 -- cycling backup
$ cycling remote 7KQM-4XP2 -- cycling flash
$ cycling remote 7KQM-4XP2 -- cycling flasher info
```

- Without `--`, the bridge prints `CYCLING_PORT` (a pty) and
  `CYCLING_FLASHER` (the device socket) and stays up until the visitor
  disconnects. Export both in another shell and use any device task.
- With `-- <command>`, it waits for the visitor's port to open, runs the
  command with both variables set, mirrors its exit code and tears down. This
  is the form for agents.
- The firmware tasks (`cycling backup`, `flash`, `rollback`, `stock` and the
  rest) reach the chip through `CYCLING_FLASHER` when their port is the
  bridged `CYCLING_PORT`: devtools' `PageFlasher` asks the agent, the agent
  asks the page, and the page runs the op in esptool-js next to the chip. The
  page shows the visitor that their device is in update mode, what is being
  read or written, and asks once per session before the first write. Only
  Device's verbs exist (enter, read, write, verify, reboot); arbitrary
  `python -m esptool` commands do not work through the page. None of this has
  run against a real device yet: the first hardware session needs Patrik
  present.
- The page takes any chip family esptool-js detects (ESP8266, ESP32 and every
  ESP32-S, -C, -H, -P and -E part it names), on its own USB or behind a
  USB-UART bridge (CP210x, CH340, FTDI), and reboots it the way python esptool
  does for that family and port.
- `cycling flasher info|read ADDR SIZE PATH|verify ADDR PATH|reboot` runs the
  same verbs on any such chip, here (esptool, `--chip auto`, `--port` for a
  device other than the C606) or through the page. `info` prints the chip as
  JSON with an opaque `device_id` (a keyed hash) in place of the MAC; `read` writes only under
  `.local`; there is no write verb. Each verb ends with a reboot into the app.
- A stranger's device cannot be backed up or flashed by the `cycling` flows
  yet: `.local/device` holds one device's private state. Per-device state is
  its own follow-up.
- Exit codes: 0 the session ended, 2 bad code or token, 3 relay unreachable,
  4 unsupported protocol version, 5 the visitor's port did not open; in `--`
  mode, the command's own code.
- The token is read from `.local/bridge/token` in the main checkout (or
  `CYCLING_REMOTE_TOKEN`). Session files live in `.local/bridge/<CODE>/` and
  are removed on exit. `CYCLING_REMOTE_RELAY` overrides the relay URL.

Device tasks still take the main checkout's `.local/usb.lock` when they open
`CYCLING_PORT`, so a remote task and a local one never run at once.

## Develop

From the repository root in `nix develop .#python`, run `bun install --frozen-lockfile`
and `bun run check`. The [web guide](../../README.md) covers the whole stack.

- `sh packages/web/test/offline.sh` tests the real relay, agent and sync Worker with local providers, a temporary home and loopback networking only.
- `sh packages/dev/remote/test/e2e-page.sh` adds headless Chromium and a simulated ROM. Set `E2E_BENCH_MIB=4` to time a 4 MiB read.
- `bun packages/web/src/Usb/flasher/test/read-bench.ts` measures reads through the flasher alone.
- `VITE_RELAY_URL=ws://localhost:1337 bun vite packages/web/src/Usb/site` runs the page alone. Append `?fake` for the simulated device.
