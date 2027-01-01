# Architecture

A reader should be able to predict where behavior lives before searching for it.
The four directories under `packages/` hold the firmware, host tools, phone
companion and web application. Package boundaries
express ownership. They should reduce what a caller needs to understand.

This document explains design intent. Code owns concrete interfaces; Cargo, `cargo t`,
`cargo ci`, `cargo dev` and CI own build and verification mechanics. GitHub issues and PRs own requirements,
decisions and history. Change those authoritative sources instead of copying their
details into this document.

## Where to look

| Path | Owns |
| --- | --- |
| [`packages/firmware/blood`](../packages/firmware/blood/README.md) | The native C606 experiment. The simulator and device bind different Blood services to the same VANA application. Rust remains the release firmware and behavioral reference. |
| `packages/firmware/vana` (`vana`) | The cycling application: its `Runtime`, app preferences, tile composition and screens. |
| `packages/firmware/vana-domain` (`vana-domain`) | VANA's domain: ride state, metrics, recording, recovery, export, courses, workouts, sensor selection and profiles, and the files VANA keeps. |
| `packages/firmware/vana-draw` (`vana-draw`) | VANA's drawing primitives: canvas, chrome, themes, icons, key cues, panel scaling and the panels VANA lays out for. |
| `packages/firmware/c606` (`c606-firmware`) | C606 hardware and the firmware assembled for it. Drivers, wiring, HAL resources, interrupts, DMA, memory placement, startup and board quirks live here. Sanitized device research lives in `research/`. Its `device.toml` declares the model's build, flash layout, owned ranges, panel, buttons, product and fitted parts once; its build script generates the drivers' `fitted` constants from it ([packages/firmware/firmware-build](../packages/firmware/firmware-build/src/manifest.rs)), `cargo dev build` builds from it, and `cargo dev` reads it for flash. |
| `packages/firmware/device-api` (`device-api`) | Hardware-independent capability contracts and the observations needed to use them. |
| `packages/firmware/shell` (`firmware-shell`) | Foreground presentation, physical-input routing, shared rendering, preferences and inactivity policy. |
| `packages/firmware/services` (`firmware-services`) | Portable acquisition, transport and persistence mechanisms with no board, presentation or cycling policy. |
| `packages/firmware/console` (`firmware-console`) | Device command sessions, framing, bounded replies and logs, and the ordinary terminal commands the device and the simulator share. |
| `packages/dev/simulator` (`shell-simulator`) | Host composition and simulated capabilities, including controllable input, time and failures. |
| `packages/dev` | `cargo t`, `cargo ci` and `cargo dev`'s host ops: the firmware build with its stack budgets, the affected-test selection, the boundary tests, traces and fuzzing. |
| `packages/dev/src/device` | `cargo dev`'s device ops: backup, A/B flash, rollback, stock, console, logs, files, store, screenshots and the BLE checks, on a local or remote C606. |
| `packages/dev/remote/python` | Browser-based firmware operations for the remote USB agent. |
| `packages/companion` | Phone app, native modules and signed updates. |
| `packages/web` | Rider accounts and rides, browser USB, sync and the Cloudflare resources that host them. |
| `vendor` | Redistributable dependencies that require a maintained local patch, including Trouble Host. |
| `.local` | Ignored vendor images, dumps, disassembly, credentials, identifiers and raw captures. |

A device package owns its hardware implementation and final firmware composition.
Its entry point chooses the application, allocates resources and starts tasks.
Keep application scheduling and policy with the application or shell that owns
them; startup should make the assembly visible.

## Native Blood experiment

The [C606 loop](../packages/firmware/blood/c606/main.blood) and
[simulator](../packages/firmware/blood/sim/machine.blood) bind the same
Blood services to different devices. Keep ride policy, radio sessions,
display composition and media formats in `blood/vana`. Blood owns the
order of each pass. SDK callbacks copy bounded reports into queues. Only
the main task calls Blood. The C adapter owns the SDK handles and DMA buffers.

