# Testing through the harness

`cargo dev harness run` runs a named recipe or a JSON scenario on the C606 and
prints one compact JSON line. Runs follow the
[C606 skill](../.agents/skills/c606/SKILL.md), including port selection.

```sh
cargo dev harness run input-screen             # Tap, hold, swipe and buttons, then a frame
cargo dev harness run frames                   # Four frames 250 ms apart
cargo dev harness run --scenario s.json        # Your own steps
```

For a single picture of the panel, use `cargo dev screenshot`. It saves the next
frame the firmware pushes to the panel, after scaling, as a PNG. The command trace
and USB log stay in `.local/screenshots/`.

```sh
cargo dev screenshot shot.png --scale 2        # Nearest-neighbour 2x upscale
cargo dev screenshot shot.png --press bottom-left --press bottom-right
```

`--press` wakes a dimmed screen first, then sends the listed synthetic button
presses in order, waiting `--settle-ms` after each. The JSON summary reports render
time, transfer time and the number of chunk reads. Render time includes copying
the frame into capture memory; STATUS `display_ms` is the latest frame without
that copy.

For responsiveness, `cargo dev latency` times button presses to the end of the next
frame on the C606 and reports the idle frame rate and frame time. A harness press
is scheduled for a due time, so on a still page the pass that takes it starts at
that time, or one pass and 5 ms later when a full still rest ends just before
it. A physical press instead ends the console's rest through the input edge
signal, which `cargo dev latency` does not exercise. The tool sends nothing from
starting a press until it is due and drawn, because terminal traffic keeps the
console at its busy pace. A physical input during the timed presses fails the
run: VANA ignores a press within 350 ms of another, and the hidden press is
timed to an unrelated frame. The default button is bottom-left, which moves the
focus on Home; top-left there opens Turn off.

```sh
cargo dev latency --count 20                         # On Home
cargo dev latency --press bottom-left --count 21     # During a ride: steps through the pages
```

- `HARNESS CAPS` reports supported commands, input controls, geometry and transfer
  limits before a session opens. Capture reports unsupported without PSRAM.
- A `restart` step requires an idle recording state, checked immediately before it.
- Recipes never save preferences or write ride or capture data. Brightness,
  timezone and the idle settings are restored at the end of every run and checked.

## Structured scenarios

Pass a JSON file with `--scenario`. Evidence stays under ignored `.local/`. The
runner holds the USB lock for the whole run, including cleanup, sends each
mutation once, waits for its completion and verifies transfer chunks.

```json
{
  "steps": [
    {"op": "command", "command": "DISPLAY f800"},
    {"op": "input", "gesture": "tap", "x": 30, "y": 30},
    {"op": "capture", "count": 2, "interval_ms": 250},
    {"op": "restart"}
  ]
}
```

| Step | Fields and behavior |
| --- | --- |
| `command` | `command`, optional `expect` key/value assertions. Read-only commands, temporary `DISPLAY`, and `BRIGHTNESS n`. A brightness choice is saved after 2 s like a rider's; the runner restores the original percent at the end, so only an aborted run leaves another brightness. |
| `wait` | Read-only `command`, `equals` conditions, `timeout_s` up to 120. |
| `input` | `gesture`: `tap`, `hold`, `swipe`, `drag` or `button`, with coordinates, `duration_ms`, destination, or button index and `repeat`. Or ordered `events` with `at_ms` and `event`. |
| `capture` | `count` 1..4, `interval_ms`; writes verified, ordered PNGs. |
| `delay` | `seconds` up to 60; renews the session. |
| `restart` | `RESTART`, then waits until the new boot admits work and opens a new session. |

Each input sequence ends with touch released or cancelled. Button events carry the
verified companion meanings, not arbitrary down/up or long holds.

## Results

Standard output has `version`, `run_id`, overall `status`, per-step outcomes,
wall time, protocol request count, the private report path and `cleanup`. The
report adds replies, the build, capabilities and artifact paths. Exit 0 on
`pass`, 1 otherwise. `inconclusive` means a restoration is uncertain: inspect
before retrying a mutation.

## Protocol and pixel capture

Ordinary framing is `CMD request_id command` with one correlated JSON reply.
Harness operations share that scheduling:

```text
HARNESS CAPS
HARNESS OPEN 123 120000
HARNESS SESSION INPUT BEGIN 1
HARNESS SESSION INPUT ADD 1 0 DOWN 30 30
HARNESS SESSION INPUT ADD 1 100 UP
HARNESS SESSION INPUT RUN 1
HARNESS SESSION INPUT STATUS
HARNESS SESSION CAPTURE START 1 250
HARNESS SESSION CAPTURE STATUS
HARNESS SESSION CAPTURE META FRAME
HARNESS SESSION CAPTURE READ FRAME 0 4096
HARNESS SESSION CLOSE
```

- `OPEN` echoes the caller nonce and returns a boot-bound session generation and
  lease; session operations renew it. Old sessions, sequence IDs and frame IDs
  are rejected.
- `ACCEPTED` is queued work; input and capture status establish completion.
- Input sequences have a fixed event bound and device-relative offsets. Results
  report delivery counts, cancellation, losses and maximum lateness. Physical
  input drains first, and physical input loss cancels synthetic holds.
- A capture triggers a real submission of the current fill or shell renderer and
  stores the pixels evaluated for it: identity, RGB565LE geometry, start/end time
  and submission result.
- C606 capture storage uses external RAM; without PSRAM, capture is unavailable.
  Frames stay bounded without a reader, slow readers cannot grow memory or block
  acquisition, and a new capture replaces the retained sequence.
- Chunks carry frame identity, decoded offset/length, encoding and CRC32 of the
  decoded bytes. Payloads are raw bytes or RGB565 runs (little-endian 16-bit count,
  16-bit pixel). The host checks the whole-frame CRC and rejects mixed, incomplete,
  oversized, stale or corrupt data before writing a PNG. Sequences keep actual
  timing and skipped counts.

Extend this through typed operations and capability discovery, not arbitrary
memory/register access or a general service registry.

## What this does not prove

- Screenshots show pixels evaluated for a submission, not what the panel
  displayed, and cannot reconstruct a past screen. Camera frames are the physical
  evidence; a successful camera capture alone does not assess the panel.
- Synthetic input enters the normal shell consumer. It cannot establish switch or
  touch sensing or wake an electrically off device. Physical observations keep
  their own counters.
- The audio fixture verifies laptop capture, not the C606 buzzer. No
  result is calibrated dB SPL, and comparisons are limited while host AGC or
  noise processing is unverified.
- Timing is reported, not promised: scheduling under display or flash work is
  bounded only by discovered limits. Host send/receive times do not tightly bound
  a device reply timestamp, because firmware samples time at loop start before
  blocking display work, and AV launch precedes the first sample by unmeasured
  latency. Treat cross-device timing as unmeasured until calibrated.
- No operation claims host detach or physical VBUS removal.
- The virtual backend does not emulate C606 chips, radio wiring, DMA or physical timing.
- The CLI cannot observe agent tool calls.
