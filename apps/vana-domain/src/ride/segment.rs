//! Live segments: up to [`SEGMENTS`] starred Strava segments the phone sends
//! (`kept::segments`), offered as the rider nears one's start, timed from
//! its start line to its end and compared with the rider's PR.
//!
//! The engine takes one fix at a time while a ride records, with the kept
//! segments' summaries and, during an attempt, its path placed in the
//! ride's frame ([`Placed`], loaded from the card when the rider accepts).
//! It reads no clock and does no IO: times are the fixes' own.
//!
//! - **Offer.** Outside an attempt a segment is offered while the rider is
//!   moving, within [`OFFER_M`] of its start and nearer than at the fix
//!   before, heading within 45 degrees of its first bearing. Of several,
//!   the longest. One offer at a time; a segment discarded, or ignored, is
//!   not offered again this ride.
//! - **Start line.** The line across the first bearing through the start.
//!   The fix pair that crosses it within [`LINE_M`] of the start gives the
//!   crossing, its time interpolated between the two fixes. An offer the
//!   rider ignores is dropped as discarded once they are [`IGNORED_PAST_M`]
//!   past the line, or, before crossing it, once they are [`LEAVING_M`]
//!   farther from the start than they came.
//! - **Accept.** Accepted after the crossing, the attempt is backdated to
//!   it; before it, it is armed and starts at the crossing.
//! - **Attempt.** Each fix is matched to the path only within a window of
//!   distance along it around the last match (back [`BACK_M`], ahead
//!   [`AHEAD_M`] plus what the time since allows), and a match farther on
//!   than the rider rode costs, so the far leg of a hairpin or an
//!   out-and-back never stands in for where the rider is. Distance covered
//!   counts only on-path progress up to what the rider rode. Off the path by
//!   more than [`OFF_PATH_M`] on fixes [`OFF_PATH_MS`] apart, with none
//!   nearer between, abandons it.
//! - **Time.** Elapsed time, as Strava's segment efforts: a pause, auto or
//!   by hand, counts. The estimated delta to the PR is `elapsed - pr *
//!   fraction done`.
//! - **End.** Within [`END_M`] of the end with at least [`COVERED`] of the
//!   length covered, at the fix pair that crosses the line across the last
//!   bearing (interpolated), or the first fix that leaves the end again
//!   without crossing it (that fix's time before). The finish keeps the
//!   ride's tallies at the start and the end, for the averages over it.
use crate::ride::course::follow::project;
use crate::ride::course::{NAME, Point, named};
use crate::ride::geo::{Frame, TURN, distance, rotation};
use core::borrow::Borrow;

pub mod path;
pub use path::{NO_ELEVATION, PATH, PathPoint, Upload};

/// Segments the store keeps.
pub const SEGMENTS: usize = 100;
/// A segment's PR when it is unknown.
pub const NO_PR: u32 = u32::MAX;
pub const OFFER_M: f32 = 150.0;
/// The heading may be this far off the first bearing, in `TURN`ths.
pub const HEADING_OFF: u16 = TURN / 8;
pub const LINE_M: f32 = 25.0;
pub const IGNORED_PAST_M: f32 = 50.0;
pub const LEAVING_M: f32 = 30.0;
pub const BACK_M: f32 = 30.0;
pub const AHEAD_M: f32 = 100.0;
/// What the window ahead grows by each second since the last fix.
const AHEAD_PER_S: f32 = 25.0;
/// Each metre a match lies farther on than the rider rode, beyond this
/// slack, weighs as half a metre off the path.
const SLACK_M: f32 = 10.0;
const JUMP_WEIGHT: f32 = 0.5;
pub const OFF_PATH_M: f32 = 50.0;
pub const OFF_PATH_MS: u64 = 10_000;
pub const END_M: f32 = 25.0;
pub const COVERED: f32 = 0.9;
/// The finish line lies across the path from this far before the end.
const END_BEARING_M: f32 = 20.0;
/// A fix must come this much nearer to count as getting closer.
const CLOSER_M: f32 = 0.5;
/// The grade is the rise over this far either side.
const GRADE_M: f32 = 50.0;

