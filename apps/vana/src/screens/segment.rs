//! What the live segment screens show: the offer of a kept segment near its
//! start, which ACT starts and MOVE or BACK discards, and the attempt as a
//! ride page: its time, the rider's PR and how far ahead of or behind it
//! they are, the distance to go and the segment's profile, the part ridden
//! greyed and the rider on it. The runtime fills it before each frame
//! (`app::segment_page`), and the note a finished attempt leaves.
use core::fmt::Write;
use firmware_shell::rendering::font::blend;
use libm::sqrtf;
use vana_domain::ride::course::NAME;
use vana_domain::ride::segment::{Live, NO_ELEVATION, Placed, Summary};
use vana_draw::chrome::{self, Rect, Row, Toast, Tone};
use vana_draw::text::Text;
use vana_draw::theme::{self, Theme};

/// Columns of the profile, each one sample of the segment's elevation.
pub const PROFILE: usize = 48;
/// The least climb the profile spans, in decimetres: a flat segment lies
/// flat rather than showing its noise as hills.
const SPAN_DM: i32 = 100;
const DOT: f32 = 5.0;
/// Rows the profile keeps clear above its highest point, for the rider.
const HEADROOM: f32 = DOT + 3.0;
const FULL: f32 = 15.0;
/// The profile's rows are kept in quarters of a pixel.
const QUARTERS: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    /// The segment is offered: the prompt shows over the ride page.
    pub offer: bool,
    name: [u8; NAME],
    name_len: u8,
    pub length_m: u32,
    pub pr_ms: Option<u32>,
    /// The attempt's figures; none before it starts at the line.
    pub live: Option<Live>,
    pub profile: Profile,
}

impl Shown {
    pub const EMPTY: Self = Self {
        offer: false,
        name: [0; NAME],
        name_len: 0,
        length_m: 0,
        pr_ms: None,
        live: None,
        profile: Profile::EMPTY,
    };

    /// `summary`'s name, length and PR.
    pub fn of(summary: &Summary, offer: bool, live: Option<Live>) -> Self {
        let (name, name_len) = summary.name_bytes();
        Self {
            offer,
            name: *name,
            name_len,
            length_m: summary.distance_m,
            pr_ms: summary.pr_ms(),
            live,
            profile: Profile::EMPTY,
        }
    }

    pub fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len).min(NAME)]
    }

    /// The attempt's time so far, 0:00 before the line.
    pub fn elapsed(&self, out: &mut Text<12>) {
        clock(out, self.live.map_or(0, |live| live.elapsed_ms));
    }

    /// The PR, or "None".
    pub fn pr(&self, out: &mut Text<12>) {
        match self.pr_ms {
            Some(ms) => clock(out, u64::from(ms)),
            None => {
                let _ = out.push_str("None");
            }
        }
    }

    /// The distance left: all of it before the line.
    pub fn to_go(&self, out: &mut Text<12>) {
        distance(out, self.live.map_or(self.length_m, |live| live.to_go_m));
    }

    /// The grade where the rider is, or "--%".
    pub fn grade(&self, out: &mut Text<12>) {
        let tenths = self.live.and_then(|live| live.grade_tenths);
        super::ride::grade(out, tenths.map(i32::from));
    }

    /// How far along, of the length: `0.4/1.2 km`.
    pub fn progress(&self, out: &mut Text<16>) {
        let along = self.live.map_or(0, |live| live.along_m.min(self.length_m));
        if self.length_m < 1000 {
            let _ = write!(out, "{along}/{} m", self.length_m);
        } else {
            let tenths = |m: u32| (m + 50) / 100;
            let (done, all) = (tenths(along), tenths(self.length_m));
            let _ = write!(
                out,
                "{}.{}/{}.{} km",
                done / 10,
                done % 10,
                all / 10,
                all % 10
            );
        }
    }

    /// The line under the time: ahead of or behind the PR, or why neither.
    pub fn verdict(&self, out: &mut Text<24>) -> theme::Tone {
        let Some(live) = self.live else {
            let _ = out.push_str("Starts at the line");
            return theme::Tone::Sub;
        };
        let Some(delta) = live.delta_ms else {
            let _ = out.push_str("No PR yet");
            return theme::Tone::Sub;
        };
        if (delta.unsigned_abs() + 500) / 1000 == 0 {
            let _ = out.push_str("Level with PR");
            return theme::Tone::Text;
        }
        signed(out, delta);
        let _ = out.push_str(if delta < 0 { " ahead" } else { " behind" });
        if delta < 0 {
            theme::Tone::Good
        } else {
            theme::Tone::Bad
        }
    }
}

