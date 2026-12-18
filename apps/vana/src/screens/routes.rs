//! What the ROUTES page shows: the courses kept, the one loaded marked, and
//! one route: its outline, distance, climb and the way to its start.
use crate::compose::builtin::ScreenId;
use core::fmt::Write;
use firmware_shell::rendering::font::blend;
use libm::sqrtf;
use vana_domain::kept::library::{COURSES, Entry, Source};
use vana_domain::ride::course::start::{NEAR_M, between, compass};
use vana_domain::ride::course::{NAME, Point};
use vana_draw::chrome::{self, Rect, Row};
use vana_draw::text::Text;
use vana_draw::theme::Theme;

/// Rows the list shows: every route the library keeps.
pub const ROWS: usize = COURSES;
/// Points of a route's outline.
pub const OUTLINE: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum At {
    #[default]
    List,
    /// One route, which ACT rides.
    Route,
}

/// Where a route came from, as its row tags it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tag {
    #[default]
    Gpx,
    Strava,
    Segment,
}

impl Tag {
    pub const fn of(source: Source) -> Self {
        match source {
            Source::Gpx => Self::Gpx,
            Source::StravaRoute => Self::Strava,
            Source::StravaSegment => Self::Segment,
        }
    }

    pub fn words(self) -> &'static str {
        // A match is a switch table, which the C606 keeps in internal RAM.
        static WORDS: [&str; 3] = ["GPX", "STRAVA", "SEG"];
        WORDS[self as usize]
    }
}

/// One route as the page shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Facts {
    name: [u8; NAME],
    name_len: u8,
    pub distance_m: u32,
    pub ascent_m: u32,
    pub tag: Tag,
    /// The course loaded, which a ride follows.
    pub active: bool,
}

impl Facts {
    pub const EMPTY: Self = Self {
        name: [0; NAME],
        name_len: 0,
        distance_m: 0,
        ascent_m: 0,
        tag: Tag::Gpx,
        active: false,
    };

    pub fn of(entry: &Entry, active: bool) -> Self {
        let mut facts = Self {
            distance_m: entry.distance_m,
            ascent_m: entry.ascent_m,
            tag: Tag::of(entry.source),
            active,
            ..Self::EMPTY
        };
        facts.set_name(entry.name());
        facts
    }

    pub fn set_name(&mut self, name: &str) {
        let len = name.len().min(NAME);
        self.name[..len].copy_from_slice(&name.as_bytes()[..len]);
        self.name_len = len as u8;
    }

    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..usize::from(self.name_len)]).unwrap_or("")
    }

    /// `42.1 km`, to a tenth.
    pub fn distance(&self, out: &mut Text<12>) {
        let tenths = self.distance_m.saturating_add(50) / 100;
        let _ = write!(out, "{}.{} km", tenths / 10, tenths % 10);
    }

    /// `512 m`.
    pub fn ascent(&self, out: &mut Text<12>) {
        let _ = write!(out, "{} m", self.ascent_m);
    }

    /// `42.1 km · 512 m`, as a row says it.
    pub fn summary(&self, out: &mut Text<24>) {
        let (mut distance, mut ascent) = (Text::<12>::new(), Text::<12>::new());
        self.distance(&mut distance);
        self.ascent(&mut ascent);
        let _ = write!(out, "{} · {}", distance.as_str(), ascent.as_str());
    }

    /// The widest summary, for the list's looks.
    pub const WIDEST_SUMMARY: &'static [u8] = b"9999.9 km \xc2\xb7 9999 m";
}

/// The way to a route's start from the last fix.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Start {
    /// No fix.
    #[default]
    Unknown,
    /// Within `NEAR_M` of it.
    Here,
    /// This far, towards this compass point.
    Away { metres: u32, towards: &'static str },
}