If the card fails or fills during a ride, VANA can continue on verified
internal flash. The live ride keeps its totals and track. Each journal
stores its own segment with a separate clock and sequence. An interrupted
append requires recovery before further writes to that journal.
The automatic [trace recorder](../packages/firmware/blood/vana/app/automatic_trace.blood)
drains sealed blocks from retained memory to STORE. At boot it checks the
last file before replaying a retained tail. One USB session owns the volume
writer and suspends the trace writer and map reader while sectors can change.
Phone sync reads a closed ride journal. The [device guide](../packages/firmware/blood/DEVICE.md)
lists which builds can write each medium.

Use Blood's `verify` package for bounded protocol models. The
[host checks](../packages/firmware/blood/check) run them alongside replay
tests and compare the formats and transitions with the Rust implementation.

## One web application

The [root stack](../alchemy.run.ts) serves one Effect UI application on cycling.computer.
The rider page at `/` and USB sharing at `/connect` use the same site Worker.
Alchemy Domain serves the signed-in rider profile. A ride is the original FIT
file in private R2 storage. Phone, bike and MCP requests resolve the owner
from their own credentials before using the same file operations. Clients
derive metrics from the file. Only the server imports the implementations of
storage, sessions and authentication.

The browser, Workers and Bun agent share one dependency graph. Each runtime
selects its ambient types in its TypeScript config. See the [web guide](../packages/web/README.md)
for local checks and deployment.

## Give each package a meaningful job

A package earns its boundary by owning behavior, resources or a contract that
callers can use without learning its internals. File count and line count do not
decide package boundaries.

VANA is three crates along its layers: `vana-domain` and `vana-draw` at the
bottom, `vana` above them. Each is checked on its own, so an edit rebuilds only
the crate it touches and the ones above it. Keep simulated devices with
the simulator until another consumer needs them. Component drivers can stay
private to the device that uses them. Screens follow one visual language and
input model, described in [ui](ui.md).

VANA's domain is the `vana-domain` crate: `ride/`, `kept/`, `sensors/` and `workout/`.
`kept/` holds what VANA keeps on FILES beside the ride journals, each file with
its own record, codec and state machine. `ride/settle.rs` is the save protocol
and the only code that writes FILES after a recorder result, so a ride's files
are saved in one order. [`Ride`](../packages/firmware/vana-domain/src/ride/current.rs) is the
rider's ride. Its fields are private and every write is a method, so its rules
live in one file; its module doc gives the order of one recording pass, which
the trace hash fixes.
The application layer, `vana`'s `app/`, holds `Runtime` and the glue that turns domain
state into pages, toasts and redraws; `screens/` draws them with `vana-draw`.
`vana-domain` depends on neither `vana` nor `vana-draw`, so domain code
takes what it needs as arguments; `packages/dev/tests/boundaries.rs` holds each
crate to its allowed dependencies in `cargo t`. The ANT search, `sensors/scan.rs`, shows the pure shape: its
`step` reads the radio as a `Seen` value and returns the request to submit,
and `app/sensor_links.rs` submits it and hands the answer back.

`services` holds portable mechanisms, such as decoding a positioning stream or
maintaining a journal. Its modules remain independent. It must not become a
central owner of all state or a home for code whose ownership is unclear. A
mechanism can become its own package when its consumers and lifecycle justify
that boundary.

A useful check is to imagine deleting the module. If its complexity spreads into
callers, the module earns its place. If only forwarding code disappears, the
extra interface probably does not help.

## Make paths explain behavior

Name files after the behavior a reader seeks. `ride/recorder.rs` and
`drivers/display.rs` give more direction than `manager.rs` or `utils.rs`. Put
technical details under the concept that owns them. Split a growing file when its
responsibilities have useful names, and create a directory when those
responsibilities belong together. Empty symmetry makes navigation harder.