/// What VANA keeps of one segment and reads at boot: its index entry.
/// All zero bytes are a valid summary.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// The Strava id, never 0.
    pub id: u64,
    pub distance_m: u32,
    /// The PR in milliseconds, [`NO_PR`] when unknown.
    pub pr_ms: u32,
    /// CRC32 of the GPX file as the phone sent it.
    pub crc: u32,
    pub start: Point,
    pub end: Point,
    /// From the start along the path, in `TURN`ths clockwise from north.
    pub bearing: u16,
    name_len: u8,
    name: [u8; NAME],
}

impl Summary {
    /// What zero bytes hold.
    pub const BLANK: Self = Self {
        id: 0,
        distance_m: 0,
        pr_ms: 0,
        crc: 0,
        start: Point {
            lat_e7: 0,
            lon_e7: 0,
        },
        end: Point {
            lat_e7: 0,
            lon_e7: 0,
        },
        bearing: 0,
        name_len: 0,
        name: [0; NAME],
    };

    /// The name: capitals, digits, space and `-._'`.
    pub fn name(&self) -> &str {
        let len = usize::from(self.name_len).min(NAME);
        core::str::from_utf8(&self.name[..len]).unwrap_or("")
    }

    /// Take `text` as a course name would.
    pub fn set_name(&mut self, text: &[u8]) {
        self.name_len = named(text, &mut self.name) as u8;
    }

    /// The name's bytes as stored, zero padded, and their length.
    pub fn name_bytes(&self) -> (&[u8; NAME], u8) {
        (&self.name, self.name_len)
    }

    /// Take a stored name; false unless it is one a course name may hold.
    pub(crate) fn take_name(&mut self, name: &[u8], len: u8) -> bool {
        let n = usize::from(len);
        let holds = n <= NAME
            && name.len() == NAME
            && name[..n].iter().all(|&b| crate::ride::course::name_byte(b))
            && name[n..].iter().all(|&b| b == 0);
        if holds {
            self.name.copy_from_slice(name);
            self.name_len = len;
        }
        holds
    }

    pub fn pr_ms(&self) -> Option<u32> {
        (self.pr_ms != NO_PR).then_some(self.pr_ms)
    }
}

/// A path point placed in the ride's frame. All zero bytes are valid.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Placed {
    pub east: f32,
    pub north: f32,
    /// Metres along the path.
    pub along: f32,
    /// Decimetres, or [`NO_ELEVATION`].
    pub ele_dm: i32,
}

impl Placed {
    pub fn of(frame: &Frame, point: &PathPoint) -> Self {
        let (east, north) = frame.place(point.at.lat_e7, point.at.lon_e7);
        Self {
            east,
            north,
            along: point.along_dm as f32 / 10.0,
            ele_dm: point.ele_dm,
        }
    }

    fn at(&self) -> (f32, f32) {
        (self.east, self.north)
    }
}

/// The ride's running sums, read at a segment's start and end so the
/// averages over it are their differences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub distance_mm: u64,
    /// Watt-milliseconds, and the milliseconds power covers.
    pub energy_mj: u64,
    pub power_ms: u64,
    /// Heart rate samples' sum and count.
    pub heart_sum: u64,
    pub heart_count: u32,
}

/// A fresh fix: metres east and north in the ride's frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub at: (f32, f32),
    pub heading: Option<u16>,
    /// The rider is moving, as following a course reckons it.
    pub moving: bool,
    pub taken_ms: u64,
}

/// The start line crossed: when, the ride's tally then, and where.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crossing {
    pub at_ms: u64,
    pub tally: Tally,
    at: (f32, f32),
}

/// A segment offered, or accepted before its start line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Offer {
    /// The segment's place among the summaries, and its id.
    pub segment: u8,
    pub id: u64,
    closest_m: f32,
    pub crossed: Option<Crossing>,
}

