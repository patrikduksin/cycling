//! Deterministic owned devices for the portable shell. No physical timing claims.
use device_api::display::Display;
use device_api::display::Geometry;
use device_api::display::Rows;
use device_api::input::Controls;
use device_api::input::Edge;
use device_api::input::Fixtures;
use device_api::input::Input;
use device_api::input::InputSource;
use device_api::journal::{MethodId, Script as _};
use device_api::observation::Availability;
use device_api::observation::Error;
use device_api::power::Power;
use device_api::storage::OwnedFlash;
use device_api::storage::Region;
use firmware_services::input::Edges;
use firmware_services::trace::wire::{Wire as _, Writer};
use firmware_shell::rendering::record::{self, Kind};
use firmware_shell::rendering::work::{self, Work};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

#[derive(Clone)]
pub struct DisplayDevice(pub Rc<RefCell<Frame>>);
pub struct Frame {
    pub geometry: Geometry,
    pub pixels: Vec<u16>,
    /// How each shown pixel was painted, with the shell's `paint-record`
    /// feature once the painting thread called `record::start`; empty
    /// otherwise.
    pub kinds: Vec<Kind>,
    pub glyphs: Vec<crate::screen::Drawn>,
    pub submissions: u32,
    pub fail_next: bool,
    pub refusals: Refusals,
    /// A `sim-bench` request to paint the next frame again and again.
    pub bench: Option<crate::bench::Request>,
    /// A hash of every frame shown since this was set, in order.
    pub hashes: Option<Vec<u64>>,
    pub probe: Option<crate::probe::Probe>,
    pub check_skipped_rows: bool,
    frames_since_check: u32,
}
pub const CHECK_EVERY: u32 = 8;
impl Frame {
    /// A new frame is on the panel.
    pub fn shown(&mut self, rows: usize, work: &Work) {
        self.submissions += 1;
        if let Some(hashes) = &mut self.hashes {
            hashes.push(hash(&self.pixels));
        }
        if let Some(probe) = &mut self.probe {
            probe.observe(&self.pixels, rows, work);
        }
    }
}
fn hash(pixels: &[u16]) -> u64 {
    let mut hasher = DefaultHasher::new();
    pixels.hash(&mut hasher);
    hasher.finish()
}
impl DisplayDevice {
    pub fn new(width: usize, height: usize) -> Self {
        record::keep_glyphs();
        Self(Rc::new(RefCell::new(Frame {
            geometry: Geometry { width, height },
            pixels: vec![0; width * height],
            kinds: Vec::new(),
            glyphs: Vec::new(),
            submissions: 0,
            fail_next: false,
            refusals: Refusals::default(),
            bench: None,
            hashes: None,
            probe: None,
            check_skipped_rows: true,
            frames_since_check: 0,
        })))
    }
}
impl Display for DisplayDevice {
    fn availability(&self) -> Availability {
        Availability::Ready
    }
    fn format(&self) -> device_api::display::Format {
        device_api::display::Format::Rgb565
    }
    fn geometry(&self) -> Geometry {
        self.0.borrow().geometry
    }
    fn submit(&mut self, rows: Rows, mut row: impl FnMut(usize, &mut [u16])) -> Result<(), Error> {
        let mut frame = self.0.borrow_mut();
        let injected = core::mem::take(&mut frame.fail_next);
        if let Some(error) = frame.refusals.refuse(injected, |w| rows.put(w)) {
            return Err(error);
        }
        let (width, height) = (frame.geometry.width, frame.geometry.height);
        if let Some(request) = &mut frame.bench {
            request.run((width, height), &mut row);
        }
        let counted = frame.probe.is_some();
        let Frame { pixels, kinds, .. } = &mut *frame;
        let mut repainted = vec![false; height];
        let _painted_elsewhere = record::take_glyphs();
        let mut paint = || {
            for y in rows.runs(height).flatten() {
                repainted[y] = true;
                let shown = &mut pixels[y * width..(y + 1) * width];
                record::open(shown);
                row(y, shown);
                if let Some(painted) = record::of(shown) {
                    kinds.resize(width * height, Kind::Unwritten);
                    kinds[y * width..(y + 1) * width].copy_from_slice(&painted);
                }
            }
        };
        let work = if counted {
            work::count(paint)
        } else {
            paint();
            Work::default()
        };
        let placed = crate::screen::on_panel(record::take_glyphs(), &frame.pixels, width);
        crate::screen::replace_repainted(&mut frame.glyphs, &repainted, placed);
        frame.shown(rows.count(height), &work);
        Ok(())
    }
    fn check(&mut self, rows: Rows, mut row: impl FnMut(usize, &mut [u16])) {
        let mut frame = self.0.borrow_mut();
        if !frame.check_skipped_rows {
            return;
        }
        frame.frames_since_check += 1;
        if frame.frames_since_check < CHECK_EVERY {
            return;
        }
        frame.frames_since_check = 0;
        let width = frame.geometry.width;
        let mut painted = vec![0; width];
        for y in rows.runs(frame.geometry.height).flatten() {
            let shown = &frame.pixels[y * width..(y + 1) * width];
            row(y, &mut painted);
            if shown == painted {
                continue;
            }
            if let Some(x) = (0..shown.len()).find(|&x| shown[x] != painted[x]) {
                panic!(
                    "the panel shows {:#06x} at {x},{y} but the frame paints {:#06x}: \
                     a skipped frame hid a change",
                    shown[x], painted[x]
                );
            }
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Model {
    pub name: &'static str,
    pub product: vana_domain::Product,
    pub width: usize,
    pub height: usize,
    pub touch: bool,
    pub buttons: Fixtures,
    /// The panel as VANA lays it out.
    pub device: &'static vana_draw::Device,
    pub fitted: Fitted,
    /// Owned regions backed by memory, with their sizes: they never survive
    /// power-off. Every other region is the simulator's durable flash.
    pub memory: &'static [(Region, usize)],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fitted {
    pub gps: bool,
    pub ant: bool,
    pub ble: bool,
    pub wifi: bool,
    pub sound: bool,
    pub shutdown: bool,
    pub card: bool,
    pub sensors: device_api::sensors::SensorSet,
}
impl Model {
    /// Whether `region` keeps its bytes across power-off.
    pub fn durable(&self, region: Region) -> bool {
        !self.memory.iter().any(|&(memory, _)| memory == region)
    }
    pub fn named(name: &str) -> Option<&'static Model> {
        crate::models::all()
            .iter()
            .copied()
            .find(|model| model.name == name)
    }
    pub fn input(&self) -> InputDevice {
        let touch = if self.touch {
            Availability::Ready
        } else {
            Availability::Unsupported
        };
        InputDevice::new(self.buttons, touch)
    }
}
#[derive(Clone)]
pub struct InputDevice {
    pub edges: Rc<RefCell<Edges>>,
    /// Edges a trace recorded, delivered as they were taken.
    pub replayed: Rc<RefCell<VecDeque<Edge>>>,
    pub controls: Controls,
    /// The recorded world a replay takes its edges from, and that
    /// method in it.
    pub twin: Option<(Scripted, MethodId)>,
}
impl InputDevice {
    pub fn new(buttons: Fixtures, touch: Availability) -> Self {
        Self {
            edges: Rc::new(RefCell::new(Edges::new())),
            replayed: Rc::default(),
            controls: Controls { touch, buttons },
            twin: None,
        }
    }
    pub fn push(&self, now: u64, event: Input) {
        let _ = self.edges.borrow_mut().push(now, event);
    }
}
impl InputSource for InputDevice {
    fn controls(&self) -> Controls {
        let recorded = self.twin.as_ref().and_then(|(world, _)| {
            let method = crate::twin::script::named("InputSource", "controls")?;
            world.borrow_mut().observation::<Controls>(method, &[])
        });
        recorded.unwrap_or(self.controls)
    }
    fn take_edge(&mut self) -> Option<Edge> {
        if let Some((world, method)) = &self.twin {
            return world.borrow_mut().edge(*method);
        }
        let replayed = self.replayed.borrow_mut().pop_front();
        replayed.or_else(|| self.edges.borrow_mut().pop())
    }
}
#[derive(Clone)]
pub struct PowerDevice(pub Rc<RefCell<PowerState>>);
pub struct PowerState {
    pub available: Availability,
    pub battery: Option<(u8, u16, u64)>,
    pub brightness: u8,
    pub writes: u32,
    pub fail: bool,
    pub refusals: Refusals,
    /// The recorded world a replay reads the backlight's
    /// availability from, and that method in it.
    pub twin: Option<(Scripted, MethodId)>,
}
impl PowerDevice {
    pub fn new(available: Availability) -> Self {
        Self(Rc::new(RefCell::new(PowerState {
            available,
            battery: None,
            brightness: 0,
            writes: 0,
            fail: false,
            refusals: Refusals::default(),
            twin: None,
        })))
    }
}
impl Power for PowerDevice {
    fn availability(&self) -> Availability {
        let state = self.0.borrow();
        let recorded = state.twin.as_ref().and_then(|(world, method)| {
            world.borrow_mut().observation::<Availability>(*method, &[])
        });
        recorded.unwrap_or(state.available)
    }
    fn battery(&self) -> Option<(u8, u16, u64)> {
        self.0.borrow().battery
    }
    fn brightness(&mut self, percent: u8) -> Result<(), Error> {
        let mut state = self.0.borrow_mut();
        state.writes += 1;
        if state.available == Availability::Unsupported {
            return Err(Error::Unsupported);
        }
        let injected = state.fail;
        if let Some(error) = state.refusals.refuse(injected, |w| percent.put(w)) {
            return Err(error);
        }
        state.brightness = percent;
        Ok(())
    }
}
/// The attempts an output refused this pass. A live device refuses what a
/// scenario injects and logs it for the trace; a replay refuses exactly the
/// attempts its trace holds.
#[derive(Default)]
pub struct Refusals {
    attempts: u8,
    pub refused: Vec<u8>,
    pub scripted: Vec<u8>,
    /// The recorded world a replay asks instead, and the sink's
    /// method in it.
    pub twin: Option<(Scripted, MethodId)>,
    recorded: device_api::journal::Sampled,
}

/// The recorded world of a replay, as its devices hold it.
pub type Scripted = Rc<RefCell<crate::twin::world::Recorded>>;
impl Refusals {
    /// A new pass: attempts count from zero again.
    pub fn begin_pass(&mut self) {
        self.attempts = 0;
    }
    /// The error this attempt is refused with, if it is. `args` are the
    /// sink's arguments as its recorder writes them.
    fn refuse(&mut self, injected: bool, args: impl FnOnce(&mut Writer)) -> Option<Error> {
        let attempt = self.attempts;
        self.attempts = attempt.saturating_add(1);
        let scripted = self.scripted.iter().position(|&at| at == attempt);
        if let Some(index) = scripted {
            self.scripted.remove(index);
        }
        let recorded = self.twin.as_ref().and_then(|(world, method)| {
            let mut world = world.borrow_mut();
            self.recorded.enter(world.pass().number);
            world.refused(*method, self.recorded.attempt(0), args)
        });
        let refused = recorded.or((injected || scripted.is_some()).then_some(Error::Failed));
        if refused.is_some() {
            self.refused.push(attempt);
        }
        refused
    }
}
#[derive(Clone)]
pub struct Memory {
    pub sectors: [[u8; 4096]; 2],
    pub available: Availability,
    pub fail: bool,
}
impl Default for Memory {
    fn default() -> Self {
        Self {
            sectors: [[0xff; 4096]; 2],
            available: Availability::Ready,
            fail: false,
        }
    }
}
impl Memory {
    /// A settings journal over a copy of this medium, lent for the
    /// process: the shell holds it `'static`.
    pub fn journal(&self) -> &'static mut firmware_shell::storage::Store<Memory> {
        Box::leak(Box::new(firmware_shell::storage::Store::new(self.clone())))
    }
    fn check(&self) -> Result<(), Error> {
        match self.available {
            Availability::Unsupported => Err(Error::Unsupported),
            Availability::Ready if !self.fail => Ok(()),
            _ => Err(Error::Failed),
        }
    }
}
impl OwnedFlash for Memory {
    type Error = Error;
    fn availability(&self, region: Region) -> Availability {
        if region == Region::Configuration {
            self.available
        } else {
            Availability::Unsupported
        }
    }
    fn geometry(&self, region: Region) -> device_api::storage::Geometry {
        device_api::storage::Geometry {
            capacity: if region == Region::Configuration {
                8192
            } else {
                0
            },
            program_size: 4,
            erase_size: 4096,
            durable: true,
        }
    }
    fn read(&mut self, region: Region, offset: usize, output: &mut [u8]) -> Result<(), Error> {
        if region != Region::Configuration {
            return Err(Error::Unsupported);
        }
        self.check()?;
        device_api::storage::checked_range::<()>(
            self.geometry(region).capacity,
            offset,
            output.len(),
            1,
        )
        .map_err(|_| Error::Invalid)?;
        for (i, byte) in output.iter_mut().enumerate() {
            *byte = self.sectors[(offset + i) / 4096][(offset + i) % 4096];
        }
        Ok(())
    }
    fn program(&mut self, region: Region, offset: usize, bytes: &[u8]) -> Result<(), Error> {
        if region != Region::Configuration {
            return Err(Error::Unsupported);
        }
        self.check()?;
        device_api::storage::checked_range::<()>(
            self.geometry(region).capacity,
            offset,
            bytes.len(),
            4,
        )
        .map_err(|_| Error::Invalid)?;
        for (i, byte) in bytes.iter().enumerate() {
            self.sectors[(offset + i) / 4096][(offset + i) % 4096] &= *byte;
        }
        Ok(())
    }
    fn erase(&mut self, region: Region, offset: usize, length: usize) -> Result<(), Error> {
        if region != Region::Configuration {
            return Err(Error::Unsupported);
        }
        self.check()?;
        device_api::storage::checked_range::<()>(
            self.geometry(region).capacity,
            offset,
            length,
            4096,
        )
        .map_err(|_| Error::Invalid)?;
        for i in offset..offset + length {
            self.sectors[i / 4096][i % 4096] = 0xff;
        }
        Ok(())
    }
}
/// Buzzer patterns as C606 advertises them.
pub(crate) const PATTERNS: &[device_api::sound::Pattern] = &[
    device_api::sound::Pattern {
        id: 0,
        frequency_hz: 3000,
        nominal_ms: 75,
        guard_ms: 500,
    },
    device_api::sound::Pattern {
        id: 10,
        frequency_hz: 4000,
        nominal_ms: 100,
        guard_ms: 500,
    },
    device_api::sound::Pattern {
        id: 21,
        frequency_hz: 2500,
        nominal_ms: 150,
        guard_ms: 500,
    },
    device_api::sound::Pattern {
        id: 22,
        frequency_hz: 3000,
        nominal_ms: 300,
        guard_ms: 700,
    },
];
/// The production player, with each submitted pattern recorded instead of played.
#[derive(Default)]
pub struct Speaker {
    player: firmware_services::sound::Player,
    pub played: Vec<(u64, u8)>,
}
impl Speaker {
    pub fn tick(&mut self, now: u64) {
        let played = &mut self.played;
        self.player.dispatch(now, |id| {
            if let Some(id) = id {
                played.push((now, id));
            }
            Ok(())
        });
    }
}
impl device_api::sound::Sound for Speaker {
    fn patterns(&self) -> &'static [device_api::sound::Pattern] {
        PATTERNS
    }
    fn snapshot(&self) -> device_api::sound::Snapshot {
        self.player.snapshot()
    }
    fn play(&mut self, id: u8, now: u64) -> Result<(), Error> {
        let pattern = PATTERNS.iter().find(|p| p.id == id).ok_or(Error::Invalid)?;
        self.player.play(*pattern, now)
    }
    fn stop(&mut self, now: u64) -> Result<(), Error> {
        self.player.stop(now)
    }
}
/// Companion battery and button observations as VANA samples them. The
/// simulated companion reports them once a second.
#[derive(Clone, Copy, Default)]
pub struct Battery {
    /// Percent and millivolts, or no report.
    pub level: Option<(u8, u16)>,
    pub charging: bool,
}
impl device_api::input::InputObservation for Battery {
    fn snapshot(&self, now: u64) -> Option<device_api::input::InputSnapshot> {
        let now = now - now % 1000;
        let battery = match self.level {
            Some(value) => device_api::observation::Observation::Fresh {
                value,
                received_ms: now,
            },
            None => device_api::observation::Observation::Unavailable,
        };
        Some(device_api::input::InputSnapshot {
            battery,
            // Stock treats power status zero as USB charging; 7 is the
            // status observed on battery.
            power: device_api::observation::Observation::Fresh {
                value: if self.charging { 0 } else { 7 },
                received_ms: now,
            },
            button_counts: [0; 3],
            touch_available: false,
            touch_errors: 0,
            companion_valid: 0,
            companion_bad_crc: 0,
            uart_errors: 0,
            input_lost: 0,
        })
    }
}