Each concept has one source of truth. Remove old paths and compatibility modules
when a repository-wide move updates all callers. Keep package entry points small
and deliberate; they describe the supported interface, not every internal file.
Keep tests beside their owner. Shared scenarios belong with the tooling that runs
them; hardware-specific checks belong with the device workflow.

Package documentation explains ownership, the main entry points and where to find
verification commands, without repeating implementation details that will drift.

## Dependencies follow ownership

Shells and applications consume `device-api`. Device implementations provide those
contracts, using portable services, component drivers and an MCU HAL. The console
is the shared command composition: `firmware_console::commands::execute` answers
every ordinary command for the C606 and the simulator alike, so it depends on
`vana::app::Runtime` and hands VANA's own commands to it. Each composition
implements `Board` for what only it answers: its card and trace, its terminal,
its clock and its hardware diagnostics. Application-specific commands keep their
policy in the application.

The constraints are deliberate:

- Capability contracts cannot import their implementations.
- Hardware implementations and portable services cannot import shell or app policy,
  including behind feature gates.
- The shell cannot import a concrete device or branch on board names.
- The shell provides input routing and presentation operations. VANA owns its
  runtime; composition calls its lifecycle methods directly. A generic app trait
  is unnecessary until a real consumer needs it.
- Only firmware or simulator composition connects concrete devices and applications.

VANA writes its pass once. `app::pass` calls the shell and VANA in their fixed
order, and the firmware and the simulator both call it with handles bound to
the trace. Composition keeps what differs between them. Before the call it
freezes the observations and handles standby; after it, it sends the trace on.
At each `Point` the pass hands back, it records inputs and measures stage
timing.

A device package can contain both a hardware library and a composition binary.
The binary's dependencies do not give hardware modules permission to import app
policy. Keep that distinction explicit in imports and review, as Cargo package
dependencies alone cannot enforce boundaries between modules.

Use Embassy's executor, time, synchronization and network stack directly. Reuse
standard embedded interfaces where they fit. Read the pinned dependency's source
and interfaces before inventing an alternative. An adapter earns its place when
it hides setup, ownership or a real translation. Renaming each native operation
through another wrapper gives readers two interfaces to learn.

## Small interfaces must hide substantial work

A caller should request an operation or read an observation. It should not mutate
internal fields and then remember to save preferences, refresh a screen or restart
a task. Keep the invariant and the work needed to preserve it with one owner.

Capabilities are independently composable. A consumer asks for the capabilities
it uses; there is no mandatory global `System` object or service registry. Device
startup supplies independent handles.

Each device declares once, in its manifest, what it has: its product, its
buttons, its owned ranges and its `[fitted]` parts. A fitted fact never
changes while the device runs. Working state, such as a radio that did not
start or a card that is out, is the capability's observation. Shared code
reads both from the existing contracts and never asks which device it runs
on.

Missing hardware is explicit. The board puts `device_api::Absent` where the
part would be, and the contract answers with its own word for absence:
`Availability::Unsupported`, a sensor left out of `Sensors::fitted()`, no
power operation. Absence never reports success or a temporary failure. VANA
hides a feature whose part is absent and shows a fitted part that fails as
broken, so the rider never sees a fault that no restart can clear. The C606
board asserts at compile time that each handle it builds agrees with its
manifest (`Fitted` in `packages/firmware/c606/src/board.rs`).

A small interface still needs an honest contract. State what is available, which
limits apply, who owns buffers, what completion means and how failure appears.
Use typed results and observations; terminal code owns their text formatting.