impl Start {
    pub fn of(here: Option<(i32, i32)>, start: Point) -> Self {
        let Some(here) = here.and_then(|(lat, lon)| Point::new(lat, lon)) else {
            return Self::Unknown;
        };
        let (metres, bearing) = between(here, start);
        if metres <= NEAR_M {
            return Self::Here;
        }
        Self::Away {
            metres: metres as u32,
            towards: compass(bearing),
        }
    }

    /// `2.3 km NE`, `Here` or `No GPS`.
    pub fn words(&self, out: &mut Text<12>) {
        match *self {
            Self::Unknown => {
                let _ = out.push_str("No GPS");
            }
            Self::Here => {
                let _ = out.push_str("Here");
            }
            Self::Away { metres, towards } if metres < 1_000 => {
                let _ = write!(out, "{} m {towards}", metres / 10 * 10);
            }
            Self::Away { metres, towards } => {
                let tenths = metres.saturating_add(50) / 100;
                let _ = write!(out, "{}.{} km {towards}", tenths / 10, tenths % 10);
            }
        }
    }
}

/// What the page shows this frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Shown {
    pub at: At,
    pub rows: heapless::Vec<Facts, ROWS>,
    pub focus: usize,
    /// The route opened.
    pub route: Facts,
    pub start: Start,
    pub outline: Outline,
}

impl Default for Shown {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Shown {
    pub const EMPTY: Self = Self {
        at: At::List,
        rows: heapless::Vec::new(),
        focus: 0,
        route: Facts::EMPTY,
        start: Start::Unknown,
        outline: Outline::EMPTY,
    };

    pub const fn screen(&self) -> ScreenId {
        screen(self.at)
    }

    /// The row at `row` and whether it has the focus.
    pub fn row(&self, row: usize) -> Option<(&Facts, bool)> {
        Some((self.rows.get(row)?, row == self.focus))
    }

    /// `3/5`: how many routes are kept of the most there may be.
    pub fn count(&self, out: &mut Text<8>) {
        let _ = write!(out, "{}/{}", self.rows.len(), ROWS);
    }
}

pub const fn screen(at: At) -> ScreenId {
    match at {
        At::List => ScreenId::RoutesList,
        At::Route => ScreenId::RouteDetail,
    }
}

/// Half the outline's line, in pixels.
const LINE_HALF: f32 = 1.5;
const DOT: f32 = 4.0;
const MARGIN: f32 = 8.0;
const FULL: f32 = 15.0;

/// A route drawn small, north up, to fit a box: its points in pixels, its
/// start, and the rider's dot when the rider is inside the box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Outline {
    points: [(i16, i16); OUTLINE],
    len: u8,
    rider: Option<(i16, i16)>,
    rows: (u16, u16),
}

impl Outline {
    pub const EMPTY: Self = Self {
        points: [(0, 0); OUTLINE],
        len: 0,
        rider: None,
        rows: (0, 0),
    };

    /// `points`, start first, fitted into `rect` with the same scale both
    /// ways, and the rider at `here` when that falls inside it.
    pub fn lay(&mut self, points: &[Point], here: Option<(i32, i32)>, rect: Rect) {
        *self = Self::EMPTY;
        let points = &points[..points.len().min(OUTLINE)];
        let Some(first) = points.first() else {
            return;
        };
        let mut low = (first.lat_e7, first.lon_e7);
        let mut high = low;
        for point in points {
            low = (low.0.min(point.lat_e7), low.1.min(point.lon_e7));
            high = (high.0.max(point.lat_e7), high.1.max(point.lon_e7));
        }
        let middle = (low.0 / 2 + high.0 / 2) as f32 * 1e-7;
        let squeeze = libm::cosf(middle.to_radians());
        let span = (
            ((high.1 - low.1) as f32 * squeeze).max(1.0),
            ((high.0 - low.0) as f32).max(1.0),
        );
        let room = (
            rect.width() as f32 - 2.0 * MARGIN,
            rect.height() as f32 - 2.0 * MARGIN,
        );
        if room.0 <= 0.0 || room.1 <= 0.0 {
            return;
        }
        let scale = (room.0 / span.0).min(room.1 / span.1);
        let origin = (
            rect.left as f32 + (rect.width() as f32 - span.0 * scale) / 2.0,
            rect.top as f32 + (rect.height() as f32 - span.1 * scale) / 2.0,
        );
        let place = |(lat, lon): (i32, i32)| {
            (
                origin.0 + (lon - low.1) as f32 * squeeze * scale,
                origin.1 + (high.0 - lat) as f32 * scale,
            )
        };
        for (at, point) in points.iter().enumerate() {
            let (x, y) = place((point.lat_e7, point.lon_e7));
            self.points[at] = (x as i16, y as i16);
        }
        self.len = points.len() as u8;
        self.rider = here.map(place).and_then(|(x, y)| {
            let inside = (rect.left as f32..rect.right as f32).contains(&x)
                && (rect.top as f32..rect.bottom as f32).contains(&y);
            inside.then_some((x as i16, y as i16))
        });
        self.rows = (rect.top as u16, rect.bottom as u16);
    }