/// Preparation the C606 runs between accepting shutdown and going dark: it
/// quiesces Wi-Fi, BLE, ANT, GNSS and sound, then darkens the backlight.
/// Modelled, not measured; see the power-flow PR for device timings.
pub const SHUTDOWN_PREPARE_MS: u64 = 500;
/// From holding the top-left button in charging standby until work is
/// ready again: about a second on the C606, wake request to completed
/// recovery (`devices/c606/research/foundation-research.md`).
pub const WAKE_MS: u64 = 1_000;
/// How long the C606 waits for a wake's recovery before it gives up and
/// restarts its main CPU (`RECOVER_MS` in `drivers/power_transition.rs`).
pub const RECOVER_MS: u64 = 30_000;
/// How long C606's startup check waits after an operating reason for every
/// sensor to advance (`READY_WAIT_MS` in `drivers/companion_startup.rs`).
pub const READY_WAIT_MS: u64 = 10_000;

/// How this unit's companion differs from the one the model assumes.
/// Hardware, so a reboot keeps it.
#[derive(Clone, Copy, Debug)]
pub struct Companion {
    /// It sends the pressure page. Some C606 companions never do: the
    /// startup check then admits them degraded when its wait ends.
    pub pressure_page: bool,
    /// After a wake it shows the startup check nothing, so the wake's
    /// recovery fails and the device restarts its main CPU.
    pub wake_stalls: bool,
}
impl Default for Companion {
    fn default() -> Self {
        Self {
            pressure_page: true,
            wake_stalls: false,
        }
    }
}
impl Companion {
    /// From power-on until the startup check decides.
    pub fn boot_ms(&self) -> u64 {
        if self.pressure_page {
            crate::session::COMPANION_BOOT_MS
        } else {
            crate::session::RESTART_PROBE_MS + READY_WAIT_MS
        }
    }
    /// From a wake's operating reason until the startup check decides.
    pub fn wake_ms(&self) -> u64 {
        if self.pressure_page && !self.wake_stalls {
            WAKE_MS
        } else {
            READY_WAIT_MS
        }
    }
    /// What the startup check decides once the companion has started.
    pub fn started(&self, waking: bool) -> device_api::sensors::Startup {
        use device_api::sensors::Startup;
        if waking && self.wake_stalls {
            Startup::TimedOut
        } else if self.pressure_page {
            Startup::Ready
        } else {
            Startup::RunningDegraded
        }
    }
}

