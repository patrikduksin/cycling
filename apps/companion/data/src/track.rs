//! A ride's charts and headline numbers from its FIT file: power and heart
//! rate over time as bucket averages, and the route. The view draws them as
//! SVG paths, power and heart rate in a 1000 × 100 box, the route in its own
//! box whose longer side is 1000.

use crate::device::{duration, measured, Civil};
use crate::fit::{Activity, Record, FIT_EPOCH_UNIX_S};
use crate::shapes::Track;

/// Points across a power or heart-rate chart.
pub const BUCKETS: usize = 120;
/// Points along a route.
pub const ROUTE_POINTS: usize = 300;
/// Room around the route in its box, so the line and its dots are not cut.
const ROUTE_PAD: f64 = 40.0;

/// What a ride's charts and numbers are made of, before the phone's zone words them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ride {
    /// Unix seconds.
    pub start: Option<i64>,
    pub moving_s: Option<u64>,
    pub distance_m: Option<f64>,
    pub avg_power: Option<f64>,
    pub normalized_power: Option<f64>,
    pub avg_heart: Option<f64>,
    pub ascent_m: Option<f64>,
    /// Bucket averages over the ride's time; `None` where it measured nothing.
    pub power: Vec<Option<f64>>,
    pub heart: Vec<Option<f64>>,
    /// The route in its box, y down.
    pub route: Vec<(f64, f64)>,
    pub route_size: (f64, f64),
}

fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = values.fold((0.0, 0usize), |(s, n), v| (s + v, n + 1));
    (n > 0).then(|| sum / n as f64)
}

/// Coggan's normalized power over one-second samples: the fourth root of
/// the mean fourth power of the 30 s rolling average.
fn normalized(power: &[f64]) -> Option<f64> {
    if power.len() < 30 {
        return None;
    }
    let mut window = power[..30].iter().sum::<f64>();
    let mut rolled = vec![window / 30.0];
    for i in 30..power.len() {
        window += power[i] - power[i - 30];
        rolled.push(window / 30.0);
    }
    mean(rolled.iter().map(|p| p.powi(4))).map(|m| m.powf(0.25))
}

/// Metres climbed, counting a rise once it passes a metre over the low point.
fn ascent(altitudes: impl Iterator<Item = f64>) -> Option<f64> {
    let mut low: Option<f64> = None;
    let mut total = 0.0;
    for a in altitudes {
        match low {
            Some(l) if a - l >= 1.0 => {
                total += a - l;
                low = Some(a);
            }
            Some(l) if a < l => low = Some(a),
            Some(_) => {}
            None => low = Some(a),
        }
    }
    low.map(|_| total)
}

/// Each record's place in time: its timestamp, the last one before it, or
/// its index in a file without any.
fn times(records: &[Record]) -> Vec<f64> {
    let dated = records.iter().any(|r| r.ts.is_some());
    let mut last = records.iter().find_map(|r| r.ts).unwrap_or(0);
    records
        .iter()
        .enumerate()
        .map(|(i, r)| match (dated, r.ts) {
            (false, _) => i as f64,
            (true, Some(ts)) => {
                last = last.max(ts);
                last as f64
            }
            (true, None) => last as f64,
        })
        .collect()
}

/// Averages of `value` over at most `BUCKETS` equal stretches of time;
/// empty when no record has one.
fn buckets(records: &[Record], times: &[f64], value: impl Fn(&Record) -> Option<f64>) -> Vec<Option<f64>> {
    if !records.iter().any(|r| value(r).is_some()) {
        return Vec::new();
    }
    let (first, last) = (times[0], times[times.len() - 1]);
    let n = BUCKETS.min(records.len());
    let span = (last - first).max(1.0);
    let mut sums = vec![(0.0, 0usize); n];
    for (r, t) in records.iter().zip(times) {
        if let Some(v) = value(r) {
            let i = (((t - first) / span) * n as f64) as usize;
            let bucket = &mut sums[i.min(n - 1)];
            bucket.0 += v;
            bucket.1 += 1;
        }
    }
    sums.into_iter().map(|(s, c)| (c > 0).then(|| s / c as f64)).collect()
}

fn degrees(semicircles: i32) -> f64 {
    f64::from(semicircles) * 180.0 / 2_147_483_648.0
}

