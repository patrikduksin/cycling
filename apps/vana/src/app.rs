//! VANA application lifecycle and owned runtime state.
//! Recording advances independently of presentation and terminal requests.
use crate::screens::sensors::Menu;
use device_api::{
    ant::Ant, ble_transport::Ble, input::InputObservation, positioning::Positioning,
    sensors::Snapshot,
};
use vana_domain::sensors::{ble::Client, ble_profile::Profile};

mod calibration;
pub use course::{Crumb, MapFrame, MapWork, RideTrack, TRACK_CRUMBS, Timed};
pub use vana_domain::ride::course::stored::Finder as CourseFinder;
pub use vana_domain::ride::course::turns::{TURNS as COURSE_TURNS, Turn};
pub use vana_domain::ride::course::{Course, POINTS as COURSE_POINTS};
mod commands;
mod course;
mod cues;
mod done;
mod format;
mod input;
pub(crate) mod intent;
#[cfg(any(test, feature = "invariants"))]
mod invariants;
mod lookahead;
mod mark;
mod mode;
mod motion;
mod navigation;
mod option;
mod overrides;
pub use overrides::Overrides;
mod pace;
mod pass;
pub use lookahead::{TERRAIN_ARENA_BYTES, Terrain};
pub use pace::{STANDBY_DARK_PASS_MS, WAKING_ANT_TYPE};
pub use pass::{Handles, Point, pass};
mod power;
mod preferences;
pub use preferences::{
    Record as PreferencesRecord, Stored as StoredPreferences, decode as decode_preferences,
    encode as encode_preferences,
};
mod presentation;
mod profile_page;
mod readings;
mod recording;
mod ride_control;
mod rides_page;
mod routes_page;
mod seen;
mod segment_page;
mod segments;
pub use segments::{SegmentRoom, SegmentWork};
mod sheet;
mod storage;
mod sync;
pub use input::HOLD_GAP_MS;
pub use seen::Seen;
pub use storage::{Health, StorageHealth, Store};
pub use vana_domain::ride::current::Journals;
mod composition;
mod phone;
mod sensor_links;
#[cfg(test)]
mod tests;
mod timing;
mod training;
mod view;
pub use phone::{
    Closed as PhoneClosed, Mode as PhoneMode, Status as PhoneStatus, Work as PhoneWork,
};

#[cfg(any(test, feature = "invariants"))]
pub use intent::IDLE_RECORD as INTENT_IDLE_RECORD;
#[cfg(any(test, feature = "invariants"))]
pub use invariants::Broken;

pub use power::{
    AUTO_OFF_MS, AUTO_OFF_WARNING_MS, AutoOff, FAREWELL_MS, Idle, STANDBY_LIT_MS, auto_off,
};

/// Observations recorded with each ride sample, beyond the radios VANA drives.
pub struct Observations<'a, P, I> {
    pub position: &'a P,
    pub network_time: firmware_services::network_time::Snapshot,
    /// Battery level source.
    pub input: &'a I,
    /// Companion sensors, including barometric pressure.
    pub physical: Snapshot,
    /// The onboard sensors the device has fitted. Without a barometer,
    /// pressure is never read, so there is no grade.
    pub fitted: device_api::sensors::SensorSet,
}

pub struct Runtime {
    product: vana_domain::Product,
    navigation: navigation::Navigation,
    phone: phone::Phone,
    display: presentation::Display,
    startup: Option<device_api::sensors::Startup>,
    menu: Menu,
    discovery: sensor_links::Discovery,
    links: sensor_links::Links,
    /// The power meter zeroing in progress; live state, never stored.
    calibration: calibration::Phase,
    /// The power meter `calibration` answers for.
    calibrated: Option<device_api::ant::Identity>,
    readings: readings::Readings,
    sensors: Client,
    ride: vana_domain::ride::current::Ride,
    sync: sync::Sync,
    notices: ride_control::Notices,
    preferences: preferences::Preferences,
    format: format::Format,
    card_probe: Option<storage::StorageHealth>,
    power: power::Power,
    timing: timing::Timing,
    training: training::Training,
    cues: cues::Cues,
    marks: mark::Marks,
    /// The look-ahead's state lives in the block composition gives it.
    lookahead: Option<&'static mut lookahead::Terrain>,
    motion: motion::Motion,
    shown: presentation::Shown,
    /// What Ride done shows, from the finish until the next one.
    done: crate::screens::done::Done,
    alerts: vana_domain::ride::alerts::Alerts,
    track: Option<&'static mut course::RideTrack>,
    /// The segments kept and the live one; without their block none is.
    segments: Option<&'static mut segments::SegmentWork>,
    /// The screens the rider changed. Until the device attaches their memory
    /// there are none, and every screen shows its built-in.
    overrides: Option<&'static mut overrides::Overrides>,
    reported: seen::Reported,
    /// This pass's `tick` or `look_ahead` read or wrote storage.
    storage_worked: bool,
    micros_clock: Option<fn() -> u64>,
    latency_clock: Option<fn() -> u64>,
    composition: composition::Composition,
    device: &'static vana_draw::Device,
    clock_set: Option<firmware_services::network_time::Anchor>,
    /// The PROFILE field being edited, while one is.
    profile_editing: Option<crate::screens::profile::Field>,
    /// Where the rider is on the RIDES page, and what it shows this frame.
    rides_page: rides_page::RidesPage,
    rides_shown: crate::screens::rides::Shown,
    /// Where the rider is on the ROUTES page, and what it shows this frame.
    routes_page: routes_page::RoutesPage,
    routes_shown: crate::screens::routes::Shown,
    /// ROUTE COMPLETE, while a course just ended names it.
    route_note: Option<course::RouteNote>,
}

