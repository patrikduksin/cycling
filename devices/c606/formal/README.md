# Two-core park protocol: model check

[`ParkProtocol.tla`](ParkProtocol.tla) is a TLA+ model of the cross-core
protocol in [`cores.rs`](../src/cores.rs): `park`, `Parked::drop`, the answer
handlers, `stop_other_for_panic`, `reset_after_panic`, the boot clear and
`start_app`. It also models every caller, the panic handler in
[`crash_rtc.rs`](../src/drivers/crash_rtc.rs), and the ESP32-S3 behaviour the
protocol relies on. TLC checks every interleaving of the two cores within the
bounds below. A test checks the orders someone thought of. TLC checks all of
them.

## Run

```sh
devices/c606/formal/check            # about 70 s
devices/c606/formal/check --mutants  # about 2 min; also breaks the model five ways
```

The script takes TLC from the nixpkgs that `flake.lock` pins
(`nix shell --inputs-from . nixpkgs#tlaplus`), so `cargo ci` does not change.
It prints `PASS`, `FOUND` (an expected finding still reproduces), `FAIL`,
`GONE` (a finding no longer reproduces) or `DRIFT`, and exits non-zero on
the last three. `DRIFT` means a code statement that a model action stands for
([`anchors`](anchors)) is no longer in the code word for word.

## Properties

| # | Property (TLA+ name) | Harm if broken | Result |
| --- | --- | --- | --- |
| 1 | At most one core holds the park, and it owns `OWNER` (`MutualExclusion`) | two cores both believe the other is parked | PASS |
| 1 | While the holder is in its section, the other core runs only its RAM spin, holds no lock and is not stalled (`ParkedWhileHeld`) | the other core fetches through the flash cache during a write | PASS |
| 1 | `ANSWERED` means "in the handler, holding no lock" (`AnsweredMeansParked`) | the panic handler prints into a lock the other core holds | PASS |
| 1 | After a panic found the other core answered, it stays in its handler (`OtherStaysStopped`) | the other core runs on during the panic | PASS |
| 2 | No fault: whenever anything is mid-way, a protocol step is enabled (`NoSilentHang`) | a silent hang | PASS |
| 2 | With panics: no silent hang, every print can finish (`NoSilentHang`, `PanicPrintNeverBlocks`) | a silent hang after a panic | FOUND `alone-print` |
| 3 | Every `park()` returns, every parked core resumes, boot ends (`ParkReturns`, `ParkedResumes`, `BootFinishes`) | a stuck caller | PASS with finite parks; FOUND `claim-starves`, `back-to-back` without |
| 3 | Every panic reaches a reset (`PanicResets`) | no reboot | PASS with the `alone-print` fix only |
| 3 | A claim wait never spans the other core's hold (`ClaimWaitSpansNoHold`) | a spurious "could not claim" panic | FOUND `claim-spans-hold` |
| 4 | No software reset with a stall field set (`NoResetWhileStalled`, `NeverStranded`) | the chip stays dead until a power cycle | PASS; FOUND `usb-reset-strands` for a reset from outside |
| 5 | A park called masked or nested ends in a panic (`MisuseCaught`) | a hang on a misuse | PASS |
| 6 | A park that parks nothing happens only while the app core runs no code (`AloneMeansAlone`) | a flash write while the app core runs from flash | PASS |

Each property was seen to fail: `check --mutants` removes the claim's
compare-exchange (`MutualExclusion` fails), the drop's wait for `ANSWERED`
(`ParkedWhileHeld` fails), the rule that the level-3 answer cannot preempt a
level-5 lock (`ParkedWhileHeld` fails), the unpark before the reset
(`NeverStranded` fails, which is the stranding bug the device found in PR 593),
and park's two asserts (`MisuseCaught` fails).

## Findings

The script reproduces each one as `FOUND`. Paths are TLC's shortest.

PR 593 merged fixes for three of them, and the model still describes the code
before them: `LAUNCHED` for alone-print (the code now matches `fixed.cfg`),
the RWDT armed before the hard stall for usb-reset-strands, and the `ANSWERS`
counter that restarts the claim deadline for claim-spans-hold. Line numbers
below are from before those fixes.

**alone-print: a double panic during boot can hang silently.**
`stop_other_for_panic` (cores.rs:251) and `reset_after_panic` (cores.rs:277)
treat `STARTED` false as "the app core is not running". `STARTED` is stored at
cores.rs:131, after the app core has run esp-rtos's scheduler setup and bound
its handler. From `start_second_core` (cores.rs:128) until then, the app core
runs code that neither function stops. Path:
1. Boot clears the stalls, binds the radio answer and starts the app core.
2. On the radio core, still in `start_app`, code takes the critical section.
3. It panics inside it.
4. The app core panics in its scheduler setup.
5. The app core wins `HOOK_ENTERED`. The radio core loses it and spins at
   crash_rtc.rs:238-240, still holding the critical section.
