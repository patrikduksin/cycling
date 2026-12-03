//! The chip's two cores and what each runs: the radio core owns the radios,
//! acquisition and every hardware interrupt; the app core runs the pass.
//!
//! [`park`] holds the other core where it holds no lock, in software only.
//! The claimant raises the other core's answer interrupt (`FROM_CPU_INTR2`
//! answers on the radio core, `FROM_CPU_INTR3` on the app core). Its handler
//! runs from RAM at priority 3, below the level every lock masks to (critical
//! section, heap and scheduler all mask to 5), so it runs only while its core
//! holds none. It masks every interrupt on its core (`INTENABLE` 0), says
//! so in `ANSWERED` and spins on `RELEASE`, reading only DRAM
//! atomics, so it fetches nothing through the flash cache while a flash write
//! has it off. Nothing is written to the
//! hardware stall fields, which sit in the RTC domain and survive every reset
//! but a power-on, brownout or RTC watchdog one: a parked core never strands
//! the chip. Only a panic stalls a core in hardware, and only one that does
//! not answer; it lets it go again before the reset.

#[cfg(feature = "hardware")]
pub mod probe;
#[cfg(feature = "hardware")]
pub mod watch;
#[cfg(feature = "hardware")]
pub mod stuck;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Core {
    Radio = 0,
    App = 1,
}

impl Core {
    pub const ALL: [Self; 2] = [Self::Radio, Self::App];

    pub const fn other(self) -> Self {
        match self {
            Self::Radio => Self::App,
            Self::App => Self::Radio,
        }
    }

    /// The core running the caller.
    #[cfg(feature = "hardware")]
    pub fn current() -> Self {
        match esp_hal::system::Cpu::current() {
            esp_hal::system::Cpu::ProCpu => Self::Radio,
            esp_hal::system::Cpu::AppCpu => Self::App,
        }
    }
}

#[cfg(feature = "hardware")]
pub use device::*;

#[cfg(feature = "hardware")]
mod device {
    use super::Core;
    use core::hint::spin_loop;
    use core::marker::PhantomData;
    use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
    use esp_hal::interrupt::software::SoftwareInterrupt;
    use esp_hal::interrupt::{InterruptHandler, Priority};
    use esp_hal::peripherals::{CPU_CTRL, FROM_CPU_INTR1, FROM_CPU_INTR2, FROM_CPU_INTR3};
    use esp_hal::system::{Cpu, CpuControl, Stack};
    use esp_hal::xtensa_lx::interrupt;
    use esp_hal::xtensa_lx::timer::get_cycle_count as cycles;

    /// What starting the app core consumes, taken in `board::init`.
    pub struct Start {
        pub cpu: CPU_CTRL<'static>,
        pub schedule: FROM_CPU_INTR1<'static>,
        pub answer_radio: FROM_CPU_INTR2<'static>,
        pub answer_app: FROM_CPU_INTR3<'static>,
    }

    /// The app core's stack, in internal RAM: a flash write runs with the
    /// cache off, and PSRAM is behind it.
    const APP_STACK: usize = crate::fitted::APP_STACK;
    /// `board::init` runs both cores at this clock; waits count its cycles,
    /// which need no lock to read.
    const CPU_MHZ: u32 = 240;
    const ANSWER_DEADLINE: u32 = CPU_MHZ * 1_000_000;
    const PANIC_ANSWER_WAIT: u32 = CPU_MHZ * 1_000;
    /// The panic handler records, prints and resets well within this.
    const PANIC_RESET_WITHIN: esp_hal::time::Duration = esp_hal::time::Duration::from_secs(3);
    const NOBODY: u8 = u8::MAX;

