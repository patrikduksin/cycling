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
devices/c606/formal/check            # about 4 min
devices/c606/formal/check --mutants  # about 4 min; also breaks the model seven ways, the code eight
devices/c606/formal/check --drift    # seconds; drift only, and the eight code breaks
```

The script takes TLC from the nixpkgs that `flake.lock` pins
(`nix shell --inputs-from . nixpkgs#tlaplus`), so `cargo ci` does not change.
It prints `PASS`, `FOUND` (an expected finding still reproduces), `FAIL`,
`GONE` (a finding no longer reproduces) or `DRIFT`, and exits non-zero on
the last three. `DRIFT` means the code no longer matches [`anchors`](anchors):
each anchor is a whole line of its file, a file's anchors must match its lines
in order, one line each, and a text anchored n times must occur exactly n
times. So a deleted, duplicated or reordered statement fails, and so does a
`park()` call site added or removed anywhere under `src` (five are pinned).
`--drift` proves it: it breaks a scratch copy of `src` eight ways (the claim
loop's restart and deadline, park's raise, a park in `program`, `LAUNCHED`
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
| 3 | Every `park()` returns, every parked core resumes, boot ends (`ParkReturns`, `ParkedResumes`, `BootFinishes`) | a stuck caller | PASS with finite parks; FOUND `claim-starves`, `back-to-back` without |
| 3 | Every panic reaches a reset (`PanicResets`) | no reboot | PASS |
| 3 | A hold that ends before the claim loop reads `ANSWERS` restarts its deadline (`ClaimRestartSeesHold`) | a spurious "could not claim" panic | PASS |
| 3 | No claim deadline check counts the other core's whole hold (`ClaimWaitSpansNoHold`) | a spurious "could not claim" panic | FOUND `claim-spans-hold` |
| 4 | No software reset with a stall field set; the chip never ends stalled, even after a reset from outside (`NoResetWhileStalled`, `NeverStranded`) | the chip stays dead until a power cycle | PASS |
| 5 | A park called masked or nested ends in a panic (`MisuseCaught`) | a hang on a misuse | PASS |
| 6 | A park that parks nothing happens only while the app core runs no code (`AloneMeansAlone`) | a flash write while the app core runs from flash | PASS |

Each property was seen to fail. `check --mutants` breaks the model seven
ways, and each must fail the named property, not just any:

| Mutant | Removes | Fails |
| --- | --- | --- |
| `claim-without-cas` | the claim's compare-exchange | `MutualExclusion` |
| `drop-does-not-wait` | the drop's wait for `ANSWERED` | `ParkedWhileHeld` |
| `answer-inside-lock` | the rule that the level-3 answer cannot preempt a level-5 lock | `AnsweredMeansParked` |
| `reset-without-unpark` | the unpark before the panic's software reset | `NoResetWhileStalled`: a radio-core panic between `Launch` and `StartCore` resets with the app core stalled |
| `claim-no-restart` | the `ANSWERS` restart in the claim loop | `ClaimRestartSeesHold` |
| `stall-unarmed` | the RTC watchdog armed before the stall | `NeverStranded`, with a reset from outside |
| `no-asserts` | park's two asserts | `MisuseCaught` (TLC names no temporal property; `misuse.cfg` checks only this one) |

## Findings

The script reproduces each open one as `FOUND`. Paths are TLC's shortest.
The model describes the code at `682e37500` (PR 593), which fixed two of the
first five findings and narrowed a third.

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

Open:

**claim-spans-hold: narrowed by `ANSWERS`, not closed.** The loser of the
compare-exchange answers from inside its claim loop (cores.rs:206-219). The
answer handler now bumps `ANSWERS[me]` on its way out (cores.rs:381), and the
loop restarts `began` when it reads a new value (cores.rs:210-214).
`ClaimRestartSeesHold` passes: any hold that ends before the loop's next read
restarts the deadline. Two windows remain where a deadline check misses an
answer:
1. Between `let now = ANSWERS[...].load` (cores.rs:210) and the deadline's
   `cycles()` read (cores.rs:215). That check counts the whole hold. The next
   iteration sees the bump, but the check before it has already run.
2. Between `let mut began = cycles()` (cores.rs:204) and the snapshot
   `let mut answered = ANSWERS[...].load` (cores.rs:205). The snapshot
   includes the bump, so no later read restarts `began`.

Path for the first: both cores call park; the app core wins and raises; the
radio core loses, reads `ANSWERS`, and takes the answer before its deadline
check. A hold longer than 1 s of the radio core's cycle counter then makes it
panic with "could not claim a park within 1 s". The longest hold is light
sleep (power.rs:349-354); whether the counter runs while the chip sleeps is
not checked here.
Each window is a few instructions wide, so the hazard is much smaller than
before. Fix: take the snapshot before `began`, and in the loop read
`cycles()` before `ANSWERS`, checking the deadline against that earlier
reading only when `ANSWERS` has not moved (not model-checked).

**claim-starves: nothing orders two claimants.** With unbounded parks, a core
can lose every compare-exchange. The winner drops (cores.rs:245) and claims
again before the loser, still leaving its handler, retries. The 1 s deadline
then turns this into a spurious panic. A sector-by-sector erase
(storage.rs:135-140) is that kind of claimer. Whether the hardware takes this
path depends on cycle counts the model does not have. PR 3 fixes it.
TLC's shortest path here is a lock loop on the claimant's own core, which
weak fairness on the claim also allows; the two-claimant race is another
path to the same failure.

**back-to-back: back-to-back parks give the parked core no instruction.** The
answer request is level-triggered. If the next park's raise lands before the
parked core's handler returns, the core re-enters the handler on `rfi`. Its
thread and its own interrupts wait out the whole run of parks. storage.rs:131-
133 says "the other core runs between sectors", but nothing guarantees it. In
PR 593 the parked core is the idle app core, so no harm. In PR 3 it is the
radio core during a multi-sector erase, and its UART interrupts wait too. The
8 KiB GPS ring fills in about 89 ms. PR 3 fixes it.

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
- Callers: flash program and each sector erase (storage.rs:120, 136), light
  sleep (power.rs:349), the SD clock gate (sdmmc.rs:1320), the probe
  (probe.rs:85), and the crash copy before `start_app` (board.rs:74). Each
  core parks in both directions, which covers PR 3's writer on the app core.

## What is left out

- Time. Deadlines are panics that may happen at any moment, so a pass says
  nothing about whether 1 s, 1 ms or the watchdog's 3 s is long enough.
  `claim-spans-hold` stands in for the one timing hazard the model can see.
- What a section does: the flash ROM call, the sleep and the SD gate are one
  step each, plus any lock sections.
- Task placement: the model assumes every esp-rtos task stays pinned to the
  core that created it, so a `park` caller never migrates onto the core it
  parks.
- The boot watch's own use of the RTC watchdog. `boot_watch::arm` (10 s)
  only adds a reset. But the first main-loop pass after startup disables the
  watchdog (`pass_ended`, boot_watch.rs:171-173, called from main.rs:533),
  and nothing serialises that with the panic path: an app-core panic whose
  arm (cores.rs:281) lands just before the radio core's disable, while the
  radio core still runs, leaves the radio core frozen (cores.rs:284) with the
  watchdog off. esp-hal's `Rwdt` takes no lock, so the disable's
  write-protect relock can also cut into the arm's register writes. Only a
  reset from outside before the panic's own reset would then strand the chip.
  It is believed unreachable in practice: the disable runs once per boot, the
  panic must come during that one pass and find the radio core not answering
  for 1 ms, the arm-to-freeze window is a few instructions, and the outside
  reset must land in the milliseconds before the panic resets the chip.
- esp-rtos scheduler internals, higher interrupt levels (4 to 7), the debug
  watchpoint, and whether the answer path is in RAM.
- `ACCESS` gating between sleep and flash (power.rs). The model lets every
  caller overlap.

## Bounds and run time

| Config | Bounds | States | Time |
| --- | --- | --- | --- |
| `live.cfg` | no faults, 3 parks per core, 1 boot, `SpecStrongClaim` | 30,097 | 52 s |
| `misuse.cfg` | 1 masked or nested park per core | 4,754 | 3 s |
| `faults.cfg` | 2 panics per boot, 2 boots, 2 parks per core per boot | 2,270,064 | 18 s |
| `panics.cfg` | as faults, 1 park per core, liveness of panics | 481,374 | 137 s |
| `resets.cfg` | 1 panic, 1 outside reset, 2 boots, 1 park per core | 374,266 | 4 s |
| `findings/*.cfg` | one finding each, one worker for the shortest path | small | 1 to 3 s each |

`Spec` gives thread and lock steps strong fairness: interrupts may run
between any two steps, but not forever. The claim has weak fairness in `Spec`
and strong fairness in `SpecStrongClaim`. Calling park, starting a lock, a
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
| `CallPark` | storage.rs:120, 136; power.rs:349; sdmmc.rs:1320; probe.rs:85 |
| `CallParkMasked`, `CallParkNested` | misuse only |
| `ParkAssert` | cores.rs:186-201 |
| `ClaimBegin`, `ClaimSnap` | cores.rs:204, 205 |
| `Claim`, `ClaimLose` | cores.rs:206-208, the compare-exchange won or lost |
| `ClaimRead`, `ClaimCheck` | cores.rs:210-214, 215-218 |
| `Raise` | cores.rs:220, 346-350 |
| `GotAnswer` | cores.rs:221-227 |
| `EndHold`, `EndHoldAlone` | the section ends; cores.rs:191-196 for `Parked { other: None }` |
| `DropRelease`, `DropWait`, `DropOwner` | cores.rs:241, 242-244, 245 |
| `TakeAnswer` | level-3 entry into `answer_radio` / `answer_app`, cores.rs:352-360 |
| `AnswerClear`, `AnswerStore` | cores.rs:371-374, 376 |
| `AnswerLeave`, `AnswerClearRelease`, `AnswerBump` | cores.rs:377-379, 380, 381 |
| `AnswerClearAnswered`, `AnswerRestore` | cores.rs:382, 384 |
| `LockEnter`, `LockGet`, `LockExit` | any `critical_section::with`, heap, scheduler, esp-storage lock |
| `Panic`, `NestedPanic` | any panic; crash_rtc.rs:237 for a nested one |
| `PanicMask`, `PanicHook` | crash_rtc.rs:233, 235-240 |
| `StopCheckLaunched`, `StopSetPanicking`, `StopRaise` | cores.rs:266-268, 270, 271 |
| `StopAnswered`, `StopTimeout` | cores.rs:272-280 |
| `StopArm`, `StopFreeze` | cores.rs:281 (boot_watch.rs:195-200), 284 |
| `PanicPrint` | crash_rtc.rs:243-296 |
| `PanicUnpark`, `PanicDisarm`, `PanicReset` | cores.rs:293-294, 295 (boot_watch.rs:203-205), 297 |
| `ExternalReset`, `WatchdogReset` | USB or timer-group reset; the RTC watchdog's system reset |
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

The [park-protocol skill](../../../.agents/skills/park-protocol/SKILL.md) says
when to rerun this check and how to update the model. The model was last
confirmed against the code at commit `682e37500`.