    pub fn is_empty(&self) -> bool {
        self.len < 2
    }

    fn points(&self) -> &[(i16, i16)] {
        &self.points[..usize::from(self.len)]
    }

    /// The colour the outline gives `(x, y)` over `under`, or none where it
    /// draws nothing.
    pub fn pixel(
        &self,
        theme: &Theme,
        x: usize,
        y: usize,
        under: chrome::Shown,
    ) -> Option<chrome::Shown> {
        if self.is_empty() || !(self.rows.0..self.rows.1).contains(&(y as u16)) {
            return None;
        }
        let at = (x as f32 + 0.5, y as f32 + 0.5);
        let mut line = 0.0f32;
        for pair in self.points().windows(2) {
            line = line.max(LINE_HALF + 0.5 - to_segment(at, pair[0], pair[1]));
        }
        let mut color = under;
        let mut drew = false;
        let mut cover = |amount: f32, ink: u16, color: &mut chrome::Shown| {
            if amount > 0.0 {
                let coverage = (amount.min(1.0) * FULL) as u8;
                *color = blend(chrome::Shown(ink), *color, coverage);
                drew = true;
            }
        };
        cover(line, theme.info, &mut color);
        let disc = |centre: (i16, i16), radius: f32| radius + 0.5 - to_point(at, centre);
        cover(disc(self.points[0], DOT), theme.good, &mut color);
        if let Some(rider) = self.rider {
            cover(disc(rider, DOT + 1.5), theme.bg, &mut color);
            cover(disc(rider, DOT), theme.text, &mut color);
        }
        drew.then_some(color)
    }

    /// Paint the outline over what `row` holds.
    pub fn paint(&self, theme: &Theme, row: &mut Row) {
        let y = row.y();
        if self.is_empty() || !(self.rows.0..self.rows.1).contains(&(y as u16)) {
            return;
        }
        let reach = (DOT + 3.0) as i16;
        let near = |p: &(i16, i16)| (p.1 - reach..=p.1 + reach).contains(&(y as i16));
        let (mut left, mut right) = (i16::MAX, i16::MIN);
        for pair in self.points().windows(2) {
            let (top, bottom) = (pair[0].1.min(pair[1].1), pair[0].1.max(pair[1].1));
            if (top - reach..=bottom + reach).contains(&(y as i16)) {
                left = left.min(pair[0].0.min(pair[1].0) - reach);
                right = right.max(pair[0].0.max(pair[1].0) + reach);
            }
        }
        for dot in core::iter::once(&self.points[0]).chain(self.rider.as_ref()) {
            if near(dot) {
                left = left.min(dot.0 - reach);
                right = right.max(dot.0 + reach);
            }
        }
        if left > right {
            return;
        }
        let span = left.max(0) as usize..(right.max(0) as usize + 1);
        row.each_over(span, |x, under| self.pixel(theme, x, y, under));
    }
}

