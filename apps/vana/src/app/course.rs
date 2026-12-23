//! The loaded course is the library's active one (`kept::library`). An
//! upload empties it while it streams in, so one that fails, is cut off or
//! is not made active reads the active course back.
use super::Runtime;
use super::cues::Cue;
pub use crate::screens::ride::MapFrame;
use crate::screens::ride::map::Ground;
use crate::screens::ride::{Fetched, FilledMap, MapCache, MapZoom, Track};
use device_api::bulk::ReadWrite;
use vana_domain::kept;
use vana_domain::kept::library::{Entry, Kept, Library, New, Refusal, Seen};
use vana_domain::ride::breadcrumb::rebuild::Rebuild;
use vana_domain::ride::breadcrumb::{Breadcrumb, Fix};
use vana_domain::ride::course::follow::{Follower, Input};
use vana_domain::ride::course::nav::{Event, Navigation, Sign};
use vana_domain::ride::course::route_leg::{self, RouteLeg};
use vana_domain::ride::course::start::{self, ToStart};
use vana_domain::ride::course::stored::{self, Finder, Finding};
use vana_domain::ride::course::turns::Turn;
use vana_domain::ride::course::{self, Course};
use vana_domain::ride::current::{Outing, Ride};
use vana_domain::ride::geo::Frame;
use vana_domain::ride::journal::Read;
use vana_domain::ride::log::{Slot, Status, decode};
use vana_domain::ride::medium::Medium;
use vana_draw::chrome::{Toast, Tone};

/// The ride's frame, then its last fix: where, when taken and the heading.
pub(super) type LastFix = (Frame, (f32, f32), u64, Option<u16>);

pub use vana_domain::ride::breadcrumb::Crumb;

/// Points the breadcrumb keeps: 48 KiB, thinned to fit a ride of any length.
pub const TRACK_CRUMBS: usize = 4096;
const NUDGE_MS: u64 = 2 * super::presentation::TOAST_MS;
/// Slots the rebuild reads per tick, as the history replay does.
const REBUILD_INTERNAL: usize = 32;
const REBUILD_BULK: usize = 8;

/// A ride a restart cut short, whose track the next ride picks up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resume {
    None,
    /// A restart closed ride `ride_id` on `medium` as recovered; the next
    /// ride there reads its track back.
    Waiting {
        medium: Medium,
        ride_id: u32,
    },
    /// The ride under way is reading the track back from `medium`.
    Reading {
        medium: Medium,
        rebuild: Rebuild,
    },
}

impl Resume {
    /// What the next ride on `ride`'s medium picks up, while none is open.
    fn waiting(ride: &Ride) -> Self {
        let medium = ride.medium();
        let recorder = ride.recorder(medium);
        if recorder.status() != Status::Recovered || recorder.recovering() {
            return Self::None;
        }
        let last = usize::from(recorder.summary_count()).saturating_sub(1);
        match recorder.summary(last) {
            Some(summary) if summary.recovered => Self::Waiting {
                medium,
                ride_id: summary.ride_id,
            },
            _ => Self::None,
        }
    }
}

/// Runs of one piece of the map's work and their time, in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timed {
    pub runs: u32,
    pub busy_us: u32,
    pub max_us: u32,
}

impl Timed {
    fn add(&mut self, us: u64) {
        let us = u32::try_from(us).unwrap_or(u32::MAX);
        self.runs = self.runs.saturating_add(1);
        self.busy_us = self.busy_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
    }
}

/// The map's fills (projecting the course and the roads) and road
/// extractions, timed by the composition's microsecond clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapWork {
    pub fill: Timed,
    pub extract: Timed,
    /// Extracted tiles whose minor roads did not all fit.
    pub cuts: u32,
}

/// The breadcrumb, the course it follows and the open ride they belong to.
pub struct RideTrack {
    breadcrumb: Breadcrumb<'static>,
    follower: Follower<'static>,
    route_leg: RouteLeg,
    outing: Option<Outing>,
    map: MapCache<'static>,
    zoom: MapZoom,
    /// The loaded course and whether it matches the stored one.
    pub(super) course: &'static mut Course,
    /// Finds the turns of a course while it uploads.
    finder: &'static mut Finder,
    pub(super) kept: Kept,
    resume: Resume,
    pub(super) work: MapWork,
    pub(super) since_attached: MapWork,
    /// The ride's active time when following the course began this ride.
    followed_from_ms: Option<u64>,
}