/// At most `ROUTE_POINTS` of the positions, first and last kept, projected
/// equirectangularly about their middle latitude and scaled so the longer
/// side is 1000; empty unless the ride moved.
fn route(records: &[Record]) -> (Vec<(f64, f64)>, (f64, f64)) {
    let positions: Vec<(f64, f64)> = records.iter().filter_map(|r| r.position).map(|(lat, lon)| (degrees(lat), degrees(lon))).collect();
    if positions.len() < 2 {
        return (Vec::new(), (0.0, 0.0));
    }
    let step = positions.len().div_ceil(ROUTE_POINTS - 1);
    let mut kept: Vec<(f64, f64)> = positions.iter().step_by(step).copied().collect();
    if kept.last() != positions.last() {
        kept.push(*positions.last().expect("two or more"));
    }
    let (lo_lat, hi_lat) = kept.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p.0), hi.max(p.0)));
    let squash = ((lo_lat + hi_lat) / 2.0).to_radians().cos();
    let projected: Vec<(f64, f64)> = kept.iter().map(|&(lat, lon)| (lon * squash, lat)).collect();
    let (lo_x, hi_x) = projected.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p.0), hi.max(p.0)));
    let (width, height) = (hi_x - lo_x, hi_lat - lo_lat);
    let longer = width.max(height);
    if longer <= 0.0 {
        return (Vec::new(), (0.0, 0.0));
    }
    let scale = 1000.0 / longer;
    let points = projected.iter().map(|&(x, y)| ((x - lo_x) * scale, (hi_lat - y) * scale)).collect();
    (points, (width * scale, height * scale))
}

impl Ride {
    pub fn of(activity: &Activity) -> Ride {
        let records = &activity.records;
        let session = activity.session.unwrap_or_default();
        if records.is_empty() {
            return Ride { start: session.start.map(unix), ..Ride::default() };
        }
        let times = times(records);
        let first_ts = records.iter().find_map(|r| r.ts);
        let last_ts = records.iter().rev().find_map(|r| r.ts);
        let power: Vec<f64> = records.iter().filter_map(|r| r.power).map(f64::from).collect();
        let heart = records.iter().filter_map(|r| r.heart).map(f64::from);
        let (route, route_size) = route(records);
        Ride {
            start: session.start.or(first_ts).map(unix),
            moving_s: session.timer_ms.map(|ms| u64::from(ms) / 1000).or_else(|| Some(u64::from(last_ts?.checked_sub(first_ts?)?))),
            distance_m: session.distance_cm.or_else(|| records.iter().rev().find_map(|r| r.distance_cm)).map(|cm| f64::from(cm) / 100.0),
            avg_power: session.avg_power.map(f64::from).or_else(|| mean(power.iter().copied())),
            normalized_power: session.normalized_power.map(f64::from).or_else(|| normalized(&power)),
            avg_heart: session.avg_heart.map(f64::from).or_else(|| mean(heart)),
            ascent_m: session.ascent_m.map(f64::from).or_else(|| ascent(records.iter().filter_map(|r| r.altitude_m))),
            power: buckets(records, &times, |r| r.power.map(f64::from)),
            heart: buckets(records, &times, |r| r.heart.map(f64::from)),
            route,
            route_size,
        }
    }

    /// The view of the ride the device lists as `id`, dated in the zone
    /// `utc_offset_min` minutes east of UTC.
    pub fn track(&self, id: &str, utc_offset_min: i64) -> Track {
        let local = self.start.map(|s| Civil::of(s + utc_offset_min * 60));
        let moving = self.moving_s.map_or("—".into(), duration);
        let distance = self.distance_m.map(|m| format!("{:.1} km", m / 1000.0));
        let climb = self.ascent_m.filter(|m| *m >= 1.0).map(|m| format!("{m:.0} m climb"));
        let subtitle = [Some(moving.clone()), distance.clone(), climb].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        let power_max = self.power.iter().flatten().fold(0.0f64, |m, v| m.max(*v));
        let power_top = power_max.max(1.0) / 0.9;
        let power_y = |v: f64| 100.0 - v / power_top * 100.0;
        let (heart_lo, heart_hi) = self.heart.iter().flatten().fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        let heart_floor = ((heart_lo - 5.0) / 10.0).floor() * 10.0;
        let heart_span = (heart_hi + 5.0 - heart_floor).max(1.0);
        let heart_y = |v: f64| 95.0 - (v - heart_floor) / heart_span * 85.0;
        let (w, h) = self.route_size;
        let end = |p: Option<&(f64, f64)>| p.copied().unwrap_or_default();
        let (start_xy, end_xy) = (end(self.route.first()), end(self.route.last()));
        Track {
            found: true,
            id: id.into(),
            title: local.as_ref().map_or("Ride".into(), Civil::title),
            subtitle,
            date: local.as_ref().map_or("Unknown".into(), Civil::date),
            start: local.as_ref().map_or("Unknown".into(), Civil::clock),
            moving,
            distance: distance.unwrap_or_else(|| "Not recorded".into()),
            average_power: measured(self.avg_power, "W"),
            normalized_power: measured(self.normalized_power, "W"),
            average_heart: measured(self.avg_heart, "bpm"),
            climb: measured(self.ascent_m, "m"),
            power: !self.power.is_empty(),
            power_line: line(&self.power, power_y),
            power_area: area(&self.power, power_y),
            power_max: if self.power.is_empty() { String::new() } else { format!("{power_max:.0} W") },
            power_average_y: self.avg_power.map_or(100.0, |p| round1(power_y(p).clamp(0.0, 100.0))),
            heart: !self.heart.is_empty(),
            heart_line: line(&self.heart, heart_y),
            heart_max: if self.heart.is_empty() { String::new() } else { format!("{heart_hi:.0} bpm") },
            route: !self.route.is_empty(),
            route_line: points(&self.route),
            route_box: if self.route.is_empty() {
                String::new()
            } else {
                format!("{} {} {:.0} {:.0}", -ROUTE_PAD, -ROUTE_PAD, w + 2.0 * ROUTE_PAD, h + 2.0 * ROUTE_PAD)
            },
            start_x: round1(start_xy.0),
            start_y: round1(start_xy.1),
            end_x: round1(end_xy.0),
            end_y: round1(end_xy.1),
        }
    }
}

