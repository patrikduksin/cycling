//! The bike computer's HTTP replies, as the phone shows them. The device
//! serves `apps/vana/src/app/phone.rs`'s routes over the L2CAP channel; the
//! Swift module hands back each response whole, and this module reads its
//! status, its body and the JSON in it, then words it for the view.

use crate::shapes::{Profile, Ride, Rides, Today};
use serde::Deserialize;

/// An HTTP response the device sent: its status and its body, cut to its
/// `Content-Length` when it names one.
pub struct Reply<'a> {
    pub status: u16,
    pub body: &'a str,
    length: Option<usize>,
}

pub fn response(raw: &str) -> Result<Reply<'_>, String> {
    let (head, body) = raw.split_once("\r\n\r\n").ok_or("the bike computer sent no complete reply")?;
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or("the bike computer sent no HTTP status")?;
    let length = lines.find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().ok())?
    });
    Ok(Reply { status, body, length })
}

/// Why the device refused, in the words the phone shows.
pub fn refusal(status: u16) -> String {
    match status {
        409 => "Bike computer is busy".into(),
        s => format!("the bike computer answered {s}"),
    }
}

fn success(raw: &str) -> Result<Reply<'_>, String> {
    let r = response(raw)?;
    if (200..300).contains(&r.status) { Ok(r) } else { Err(refusal(r.status)) }
}

/// The body of a 2xx response, or why there is none.
pub fn body(raw: &str) -> Result<&str, String> {
    success(raw)?.whole()
}

impl<'a> Reply<'a> {
    pub(crate) fn whole(&self) -> Result<&'a str, String> {
        match self.length {
            Some(n) => self.body.get(..n).ok_or_else(|| "the bike computer's reply was cut short".into()),
            None => Ok(self.body),
        }
    }

    /// The `error` word of a refusal's JSON body, or `""`.
    pub(crate) fn error(&self) -> String {
        #[derive(Deserialize)]
        struct Refused {
            error: String,
        }
        self.whole().ok().and_then(|b| serde_json::from_str::<Refused>(b).ok()).map(|r| r.error).unwrap_or_default()
    }
}

/// A download the Swift module wrote to a file: `head` is the response
/// without its body, `bytes` what reached the file.
pub fn saved(head: &str, bytes: u64) -> Result<(), String> {
    match success(head)?.length {
        Some(n) if n as u64 != bytes => Err("the download was cut short".into()),
        _ => Ok(()),
    }
}

#[derive(Deserialize)]
struct Activities {
    indexing: bool,
    activities: Vec<Activity>,
}

#[derive(Deserialize)]
struct Activity {
    id: String,
    ride: u32,
    start: Option<i64>,
    duration_s: u64,
    distance_m: Option<u64>,
    gps: bool,
    power: bool,
    heart: bool,
    // An older firmware sends none of these.
    #[serde(default)]
    avg_power: Option<f64>,
    #[serde(default)]
    np: Option<f64>,
    #[serde(default)]
    avg_hr: Option<f64>,
    #[serde(default)]
    ascent_m: Option<f64>,
}

#[derive(Deserialize)]
struct Workouts {
    store: String,
    workout: Option<Workout>,
}

#[derive(Deserialize)]
struct Workout {
    name: String,
    minutes: u32,
    steps: u32,
}

pub fn json<'a, T: Deserialize<'a>>(body: &'a str) -> Result<T, String> {
    serde_json::from_str(body).map_err(|e| format!("the bike computer's reply did not read: {e}"))
}

/// `GET /api/activities`, newest first as the device lists them; dates in
/// the zone `utc_offset_min` minutes east of UTC.
pub fn rides(body: &str, utc_offset_min: i64) -> Result<Rides, String> {
    let a: Activities = json(body)?;
    Ok(Rides { indexing: a.indexing, rides: a.activities.into_iter().map(|r| ride(r, utc_offset_min)).collect() })
}