#[cfg(not(target_os = "none"))]
impl firmware_services::why::State for RideTrack {
    fn fields(&self, out: &mut firmware_services::why::Fields<'_>) {
        out.field("outing", &self.outing);
        out.field("zoom", &self.zoom);
        out.field("resume", &self.resume);
        out.field("work", &self.work);
        out.field("since_attached", &self.since_attached);
        out.owner("breadcrumb", &self.breadcrumb);
        out.owner("follow", &self.follower);
        out.owner("route_leg", &self.route_leg);
        out.owner("course", &*self.course);
        out.owner("course_kept", &self.kept);
    }
}

impl RideTrack {
    /// The breadcrumb in `crumbs`, the course and room for it in the
    /// ride's frame in `line`; all may be zeroed memory.
    pub fn new(
        crumbs: &'static mut [Crumb],
        line: &'static mut [Crumb],
        turns: &'static mut [Turn],
        map: &'static mut MapFrame,
        course: &'static mut Course,
        finder: &'static mut Finder,
    ) -> Self {
        Self {
            breadcrumb: Breadcrumb::new(crumbs),
            follower: Follower::new(line, turns),
            route_leg: RouteLeg::default(),
            outing: None,
            map: MapCache::new(map),
            zoom: MapZoom::default(),
            course,
            finder,
            kept: Kept::default(),
            resume: Resume::None,
            work: MapWork::default(),
            since_attached: MapWork::default(),
            followed_from_ms: None,
        }
    }

    pub(super) fn fetch_roads(
        &mut self,
        engine: &mut terrain::Lookahead,
        clock: Option<fn() -> u64>,
    ) {
        let Some(frame) = self.breadcrumb.frame() else {
            return;
        };
        let started = clock.map(|clock| clock());
        let fetched = self.map.fetch_roads(engine, frame);
        if fetched != Fetched::Nothing {
            self.timed(started, clock, |work| &mut work.extract);
        }
        if fetched == Fetched::Cut {
            for work in [&mut self.work, &mut self.since_attached] {
                work.cuts = work.cuts.saturating_add(1);
            }
        }
    }

    /// The ride's frame and its last fix, for live segments.
    pub(super) fn last_fix(&self) -> Option<LastFix> {
        let frame = self.breadcrumb.frame()?;
        let at = self.breadcrumb.position()?;
        let taken = self.breadcrumb.position_taken_ms()?;
        Some((frame, at, taken, self.breadcrumb.heading()))
    }

    fn timed(
        &mut self,
        started: Option<u64>,
        clock: Option<fn() -> u64>,
        which: fn(&mut MapWork) -> &mut Timed,
    ) {
        if let (Some(started), Some(clock)) = (started, clock) {
            let us = clock().saturating_sub(started);
            which(&mut self.work).add(us);
            which(&mut self.since_attached).add(us);
        }
    }
}

impl Runtime {
    /// Read the stored course when it is unread, unless an upload is
    /// replacing it.
    pub(super) fn service_course(&mut self, media: &mut impl ReadWrite, now: u64) {
        let seen = Seen {
            ready: self.ride.bulk().status().usable(),
            uploading: self.phone_uploading(),
        };
        let Some(track) = self.track.as_deref_mut() else {
            return;
        };
        if !track
            .kept
            .service(seen, media, &mut *track.course, now)
            .read
        {
            return;
        }
        course_changed(track, media);
        self.display.redraw();
    }

    /// The loaded course, while one is.
    pub fn course(&self) -> Option<&Course> {
        self.track
            .as_deref()
            .map(|track| &*track.course)
            .filter(|course| !course.is_empty())
    }

    /// The courses kept and which one is active, as last read or changed;
    /// none without room for a course in memory.
    pub fn courses(&self) -> Option<&Library> {
        self.track.as_deref().map(|track| track.kept.library())
    }

    /// Make the kept course `id`, or none, the loaded course, which a ride
    /// follows from then on.
    pub fn select_course(
        &mut self,
        media: &mut impl ReadWrite,
        id: Option<u32>,
        now: u64,
    ) -> Result<(), Refusal> {
        let Some(track) = self.track.as_deref_mut() else {
            return Err(Refusal::Store(kept::StoreError::Unavailable));
        };
        let result = track.kept.select(media, track.course, id, now);
        course_changed(track, media);
        self.display.redraw();
        result
    }

    /// Without a track the map says NO TRACK and no course loads.
    pub fn attach_track(&mut self, track: &'static mut RideTrack) {
        self.track = Some(track);
    }

