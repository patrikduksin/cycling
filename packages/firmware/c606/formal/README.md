# Two-core park protocol: model check

[`ParkProtocol.tla`](ParkProtocol.tla) is a TLA+ model of the cross-core
protocol in [`cores.rs`](../src/cores.rs): `park`, `Parked::drop`, the answer
handlers, `stop_other_for_panic`, `reset_after_panic`, the boot clear and
`start_app`. It also models every caller, the panic handler in
[`crash_rtc.rs`](../src/drivers/crash_rtc.rs), and the ESP32-S3 behaviour the
protocol relies on. TLC checks every interleaving of the two cores within the
bounds below.

## Run

```sh
packages/firmware/c606/formal/check            # about 6 min
packages/firmware/c606/formal/check --mutants  # about 9 min; also breaks the model eleven ways, the code ten
packages/firmware/c606/formal/check --drift    # seconds; drift only, and the ten code breaks
```

The script takes TLC from the nixpkgs that `flake.lock` pins
(`nix shell --inputs-from . nixpkgs#tlaplus`), so `cargo ci` does not change.
It prints `PASS`, `FOUND` (an expected finding still reproduces), `FAIL`,
`GONE` (a finding no longer reproduces) or `DRIFT`, and exits non-zero on
the last three. `DRIFT` means the code no longer matches [`anchors`](anchors):
each anchor is a whole line of its file, a file's anchors must match its lines
in order, one line each, and a text anchored n times must occur exactly n
times. So a deleted, duplicated or reordered statement fails, and so does a
`park()` call site added or removed anywhere under `src` (six are pinned).
`--drift` proves it: it breaks a scratch copy of `src` ten ways (the claim
loop's restart and deadline, the turn's `WANTS` and `RELEASED_AT` stores, park's raise, a park in `program`, `LAUNCHED`
stored after `start_second_core`, `disarm` before the unpark, `ANSWERED`
cleared before the `ANSWERS` bump, a new `park()` caller), and each must fail.

## Properties

| # | Property (TLA+ name) | Harm if broken | Result |
| --- | --- | --- | --- |
| 1 | At most one core holds the park, and it owns `OWNER` (`MutualExclusion`) | two cores both believe the other is parked | PASS |
| 1 | While the holder is in its section, the other core runs only its RAM spin, holds no lock and is not stalled (`ParkedWhileHeld`) | the other core fetches through the flash cache during a write | PASS |
| 1 | `ANSWERED` means "in the handler, holding no lock" (`AnsweredMeansParked`) | the panic handler prints into a lock the other core holds | PASS |
| 1 | After a panic found the other core answered, it stays in its handler (`OtherStaysStopped`) | the other core runs on during the panic | PASS |
| 2 | No fault: whenever anything is mid-way, a protocol step is enabled (`NoSilentHang`) | a silent hang | PASS |
| 2 | With panics: no silent hang, every print can finish (`NoSilentHang`, `PanicPrintNeverBlocks`) | a silent hang after a panic | PASS |
| 3 | Every `park()` returns, every parked core resumes, boot ends (`ParkReturns`, `ParkedResumes`, `BootFinishes`) | a stuck caller | PASS with finite parks; with unbounded parks from both cores, PASS assuming TURN_GAP outlasts the handler exit (`spacing.cfg`) |
| 3 | A claimant in its claim loop (`WANTS` set) wins the claim, with unbounded parks from both cores (`WantsWin`) | a core that never claims and, its deadline restarted by every hold, never panics | PASS, no timing assumption (`repeat.cfg`) |
| 3 | Every panic reaches a reset (`PanicResets`) | no reboot | PASS |
| 3 | No claim deadline check counts a hold of the other core (`ClaimWaitSpansNoHold`) | a spurious "could not claim" panic | PASS |
| 4 | A panic freezes the other core only after raising its answer request (`FreezeAfterAsking`) | a core frozen mid-way through a flash fetch or a lock | PASS |
| 4 | No software reset with a stall field set; the chip never ends stalled, even after a reset from outside (`NoResetWhileStalled`, `NeverStranded`) | the chip stays dead until a power cycle | PASS |
| 5 | A park called masked or nested ends in a panic (`MisuseCaught`) | a hang on a misuse | PASS |
| 6 | A park that parks nothing happens only while the app core runs no code (`AloneMeansAlone`) | a flash write while the app core runs from flash | PASS |