/// An attempt under way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attempt {
    pub segment: u8,
    pub id: u64,
    pub started_ms: u64,
    pub start: Tally,
    pub length_m: f32,
    pub pr_ms: Option<u32>,
    /// Metres along the path matched last, and covered on it.
    pub along_m: f32,
    pub covered_m: f32,
    /// How far off the path the last fix was.
    pub off_m: f32,
    off_since_ms: Option<u64>,
    end_closest_m: f32,
    /// Across the path at its end: the direction the line faces.
    end_facing: (f32, f32),
}

/// An attempt that reached the end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Finish {
    pub segment: u8,
    pub id: u64,
    /// The fix that finished it.
    pub at_ms: u64,
    pub elapsed_ms: u64,
    pub distance_m: u32,
    /// Elapsed minus the PR; none without one.
    pub pr_delta_ms: Option<i64>,
    pub start: Tally,
    pub end: Tally,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Offered(Offer),
    /// Accepted before the start line: the attempt starts as it is crossed.
    Armed(Offer),
    Active(Attempt),
    Finished(Finish),
    Abandoned {
        segment: u8,
        id: u64,
        at_ms: u64,
    },
}

/// What a fix changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Offered,
    /// The offer was ignored: discarded for the ride.
    Ignored,
    Started,
    Finished,
    Abandoned,
}

/// What the live page shows of an attempt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Live {
    pub elapsed_ms: u64,
    pub along_m: u32,
    pub to_go_m: u32,
    pub length_m: u32,
    /// Of the length, in thousandths.
    pub done_permille: u16,
    /// Elapsed minus the PR's time for the fraction done: negative ahead.
    pub delta_ms: Option<i64>,
    /// The grade where the rider is, in tenths of a percent.
    pub grade_tenths: Option<i16>,
}

/// The live segment state for one ride.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Engine {
    state: State,
    /// Segments not offered again this ride, by place.
    hidden: u128,
    last: Option<Fix>,
}

const _: () = assert!(SEGMENTS <= 128, "hidden holds a bit per segment");

crate::state!(Engine {
    state,
    hidden,
    last
});

fn angle_off(a: u16, b: u16) -> u16 {
    let d = a.wrapping_sub(b) % TURN;
    d.min(TURN - d)
}

fn dot(a: (f32, f32), b: (f32, f32)) -> f32 {
    a.0 * b.0 + a.1 * b.1
}

fn minus(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    (a.0 - b.0, a.1 - b.1)
}

/// Where the pair `last`-`fix` crosses the line through `origin` facing
/// `facing`, within `within` of `origin`: the fraction of the way.
fn crossing(
    last: &Fix,
    fix: &Fix,
    origin: (f32, f32),
    facing: (f32, f32),
    within: f32,
) -> Option<f32> {
    let (before, after) = (
        dot(minus(last.at, origin), facing),
        dot(minus(fix.at, origin), facing),
    );
    if !(before < 0.0 && after >= 0.0) {
        return None;
    }
    let t = -before / (after - before);
    let at = (
        last.at.0 + t * (fix.at.0 - last.at.0),
        last.at.1 + t * (fix.at.1 - last.at.1),
    );
    (distance(at, origin) <= within).then_some(t)
}

fn between(last: &Fix, fix: &Fix, t: f32) -> u64 {
    let span = fix.taken_ms.saturating_sub(last.taken_ms) as f32;
    last.taken_ms + (t * span) as u64
}

/// Facing along `heading`: east, north.
fn facing(heading: u16) -> (f32, f32) {
    rotation(heading)
}