    pub(super) fn observe_track(
        &mut self,
        store: &mut impl vana_domain::ride::storage::RideStorage,
        bulk: &mut impl device_api::bulk::ReadWrite,
        now: u64,
    ) {
        self.follow_course(store, bulk, now);
        if let Some(state) = self.track.as_deref_mut() {
            step_route_leg(state, self.readings.live.speed_mm_s, now);
        }
    }

    fn follow_course(
        &mut self,
        store: &mut impl vana_domain::ride::storage::RideStorage,
        bulk: &mut impl device_api::bulk::ReadWrite,
        now: u64,
    ) {
        let Some(state) = self.track.as_deref_mut() else {
            return;
        };
        let outing = self.ride.outing();
        let riding = outing.is_some();
        if riding && outing != state.outing {
            state.breadcrumb.reset();
            state.follower.handle(Input::NewRide);
            state.followed_from_ms = None;
            state.zoom = MapZoom::default();
            state.resume = match state.resume {
                Resume::Waiting { medium, ride_id } if medium == self.ride.shown() => {
                    let upper = self.ride.recorder(medium).next_slot();
                    Resume::Reading {
                        medium,
                        rebuild: Rebuild::new(ride_id, upper),
                    }
                }
                _ => Resume::None,
            };
        }
        state.outing = outing;
        if !riding {
            state.resume = Resume::waiting(&self.ride);
            return;
        }
        if let Resume::Reading {
            medium,
            mut rebuild,
        } = state.resume
        {
            let live = &self.readings.live;
            let fix = live.location_e7.map(|_| live.utc_ms);
            let done = if medium != self.ride.shown() {
                // A ride that moved to another medium has its fixes there.
                rebuild.settle(&mut state.breadcrumb, fix.flatten());
                true
            } else {
                let upper = self.ride.recorder(medium).next_slot();
                let budget = match medium {
                    Medium::Internal => REBUILD_INTERNAL,
                    Medium::Bulk => REBUILD_BULK,
                };
                let (ride, mut slot) = (&mut self.ride, Slot::default());
                let read = rebuild.step(&mut state.breadcrumb, upper, budget, |index| {
                    match ride.read_slot(medium, store, bulk, index, &mut slot) {
                        Read::Slot => decode(&slot),
                        Read::Invalid | Read::Failed => None,
                    }
                });
                read || match fix {
                    Some(utc_ms) if rebuild.caught_up(upper) => {
                        rebuild.settle(&mut state.breadcrumb, utc_ms);
                        true
                    }
                    _ => false,
                }
            };
            place_course(state, bulk);
            if !done {
                state.resume = Resume::Reading { medium, rebuild };
                return;
            }
            state.breadcrumb.end_replay();
            state.resume = Resume::None;
        }
        let fix = state.breadcrumb.observe(self.readings.reported, now);
        let speed = self.readings.live.speed_mm_s;
        let paused = self.ride.active().status() == Status::Paused;
        if let (Some(Fix { moved: true, .. }), Some(speed), false) = (fix, speed, paused) {
            state.zoom.observe_riding_at(speed);
        }
        let event = state.follower.handle(Input::Observe {
            now,
            fix,
            speed_mm_s: speed,
            paused,
        });
        place_course(state, bulk);
        if state.breadcrumb.take_pass() {
            let playing = self.training.player.is_some();
            if let Some(lap) =
                self.ride
                    .passed_start(self.preferences.options.auto_lap, playing, now)
            {
                self.notices.lap_closed(lap, now);
            }
            self.display.redraw();
        }
        let Some(event) = event else {
            return;
        };
        let active_ms = self.ride.active_ms(now);
        match event {
            Event::Following => state.followed_from_ms = Some(active_ms),
            Event::Arrived => {
                let secs = state
                    .followed_from_ms
                    .map_or(0, |from| active_ms.saturating_sub(from) / 1000);
                let course_m = state.course.length_m();
                let distance_m = self
                    .courses()
                    .and_then(Library::active)
                    .map(|entry| entry.distance_m)
                    .filter(|&m| m > 0)
                    .or(Some(course_m).filter(|&m| m > 0));
                self.route_note = Some(RouteNote {
                    at: now,
                    distance_m,
                    secs: u32::try_from(secs).unwrap_or(u32::MAX),
                });
            }
            _ => {}
        }
        if event == Event::Following {
            let toast = Toast::new("FOLLOWING COURSE", Tone::Good);
            self.navigation.show(toast, NUDGE_MS, now);
        }
        let cue = match event {
            Event::Following | Event::OnCourse => Cue::OnCourse,
            Event::TurnSoon => Cue::TurnSoon,
            Event::TurnNow => Cue::TurnNow,
            Event::OffCourse | Event::StillOff => Cue::OffCourse,
            Event::Arrived => Cue::Arrived,
        };
        self.cue(cue, now);
        self.display.redraw();
    }