/// The companion started and runs, degraded or not.
pub fn running(startup: device_api::sensors::Startup) -> bool {
    use device_api::sensors::Startup;
    matches!(
        startup,
        Startup::Ready | Startup::AlreadyRunning | Startup::RunningDegraded
    )
}

/// What a main-CPU restart's probe finds of a companion that kept running.
/// One whose wait timed out still sends motion, so it runs degraded.
pub fn restarted(startup: device_api::sensors::Startup) -> device_api::sensors::Startup {
    use device_api::sensors::Startup;
    match startup {
        Startup::Ready => Startup::AlreadyRunning,
        Startup::TimedOut => Startup::RunningDegraded,
        other => other,
    }
}

/// Coordinated power control as C606 composition sees it
/// (`devices/c606/src/capabilities/power.rs`): work is not ready while the
/// companion starts, and an accepted shutdown closes work until power is gone.
pub struct PowerSwitch {
    pub now: u64,
    pub status: device_api::power::Status,
    /// The companion finished starting. `RunningDegraded` counts: shutdown
    /// sends the power-off frame, not the startup acknowledgment.
    pub startup_ready: bool,
    /// Work may run. Matches `startup_ready` so status and shutdown cannot drift.
    pub startup_running: bool,
    /// The model can turn itself off.
    pub shutdown: bool,
}
impl Default for PowerSwitch {
    fn default() -> Self {
        Self {
            now: 0,
            status: device_api::power::Status::IDLE,
            startup_ready: true,
            startup_running: true,
            shutdown: true,
        }
    }
}
impl PowerSwitch {
    /// A device the companion started for charging: work stays closed and
    /// only the panel is open, to show the charge.
    pub fn charging(shutdown: bool) -> Self {
        Self {
            status: device_api::power::Status {
                state: device_api::power::State::Charging,
                ready: false,
                ..device_api::power::Status::IDLE
            },
            shutdown,
            ..Self::default()
        }
    }