#[cfg(not(target_os = "none"))]
impl Runtime {
    pub fn state(&self, out: &mut firmware_services::why::Fields<'_>) {
        out.owner("runtime", self);
    }
}

#[cfg(not(target_os = "none"))]
impl firmware_services::why::State for Runtime {
    fn fields(&self, out: &mut firmware_services::why::Fields<'_>) {
        out.field("startup", &self.startup);
        out.field("card_probe", &self.card_probe);
        out.field("storage_worked", &self.storage_worked);
        out.owner("navigation", &self.navigation);
        out.owner("phone", &self.phone);
        out.owner("display", &self.display);
        out.owner("sensor_menu", &self.menu);
        out.owner("sensor_discovery", &self.discovery);
        out.owner("sensor_links", &self.links);
        out.owner("calibration", &self.calibration);
        out.field("calibrated", &self.calibrated);
        out.owner("readings", &self.readings);
        out.owner("ble", &self.sensors);
        out.owner("ride", &self.ride);
        out.owner("sync", &self.sync);
        out.owner("notices", &self.notices);
        out.owner("preferences", &self.preferences);
        out.owner("format", &self.format);
        out.owner("power", &self.power);
        out.owner("timing", &self.timing);
        out.owner("training", &self.training);
        out.owner("cues", &self.cues);
        out.owner("marks", &self.marks);
        if let Some(lookahead) = &self.lookahead {
            out.owner("lookahead", &**lookahead);
        }
        out.owner("motion", &self.motion);
        out.owner("shown", &self.shown);
        out.owner("alerts", &self.alerts);
        if let Some(track) = &self.track {
            out.owner("track", &**track);
        }
        if let Some(segments) = &self.segments {
            out.owner("segments", &**segments);
        }
        out.owner("reported", &self.reported);
        out.owner("composition", &self.composition);
        out.field("profile_editing", &self.profile_editing);
    }
}

impl Runtime {
    /// A runtime for `device`, ready for its first pass.
    pub fn new(
        profile: Profile,
        product: vana_domain::Product,
        device: &'static vana_draw::Device,
    ) -> Self {
        let mut runtime = Self::unsolved(product, device);
        runtime.start(profile);
        runtime
    }

    /// The runtime before [`Runtime::start`].
    pub const fn unsolved(
        product: vana_domain::Product,
        device: &'static vana_draw::Device,
    ) -> Self {
        Self {
            product,
            navigation: navigation::Navigation::new(),
            phone: phone::Phone::new(),
            display: presentation::Display::Active { next_frame_ms: 0 },
            startup: None,
            menu: Menu::new(),
            discovery: sensor_links::Discovery::new(),
            links: sensor_links::Links::new(),
            calibration: calibration::Phase::Idle,
            calibrated: None,
            readings: readings::Readings::new(),
            sensors: Client::new(Profile::Unset),
            ride: vana_domain::ride::current::Ride::new(),
            sync: sync::Sync::new(),
            notices: ride_control::Notices::new(),
            preferences: preferences::Preferences::new(),
            format: format::Format::Unread,
            card_probe: None,
            power: power::Power::new(),
            timing: timing::Timing::new(),
            training: training::Training::new(),
            cues: cues::Cues::new(),
            marks: mark::Marks::new(),
            lookahead: None,
            motion: motion::Motion::new(true),
            shown: presentation::Shown::new(),
            done: crate::screens::done::Done::DEFAULT,
            alerts: vana_domain::ride::alerts::Alerts::new(),
            track: None,
            segments: None,
            overrides: None,
            reported: seen::Reported::new(),
            storage_worked: false,
            micros_clock: None,
            latency_clock: None,
            composition: composition::Composition::UNSOLVED,
            device,
            clock_set: None,
            profile_editing: None,
            rides_page: rides_page::RidesPage::NEW,
            rides_shown: crate::screens::rides::Shown::EMPTY,
            routes_page: routes_page::RoutesPage::NEW,
            routes_shown: crate::screens::routes::Shown::EMPTY,
            route_note: None,
        }
    }

