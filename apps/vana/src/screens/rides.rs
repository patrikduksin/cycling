//! What the RIDES page shows: the kept rides newest first, a few rows at a
//! time around the focused one, one ride's numbers, or the question that
//! deletes it.
use crate::clock::{Day, Local};
use crate::compose::builtin::ScreenId;
use crate::compose::data::Metric;
use core::fmt::Write;
use vana_draw::text::Text;

/// Rows the list shows at once; MOVE pages through the rest.
pub const ROWS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum At {
    #[default]
    List,
    /// One ride's numbers.
    Ride,
    /// DELETE RIDE? over the ride.
    Asking,
}

/// One ride as the page shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Facts {
    /// The local start, when the ride has one.
    pub start: Option<u64>,
    pub active_s: u32,
    pub distance_m: Option<u32>,
    pub ascent_m: Option<u32>,
    pub avg_power: Option<u16>,
    pub normalized_power: Option<u16>,
    pub avg_heart_bpm: Option<u16>,
    /// On a volatile journal the phone has not confirmed: it stays until
    /// the phone has it, and cannot be deleted.
    pub unsaved: bool,
}

impl Facts {
    pub const EMPTY: Self = Self {
        start: None,
        active_s: 0,
        distance_m: None,
        ascent_m: None,
        avg_power: None,
        normalized_power: None,
        avg_heart_bpm: None,
        unsaved: false,
    };

    /// `Tue 15 Dec 9:30`, or `No date` for a ride without a clock.
    pub fn when(&self, out: &mut Text<24>) {
        let Some(local) = self.start.map(Local) else {
            let _ = out.push_str("No date");
            return;
        };
        let _ = local.day().write(out);
        let minutes = local.of_day() / 60;
        let _ = write!(out, " {}:{:02}", minutes / 60, minutes % 60);
    }

    /// `1:02:03  24.30 km`, as the list's row says it.
    pub fn summary(&self, out: &mut Text<24>) {
        let mut number = Text::<12>::new();
        Metric::Elapsed.write(Some(self.active_s as i32), &mut number);
        let _ = out.push_str(number.as_str());
        if let Some(metres) = self.distance_m {
            let mut distance = Text::<12>::new();
            Metric::Distance.write(Some(metres.min(i32::MAX as u32) as i32), &mut distance);
            let _ = write!(out, "  {} km", distance.as_str());
        }
    }

    /// The details' rows: a name and its value.
    pub fn rows(&self) -> [(&'static str, Text<12>); DETAILS] {
        let number = |metric: Metric, value: Option<u32>| {
            let mut out = Text::<12>::new();
            metric.write(value.map(|v| v.min(i32::MAX as u32) as i32), &mut out);
            out
        };
        let with = |mut text: Text<12>, unit: &str, known: bool| {
            if known {
                let _ = text.push_str(unit);
            }
            text
        };
        let power = |watts: Option<u16>| {
            with(
                number(Metric::AvgPower, watts.map(u32::from)),
                " W",
                watts.is_some(),
            )
        };
        [
            ("TIME", number(Metric::Elapsed, Some(self.active_s))),
            (
                "DISTANCE",
                with(
                    number(Metric::Distance, self.distance_m),
                    " km",
                    self.distance_m.is_some(),
                ),
            ),
            (
                "CLIMBED",
                with(
                    number(Metric::Ascent, self.ascent_m),
                    " m",
                    self.ascent_m.is_some(),
                ),
            ),
            ("AVG POWER", power(self.avg_power)),
            ("NP", power(self.normalized_power)),
            (
                "AVG HR",
                with(
                    number(Metric::AvgHeart, self.avg_heart_bpm.map(u32::from)),
                    " bpm",
                    self.avg_heart_bpm.is_some(),
                ),
            ),
        ]
    }

    /// The widest a row's value can be, for the page's looks.
    pub const WIDEST_VALUE: &'static [u8] = b"10:00:00";
    /// The widest summary, for the list's looks.
    pub const WIDEST_SUMMARY: &'static [u8] = b"10:00:00  999.9 km";
}

/// How many rows the details show.
pub const DETAILS: usize = 6;

/// What the page shows this frame.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Shown {
    pub at: At,
    /// The rows in view, the first at `first` in the list.
    pub rows: heapless::Vec<Facts, ROWS>,
    pub first: usize,
    /// The focused ride's place in the list, and how many it holds.
    pub focus: usize,
    pub count: usize,
    /// The list is still being read.
    pub reading: bool,
    /// The ride the details show.
    pub ride: Facts,
}