    /// Charging standby: the device rests with work closed until a wake.
    pub fn standby(&self) -> bool {
        self.status.state == device_api::power::State::Charging
    }

    /// The top-left button held in charging standby: the device recovers
    /// its work for [`WAKE_MS`].
    pub fn wake(&mut self) {
        if self.standby() {
            self.status = device_api::power::Status {
                sequence: self.status.sequence.wrapping_add(1),
                operation: Some(device_api::power::Operation::Wake),
                state: device_api::power::State::Recovering,
                at_ms: self.now,
                prepare_at_ms: None,
                failure: None,
                ready: false,
            };
        }
    }

    /// A wake's recovery ends once [`WAKE_MS`] passed and the companion
    /// started, and work is ready; [`RECOVER_MS`] without it fails the wake.
    pub fn recover(&mut self) {
        if self.status.state != device_api::power::State::Recovering {
            return;
        }
        if self.now >= self.status.at_ms + WAKE_MS && self.startup_ready {
            self.status.state = device_api::power::State::Completed;
            self.status.at_ms = self.now;
            self.status.ready = true;
        } else if self.now >= self.status.at_ms + RECOVER_MS {
            self.status.state = device_api::power::State::Failed;
            self.status.failure = Some(device_api::power::Failure::Recovery);
        }
    }