    /// What [`Runtime::unsolved`] leaves to run time: the saved sensor's
    /// BLE profile, and the main page laid out for the device. A board that
    /// copies `unsolved` calls it once, before the first pass.
    pub fn start(&mut self, profile: Profile) {
        self.sensors = Client::new(profile);
        self.composition.solve(self.device);
    }

    /// UTC in ms is `unix_ms` at `now`, as a host or the phone says;
    /// composition offers it to the device clock before the next pass.
    /// False, and nothing set, outside `network_time::PLAUSIBLE_MS`.
    pub fn set_clock(&mut self, unix_ms: u64, now: u64) -> bool {
        use firmware_services::network_time::{Anchor, PLAUSIBLE_MS, Source};
        let settable = PLAUSIBLE_MS.contains(&unix_ms);
        if settable {
            self.clock_set = Some(Anchor::new(Source::Set, unix_ms, now));
        }
        settable
    }

    pub fn take_clock_set(&mut self) -> Option<firmware_services::network_time::Anchor> {
        self.clock_set.take()
    }

    /// The rider's alert choices, from the preferences record; the defaults
    /// if the stored bytes do not decode.
    pub fn alert_settings(&self) -> vana_domain::ride::alerts::Settings {
        vana_domain::ride::alerts::Settings::decode(&self.preferences.options.alerts)
            .unwrap_or_default()
    }

    /// Use these alert choices and save them once edits settle. Invalid
    /// settings are refused and the current ones kept.
    pub fn set_alert_settings(
        &mut self,
        settings: vana_domain::ride::alerts::Settings,
        now: u64,
    ) -> bool {
        let valid = settings.valid();
        if valid {
            let mut options = self.preferences.options;
            options.alerts = settings.encode();
            self.set_options(options, now);
        }
        valid
    }