fn to_point(at: (f32, f32), point: (i16, i16)) -> f32 {
    let (dx, dy) = (at.0 - f32::from(point.0), at.1 - f32::from(point.1));
    sqrtf(dx * dx + dy * dy)
}

fn to_segment(at: (f32, f32), a: (i16, i16), b: (i16, i16)) -> f32 {
    let a = (f32::from(a.0), f32::from(a.1));
    let (bx, by) = (f32::from(b.0) - a.0, f32::from(b.1) - a.1);
    let (px, py) = (at.0 - a.0, at.1 - a.1);
    let length = bx * bx + by * by;
    let t = if length > 0.0 {
        ((px * bx + py * by) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (dx, dy) = (px - t * bx, py - t * by);
    sqrtf(dx * dx + dy * dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, distance_m: u32, ascent_m: u32, source: Source) -> Facts {
        let mut facts = Facts {
            distance_m,
            ascent_m,
            tag: Tag::of(source),
            ..Facts::EMPTY
        };
        facts.set_name(name);
        facts
    }

    #[test]
    fn a_route_reads_its_distance_climb_and_source() {
        let facts = entry("MORNING LOOP", 42_149, 512, Source::StravaSegment);
        let mut summary = Text::<24>::new();
        facts.summary(&mut summary);
        assert_eq!(summary.as_str(), "42.1 km · 512 m");
        assert_eq!(facts.name(), "MORNING LOOP");
        assert_eq!(facts.tag.words(), "SEG");
        assert_eq!(Tag::of(Source::Gpx).words(), "GPX");
        assert_eq!(Tag::of(Source::StravaRoute).words(), "STRAVA");
        let mut shown = Shown::EMPTY;
        let _ = shown.rows.push(facts);
        let mut count = Text::<8>::new();
        shown.count(&mut count);
        assert_eq!(count.as_str(), "1/5");
    }

    #[test]
    fn the_start_reads_how_far_and_which_way() {
        let start = Point::new(-334_500_000, -706_500_000).unwrap();
        let words = |start: Start| {
            let mut out = Text::<12>::new();
            start.words(&mut out);
            std::string::String::from(out.as_str())
        };
        assert_eq!(words(Start::of(None, start)), "No GPS");
        assert_eq!(
            words(Start::of(Some((-334_500_100, -706_500_000)), start)),
            "Here"
        );
        // About 2.2 km south of the start: it lies north.
        let south = Start::of(Some((-334_700_000, -706_500_000)), start);
        assert_eq!(words(south), "2.2 km N");
        let east = Start::of(Some((-334_500_000, -706_460_000)), start);
        assert_eq!(words(east), "370 m W");
    }

    #[test]
    fn an_outline_fits_its_box_north_up() {
        let rect = Rect {
            left: 10,
            top: 100,
            right: 230,
            bottom: 260,
        };
        // A square 1 km a side, its start at the south-west corner.
        let corner = |north: i32, east: i32| Point::new(north, east).unwrap();
        let points = [
            corner(0, 0),
            corner(90_000, 0),
            corner(90_000, 90_000),
            corner(0, 90_000),
        ];
        let mut outline = Outline::EMPTY;
        outline.lay(&points, Some((45_000, 45_000)), rect);
        let laid = outline.points();
        assert_eq!(laid.len(), 4);
        for &(x, y) in laid {
            assert!((10..230).contains(&x) && (100..260).contains(&y), "{x},{y}");
        }
        assert!(laid[1].1 < laid[0].1, "north is up");
        assert!(laid[2].0 > laid[1].0, "east is right");
        assert_eq!(
            outline.rider.map(|(x, _)| x),
            Some((laid[0].0 + laid[2].0) / 2)
        );
        // Far from the route, the rider has no dot.
        outline.lay(&points, Some((5_000_000, 0)), rect);
        assert_eq!(outline.rider, None);
    }
}
