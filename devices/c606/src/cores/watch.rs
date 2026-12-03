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

/// The app core's program counter, sampled live: core 0 can read core 1's
/// debug PC once recording is on (the ROM turns it on for core 0 only).
fn app_pc() -> u32 {
    let core = esp_hal::peripherals::ASSIST_DEBUG::regs().cpu(1);
    core.rcd_pdebugenable()
        .write(|w| w.rcd_pdebugenable().set_bit());
    core.rcd_recording().write(|w| w.rcd_recording().set_bit());
    core.rcd_pdebugpc().read().rcd_pdebugpc().bits()
}