    pub(super) fn following(&self) -> bool {
        self.track
            .as_deref()
            .is_some_and(|state| state.follower.following())
    }

    pub(super) fn stop_following_from_map(&mut self, now: u64) {
        if let Some(state) = self.track.as_deref_mut()
            && state.follower.following()
        {
            state.follower.handle(Input::LetGo);
            self.navigation.toast("COURSE OFF", Tone::Info, now);
            self.display.redraw();
        }
    }
}

/// Follow the course as it is now, or nothing once it is cleared. Once
/// it is placed, its turns are those stored beside it on `media`, or
/// found by the scan when none of its own are there.
pub(super) fn course_changed(track: &mut RideTrack, media: &mut impl ReadWrite) {
    let course = &*track.course;
    let files = track.kept.active_files();
    let mut read = |turns: &mut [Turn]| {
        let files = files?;
        match kept::course::load_turns(media, files, course::key(course), turns) {
            Ok(Some(stored)) => {
                log::info!(
                    target: "sdk.course",
                    "turns_stored count={} full={}",
                    stored.count,
                    stored.full
                );
                Some((stored.count, stored.full))
            }
            Ok(None) => {
                log::info!(target: "sdk.course", "turns_scanned");
                None
            }
            Err(error) => {
                log::warn!(target: "sdk.course", "turns_not_read error={error:?}");
                None
            }
        }
    };
    track.follower.handle(Input::Course {
        points: course.points(),
        frame: track.breadcrumb.frame(),
        read: &mut read,
    });
}

fn place_course(track: &mut RideTrack, media: &mut impl ReadWrite) {
    if track.follower.unplaced() && track.breadcrumb.frame().is_some() {
        course_changed(track, media);
    }
}

/// Add the course uploaded into memory to the library, with the turns
/// `found` as it uploaded (none to trust stores none). Made active, it is
/// the loaded course; otherwise the active course is read back.
pub(super) fn keep_upload(
    track: &mut RideTrack,
    media: &mut impl ReadWrite,
    found: Option<stored::Found>,
    new: New,
    now: u64,
) -> Result<Entry, Refusal> {
    let turns = found.map(|found| {
        log::info!(
            target: "phone",
            "VANA_PHONE course_turns count={} full={} reach={}",
            found.count,
            found.full,
            found.reach
        );
        (&track.follower.upload_room()[..found.count], found.full)
    });
    let entry = track.kept.add(media, track.course, turns, new, now)?;
    course_changed(track, media);
    Ok(entry)
}

/// Remove the kept course `id`; removing the active one leaves no course
/// loaded.
pub(super) fn remove_kept(
    track: &mut RideTrack,
    media: &mut impl ReadWrite,
    id: u32,
) -> Result<Entry, Refusal> {
    let loaded = !track.course.is_empty();
    let entry = track.kept.remove(media, track.course, id)?;
    if loaded && track.course.is_empty() {
        course_changed(track, media);
    }
    Ok(entry)
}

/// The course to build from an upload, and what finds its turns into
/// the turn list meanwhile.
pub(super) fn upload(track: &mut RideTrack) -> (&mut Course, Finding<'_>) {
    let finding = Finding {
        finder: track.finder,
        turns: track.follower.upload_room(),
    };
    (track.course, finding)
}

pub(super) fn crumbs<'a>(track: &'a Option<&'static mut RideTrack>) -> &'a [Crumb] {
    track
        .as_deref()
        .map_or(&[], |state| state.breadcrumb.crumbs())
}

pub(super) fn refresh_map(
    track: &mut Option<&'static mut RideTrack>,
    now: u64,
    speed_mm_s: Option<u32>,
    radar: bool,
    ground: Ground,
    light: bool,
    clock: Option<fn() -> u64>,
) {
    let to_start = to_start_of(track);
    let Some(state) = track.as_deref_mut() else {
        return;
    };
    let drawn = Track {
        crumbs: state.breadcrumb.crumbs(),
        here: state.breadcrumb.position(),
        here_taken_ms: state.breadcrumb.position_taken_ms(),
        heading: state.breadcrumb.heading(),
        speed_mm_s,
        course: state.follower.course(),
        placement: state.follower.placement(),
        ahead: state.follower.ahead(),
        joinable: state.follower.joinable(),
        leg: state.route_leg.end(),
        guidance: state.follower.shown(now).guidance,
        left_m: state.follower.to_end_m(),
        to_start: to_start.is_some(),
        reach: state.zoom.reach(),
        radar,
        light,
    };
    let started = clock.map(|clock| clock());
    if state.map.update(&drawn, ground) {
        state.timed(started, clock, |work| &mut work.fill);
    }
}