/// No ride kept on the phone yet.
pub fn none() -> Track {
    Track {
        found: false,
        id: String::new(),
        title: String::new(),
        subtitle: String::new(),
        date: String::new(),
        start: String::new(),
        moving: String::new(),
        distance: String::new(),
        average_power: String::new(),
        normalized_power: String::new(),
        average_heart: String::new(),
        climb: String::new(),
        power: false,
        power_line: String::new(),
        power_area: String::new(),
        power_max: String::new(),
        power_average_y: 100.0,
        heart: false,
        heart_line: String::new(),
        heart_max: String::new(),
        route: false,
        route_line: String::new(),
        route_box: String::new(),
        start_x: 0.0,
        start_y: 0.0,
        end_x: 0.0,
        end_y: 0.0,
    }
}

fn unix(fit_s: u32) -> i64 {
    i64::from(fit_s) + FIT_EPOCH_UNIX_S
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn x_of(i: usize, n: usize) -> f64 {
    if n < 2 {
        500.0
    } else {
        i as f64 * 1000.0 / (n - 1) as f64
    }
}

/// Runs of consecutive measured buckets, as (index, value).
fn runs(series: &[Option<f64>]) -> Vec<Vec<(usize, f64)>> {
    let mut runs: Vec<Vec<(usize, f64)>> = Vec::new();
    let mut open = false;
    for (i, v) in series.iter().enumerate() {
        match (v, open) {
            (Some(v), true) => runs.last_mut().expect("open").push((i, *v)),
            (Some(v), false) => runs.push(vec![(i, *v)]),
            (None, _) => {}
        }
        open = v.is_some();
    }
    runs
}

/// The series as a line, broken where it measured nothing.
fn line(series: &[Option<f64>], y: impl Fn(f64) -> f64) -> String {
    let n = series.len();
    runs(series)
        .iter()
        .map(|run| {
            let mut d = String::new();
            for (k, (i, v)) in run.iter().enumerate() {
                d.push_str(&format!("{}{:.0} {:.1}", if k == 0 { "M" } else { " L" }, x_of(*i, n), y(*v)));
            }
            if run.len() == 1 {
                d.push_str(&format!(" L{:.0} {:.1}", x_of(run[0].0, n), y(run[0].1)));
            }
            d
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The series filled down to the axis, one shape per run.
fn area(series: &[Option<f64>], y: impl Fn(f64) -> f64) -> String {
    let n = series.len();
    runs(series)
        .iter()
        .map(|run| {
            let (first, last) = (x_of(run[0].0, n), x_of(run[run.len() - 1].0, n));
            let top: String = run.iter().map(|(i, v)| format!(" L{:.0} {:.1}", x_of(*i, n), y(*v))).collect();
            format!("M{first:.0} 100{top} L{last:.0} 100 Z")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn points(route: &[(f64, f64)]) -> String {
    route.iter().enumerate().map(|(k, (x, y))| format!("{}{x:.0} {y:.0}", if k == 0 { "M" } else { "L" })).collect::<Vec<_>>().join(" ")
}