    /// Take the light look or the dark one from the next pass, as the THEME
    /// option does, and save it once edits settle.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_light(&mut self, light: bool, now: u64) {
        let mut options = self.preferences.options;
        options.theme = if light {
            preferences::Theme::Day
        } else {
            preferences::Theme::Night
        };
        self.set_options(options, now);
        self.display.redraw();
    }

    /// Supply the monotonic clock that times synchronous work within a pass:
    /// journal writes and erases (`RIDE STATUS write_ms`), and frames, storage
    /// and recording milestones (`RIDE TIMING`, `sdk.timing` logs). Nothing a
    /// rider sees or the journal holds reads it, so a replay need not.
    pub fn set_latency_clock(&mut self, clock: fn() -> u64) {
        self.latency_clock = Some(clock);
    }

    /// Supply a monotonic microsecond clock that times the map's fills and
    /// road extractions (`take_map_work`).
    pub fn set_micros_clock(&mut self, clock: fn() -> u64) {
        self.micros_clock = Some(clock);
    }

    /// The map's work since the last take; none without a track.
    pub fn take_map_work(&mut self) -> Option<MapWork> {
        Some(core::mem::take(&mut self.track.as_deref_mut()?.work))
    }

    /// The map's work since the track was attached.
    pub fn map_work_since_attached(&self) -> Option<MapWork> {
        Some(self.track.as_deref()?.since_attached)
    }

    /// Scan both ride journals ahead of the first `tick`, while the device
    /// is still starting, so Home opens with storage ready. Does nothing once
    /// the scans are done or while FORMAT owns storage; formatting, recovery
    /// and recording wait for `tick`.
    pub fn prepare(
        &mut self,
        store: &mut impl vana_domain::ride::storage::RideStorage,
        bulk: &mut impl device_api::bulk::ReadWrite,
        now: u64,
    ) {
        use vana_domain::ride::log::Status;
        if self.format.stops_own_storage() {
            return;
        }
        if self.ride.internal().status() == Status::Scanning
            || self.ride.bulk().status() == Status::Scanning
        {
            // Wrapped as `tick` wraps them, so `record` is built once.
            self.record(
                &mut pace::Touched::new(store),
                &mut pace::Touched::new(bulk),
                now,
                vana_domain::ride::log::Sample::default(),
            );
        }
    }

    fn note_milestones(
        &mut self,
        now: u64,
        ant: &impl Ant,
        sample: &vana_domain::ride::log::Sample,
    ) {
        use device_api::sensors::Startup;
        if matches!(
            self.startup,
            Some(Startup::Ready | Startup::AlreadyRunning | Startup::RunningDegraded)
        ) {
            self.timing.companion(now);
        }
        if sample.location_e7.is_some() {
            self.timing.gnss_fix(now);
        }
        for channel in ant.channels(now).into_iter().flatten() {
            if channel.link == device_api::ant::LinkState::Connected
                && !channel.stale
                && let Some(peer) = channel.selected
            {
                self.timing.sensor(peer.device_type, now);
            }
        }
        let ble = self.sensors.snapshot(now);
        if ble.heart_bpm.is_some() {
            self.timing.sensor(timing::BLE_HEART, now);
        }
        if ble.cadence_tenths.is_some() {
            self.timing.sensor(timing::BLE_CADENCE, now);
        }
    }

    /// The page VANA shows, for composition and scenario checks.
    pub fn page(&self) -> crate::screens::workout::Page {
        self.navigation.page()
    }

    /// Advance sensor links, take new sensor data and service both ride
    /// recorders: the internal journal in `store` and the log on `bulk`.
    pub fn tick(
        &mut self,
        store: &mut impl vana_domain::ride::storage::RideStorage,
        bulk: &mut impl device_api::bulk::ReadWrite,
        now: u64,
        ant: &mut impl Ant,
        ble: &mut impl Ble,
        observations: Observations<'_, impl Positioning, impl InputObservation>,
    ) {
        let (store, bulk) = (
            &mut pace::Touched::new(store),
            &mut pace::Touched::new(bulk),
        );
        self.service_sensor_links(ant, now);
        self.tick_phone_page();
        self.receive_ant(ant, now);
        self.service_calibration(ant, now);
        self.receive_ble(ble);
        let sample = self.sample(now, ant, &observations);
        self.auto_control(now);
        let power_status = observations
            .input
            .snapshot(now)
            .map_or(device_api::observation::Observation::Unavailable, |s| {
                s.power
            });
        let ble = self.sensors.snapshot(now);
        let live_sensors = ble.heart_bpm.is_some()
            || ble.cadence_tenths.is_some()
            || matches!(
                self.readings.radar.snapshot(now).status,
                vana_domain::sensors::radar::Status::Ready
                    | vana_domain::sensors::radar::Status::ReservedThreat
            )
            || ant.channels(now).into_iter().flatten().any(|channel| {
                channel.link == device_api::ant::LinkState::Connected && !channel.stale
            });
        self.power.observe(now, &sample, live_sensors, power_status);
        let charging = match power_status {
            device_api::observation::Observation::Fresh { value, .. }
            | device_api::observation::Observation::Stale { value, .. } => Some(value == 0),
            device_api::observation::Observation::Unavailable => None,
        };
        // A stale report is no news about the discharge: skipping it lets the
        // estimate lapse after `STALE_MS` without forgetting what it learned.
        let battery_fresh = observations.input.snapshot(now).is_some_and(|s| {
            matches!(
                s.battery,
                device_api::observation::Observation::Fresh { .. }
            )
        });
        if battery_fresh || charging == Some(true) {
            self.readings
                .battery_life
                .observe(now, sample.battery_percent, charging);
        }
        if let Some(news) = self
            .readings
            .battery
            .observe(sample.battery_percent, charging)
        {
            self.readings.battery_news_ms = Some(now);
            self.navigation
                .show(news.toast(), presentation::BATTERY_TOAST_MS, now);
            if news.warning() {
                self.cue(cues::Cue::LowBattery, now);
            }
            self.display.redraw();
        }
        self.note_milestones(now, ant, &sample);
        if self.format.stops_own_storage() {
            return;
        }
        self.record(store, bulk, now, sample);
        self.service_workouts(bulk, now);
        self.service_course(bulk, now);
        self.service_segments(bulk, now);
        self.service_routes(bulk, now);
        self.observe_track(store, bulk, now);
        self.observe_segments(now);
        self.storage_worked = store.touched || bulk.touched;
    }
}