Each property was seen to fail. `check --mutants` breaks the model eleven
ways, and each must fail the named property, not just any:

| Mutant | Removes | Fails |
| --- | --- | --- |
| `claim-without-cas` | the claim's compare-exchange | `MutualExclusion` |
| `drop-does-not-wait` | the drop's wait for `ANSWERED` | `ParkedWhileHeld` |
| `answer-inside-lock` | the rule that the level-3 answer cannot preempt a level-5 lock | `AnsweredMeansParked` |
| `reset-without-unpark` | the unpark before the panic's software reset | `NoResetWhileStalled`: a radio-core panic between `Launch` and `StartCore` resets with the app core stalled |
| `launched-is-started` | `LAUNCHED`: the panic path tests `STARTED` instead | `PanicPrintNeverBlocks` (the alone-print hang) |
| `stop-without-raise` | the panic's raise of the other core's answer request | `FreezeAfterAsking` |
| `claim-no-restart` | the `ANSWERS` restart in the claim loop | `ClaimWaitSpansNoHold` |
| `answers-before-time` | the loop's order: `ANSWERS` read before the cycle counter | `ClaimWaitSpansNoHold` |
| `turn-ignores-waiter` | the turn rule's test of `WANTS[other]` | `WantsWin` (`repeat.cfg`): a claimant starves with its deadline restarted by every hold |
| `turn-without-gap` | the turn rule's `TURN_GAP` | `BootFinishes` (`spacing.cfg`): back-to-back parks |
| `stall-unarmed` | the RTC watchdog armed before the stall | `NeverStranded`, with a reset from outside |
| `no-asserts` | park's two asserts | `MisuseCaught` (TLC names no temporal property; `misuse.cfg` checks only this one) |

## Findings

Paths are TLC's shortest. No finding is open.

Fixed, now checked as properties:

- **alone-print (fixed by `LAUNCHED`).** A double panic during boot could hang
  silently: `stop_other_for_panic` and `reset_after_panic` tested `STARTED`,
  which the app core stores only after esp-rtos's scheduler setup. Both now
  test `LAUNCHED` (cores.rs:266, 293), stored just before
  `start_second_core` (cores.rs:136). An app core launched but not yet
  answering is stalled, skipped by the print and released before the reset.
  `faults.cfg` checks `PanicPrintNeverBlocks` and `NoSilentHang`, and
  `panics.cfg` checks `PanicResets`.
- **usb-reset-strands (fixed by the RTC watchdog).** A reset from outside
  (the USB host, a timer-group watchdog) while a panic had the radio core
  stalled kept the RTC stall fields, so the radio core never booted.
  `stop_other_for_panic` now arms the RTC watchdog for 3 s
  (`boot_watch::reset_chip_within`, cores.rs:281) before `park_core`
  (cores.rs:284). Its system reset also resets the RTC domain, and a core
  reset from outside does not disarm it. `reset_after_panic` disarms it after
  the unpark (cores.rs:294-295), and `esp_hal::init` disarms it at boot.
  `resets.cfg` checks `NeverStranded` with an outside reset at any step.

Fixed by the turn rule and the claim loop's order (PR 595), now checked as
properties:

- **silent-starve (the PR 595 silence, asked of TLC directly).** On the code
  before the turn rule, with both cores parking without end, a claimant can
  lose every compare-exchange and never panic. The other core drops `OWNER`
  and claims again while the claimant is still leaving its answer handler or
  between its loop's reads. Each hold the claimant answers bumps
  `ANSWERS[me]`, and its loop restarts `began` on the bump, so the 1 s
  deadline never runs out. TLC finds this for either core in about 40 steps,
  under strong fairness on the claim. A loop that stops seeing restarts does
  panic; only a starved loop that the winner keeps parking is silent.
