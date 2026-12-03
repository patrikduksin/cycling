//! The RTC watchdog: the boot watch with its stage marker, then the run watch.
//!
//! From `esp_hal::init` to the end of the first pass after startup, the RTC
//! watchdog resets the chip when no stage is reached for [`TIMEOUT`]. A boot
//! that hangs, even spinning with interrupts masked, restarts by itself rather
//! than leaving the rider a dead device until a power cycle. Every stage is
//! written to RTC-fast memory, which outlives the reset, so the next boot names
//! where the last one stopped (`CYCLING_BOOT_WATCH` and STATUS `last_boot=`).
//!
//! A boot that this watchdog ended counts a strike; after [`STRIKES`] in a
//! row the next boot runs unwatched, so a boot that is slow rather than hung
//! costs a few restarts, never a restart loop.
//!
//! The app core marks most boot stages, so a mark feeds the watchdog only
//! while the radio core shows life: its own marks, or a tick of
//! `cores::watch` within [`RADIO_SILENT_US`]. A radio core that hangs before
//! the boot is done then resets the chip too.
//!
//! After the boot the watchdog stays armed for the run, fed once a second by
//! `cores::watch` on the radio core ([`feed_run`]). A radio core that stops,
//! masked or holding the app core parked, resets the chip after
//! [`RUN_TIMEOUT_SECONDS`] with a system reset: the ROM prints the radio
//! core's `Saved PC` to an open reader, and the next boot reports
//! `reset=watchdog` with `last_boot=run`. The watchdog pauses in light sleep.
//!
//! Run resets in a row are counted like strikes (STATUS `run_resets=`):
//! after [`STRIKES`] the next run goes unwatched. A run that stays up for
//! [`RUN_STEADY_SECONDS`], or any other kind of reset, clears the count.

use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{
    AtomicBool, AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};

use esp_hal::rtc_cntl::{Rtc, Rwdt, RwdtStage, RwdtStageAction};
use esp_hal::time::{Duration, Instant};

use crate::activity::Stage;

/// No stage of a legitimate boot comes near it; see `slowest_ms` in the log
/// line `done` writes.
const TIMEOUT: Duration = Duration::from_secs(10);
/// `cores::watch` feeds the run watch this often.
pub const RUN_FEED_SECONDS: u64 = 1;
/// Fifteen of the run watch's feeds.
pub const RUN_TIMEOUT_SECONDS: u64 = 15;
/// Three of `cores::watch`'s ticks.
const RADIO_SILENT_US: u32 = 3_000_000;
/// Run seconds that clear the run resets.
const RUN_STEADY_SECONDS: u32 = 300;
const MAGIC: u32 = 0xB007_0000;
const MAGIC_MASK: u32 = 0xFFFF_0000;
const DONE: u32 = 0x8000;
const STRIKE_SHIFT: u32 = 8;
const STRIKE_MASK: u32 = 0x0F00;
const STRIKES: u32 = 3;
const RUN_STRIKE_SHIFT: u32 = 12;
const RUN_STRIKE_MASK: u32 = 0x7000;
const PASS_BEGAN: u32 = 0x20;
const STAGE_ENDED: u32 = 0x40;

/// SAFETY: either core, because one writes at a time: core 0's boot before
/// the app core starts, then core 1's passes until the boot is done, then
/// only core 0 ([`feed_run`] and [`hang`]).
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut MARK: u32 = 0;

/// Marks are written until the first pass after startup.
static ARMED: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
static STRIKE: AtomicU32 = AtomicU32::new(0);
static RUN_STRIKE: AtomicU32 = AtomicU32::new(0);
/// When the radio core last showed life, in [`micros`].
static RADIO_US: AtomicU32 = AtomicU32::new(0);
static RUN_UP_SECONDS: AtomicU32 = AtomicU32::new(0);
static PREVIOUS: AtomicU32 = AtomicU32::new(0);
static LAST_US: AtomicU32 = AtomicU32::new(0);
static SLOWEST_US: AtomicU32 = AtomicU32::new(0);
static SLOWEST_IN: AtomicU32 = AtomicU32::new(0);
/// The boot is done: the next [`feed_run`] arms the run watch.
static RUNNING: AtomicBool = AtomicBool::new(false);
static RUN_ARMED: AtomicBool = AtomicBool::new(false);

/// Boot steps, each marked as it begins.
#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Boot {
    Init = 1,
    Crash,
    Psram,
    Sdmmc,
    Board,
    Tasks,
    Cores,
    Memory,
    Shell,
    Console,
    /// `TEST 45` and `TEST 50`'s deliberate hang.
    Hang,
}

