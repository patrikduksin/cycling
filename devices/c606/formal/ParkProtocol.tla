---------------------------- MODULE ParkProtocol ----------------------------
(***************************************************************************)
(* The two-core park protocol of devices/c606/src/cores.rs, its callers,   *)
(* the panic handler in drivers/crash_rtc.rs and the boot order in         *)
(* board.rs and main.rs, with the ESP32-S3 behaviour they rely on.         *)
(*                                                                         *)
(* One step of this model is one indivisible step of the code: one atomic  *)
(* load, store or compare-exchange, one register write, or one interrupt   *)
(* entry. README.md maps every action to its line.                         *)
(*                                                                         *)
(* Hardware rules the model encodes:                                       *)
(* - A core that is stalled in hardware (RTC stall fields) takes no step.  *)
(* - Every lock (critical section, heap, scheduler, esp-storage) masks its *)
(*   core to level 5 and spins across cores (esp-sync raw.rs `rsil 5`).   *)
(*   One shared lock stands for all of them: the protocol only needs to   *)
(*   know whether a core is inside one, or spinning for one.               *)
(* - The answer interrupt is level 3: it preempts a core that is not in a  *)
(*   lock, whose INTENABLE is not cleared and whose handler is bound. A    *)
(*   pending, deliverable answer is taken before the core runs anything    *)
(*   else.                                                                 *)
(* - Only each core's main thread calls park (esp-rtos pins both; see      *)
(*   README). Other threads and interrupt handlers on a core appear only   *)
(*   as lock sections, which may start whenever the core is unmasked.      *)
(* - The atomics are sequentially consistent here. The code uses Acquire   *)
(*   and Release on every flag a decision reads, and internal SRAM on the  *)
(*   S3 has no data cache, so no weaker outcome is reachable.              *)
(* - The RTC watchdog, once armed, may fire at any moment until disarmed;  *)
(*   its stage 0 is a system reset that also resets the RTC domain, so it  *)
(*   clears the stall fields (esp-hal rtc_cntl Rwdt::set_enabled).         *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
    Faults,     \* panics at any step, deadline panics included
    MaxResets,  \* resets from outside (USB, watchdog) per run
    MaxPanics,  \* panics per boot, nested ones included
    MaxBoots,   \* boots, the first included
    Repeat,     \* TRUE: callers park forever (liveness); FALSE: MaxParks each
    MaxParks,
    AppParks,   \* the app core calls park (TEST 42 probe now, the writer in PR 3)
    Misuse,     \* callers may also call park masked or nested
    Asserts,    \* FALSE: mutation with park's two asserts removed
    Spacing     \* TRUE: a core parks again only after the other left its handler

Cores == {0, 1}
Nobody == 2
Other(c) == 1 - c

VARIABLES
    started,    \* STARTED
    owner,      \* OWNER
    answered,   \* ANSWERED[core]
    release,    \* RELEASE[core]
    panicking,  \* PANICKING
    hook,       \* crash_rtc HOOK_ENTERED
    request,    \* FROM_CPU_INTR answer request pending, by target core
    bound,      \* the core's answer interrupt is bound and enabled on it
    stall,      \* RTC stall fields (sw_stall_*cpu_c0/c1), by core
    inten,      \* the core's INTENABLE is not 0
    lockHolder, \* which core holds the shared lock, or Nobody
    lk,         \* by core: "none" | "spin" (masked, waiting) | "held" | "thread"
    th,         \* by core: main thread program counter
    ret,        \* by core: where the thread goes when its park drops
    mis,        \* by core: "none" | "masked" | "nested", for the current call
    isr,        \* by core: answer handler program counter, "none" outside it
    ph,         \* by core: panic handler program counter, "none" outside it
    stopped,    \* by core: what stop_other_for_panic returned
    sched1,     \* esp-rtos: the app core's scheduler is active
    parks,      \* by core: parks called this boot
    panics,     \* panics this boot
    resets,     \* external resets so far
    boots,
    sys,        \* "run" | "reset" | "stranded"
    fresh,      \* by core: ANSWERS[core] moved since the claim loop read it
    spanned,    \* ghost, by core: the claim deadline spans a hold the other
                \* core finished: "no" | "seen" (the loop's next ANSWERS read
                \* sees it) | "unseen" (it landed after that read or before
                \* the snapshot)
    rwdt        \* the RTC watchdog is armed

vars == <<started, owner, answered, release, panicking, hook, request, bound,
          stall, inten, lockHolder, lk, th, ret, mis, isr, ph, stopped, sched1,
          parks, panics, resets, boots, sys, fresh, spanned, rwdt>>

\* Program counters ---------------------------------------------------------
ClaimLoop == {"claimSnap", "claim", "claimRead", "claimCheck"}
Waiting == {"claimBegin", "raise", "waitAns"} \cup ClaimLoop
Holding == {"hold", "dropRel", "dropWait", "dropOwner"}
InPark  == {"assert"} \cup Waiting \cup Holding \cup {"holdAlone"}
Rest    == {"pre", "idle"}

Init ==
    /\ started = FALSE
    /\ owner = Nobody
    /\ answered = [c \in Cores |-> FALSE]
    /\ release = [c \in Cores |-> FALSE]
    /\ panicking = FALSE
    /\ hook = Nobody
    /\ request = [c \in Cores |-> FALSE]
    /\ bound = [c \in Cores |-> FALSE]
    /\ stall = [c \in Cores |-> FALSE]
    /\ inten = [c \in Cores |-> TRUE]
    /\ lockHolder = Nobody
    /\ lk = [c \in Cores |-> "none"]
    /\ th = [c \in Cores |-> IF c = 0 THEN "clear" ELSE "off"]
    /\ ret = [c \in Cores |-> "idle"]
    /\ mis = [c \in Cores |-> "none"]
    /\ isr = [c \in Cores |-> "none"]
    /\ ph = [c \in Cores |-> "none"]
    /\ stopped = [c \in Cores |-> "none"]
    /\ sched1 = FALSE
    /\ parks = [c \in Cores |-> 0]
    /\ panics = 0
    /\ resets = 0
    /\ boots = 1
    /\ sys = "run"
    /\ fresh = [c \in Cores |-> FALSE]
    /\ spanned = [c \in Cores |-> "no"]
    /\ rwdt = FALSE

\* Execution rules ----------------------------------------------------------
Live(c) == sys = "run" /\ ~stall[c] /\ th[c] # "off"

\* The answer interrupt is pending and the core would take it now.
AnswerDue(c) ==
    /\ Live(c) /\ request[c] /\ bound[c] /\ inten[c]
    /\ lk[c] = "none" /\ isr[c] = "none" /\ ph[c] = "none"

\* The main thread may take its next step.
Runs(c) ==
    /\ Live(c) /\ isr[c] = "none" /\ ph[c] = "none"
    /\ lk[c] \in {"none", "thread"} /\ ~AnswerDue(c)

\* Some unmasked code on the core (thread or interrupt) may start a lock.
Free(c) ==
    /\ Live(c) /\ isr[c] = "none" /\ ph[c] = "none"
    /\ lk[c] = "none" /\ ~AnswerDue(c)

\* LAUNCHED, stored just before esp_rtos::start_second_core (cores.rs:136):
\* the app core may be running code from here on. It is true exactly from
\* the Launch step to the next reboot, so the model derives it.
Launched == th[0] = "startCore" \/ th[1] # "off"

Goto(c, pc) == th' = [th EXCEPT ![c] = pc]

\* Boot on the radio core: board::init, then main ---------------------------

\* board.rs:68 cores::clear_stalls (cores.rs:307-311)
ClearStalls ==
    /\ Runs(0) /\ th[0] = "clear"
    /\ stall' = [c \in Cores |-> FALSE]
    /\ Goto(0, "pre")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, inten, lockHolder, lk, ret, mis, isr, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* main.rs:97 start_app: cores.rs:133-134 bind answer_radio on the radio core
BindRadio ==
    /\ Runs(0) /\ th[0] = "pre"
    /\ bound' = [bound EXCEPT ![0] = TRUE]
    /\ Goto(0, "launch")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   stall, inten, lockHolder, lk, ret, mis, isr, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:136 LAUNCHED.store(true, Release); see Launched.
Launch ==
    /\ Runs(0) /\ th[0] = "launch"
    /\ Goto(0, "startCore")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* cores.rs:137 esp_rtos::start_second_core -> esp-hal start_app_core:
\* start_core1, then unpark_core(AppCpu) (multi_core.rs). The app core runs.
StartCore ==
    /\ Runs(0) /\ th[0] = "startCore"
    /\ th' = [th EXCEPT ![0] = "waitSched", ![1] = "c1sched"]
    /\ stall' = [stall EXCEPT ![1] = FALSE]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, inten, lockHolder, lk, ret, mis, isr, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* esp-rtos lib.rs:505-517 wait_for_second_core_scheduler (1 s, then panic)
WaitSched ==
    /\ Runs(0) /\ th[0] = "waitSched" /\ sched1
    /\ Goto(0, "waitStarted")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* cores.rs:145-152 wait for STARTED (1 s, then panic)
WaitStarted ==
    /\ Runs(0) /\ th[0] = "waitStarted" /\ started
    /\ Goto(0, "idle")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* Boot on the app core ------------------------------------------------------

\* esp-rtos lib.rs:564-575: setup_smp, active_cores = All
AppScheduler ==
    /\ Runs(1) /\ th[1] = "c1sched"
    /\ sched1' = TRUE
    /\ Goto(1, "c1bind")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:138-139 bind answer_app on the app core
BindApp ==
    /\ Runs(1) /\ th[1] = "c1bind"
    /\ bound' = [bound EXCEPT ![1] = TRUE]
    /\ Goto(1, "c1start")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   stall, inten, lockHolder, lk, ret, mis, isr, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:140 STARTED.store(true, Release)
SetStarted ==
    /\ Runs(1) /\ th[1] = "c1start"
    /\ started' = TRUE
    /\ Goto(1, "idle")
    /\ UNCHANGED <<owner, answered, release, panicking, hook, request, bound,
                   stall, inten, lockHolder, lk, ret, mis, isr, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* Callers -------------------------------------------------------------------
\* Radio core, before start_app: the crash copy (board.rs:74) and any other
\* write; after it: settings writes, light sleep (power.rs:349), the SD clock
\* gate (sdmmc.rs:1320) and the probe. App core: the probe (probe.rs:85) and,
\* in PR 3, every flash write. Each call parks once (storage.rs:120, one per
\* sector at storage.rs:136).
CanCall(c) ==
    /\ th[c] \in Rest
    /\ (c = 1 => AppParks)
    /\ (Repeat \/ parks[c] < MaxParks)
    /\ (Spacing => isr[Other(c)] = "none")

Call(c, how) ==
    /\ Runs(c) /\ CanCall(c) /\ lk[c] = "none"
    /\ ret' = [ret EXCEPT ![c] = th[c]]
    /\ mis' = [mis EXCEPT ![c] = how]
    /\ parks' = IF Repeat THEN parks ELSE [parks EXCEPT ![c] = @ + 1]
    /\ Goto(c, "assert")

CallPark(c) ==
    /\ Call(c, "none")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, isr, ph, stopped,
                   sched1, panics, resets, boots, sys, fresh, spanned, rwdt>>

\* Misuse: the caller holds a lock (masked to 5) when it calls park.
CallParkMasked(c) ==
    /\ Misuse /\ lockHolder = Nobody
    /\ Call(c, "masked")
    /\ lockHolder' = c
    /\ lk' = [lk EXCEPT ![c] = "thread"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, isr, ph, stopped, sched1, panics,
                   resets, boots, sys, fresh, spanned, rwdt>>

\* Misuse: park again while holding one (on the same core).
CallParkNested(c) ==
    /\ Misuse /\ Runs(c) /\ th[c] = "hold"
    /\ mis' = [mis EXCEPT ![c] = "nested"]
    /\ Goto(c, "assert")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, isr, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* park() --------------------------------------------------------------------

\* cores.rs:186-201: assert unmasked, then STARTED, then assert not nested.
\* A failing assert is a panic (the panic handler starts at "mask").
ParkAssert(c) ==
    /\ Runs(c) /\ th[c] = "assert"
    /\ LET maskedFails == Asserts /\ mis[c] = "masked"
           alone == ~started
           nestedFails == Asserts /\ ~alone /\ owner = c
       IN IF maskedFails \/ nestedFails
          THEN /\ ph' = [ph EXCEPT ![c] = "mask"]
               /\ UNCHANGED th
          ELSE /\ Goto(c, IF alone THEN "holdAlone" ELSE "claimBegin")
               /\ UNCHANGED ph
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* The claim loop. The deadline is a panic, possible at any step; the ghost
\* `spanned` says whether it would count a hold the other core finished
\* while this one answered from inside the loop.

\* cores.rs:204 `let mut began = cycles();`: the deadline starts.
ClaimBegin(c) ==
    /\ Runs(c) /\ th[c] = "claimBegin"
    /\ spanned' = [spanned EXCEPT ![c] = "no"]
    /\ Goto(c, "claimSnap")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   rwdt>>

\* cores.rs:205 `let mut answered = ANSWERS[me].load(Relaxed);`
ClaimSnap(c) ==
    /\ Runs(c) /\ th[c] = "claimSnap"
    /\ fresh' = [fresh EXCEPT ![c] = FALSE]
    /\ Goto(c, "claim")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, spanned,
                   rwdt>>

\* cores.rs:206-208: compare_exchange(NOBODY, me, Acquire, Relaxed) wins.
Claim(c) ==
    /\ Runs(c) /\ th[c] = "claim" /\ owner = Nobody
    /\ owner' = c
    /\ fresh' = [fresh EXCEPT ![c] = FALSE]
    /\ spanned' = [spanned EXCEPT ![c] = "no"]
    /\ Goto(c, "raise")
    /\ UNCHANGED <<started, answered, release, panicking, hook, request, bound,
                   stall, inten, lockHolder, lk, ret, mis, isr, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, rwdt>>

\* The same compare-exchange loses: the other core owns the park.
ClaimLose(c) ==
    /\ Runs(c) /\ th[c] = "claim" /\ owner # Nobody
    /\ Goto(c, "claimRead")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* cores.rs:210-214: read ANSWERS[me]; if it moved, restart `began`.
ClaimRead(c) ==
    /\ Runs(c) /\ th[c] = "claimRead"
    /\ fresh' = [fresh EXCEPT ![c] = FALSE]
    /\ spanned' = IF fresh[c] THEN [spanned EXCEPT ![c] = "no"] ELSE spanned
    /\ Goto(c, "claimCheck")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, rwdt>>

\* cores.rs:215-218: read the cycle counter against `began`, spin, retry.
ClaimCheck(c) ==
    /\ Runs(c) /\ th[c] = "claimCheck"
    /\ Goto(c, "claim")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* cores.rs:220, 346-350: raise the other core's FROM_CPU_INTR, read back.
Raise(c) ==
    /\ Runs(c) /\ th[c] = "raise"
    /\ request' = [request EXCEPT ![Other(c)] = TRUE]
    /\ Goto(c, "waitAns")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, bound,
                   stall, inten, lockHolder, lk, ret, mis, isr, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:221-227: wait for ANSWERED[other] (Acquire); deadline is a panic.
GotAnswer(c) ==
    /\ Runs(c) /\ th[c] = "waitAns" /\ answered[Other(c)]
    /\ Goto(c, "hold")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* The caller's section: write_nor / one sector erase (storage.rs:120-123,
\* 136-139), sleep::enter (power.rs:349-354), the SDIO gate (sdmmc.rs:1320-
\* 1327). Its own locks are lock sections; then Parked drops.
EndHold(c) ==
    /\ Runs(c) /\ th[c] = "hold"
    /\ Goto(c, "dropRel")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* cores.rs:191-196: STARTED was false, Parked { other: None }; its drop is
