//! The stuck-pass watch. The app core runs the pass and the USB console, so
//! an app core stuck in a loop leaves the host no reply and no log. Once a
//! second the radio core feeds the run watchdog (`boot_watch::feed_run`) and
//! checks that the app core began a new pass since the last check. After
//! `LIMIT` checks without one, it reads the app core's program counter from
//! the debug assist block and panics with it: the panic stops the app core,
//! prints, keeps a crash record that `CRASH` shows after the reset, and
//! resets the chip.
//!
//! The rest between passes is watched, so a wake that never comes counts as
//! a hang. Work the limit does not bound runs unwatched (`activity::unwatch`):
//! a host transfer session, a command that declares itself unbounded and an
//! MMC card recovery. Light sleep stops both cores, so it costs at most one
//! check.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

const LIMIT: u32 = 10;

#[embassy_executor::task]
pub async fn run() {
    let mut seen = 0;
    let mut still = 0;
    loop {
        embassy_time::Timer::after_secs(crate::drivers::boot_watch::RUN_FEED_SECONDS).await;
        crate::drivers::boot_watch::feed_run();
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

/// `TEST 46` and `TEST 47`: from this uptime second on, the pass spins in
/// [`hang`] with interrupts on (46) or masked (47).
static HANG_AT_S: AtomicU32 = AtomicU32::new(u32::MAX);
static HANG_MASKED: AtomicBool = AtomicBool::new(false);

/// One to two seconds after the reply leaves.
pub fn hang_after_reply(now_ms: u64, masked: bool) {
    HANG_MASKED.store(masked, Relaxed);
    HANG_AT_S.store(seconds(now_ms) + 2, Relaxed);
}

/// Inside the pass, so the watch bounds the hang.
pub fn hang_if_due(now_ms: u64) {
    if seconds(now_ms) >= HANG_AT_S.load(Relaxed) {
        hang(HANG_MASKED.load(Relaxed));
    }
}

/// Wraps after 136 years.
fn seconds(ms: u64) -> u32 {
    (ms / 1000) as u32
}

#[inline(never)]
fn hang(masked: bool) -> ! {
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