    /// The app core runs and binds its answer interrupt.
    static STARTED: AtomicBool = AtomicBool::new(false);
    /// Set just before the app core is launched: from then on it may run,
    /// even before it sets `STARTED`, so a panic must stop and release it.
    static LAUNCHED: AtomicBool = AtomicBool::new(false);
    /// Each core's answers to a park, so a core waiting to claim one restarts
    /// its deadline after the other core held it parked.
    static ANSWERS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    /// The core holding the park, or `NOBODY`.
    static OWNER: AtomicU8 = AtomicU8::new(NOBODY);
    /// By core: it spins in its answer handler.
    static ANSWERED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    /// By core: its claimant lets it leave the answer handler.
    static RELEASE: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    /// A panic stopped the other core; nothing releases it.
    static PANICKING: AtomicBool = AtomicBool::new(false);
    static APP_STACK_BOTTOM: AtomicUsize = AtomicUsize::new(0);
    /// By claimant core: parks taken, and the slowest answer in cycles.
    static PARKS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    static ANSWER_MAX: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    /// By claimant core: the longest it held the other core, in cycles.
    static HOLD_MAX: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    /// By claimant core: the other core's time parked, from the ask to the
    /// release, summed in µs.
    static PARKED_US: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    /// The turn: the core that claimed the last park, or `NOBODY`; by core,
    /// it is in its claim loop; by claimant core, when it last released.
    static LAST: AtomicU8 = AtomicU8::new(NOBODY);
    static WANTS: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    static RELEASED_AT: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    /// How long a core that just held the park leaves the other core running
    /// before it parks it again: its pending interrupts and its thread run.
    const TURN_GAP: u32 = CPU_MHZ * 50;
    /// Hunt: by claimant core, the park call site (line, file pointer) and
    /// where it is: 1 claiming, 2 raised, 3 held, 4 releasing, 0 released.
    static PARK_LINE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    static PARK_FILE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    static PHASE: [AtomicU8; 2] = [const { AtomicU8::new(0) }; 2];
    /// Hunt: the deadline runs only while the probe parks (`TEST 42`, `TEST 50`);
    /// a light sleep holds the app core parked for longer than 1 s.
    pub static DEADLINE_ARMED: AtomicBool = AtomicBool::new(false);

    impl Core {
        const fn cpu(self) -> Cpu {
            match self {
                Self::Radio => Cpu::ProCpu,
                Self::App => Cpu::AppCpu,
            }
        }

        /// The `FROM_CPU_INTR` number that asks this core to answer.
        const fn answer_interrupt(self) -> usize {
            match self {
                Self::Radio => 2,
                Self::App => 3,
            }
        }
    }

    /// Run `app` on the app core with its own executor, on `fitted::APP_STACK`
    /// painted for its high-water mark, after binding each core's answer
    /// interrupt on that core. Returns once the app core answers parks.
    pub fn start_app(start: Start, app: impl FnOnce(embassy_executor::Spawner) + Send + 'static) {
        assert_eq!(esp_hal::clock::cpu_clock().as_mhz(), CPU_MHZ);
        static STACK: static_cell::ConstStaticCell<Stack<APP_STACK>> =
            static_cell::ConstStaticCell::new(Stack::new());
        let stack = STACK.take();
        let bottom = stack.bottom() as usize;
        app_region(bottom).paint();
        APP_STACK_BOTTOM.store(bottom, Ordering::Relaxed);
        SoftwareInterrupt::new(start.answer_radio)
            .set_interrupt_handler(InterruptHandler::new(answer_radio, Priority::Priority3));
        let answer_app_interrupt = start.answer_app;
        LAUNCHED.store(true, Ordering::Release);
        esp_rtos::start_second_core(start.cpu, start.schedule, stack, move || {
            SoftwareInterrupt::new(answer_app_interrupt)
                .set_interrupt_handler(InterruptHandler::new(answer_app, Priority::Priority3));
            STARTED.store(true, Ordering::Release);
            static EXECUTOR: static_cell::StaticCell<esp_rtos::embassy::Executor> =
                static_cell::StaticCell::new();
            EXECUTOR.init(esp_rtos::embassy::Executor::new()).run(app)
        });
        let began = cycles();
        while !STARTED.load(Ordering::Acquire) {
            assert!(
                cycles().wrapping_sub(began) < ANSWER_DEADLINE,
                "the App core did not start within 1 s"
            );
            spin_loop();
        }
    }

    /// The app core's stack, once [`start_app`] painted it.
    pub fn app_stack() -> Option<crate::stack::Region> {
        match APP_STACK_BOTTOM.load(Ordering::Relaxed) {
            0 => None,
            bottom => Some(app_region(bottom)),
        }
    }

    /// esp-hal parks the start closure at the bottom of the stack, above its
    /// guard word, until the core copies it out; the painted region starts
    /// above it.
    fn app_region(bottom: usize) -> crate::stack::Region {
        const START_CLOSURE: usize = 256;
        crate::stack::Region::of(bottom + START_CLOSURE, APP_STACK - START_CLOSURE)
    }

