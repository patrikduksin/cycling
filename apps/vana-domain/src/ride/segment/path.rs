//! A segment's path: up to [`PATH`] points, start first, each with its
//! distance along and its elevation, built from an upload and kept as one
//! record of a pack file (`kept::segments`).
//!
//! An upload streams through `course::gpx` into the [`Upload`]'s course,
//! with the elevation of each point kept beside it as the course builds
//! and thins (`Follow`). [`Upload::build`] then measures the distance along
//! every point, fills elevations a point lacks from its neighbours, and
//! thins the line to [`PATH`] points as the course thins, so the path keeps
//! its shape; each point kept keeps its own distance and elevation.
//!
//! A record, little-endian:
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 0..4 | key: CRC32 of every byte after it |
//! | 4..12 | the segment's Strava id |
//! | 12..14 | points `n`, 2 to 256 |
//! | 14..16 | zero |
//! | 16.. | `n` points of 16 bytes: latitude and longitude in 1e-7 degrees (i32 each), metres along in tenths (u32), elevation in decimetres (i32, `i32::MIN` for none) |
use crate::ride::course::{Course, Follow, POINTS, Point, along_m};
use crate::ride::geo::{bearing, east_per_e7, metres};
use crate::ride::thin;
use firmware_services::checksum::Crc32;
use firmware_services::le::{get_u16, get_u32, put_u16, put_u32};

/// Points a segment's path keeps, start and end included: 100 segments of
/// 4 KiB each.
pub const PATH: usize = 256;
/// A point's elevation when neither it nor its path has one.
pub const NO_ELEVATION: i32 = i32::MIN;
/// The first bearing is towards the first point at least this far along.
const BEARING_DM: u32 = 200;
/// A point may sit this far off the line that replaces it on the first
/// thinning, as for a course; doubled on each one after.
const TOLERANCE_M: f32 = 4.0;
pub const RECORD_HEAD: usize = 16;
pub const POINT_BYTES: usize = 16;
/// The longest record.
pub const RECORD_MAX: usize = RECORD_HEAD + PATH * POINT_BYTES;

/// One point of a path. All zero bytes are a valid point.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PathPoint {
    pub at: Point,
    /// Metres along the path from its start, in tenths.
    pub along_dm: u32,
    /// Decimetres, or [`NO_ELEVATION`].
    pub ele_dm: i32,
}

impl PathPoint {
    pub fn encode(&self) -> [u8; POINT_BYTES] {
        let mut bytes = [0; POINT_BYTES];
        put_u32(&mut bytes, 0, self.at.lat_e7 as u32);
        put_u32(&mut bytes, 4, self.at.lon_e7 as u32);
        put_u32(&mut bytes, 8, self.along_dm);
        put_u32(&mut bytes, 12, self.ele_dm as u32);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            at: Point::new(get_u32(bytes, 0) as i32, get_u32(bytes, 4) as i32)?,
            along_dm: get_u32(bytes, 8),
            ele_dm: get_u32(bytes, 12) as i32,
        })
    }
}

/// What a record's head says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head {
    pub key: u32,
    pub id: u64,
    pub points: usize,
}

impl Head {
    pub fn decode(bytes: &[u8; RECORD_HEAD]) -> Option<Self> {
        let points = usize::from(get_u16(bytes, 12));
        let id = u64::from(get_u32(bytes, 4)) | u64::from(get_u32(bytes, 8)) << 32;
        let shaped = (2..=PATH).contains(&points) && get_u16(bytes, 14) == 0 && id != 0;
        shaped.then_some(Self {
            key: get_u32(bytes, 0),
            id,
            points,
        })
    }

    /// The record's whole length.
    pub fn bytes(&self) -> usize {
        record_len(self.points)
    }
}

pub const fn record_len(points: usize) -> usize {
    RECORD_HEAD + points * POINT_BYTES
}

fn body_head(id: u64, points: usize) -> [u8; RECORD_HEAD - 4] {
    let mut bytes = [0; RECORD_HEAD - 4];
    put_u32(&mut bytes, 0, id as u32);
    put_u32(&mut bytes, 4, (id >> 32) as u32);
    put_u16(&mut bytes, 8, points as u16);
    bytes
}

/// The record's key: the CRC32 of the bytes after it.
pub fn key(id: u64, points: &[PathPoint]) -> u32 {
    let crc = Crc32::new().update(&body_head(id, points.len()));
    points
        .iter()
        .fold(crc, |crc, point| crc.update(&point.encode()))
        .finish()
}

/// Every byte of the record of `points` for the segment `id`, in pieces.
pub fn encode(id: u64, points: &[PathPoint], mut put: impl FnMut(&[u8])) {
    put(&key(id, points).to_le_bytes());
    put(&body_head(id, points.len()));
    for point in points {
        put(&point.encode());
    }
}