/// A time as a stopwatch reads it: M:SS, or H:MM:SS from an hour.
pub fn clock<const N: usize>(out: &mut Text<N>, ms: u64) {
    let t = ms / 1000;
    let _ = if t < 3600 {
        write!(out, "{}:{:02}", t / 60, t % 60)
    } else {
        write!(out, "{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    };
}

/// A gap to the PR, signed, to the second: `-0:08`, `+1:12`.
pub fn signed<const N: usize>(out: &mut Text<N>, ms: i64) {
    let _ = out.push_str(if ms < 0 { "-" } else { "+" });
    clock(out, (ms.unsigned_abs() + 500) / 1000 * 1000);
}

/// Metres under a kilometre, else kilometres to a tenth.
pub fn distance<const N: usize>(out: &mut Text<N>, metres: u32) {
    let _ = if metres < 1000 {
        write!(out, "{metres} m")
    } else {
        let tenths = (metres + 50) / 100;
        write!(out, "{}.{} km", tenths / 10, tenths % 10)
    };
}

/// What a finished attempt leaves for the toast band.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note {
    pub elapsed_ms: u64,
    pub pr_ms: Option<u32>,
    /// Elapsed minus the PR; none without one.
    pub delta_ms: Option<i64>,
    pub distance_m: u32,
}

impl Note {
    /// A new PR beat the one kept.
    pub fn new_pr(&self) -> bool {
        self.delta_ms.is_some_and(|delta| delta < 0)
    }

    /// `NEW PR 4:12` over `PR 4:20 · -0:08`, or `SEGMENT 4:12` over its
    /// PR and gap, or without a PR its distance and speed.
    pub fn toast(&self) -> Toast {
        let mut title = Text::<20>::new();
        let _ = title.push_str(if self.new_pr() { "NEW PR " } else { "SEGMENT " });
        clock(&mut title, self.elapsed_ms);
        let mut detail = Text::<20>::new();
        match (self.pr_ms, self.delta_ms) {
            (Some(pr), Some(delta)) => {
                let _ = detail.push_str("PR ");
                clock(&mut detail, u64::from(pr));
                let _ = detail.push_str(" · ");
                signed(&mut detail, delta);
            }
            _ => {
                let tenths = (self.distance_m + 50) / 100;
                let _ = write!(detail, "{}.{} KM", tenths / 10, tenths % 10);
                if self.elapsed_ms > 0 {
                    let kmh = u64::from(self.distance_m)
                        .checked_mul(36_000)
                        .and_then(|v| v.checked_div(self.elapsed_ms))
                        .unwrap_or(0);
                    let _ = write!(detail, " · {}.{} KM/H", kmh / 10, kmh % 10);
                }
            }
        }
        let tone = if self.new_pr() {
            Tone::Good
        } else {
            Tone::Info
        };
        Toast::with_detail(title.as_str(), detail.as_str(), tone)
    }
}

/// The segment's profile laid into a box: the ground's top at each of
/// `PROFILE` columns across it, its grade there, how far the rider has
/// come and the rider's dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Profile {
    /// Rows in quarters of a pixel.
    tops: [u16; PROFILE],
    /// Tenths of a percent from each column to the next.
    grades: [i16; PROFILE],
    len: u8,
    cols: (u16, u16),
    rows: (u16, u16),
    /// The ridden part ends at this column.
    done: u16,
    rider: Option<(i16, i16)>,
}

