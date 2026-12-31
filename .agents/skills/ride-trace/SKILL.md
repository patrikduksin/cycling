---
name: ride-trace
description: Turn a rider's account of a ride problem into the moment in the ride trace, a simulator replay of it with screenshots, the owner and rule that decided what the rider saw, and a regression test; or find the task or radio that drains the battery. Use when a rider describes something that went wrong during a ride, when the battery runs down faster than it should, when handed a `.trace` file, or when a replay diverges.
---

# Ride trace

The C606 and the simulator record every power-on session as a
trace: each input VANA read (buttons, ANT and BLE sensors, GPS, barometer,
battery, commands, the phone server, the buzzer and power control) and a thin
**seen** layer, what the rider saw and heard (page, toast, ride state, the
main page's readings once a second on the ride pages, each cue note,
warnings, a digest of the whole panel's pixels each time they change). The seen
layer is ground truth for finding the moment; the inputs drive the replay.
Every 5 s (every minute in dark charging standby) the trace
also holds the device's **health** (memory, slowest frame and pass, error
counters, signal) and **activity** (where the CPU time went, per task, and
what drew power); replays read past both. For a battery problem, go to
[Battery drain or a background loop](#battery-drain-or-a-background-loop). The trace holds only
what VANA read: a BLE sensor shows as VANA's link to it and the packets it took,
never as advertisements or anything else on the air, so a sensor that never
appears was never connected, not necessarily absent. Every command below prints
text: start there, and open a PNG only to confirm what the text says. Add
`--json` to any of them, `trace pull` too, for one JSON document to parse
instead. A failure the tool reports, such as bad arguments, a trace that does
not read or a tool that did not build, is `{"error": ...}` with exit status 2;
`cargo dev trace --help` gives each command's fields.

## 1. Get the trace

- From the simulator: traces the tools' tests read live in
  `packages/dev/simulator/tests/traces/`, each a `<name>.trace` and nothing beside
  it; regression fixtures live beside them, one directory each (step 5).
- From the device: the C606 writes each session to
  `traces/<sequence>-<boot>.trace` in the card's STORE volume. Connect it
  over USB and run `cargo dev trace pull` for the newest trace, or
  `cargo dev trace pull <file>` for another; both copy it to
  `.local/traces/<file>`. The pull only reads the device, and `timing`
  says how long its transfer session paused VANA and where the device
  spent that time. A device trace needs nothing beside it: it is a world
  log that holds every byte of media VANA read, each once, so a replay
  takes its media from the trace. The pull then judges the trace on this
  machine, in any trace format, with the twin of the build that recorded
  it, rebuilt from the primary checkout's `.local/builds/<build>/`; through
  `cargo dev device trace pull` the host only copies it. That twin lists the
  marks (`marks`, or `{skipped: why}` when it cannot) and replays the
  trace faithfully, cached by trace and build, reading TERRAIN packs from
  `CYCLING_TERRAIN_PACKS` or the primary checkout's `.local/terrain/`. The
  pull adds `faithful: {ok, ended, exclusions}`, or `{skipped: why}` when
  that build is not archived here, its sources list no faithful mode in
  `packages/dev/simulator/trace-capabilities` (checked before anything is built),
  its twin did not build, or the TERRAIN pack is missing
  (`no TERRAIN pack <sha256>`). Neither skip fails the pull. A divergence, or a replay that leaves the
  recorded world at boot, is a recording bug (`ok: false`), and the pull's
  output leads with it: fix it first.
  A build reads only its own trace format and refuses any other with
  both formats named; read such a trace with the build that recorded it,
  or upgrade it: `cargo dev trace upgrade <trace>...` has the trace tool of
  the recording build `trace dump` it and this checkout's `trace undump`
  re-encode it, beside the original as `<stem>.v<format>.trace`. A record
  this build cannot carry, because its value decodes otherwise here, ends
  the upgraded trace before that record's pass and is named; when it is
  the first record, nothing is written. A build older than `trace dump`
  needs a backport of it (`--patch FILE`), and a format before 6 is
  unreadable.
  When `CYCLING_DEVICE_HOST` is set, the device is on another machine:
  follow the remote device skill; `cargo dev device trace pull` brings
  `.local/` back with the kept pack, so the first pull of a pack copies it
  across. Keep device traces under `.local/` and never commit them: they
  record the rider's location.
- What a replay of a device trace reads beside the trace: the
  terrain pack's data, which the trace holds only digests of. The header
  names the pack by its SHA-256, and the replay finds the pack file in
  `.local/terrain/` of the primary checkout (`CYCLING_TERRAIN_PACKS` names
  another directory). Without that file the replay stops and names the
  pack. The replay's report lists the reads it served by digest.
- What a device trace holds: the C606 redacts secrets as it records (each
  `WIFI CONFIG` password, the phone session's token and Wi-Fi password), and
  a replay runs on placeholders. The file ends with the pass before VANA
  asked to turn off, or at its last sync (5 s at most) when power was cut.
  A session the companion started for charging records its standby while
  the card stays closed; once the standby screen is dark, a pass is
  recorded only when the startup or power status changes. Warnings
  in a device trace include driver lines that a replay never logs, and
  replays ignore them.

A replay starts from blank flash at the header's power-on number, with the
card the trace's volume table describes; every byte VANA reads comes from the
trace.

Done when `cargo dev trace summary <trace>` prints a header line, not an error.

## 2. Read the summary

`cargo dev trace summary <trace>` opens with the build, then the sensor
silences: each sensor's last packet before a pause of over 3 s and its first
after (`power#1234 silent 03:06.010-03:31.260 (25.2s)`). Then the session as
spans and events, one line each, in time order: rides with their recording
and paused stretches, page visits, toasts, sensor links
(`ant power#1234 connected stale`) and silences, GPS fix, companion start-up,
laps, warnings, storage, gaps and commands. A ride counts the warnings logged
in it (`warnings=1`), and a warning names what changed in the same pass
(`(same pass: ride ended saved, page summary began)`). VANA's warnings about
saving or reading media are `storage` events. A page span says what brought
the page up and which of the shown readings it draws:
`page ride/lap ... cause="after button BottomLeft code 1" shows=none`. The
cause is the input or command in the pass the page changed in, the ride state
that changed with it (`with ride auto_paused`), a toast, `at power-on`, or
`by itself`: VANA's own rule, such as the climb page coming up on a climb. A
press a diagnostic harness made (`cargo dev screenshot --press`, harness
recipes) reads `after synthetic button BottomLeft code 1`.

Every line opens with two clocks: `03:10.000 ride 02:47` is session time
(mm:ss.mmm since power-on) and ride time (mm:ss of recording; it stops while
paused, `--:--` outside a ride). Ride time follows the ride time VANA
showed, so it carries on when a card failure moves the ride to internal
flash. A rider's "40 minutes in" is ride time:
`r40:00`. Time options take `40:00`, `1:02:03`, `90s`, `40m`, `2500ms`, with a
leading `r` for ride time.

Done when you have named the window the rider's account points at, as two
times, and the spans that overlap it.

## 3. Find the moment

Look for what the rider described in the seen layer, then for the input that
explains it:

| The rider said | Query |
| --- | --- |
| the rider marked it (MOVE held 1.5 s) | `find <trace> mark`: each mark names when MOVE went down and the page shown before; `cargo dev trace pull` lists them on stderr after its JSON |
| a reading showed dashes | `cargo dev trace find <trace> power=--` (also `hr`, `speed`, `cad`, `dist`, `grade`, `time`; `!=` and `~` work too) |
| a page did or did not come up | `find <trace> page --where climb` |
| a message flashed | `find <trace> toast` |
| the screen changed, a page vanished | `find <trace> page`: each page with its cause; then `find <trace> input` |
| a beep or an alarm | `find <trace> sound`: each note names the cue VANA played it for (`pattern 22: radar approach`) |
| a sensor dropped | the summary's silences line; `find <trace> stale`, `find <trace> ant` |
| something about saving | `find <trace> storage` |
| it froze or stuttered | `find <trace> gap` |
| anything else | `find <trace> <text>` (any text, case ignored); `find <trace> log,storage` for warnings |

A field query answers with stretches (`stretch until 03:32.000 (22.0s)`), the
others with entries. Then read the window:
`cargo dev trace timeline <trace> --from T --to T`. It hides bulky kinds (ANT and
BLE packets, ANT requests, entropy) and entries that only repeat their source;
`--kinds all --all` shows everything, `--kinds seen` or `--kinds ant,shown`
narrows it. `phone`, `power`, `display` and `buzzer` show the phone access
point and server, power control, the backlight and the buzzer; a
`WIFI CONFIG` command shows without its password and a phone request without
its session token (`t=(not shown)`). ANT+ packets read as words (`power#1234 power 200 W, cadence
86 rpm (event 60)`, heart rate, cadence and wheel rates, radar targets);
`--hex` adds the bytes.

Two checks before you trust a reading or a page change:

- **Could the rider see it?** VANA emits a `shown` line once a second on
  every ride page (main, climb, map, back, stats, lap and paused), and it
  always holds the main page's readings, whatever page was up. Its values are
  the readings the page's numbers show, never glided, with power as the 3 s
  average. A reading reaches the screen on the next frame, so confirm a
  borderline one in `screens.txt`. A page line's `shows` lists what that page
  draws (`ride/climb` power,hr,grade; `ride/map` dist; `ride/lap` none), so
  `hr=--` while the rider was on `ride/lap` is a gap in the data the rider
  never saw. The main page's lower pair is the rider's choice; the tool
  assumes the default, cad and dist.
- **A press or a rule?** A page change `by itself` is VANA's rule. A run of
  `after button ...` changes a second or two apart is the rider paging: two
  presses of BottomLeft step two pages (ride/lap, ride/climb, ride/map). The
  climb page comes up and goes back by itself only until the rider pages
  during the climb; then the page stays where they put it. "The page
  vanished" is often that.

Each note names the cue VANA played it for and its place in that cue
(`pattern 0: still paused (2 of 3)`). A cue with fewer notes heard than its
count was cut short by a later cue or the end of the trace. A pattern with no
cue was not VANA's, such as a console `SOUND PLAY`.

Done when you can write one sentence of the form "at `<session> ride <ride>`
the rider saw X, and the inputs then were Y". When Y explains X (the meter
fell silent, so power showed dashes), VANA did what it should: say so, and
write a test only for what VANA got wrong.

## 4. Replay the window

`cargo dev replay <trace> --from T --to T [--every 1s] [--video]` replays the
session from power-on, records from `--from`, and prints the absolute path of
each artifact. They land in `.local/replay/<trace name>-<from>/` in the
checkout you ran it from (`--out DIR` puts them elsewhere); a rerun with the
same trace and `--from` replaces them. A directory is replaced only when a
replay or scenario wrote it (it holds `.simulator-output`) or it is empty;
any other `--out` is refused, so a mistyped path never loses files. Read them in this order:

- `screens.txt`: the screen's text at each screenshot, one line each.
- `divergence.txt`: where the replay parted from the recording inside the
  window, with one total for before it. Each count has a meaning:
  `rider-visible` (the rider would have seen something else), `broken`
  (VANA panicked or broke an invariant), `replay fault` (the build left the
  recorded world, or the trace is damaged), `modelled` (`--model` answered
  where the trace held nothing), `call-level` (VANA asked differently) or
  `redacted`. The `seen` line says what the rider saw; the `verdict` line
  says whether the mode's verdict holds, and a replay whose verdict fails
  exits 1.
- `timeline.txt`: what the recording saw in the window, at its own times; the
  PNGs and `video.mp4` carry the same captions.
- `replayed.trace`: the replay's own trace; `cargo dev trace timeline` reads it,
  to compare with the recording line by line.

A trace names the build that recorded it (the
summary's `build`): a hash of what built it, uncommitted changes included.
The build archives what it hashed in the primary checkout's
`.local/builds/<hash>/` on the machine that built it, and keeps it. An unstamped trace
names `unknown`. A device build hashes its whole tree. A
simulator build hashes only `packages/firmware`, `packages/dev/simulator`, the
vendored `trouble-host` manifest, `patches`, `.cargo` and the Cargo files, with its features and toolchain, so
an edit anywhere else keeps its hash.

Every replay runs the same twin: each call VANA makes is answered from the
trace's world records, and media from the twin's model of them. A read is
served from the bytes the trace holds, whenever VANA makes it, so a build
that caches or reorders reads replays; a write is the twin's own, so a build
that writes something else reads back what it wrote, never the device's
bytes. The replay stops where the build leaves the recorded world: a request
or take the trace holds no answer for, a recorded call the build never made
in its pass, or media the trace does not hold. The stop names the session
time and what was asked, as `left the recorded world at 12:30.250: unknown
media Bulk 4096+1`.

The mode is only the verdict. The default, `--mode auto`, picks `faithful`
when this build recorded the trace, or when the two archived builds name the
same sources and VANA features, as a device build and a simulator build of
one tree do. Otherwise it picks `changed`. The `mode` line says which and
why; `cargo dev build-hash relate <hash> <hash>` prints the same relation.

- `faithful` expects the build that recorded the trace. Anything it records
  otherwise than the trace did, a world record or a panel digest, is a
  recording bug, and the verdict fails. To replay an older trace faithfully,
  rebuild its tree: check out the commit in `.local/builds/<build>/commit`,
  then apply the `diff.patch` beside it, if there is one, with `git apply
  --binary`. A frame sends only the rows that changed, but the digest
  (`Panel`) is of the whole panel, so a frame the device sent whole, such
  as one a capture asked for, still matches.
- `changed` runs this checkout's build. It fails only on a stop, a panic or
  a broken invariant. The first difference in what it recorded again is
  what the change did, and "re-recorded the trace byte for byte" shows that
  a refactor changed nothing.
- `--model` goes on past each stop on a branch labelled with its kind: the
  nearest recorded answer of the same call (`Modelled`), a recorded call
  dropped with what it observed kept (`NotRequested`), or the nearest
  recorded bytes, erased where none exist (`Unrecorded`). Every later pass
  is on the branch, and a replay that branched fails.

To ask what one input changes, `cargo dev replay <trace> --set
T:<kind>[#n]=drop|<hex>` replays the trace as recorded and as altered, both
`changed` with `--model`. The kind is the one `trace timeline` prints, such
as `ant.request`; a method as a stop names it, such as `Ant::request`,
also works. The set alters the n-th record of that kind in the first pass at
or after T that holds it, and the output prints that pass. To ask what a
change of VANA did, `cargo dev replay <trace> --against <rev>` replays under
this checkout and under `<rev>`; a rev whose sources lack `changed` is
refused before it builds. Both print where the two replays part, as
`cargo dev trace diff <a.trace> <b.trace>` does for any two traces: the first
seen entry, the first frame (the panel's digest) and the first world record
that differ, each at its pass. When either trace replaced the phone page's
credentials, that page's frames are left out and the diff says how many.

A replay says what it proved: the media records and the settings records
that matched, and what it left out (redacted frames, the terrain pack read
by digest, and anything after records the device lost). A device trace keeps its
secrets redacted, so the phone page, which draws the session's network name,
password and code, draws other pixels. A replay counts these frames
as `redacted`, never as the first divergence, so a later difference still
shows as first. Read what the replay left out before you call a divergence a
replay fault.

Done when the screenshot at the moment shows what the rider described, or
`divergence.txt` explains why it does not.

## 5. Ask why

`cargo dev trace why <trace> --at T` names what decided the moment: which
owner chose what the rider saw, by which rule, from which operands, and which
of its fields changed. It replays the session from power-on to one second
past T, in the mode `replay` would pick, and prints the mode and verdict
lines as `replay` does. Then it prints, pass by pass, the ten seconds before
T and the second after it:

```text
01:01.260 ride 00:40  toast.lap  lap=1 time_ms=39500
01:01.260 ride 00:40  cue.started  cue=Lap notes=1
```

- A decision line is `<tag>  name=value ...`. The tag is `<owner>.<rule>`,
  noted where the owner made the decision; the operands are the values the
  rule read. The owner is the one its deltas name, so each recorder decides
  as `recorder_internal` or `recorder_bulk`. A decision re-made each pass from the same operands is one
  line, at the pass it was first made.
- A delta line is `Δ <owner>.<field>  old -> new`: a field of the owner's
  state that the pass changed, as its `Debug` text. A buffer reads as its
  length and a digest of its items, and `(not shown)` marks a field the
  owner showed on one side only. Each delta is told against the state just
  before the window's first pass, so a window of one pass shows what that
  pass changed. A field that changes in
  more than three passes of the window, such as a clock, is one line at its
  first change, `changed in N passes: first -> last`; `--deltas all` prints
  every change. The text clips a value at 96 characters; `--json` keeps it
  whole.
- `in force at T` lists each tag's latest decision at or before T, however
  long before, grouped by owner with the owner's latest last. Start there:
  the last decision of the owner that drew the thing the rider described is
  the rule that drew it.

`--before` and `--after` widen the window, `--owner follow` keeps one
owner's tags and deltas (comma-separated for several), and `--limit N|all`
caps the window's entries, keeping those nearest T; the default 120 holds
the text near 200 lines and 32 KB. On a two-hour trace (150,000 passes) it
answers in about 4 s with the cached tool, nearly all of it the replay up to
the window, as long as `replay` of the same window takes. `--json` gives the
same entries with their moments, as `cargo dev trace --help` lists: a field
that changed in more than three passes is kind `churn`, with `first`, `last`
and `passes`.

Done when you can name the owner, the rule and the operands behind what the
rider saw, and the field that changed it.

## 6. Write the regression test

1. Cut a fixture at the moment:
   `cargo dev trace cut <trace> --to T --expect <field>=<value> [--name NAME]`.
   A fixture is a directory: `slice.trace`, the trace from power-on to its
   last pass at or before T, and `expect.toml`, what the rider should have
   seen then. `--expect` takes `power!=--`, `power=230`, `page=ride/climb`
   or `toast~SAVED`, several joined with commas, for a reading (`time`,
   `speed`, `power`, `hr`, `cad`, `dist`, `grade`) or `page`, `toast` or
   `ride`. `--check rides decode` (or `no garbage sample`) judges the
   replayed internal flash instead. `--keep` names the rest of the moment,
   what held and must go on holding (`--keep speed=45.0,hr=160`), so a
   shrink cannot keep the failure by another cause, such as a silent
   sensor. The cut replays the slice as a changed build and refuses unless
   every expectation fails and every keep holds, so the fixture is red
   while the bug is there.
2. Where it lands: a simulator trace that holds no secret gives
   `packages/dev/simulator/tests/traces/<name>/`, to commit. A device trace, or
   one holding a secret, gives the primary checkout's
   `.local/fixtures/<name>/`, which is never committed: it records where
   the rider rode. `--name` is one plain name, and a private fixture's
   `--out` is refused unless git ignores it there. `every_fixture_replays_to_what_the_rider_should_have_seen`
   in `packages/dev/simulator/tests/replays/fixtures.rs` runs both and prints how many
   private fixtures it ran. A private fixture that no longer replays to its
   moment, because the build asks otherwise now, is printed, not failed.
3. Shrink it: `cargo dev trace shrink <fixture dir> [--budget 60s]` removes
   what the failure does not need while every expectation still fails:
   first the outputs no replay reads (pages, frames, health), then whole
   passes and commands, then single input records. Each step that still
   fails rewrites the fixture, so a shrink cut short keeps its best. It
   prints the sizes before and after, and per level whether it ended
   1-minimal.
4. Turn it into a committed scenario:
   `cargo dev trace cut --scenario <fixture dir> --synthetic-course --name NAME`
   lifts the slice to a fuzz plan (the sensors it heard, presses and holds,
   ride commands, ride values from the ANT pages and GPS speed, dropouts,
   GPS fix changes), runs it in the simulator from power-on, and prints the
   Rust test that does the same and asserts the fixture's expectation and
   keeps at its end. It is refused unless the expectation fails in that
   run; then the fixture stays a fixture. Without `--synthetic-course` the
   test rides the recorded track and is private; with it, a flat course of
   the same length at a made-up place. Read the remaining inputs before
   committing it: `--json` gives `left_out`, what the lift left out, and
   `private`. A committed fixture is replayed by the `replays` test; paste
   the printed test into a `packages/dev/simulator/tests/ride_scenarios/` file only
   for a fixture that must stay private.
5. Fix VANA; the fixture and the scenario go green.

Done when the fixture or scenario is red before the fix and green after it.

## Battery drain or a background loop

Use this when the battery ran down faster than it should, the device was
warm, or it drained while dark. A trace cannot measure current: it says what
kept the CPU and the radios busy, and a USB power meter on the bench says
what that costs in each device state.

1. Get the trace of that session (step 1).
2. Run `cargo dev trace summary <trace>` and read three blocks:
   - `activity by device state`: for each state (home idle, riding, paused,
     screen off, charging standby) and each core that ran (`radio core`,
     `app core`), executor wakeups and timer interrupts a second, and the
     share of that core awake in the executor, in the radio drivers and idle
     (the core waiting for an interrupt). Then one line per
     task: `task gps: home idle 100/s 0.4%, screen off 100/s 0.3%`.
   - `battery flags`: a task that wakes 10 times a second or more, or takes
     1% of the CPU or more, while the screen is dark; the radio drivers over
     1% of a core while dark; a falling heap; an error counter that rose; passes over
     100 ms.
   - `health`: memory, the slowest pass, frame and card write, error
     counters, the spool's fullest point and the signal range.
3. Read the window: `cargo dev trace timeline <trace> --kinds activity,health,power,display,ride --from T --to T`.
   Follow one task with `cargo dev trace find <trace> activity --where gps`.
   `cargo dev trace otlp` exports the same values as metrics, one series per
   task.
4. Check each number before you blame a task:
   - A task's time includes the interrupts and radio threads that ran during
     its poll. The radio drivers' time includes the interrupts they took.
   - `counting` is what the hooks themselves cost, estimated from the
     startup log's `hook_cycles=`. Subtract it first.
   - A simulator trace counts its passes as task `console` (every 10 ms
     while something needs passes, up to 50 ms apart on a still page or a
     recording ride, every 200 ms in dark charging standby) and has no CPU times, memory or
     signal. Use it to test the tools, never to judge the battery.
   - These tasks wake on a timer: `console` 5 ms after a pass while
     something needs passes (a finger, a sheet, a cue, storage work, a host
     on the terminal), up to 50 ms after one on a still page or a recording
     ride, sooner for its next frame (a new ride number, or a gauge or radar
     marker gliding onto another pixel, at most every 40 ms), a
     button or touch, or a radar page, and every 200 ms in dark charging
     standby;
     `io`, `gps` and `power` every 10 ms in every state. `io` reads the
     touch panel only while the panel is lit. `ble` wakes once a second
     while a sensor is connected, and `wifi` every 5 s while the station is
     associated. They show up as flags while the screen is dark until they
     wait on an event instead.
5. Find the code. `main` and `console` are in `packages/firmware/c606/src/main.rs`;
   VANA picks the `console` rest after each pass in
   `packages/firmware/vana/src/app/pace.rs`.
   `power`, `gps` and `io` are in `packages/firmware/c606/src/capabilities/` (`power.rs`,
   `positioning.rs`, `io.rs`). `ble` is in `drivers/bluetooth.rs`. `wifi`,
   `wifi.station`, `wifi.ap`, `wifi.verify`, `time` and `dhcp` are in
   `drivers/wifi.rs`, and `http` is in `drivers/http.rs`. `task` is a task
   spawned without a name in `packages/firmware/c606/src/activity.rs`. Change the loop
   to wait on an event, or to wake less often while the screen is dark. Then
   record a new session in the same state and compare its line with the old
   one.

Done when you can name the task or radio that kept the CPU awake in the
drained state, with its wakeups a second and CPU share, and the code that
wakes it.

## Reference

- `cargo dev trace --help` lists every command, kind and option, and the
  fields of each `--json` document.
- `cargo dev trace` and `cargo dev replay` run the trace tool built for the
  checkout's commit, kept in the primary checkout's `.local/tools/trace/`
  for every worktree. The first query after a commit builds it, which takes
  a minute; later ones answer a two-hour trace in under a second. A checkout
  with uncommitted changes to the files that build VANA builds its own tree
  each time, as `cargo run` would.
- `cargo dev trace otlp <trace> --out <file>` writes OTLP/JSON (a traces and a
  metrics request, one per line) for an OpenTelemetry viewer; the collector's
  `otlpjsonfile` receiver reads it.
- Simulator fixtures come from scenarios in `packages/dev/simulator/tests/replays/trace_tools.rs`;
  refresh them after VANA changes what it reads or shows:
  `cargo test -p shell-simulator --test replays trace_tools -- --ignored`.
