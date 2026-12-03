//! The boot watchdog and the boot's stage marker.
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

use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use esp_hal::rtc_cntl::{Rtc, Rwdt, RwdtStage};
use esp_hal::time::{Duration, Instant};

use crate::activity::Stage;

/// No stage of a legitimate boot comes near it; see `slowest_ms` in the log
/// line `done` writes.
const TIMEOUT: Duration = Duration::from_secs(10);
const MAGIC: u32 = 0xB007_0000;
const MAGIC_MASK: u32 = 0xFFFF_0000;
const DONE: u32 = 0x8000;
const STRIKE_SHIFT: u32 = 8;
const STRIKE_MASK: u32 = 0x0F00;
const STRIKES: u32 = 3;
const PASS_BEGAN: u32 = 0x20;
const STAGE_ENDED: u32 = 0x40;

/// SAFETY: either core, because core 0's boot writes it before the app core
/// starts, and from then on only the console on core 1.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut MARK: u32 = 0;

/// Marks are written until the first pass after startup.
static ARMED: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
static STRIKE: AtomicU32 = AtomicU32::new(0);
static PREVIOUS: AtomicU32 = AtomicU32::new(0);
static LAST_US: AtomicU32 = AtomicU32::new(0);
static SLOWEST_US: AtomicU32 = AtomicU32::new(0);
static SLOWEST_IN: AtomicU32 = AtomicU32::new(0);
static HANG_AT_MS: AtomicU32 = AtomicU32::new(u32::MAX);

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
    /// `TEST 45`'s deliberate hang.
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
            return f.write_str("complete");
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
    let struck = previous & (MAGIC_MASK | DONE) == MAGIC
        && super::crash_rtc::reset() == device_api::crash::Reset::Watchdog;
    let strike = if struck {
        ((previous & STRIKE_MASK) >> STRIKE_SHIFT) + 1
    } else {
        0
    };
    STRIKE.store(strike.min(STRIKE_MASK >> STRIKE_SHIFT), Relaxed);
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

/// A main-loop pass ended. The first one after startup disarms the
/// watchdog; `TEST 45`'s hang starts here once it is due.
pub fn pass_ended(now_ms: u64, starting: bool) {
    if now_ms >= u64::from(HANG_AT_MS.load(Relaxed)) {
        hang();
    }
    if starting || !ARMED.swap(false, Relaxed) {
        return;
    }
    if WATCHING.swap(false, Relaxed) {
        rwdt().disable();
    }
    let slowest = Mark(MAGIC | SLOWEST_IN.load(Relaxed));
    // SAFETY: as in `write`.
    unsafe { write_volatile(addr_of_mut!(MARK), MAGIC | DONE) };
    log::info!(target: "boot",
        "watch done_ms={now_ms} slowest_ms={} slowest={slowest} last_boot={} strikes={}",
        SLOWEST_US.load(Relaxed) / 1000,
        previous(),
        STRIKE.load(Relaxed)
    );
}

/// `TEST 45`: a second from now, mask interrupts and spin until the
/// watchdog resets the chip.
pub fn hang_after_reply(now_ms: u64) {
    HANG_AT_MS.store(now_ms as u32 + 1000, Relaxed);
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

/// `TEST 46` and `TEST 47`: the stuck-pass watch should catch the hang;
/// if it does not, the watchdog resets the chip after `within` and the next
/// boot names the hang.
pub fn backstop(within: Duration) {
    reset_chip_within(within);
    ARMED.store(true, Relaxed);
    write(Boot::Hang as u32);
}

/// The stall is cleared; the panic's own software reset follows.
pub fn disarm() {
    rwdt().disable();
}

fn hang() -> ! {
    watch();
    ARMED.store(true, Relaxed);
    write(Boot::Hang as u32);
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
    // SAFETY: MARK is a plain RTC-fast word, written only on the radio core,
    // by boot before the console task starts and then by the console task.
    unsafe {
        write_volatile(
            addr_of_mut!(MARK),
            MAGIC | STRIKE.load(Relaxed) << STRIKE_SHIFT | code,
        )
    };
    if WATCHING.load(Relaxed) {
        rwdt().feed();
    }
}

/// Wraps after 71 minutes; only gaps between marks of one boot are read.
fn micros() -> u32 {
    Instant::now().duration_since_epoch().as_micros() as u32
}
