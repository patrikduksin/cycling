//! A diagnostic task on the radio core: it idles, or stresses the
//! cross-core protocols on request (`TEST 40` to `TEST 43`), or hangs the
//! radio core (`TEST 45`, `TEST 50`) while the app core runs the console.

use core::fmt::Write;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// Wakes once a second, so each activity window counts the core's time.
    Idle,
    /// Loops on a 1 ms timer through the critical section and the heap, so
    /// the core is often inside the scheduler, the section and the heap lock.
    Stress,
    /// Stress, and parks the app core for 1 ms every 50 loops, checking
    /// that the park leaves its stall fields clear.
    Park,
    /// Stresses for a second, so the command's reply leaves first, then
    /// panics on the radio core.
    Panic,
    /// Masks interrupts and spins, which only the run watchdog ends.
    Hang,
    /// Hang while holding the app core parked.
    HangParked,
}

impl Mode {
    const ALL: [Self; 6] = [
        Self::Idle,
        Self::Stress,
        Self::Park,
        Self::Panic,
        Self::Hang,
        Self::HangParked,
    ];
}

static MODE: AtomicU8 = AtomicU8::new(Mode::Idle as u8);
static CHANGED: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static LOOPS: AtomicU32 = AtomicU32::new(0);

pub fn set(mode: Mode) {
    super::DEADLINE_ARMED.store(
        matches!(mode, Mode::Park | Mode::HangParked),
        Relaxed,
    );
    MODE.store(mode as u8, Relaxed);
    CHANGED.signal(());
}

fn mode() -> Mode {
    Mode::ALL[usize::from(MODE.load(Relaxed))]
}

#[embassy_executor::task]
pub async fn run() {
    loop {
        match mode() {
            Mode::Idle => {
                let _ = embassy_futures::select::select(
                    CHANGED.wait(),
                    embassy_time::Timer::after_secs(1),
                )
                .await;
            }
            mode @ (Mode::Stress | Mode::Park) => stress(mode == Mode::Park).await,
            Mode::Panic => {
                let until = embassy_time::Instant::now() + embassy_time::Duration::from_secs(1);
                while embassy_time::Instant::now() < until {
                    stress(false).await;
                }
                crate::drivers::crash_rtc::controlled_panic()
            }
            Mode::Hang => crate::drivers::boot_watch::hang(),
            Mode::HangParked => holding(|| crate::drivers::boot_watch::hang()),
        }
    }
}

/// One loop through the scheduler, the critical section and the heap; with
/// `park`, every 50th parks the radio core for 1 ms.
async fn stress(park: bool) {
    embassy_time::Timer::after_millis(1).await;
    let loops = LOOPS.fetch_add(1, Relaxed);
    critical_section::with(|_| {});
    let block = alloc::boxed::Box::new([loops as u8; 48]);
    core::hint::black_box(&block);
    drop(block);
    if park && loops % 50 == 0 {
        hold_parked();
    }
}

/// Holds whose other core read as stalled in hardware; a park never stalls,
/// so anything but 0 is a regression.
static STALLED_HOLDS: AtomicU32 = AtomicU32::new(0);

/// Park the other core and hold it 1 ms.
pub fn hold_parked() {
    holding(|| esp_hal::delay::Delay::new().delay_micros(1000));
}

fn holding(held: impl FnOnce()) {
    let parked = super::park();
    if super::stalled(super::Core::current().other()) {
        STALLED_HOLDS.fetch_add(1, Relaxed);
    }
    held();
    drop(parked);
}

pub fn report(out: &mut dyn Write) {
    let [radio, app] = super::park_stats();
    let _ = write!(
        out,
        "mode={:?} started={} loops={} parks_by_radio={} answer_max_us_by_radio={} hold_max_us_by_radio={} parked_us_by_radio={} parks_by_app={} answer_max_us_by_app={} hold_max_us_by_app={} parked_us_by_app={} passes={} stalled_holds={}",
        mode(),
        super::started(),
        LOOPS.load(Relaxed),
        radio.parks,
        radio.answer_max_us,
        radio.hold_max_us,
        radio.parked_us,
        app.parks,
        app.answer_max_us,
        app.hold_max_us,
        app.parked_us,
        crate::activity::pass_watch().0,
        STALLED_HOLDS.load(Relaxed),
    );
}