impl Profile {
    pub const EMPTY: Self = Self {
        tops: [0; PROFILE],
        grades: [0; PROFILE],
        len: 0,
        cols: (0, 0),
        rows: (0, 0),
        done: 0,
        rider: None,
    };

    /// `path`'s elevation across `rect`, ridden to `along_m`.
    pub fn lay(&mut self, path: &[Placed], along_m: f32, rect: Rect) {
        *self = Self::EMPTY;
        let length = path.last().map_or(0.0, |last| last.along);
        let room = rect.height() as f32 - HEADROOM;
        if path.len() < 2 || length <= 0.0 || rect.width() < 2 || room < 4.0 {
            return;
        }
        let flat = path.iter().any(|point| point.ele_dm == NO_ELEVATION);
        let mut ele = [0i32; PROFILE];
        for (at, out) in ele.iter_mut().enumerate() {
            let along = length * at as f32 / (PROFILE - 1) as f32;
            *out = if flat { 0 } else { elevation(path, along) };
        }
        let low = ele.iter().copied().min().unwrap_or(0);
        let high = ele.iter().copied().max().unwrap_or(0);
        let span = (high - low).max(SPAN_DM) as f32;
        let ground = (room / 5.0).max(3.0);
        let floor = rect.bottom as f32;
        let rise = room - ground;
        let step_m = length / (PROFILE - 1) as f32;
        for at in 0..PROFILE {
            let top = floor - ground - (ele[at] - low) as f32 / span * rise;
            self.tops[at] = (top * QUARTERS) as u16;
            let from = at.min(PROFILE - 2);
            // Decimetres over metres, times 100: tenths of a percent.
            self.grades[at] = ((ele[from + 1] - ele[from]) as f32 * 100.0 / step_m) as i16;
        }
        self.len = PROFILE as u8;
        self.cols = (rect.left as u16, rect.right as u16);
        self.rows = (rect.top as u16, rect.bottom as u16);
        let ridden = (along_m / length).clamp(0.0, 1.0);
        let x = rect.left as f32 + ridden * (rect.width() - 1) as f32;
        self.done = x as u16;
        self.rider = Some((x as i16, self.top_at(x + 0.5) as i16));
    }

    pub fn is_empty(&self) -> bool {
        self.len < 2
    }

    pub fn rows(&self) -> core::ops::Range<usize> {
        usize::from(self.rows.0)..usize::from(self.rows.1)
    }

    /// The column's sample and how far towards the next, at pixel centre `x`.
    fn sample(&self, x: f32) -> (usize, f32) {
        let width = f32::from(self.cols.1 - self.cols.0).max(1.0);
        let t = ((x - f32::from(self.cols.0)) / width * f32::from(self.len - 1))
            .clamp(0.0, f32::from(self.len - 1));
        let at = (t as usize).min(usize::from(self.len) - 2);
        (at, t - at as f32)
    }

    /// The ground's top at pixel centre `x`, in rows.
    fn top_at(&self, x: f32) -> f32 {
        let (at, frac) = self.sample(x);
        let (a, b) = (f32::from(self.tops[at]), f32::from(self.tops[at + 1]));
        (a + (b - a) * frac) / QUARTERS
    }

