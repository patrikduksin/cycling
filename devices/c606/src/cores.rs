//! The chip's two cores and what each runs: the radio core owns the radios,
//! acquisition and every hardware interrupt; the app core runs the pass.
//!
//! [`park`] stops the other core where it holds no lock. The claimant raises
//! the other core's answer interrupt (`FROM_CPU_INTR2` answers on the radio
//! core, `FROM_CPU_INTR3` on the app core). Its handler runs from RAM at
//! priority 3, below the level every lock masks to (critical section, heap
//! and scheduler all mask to 5), so it runs only while its core holds none.
//! It says so in `ANSWERED` and spins on `RELEASE`, reading only DRAM
//! atomics; the claimant then stalls it in hardware. Dropping [`Parked`]
//! undoes both. A panic uses the same answer with `PANICKING` set and never
//! releases.

#[cfg(feature = "hardware")]
pub mod probe;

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
    const APP_STACK: usize = 16 * 1024;
    /// `board::init` runs both cores at this clock; waits count its cycles,
    /// which need no lock to read.
    const CPU_MHZ: u32 = 240;
    const ANSWER_DEADLINE: u32 = CPU_MHZ * 1_000_000;
    const PANIC_ANSWER_WAIT: u32 = CPU_MHZ * 1_000;
    const NOBODY: u8 = u8::MAX;

    /// The app core runs and binds its answer interrupt.
    static STARTED: AtomicBool = AtomicBool::new(false);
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

    /// Run `app` on the app core with its own executor, on a 16 KiB stack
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

    /// Run `f` with this core's interrupts masked. The other core runs on;
    /// this is not a lock.
    #[inline(always)]
    pub fn masked<R>(f: impl FnOnce() -> R) -> R {
        interrupt::free(f)
    }

    /// The other core, stopped where it held no lock; it runs again on drop.
    /// `!Send`: the core that parked it releases it.
    #[must_use]
    pub struct Parked {
        other: Option<Core>,
        _core: PhantomData<*const ()>,
    }

    /// Stop the other core where it holds no critical section, heap or
    /// scheduler lock. Call holding none: the other core may be spinning for
    /// a lock the caller holds, masked, and never answer. Before the app core
    /// starts there is nothing to stop. Panics when the other core does not
    /// answer within 1 s, naming it.
    pub fn park() -> Parked {
        let me = Core::current();
        assert_eq!(
            interrupt::get_level(),
            0,
            "park on the {me:?} core with interrupts masked"
        );
        let other = me.other();
        if !STARTED.load(Ordering::Acquire) {
            return Parked {
                other: None,
                _core: PhantomData,
            };
        }
        // Losing means the other core is parking this one; this core's
        // interrupts are open, so it answers while it waits.
        while OWNER
            .compare_exchange(NOBODY, me as u8, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        raise(other);
        let began = cycles();
        while !ANSWERED[other as usize].load(Ordering::Acquire) {
            if cycles().wrapping_sub(began) >= ANSWER_DEADLINE {
                panic!("the {other:?} core did not answer a park within 1 s");
            }
            spin_loop();
        }
        ANSWER_MAX[me as usize].fetch_max(cycles().wrapping_sub(began), Ordering::Relaxed);
        PARKS[me as usize].fetch_add(1, Ordering::Relaxed);
        // SAFETY: the other core spins in its answer handler from RAM and
        // holds no lock, so stalling it there blocks nothing this core takes.
        unsafe { cpu_control().park_core(other.cpu()) };
        Parked {
            other: Some(other),
            _core: PhantomData,
        }
    }

    impl Drop for Parked {
        fn drop(&mut self) {
            let Some(other) = self.other else {
                return;
            };
            cpu_control().unpark_core(other.cpu());
            RELEASE[other as usize].store(true, Ordering::Release);
            while ANSWERED[other as usize].load(Ordering::Acquire) {
                spin_loop();
            }
            OWNER.store(NOBODY, Ordering::Release);
        }
    }

    /// How a panicking core left the other one.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Stopped {
        /// It answered, so it held no lock, and is stalled.
        Answered,
        /// It did not answer within 1 ms and is stalled wherever it was.
        Frozen,
        /// The app core never started.
        Alone,
    }

    /// For the panic handler, with this core's interrupts masked: ask the
    /// other core to answer, wait 1 ms, stall it either way. It never runs
    /// again.
    pub fn stop_other_for_panic() -> Stopped {
        if !STARTED.load(Ordering::Acquire) {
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
        let answered = ANSWERED[other as usize].load(Ordering::Acquire);
        // SAFETY: the reset that ends the panic is the only thing that runs
        // after this; a frozen core may hold a lock, which nothing takes.
        unsafe { cpu_control().park_core(other.cpu()) };
        if answered {
            Stopped::Answered
        } else {
            Stopped::Frozen
        }
    }

    /// Reset the chip from the panic handler. The stall fields sit in the RTC
    /// domain, which a software reset keeps: a radio core stalled by a
    /// panicking app core would never boot again. So the other core runs
    /// again for the few cycles before the reset takes it.
    pub fn reset_after_panic() -> ! {
        if STARTED.load(Ordering::Acquire) {
            cpu_control().unpark_core(Core::current().other().cpu());
        }
        esp_hal::system::software_reset()
    }

    /// Clear both cores' stall fields, first thing at boot on the radio core.
    /// A reset that keeps the RTC domain keeps them: a stalled app core would
    /// only wait for `start_app`, but a stalled radio core never runs this,
    /// so a core reset while the app core holds it parked (a timer-group
    /// watchdog, a USB reset from the host) still strands the chip until a
    /// power-on, brownout or RTC watchdog reset. Panics release it first
    /// ([`reset_after_panic`]).
    pub fn clear_stalls() {
        let mut control = cpu_control();
        control.unpark_core(Cpu::AppCpu);
        control.unpark_core(Cpu::ProCpu);
    }

    /// By claimant core: parks taken since boot and the slowest answer in µs.
    pub fn park_stats() -> [(u32, u32); 2] {
        Core::ALL.map(|core| {
            (
                PARKS[core as usize].load(Ordering::Relaxed),
                ANSWER_MAX[core as usize].load(Ordering::Relaxed) / CPU_MHZ,
            )
        })
    }

    pub fn started() -> bool {
        STARTED.load(Ordering::Acquire)
    }

    fn cpu_control() -> CpuControl<'static> {
        // SAFETY: `start_app` consumed the token; parking only writes the
        // stall fields of the other core, as esp-storage's auto-park does.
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

    #[esp_hal::ram]
    extern "C" fn answer_radio() {
        answer(Core::Radio);
    }

    #[esp_hal::ram]
    extern "C" fn answer_app() {
        answer(Core::App);
    }

    #[inline(always)]
    fn answer(me: Core) {
        system()
            .cpu_intr_from_cpu(me.answer_interrupt())
            .write(|w| w.cpu_intr().clear_bit());
        let me = me as usize;
        ANSWERED[me].store(true, Ordering::Release);
        while !RELEASE[me].load(Ordering::Acquire) || PANICKING.load(Ordering::Acquire) {
            spin_loop();
        }
        RELEASE[me].store(false, Ordering::Relaxed);
        ANSWERED[me].store(false, Ordering::Release);
    }
}
