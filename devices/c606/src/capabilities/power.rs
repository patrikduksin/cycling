//! One C606 owner coordinates hardware shutdown independently of the shell.
use crate::drivers::power_transition::Gate;
use crate::drivers::power_transition::Transition;
use core::cell::RefCell;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::AtomicU8;
use core::sync::atomic::Ordering;
use device_api::observation::Error;
use device_api::power::Capabilities;
use device_api::power::Failure;
use device_api::power::Operation;
use device_api::power::PeripheralState;
use device_api::power::State;
use device_api::power::Status;
use device_api::power::Support;
use device_api::power::WakeSources;
use device_api::sensors::Startup;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_time::Instant;
use embassy_time::Timer;
use esp_hal::ledc::LowSpeed;
use esp_hal::ledc::channel::Channel;
use esp_hal::ledc::channel::ChannelIFace;

pub static ACCESS: Gate = Gate::new();
static TRANSITION: Mutex<CriticalSectionRawMutex, RefCell<Transition>> =
    Mutex::new(RefCell::new(Transition::new()));
struct Backlight {
    channel: Channel<'static, LowSpeed>,
    percent: u8,
}
static BRIGHTNESS: AtomicU8 = AtomicU8::new(0);
/// The backlight's duty as the LEDC owner last set it.
static LIT: AtomicU8 = AtomicU8::new(0);
/// The backlight composition asks for while charging standby shows the charge.
static STANDBY_LIGHT: AtomicU8 = AtomicU8::new(0);
static LIGHT_FAILED: AtomicBool = AtomicBool::new(false);

/// Accept a brightness target. The sole LEDC owner applies it on its next tick;
/// driver failure is observable through the Power capability's availability.
pub fn brightness(percent: u8) -> Result<(), Error> {
    let _access = ACCESS.enter()?;
    if percent > 100 {
        return Err(Error::Invalid);
    }
    if LIGHT_FAILED.load(Ordering::Acquire) {
        return Err(Error::Failed);
    }
    BRIGHTNESS.store(percent, Ordering::Release);
    Ok(())
}
/// Charging standby: the device rests on USB power with normal work closed.
/// Only the display stays open, so the application can show the charge.
pub fn standby() -> bool {
    status().state == State::Charging
}
/// The backlight to show during charging standby, 0 for dark. It applies
/// only in standby; waking restores the selected brightness.
pub fn standby_light(percent: u8) {
    STANDBY_LIGHT.store(percent.min(100), Ordering::Release);
}
pub fn light_available() -> bool {
    !LIGHT_FAILED.load(Ordering::Acquire)
}
/// The backlight in percent as it shines, 0 when dark.
pub fn lit() -> u8 {
    LIT.load(Ordering::Relaxed)
}
fn backlight(light: &mut Backlight, suspend: bool) -> Result<(), Error> {
    let percent = if suspend {
        0
    } else {
        BRIGHTNESS.load(Ordering::Acquire)
    };
    let result = light.channel.set_duty(percent).map_err(|_| Error::Failed);
    LIGHT_FAILED.store(result.is_err(), Ordering::Release);
    if result.is_ok() {
        light.percent = percent;
    }
    result
}
pub fn capabilities() -> Capabilities {
    // Stock establishes the fixed shutdown operation. Electrical effects and
    // selectable wake sources remain unknown until physical validation.
    Capabilities {
        shutdown: Support::Supported,
        sleep: Support::Supported,
        sleep_timer_ms: Some(10_000),
        wake: Support::Supported,
        shutdown_wake: WakeSources {
            button: Support::Supported,
            usb: Support::Unknown,
            timer: Support::Unsupported,
        },
        sleep_wake: WakeSources {
            button: Support::Unknown,
            usb: Support::Unknown,
            timer: Support::Supported,
        },
    }
}
pub fn status() -> Status {
    let mut status = TRANSITION.lock(|t| t.borrow().status());
    if status.state == State::Idle
        && !crate::drivers::companion_startup::service_ready(super::sensors::startup_phase())
    {
        status.state = State::Initializing;
        status.ready = false;
    }
    status
}
pub fn request(operation: Operation, now: u64) -> Result<(), Error> {
    request_after(operation, 0, now)
}
pub fn request_after(operation: Operation, delay_ms: u32, now: u64) -> Result<(), Error> {
    if delay_ms > device_api::power::MAX_DELAY_MS
        || (delay_ms != 0 && operation != Operation::Shutdown)
    {
        return Err(Error::Invalid);
    }
    if operation == Operation::Wake {
        if status().state != State::Charging {
            return Err(Error::Unavailable);
        }
        super::sensors::power_request_wake()?;
        return TRANSITION.lock(|t| t.borrow_mut().wake(now));
    }
    // Shutdown sends the power-off frame, not the startup acknowledgment.
    // Refusing a degraded companion leaves the device on battery with no way
    // to restart a lost scan.
    if !crate::drivers::companion_startup::service_ready(super::sensors::startup_status()) {
        return Err(Error::Unavailable);
    }
    TRANSITION.lock(|t| {
        if delay_ms == 0 {
            t.borrow_mut().request(operation, now)?;
        } else {
            t.borrow_mut().request_after(operation, delay_ms, now)?;
        }
        ACCESS.close();
        Ok(())
    })
}
fn abort(failure: Failure, now: u64) {
    TRANSITION.lock(|t| t.borrow_mut().abort(failure, now));
}