6. The app core's `stop_other_for_panic` sees `STARTED` false and returns
   `Alone`.
7. Its `println` (crash_rtc.rs:281) waits forever for the critical section.

The mirror path also exists: the radio core panics in that window, through
the 1 s deadlines at cores.rs:138 or esp-rtos lib.rs:508-517, while the app
core panics inside a lock. Both need two panics, and the crash record is
stored before the print. Fix: store a new `LAUNCHED` flag (Release) just
before cores.rs:128, and test it in place of `STARTED` at cores.rs:251 and
cores.rs:277. An app core launched without a bound handler does not answer,
so the radio core stalls it, skips the print and releases it before the reset.
`fixed.cfg` models this fix (`FixAlone`). It passes everything, including
`PanicResets`.

**usb-reset-strands: the documented window.** A panic on the app core stalls
the radio core (cores.rs:268), then runs the rest of the handler (backtrace,
two stores, `Cache_WriteBack_All`, crash_rtc.rs:242-296) before the unpark
(cores.rs:278). A reset from outside in that span, from the USB host or a
timer-group watchdog, keeps the RTC stall fields. The radio core then never
boots. This is the only reset with a stall set. A stalled app core is
harmless, because `clear_stalls` (board.rs:66) releases it, and so does
esp-hal's `start_app_core`. Path: the app core panics, the radio core does not
answer within 1 ms (it is masked), the app core stalls it, and the host
resets. To recover instead of stranding, arm the RTC watchdog with a
full-chip reset just before `park_core` (cores.rs:268). That reset also clears
the stall fields, and a USB core reset does not disarm it. Disarm it at boot
next to `clear_stalls`.

**claim-spans-hold: the claim deadline counts time spent parked.** The loser
of the compare-exchange answers from inside its claim loop
(cores.rs:196-204), as designed. Its 1 s deadline, started at cores.rs:195,
keeps counting through the winner's whole hold. Path: both cores call park;
the app core wins and raises; the radio core, in its claim loop, takes the
answer. A hold longer than 1 s of the loser's cycles then makes the loser
panic with "could not claim a park within 1 s", although nothing is wrong.
The only hold near 1 s is light sleep (power.rs:349-354, 10 to 12 s). The CPU
clock is probably gated while it sleeps (inferred, not measured), so the
risky cases are a slow entry, a rejection or a timeout. It is reachable today
with `TEST 42` during `POWER SLEEP`. Fix: restart `began` when the core
returns from its own answer handler. For example, the handler bumps a
per-core counter at cores.rs:363, and the loop compares it.