- **claim-starves.** The turn rule (`my_turn`) closes it: the core that
  claimed the last park claims again only once the other core is not in its
  claim loop (`WANTS`). `repeat.cfg` proves a claimant in its loop wins
  with unbounded parks from both cores and lock sections on both, with no
  timing assumption. Between `park()` and `WANTS`, only TURN_GAP keeps the
  other core from parking it back to back (`spacing.cfg`).
- **claim-spans-hold.** The snapshot of `ANSWERS` now comes before `began`,
  and the loop reads `now = cycles()` before `ANSWERS` and checks the
  deadline against `now` only when `ANSWERS` has not moved. No check counts a
  hold (`ClaimWaitSpansNoHold`, in `live.cfg` and `repeat.cfg`).
- **back-to-back.** A core that claimed the last park waits `TURN_GAP`
  (50 us) after its release before it claims again. `spacing.cfg` proves the
  parked core's thread then steps between parks, assuming 50 us outlasts the
  exit from the answer handler (a few instructions at level 3). Safety does
  not rest on it: every other config lets the gap pass at any moment.

**Observation.** The model never needs `|| PANICKING` (cores.rs:377). A
handler that leaves during a panic re-enters at once, because the panic's
raise (cores.rs:271) is still pending when it restores `INTENABLE`. It costs
nothing to keep.

**The release boot hang (PR 593, finding 1) is not explained by the protocol.**
With the app core idle and no panic, every reachable state has a protocol step
enabled, and every park returns. The only silent hang the model finds needs
two panics, and it leaves a crash record. That hang had neither. Candidates
outside the model: an access by the parked core outside internal RAM after
`ANSWERED` (the RAM-only claim of the answer path is assumed, not checked; a
disassembly of `answer_radio` and `answer_app` would settle it), and esp-rtos
scheduler internals.

## What is modelled

- Two cores, each with a main thread that may call `park` and run its section.
  Lock sections (critical section, heap, scheduler, esp-storage, esp-println)
  can start between any two steps whenever the core is unmasked, on either
  core, as often as they like. A lock masks to level 5 and spins across cores
  (esp-sync raw.rs `rsil 5`). One shared lock stands for all of them.
- Each core's `INTENABLE`, the binding of its answer interrupt, the pending
  `FROM_CPU_INTR` request (level-triggered: a pending, deliverable answer is
  taken before anything else), the RTC stall fields, and software and external
  resets, which keep the stall fields. Then a reboot: the radio core boots
  unless it is stalled, and RAM is reset.
- The atomics, with real names: `STARTED`, `LAUNCHED`, `OWNER`, `ANSWERED`,
  `RELEASE`, `PANICKING`, `HOOK_ENTERED`, and `ANSWERS` as "moved since the
  claim loop last read it" (exact until the u32 wraps). They are sequentially
  consistent here. Every flag that a decision reads uses Acquire and Release,
  and internal SRAM on the S3 has no data cache.
- The RTC watchdog as armed or not. Armed, it may fire at any moment, and
  its reset clears the stall fields.
- Panics on either core at any step: in a lock, while holding, waiting for or
  answering a claim, during boot, a second panic on the other core, and a
  nested panic in the handler. A deadline panic is one of these. The 1 ms
  panic wait can expire at any time.
- Callers: each 4 KiB of a flash read, each page program and each sector
  erase (storage.rs `read`, `program`, `erase`), light
  sleep (power.rs:349), the SD clock gate (sdmmc.rs:1320), the probe
  (probe.rs:103), and the crash copy before `start_app` (board.rs:74). Each
  core parks in both directions, which covers PR 3's writer on the app core.

## What is left out

