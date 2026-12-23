//! The routes on the bike computer: `/api/courses`, the library of up to
//! five courses it keeps (`apps/vana/src/app/phone/courses.rs`). A GPX file
//! the rider picked goes up whole, as one request's body in one exchange:
//! the module writes it a frame per SDU as the channel's credits allow, and
//! the device reads it in bounded pieces as it parses, so nothing waits on
//! the whole file but the reply.

use crate::device::{json, refusal, response};
use crate::shapes::{ContractValue, Outcome as Done, Route, RouteAdd, Routes};
use crate::{arg, pass, Vana};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, Outcome, Value};
use serde::Deserialize;
use serde_json::json as object;

/// The largest GPX file the phone sends.
pub const MOST_BYTES: usize = 4 << 20;
/// The slowest the channel carries an upload, in bytes a second: a file's
/// exchange may take this long on top of `ANSWER_MS`.
const SLOWEST_BPS: usize = 8_000;
const ANSWER_MS: usize = 30_000;

pub const NOT_CONNECTED: &str = "Connect to VANA to manage routes.";
const OLD: &str = "Update the bike computer to manage routes here.";

#[derive(Deserialize)]
struct Library {
    store: String,
    max: u32,
    courses: Vec<Course>,
}

#[derive(Deserialize)]
struct Course {
    id: u32,
    name: String,
    distance_m: u64,
    ascent_m: u64,
    source: String,
    active: bool,
}

#[derive(Deserialize)]
struct Added {
    name: String,
}

/// Where an Add GPX stands: the picked file is read, then sent.
pub(crate) enum Adding {
    Reading { name: String, replace: Option<u32> },
    Sending { replace: bool },
}

fn source(word: &str) -> String {
    match word {
        "gpx" => "GPX".into(),
        "strava-route" => "Strava route".into(),
        "strava-segment" => "Strava segment".into(),
        other => other.into(),
    }
}

fn route(c: Course) -> Route {
    Route {
        id: f64::from(c.id),
        name: c.name,
        distance: format!("{:.1} km", c.distance_m as f64 / 1000.0),
        ascent: format!("{} m", c.ascent_m),
        source: source(&c.source),
        active: c.active,
    }
}

/// What the routes say while the card's list is not read.
fn store_note(store: &str) -> String {
    match store {
        "kept" => String::new(),
        "reading" => "The bike computer is still reading its card. Try again in a moment.".into(),
        "unavailable" => "The bike computer's card is unavailable.".into(),
        "damaged" => "The bike computer's route list didn't read.".into(),
        "foreign" => "The bike computer's routes are from another firmware version.".into(),
        other => format!("The bike computer's routes are unavailable ({other})."),
    }
}

fn unknown() -> Routes {
    Routes { known: false, ready: false, full: false, summary: String::new(), note: OLD.into(), routes: Vec::new() }
}

/// `GET /api/courses`, oldest first; a firmware without the route has none to show.
pub fn library(raw: &str) -> Result<Routes, String> {
    let r = response(raw)?;
    match r.status {
        200..=299 => {}
        404 | 405 => return Ok(unknown()),
        s => return Err(refused(s, &r.error(), false)),
    }
    let l: Library = json(r.whole()?)?;
    let count = l.courses.len() as u32;
    Ok(Routes {
        known: true,
        ready: l.store == "kept",
        full: count >= l.max,
        summary: format!("{count} of {}", l.max),
        note: store_note(&l.store),
        routes: l.courses.into_iter().map(route).collect(),
    })
}

/// Why the device refused a route, in the words the phone shows.
fn refused(status: u16, error: &str, replacing: bool) -> String {
    match (status, error) {
        (400, "empty") => "This file is empty.".into(),
        (400, _) => "The bike computer refused this file.".into(),
        (404, _) if replacing => "The bike computer no longer has the route to replace.".into(),
        (404 | 405, _) => OLD.into(),
        (422, _) => "This file has no track the bike computer can follow.".into(),
        (507, _) => "The bike computer's card is full.".into(),
        (503, "ride") => "The bike computer is recording a ride. Manage routes after the ride.".into(),
        (503, "memory") => "The bike computer can't take a route right now. Try again in a moment.".into(),
        (503, "foreign") => "The bike computer's routes are from another firmware version.".into(),
        (503, _) => "The bike computer's card is unavailable.".into(),
        (s, _) => refusal(s),
    }
}

/// The name a picked file's route goes up under: its name without `.gpx`.
pub fn gpx_name(file: &str) -> Result<String, String> {
    let file = file.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = match file.len().checked_sub(4).filter(|&at| file.is_char_boundary(at)) {
        Some(at) if file[at..].eq_ignore_ascii_case(".gpx") => file[..at].trim(),
        _ => return Err("Choose a GPX file.".into()),
    };
    Ok(if stem.is_empty() { "Route".into() } else { stem.into() })
}

/// A file the device can be sent.
pub fn sendable(gpx: &[u8]) -> Result<(), String> {
    match gpx.len() {
        0 => Err("This file is empty.".into()),
        n if n > MOST_BYTES => Err("This GPX file is over 4 MB. Choose a smaller one.".into()),
        _ => Ok(()),
    }
}

