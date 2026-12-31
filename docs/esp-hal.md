# esp-hal fork

Cargo's root `[patch.crates-io]` takes `esp-hal`, `xtensa-lx-rt` and `esp-rtos` from
[this pinned fork commit](https://github.com/patrikduksin/esp-hal/commit/de7e7d808687f5a3375d20d08a93a286f6ed02ae)
on branch `cycling/pin-every-task`. The branch is the esp-hal
1.2.2 release (upstream tag `esp-hal-v1.2.2`, commit `915465df59aee91b627fe538f0b442e56c7f4fc9`)
plus five commits:

1. the bounded light sleep below (`22a9b7da`, the tip of `c606-light-sleep-esp-hal-v1.2.2`);
2. a cherry-pick of upstream esp-rs/esp-hal#6497 (`8a70d09f`), for rustc 1.99 and later;
3. registry dependencies in `xtensa-lx-rt/Cargo.toml`;
4. every esp-rtos task pinned to a core, with registry dependencies in
   `esp-rtos/Cargo.toml` (`31065ebc`);
5. an expired time slice retired once its core is told (`de7e7d80`).

The fork keeps the upstream MIT/Apache-2.0 licenses. Its `xtensa-lx-rt` is
the crates.io 0.23.0 release, which esp-hal 1.2.2 depends on, plus #6497.

## Startup code on rustc 1.99 and later (#6497)

rustc 1.99 no longer emits a module's `global_asm!` blocks in source order.
Without the fix, `__pre_init` fails to link ("l32r: literal placed after use"),
and xtensa-lx-rt's `Reset` ends after `.data` init, so it never sets VECBASE or
calls `__post_init` and `main`. The fix keeps each sequence in one block, in
`esp-hal/src/soc/mod.rs` and `xtensa-lx-rt/src/lib.rs`. Upstream merged it on
2026-10-15, after esp-hal 1.2.2 and xtensa-lx-rt 0.23.0. Drop the cherry-pick
when the next esp-hal release includes it, and drop the `xtensa-lx-rt` override
when its next release does.

## Bounded light sleep: why

esp-hal 1.2.2 has a `LowPower` driver whose `sleep_light` returns nothing. It
reports neither a rejected request nor one that never completes, and waits for
the hardware with no deadline. The device must know whether its timed sleep
happened before it resumes peripheral work. Upstream `main` returns only
`Ended` or `Refused` and still has no deadline. Keep the esp-hal override until
an upstream release supplies the behavior below.

## Bounded light sleep: what remains

`LowPower::sleep_light_with_status(config, timeout)`, in
`esp-hal/src/rtc_cntl/sleep/mod.rs`, for the ESP32-S3 only:

- clears stale sleep wakeup and reject interrupts before the request;
- waits for a wakeup or a rejection under an RTC deadline;
- on deadline expiry, cancels sleep admission and reports `TimedOut`, which is
  not proof that the chip did not sleep;
- returns `Woke`, `Rejected`, `TimedOut` or `NoWakeupSource` as a
  `LightSleepOutcome`.

Everything else comes from 1.2.2. The entry reuses its wakeup-enable mask,
source hooks, `RtcSleepConfig::apply`, `start_sleep` and `finish_sleep`. It
records the wake the way `sleep_light` does, so upstream `wakeup_cause` names
the source. The firmware arms the timer with `set_wakeup_deadline`, builds the
retained light-sleep configuration from the public `RtcSleepConfig` setters, and
measures elapsed RTC time with `Rtc::time_since_power_up`
(`packages/firmware/c606/src/drivers/sleep.rs`).

The fork also changes `esp-hal/Cargo.toml`, `xtensa-lx-rt/Cargo.toml` and
`esp-rtos/Cargo.toml`: it
replaces the sibling-crate path dependencies with their registry versions.
Without that, a git dependency brings second copies of those crates from the
checkout; for `esp-rom-sys`, Cargo rejects two packages that link `esp_rom_sys`.

## Every esp-rtos task pinned to a core

esp-rtos 0.4.0 lets a task created without core affinity run on either core
once the second core runs the scheduler. esp-radio creates such tasks for the
radio blobs (`_task_create`, or a core id of 2 or more). That is unsafe on
Xtensa: a core switching away from a task releases the scheduler lock and then
still runs on the task's stack until `rfe`, restoring the next task from a
trap frame just below the task's saved stack pointer. If the other core resumes
the task in that window, the task's first frames overwrite the trap frame and
the first core loads a garbage stack pointer: a silent double-exception loop
(PR 593). `SchedulerState::create_task` in `esp-rtos/src/scheduler.rs` now pins
a task without affinity to the core that creates it, so no task ever changes
cores. Keep the commit until upstream esp-rtos stops migrating tasks or keeps
the switching core off the old stack; it is also why the app core runs only
its own main task.

## An expired time slice never holds the alarm

esp-rtos 0.4.0's `timer_tick_handler` (`esp-rtos/src/timer/mod.rs`) triggers
the scheduler on a core whose time slice ran out, then re-arms the alarm for
the earliest due time, which still includes that slice. Only the core's own
scheduler run sets a new slice. While the radio core holds the app core parked,
the app core's interrupts are masked and its scheduler cannot run, so the alarm
stays armed in the past and the radio core loops in the tick handler, never
returning to the thread that holds the park (PR 595). The handler now sets the
core's slice target to `u64::MAX` right after triggering it. The trigger is a
latched interrupt (`SW_INTERRUPT` on the same core, `FROM_CPU_INTR` on the
other), and `run_scheduler` always ends by setting the core's next slice, so a
core that can run loses nothing. This holds on single-core chips too, where the
trigger is always the same-core yield.

The app core's main thread also runs alone at priority 1
(`packages/firmware/c606/src/cores.rs`), so it never gets a slice in the first place;
the fork commit is what makes a slice on a parked core harmless if one ever
does come due. Keep the commit until upstream esp-rtos stops counting a
delivered slice in its next alarm.

## Caller obligations and limits

- The caller arms a wakeup source first, and must quiesce DMA and radios and
  prevent concurrent interrupts and task switching.
- Unlike `sleep_light`, the entry does not suspend the UARTs or advance the
  system timer by the time slept. It does not stop a second running CPU.
- Only hardware validation can establish successful entry, wake and recovery on
  C606.