const BOOT_NAMES: [&str; 11] = [
    "init", "crash", "psram", "sdmmc", "board", "tasks", "cores", "memory", "shell", "console",
    "hang",
];

/// A stage word as the last run left it.
#[derive(Clone, Copy)]
pub struct Mark(u32);

impl core::fmt::Display for Mark {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let code = self.0 & 0xFF;
        if self.0 & MAGIC_MASK != MAGIC {
            return f.write_str("none");
        }
        if self.0 & DONE != 0 {
            let hung = code == Boot::Hang as u32;
            return f.write_str(if hung { "hang" } else { "run" });
        }
        match code {
            PASS_BEGAN => f.write_str("pass_began"),
            STAGE_ENDED.. => match Stage::ALL.get((code - STAGE_ENDED) as usize) {
                Some(stage) => write!(f, "after_{}", stage.name()),
                None => write!(f, "code_{code}"),
            },
            _ => match BOOT_NAMES.get((code as usize).wrapping_sub(1)) {
                Some(name) => f.write_str(name),
                None => write!(f, "code_{code}"),
            },
        }
    }
}

fn rwdt() -> Rwdt {
    // SAFETY: `Rwdt` keeps no state, and only this module touches the RTC
    // watchdog; the sleep driver's `Rtc` reads only the RTC timer.
    Rtc::new(unsafe { esp_hal::peripherals::RTC_TIMER::steal() }).rwdt
}

/// Keep what the last run marked, then arm the watchdog. Call right after
/// `esp_hal::init`, which disarms the bootloader's.
pub fn arm() {
    // SAFETY: MARK is a plain RTC-fast word; nothing else runs yet.
    let previous = unsafe { read_volatile(addr_of!(MARK)) };
    PREVIOUS.store(previous, Relaxed);
    let watchdog = previous & MAGIC_MASK == MAGIC
        && super::crash_rtc::reset() == device_api::crash::Reset::Watchdog;
    let done = previous & DONE != 0;
    let strike = if watchdog && !done {
        ((previous & STRIKE_MASK) >> STRIKE_SHIFT) + 1
    } else {
        0
    };
    STRIKE.store(strike.min(STRIKE_MASK >> STRIKE_SHIFT), Relaxed);
    let run_strike = (previous & RUN_STRIKE_MASK) >> RUN_STRIKE_SHIFT;
    let run_strike = match (watchdog, done) {
        (true, true) => run_strike + 1,
        (true, false) => run_strike,
        (false, _) => 0,
    };
    RUN_STRIKE.store(run_strike.min(RUN_STRIKE_MASK >> RUN_STRIKE_SHIFT), Relaxed);
    LAST_US.store(micros(), Relaxed);
    ARMED.store(true, Relaxed);
    if strike < STRIKES {
        watch();
    }
    write(Boot::Init as u32);
}

/// Strikes so far and whether this boot is watched, for the boot log.
pub fn strikes() -> (u32, bool) {
    (STRIKE.load(Relaxed), WATCHING.load(Relaxed))
}

/// Run watchdog resets in a row before this boot; from [`STRIKES`] on, this
/// run goes unwatched.
pub fn run_resets() -> u32 {
    RUN_STRIKE.load(Relaxed)
}

fn watch() {
    let mut watchdog = rwdt();
    watchdog.set_timeout(RwdtStage::Stage0, TIMEOUT);
    watchdog.enable();
    watchdog.feed();
    WATCHING.store(true, Relaxed);
}

/// Where the last run stopped, read before this boot overwrote it.
pub fn previous() -> Mark {
    Mark(PREVIOUS.load(Relaxed))
}

pub fn boot(step: Boot) {
    if ARMED.load(Relaxed) {
        write(step as u32);
    }
}

pub fn pass_began() {
    if ARMED.load(Relaxed) {
        write(PASS_BEGAN);
    }
}

pub fn stage_ended(stage: Stage) {
    if ARMED.load(Relaxed) {
        write(STAGE_ENDED + stage as u32);
    }
}

/// A main-loop pass ended. The first one after startup ends the boot and
/// hands the watchdog to the run watch.
pub fn pass_ended(now_ms: u64, starting: bool) {
    if starting || !ARMED.swap(false, Relaxed) {
        return;
    }
    WATCHING.store(false, Relaxed);
    let slowest = Mark(MAGIC | SLOWEST_IN.load(Relaxed));
    // SAFETY: as in `write`.
    unsafe { write_volatile(addr_of_mut!(MARK), MAGIC | DONE | run_bits()) };
    RUNNING.store(true, Release);
    log::info!(target: "boot",
        "watch done_ms={now_ms} slowest_ms={} slowest={slowest} last_boot={} strikes={}",
        SLOWEST_US.load(Relaxed) / 1000,
        previous(),
        STRIKE.load(Relaxed)
    );
}