fn ride(r: Activity, utc_offset_min: i64) -> Ride {
    let local = r.start.map(|s| Civil::of(s + utc_offset_min * 60));
    let distance = r.distance_m.map(|m| format!("{:.1} km", m as f64 / 1000.0));
    let recorded: Vec<&str> =
        [(r.gps, "GPS"), (r.power, "Power"), (r.heart, "Heart rate")].into_iter().filter(|(on, _)| *on).map(|(_, name)| name).collect();
    Ride {
        title: local.as_ref().map_or(format!("Ride {}", r.ride), Civil::title),
        subtitle: match &distance {
            Some(km) => format!("{} · {km}", duration(r.duration_s)),
            None => duration(r.duration_s),
        },
        date: local.as_ref().map_or("Unknown".into(), Civil::date),
        start: local.as_ref().map_or("Unknown".into(), Civil::clock),
        moving: duration(r.duration_s),
        distance: distance.unwrap_or_else(|| "Not recorded".into()),
        speed: average_speed(r.distance_m, r.duration_s).unwrap_or_else(|| "Not recorded".into()),
        average_power: measured(r.avg_power, "W"),
        normalized_power: measured(r.np, "W"),
        average_heart: measured(r.avg_hr, "bpm"),
        climb: measured(r.ascent_m, "m"),
        recorded: if recorded.is_empty() { "Time only".into() } else { recorded.join(", ") },
        file: match &local {
            Some(c) => format!("vana-{:04}-{:02}-{:02}-{}-ride{}.fit", c.year, c.month, c.day, c.clock().replace(':', ""), r.ride),
            None => format!("vana-ride{}.fit", r.ride),
        },
        id: r.id,
        power: r.power,
        heart: r.heart,
        phone: false,
    }
}

/// A ride kept only on the phone, by the name it is kept under: its
/// numbers and charts come from its file, on the ride's page.
pub fn phone_ride(name: &str, utc_offset_min: i64) -> Ride {
    let (start, number) = crate::sync::order(name);
    let local = start.map(|s| Civil::of(s + utc_offset_min * 60));
    let unknown = || "—".to_string();
    Ride {
        id: crate::sync::phone_id(name),
        title: local.as_ref().map_or(format!("Ride {number}"), Civil::title),
        subtitle: "On phone".into(),
        power: false,
        heart: false,
        date: local.as_ref().map_or("Unknown".into(), Civil::date),
        start: local.as_ref().map_or("Unknown".into(), Civil::clock),
        moving: unknown(),
        distance: unknown(),
        speed: unknown(),
        average_power: unknown(),
        normalized_power: unknown(),
        average_heart: unknown(),
        climb: unknown(),
        recorded: unknown(),
        file: match &local {
            Some(c) => format!("vana-{:04}-{:02}-{:02}-{}-ride{number}.fit", c.year, c.month, c.day, c.clock().replace(':', "")),
            None => format!("vana-ride{number}.fit"),
        },
        phone: true,
    }
}

/// A whole number and its unit, or a dash for one the ride did not measure.
pub(crate) fn measured(value: Option<f64>, unit: &str) -> String {
    value.map_or("—".into(), |v| format!("{v:.0} {unit}"))
}

/// `DELETE /api/activities/{id}`: the device hid the ride, or why not.
pub fn hidden(raw: &str) -> Result<(), String> {
    let r = response(raw)?;
    if (200..300).contains(&r.status) {
        return Ok(());
    }
    Err(match (r.status, r.error().as_str()) {
        (404, _) => "The bike computer no longer has this ride.".into(),
        (405, _) => "This bike computer's firmware can't delete rides".into(),
        (409, "busy") => "The bike computer is still deleting another ride. Try again in a moment.".into(),
        (409, "ride") => "The bike computer is recording a ride. Delete this one after the ride.".into(),
        (409, "unsaved") => "This ride hasn't synced yet. Sync it, then delete it.".into(),
        (503, _) => "The bike computer is still looking for rides. Try again in a moment.".into(),
        (s, _) => refusal(s),
    })
}

#[derive(Deserialize)]
struct Rider {
    #[serde(default)]
    age: Option<f64>,
    #[serde(default)]
    weight_kg: Option<f64>,
    #[serde(default)]
    ftp: Option<f64>,
    #[serde(default)]
    lthr: Option<f64>,
    #[serde(default)]
    max_hr: Option<f64>,
}

const OLD_PROFILE: &str = "Update the bike computer to edit the profile here.";