impl Engine {
    pub const fn new() -> Self {
        Self {
            state: State::Idle,
            hidden: 0,
            last: None,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// A new ride, or none: nothing offered or hidden.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn hides(&self, segment: usize) -> bool {
        segment < 128 && self.hidden & (1 << segment) != 0
    }

    fn hide(&mut self, segment: u8) {
        if segment < 128 {
            self.hidden |= 1 << segment;
        }
    }

    /// The segment offered, whose path an accept places.
    pub fn offered(&self) -> Option<u8> {
        match self.state {
            State::Offered(offer) => Some(offer.segment),
            _ => None,
        }
    }

    /// Accept the offer, with its path placed in `path`: the attempt starts
    /// at the start line, backdated when that is behind. False without an
    /// offer or a path.
    pub fn accept(&mut self, summary: &Summary, path: &[Placed]) -> bool {
        let State::Offered(offer) = self.state else {
            return false;
        };
        if path.len() < 2 || summary.id != offer.id {
            return false;
        }
        self.state = match offer.crossed {
            None => State::Armed(offer),
            Some(crossed) => {
                let mut attempt = Attempt::new(&offer, summary, &crossed, path);
                if let Some(last) = self.last {
                    attempt.place(&last, path, distance(last.at, crossed.at));
                }
                State::Active(attempt)
            }
        };
        true
    }

    /// Discard the offer or the attempt: that segment is not offered again
    /// this ride. False with neither.
    pub fn discard(&mut self) -> bool {
        let segment = match self.state {
            State::Offered(offer) | State::Armed(offer) => offer.segment,
            State::Active(attempt) => attempt.segment,
            _ => return false,
        };
        self.hide(segment);
        self.state = State::Idle;
        true
    }

    /// Take a fix, with the kept `segments` and the attempt's `path`.
    pub fn observe<S: Borrow<Summary>>(
        &mut self,
        fix: Fix,
        segments: &[S],
        frame: &Frame,
        path: &[Placed],
        tally: Tally,
    ) -> Option<Event> {
        let last = self.last.replace(fix)?;
        let gone = |segment: u8, id: u64| {
            segments
                .get(usize::from(segment))
                .is_none_or(|s| s.borrow().id != id)
        };
        match self.state {
            State::Idle | State::Finished(_) | State::Abandoned { .. } => {
                let offer = self.offer(&fix, &last, segments, frame)?;
                self.state = State::Offered(offer);
                Some(Event::Offered)
            }
            State::Offered(offer) | State::Armed(offer) if gone(offer.segment, offer.id) => {
                self.state = State::Idle;
                None
            }
            State::Offered(mut offer) => {
                let summary = segments[usize::from(offer.segment)].borrow();
                match watch(&mut offer, &last, &fix, summary, frame, tally) {
                    Watch::Gone => {
                        self.hide(offer.segment);
                        self.state = State::Idle;
                        Some(Event::Ignored)
                    }
                    Watch::Holding => {
                        self.state = State::Offered(offer);
                        None
                    }
                }
            }
            State::Armed(mut offer) => {
                let summary = segments[usize::from(offer.segment)].borrow();
                let watched = watch(&mut offer, &last, &fix, summary, frame, tally);
                match (watched, offer.crossed) {
                    (_, Some(crossed)) => {
                        let mut attempt = Attempt::new(&offer, summary, &crossed, path);
                        attempt.place(&fix, path, distance(fix.at, crossed.at));
                        self.state = State::Active(attempt);
                        Some(Event::Started)
                    }
                    (Watch::Gone, None) => {
                        self.hide(offer.segment);
                        self.abandon(offer.segment, offer.id, fix.taken_ms)
                    }
                    (Watch::Holding, None) => {
                        self.state = State::Armed(offer);
                        None
                    }
                }
            }
            State::Active(_) if path.len() < 2 => {
                self.state = State::Idle;
                None
            }
            State::Active(mut attempt) => match attempt.step(&last, &fix, path, tally) {
                Step::Riding => {
                    self.state = State::Active(attempt);
                    None
                }
                Step::Off => self.abandon(attempt.segment, attempt.id, fix.taken_ms),
                Step::Finished(finish) => {
                    self.state = State::Finished(finish);
                    Some(Event::Finished)
                }
            },
        }
    }

    fn abandon(&mut self, segment: u8, id: u64, at_ms: u64) -> Option<Event> {
        self.state = State::Abandoned { segment, id, at_ms };
        Some(Event::Abandoned)
    }

    /// The segment to offer at `fix`, if one qualifies: the longest.
    fn offer<S: Borrow<Summary>>(
        &self,
        fix: &Fix,
        last: &Fix,
        segments: &[S],
        frame: &Frame,
    ) -> Option<Offer> {
        let heading = fix.heading.filter(|_| fix.moving)?;
        let mut best: Option<(usize, f32)> = None;
        for (k, segment) in segments.iter().enumerate() {
            let segment = segment.borrow();
            if self.hides(k) || angle_off(heading, segment.bearing) > HEADING_OFF {
                continue;
            }
            let start = frame.place(segment.start.lat_e7, segment.start.lon_e7);
            let near = distance(fix.at, start);
            if near > OFFER_M || near > distance(last.at, start) - CLOSER_M {
                continue;
            }
            if best.is_none_or(|(b, _)| segment.distance_m > segments[b].borrow().distance_m) {
                best = Some((k, near));
            }
        }
        let (k, near) = best?;
        Some(Offer {
            segment: k as u8,
            id: segments[k].borrow().id,
            closest_m: near,
            crossed: None,
        })
    }

    /// The live page's figures at `now`, during an attempt.
    pub fn live(&self, now: u64, path: &[Placed]) -> Option<Live> {
        let State::Active(attempt) = &self.state else {
            return None;
        };
        let elapsed_ms = now.saturating_sub(attempt.started_ms);
        let length = attempt.length_m.max(1.0);
        let along = attempt.along_m.clamp(0.0, length);
        let fraction = along / length;
        Some(Live {
            elapsed_ms,
            along_m: along as u32,
            to_go_m: (length - along) as u32,
            length_m: length as u32,
            done_permille: (fraction * 1000.0) as u16,
            delta_ms: attempt
                .pr_ms
                .map(|pr| elapsed_ms as i64 - (f64::from(pr) * f64::from(fraction)) as i64),
            grade_tenths: grade(path, along),
        })
    }
}

enum Watch {
    Holding,
    Gone,
}

/// Follow an offer on: note its start line's crossing, or find it gone.
fn watch(
    offer: &mut Offer,
    last: &Fix,
    fix: &Fix,
    summary: &Summary,
    frame: &Frame,
    tally: Tally,
) -> Watch {
    let start = frame.place(summary.start.lat_e7, summary.start.lon_e7);
    let facing = facing(summary.bearing);
    let near = distance(fix.at, start);
    offer.closest_m = offer.closest_m.min(near);
    if offer.crossed.is_none()
        && let Some(t) = crossing(last, fix, start, facing, LINE_M)
    {
        offer.crossed = Some(Crossing {
            at_ms: between(last, fix, t),
            tally,
            at: start,
        });
    }
    let past = dot(minus(fix.at, start), facing) > 0.0 && near > IGNORED_PAST_M;
    let leaving = offer.crossed.is_none() && near > offer.closest_m + LEAVING_M;
    match past || leaving {
        true => Watch::Gone,
        false => Watch::Holding,
    }
}

enum Step {
    Riding,
    Off,
    Finished(Finish),
}

impl Attempt {
    fn new(offer: &Offer, summary: &Summary, crossed: &Crossing, path: &[Placed]) -> Self {
        let end = path[path.len() - 1];
        let length = end.along.max(1.0);
        let before = path
            .iter()
            .rev()
            .find(|p| p.along <= length - END_BEARING_M)
            .unwrap_or(&path[0]);
        let (east, north) = minus(end.at(), before.at());
        let size = libm::sqrtf(east * east + north * north).max(f32::EPSILON);
        Self {
            segment: offer.segment,
            id: offer.id,
            started_ms: crossed.at_ms,
            start: crossed.tally,
            length_m: length,
            pr_ms: summary.pr_ms(),
            along_m: 0.0,
            covered_m: 0.0,
            off_m: 0.0,
            off_since_ms: None,
            end_closest_m: f32::MAX,
            end_facing: (east / size, north / size),
        }
    }