**claim-starves: nothing orders two claimants.** With unbounded parks, a core
can lose every compare-exchange. The winner drops (cores.rs:230) and claims
again before the loser, still leaving its handler, retries. The 1 s deadline
then turns this into a spurious panic. A sector-by-sector erase
(storage.rs:135-140) is that kind of claimer. Whether the hardware takes this
path depends on cycle counts the model does not have. Fix if it shows up: a
turn flag (Peterson's algorithm). Set `WANTS[me]` before the loop at
cores.rs:195 and clear it after the win. A core that held the last park waits
while `WANTS[other]` is set.

**back-to-back: back-to-back parks give the parked core no instruction.** The
answer request is level-triggered. If the next park's raise lands before the
parked core's handler returns, the core re-enters the handler on `rfi`. Its
thread and its own interrupts wait out the whole run of parks. storage.rs:131-
133 says "the other core runs between sectors", but nothing guarantees it. In
PR 593 the parked core is the idle app core, so no harm. In PR 3 it is the
radio core during a multi-sector erase, and its UART interrupts wait too. The
8 KiB GPS ring fills in about 89 ms. Fix: measure first (count radio-core
interrupts during a 16-sector erase). If they starve, leave a gap of some tens
of µs between sectors in storage.rs:135-140.

**Observation.** The model never needs `|| PANICKING` (cores.rs:360). A
handler that leaves during a panic re-enters at once, because the panic's
raise (cores.rs:256) is still pending when it restores `INTENABLE`. It costs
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
- The atomics, with real names: `STARTED`, `OWNER`, `ANSWERED`, `RELEASE`,
  `PANICKING`, `HOOK_ENTERED`. They are sequentially consistent here. Every
  flag that a decision reads uses Acquire and Release, and internal SRAM on
  the S3 has no data cache.
- Panics on either core at any step: in a lock, while holding, waiting for or
  answering a claim, during boot, a second panic on the other core, and a
  nested panic in the handler. A deadline panic is one of these. The 1 ms
  panic wait can expire at any time.
- Callers: flash program and each sector erase (storage.rs:120, 136), light
  sleep (power.rs:349), the SD clock gate (sdmmc.rs:1320), the probe
  (probe.rs:85), and the crash copy before `start_app` (board.rs:71). Each
  core parks in both directions, which covers PR 3's writer on the app core.

## What is left out

- Time. Deadlines are panics that may happen at any moment, so a pass says
  nothing about whether 1 s or 1 ms is long enough. `claim-spans-hold` stands
  in for the one timing hazard the model can see.
- What a section does: the flash ROM call, the sleep and the SD gate are one
  step each, plus any lock sections.
- Threads other than each core's main thread calling `park`. Today only the
  pinned main threads do (esp-rtos pins both, task/mod.rs:619). A park from an
  unpinned thread could migrate onto the core it parks.
- esp-rtos scheduler internals, higher interrupt levels (4 to 7), the debug
  watchpoint, and whether the answer path is in RAM.
- `ACCESS` gating between sleep and flash (power.rs). The model lets every
  caller overlap.

## Bounds and run time

| Config | Bounds | States | Time |
| --- | --- | --- | --- |
| `live.cfg` | no faults, 3 parks per core, 1 boot, `SpecStrongClaim` | 9,490 | 6 s |
| `misuse.cfg` | 1 masked or nested park per core | 2,278 | 2 s |
| `faults.cfg` | 2 panics per boot, 2 boots, 2 parks per core per boot | 401,898 | 5 s |
| `fixed.cfg` | as faults with the fix, 1 park, liveness of panics | 122,962 | 35 s |
| `findings/*.cfg` | one finding each, one worker for the shortest path | small | 1 to 3 s each |

`Spec` gives thread and lock steps strong fairness: interrupts may run
between any two steps, but not forever. The claim has weak fairness in `Spec`
and strong fairness in `SpecStrongClaim`. Calling park, starting a lock, a
panic and an outside reset are never forced.

## Action to code

| Action | Code |
| --- | --- |
| `ClearStalls` | board.rs:66 `clear_stalls`, cores.rs:290-294 |
| `BindRadio` | cores.rs:125-126 |
| `StartCore` | cores.rs:128 `start_second_core`; esp-hal `start_app_core` unparks the app core |
| `WaitSched` | esp-rtos 0.4.0 lib.rs:505-517 |
| `WaitStarted` | cores.rs:136-143 |
| `AppScheduler` | esp-rtos lib.rs:564-575 |
| `BindApp`, `SetStarted` | cores.rs:129-130, 131 |
| `CallPark` | storage.rs:120, 136; power.rs:349; sdmmc.rs:1320; probe.rs:85 |
| `CallParkMasked`, `CallParkNested` | misuse only |
| `ParkAssert` | cores.rs:177-192 |
| `Claim` | cores.rs:195-204 |
| `Raise` | cores.rs:205, 329-333 |
| `GotAnswer` | cores.rs:206-212 |
| `EndHold`, `EndHoldAlone` | the section ends; cores.rs:182-187 for `Parked { other: None }` |
| `DropRelease`, `DropWait`, `DropOwner` | cores.rs:226, 227-229, 230 |
| `TakeAnswer` | level-3 entry into `answer_radio` / `answer_app`, cores.rs:335-343 |
| `AnswerClear`, `AnswerStore` | cores.rs:354-357, 359 |
| `AnswerLeave`, `AnswerClearRelease`, `AnswerClearAnswered`, `AnswerRestore` | cores.rs:360-362, 363, 364, 366 |
| `LockEnter`, `LockGet`, `LockExit` | any `critical_section::with`, heap, scheduler, esp-storage lock |
| `Panic`, `NestedPanic` | any panic; crash_rtc.rs:237 for a nested one |
| `PanicMask`, `PanicHook` | crash_rtc.rs:232, 235-240 |
| `StopCheckStarted`, `StopSetPanicking`, `StopRaise` | cores.rs:251-253, 255, 256 |
| `StopAnswered`, `StopTimeout` | cores.rs:258-264, 263-269 |
| `PanicPrint` | crash_rtc.rs:242-295 |
| `PanicUnpark`, `PanicReset` | cores.rs:277-279, 280 |
| `ExternalReset`, `Reboot` | USB or watchdog reset; ROM boot of the radio core |

## The park, as a statechart

```mermaid
stateDiagram-v2
    direction LR
    state "Claimant thread" as T {
        [*] --> Idle
        Idle --> Assert: park()
        Assert --> HoldAlone: STARTED false
        Assert --> Claim: STARTED true
        Claim --> Claim: CAS lost (answers if raised)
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
        Leave --> Running: RELEASE = false, ANSWERED = false, restore
    }
```

## Keeping it true

The [park-protocol skill](../../../.agents/skills/park-protocol/SKILL.md) says
when to rerun this check and how to update the model. The model was last
confirmed against the code at commit `1e5d228b2`.