fn step_route_leg(state: &mut RideTrack, speed_mm_s: Option<u32>, now: u64) {
    let course = state.follower.course();
    let junction = state.follower.shown(now).guidance.and_then(|g| g.junction);
    let split = route_leg::split(course, state.follower.ahead(), junction);
    state.route_leg.observe(&route_leg::Input {
        course,
        placement: state.follower.placement(),
        here: state.breadcrumb.position(),
        here_taken_ms: state.breadcrumb.position_taken_ms(),
        heading: state.breadcrumb.heading(),
        speed_mm_s,
        split: split.map(|(end, _)| end),
    });
}

pub(super) fn still_due(track: &Option<&'static mut RideTrack>, cue: Navigation, now: u64) -> bool {
    track
        .as_deref()
        .is_some_and(|state| state.follower.still_due(cue, now))
}

pub(super) fn sign_of(track: &Option<&'static mut RideTrack>, now: u64) -> Sign {
    track
        .as_deref()
        .map_or(Sign::None, |state| state.follower.shown(now).sign)
}

/// The way to the course's start while it may still be joined and is not
/// followed, from the rider's last fix, once that is over `start::NEAR_M`
/// from it.
pub(super) fn to_start_of(track: &Option<&'static mut RideTrack>) -> Option<ToStart> {
    let state = track.as_deref()?;
    if !state.follower.joinable() || state.follower.following() {
        return None;
    }
    let first = state.follower.course().last()?;
    let here = state.breadcrumb.position()?;
    start::to_start(here, state.breadcrumb.heading(), (first.east, first.north))
}

/// A course ended: when, its length if known and the ride time from
/// following it to its end, which ROUTE COMPLETE names for
/// `COMPLETE_NOTE_MS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteNote {
    pub at: u64,
    pub distance_m: Option<u32>,
    pub secs: u32,
}

/// How long ROUTE COMPLETE shows, with the course's length and time under it.
pub(super) const COMPLETE_NOTE_MS: u64 = 5_000;

/// The line under ROUTE COMPLETE at `now`, `5.3 KM · 12:04`, or the time
/// alone for a course of unknown length; nothing once the note is over.
pub(super) fn complete_note(note: &RouteNote, now: u64) -> Option<heapless::String<20>> {
    use core::fmt::Write;
    let since = now.checked_sub(note.at)?;
    if since >= COMPLETE_NOTE_MS {
        return None;
    }
    let mut text = heapless::String::new();
    if let Some(distance_m) = note.distance_m {
        let tenths = distance_m.saturating_add(50) / 100;
        let _ = write!(text, "{}.{} KM · ", tenths / 10, tenths % 10);
    }
    let (h, m, s) = (note.secs / 3600, note.secs / 60 % 60, note.secs % 60);
    let _ = match h {
        0 => write!(text, "{m}:{s:02}"),
        h => write!(text, "{h}:{m:02}:{s:02}"),
    };
    Some(text)
}

pub(super) fn course_placed(track: &Option<&'static mut RideTrack>) -> bool {
    track
        .as_deref()
        .is_some_and(|state| !state.follower.course().is_empty())
}

pub(super) fn map_of<'a>(track: &'a Option<&'static mut RideTrack>) -> Option<FilledMap<'a>> {
    track.as_deref()?.map.filled()
}

#[cfg(test)]
impl RideTrack {
    /// Load a straight course north and ride onto it until following.
    pub(super) fn follow_a_course(&mut self) {
        let points = [
            course::Point::new(0, 0).unwrap(),
            course::Point::new(10_000, 0).unwrap(),
        ];
        self.follower.handle(Input::Course {
            points: &points,
            frame: Some(vana_domain::ride::geo::Frame::at((0, 0))),
            read: &mut |_| None,
        });
        for i in 0..9u64 {
            self.follower.handle(Input::Observe {
                now: i * 1_000,
                fix: Some(Fix {
                    at: (0.0, i as f32 * 3.0),
                    heading: Some(0),
                    moved: true,
                    taken_loop_ms: i * 1_000,
                }),
                speed_mm_s: Some(3_000),
                paused: false,
            });
        }
        assert!(self.follower.following());
    }
}