    /// The colour the profile gives `(x, y)` over `under`, or none where it
    /// draws nothing.
    pub fn pixel(
        &self,
        theme: &Theme,
        x: usize,
        y: usize,
        under: chrome::Shown,
    ) -> Option<chrome::Shown> {
        if self.is_empty()
            || !(self.rows.0..self.rows.1).contains(&(y as u16))
            || !(self.cols.0..self.cols.1).contains(&(x as u16))
        {
            return None;
        }
        let centre = (x as f32 + 0.5, y as f32 + 0.5);
        let mut color = under;
        let mut drew = false;
        let mut cover = |amount: f32, ink: u16, color: &mut chrome::Shown| {
            if amount > 0.0 {
                let coverage = (amount.min(1.0) * FULL) as u8;
                *color = blend(chrome::Shown(ink), *color, coverage);
                drew = true;
            }
        };
        let ground = centre.1 + 0.5 - self.top_at(centre.0);
        let ink = if x < usize::from(self.done) {
            theme.off
        } else {
            let (at, _) = self.sample(centre.0);
            theme.steep(i32::from(self.grades[at])).0
        };
        cover(ground, ink, &mut color);
        if let Some(rider) = self.rider {
            let (dx, dy) = (centre.0 - f32::from(rider.0), centre.1 - f32::from(rider.1));
            let off = sqrtf(dx * dx + dy * dy);
            cover(DOT + 2.0 - off, theme.bg, &mut color);
            cover(DOT + 0.5 - off, theme.text, &mut color);
        }
        drew.then_some(color)
    }

    /// Paint the profile over what `row` holds.
    pub fn paint(&self, theme: &Theme, row: &mut Row) {
        let y = row.y();
        if self.is_empty() || !(self.rows.0..self.rows.1).contains(&(y as u16)) {
            return;
        }
        let span = usize::from(self.cols.0)..usize::from(self.cols.1);
        row.each_over(span, |x, under| self.pixel(theme, x, y, under));
    }
}

/// The elevation `along` metres into `path`, between its points.
fn elevation(path: &[Placed], along: f32) -> i32 {
    let next = path.partition_point(|point| point.along < along);
    let Some(after) = path.get(next) else {
        return path.last().map_or(0, |point| point.ele_dm);
    };
    let Some(before) = next.checked_sub(1).map(|at| path[at]) else {
        return after.ele_dm;
    };
    let gap = after.along - before.along;
    if gap <= 0.0 {
        return after.ele_dm;
    }
    let t = (along - before.along) / gap;
    before.ele_dm + ((after.ele_dm - before.ele_dm) as f32 * t) as i32
}

/// A segment to show, for tests and the gallery.
#[cfg(test)]
pub(crate) mod samples {
    use super::*;

    /// A climb of 1.2 km rising 82 m, steepening.
    pub(crate) fn path() -> std::vec::Vec<Placed> {
        (0..=24)
            .map(|at| {
                let along = at as f32 * 50.0;
                Placed {
                    east: along,
                    north: 0.0,
                    along,
                    ele_dm: at * at + 10 * at,
                }
            })
            .collect()
    }

    /// OLD LA HONDA at 520 m of 1.2 km, `delta_ms` against a 4:20 PR, its
    /// profile laid across the C606's lower band when `laid`.
    pub(crate) fn shown(delta_ms: Option<i64>, laid: bool) -> Shown {
        let name = b"OLD LA HONDA";
        let mut shown = Shown {
            length_m: 1_200,
            pr_ms: Some(260_000),
            live: Some(Live {
                elapsed_ms: 125_000,
                along_m: 520,
                to_go_m: 680,
                length_m: 1_200,
                done_permille: 433,
                delta_ms,
                grade_tenths: Some(74),
            }),
            ..Shown::EMPTY
        };
        shown.name[..name.len()].copy_from_slice(name);
        shown.name_len = name.len() as u8;
        if laid {
            let rect = Rect {
                left: 6,
                top: 236,
                right: 234,
                bottom: 300,
            };
            shown.profile.lay(&path(), 520.0, rect);
        }
        shown
    }

    /// OLD LA HONDA offered.
    pub(crate) fn offer() -> Shown {
        Shown {
            offer: true,
            live: None,
            ..shown(None, false)
        }
    }
}

#[cfg(test)]
mod tests;