#[derive(Default)]
struct Work {
    charging: bool,
    wifi: bool,
    ble: bool,
    ant: bool,
    gnss: bool,
    sound: bool,
    dark: bool,
    restoring: bool,
    restore_failed: bool,
    uart: Option<(u32, u32)>,
    sleep_boundary: Option<u64>,
    /// The pressure page was reporting when sleep began.
    pressure: bool,
    /// Wi-Fi, BLE and ANT whose quiescence failed during a shutdown. The
    /// power-off frame removes them anyway; aborting would keep the device on.
    forgone: [bool; 3],
}
fn begin(started: &mut bool, request: impl FnOnce() -> Result<(), Error>) -> Result<(), Error> {
    if !*started {
        match request() {
            Ok(()) => *started = true,
            // The owner has not accepted this request; it is safe to wait and
            // try admission again. Accepted operations are never resubmitted.
            Err(Error::Unavailable) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[embassy_executor::task]
pub async fn run(channel: Channel<'static, LowSpeed>) {
    let mut light = Backlight {
        channel,
        percent: 0,
    };
    let mut work = Work::default();
    let mut previous = State::Idle;
    loop {
        let now = Instant::now().as_millis();
        let phase = super::sensors::startup_phase();
        if TRANSITION.lock(|t| t.borrow().status().state) == State::Idle
            && phase == Startup::Charging
        {
            ACCESS.close();
            super::io::power_boundary(now);
            work = Work {
                charging: true,
                uart: super::io::snapshot(now).map(|s| (s.uart_errors, s.companion_bad_crc)),
                ..Work::default()
            };
            TRANSITION.lock(|t| t.borrow_mut().begin_charging(now));
        }
        if work.charging
            && matches!(
                status().state,
                State::Charging | State::Quiescing | State::Failed
            )
            && matches!(super::sensors::startup_reason(), Some(5 | 6))
        {
            // The companion itself owns this physical button transition. Do not
            // send a second initialization command in response to its report.
            TRANSITION.lock(|t| t.borrow_mut().physical_wake(now));
        }
        if status().ready && !ACCESS.closed() && light.percent != BRIGHTNESS.load(Ordering::Acquire)
        {
            let _ = backlight(&mut light, false);
        }
        let standby = STANDBY_LIGHT.load(Ordering::Acquire);
        if status().state == State::Charging && light.percent != standby {
            let result = light.channel.set_duty(standby).map_err(|_| Error::Failed);
            LIGHT_FAILED.store(result.is_err(), Ordering::Release);
            if result.is_ok() {
                light.percent = standby;
            }
        }
        LIT.store(light.percent, Ordering::Relaxed);
        TRANSITION.lock(|t| t.borrow_mut().tick(now));
        match status().state {
            State::Requested => {
                work = Work::default();
                if status().prepare_at_ms.is_some_and(|at| now >= at) && ACCESS.drained() {
                    work.uart =
                        super::io::snapshot(now).map(|s| (s.uart_errors, s.companion_bad_crc));
                    super::io::power_boundary(now);
                    TRANSITION.lock(|t| t.borrow_mut().quiescing(now));
                }
            }
            State::Quiescing => prepare(&mut work, &mut light, now),
            State::Recovering => recover(&mut work, &mut light, now),
            // Admission never reopened after the failed recovery, so once
            // accepted IO drains nothing else can drive the hardware.
            State::Failed
                if TRANSITION.lock(|t| t.borrow().unrecovered_shutdown()) && ACCESS.drained() =>
            {
                log::warn!(target: "power", "recovery failed; turning off anyway");
                let _ = backlight(&mut light, true);
                submit_shutdown(now);
            }
            State::Failed | State::Uncertain
                if TRANSITION.lock(|t| t.borrow().unrecovered_wake()) && ACCESS.drained() =>
            {
                log::warn!(target: "power", "recovery failed; restarting");
                // Let the warning reach the console first.
                Timer::after_millis(100).await;
                esp_hal::system::software_reset();
            }
            _ => {}
        }
        let current = status();
        if current.state != previous {
            log::info!(target: "power", "sequence={} state={:?} failure={:?} ready={}", current.sequence, current.state, current.failure, current.ready);
            previous = current.state;
        }
        Timer::after_millis(10).await;
    }
}

fn prepare(work: &mut Work, light: &mut Backlight, now: u64) {
    let errors = super::io::snapshot(now).map(|s| (s.uart_errors, s.companion_bad_crc));
    if work.uart.is_none() || errors != work.uart {
        abort(Failure::Companion, now);
        return;
    }
    let requests = [
        (
            begin(&mut work.wifi, || crate::drivers::wifi::power_request(true)),
            Failure::Wifi,
        ),
        (
            begin(&mut work.ble, || {
                crate::drivers::bluetooth::power_request(true)
            }),
            Failure::Ble,
        ),
        (
            begin(&mut work.ant, || super::ant::power_request(true, now)),
            Failure::Ant,
        ),
        (
            begin(&mut work.gnss, || {
                super::position_control::power_suspend(now)
            }),
            Failure::Gnss,
        ),
        (
            begin(&mut work.sound, || super::sound::power_stop(now)),
            Failure::Sound,
        ),
    ];
    let shutdown = !work.charging && status().operation == Some(Operation::Shutdown);
    for (index, (result, failure)) in requests.into_iter().enumerate() {
        if result.is_err() {
            if shutdown && index < work.forgone.len() {
                forgo(work, index, failure);
            } else {
                abort(failure, now);
                return;
            }
        }
    }
    let radios = [
        (
            work.wifi,
            crate::drivers::wifi::power_status(),
            Failure::Wifi,
        ),
        (
            work.ble,
            crate::drivers::bluetooth::power_status(),
            Failure::Ble,
        ),
        (work.ant, super::ant::power_status(), Failure::Ant),
    ];
    for (index, &(started, state, failure)) in radios.iter().enumerate() {
        if shutdown && state == PeripheralState::Failed {
            forgo(work, index, failure);
        } else if started && state == PeripheralState::Failed {
            abort(failure, now);
            return;
        }
    }
    let gnss = super::position_control::snapshot();
    let sound = super::sound::snapshot();
    if work.gnss && gnss.state == device_api::position_control::State::Failed {
        abort(Failure::Gnss, now);
        return;
    }
    if work.sound && sound.state == device_api::sound::State::Failed {
        abort(Failure::Sound, now);
        return;
    }
    if !radios
        .iter()
        .zip(work.forgone)
        .all(|((started, state, _), forgone)| {
            forgone || (*started && *state == PeripheralState::Quiescent)
        })
        || !work.gnss
        || gnss.state != device_api::position_control::State::SilenceObserved
        || !work.sound
        || sound.state != device_api::sound::State::Elapsed
        || !ACCESS.drained()
    {
        return;
    }
    // Display DMA and flash are synchronous and hold access leases until return.
    // Admission remains closed through command submission and any uncertain result.
    work.dark = true;
    if backlight(light, true).is_err() {
        abort(Failure::Display, now);
        return;
    }
    if work.charging {
        TRANSITION.lock(|t| t.borrow_mut().charging(now));
        return;
    }
    if status().operation == Some(Operation::Sleep) {
        work.pressure = matches!(
            super::sensors::snapshot(now).pressure,
            device_api::observation::Observation::Fresh { .. }
        );
        super::io::sleep_boundary(now);
        TRANSITION.lock(|t| t.borrow_mut().sleeping(now));
        log::info!(target: "power", "sleep entering timer_seconds=10 companion=running");
        let parked = crate::cores::park();
        let observed = crate::drivers::sleep::enter(|| {
            // Discard the intentional UART gap before pending interrupts run.
            super::io::sleep_boundary(Instant::now().as_millis());
        });
        drop(parked);
        if let Ok(observed) = observed {
            firmware_services::network_time::sleep_elapsed(
                observed.rtc_elapsed_us,
                observed.uptime_elapsed_us,
            );
        }
        log::info!(target: "power", "sleep returned {:?}", observed);
        let now = Instant::now().as_millis();
        work.sleep_boundary = Some(now);
        let slept = observed.is_ok_and(|o| o.outcome == crate::drivers::sleep::Outcome::TimerWake);
        let uncertain = observed.is_ok_and(|o| {
            matches!(
                o.outcome,
                crate::drivers::sleep::Outcome::TimedOut
                    | crate::drivers::sleep::Outcome::UnexpectedWake
            )
        });
        TRANSITION.lock(|t| {
            if uncertain {
                t.borrow_mut().sleep_uncertain(now);
            } else {
                t.borrow_mut().sleep_returned(slept, now);
            }
        });
        return;
    }
    submit_shutdown(now);
}

fn forgo(work: &mut Work, index: usize, failure: Failure) {
    if !work.forgone[index] {
        work.forgone[index] = true;
        log::warn!(target: "power", "shutdown goes on without {:?} quiescence", failure);
    }
}

fn submit_shutdown(now: u64) {
    super::sensors::loss();
    super::ant::loss(now);
    super::positioning::invalidate();
    let result =
        crate::drivers::companion_uart::send(&crate::drivers::power_transition::shutdown_frame());
    TRANSITION.lock(|t| t.borrow_mut().submitted(result, now));
}

fn recover(work: &mut Work, light: &mut Backlight, now: u64) {
    // Failed charging preparation must not silently turn radios/GNSS back on.
    // Only an operating-reason report or accepted Wake requests active recovery.
    if work.charging && status().operation != Some(Operation::Wake) {
        TRANSITION.lock(|t| t.borrow_mut().standby_failed());
        return;
    }
    if !work.restoring {
        work.restoring = true;
        work.restore_failed |= work.dark && backlight(light, false).is_err();
        work.restore_failed |= work.wifi && crate::drivers::wifi::power_request(false).is_err();
        work.restore_failed |= work.ble && crate::drivers::bluetooth::power_request(false).is_err();
        work.restore_failed |= work.ant && super::ant::power_request(false, now).is_err();
        work.restore_failed |= work.gnss && super::position_control::power_resume(now).is_err();
    }
    let recovery = crate::drivers::power_transition::recovery_status(
        [
            work.wifi.then(crate::drivers::wifi::power_status),
            work.ble.then(crate::drivers::bluetooth::power_status),
            work.ant.then(super::ant::power_status),
        ],
        work.gnss.then(|| super::position_control::snapshot().state),
        work.sound.then(|| super::sound::snapshot().state),
    );
    if work.restore_failed || recovery == PeripheralState::Failed {
        TRANSITION.lock(|t| t.borrow_mut().recovery_failed());
    } else if recovery == PeripheralState::Running
        && work.sleep_boundary.is_none_or(|at| {
            crate::drivers::power_transition::sensors_after(
                super::sensors::snapshot(now),
                at,
                work.pressure,
            )
        })
        && (!work.charging
            || crate::drivers::companion_startup::service_ready(super::sensors::startup_phase()))
    {
        TRANSITION.lock(|t| t.borrow_mut().recovered());
        super::io::power_boundary(now);
        ACCESS.open();
    }
}