/// `PUT /api/courses`'s path for a picked file: `name` percent-encoded, and the route it replaces.
pub fn upload_path(name: &str, replace: Option<u32>) -> String {
    course_path(name, "gpx", replace)
}

/// `PUT /api/courses`'s path for a route from `source` (`gpx`, `strava-route`, `strava-segment`).
pub fn course_path(name: &str, source: &str, replace: Option<u32>) -> String {
    let mut path = String::from("/api/courses?name=");
    for b in name.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => path.push(b as char),
            b => path.push_str(&format!("%{b:02X}")),
        }
    }
    path.push_str("&source=");
    path.push_str(source);
    if let Some(id) = replace {
        path.push_str(&format!("&replace={id}"));
    }
    path
}

/// How long a file's exchange may take: the channel at its slowest, and the device's answer.
pub fn upload_timeout_ms(bytes: usize) -> u32 {
    u32::try_from(ANSWER_MS + bytes * 1000 / SLOWEST_BPS).unwrap_or(u32::MAX)
}

/// `PUT /api/courses`'s reply: the route kept, or a full library to choose a route to replace from.
pub fn added(raw: &str, replacing: bool) -> Result<RouteAdd, String> {
    let r = response(raw)?;
    match (r.status, r.error().as_str()) {
        (200..=299, _) => {
            let a: Added = json(r.whole()?)?;
            Ok(RouteAdd { ok: true, full: false, text: format!("Added {}", a.name) })
        }
        (409, "library_full") => Ok(RouteAdd { ok: false, full: true, text: "The bike computer is full. Choose a route to replace.".into() }),
        (s, error) => Err(refused(s, error, replacing)),
    }
}

/// `DELETE /api/courses/<id>`'s reply.
pub fn removed(raw: &str) -> Result<Done, String> {
    let r = response(raw)?;
    match (r.status, r.error().as_str()) {
        (200..=299, _) => Ok(Done { ok: true, text: "Deleted the route".into() }),
        (404, _) => Err("The bike computer no longer has this route.".into()),
        (s, error) => Err(refused(s, error, false)),
    }
}

fn unavailable(why: impl Into<String>) -> DataError {
    DataError::Unavailable(why.into())
}

impl Vana {
    /// `addRoute(path, fileName, replace)`: read the picked file, then send it;
    /// `replace` is the id of the route it replaces, 0 for none.
    pub(crate) fn add_route(&mut self, args: &[Value]) -> Result<Answer, DataError> {
        let name = gpx_name(&arg(args, 1)).map_err(unavailable)?;
        if self.companion.link.channel().is_none() {
            return Err(unavailable(NOT_CONNECTED));
        }
        let replace = args.get(2).and_then(Value::as_number).filter(|n| *n >= 1.0).map(|n| n as u32);
        self.adding = Some(Adding::Reading { name, replace });
        Ok(pass::storage("fs.readFile", object!({ "path": arg(args, 0) })))
    }

    pub(crate) fn route_added(&mut self, outcome: Outcome) -> Result<Answer, DataError> {
        match self.adding.take() {
            Some(Adding::Reading { name, replace }) => {
                let read = |why: String| unavailable(format!("This phone could not read the file ({why})."));
                let v = pass::storage_reply(outcome).map_err(read)?;
                let gpx = B64.decode(v["base64"].as_str().unwrap_or_default()).map_err(|e| read(e.to_string()))?;
                sendable(&gpx).map_err(unavailable)?;
                let path = upload_path(&name, replace);
                let put = self.exchange("PUT", &path, &gpx, 0, upload_timeout_ms(gpx.len())).map_err(|_| unavailable(NOT_CONNECTED))?;
                self.log.note(self.now_ms, format!("send a route, {} bytes", gpx.len()));
                self.adding = Some(Adding::Sending { replace: replace.is_some() });
                Ok(put)
            }
            Some(Adding::Sending { replace }) => {
                let raw = self.raw(outcome).map_err(|why| unavailable(format!("The route didn't reach the bike computer ({why}).")))?;
                added(&raw, replace).map(|a| Answer::Now(a.to_value())).map_err(unavailable)
            }
            None => Err(unavailable("the route's upload lost its place")),
        }
    }

    /// `routes()` and `dropRoute(id)`.
    pub(crate) fn ask_routes(&mut self, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let (method, path) = match source {
            "routes" => ("GET", "/api/courses".to_string()),
            _ => ("DELETE", format!("/api/courses/{}", args.first().and_then(Value::as_number).unwrap_or_default() as u32)),
        };
        self.exchange(method, &path, &[], 0, 15_000).map_err(|_| unavailable(NOT_CONNECTED))
    }

    pub(crate) fn routes_answered(&mut self, source: &str, outcome: Outcome) -> Result<Answer, DataError> {
        let raw = self.raw(outcome).map_err(unavailable)?;
        let value = match source {
            "routes" => library(&raw).map_err(unavailable)?.to_value(),
            _ => removed(&raw).map_err(unavailable)?.to_value(),
        };
        Ok(Answer::Now(value))
    }
}