/// A path built from an upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Built {
    pub len: usize,
    pub distance_m: u32,
    /// From the start towards the path ahead, in `TURN`ths clockwise from
    /// north.
    pub bearing: u16,
    pub start: Point,
    pub end: Point,
}

/// Room to read an upload into, beside the breadcrumb (PSRAM on the
/// device). All zero bytes are a valid upload.
#[repr(C)]
pub struct Upload {
    pub course: Course,
    work: [PathPoint; POINTS],
    /// The elevation of the newest point given, and where it was kept, plus
    /// one; 0 while it is not.
    newest_ele: i32,
    pending: u32,
}

impl Default for Upload {
    fn default() -> Self {
        Self::new()
    }
}

impl Upload {
    pub const fn new() -> Self {
        Self {
            course: Course::empty(),
            work: [PathPoint {
                at: Point {
                    lat_e7: 0,
                    lon_e7: 0,
                },
                along_dm: 0,
                ele_dm: 0,
            }; POINTS],
            newest_ele: NO_ELEVATION,
            pending: 0,
        }
    }

    /// The course to stream into and what keeps its elevations.
    pub fn parts(&mut self) -> (&mut Course, Profile<'_>) {
        let profile = Profile {
            work: &mut self.work,
            newest_ele: &mut self.newest_ele,
            pending: &mut self.pending,
        };
        (&mut self.course, profile)
    }

    /// The points [`Upload::build`] made.
    pub fn points(&self, built: &Built) -> &[PathPoint] {
        &self.work[..built.len]
    }

    /// The path of the course read: none for fewer than two points.
    pub fn build(&mut self) -> Option<Built> {
        let points = self.course.points();
        let n = points.len();
        if n < 2 {
            return None;
        }
        for ((work, &at), along) in self.work.iter_mut().zip(points).zip(along_m(points)) {
            work.at = at;
            work.along_dm = (along * 10.0 + 0.5) as u32;
        }
        fill_elevations(&mut self.work[..n]);
        let origin = self.work[0].at;
        let scale = east_per_e7(origin.lat_e7);
        let at = |p: &PathPoint| metres(origin.into(), p.at.into(), scale);
        let mut len = n;
        let mut tolerance = TOLERANCE_M;
        while len > PATH {
            len = thin::thin(&mut self.work[..len], len, &mut tolerance, at);
        }
        let points = &self.work[..len];
        let toward = points
            .iter()
            .find(|p| p.along_dm >= BEARING_DM)
            .unwrap_or(&points[len - 1]);
        Some(Built {
            len,
            distance_m: (points[len - 1].along_dm + 5) / 10,
            bearing: bearing((0.0, 0.0), at(toward)),
            start: points[0].at,
            end: points[len - 1].at,
        })
    }
}

/// Keeps each kept point's elevation beside the course as it builds.
pub struct Profile<'a> {
    work: &'a mut [PathPoint; POINTS],
    newest_ele: &'a mut i32,
    pending: &'a mut u32,
}

impl Follow for Profile<'_> {
    fn start(&mut self) {
        *self.newest_ele = NO_ELEVATION;
        *self.pending = 0;
    }

    fn given(&mut self, _point: Point) {
        *self.newest_ele = NO_ELEVATION;
        *self.pending = 0;
    }

    fn kept(&mut self, index: usize) {
        self.work[index].ele_dm = *self.newest_ele;
        *self.pending = index as u32 + 1;
    }

    fn moved(&mut self, to: usize, from: usize) {
        self.work[to].ele_dm = self.work[from].ele_dm;
        if *self.pending == from as u32 + 1 {
            *self.pending = to as u32 + 1;
        }
    }

    fn elevation(&mut self, dm: i32) {
        *self.newest_ele = dm;
        if let Some(index) = self.pending.checked_sub(1) {
            self.work[index as usize].ele_dm = dm;
        }
    }
}

/// Give each point without an elevation one: along the line between the
/// nearest with one on each side, or the nearest's at an end. A path with
/// none keeps none.
fn fill_elevations(points: &mut [PathPoint]) {
    let known = |p: &PathPoint| p.ele_dm != NO_ELEVATION;
    let Some(first) = points.iter().position(known) else {
        return;
    };
    let ele = points[first].ele_dm;
    points[..first].iter_mut().for_each(|p| p.ele_dm = ele);
    let mut last = first;
    for k in first + 1..points.len() {
        if !known(&points[k]) {
            continue;
        }
        let (a, b) = (points[last], points[k]);
        let span = i64::from(b.along_dm.saturating_sub(a.along_dm).max(1));
        for p in &mut points[last + 1..k] {
            let t = i64::from(p.along_dm.saturating_sub(a.along_dm));
            let rise = i64::from(b.ele_dm) - i64::from(a.ele_dm);
            p.ele_dm = (i64::from(a.ele_dm) + rise * t / span) as i32;
        }
        last = k;
    }
    let ele = points[last].ele_dm;
    points[last + 1..].iter_mut().for_each(|p| p.ele_dm = ele);
}