\* a no-op (cores.rs:238-240).
EndHoldAlone(c) ==
    /\ Runs(c) /\ th[c] = "holdAlone"
    /\ Goto(c, ret[c])
    /\ mis' = [mis EXCEPT ![c] = "none"]
    /\ lockHolder' = IF lk[c] = "thread" THEN Nobody ELSE lockHolder
    /\ lk' = [lk EXCEPT ![c] = "none"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, ret, isr, ph, stopped, sched1, parks,
                   panics, resets, boots, sys, fresh, spanned, rwdt>>

\* Parked::drop -------------------------------------------------------------

\* cores.rs:241 RELEASE[other].store(true, Release)
DropRelease(c) ==
    /\ Runs(c) /\ th[c] = "dropRel"
    /\ release' = [release EXCEPT ![Other(c)] = TRUE]
    /\ Goto(c, "dropWait")
    /\ UNCHANGED <<started, owner, answered, panicking, hook, request, bound,
                   stall, inten, lockHolder, lk, ret, mis, isr, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:242-244 wait until ANSWERED[other] is false (no deadline)
DropWait(c) ==
    /\ Runs(c) /\ th[c] = "dropWait" /\ ~answered[Other(c)]
    /\ Goto(c, "dropOwner")
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* cores.rs:245 OWNER.store(NOBODY, Release)
DropOwner(c) ==
    /\ Runs(c) /\ th[c] = "dropOwner"
    /\ owner' = Nobody
    /\ Goto(c, ret[c])
    /\ mis' = [mis EXCEPT ![c] = "none"]
    /\ lockHolder' = IF lk[c] = "thread" THEN Nobody ELSE lockHolder
    /\ lk' = [lk EXCEPT ![c] = "none"]
    /\ UNCHANGED <<started, answered, release, panicking, hook, request, bound,
                   stall, inten, ret, isr, ph, stopped, sched1, parks, panics,
                   resets, boots, sys, fresh, spanned, rwdt>>