- Time. Deadlines are panics that may happen at any moment, so a pass says
  nothing about whether 1 s, 1 ms or the watchdog's 3 s is long enough.
  `TurnGap` is time too: it may pass at any moment, except in `spacing.cfg`,
  which assumes it outlasts the parked core's exit from its handler.
- What a section does: the flash ROM call, the sleep and the SD gate are one
  step each, plus any lock sections.
- Task placement: the model assumes every esp-rtos task stays pinned to the
  core that created it, so a `park` caller never migrates onto the core it
  parks.
- The boot and run watches' own use of the RTC watchdog. `boot_watch::arm`
  (10 s) only adds a reset. After the boot, the radio core's run watch arms
  it with a system reset (15 s, `boot_watch::feed_run`; off after three run
  resets in a row) and feeds it once a second. That reset leaves the stall fields, so the model counts it as a
  reset from outside (`ExternalReset`, `resets.cfg`). Nothing serialises the
  run watch with the panic path: esp-hal's `Rwdt` takes no lock, so a feed's
  write-protect relock can cut into an app-core panic's arm (cores.rs:329),
  and the run watch's first call can turn the armed RTC reset back into a
  system reset, or off. Either needs a radio core that is still running yet has not
  answered the panic for 1 ms, inside the few instructions of the arm, and
  then a radio core frozen (cores.rs:332) that only an RTC reset frees.
- esp-rtos scheduler internals, higher interrupt levels (4 to 7), the debug
  watchpoint, and whether the answer path is in RAM.
- `ACCESS` gating between sleep and flash (power.rs). The model lets every
  caller overlap.

## Bounds and run time

| Config | Bounds | States | Time |
| --- | --- | --- | --- |
| `live.cfg` | no faults, 3 parks per core, 1 boot | 115,580 | 54 s |
| `misuse.cfg` | 1 masked or nested park per core | 6,371 | 2 s |
| `faults.cfg` | 2 panics per boot, 2 boots, 2 parks per core per boot | 8,176,908 | 60 s |
| `panics.cfg` | as faults, 1 park per core, liveness of panics | 734,108 | 208 s |
| `resets.cfg` | 1 panic, 1 outside reset, 2 boots, 1 park per core | 569,111 | 4 s |
| `repeat.cfg` | no faults, unbounded parks from both cores, 1 boot | 21,113 | 20 s |
| `spacing.cfg` | as repeat, TURN_GAP outlasts the handler exit | 19,976 | 10 s |

`Spec` gives thread and lock steps strong fairness: interrupts may run
between any two steps, but not forever. The fairness covers the claim loop as a
whole, not winning the compare-exchange: the other core may claim first
whenever its own steps allow, so only the turn rule keeps a claimant from
starving. Time (`TurnGap`) has weak fairness. Calling park, starting a lock, a
panic and an outside reset are never forced.

## Action to code