    /// The best match for `at` within `back` behind and `ahead` beyond the
    /// last, weighing a match farther on than `rode`: along and off.
    fn matched(
        &self,
        at: (f32, f32),
        path: &[Placed],
        back: f32,
        ahead: f32,
        rode: f32,
    ) -> Option<(f32, f32)> {
        let (low, high) = (self.along_m - back, self.along_m + ahead);
        let mut best: Option<(f32, f32, f32)> = None;
        for pair in path.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if b.along < low || a.along > high {
                continue;
            }
            let (point, t) = project(at, a.at(), b.at());
            let along = (a.along + t * (b.along - a.along)).clamp(low, high);
            let off = distance(at, point);
            let jump = (along - self.along_m - rode - SLACK_M).max(0.0);
            let score = off + JUMP_WEIGHT * jump;
            if best.is_none_or(|(_, _, s)| score < s) {
                best = Some((along, off, score));
            }
        }
        best.map(|(along, off, _)| (along, off))
    }

    /// Match the first fix of an attempt, `rode` past the start line.
    fn place(&mut self, fix: &Fix, path: &[Placed], rode: f32) {
        if let Some((along, off)) = self.matched(fix.at, path, 0.0, rode + AHEAD_M, rode) {
            self.off_m = off;
            if off <= OFF_PATH_M {
                self.along_m = along;
                self.covered_m = along.min(rode + SLACK_M);
            }
        }
    }