    /// A wake is restoring work.
    pub fn waking(&self) -> bool {
        self.status.state == device_api::power::State::Recovering
    }

    /// A wake that could not recover: the C606 restarts its main CPU.
    pub fn unrecovered_wake(&self) -> bool {
        self.status.state == device_api::power::State::Failed
            && self.status.operation == Some(device_api::power::Operation::Wake)
    }

    /// When an accepted shutdown has finished preparing and the device is off.
    pub fn off_due(&self) -> bool {
        self.status.state == device_api::power::State::Requested
            && self
                .status
                .prepare_at_ms
                .is_some_and(|at| self.now >= at + SHUTDOWN_PREPARE_MS)
    }
}
impl device_api::power::PowerControl for PowerSwitch {
    fn request_after(
        &mut self,
        operation: device_api::power::Operation,
        delay_ms: u32,
    ) -> Result<(), Error> {
        device_api::power::request_now_only(self, operation, delay_ms)
    }
    fn capabilities(&self) -> device_api::power::Capabilities {
        use device_api::power::Support;
        device_api::power::Capabilities {
            shutdown: if self.shutdown {
                Support::Supported
            } else {
                Support::Unsupported
            },
            ..device_api::power::Capabilities::UNSUPPORTED
        }
    }
    fn status(&self) -> device_api::power::Status {
        let mut status = self.status;
        if status.state == device_api::power::State::Idle && !self.startup_running {
            status.state = device_api::power::State::Initializing;
            status.ready = false;
        }
        status
    }
    fn request(&mut self, operation: device_api::power::Operation) -> Result<(), Error> {
        if operation != device_api::power::Operation::Shutdown || !self.shutdown {
            return Err(Error::Unsupported);
        }
        if !self.startup_ready || !self.status().ready {
            return Err(Error::Unavailable);
        }
        self.status = device_api::power::Status {
            sequence: self.status.sequence.wrapping_add(1),
            operation: Some(operation),
            state: device_api::power::State::Requested,
            at_ms: self.now,
            prepare_at_ms: Some(self.now),
            failure: None,
            ready: false,
        };
        Ok(())
    }
}