fn number(v: Option<f64>) -> String {
    v.map_or_else(String::new, |v| if v.fract() == 0.0 { format!("{v:.0}") } else { v.to_string() })
}

fn rider(body: &str) -> Result<Profile, String> {
    let p: Rider = json(body)?;
    Ok(Profile {
        known: true,
        age: number(p.age),
        weight: number(p.weight_kg),
        ftp: number(p.ftp),
        lthr: measured(p.lthr, "bpm"),
        max_hr: measured(p.max_hr, "bpm"),
    })
}

/// `GET /api/profile`; a firmware without the route has no profile to show.
pub fn profile(raw: &str) -> Result<Profile, String> {
    let r = response(raw)?;
    match r.status {
        404 | 405 => Ok(Profile {
            known: false,
            age: String::new(),
            weight: String::new(),
            ftp: String::new(),
            lthr: "—".into(),
            max_hr: "—".into(),
        }),
        200..=299 => rider(r.whole()?),
        s => Err(refusal(s)),
    }
}

/// `PUT /api/profile`'s reply: the profile as the device kept it.
pub fn saved_profile(raw: &str) -> Result<Profile, String> {
    let r = response(raw)?;
    match r.status {
        200..=299 => rider(r.whole()?),
        400 => Err("Age must be 10 to 99, weight 30 to 200 kg and FTP 50 to 600 W.".into()),
        404 | 405 => Err(OLD_PROFILE.into()),
        s => Err(refusal(s)),
    }
}

/// The `PUT /api/profile` path for the fields the rider filled in; an empty one stays as it is.
pub fn profile_path(age: &str, weight: &str, ftp: &str) -> Result<String, String> {
    let mut query = Vec::new();
    for (name, value) in [("age", age), ("weight_kg", weight), ("ftp", ftp)] {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let n: u32 = value.parse().map_err(|_| "Enter whole numbers.".to_string())?;
        query.push(format!("{name}={n}"));
    }
    if query.is_empty() {
        return Err("Nothing to save.".into());
    }
    Ok(format!("/api/profile?{}", query.join("&")))
}

/// Distance over moving time, in km/h.
pub fn average_speed(distance_m: Option<u64>, moving_s: u64) -> Option<String> {
    let m = distance_m?;
    (moving_s > 0).then(|| format!("{:.1} km/h", m as f64 / moving_s as f64 * 3.6))
}

/// `GET /api/workouts`.
pub fn today(body: &str) -> Result<Today, String> {
    let w: Workouts = json(body)?;
    if w.store != "ok" {
        return Err(format!("today's workout did not read ({})", w.store));
    }
    Ok(match w.workout {
        Some(w) => Today {
            planned: true,
            detail: format!("{} min · {} {}", w.minutes, w.steps, if w.steps == 1 { "step" } else { "steps" }),
            name: w.name,
        },
        None => Today { planned: false, name: "No workout today".into(), detail: String::new() },
    })
}

pub(crate) fn duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A local time in Unix seconds, as a calendar reads it.
pub(crate) struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    weekday: usize,
    secs: i64,
}

impl Civil {
    /// Howard Hinnant's `civil_from_days`.
    pub fn of(local: i64) -> Civil {
        let (days, secs) = (local.div_euclid(86_400), local.rem_euclid(86_400));
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = yoe + era * 400 + i64::from(month <= 2);
        Civil { year, month, day, weekday: days.rem_euclid(7) as usize, secs }
    }

    pub fn weekday(&self) -> &'static str {
        ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][self.weekday]
    }

    pub fn month_name(&self) -> &'static str {
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][self.month as usize - 1]
    }

    pub fn clock(&self) -> String {
        format!("{:02}:{:02}", self.secs / 3600, self.secs / 60 % 60)
    }

    /// A ride's title: `Tue 24 Nov, 07:12`.
    pub fn title(&self) -> String {
        format!("{} {} {}, {}", self.weekday(), self.day, self.month_name(), self.clock())
    }

    /// `Tue 24 Nov 2026`.
    pub fn date(&self) -> String {
        format!("{} {} {} {}", self.weekday(), self.day, self.month_name(), self.year)
    }
}