/// Marks the radio core alive. Once the boot is done, arm the watchdog for
/// the run on the first call (or turn it off after [`STRIKES`] run resets)
/// and feed it on every call. Only the radio core calls it, every
/// [`RUN_FEED_SECONDS`].
pub fn feed_run() {
    RADIO_US.store(micros(), Relaxed);
    if !RUNNING.load(Acquire) {
        return;
    }
    let mut run = rwdt();
    let first = !RUN_ARMED.swap(true, Relaxed);
    if RUN_STRIKE.load(Relaxed) >= STRIKES {
        if first {
            run.disable();
        }
    } else {
        run.feed();
        if first {
            run.enable();
            run.set_timeout(RwdtStage::Stage0, Duration::from_secs(RUN_TIMEOUT_SECONDS));
            run.set_stage_action(RwdtStage::Stage0, RwdtStageAction::ResetCore);
            run.feed();
        }
    }
    let up = RUN_UP_SECONDS.fetch_add(RUN_FEED_SECONDS as u32, Relaxed);
    if up < RUN_STEADY_SECONDS && up + RUN_FEED_SECONDS as u32 >= RUN_STEADY_SECONDS {
        // SAFETY: as in `write`; after the boot only core 0 writes.
        unsafe {
            write_volatile(
                addr_of_mut!(MARK),
                read_volatile(addr_of!(MARK)) & !RUN_STRIKE_MASK,
            )
        };
    }
}

/// The panic handler is about to hard-stall the other core, whose stall
/// field outlives every reset short of an RTC one: arm the watchdog's RTC
/// reset so a handler that never reaches its own reset, or a reset from
/// outside meanwhile, still restarts the whole chip within `within`.
pub fn reset_chip_within(within: Duration) {
    let mut watchdog = rwdt();
    watchdog.set_timeout(RwdtStage::Stage0, within);
    watchdog.enable();
    watchdog.feed();
}

/// The stall is cleared; the panic's own software reset follows.
pub fn disarm() {
    rwdt().disable();
}

/// `TEST 45` and `TEST 50`: mark the hang, then mask interrupts and spin on
/// the radio core until the run watchdog resets the chip. The mark keeps
/// `DONE`, so the next boot counts a run reset, not a strike. Before the
/// boot is done the app core keeps marking, and the boot watch resets.
pub fn hang() -> ! {
    if RUNNING.load(Acquire) {
        // SAFETY: as in `write`; after the boot only core 0 writes.
        unsafe {
            let run = read_volatile(addr_of!(MARK)) & RUN_STRIKE_MASK;
            write_volatile(addr_of_mut!(MARK), MAGIC | DONE | run | Boot::Hang as u32)
        };
    }
    let _ = esp_hal::xtensa_lx::interrupt::disable();
    loop {
        core::hint::spin_loop();
    }
}

fn write(code: u32) {
    let now = micros();
    let gap = now.wrapping_sub(LAST_US.swap(now, Relaxed));
    if gap > SLOWEST_US.load(Relaxed) {
        SLOWEST_US.store(gap, Relaxed);
        // SAFETY: as below.
        SLOWEST_IN.store(unsafe { read_volatile(addr_of!(MARK)) } & 0xFF, Relaxed);
    }
    // SAFETY: MARK is a plain RTC-fast word with one writer at a time (see
    // its declaration).
    unsafe {
        write_volatile(
            addr_of_mut!(MARK),
            MAGIC | STRIKE.load(Relaxed) << STRIKE_SHIFT | run_bits() | code,
        )
    };
    if WATCHING.load(Relaxed) && radio_alive(now) {
        rwdt().feed();
    }
}

fn run_bits() -> u32 {
    RUN_STRIKE.load(Relaxed) << RUN_STRIKE_SHIFT
}

/// The radio core marks itself alive; the app core's marks feed only while
/// it ticked within [`RADIO_SILENT_US`].
fn radio_alive(now: u32) -> bool {
    if esp_hal::system::Cpu::current() == esp_hal::system::Cpu::ProCpu {
        RADIO_US.store(now, Relaxed);
        return true;
    }
    now.wrapping_sub(RADIO_US.load(Relaxed)) < RADIO_SILENT_US
}

/// Wraps after 71 minutes; only gaps between marks of one boot are read.
fn micros() -> u32 {
    Instant::now().duration_since_epoch().as_micros() as u32
}