impl Shown {
    pub const EMPTY: Self = Self {
        at: At::List,
        rows: heapless::Vec::new(),
        first: 0,
        focus: 0,
        count: 0,
        reading: false,
        ride: Facts::EMPTY,
    };

    pub const fn screen(&self) -> ScreenId {
        screen(self.at, self.ride.unsaved)
    }

    /// What the list says in place of rows, while it has none.
    pub const fn note(&self) -> Option<&'static str> {
        match (self.reading, self.count) {
            (true, _) => Some("Reading rides"),
            (false, 0) => Some("No rides yet"),
            _ => None,
        }
    }

    /// The row at `row` in view, and whether it has the focus.
    pub fn row(&self, row: usize) -> Option<(&Facts, bool)> {
        let facts = self.rows.get(row)?;
        Some((facts, self.first + row == self.focus))
    }

    /// `3 of 12`, where the focus is in the list.
    pub fn place(&self, out: &mut Text<24>) {
        if self.count > ROWS {
            let _ = write!(out, "{} of {}", self.focus + 1, self.count);
        }
    }
}

/// The screen for the page at `at`, the ride shown `unsaved` or not.
pub const fn screen(at: At, unsaved: bool) -> ScreenId {
    match at {
        At::List => ScreenId::RidesList,
        At::Ride if unsaved => ScreenId::RideUnsaved,
        At::Ride => ScreenId::RideDetail,
        At::Asking => ScreenId::RideDelete,
    }
}

/// The first row in view for the focus at `focus`: the list pages by
/// whole screens.
pub const fn first_of(focus: usize) -> usize {
    focus / ROWS * ROWS
}

/// Every weekday and month name at its widest, for the looks.
pub fn widest_day(face: &firmware_shell::rendering::font::Face) -> usize {
    let widest = |names: &[&str]| {
        names
            .iter()
            .map(|name| face.width(name.as_bytes()))
            .max()
            .unwrap_or(0)
    };
    widest(&Day::WEEKDAYS) + face.width(b" 28 ") + widest(&Day::MONTHS) + face.width(b" 23:59")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ride_reads_its_start_time_and_numbers() {
        // Tue 15 Dec 2026 09:30 local.
        let start = 1_797_292_800 + 9 * 3600 + 30 * 60;
        let facts = Facts {
            start: Some(start),
            active_s: 3723,
            distance_m: Some(24_300),
            ascent_m: Some(312),
            avg_power: Some(201),
            normalized_power: None,
            avg_heart_bpm: Some(141),
            unsaved: false,
        };
        let mut when = Text::<24>::new();
        facts.when(&mut when);
        assert_eq!(when.as_str(), "Tue 15 Dec 9:30");
        let mut summary = Text::<24>::new();
        facts.summary(&mut summary);
        assert_eq!(summary.as_str(), "1:02:03  24.30 km");
        let rows = facts.rows();
        let rows: [(&str, &str); DETAILS] =
            core::array::from_fn(|at| (rows[at].0, rows[at].1.as_str()));
        assert_eq!(rows[1], ("DISTANCE", "24.30 km"));
        assert_eq!(rows[2], ("CLIMBED", "312 m"));
        assert_eq!(rows[3], ("AVG POWER", "201 W"));
        assert_eq!(rows[4], ("NP", "--"));
        assert_eq!(rows[5], ("AVG HR", "141 bpm"));
        let mut undated = Text::<24>::new();
        Facts::default().when(&mut undated);
        assert_eq!(undated.as_str(), "No date");
    }

    #[test]
    fn the_list_pages_by_whole_screens() {
        assert_eq!([0, 3, 4, 7, 8].map(first_of), [0, 0, 4, 4, 8]);
    }
}