| Capability | Boundary and reason |
| --- | --- |
| Display | Expose geometry, supported formats and submission completion. The device owns panel quirks and DMA; the shell owns layout and rendering policy, including which 4-row bands a frame sends (`Rows`). Callers must know when a buffer is safe to reuse. |
| Input | Expose touch and each button report by the button's id. The manifest gives each id a role (ACT, BACK or MOVE, each on exactly one button) and a place beside the panel (a side and a position along it), and the shell turns a report into `Input::Press` with that role and drops presses from a button without one, so every screen works on any button layout. The shell also chooses wake behavior. Device code must not invent releases the hardware cannot establish; overflow cancels held state, and a cancelled touch contact ends with one `Release` once the panel reports the lift or stops reporting the finger (`Input::Cancel`). |
| Power | Expose battery observations and supported brightness and power operations. The device enforces hardware limits and sequencing; the shell chooses preferences and inactivity policy. |
| Storage | Expose checked relative access to owned reservations, and each reservation's `Geometry`: its size and whether it survives power-off (`durable`). Callers never receive access to stock or vendor regions. Journal mechanics are reusable; the owner of the stored data chooses its schema and recovery rules. |
| Positioning | Expose timestamped observations with freshness and loss information. Keep byte framing, decoding and acquisition state behind the contract. Consumers decide whether a fix is useful for their task. |
| Network | `device_api::connectivity::Wifi` is the station contract the console uses; each request passes the shutdown admission guard. The Embassy stack stays inside the device: its resources can exist while the link is down, so device code bounds waits, checks readiness and rejects results from an obsolete connection generation. |
| BLE and ANT | Expose profile-independent transport data with connection and loss information. Devices handle controller quirks, services manage transport state, and VANA interprets profiles and chooses sensors. |

## State machines are one step function over the existing owners

Behavior with states, such as the ride screens, a phone session or a sensor
scan, gets one file named for the behavior beside its owner.
[Ride control](../packages/firmware/vana/src/app/ride_control.rs) and
[auto-pause](../packages/firmware/vana-domain/src/ride/auto.rs) are the models to copy.

- Use plain enums and `match`, with no crate and no shared trait. Every machine
  here is flat, and a macro would hide its transitions from the compiler's
  exhaustiveness check and from grep. Revisit this only for a machine with nested
  states that share entry and exit actions.
- Find the fields that already hold the state, and read them into a fresh
  `Seen` value for each step. A new enum holds only what no owner knows. Ride
  control needs none, because its state is `Navigation.page` and
  `Notices.message`.
- Keep data that is valid in one state inside that variant. A `bool` or
  `Option` that means "in state X" is a second copy, and it drifts.
- Decide in one pure `step(state, Seen, Event) -> Step` that does no IO and
  reads no clock. Match every state, and use a wildcard only for an open set
  such as every other page.
- Return effects as data. One interpreter performs them and is the only writer
  of what they touch. An outcome, accepted or refused, comes back to `step` as
  an event.
- An owner that holds a capability splits its service into `step`, `apply` and
  `settle`, as [the recorder](../packages/firmware/vana-domain/src/ride/recorder.rs) does with its
  journal.
  - Its state is a `Lifecycle` and an `Inbox`. An operation in progress keeps
    its token in its own variant: a pause or finish in `Stopping`, an
    initialize or clear in `Preparing`. The inbox holds a start or resume that
    waits, or a result not yet taken.
  - `step` decides in memory and returns one `Effect` at most. An effect is
    small and `Copy`, and names what to do without carrying a buffer.
  - `apply` is the only code that calls the journal. It makes the effect's one
    call, times it, and returns an `Outcome`.
  - `settle` takes the outcome and returns no effect, so one service call
    makes one journal call at most. The type holds that bound, not a counter.
    A refusal that needs no call, such as no room for the record, is settled
    by `step` itself.
  - A command that can cause no effect (`request`, `initialize`, `clear`,
    `mark_lap`, `take_result`) is a plain method. It takes no journal and no
    clock, so its signature shows that it does no IO.
- Raise events where the change happens, in an input handler or at the end of
  the service tick that changed the owner. Drawing reads state and never writes
  it.
- A rule for a change compares a `before` value, and every other rule reads only
  the current state, so a repeated service event changes nothing.
- Order the file as entry points, `Event`, `Seen`, `Effect`, `Step`, `step`, the
  interpreter, then tests.
- Add a `name()` for wire text only where a terminal field shows the state. Ride
  control adds none, because `RIDE STATUS page=` already reports
  `Navigation.page`.