    /// The other core, spinning in RAM where it held no lock; it runs again on
    /// drop. `!Send`: the core that parked it releases it.
    #[must_use]
    pub struct Parked {
        other: Option<Core>,
        raised_at: u32,
        held_at: u32,
        _core: PhantomData<*const ()>,
    }

    /// Hold the other core where it holds no critical section, heap or
    /// scheduler lock, running only RAM code that touches only internal RAM,
    /// with its interrupts masked. Safe across a flash write, light sleep and
    /// esp-hal's private peripheral lock. Call holding none: the other core
    /// may be spinning for a lock the caller holds, masked, and never answer.
    #[track_caller]
    pub fn park() -> Parked {
        let me = Core::current();
        assert!(
            interrupt::get_level() == 0 && interrupt::get_mask() != 0,
            "park on the {me:?} core with interrupts masked"
        );
        let other = me.other();
        if !STARTED.load(Ordering::Acquire) {
            return Parked {
                other: None,
                raised_at: 0,
                held_at: 0,
                _core: PhantomData,
            };
        }
        assert_ne!(
            OWNER.load(Ordering::Acquire),
            me as u8,
            "nested park on the {me:?} core"
        );
        // Losing means the other core is parking this one; this core's
        // interrupts are open, so it answers while it waits. The deadline
        // counts only time in which no answer ended: `now` is read before
        // `ANSWERS`, and the snapshot before `began`.
        let caller = core::panic::Location::caller();
        PARK_LINE[me as usize].store(caller.line(), Ordering::Relaxed);
        PARK_FILE[me as usize].store(caller.file().as_ptr() as u32, Ordering::Relaxed);
        PHASE[me as usize].store(1, Ordering::Relaxed);
        WANTS[me as usize].store(true, Ordering::Release);
        let mut answered = ANSWERS[me as usize].load(Ordering::Relaxed);
        let mut began = cycles();
        while !(my_turn(me)
            && OWNER
                .compare_exchange(NOBODY, me as u8, Ordering::Acquire, Ordering::Relaxed)
                .is_ok())
        {
            let now = cycles();
            let seen = ANSWERS[me as usize].load(Ordering::Relaxed);
            if seen != answered {
                answered = seen;
                began = cycles();
            } else if now.wrapping_sub(began) >= ANSWER_DEADLINE {
                panic!("the {me:?} core could not claim a park within 1 s");
            }
            spin_loop();
        }
        LAST.store(me as u8, Ordering::Relaxed);
        WANTS[me as usize].store(false, Ordering::Relaxed);
        PHASE[me as usize].store(2, Ordering::Relaxed);
        raise(other);
        let began = cycles();
        while !ANSWERED[other as usize].load(Ordering::Acquire) {
            if cycles().wrapping_sub(began) >= ANSWER_DEADLINE {
                panic!("the {other:?} core did not answer a park within 1 s");
            }
            spin_loop();
        }
        let held_at = cycles();
        PHASE[me as usize].store(3, Ordering::Relaxed);
        ANSWER_MAX[me as usize].fetch_max(held_at.wrapping_sub(began), Ordering::Relaxed);
        PARKS[me as usize].fetch_add(1, Ordering::Relaxed);
        Parked {
            other: Some(other),
            raised_at: began,
            held_at,
            _core: PhantomData,
        }
    }

    /// The turn rule: a core that claimed the last park claims again only
    /// once the other core is not waiting for one and has run `TURN_GAP`
    /// since the release. Neither core can win every claim, and back-to-back
    /// parks (a sector-by-sector erase, page programs) leave the other core
    /// time for its interrupts and its thread between them.
    fn my_turn(me: Core) -> bool {
        LAST.load(Ordering::Relaxed) != me as u8
            || (!WANTS[me.other() as usize].load(Ordering::Acquire)
                && cycles().wrapping_sub(RELEASED_AT[me as usize].load(Ordering::Relaxed))
                    >= TURN_GAP)
    }

