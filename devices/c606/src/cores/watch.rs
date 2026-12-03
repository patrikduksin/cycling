//! The stuck-pass watch. The app core runs the pass and the USB console, so
//! an app core stuck in a loop leaves the host no reply and no log. Once a
//! second the radio core checks that the app core began a new pass since
//! the last check. After `LIMIT` checks without one, it reads the app core's
//! program counter from the debug assist block and panics with it: the
//! panic stops the app core, prints, keeps a crash record that `CRASH` shows
//! after the reset, and resets the chip.
//!
//! The longest pass measured on a ride is about 41 ms. Work the limit does
//! not bound runs unwatched (`activity::unwatch`): a host transfer session,
//! FORMAT and an MMC card recovery. Light sleep stops both cores, so it
//! costs at most one check.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use esp_hal::time::Duration;

const LIMIT: u32 = 10;

#[embassy_executor::task]
pub async fn run() {
    let mut seen = 0;
    let mut still = 0;
    loop {
        embassy_time::Timer::after_secs(1).await;
        let (passes, watched) = crate::activity::pass_watch();
        if !watched || passes != seen {
            seen = passes;
            still = 0;
            continue;
        }
        still += 1;
        if still >= LIMIT {
            let pcs = [app_pc(), app_pc(), app_pc()];
            panic!(
                "the app pass made no progress for {still} s; app core pc {:#010x} {:#010x} {:#010x}",
                pcs[0], pcs[1], pcs[2]
            );
        }
    }
}

/// `TEST 46` and `TEST 47`: a second after the reply, the pass spins in
/// [`hang`] with interrupts on (46) or masked (47).
static HANG_AT_MS: AtomicU32 = AtomicU32::new(u32::MAX);
static HANG_MASKED: AtomicBool = AtomicBool::new(false);
/// Three times the watch's reach.
const BACKSTOP: Duration = Duration::from_secs(3 * LIMIT as u64);

pub fn hang_after_reply(now_ms: u64, masked: bool) {
    HANG_MASKED.store(masked, Relaxed);
    HANG_AT_MS.store(now_ms as u32 + 1000, Relaxed);
}

/// Inside the pass, so the watch bounds the hang.
pub fn hang_if_due(now_ms: u64) {
    if now_ms >= u64::from(HANG_AT_MS.load(Relaxed)) {
        hang(HANG_MASKED.load(Relaxed));
    }
}

#[inline(never)]
fn hang(masked: bool) -> ! {
    crate::drivers::boot_watch::backstop(BACKSTOP);
    if masked {
        let _ = esp_hal::xtensa_lx::interrupt::disable();
    }
    loop {
        core::hint::spin_loop();
    }
}

/// The app core's program counter, sampled live: core 0 can read core 1's
/// debug PC once recording is on (the ROM turns it on for core 0 only).
fn app_pc() -> u32 {
    let core = esp_hal::peripherals::ASSIST_DEBUG::regs().cpu(1);
    core.rcd_pdebugenable()
        .write(|w| w.rcd_pdebugenable().set_bit());
    core.rcd_recording().write(|w| w.rcd_recording().set_bit());
    core.rcd_pdebugpc().read().rcd_pdebugpc().bits()
}