- Test `step` with a table beside it, one row per state, observation and event,
  including rows that must do nothing. Runtime tests assert what a rider or the
  host sees (page, status, toasts, journal and `RIDE STATUS`), never variants.
  Simulator scenarios stay the acceptance check.
- Search a machine whose bounded configuration is small with `explore` in
  [`testing.rs`](../packages/firmware/vana-domain/src/testing.rs). It runs the real code breadth
  first from every starting state, checks each named rule on every state and
  edge it reaches, and returns the shortest path to each broken rule. A search
  that closed within its budget claims every reachable state of that
  configuration, up to a fingerprint collision. A truncated search claims
  nothing, so its test fails; shrink the bounds instead. Capacities beyond the
  bounds stay covered by targeted and property tests. The
  [recorder's search](../packages/firmware/vana-domain/src/ride/recorder/explore.rs) is the model
  to copy.
- To rewrite a searched machine, freeze the old copy beside it as a test-only
  module that the search drives and observes on its own, with no shared trait.
  Search both over one environment, compare every observation on every edge,
  and delete the old copy in the same PR once the search closes with no
  difference.
- Hold a rule in a type before writing it as an invariant. The recorder's
  `Lifecycle` carries a waiting start only in Ready, Saved and Recovered, a
  waiting resume only in Paused, and no completion beside an operation; its
  [`bounds`](../packages/firmware/vana-domain/src/ride/recorder/bounds.rs) keep the batch within
  one record and the head within the medium.
- Enforce a single writer with privacy: make the fields private to the
  owner's module and give it one writer. The page is the model.
  [`Navigation`](../packages/firmware/vana/src/app/navigation.rs) keeps the page and its
  sidecar fields private, and `go(To)` is the only code that writes them. Each
  `To` variant is one kind of page move with everything it moves, so a reader
  finds every page change by searching for `To::`.

## The frame writes in tiers and draws read-only

VANA's frame makes its writes in tiers, each at the moment it runs, and then
draws from state it only reads. Drawing that writes would make what the rider
sees depend on when the frame happened to run, and a write moved between tiers
changes the trace. The view a frame draws lives only on the draw's stack, and
the tiers do not inline into each other, so the deepest stack is one tier's
frame, not their sum, inside the device's stack budget.
[`app/view.rs`](../packages/firmware/vana/src/app/view.rs) lists the tiers. A new write
goes into the tier that runs at its moment, never into the draw.

## Owners say why

A replay explains a ride in its owners' own terms. An owner notes each
decision with `firmware_services::why!` at the rule that picks what the rider
sees: a tag named `<owner>.<rule>` and the operands the rule read, as in
`follow.turn_around` with `against_fixes`, `turn_around_fixes` and `fresh`.
The tag sits at the decision, not on every call, because a decision held from
one pass to the next is already one entry. Each owner also implements
`why::State`, naming its fields (a `state!` line beside the type when every
field shows as itself), and `Runtime::state` names every owner, so a replay
can say which fields changed. A buffer shows as its length and a digest, and a
secret, such as the phone session's password, is never a field.

None of this reaches the device. There the operands are type-checked and
never evaluated, and `State` and the `Debug` it needs exist only on host, so
the image, `.rodata` and the stack frames stay as they were.

## Screens lay out from the panel

A screen takes its geometry from the panel it draws on, so one build of the
screens serves every panel a device declares. [UI](ui.md#how-screens-scale)
says what a rider sees at each scale step.

- **A screen's boxes come from its tree.** Each screen is a tree of tiles
  (`compose/`), solved for the device's panel and accepted once, so a tree
  that does not fit a panel is refused at accept, never at a ride. The only
  geometry outside a tree is the chrome that floats over it: the status bar
  over the top rows of a screen whose tree places no status tile, toasts over
  the bottom band, the course sign and the radar strip. Each is a `const fn`
  of the panel's `Scaled` beside the code that paints it (`chrome::status_bar`,
  `chrome::toast_band`, `sign::forms`, `ride::radar_columns`).
- **Cues come from the buttons.** `vana_draw::Device::of` takes the device's
  button fixtures as well as its panel, and `cue::Corners` gives each role the
  corner nearest its button. A screen names the role a cue answers, never a
  corner, so a cue follows its button on any device. Accept refuses a tile
  that cannot clear the corners its screen's cues take, and a test accepts
  every built-in on every panel for every button arrangement.
- **Bounds come from the manifests.** An array that holds a box takes its
  bound with `scaled::largest!` over `limits::PANELS`, measured on each panel's
  own boxes. Firmware sees only the devices' panels, so its arrays stay the
  size its own panel needs; tests also see the simulator models' panels.
- **Pixel numbers stay in `compose/`.** `packages/dev/tests/boundaries.rs` refuses a
  numeric `Rect` edge anywhere in VANA outside `packages/firmware/vana/src/compose/` (inline
  unit-test modules aside), so no placement bypasses the tree or the scale.
- **Every frame is checked.** [`screens/check.rs`](../packages/firmware/vana/src/screens/check.rs)
  runs on every frame in tests and the simulator: boxes lie inside the
  panel, each run and shape stays inside the region it was laid out in, and
  runs do not overlap. `packages/dev/simulator/tests/session/responsive.rs` walks every screen
  on the `wide` and `small` test models beside a C606.

The shell keeps `draw_canvas`, which fits a small canvas to the panel, for its
own status and blank screens, so the shell still runs on panels VANA cannot
lay out.

## Ownership includes time and failure

Each resource has one owner. It can provide direct access or bounded request and
observation handles to a task. Acquisition lifetime is independent of the
foreground screen and terminal connection. Losing a host connection cannot stop
recording or leave memory growing without bound.

Observations distinguish no fix, stale data, silence and transport failure.
Readers decide freshness for their use. Latest-value snapshots do not accumulate
missed publications. Bounded streams report loss, and UART loss resets framing
before post-loss bytes enter a decoder. A transport cannot promise lossless
delivery when an upstream queue can hide lag.

Acceptance into a queue does not mean a mutation completed. Expose completion and
failure so callers can make the next decision. After an ambiguous write failure,
inspect or rescan before retrying. Give each outcome its own variant. Keep reply and log
output bounded, with one owner serializing output and prioritizing replies.

Memory-region, alignment and cache constraints belong to device code. Preserve
buffer ownership through DMA completion, failure and cancellation. Blocking flash
or display work can delay other tasks; a configured timer period alone does not
prove achieved latency, so hardware access and display timing changes need device
validation.

## Persisted data belongs to its user

Shell preferences belong to the shell; cycling preferences and rides belong to
VANA; calibration belongs to the device. The shell settings envelope also stores
the BLE profile selector that VANA interprets (see the
[shell README](../packages/firmware/shell/README.md)).

Persisted formats have no compatibility readers and no migrations. Each format
has one version byte. A format change bumps it, and the data in the old format
is wiped. Firmware refuses a record with another version as foreign. It never
overwrites it, and the device offers FORMAT.

A pure move changes no format. It keeps terminal commands, reply framing and
binary record formats unless the PR names the change. Verify them through their
existing tests, because relocation alone is not evidence that a device still
behaves correctly.

Unsupported or corrupt occupied journals stay available for diagnosis; they never
silently become empty settings or free space. VANA owns ride recovery, export and
reclaim rules, described in [ride recording](ride-recording.md). Storage
mechanisms enforce their bounds without interpreting those rules.

Stock-firmware preservation and private-data rules are in [AGENTS.md](../AGENTS.md);
the [C606 skill](../.agents/skills/c606/SKILL.md) owns the backup and flashing
procedure. `vendor` holds redistributable sources with their licenses and local
patch notes, such as [Trouble Host](../vendor/trouble-host/CYCLING-PATCH.md).