    fn step(&mut self, last: &Fix, fix: &Fix, path: &[Placed], tally: Tally) -> Step {
        let seconds = (fix.taken_ms.saturating_sub(last.taken_ms) as f32 / 1000.0).clamp(1.0, 60.0);
        let rode = distance(last.at, fix.at);
        let ahead = AHEAD_M + AHEAD_PER_S * seconds;
        let (along, off) = self
            .matched(fix.at, path, BACK_M, ahead, rode)
            .unwrap_or((self.along_m, f32::MAX));
        self.off_m = off;
        if off <= OFF_PATH_M {
            self.covered_m += (along - self.along_m).clamp(0.0, rode + SLACK_M);
            self.along_m = along;
            self.off_since_ms = None;
        } else {
            let since = *self.off_since_ms.get_or_insert(fix.taken_ms);
            if fix.taken_ms.saturating_sub(since) >= OFF_PATH_MS {
                return Step::Off;
            }
        }
        let end = path[path.len() - 1].at();
        let near = distance(fix.at, end);
        let closest = self.end_closest_m;
        self.end_closest_m = closest.min(near);
        if self.covered_m < COVERED * self.length_m || near > END_M {
            return Step::Riding;
        }
        let at_ms = match crossing(last, fix, end, self.end_facing, END_M) {
            Some(t) => between(last, fix, t),
            None if near > closest + CLOSER_M => last.taken_ms,
            None => return Step::Riding,
        };
        let elapsed_ms = at_ms.saturating_sub(self.started_ms);
        Step::Finished(Finish {
            segment: self.segment,
            id: self.id,
            at_ms: fix.taken_ms,
            elapsed_ms,
            distance_m: self.length_m as u32,
            pr_delta_ms: self.pr_ms.map(|pr| elapsed_ms as i64 - i64::from(pr)),
            start: self.start,
            end: tally,
        })
    }
}

/// Decimetres up at `along` metres, between the path's points.
fn elevation_at(path: &[Placed], along: f32) -> Option<f32> {
    let end = path
        .partition_point(|p| p.along < along)
        .clamp(1, path.len() - 1);
    let (a, b) = (path[end - 1], path[end]);
    if a.ele_dm == NO_ELEVATION || b.ele_dm == NO_ELEVATION {
        return None;
    }
    let t = match b.along > a.along {
        true => ((along - a.along) / (b.along - a.along)).clamp(0.0, 1.0),
        false => 0.0,
    };
    Some(a.ele_dm as f32 + t * (b.ele_dm - a.ele_dm) as f32)
}

/// The grade at `along`: the rise over `GRADE_M` either side, within the
/// path, in tenths of a percent.
fn grade(path: &[Placed], along: f32) -> Option<i16> {
    let length = path.last()?.along;
    let (from, to) = ((along - GRADE_M).max(0.0), (along + GRADE_M).min(length));
    if path.len() < 2 || to - from < GRADE_M / 2.0 {
        return None;
    }
    let rise_dm = elevation_at(path, to)? - elevation_at(path, from)?;
    Some((rise_dm * 100.0 / (to - from)) as i16)
}

#[cfg(test)]
mod tests;