    impl Drop for Parked {
        fn drop(&mut self) {
            let Some(other) = self.other else {
                return;
            };
            PHASE[other.other() as usize].store(4, Ordering::Relaxed);
            RELEASE[other as usize].store(true, Ordering::Release);
            while ANSWERED[other as usize].load(Ordering::Acquire) {
                spin_loop();
            }
            let me = other.other() as usize;
            let now = cycles();
            HOLD_MAX[me].fetch_max(now.wrapping_sub(self.held_at), Ordering::Relaxed);
            PARKED_US[me].fetch_add(
                now.wrapping_sub(self.raised_at) / CPU_MHZ,
                Ordering::Relaxed,
            );
            RELEASED_AT[me].store(now, Ordering::Relaxed);
            OWNER.store(NOBODY, Ordering::Release);
            PHASE[me].store(0, Ordering::Relaxed);
        }
    }

    /// How a panicking core left the other one.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Stopped {
        /// It answered, so it held no lock, and spins in its answer handler
        /// until the reset.
        Answered,
        /// It did not answer within 1 ms and is stalled in hardware wherever
        /// it was, until [`reset_after_panic`] lets it go.
        Frozen,
        /// The app core never started.
        Alone,
    }

    /// For the panic handler, with this core's interrupts masked: ask the
    /// other core to answer and wait 1 ms. One that answers spins in RAM for
    /// good; only one that does not is stalled in hardware.
    pub fn stop_other_for_panic() -> Stopped {
        if !LAUNCHED.load(Ordering::Acquire) {
            return Stopped::Alone;
        }
        let other = Core::current().other();
        PANICKING.store(true, Ordering::Release);
        raise(other);
        let began = cycles();
        while !ANSWERED[other as usize].load(Ordering::Acquire)
            && cycles().wrapping_sub(began) < PANIC_ANSWER_WAIT
        {
            spin_loop();
        }
        if ANSWERED[other as usize].load(Ordering::Acquire) {
            return Stopped::Answered;
        }
        crate::drivers::boot_watch::reset_chip_within(PANIC_RESET_WITHIN);
        // SAFETY: the panic handler, then the reset, is all that runs after
        // this; a frozen core may hold a lock, which neither takes.
        unsafe { cpu_control().park_core(other.cpu()) };
        Stopped::Frozen
    }

    /// Reset the chip from the panic handler. The stall fields sit in the RTC
    /// domain, which a software reset keeps: a radio core stalled by a
    /// panicking app core would never boot again. So a frozen core runs
    /// again for the few cycles before the reset takes it.
    pub fn reset_after_panic() -> ! {
        if LAUNCHED.load(Ordering::Acquire) {
            cpu_control().unpark_core(Core::current().other().cpu());
            crate::drivers::boot_watch::disarm();
        }
        esp_hal::system::software_reset()
    }

    /// Clear both cores' stall fields, first thing at boot on the radio core.
    /// A reset that keeps the RTC domain keeps them: a stalled app core would
    /// only wait for `start_app`, but a stalled radio core never runs this,
    /// so a core reset inside a panic that froze it (a USB reset from the
    /// host, a timer-group watchdog) still strands the chip until a power-on,
    /// brownout or RTC watchdog reset. The panic's own reset releases it
    /// first ([`reset_after_panic`]).
    pub fn clear_stalls() {
        let mut control = cpu_control();
        control.unpark_core(Cpu::AppCpu);
        control.unpark_core(Cpu::ProCpu);
    }

    /// By claimant core: parks taken since boot.
    pub struct ParkStats {
        pub parks: u32,
        /// The slowest answer, in µs.
        pub answer_max_us: u32,
        /// The longest hold, from the answer to the release, in µs.
        pub hold_max_us: u32,
        /// The other core's time parked, summed, in µs.
        pub parked_us: u32,
    }

    pub fn park_stats() -> [ParkStats; 2] {
        Core::ALL.map(|core| ParkStats {
            parks: PARKS[core as usize].load(Ordering::Relaxed),
            answer_max_us: ANSWER_MAX[core as usize].load(Ordering::Relaxed) / CPU_MHZ,
            hold_max_us: HOLD_MAX[core as usize].load(Ordering::Relaxed) / CPU_MHZ,
            parked_us: PARKED_US[core as usize].load(Ordering::Relaxed),
        })
    }

    pub fn started() -> bool {
        STARTED.load(Ordering::Acquire)
    }

    /// Whether the hardware holds `core`: its stall fields, which only a
    /// panic sets, or before `start_app` the app core's run stall.
    pub fn stalled(core: Core) -> bool {
        !esp_hal::system::is_running(core.cpu())
    }

    fn cpu_control() -> CpuControl<'static> {
        // SAFETY: `start_app` consumed the token; the panic path and boot
        // write only the cores' stall fields.
        CpuControl::new(unsafe { CPU_CTRL::steal() })
    }

    fn system() -> &'static esp32s3::system::RegisterBlock {
        // SAFETY: SYSTEM is a fixed register block; callers write only the
        // `FROM_CPU_INTR` request registers, each one word.
        unsafe { &*esp32s3::SYSTEM::ptr() }
    }

    #[inline(always)]
    fn raise(core: Core) {
        let request = system().cpu_intr_from_cpu(core.answer_interrupt());
        request.write(|w| w.cpu_intr().set_bit());
        let _ = request.read();
    }

    /// Hunt: the park words for `stuck::keep`. 0: OWNER | LAST << 8 | flags
    /// << 16 (bit 0/1 WANTS, 2/3 ANSWERED, 4/5 RELEASE, 6 PANICKING); 1/2:
    /// core 0's park line and file; 3/4: core 1's; 5: PHASE 0 | PHASE 1 <<
    /// 8; 6: core 0's parks; 7: core 1's answers.
    #[inline(always)]
    fn park_state() -> [u32; 8] {
        let flag = |on: bool, bit: u32| u32::from(on) << bit;
        let flags = flag(WANTS[0].load(Ordering::Relaxed), 0)
            | flag(WANTS[1].load(Ordering::Relaxed), 1)
            | flag(ANSWERED[0].load(Ordering::Relaxed), 2)
            | flag(ANSWERED[1].load(Ordering::Relaxed), 3)
            | flag(RELEASE[0].load(Ordering::Relaxed), 4)
            | flag(RELEASE[1].load(Ordering::Relaxed), 5)
            | flag(PANICKING.load(Ordering::Relaxed), 6);
        [
            u32::from(OWNER.load(Ordering::Relaxed))
                | u32::from(LAST.load(Ordering::Relaxed)) << 8
                | flags << 16,
            PARK_LINE[0].load(Ordering::Relaxed),
            PARK_FILE[0].load(Ordering::Relaxed),
            PARK_LINE[1].load(Ordering::Relaxed),
            PARK_FILE[1].load(Ordering::Relaxed),
            u32::from(PHASE[0].load(Ordering::Relaxed))
                | u32::from(PHASE[1].load(Ordering::Relaxed)) << 8,
            PARKS[0].load(Ordering::Relaxed),
            ANSWERS[1].load(Ordering::Relaxed),
        ]
    }

    #[esp_hal::ram]
    extern "C" fn answer_radio() {
        answer(Core::Radio);
    }

    #[esp_hal::ram]
    extern "C" fn answer_app() {
        answer(Core::App);
    }

    /// Inlined into the two `#[ram]` handlers, so the whole answer runs from
    /// RAM and reads only the DRAM atomics above: nothing in it fetches
    /// through the flash cache, which a flash write on the claimant turns
    /// off. It clears this core's `INTENABLE`, so no interrupt of any level
    /// (peripheral, timer, software, the other core's request) runs on it
    /// until the release. `xsr intenable` inlines; esp-hal's run-level change
    /// would be a call into flash.
    #[inline(always)]
    fn answer(me: Core) {
        system()
            .cpu_intr_from_cpu(me.answer_interrupt())
            .write(|w| w.cpu_intr().clear_bit());
        let enabled = interrupt::disable();
        let me = me as usize;
        let began = cycles();
        ANSWERED[me].store(true, Ordering::Release);
        while !RELEASE[me].load(Ordering::Acquire) || PANICKING.load(Ordering::Acquire) {
            if me == Core::App as usize
                && DEADLINE_ARMED.load(Ordering::Relaxed)
                && !PANICKING.load(Ordering::Acquire)
                && cycles().wrapping_sub(began) >= ANSWER_DEADLINE
            {
                super::stuck::keep(park_state());
            }
            spin_loop();
        }
        RELEASE[me].store(false, Ordering::Relaxed);
        ANSWERS[me].fetch_add(1, Ordering::Relaxed);
        ANSWERED[me].store(false, Ordering::Release);
        // SAFETY: restores this core's own mask, from the `disable` above.
        unsafe { interrupt::set_mask(enabled) };
    }
}