| Action | Code |
| --- | --- |
| `ClearStalls` | board.rs:68 `clear_stalls`, cores.rs:307-311 |
| `BindRadio` | main.rs:97 `start_app`; cores.rs:133-134 |
| `Launch` | cores.rs:136 `LAUNCHED.store` |
| `StartCore` | cores.rs:137 `start_second_core`; esp-hal `start_app_core` unparks the app core |
| `WaitSched` | esp-rtos 0.4.0 lib.rs:505-517 |
| `WaitStarted` | cores.rs:145-152 |
| `AppScheduler` | esp-rtos lib.rs:564-575 |
| `BindApp`, `SetStarted` | cores.rs:138-139, 140 |
| `CallPark` | storage.rs:85, 109, 129; power.rs:349; sdmmc.rs:1320; probe.rs:103 |
| `CallParkMasked`, `CallParkNested` | misuse only |
| `ParkAssert` | cores.rs:186-201 |
| `ClaimSnap`, `ClaimBegin` | park: `WANTS[me].store(true)` and the `ANSWERS` snapshot; `let mut began = cycles();` |
| `ClaimTurn` | `my_turn(me)`: `LAST`, `WANTS[other]`, `RELEASED_AT[me]` against `TURN_GAP` |
| `Claim`, `ClaimLose` | the compare-exchange won (then `LAST`, `WANTS[me]` false) or lost |
| `ClaimTime`, `ClaimRead`, `ClaimCheck` | `let now = cycles();`, `let seen = ANSWERS[me]...` (restart on a move), `now.wrapping_sub(began) >= ANSWER_DEADLINE` |
| `TurnGap` | `TURN_GAP` (50 us of cycles) passes after a release |
| `Raise` | cores.rs:220, 346-350 |
| `GotAnswer` | cores.rs:221-227 |
| `EndHold`, `EndHoldAlone` | the section ends; cores.rs:191-196 for `Parked { other: None }` |
| `DropRelease`, `DropWait`, `DropOwner` | Parked::drop: `RELEASE` store, the wait for `ANSWERED`, `RELEASED_AT` and `OWNER` stores |
| `TakeAnswer` | level-3 entry into `answer_radio` / `answer_app`, cores.rs:352-360 |
| `AnswerClear`, `AnswerStore` | cores.rs:371-374, 376 |
| `AnswerLeave`, `AnswerClearRelease`, `AnswerBump` | cores.rs:377-379, 380, 381 |
| `AnswerClearAnswered`, `AnswerRestore` | cores.rs:382, 384 |
| `LockEnter`, `LockGet`, `LockExit` | any `critical_section::with`, heap, scheduler, esp-storage lock |
| `Panic`, `NestedPanic` | any panic; crash_rtc.rs:237 for a nested one |
| `PanicMask`, `PanicHook` | crash_rtc.rs:233, 235-240 |
| `StopCheckLaunched`, `StopSetPanicking`, `StopRaise` | cores.rs:266-268, 270, 271 |
| `StopAnswered`, `StopTimeout` | cores.rs:272-280 |
| `StopArm`, `StopFreeze` | cores.rs:329 (boot_watch.rs:217-222), 332 |
| `PanicPrint` | crash_rtc.rs:243-296 |
| `PanicUnpark`, `PanicDisarm`, `PanicReset` | cores.rs:342, 343 (boot_watch.rs:225-227), 345 |
| `ExternalReset`, `WatchdogReset` | USB or timer-group reset, or the run watch's system reset (`boot_watch::feed_run`); the RTC watchdog's RTC reset |
| `Reboot` | ROM boot of the radio core; `esp_hal::init` disarms the RTC watchdog (board.rs:66) |

## The park, as a statechart

```mermaid
stateDiagram-v2
    direction LR
    state "Claimant thread" as T {
        [*] --> Idle
        Idle --> Assert: park()
        Assert --> HoldAlone: STARTED false
        Assert --> Claim: STARTED true, began, snapshot ANSWERS
        Claim --> Claim: CAS lost (answers if raised), restart began if ANSWERS moved
        Claim --> Raise: CAS won, OWNER = me
        Raise --> WaitAnswer
        WaitAnswer --> Hold: ANSWERED[other]
        Hold --> DropRelease: section done
        DropRelease --> DropWait: RELEASE[other] = true
        DropWait --> Idle: ANSWERED[other] false, OWNER = NOBODY
        HoldAlone --> Idle
    }
    state "Parked core's handler" as H {
        [*] --> Running
        Running --> Clear: request raised, unmasked, no lock
        Clear --> Spin: INTENABLE = 0, ANSWERED = true
        Spin --> Leave: RELEASE and not PANICKING
        Leave --> Running: RELEASE = false, ANSWERS += 1, ANSWERED = false, restore
    }
```

## Keeping it true

The [park-protocol skill](../../../../.agents/skills/park-protocol/SKILL.md) says
when to rerun this check and how to update the model. The model was last
confirmed against the code at commit `b1dcee776` (PR 595).