\* The answer handler, cores.rs:352-385 --------------------------------------

\* Interrupt entry at level 3 (the vector and esp-hal's dispatch, from RAM).
TakeAnswer(c) ==
    /\ AnswerDue(c)
    /\ isr' = [isr EXCEPT ![c] = "clear"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

HandlerStep(c, from) == Live(c) /\ isr[c] = from

\* cores.rs:371-374 clear the request, then INTENABLE = 0
AnswerClear(c) ==
    /\ HandlerStep(c, "clear")
    /\ request' = [request EXCEPT ![c] = FALSE]
    /\ inten' = [inten EXCEPT ![c] = FALSE]
    /\ isr' = [isr EXCEPT ![c] = "store"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, bound,
                   stall, lockHolder, lk, th, ret, mis, ph, stopped, sched1,
                   parks, panics, resets, boots, sys, fresh, spanned, rwdt>>

\* cores.rs:376 ANSWERED[me].store(true, Release)
AnswerStore(c) ==
    /\ HandlerStep(c, "store")
    /\ answered' = [answered EXCEPT ![c] = TRUE]
    /\ isr' = [isr EXCEPT ![c] = "spin"]
    /\ UNCHANGED <<started, owner, release, panicking, hook, request, bound,
                   stall, inten, lockHolder, lk, th, ret, mis, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:377-379 spin while !RELEASE[me] || PANICKING
AnswerLeave(c) ==
    /\ HandlerStep(c, "spin") /\ release[c] /\ ~panicking
    /\ isr' = [isr EXCEPT ![c] = "clrRel"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* cores.rs:380 RELEASE[me].store(false, Relaxed)
AnswerClearRelease(c) ==
    /\ HandlerStep(c, "clrRel")
    /\ release' = [release EXCEPT ![c] = FALSE]
    /\ isr' = [isr EXCEPT ![c] = "bump"]
    /\ UNCHANGED <<started, owner, answered, panicking, hook, request, bound,
                   stall, inten, lockHolder, lk, th, ret, mis, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:381 ANSWERS[me].fetch_add(1, Relaxed): the hold is over. If the
\* thread was in its claim loop, the deadline it started spans that hold;
\* the loop's next ANSWERS read sees it only if the read has not run yet.
AnswerBump(c) ==
    /\ HandlerStep(c, "bump")
    /\ fresh' = IF th[c] \in ClaimLoop THEN [fresh EXCEPT ![c] = TRUE]
                ELSE fresh
    /\ spanned' =
        [spanned EXCEPT ![c] =
            CASE th[c] \in {"claim", "claimRead"} /\ @ = "no" -> "seen"
              [] th[c] \in {"claimSnap", "claimCheck"} -> "unseen"
              [] OTHER -> @]
    /\ isr' = [isr EXCEPT ![c] = "clrAns"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, rwdt>>

\* cores.rs:382 ANSWERED[me].store(false, Release)
AnswerClearAnswered(c) ==
    /\ HandlerStep(c, "clrAns")
    /\ answered' = [answered EXCEPT ![c] = FALSE]
    /\ isr' = [isr EXCEPT ![c] = "restore"]
    /\ UNCHANGED <<started, owner, release, panicking, hook, request, bound,
                   stall, inten, lockHolder, lk, th, ret, mis, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:384 restore INTENABLE, return from the interrupt
AnswerRestore(c) ==
    /\ HandlerStep(c, "restore")
    /\ inten' = [inten EXCEPT ![c] = TRUE]
    /\ isr' = [isr EXCEPT ![c] = "none"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, lockHolder, lk, th, ret, mis, ph, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* Locks: critical section, heap, scheduler, esp-storage, esp-println ---------

LockEnter(c) ==
    /\ Free(c)
    /\ lk' = [lk EXCEPT ![c] = "spin"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, th, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

LockGet(c) ==
    /\ sys = "run" /\ ~stall[c] /\ lk[c] = "spin" /\ lockHolder = Nobody
    /\ lk' = [lk EXCEPT ![c] = "held"]
    /\ lockHolder' = c
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, th, ret, mis, isr, ph, stopped, sched1,
                   parks, panics, resets, boots, sys, fresh, spanned, rwdt>>

LockExit(c) ==
    /\ sys = "run" /\ ~stall[c] /\ lk[c] = "held" /\ ph[c] = "none"
    /\ lk' = [lk EXCEPT ![c] = "none"]
    /\ lockHolder' = Nobody
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, th, ret, mis, isr, ph, stopped, sched1,
                   parks, panics, resets, boots, sys, fresh, spanned, rwdt>>

\* Panics and resets ---------------------------------------------------------

\* A panic on core c at any step it executes: an assert, an unwrap, a
\* deadline in park or start_app, inside a lock or not. Never inside the
\* answer handler, which runs only the RAM spin, nor while spinning for a lock.
Panic(c) ==
    /\ Faults /\ panics < MaxPanics
    /\ Live(c) /\ isr[c] = "none" /\ ph[c] = "none"
    /\ lk[c] # "spin" /\ ~AnswerDue(c)
    /\ ph' = [ph EXCEPT ![c] = "mask"]
    /\ panics' = panics + 1
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr,
                   stopped, sched1, parks, resets, boots, sys, fresh, spanned,
                   rwdt>>

PanicStep(c, from) == Live(c) /\ ph[c] = from

\* crash_rtc.rs:233 interrupt::disable()
PanicMask(c) ==
    /\ PanicStep(c, "mask")
    /\ inten' = [inten EXCEPT ![c] = FALSE]
    /\ ph' = [ph EXCEPT ![c] = "hook"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, lockHolder, lk, th, ret, mis, isr, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* crash_rtc.rs:235-240 HOOK_ENTERED compare_exchange
PanicHook(c) ==
    /\ PanicStep(c, "hook")
    /\ hook' = IF hook = Nobody THEN c ELSE hook
    /\ ph' = [ph EXCEPT ![c] = IF hook = Nobody THEN "stop"
                                ELSE IF hook = c THEN "unpark"
                                ELSE "spinForever"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* A panic inside the panic handler: crash_rtc.rs:237 resets at once.
NestedPanic(c) ==
    /\ Faults /\ panics < MaxPanics
    /\ ph[c] \in {"stop", "stopSet", "stopRaise", "stopWait", "arm", "freeze",
                  "print"}
    /\ Live(c)
    /\ ph' = [ph EXCEPT ![c] = "unpark"]
    /\ panics' = panics + 1
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr,
                   stopped, sched1, parks, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:266-268 LAUNCHED false: the app core never ran.
StopCheckLaunched(c) ==
    /\ PanicStep(c, "stop")
    /\ ph' = [ph EXCEPT ![c] = IF Launched THEN "stopSet" ELSE "print"]
    /\ stopped' = IF Launched THEN stopped
                  ELSE [stopped EXCEPT ![c] = "Alone"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:270 PANICKING.store(true, Release)
StopSetPanicking(c) ==
    /\ PanicStep(c, "stopSet")
    /\ panicking' = TRUE
    /\ ph' = [ph EXCEPT ![c] = "stopRaise"]
    /\ UNCHANGED <<started, owner, answered, release, hook, request, bound,
                   stall, inten, lockHolder, lk, th, ret, mis, isr, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:271 raise(other)
StopRaise(c) ==
    /\ PanicStep(c, "stopRaise")
    /\ request' = [request EXCEPT ![Other(c)] = TRUE]
    /\ ph' = [ph EXCEPT ![c] = "stopWait"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, bound,
                   stall, inten, lockHolder, lk, th, ret, mis, isr, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:272-280 the other answered within 1 ms
StopAnswered(c) ==
    /\ PanicStep(c, "stopWait") /\ answered[Other(c)]
    /\ stopped' = [stopped EXCEPT ![c] = "Answered"]
    /\ ph' = [ph EXCEPT ![c] = "print"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:278-280 the 1 ms elapsed: re-read ANSWERED.
StopTimeout(c) ==
    /\ PanicStep(c, "stopWait")
    /\ IF answered[Other(c)]
       THEN /\ stopped' = [stopped EXCEPT ![c] = "Answered"]
            /\ ph' = [ph EXCEPT ![c] = "print"]
       ELSE /\ ph' = [ph EXCEPT ![c] = "arm"]
            /\ UNCHANGED stopped
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:281 boot_watch::reset_chip_within(3 s): arm the RTC watchdog
\* (boot_watch.rs:195-200) before the stall.
StopArm(c) ==
    /\ PanicStep(c, "arm")
    /\ rwdt' = TRUE
    /\ ph' = [ph EXCEPT ![c] = "freeze"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned>>

\* cores.rs:284 park_core(other): set its stall fields.
StopFreeze(c) ==
    /\ PanicStep(c, "freeze")
    /\ stall' = [stall EXCEPT ![Other(c)] = TRUE]
    /\ stopped' = [stopped EXCEPT ![c] = "Frozen"]
    /\ ph' = [ph EXCEPT ![c] = "print"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, inten, lockHolder, lk, th, ret, mis, isr, sched1,
                   parks, panics, resets, boots, sys, fresh, spanned, rwdt>>

\* crash_rtc.rs:243-296 backtrace, store, print unless Frozen (esp-println
\* takes the critical section, re-entrant on this core), write back.
PanicPrint(c) ==
    /\ PanicStep(c, "print")
    /\ stopped[c] = "Frozen" \/ lockHolder \in {Nobody, c}
    /\ ph' = [ph EXCEPT ![c] = "unpark"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned, rwdt>>

\* cores.rs:293-294 reset_after_panic: unpark the other core if LAUNCHED
PanicUnpark(c) ==
    /\ PanicStep(c, "unpark")
    /\ stall' = IF Launched
                THEN [stall EXCEPT ![Other(c)] = FALSE] ELSE stall
    /\ ph' = [ph EXCEPT ![c] = IF Launched THEN "disarm" ELSE "reset"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, inten, lockHolder, lk, th, ret, mis, isr, stopped,
                   sched1, parks, panics, resets, boots, sys, fresh, spanned,
                   rwdt>>

\* cores.rs:295 boot_watch::disarm() (boot_watch.rs:203-205)
PanicDisarm(c) ==
    /\ PanicStep(c, "disarm")
    /\ rwdt' = FALSE
    /\ ph' = [ph EXCEPT ![c] = "reset"]
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr,
                   stopped, sched1, parks, panics, resets, boots, sys, fresh,
                   spanned>>

\* cores.rs:297 software_reset (RTC_SW_SYS_RESET keeps the RTC domain)
PanicReset(c) ==
    /\ PanicStep(c, "reset")
    /\ sys' = "reset"
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, fresh,
                   spanned, rwdt>>

\* A reset from outside at any step: USB-Serial-JTAG from the host, a
\* timer-group watchdog. It keeps the RTC domain, so the stall fields too.
ExternalReset ==
    /\ resets < MaxResets /\ sys = "run"
    /\ sys' = "reset"
    /\ resets' = resets + 1
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, stall, inten, lockHolder, lk, th, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, boots, fresh, spanned,
                   rwdt>>

\* The RTC watchdog fires: a system reset that also resets the RTC domain,
\* stall fields included. It may fire whenever it is armed, chip running
\* or not (a core reset from outside does not disarm it).
WatchdogReset ==
    /\ rwdt /\ sys # "stranded"
    /\ sys' = "reset"
    /\ stall' = [c \in Cores |-> FALSE]
    /\ rwdt' = FALSE
    /\ UNCHANGED <<started, owner, answered, release, panicking, hook, request,
                   bound, inten, lockHolder, lk, th, ret, mis, isr, ph,
                   stopped, sched1, parks, panics, resets, boots, fresh,
                   spanned>>

\* The ROM boots the radio core only if it is not stalled; RAM is reset,
\* the stall fields are not. A stalled radio core with the watchdog armed
\* waits for it; without, the chip is stranded until a power cycle. The
\* boot disarms the watchdog: esp_hal::init (board.rs:66, esp-hal lib.rs:773).
\* boot_watch::arm re-arms it for the boot; the model leaves that out.
Reboot ==
    /\ sys = "reset"
    /\ IF stall[0]
       THEN /\ ~rwdt
            /\ sys' = "stranded"
            /\ UNCHANGED <<started, owner, answered, release, panicking, hook,
                           request, bound, stall, inten, lockHolder, lk, th,
                           ret, mis, isr, ph, stopped, sched1, parks, panics,
                           resets, boots, fresh, spanned, rwdt>>
       ELSE /\ boots < MaxBoots
            /\ boots' = boots + 1
            /\ sys' = "run"
            /\ started' = FALSE /\ owner' = Nobody
            /\ answered' = [c \in Cores |-> FALSE]
            /\ release' = [c \in Cores |-> FALSE]
            /\ panicking' = FALSE /\ hook' = Nobody
            /\ request' = [c \in Cores |-> FALSE]
            /\ bound' = [c \in Cores |-> FALSE]
            /\ inten' = [c \in Cores |-> TRUE]
            /\ lockHolder' = Nobody
            /\ lk' = [c \in Cores |-> "none"]
            /\ th' = [c \in Cores |-> IF c = 0 THEN "clear" ELSE "off"]
            /\ ret' = [c \in Cores |-> "idle"]
            /\ mis' = [c \in Cores |-> "none"]
            /\ isr' = [c \in Cores |-> "none"]
            /\ ph' = [c \in Cores |-> "none"]
            /\ stopped' = [c \in Cores |-> "none"]
            /\ sched1' = FALSE
            /\ parks' = [c \in Cores |-> 0]
            /\ panics' = 0
            /\ fresh' = [c \in Cores |-> FALSE]
            /\ spanned' = [c \in Cores |-> "no"]
            /\ rwdt' = FALSE
            /\ UNCHANGED <<stall, resets>>

\* Nothing left to do: every caller is at rest with its parks used up, or the
\* run ended in a reset this model does not follow further.
Finished ==
    \/ sys = "stranded"
    \/ sys = "reset" /\ ~stall[0] /\ boots >= MaxBoots
    \/ /\ sys = "run" /\ ~Repeat
       /\ \A c \in Cores : th[c] \in Rest \cup {"off"}
                           /\ isr[c] = "none" /\ ph[c] = "none"
       /\ th[0] = "idle"
       /\ parks[0] >= MaxParks /\ (AppParks => parks[1] >= MaxParks)
Done == Finished /\ UNCHANGED vars

\* The claim loop's steps but the winning compare-exchange.
ClaimStep(c) ==
    ClaimBegin(c) \/ ClaimSnap(c) \/ ClaimLose(c) \/ ClaimRead(c)
    \/ ClaimCheck(c)

Thread(c) ==
    \/ CallPark(c) \/ CallParkMasked(c) \/ CallParkNested(c)
    \/ ParkAssert(c) \/ ClaimStep(c) \/ Claim(c) \/ Raise(c) \/ GotAnswer(c)
    \/ EndHold(c) \/ EndHoldAlone(c)
    \/ DropRelease(c) \/ DropWait(c) \/ DropOwner(c)

Handler(c) ==
    \/ TakeAnswer(c) \/ AnswerClear(c) \/ AnswerStore(c) \/ AnswerLeave(c)
    \/ AnswerClearRelease(c) \/ AnswerBump(c) \/ AnswerClearAnswered(c)
    \/ AnswerRestore(c)

PanicHandler(c) ==
    \/ PanicMask(c) \/ PanicHook(c) \/ StopCheckLaunched(c)
    \/ StopSetPanicking(c) \/ StopRaise(c) \/ StopAnswered(c)
    \/ StopTimeout(c) \/ StopArm(c) \/ StopFreeze(c) \/ PanicPrint(c)
    \/ PanicUnpark(c) \/ PanicDisarm(c) \/ PanicReset(c)

Boot ==
    \/ ClearStalls \/ BindRadio \/ Launch \/ StartCore \/ WaitSched
    \/ WaitStarted \/ AppScheduler \/ BindApp \/ SetStarted

Next ==
    \/ Boot
    \/ \E c \in Cores :
        \/ Thread(c) \/ Handler(c) \/ PanicHandler(c)
        \/ LockEnter(c) \/ LockGet(c) \/ LockExit(c)
        \/ Panic(c) \/ NestedPanic(c)
    \/ ExternalReset \/ WatchdogReset \/ Reboot \/ Done

\* Fairness: every step the code takes by itself eventually happens. Calling
\* park, starting a lock, a panic and a USB reset are choices, not obligations.
\* Thread steps get strong fairness: interrupts and other threads may run lock
\* sections between any two of them, but not forever. The claim keeps weak
\* fairness here, so a core that can only ever lose the compare-exchange is a
\* fair behaviour (SpecStrongClaim removes it).
Fairness ==
    /\ SF_vars(Boot)
    /\ \A c \in Cores :
        /\ SF_vars(ParkAssert(c) \/ ClaimStep(c) \/ Raise(c) \/ GotAnswer(c)
                   \/ EndHold(c) \/ EndHoldAlone(c) \/ DropRelease(c)
                   \/ DropWait(c) \/ DropOwner(c))
        /\ WF_vars(Claim(c))
        /\ WF_vars(Handler(c))
        /\ WF_vars(PanicHandler(c))
        /\ SF_vars(LockGet(c)) /\ WF_vars(LockExit(c))
    /\ WF_vars(WatchdogReset)
    /\ WF_vars(Reboot)

Spec == Init /\ [][Next]_vars /\ Fairness

\* The same, with strong fairness on the claim: a core that can win the
\* compare-exchange infinitely often eventually does.
SpecStrongClaim == Spec /\ \A c \in Cores : SF_vars(Claim(c))

\* Properties ----------------------------------------------------------------

TypeOK ==
    /\ owner \in Cores \cup {Nobody}
    /\ lockHolder \in Cores \cup {Nobody}
    /\ sys \in {"run", "reset", "stranded"}

\* 1. At most one core believes it holds the park, and that core owns it.
MutualExclusion ==
    /\ ~(th[0] \in Holding /\ th[1] \in Holding)
    /\ \A c \in Cores : th[c] \in Holding \cup {"raise", "waitAns"} => owner = c

\* 1. While the holder is inside its section, the other core runs nothing
\*    but its RAM spin, holds no lock, and is not stalled.
ParkedWhileHeld ==
    \A c \in Cores :
        (sys = "run" /\ th[c] = "hold" /\ ph[c] = "none")
            => /\ isr[Other(c)] = "spin"
               /\ lockHolder # Other(c)
               /\ ~stall[Other(c)]

\* What the panic handler trusts: ANSWERED means "spinning, holding no lock".
AnsweredMeansParked ==
    \A c \in Cores :
        (sys = "run" /\ answered[c]) =>
            isr[c] \in {"spin", "clrRel", "bump", "clrAns"} /\ lockHolder # c

\* "One fate": once a panic found the other core answered, that core stays
\* in its handler (or is on its way back into it) until the reset.
OtherStaysStopped ==
    \A c \in Cores :
        (sys = "run" /\ stopped[c] = "Answered")
            => isr[Other(c)] # "none" \/ AnswerDue(Other(c))

\* 6. Boot: a park that parks nothing (STARTED false) happens only while
\*    the app core runs no code at all.
AloneMeansAlone ==
    \A c \in Cores : (sys = "run" /\ th[c] = "holdAlone") => th[Other(c)] = "off"

\* 4. No software reset while a stall field is set (a reset from outside
\*    may come at any time; NeverStranded covers it).
NoResetWhileStalled == sys # "run" => ~stall[0] /\ ~stall[1]

\* 4. The chip never ends stalled: the radio core boots after every reset.
NeverStranded == sys # "stranded"

\* The claim deadline's ANSWERS restart (cores.rs:210-214): at the deadline
\* check, the deadline spans no hold that ended before the loop's last read.
ClaimRestartSeesHold ==
    \A c \in Cores : th[c] = "claimCheck" => spanned[c] # "seen"

\* A claim deadline check never counts the other core's whole hold
\* (cores.rs:215, 1 s).
ClaimWaitSpansNoHold ==
    \A c \in Cores : th[c] = "claimCheck" => spanned[c] = "no"

\* 2. Without faults, while any core is inside the protocol (mid-park, in
\*    its answer handler or in a lock), a step of the protocol is enabled.
\*    New calls and new lock sections do not count.
Progress(c) ==
    \/ ParkAssert(c) \/ ClaimStep(c) \/ Claim(c) \/ Raise(c) \/ GotAnswer(c)
    \/ EndHold(c) \/ EndHoldAlone(c) \/ DropRelease(c) \/ DropWait(c)
    \/ DropOwner(c) \/ Handler(c) \/ LockGet(c) \/ LockExit(c)
    \/ PanicHandler(c)
AtRest ==
    \A c \in Cores : /\ th[c] \in Rest \cup {"off"}
                    /\ isr[c] = "none" /\ ph[c] = "none" /\ lk[c] = "none"

\* 2. A hang: the chip runs, something is mid-way (a park, a handler, a
\*    lock, a panic, the boot) and no step of it can ever be taken again.
NoSilentHang ==
    (sys = "run" /\ ~AtRest)
        => ENABLED (Boot \/ \E c \in Cores : Progress(c))

\* The panic handler's print never waits on a lock that will not be freed.
PanicPrintNeverBlocks ==
    \A c \in Cores :
        (sys = "run" /\ ph[c] = "print" /\ stopped[c] # "Frozen"
            /\ lockHolder \notin {Nobody, c})
            => ph[lockHolder] = "none" /\ ~stall[lockHolder]

\* 5. A park called masked or nested ends in a panic, not a hang.
MisuseCaught ==
    \A c \in Cores : mis[c] # "none" ~> (ph[c] # "none" \/ sys # "run")

\* 2, 3. Every park call returns (or its core panics or the chip resets).
ParkReturns ==
    \A c \in Cores :
        th[c] \in InPark ~> (th[c] \in Rest \/ ph[c] # "none" \/ sys # "run")

\* 3. Every parked core resumes, unless a panic keeps it.
ParkedResumes ==
    \A c \in Cores :
        isr[c] = "spin" ~> (isr[c] = "none" \/ panicking \/ sys # "run")

\* 3. Every panic reaches a reset.
PanicResets ==
    \A c \in Cores : ph[c] # "none" ~> sys # "run"

\* 6. Boot finishes: start_app returns.
BootFinishes == th[0] \in {"clear", "pre"} ~> (th[0] = "idle" \/ sys # "run")
=============================================================================
