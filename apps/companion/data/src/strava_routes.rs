//! Starred routes and segments from Strava, sent to the bike computer's
//! course library. The lists are kept in a file on the phone and read from
//! Strava only when the rider pulls to refresh the Routes screen, or the
//! first time it opens with none. A route goes up as Strava's own GPX, a
//! segment as a GPX drawn from its streams. Every Strava request here is a
//! read within the book's read budget: a refresh is two, or up to six for a
//! rider with many routes, a send one or two.
//! A segment's details are fetched once, the first time it is sent, and kept
//! for the segment prompts to come.

use crate::pass::{missing, storage, storage_reply};
use crate::routes::{added, course_path, upload_timeout_ms, MOST_BYTES};
use crate::shapes::{ContractValue, StravaItem, StravaLibrary};
use crate::strava::{Book, Tokens, API};
use crate::strava_pass::{post_form, ENDED};
use crate::{arg, Record, Vana};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, Outcome, Request, Value};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write;

pub const CACHE: &str = "app:/data/strava-routes.json";
const CACHE_VERSION: u8 = 1;
/// The most starred segments the phone lists.
pub const MOST_SEGMENTS: usize = 100;
const PER_PAGE: u32 = 200;
/// Pages of the athlete's routes a refresh reads for the starred ones,
/// while each comes back full and the read budget lasts.
const ROUTE_PAGES: u32 = 5;
const TIMEOUT_MS: u32 = 15_000;
const GPX_TIMEOUT_MS: u32 = 30_000;
/// Bytes of a course name the bike computer keeps (`vana_domain::ride::course::NAME`).
const KEPT_NAME: usize = 24;

pub const BUSY: &str = "Strava is busy, try again in a few minutes.";
pub const NOT_CONNECTED: &str = "Connect to VANA to send routes.";
pub const NO_STRAVA: &str = "Connect Strava on the Device tab to see your starred routes.";
const UNREACHABLE: &str = "Strava could not be reached. Try again.";
const FORBIDDEN: &str = "Strava no longer lets VANA read your routes. Connect again and allow it.";
pub const NO_PATH: &str = "Strava has no path for this segment.";
const EMPTY_ROUTE: &str = "Strava sent an empty route.";
const BIG_ROUTE: &str = "This route is over 4 MB, more than the bike computer takes.";

/// What the phone keeps of the rider's starred routes and segments.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Cache {
    pub version: u8,
    /// The athlete the lists are for.
    pub athlete: Option<u64>,
    /// A refresh read the lists, even empty ones.
    pub fetched: bool,
    pub routes: Vec<StarredRoute>,
    pub segments: Vec<StarredSegment>,
    /// `GET /segments/{id}`'s facts, by id, once the segment was sent.
    #[serde(default)]
    pub details: BTreeMap<String, Detail>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct StarredRoute {
    pub id: String,
    pub name: String,
    pub distance_m: f64,
    pub elevation_gain_m: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct StarredSegment {
    pub id: String,
    pub name: String,
    pub distance_m: f64,
    pub average_grade: f64,
    pub elevation_high: f64,
    pub elevation_low: f64,
    pub start: Option<[f64; 2]>,
    pub end: Option<[f64; 2]>,
    /// The PR effort's elapsed seconds, when the list named it.
    pub pr_s: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Detail {
    /// `athlete_segment_stats.pr_elapsed_time`.
    pub pr_s: Option<u32>,
    pub distance_m: f64,
    pub average_grade: f64,
    pub start: Option<[f64; 2]>,
    pub end: Option<[f64; 2]>,
}

impl Cache {
    fn read(bytes: &[u8]) -> Option<Cache> {
        serde_json::from_slice::<Cache>(bytes).ok().filter(|c| c.version == CACHE_VERSION)
    }

    fn bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("the cache serializes")
    }

    fn view(&self) -> StravaLibrary {
        let routes = self.routes.iter().map(|r| StravaItem {
            id: r.id.clone(),
            name: r.name.clone(),
            kept: kept_name(&r.name),
            detail: format!("{} · {:.0} m climb", km(r.distance_m), r.elevation_gain_m),
            pr: String::new(),
        });
        let segments = self.segments.iter().map(|s| {
            let detail = self.details.get(&s.id);
            let pr_s = detail.and_then(|d| d.pr_s).or(s.pr_s);
            StravaItem {
                id: s.id.clone(),
                name: s.name.clone(),
                kept: kept_name(&s.name),
                detail: format!("{} · {:.1}% average", km(s.distance_m), s.average_grade),
                pr: pr_s.map(|s| format!("PR {}", clock(s))).unwrap_or_default(),
            }
        });
        StravaLibrary { fetched: self.fetched, routes: routes.collect(), segments: segments.collect() }
    }
}

fn km(m: f64) -> String {
    format!("{:.1} km", m / 1000.0)
}

/// `12:34`, or `1:02:03` past an hour.
pub fn clock(s: u32) -> String {
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// The name the bike computer keeps for a GPX named `name`: its course name
/// rule (`Course::set_name`) after its GPX reader, which skips entities, so
/// an escaped `&`, `<` or `>` leaves nothing.
pub fn kept_name(name: &str) -> String {
    let mut raw: Vec<u8> = Vec::new();
    for byte in name.bytes().filter(|b| !matches!(b, b'&' | b'<' | b'>')) {
        let byte = byte.to_ascii_uppercase();
        let blank = matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
        if (blank && raw.is_empty()) || raw.len() == KEPT_NAME {
            continue;
        }
        if blank || byte.is_ascii_uppercase() || byte.is_ascii_digit() || b"-._'".contains(&byte) {
            raw.push(if blank { b' ' } else { byte });
        }
    }
    let mut kept = String::new();
    for byte in raw {
        if !(byte == b' ' && (kept.is_empty() || kept.ends_with(' '))) {
            kept.push(byte as char);
        }
    }
    kept.trim_end().to_string()
}

fn id_of(v: &Json) -> Option<String> {
    v["id_str"].as_str().map(str::to_string).or_else(|| v["id"].as_u64().map(|n| n.to_string()))
}

fn name_of(v: &Json, none: &str) -> String {
    v["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(none).to_string()
}

fn latlng(v: &Json) -> Option<[f64; 2]> {
    match v.as_array()?.as_slice() {
        [lat, lon] => Some([lat.as_f64()?, lon.as_f64()?]),
        _ => None,
    }
}

fn number(v: &Json) -> f64 {
    v.as_f64().unwrap_or_default()
}

fn seconds(v: &Json) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn list(body: &[u8], what: &str) -> Result<Vec<Json>, String> {
    serde_json::from_slice(body).map_err(|_| format!("Strava's {what} didn't read."))
}

/// A page of `GET /athletes/{id}/routes`: the starred ones, and how many
/// routes the page held.
pub fn starred_routes(body: &[u8]) -> Result<(Vec<StarredRoute>, usize), String> {
    let routes = list(body, "routes")?;
    let starred = routes.iter().filter(|r| r["starred"].as_bool() == Some(true));
    let starred = starred
        .filter_map(|r| {
            Some(StarredRoute {
                id: id_of(r)?,
                name: name_of(r, "Route"),
                distance_m: number(&r["distance"]),
                elevation_gain_m: number(&r["elevation_gain"]),
            })
        })
        .collect();
    Ok((starred, routes.len()))
}

/// `GET /segments/starred`: the first hundred.
pub fn starred_segments(body: &[u8]) -> Result<Vec<StarredSegment>, String> {
    let segments = list(body, "segments")?;
    Ok(segments
        .iter()
        .filter_map(|s| {
            Some(StarredSegment {
                id: id_of(s)?,
                name: name_of(s, "Segment"),
                distance_m: number(&s["distance"]),
                average_grade: number(&s["average_grade"]),
                elevation_high: number(&s["elevation_high"]),
                elevation_low: number(&s["elevation_low"]),
                start: latlng(&s["start_latlng"]),
                end: latlng(&s["end_latlng"]),
                pr_s: seconds(&s["athlete_pr_effort"]["elapsed_time"]).or_else(|| seconds(&s["pr_time"])),
            })
        })
        .take(MOST_SEGMENTS)
        .collect())
}

/// `GET /segments/{id}`.
pub fn detail(body: &[u8]) -> Result<Detail, String> {
    let v: Json = serde_json::from_slice(body).map_err(|_| "Strava's segment didn't read.".to_string())?;
    Ok(Detail {
        pr_s: seconds(&v["athlete_segment_stats"]["pr_elapsed_time"]),
        distance_m: number(&v["distance"]),
        average_grade: number(&v["average_grade"]),
        start: latlng(&v["start_latlng"]),
        end: latlng(&v["end_latlng"]),
    })
}

/// A point of a segment's path: latitude and longitude, and its altitude when Strava had one.
pub type Point = ([f64; 2], Option<f64>);

/// `GET /segments/{id}/streams?keys=latlng,altitude,distance`: keyed by
/// type, or, as without `key_by_type`, a list of typed streams.
pub fn streams(body: &[u8]) -> Result<Vec<Point>, String> {
    let v: Json = serde_json::from_slice(body).map_err(|_| "Strava's segment path didn't read.".to_string())?;
    let stream = |kind: &str| -> Option<&Vec<Json>> {
        match &v {
            Json::Array(streams) => streams.iter().find(|s| s["type"] == kind)?["data"].as_array(),
            _ => v[kind]["data"].as_array(),
        }
    };
    let altitude = stream("altitude");
    let points = stream("latlng").into_iter().flatten().enumerate();
    Ok(points.filter_map(|(i, p)| Some((latlng(p)?, altitude.and_then(|a| a.get(i)?.as_f64())))).collect())
}

/// Text fit for an XML element: `&`, `<` and `>` escaped, and the control
/// characters XML 1.0 has no place for left out.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// A GPX 1.1 track of a segment's path, named for it.
pub fn segment_gpx(name: &str, points: &[Point]) -> Result<Vec<u8>, String> {
    let real = |&&([lat, lon], _): &&Point| lat.is_finite() && lon.is_finite() && lat.abs() <= 90.0 && lon.abs() <= 180.0;
    let points: Vec<&Point> = points.iter().filter(real).collect();
    if points.len() < 2 {
        return Err(NO_PATH.into());
    }
    let mut gpx = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    gpx.push_str("<gpx version=\"1.1\" creator=\"VANA\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n");
    let _ = writeln!(gpx, "<trk><name>{}</name><trkseg>", escape(name));
    for ([lat, lon], ele) in points {
        let _ = write!(gpx, "<trkpt lat=\"{lat:.7}\" lon=\"{lon:.7}\">");
        if let Some(ele) = ele.filter(|e| e.is_finite()) {
            let _ = write!(gpx, "<ele>{ele:.1}</ele>");
        }
        gpx.push_str("</trkpt>\n");
    }
    gpx.push_str("</trkseg></trk>\n</gpx>\n");
    Ok(gpx.into_bytes())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Route,
    Segment,
}

impl Kind {
    fn source(self) -> &'static str {
        match self {
            Kind::Route => "strava-route",
            Kind::Segment => "strava-segment",
        }
    }

    fn gone(self) -> &'static str {
        match self {
            Kind::Route => "Strava no longer has this route.",
            Kind::Segment => "Strava no longer has this segment.",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Call {
    /// The athlete's routes, this page of them.
    Routes(u32),
    Segments,
    Detail,
    Streams,
    Export,
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    /// The sync manifest, whose book holds Strava's budget.
    Manifest,
    Cache,
    Token,
    Get(Call),
    /// The cache file, when the run changed it.
    Save,
    /// `PUT /api/courses`.
    Device,
}

enum Want {
    View,
    Refresh,
    Send { kind: Kind, id: String, name: String, replace: Option<u32> },
}

struct Run {
    want: Want,
    steps: VecDeque<Step>,
    at: Option<Step>,
    /// The token was refreshed in this run.
    refreshed: bool,
    /// A request Strava refused with 401 was asked again.
    retried: bool,
    dirty: bool,
    routes: Option<Vec<StarredRoute>>,
}

impl Run {
    fn new(want: Want, steps: impl IntoIterator<Item = Step>) -> Run {
        Run { want, steps: steps.into_iter().collect(), at: None, refreshed: false, retried: false, dirty: false, routes: None }
    }
}

/// The phone's side of the Strava lists.
#[derive(Default)]
pub(crate) struct Shelf {
    cache: Option<Cache>,
    runs: HashMap<String, Run>,
    /// The last route's GPX, by `kind:id`: sent again in place of the route
    /// the rider chooses when the library is full, with no new request to Strava.
    gpx: Option<(String, Vec<u8>)>,
    /// Strava's budget while the sync manifest does not read.
    spare: Book,
}

fn unavailable(why: impl Into<String>) -> DataError {
    DataError::Unavailable(why.into())
}

fn key(kind: Kind, id: &str) -> String {
    format!("{}:{id}", kind.source())
}

impl Vana {
    fn book(&mut self) -> &mut Book {
        match &mut self.record {
            Record::Read(m) => &mut m.strava,
            _ => &mut self.shelf.spare,
        }
    }

    fn strava_tokens(&self) -> Option<&Tokens> {
        self.strava.tokens.as_ref().filter(|_| self.strava.app.is_some())
    }

    /// The lists as kept, for the athlete connected now.
    pub(crate) fn strava_library(&self) -> StravaLibrary {
        let athlete = self.strava_tokens().map(|t| t.athlete);
        match &self.shelf.cache {
            Some(c) if athlete.is_some() && c.athlete == athlete => c.view(),
            _ => StravaLibrary { fetched: false, routes: Vec::new(), segments: Vec::new() },
        }
    }

    /// `stravaLibrary()`, `stravaRefresh()` and `stravaSend(kind, id, name, replace)`;
    /// `replace` is the id of the route a send replaces, 0 for none.
    pub(crate) fn ask_strava_routes(&mut self, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let run = match source {
            "stravaLibrary" => Run::new(Want::View, [Step::Cache]),
            "stravaRefresh" => {
                self.strava_tokens().ok_or_else(|| unavailable(NO_STRAVA))?;
                Run::new(Want::Refresh, [Step::Manifest, Step::Cache, Step::Get(Call::Routes(1)), Step::Get(Call::Segments), Step::Save])
            }
            _ => {
                let kind = if arg(args, 0) == "segment" { Kind::Segment } else { Kind::Route };
                let (id, name) = (arg(args, 1), arg(args, 2));
                let replace = args.get(3).and_then(Value::as_number).filter(|n| *n >= 1.0).map(|n| n as u32);
                if self.companion.link.channel().is_none() {
                    return Err(unavailable(NOT_CONNECTED));
                }
                let built = self.shelf.gpx.as_ref().is_some_and(|(k, _)| *k == key(kind, &id));
                let steps = match kind {
                    _ if built => vec![Step::Device],
                    Kind::Route => vec![Step::Manifest, Step::Get(Call::Export), Step::Device],
                    Kind::Segment => vec![Step::Manifest, Step::Cache, Step::Get(Call::Detail), Step::Get(Call::Streams), Step::Save, Step::Device],
                };
                if !built {
                    self.strava_tokens().ok_or_else(|| unavailable(NO_STRAVA))?;
                }
                Run::new(Want::Send { kind, id, name, replace }, steps)
            }
        };
        self.shelf.runs.insert(source.into(), run);
        self.strava_drive(source)
    }

    pub(crate) fn strava_routes_landed(&mut self, source: &str, outcome: Outcome) -> Result<Answer, DataError> {
        let step = self.shelf.runs.get_mut(source).and_then(|r| r.at.take());
        let Some(step) = step else { return Err(unavailable("the Strava request lost its place")) };
        let result = self.strava_land(source, step, outcome);
        match result {
            Ok(Some(answer)) => {
                self.shelf.runs.remove(source);
                Ok(answer)
            }
            Ok(None) => self.strava_drive(source),
            Err(e) => {
                self.shelf.runs.remove(source);
                Err(e)
            }
        }
    }

    /// The run's next request, or its answer once nothing is left to ask.
    fn strava_drive(&mut self, source: &str) -> Result<Answer, DataError> {
        loop {
            let Some(run) = self.shelf.runs.get_mut(source) else { return Err(unavailable("the Strava request lost its place")) };
            let Some(step) = run.steps.pop_front() else {
                let run = self.shelf.runs.remove(source).expect("a run");
                return match run.want {
                    Want::View | Want::Refresh => Ok(Answer::Now(self.strava_library().to_value())),
                    Want::Send { .. } => Err(unavailable("the route was not sent")),
                };
            };
            match self.strava_begin(source, &step) {
                Ok(Some(answer)) => {
                    if let Some(run) = self.shelf.runs.get_mut(source) {
                        run.at = Some(step);
                    }
                    return Ok(answer);
                }
                Ok(None) => {}
                Err(e) => {
                    self.shelf.runs.remove(source);
                    return Err(e);
                }
            }
        }
    }

    fn strava_begin(&mut self, source: &str, step: &Step) -> Result<Option<Answer>, DataError> {
        let now_ms = self.now_ms;
        let Some(run) = self.shelf.runs.get(source) else { return Ok(None) };
        let (refreshed, dirty) = (run.refreshed, run.dirty);
        let send = match &run.want {
            Want::Send { kind, id, name, replace } => Some((*kind, id.clone(), name.clone(), *replace)),
            _ => None,
        };
        let segment = send.as_ref().map(|s| s.1.clone()).unwrap_or_default();
        Ok(match step {
            Step::Manifest => matches!(self.record, Record::Unread).then(|| storage("fs.readFile", json!({ "path": crate::sync::MANIFEST }))),
            Step::Cache => self.shelf.cache.is_none().then(|| storage("fs.readFile", json!({ "path": CACHE }))),
            Step::Token => {
                let (Some(app), Some(tokens)) = (&self.strava.app, &self.strava.tokens) else { return Err(unavailable(NO_STRAVA)) };
                Some(post_form(&format!("{API}/oauth/token"), app.refresh(&tokens.refresh)))
            }
            Step::Get(call) => {
                let Some(tokens) = self.strava_tokens() else { return Err(unavailable(NO_STRAVA)) };
                let (athlete, access, due) = (tokens.athlete, tokens.access.clone(), tokens.due(now_ms));
                if *call == Call::Detail && self.shelf.cache.as_ref().is_some_and(|c| c.details.contains_key(&segment)) {
                    return Ok(None);
                }
                if due && !refreshed {
                    let run = self.shelf.runs.get_mut(source).expect("a run");
                    run.refreshed = true;
                    run.steps.push_front(step.clone());
                    run.steps.push_front(Step::Token);
                    return Ok(None);
                }
                if !self.book().can_read(now_ms) {
                    return Err(unavailable(BUSY));
                }
                let path = match call {
                    Call::Routes(page) => format!("/api/v3/athletes/{athlete}/routes?page={page}&per_page={PER_PAGE}"),
                    Call::Segments => format!("/api/v3/segments/starred?page=1&per_page={PER_PAGE}"),
                    Call::Detail => format!("/api/v3/segments/{segment}"),
                    Call::Streams => format!("/api/v3/segments/{segment}/streams?keys=latlng,altitude,distance&key_by_type=true"),
                    Call::Export => format!("/api/v3/routes/{segment}/export_gpx"),
                };
                let timeout = if *call == Call::Export || *call == Call::Streams { GPX_TIMEOUT_MS } else { TIMEOUT_MS };
                let mut get = Request::get(&format!("{API}{path}")).timeout(timeout);
                get.headers.push(("Authorization".into(), format!("Bearer {access}")));
                self.book().spend_read(now_ms);
                Some(Answer::Later(get))
            }
            Step::Save => match (dirty, &self.shelf.cache) {
                (true, Some(cache)) => Some(storage("fs.atomicWriteFile", json!({ "path": CACHE, "bytes": cache.bytes() }))),
                _ => None,
            },
            Step::Device => {
                let Some((kind, id, name, replace)) = send else { return Ok(None) };
                let gpx = match &self.shelf.gpx {
                    Some((k, gpx)) if *k == key(kind, &id) => gpx.clone(),
                    _ => return Err(unavailable("the route was not read from Strava")),
                };
                let path = course_path(&name, kind.source(), replace);
                let put = self.exchange("PUT", &path, &gpx, 0, upload_timeout_ms(gpx.len())).map_err(|_| unavailable(NOT_CONNECTED))?;
                self.log.note(now_ms, format!("send a Strava {}, {} bytes", if kind == Kind::Route { "route" } else { "segment" }, gpx.len()));
                Some(put)
            }
        })
    }

    /// What a step's outcome changes; the run's answer when it ends it.
    fn strava_land(&mut self, source: &str, step: Step, outcome: Outcome) -> Result<Option<Answer>, DataError> {
        let now_ms = self.now_ms;
        match step {
            Step::Manifest => self.load(outcome),
            Step::Cache => {
                let read = storage_reply(outcome);
                let cache = match &read {
                    Ok(v) => B64.decode(v["base64"].as_str().unwrap_or_default()).ok().and_then(|b| if b.is_empty() { None } else { Cache::read(&b) }),
                    Err(why) if missing(why) => None,
                    Err(why) => {
                        self.log.note(now_ms, format!("the Strava lists did not read: {why}"));
                        None
                    }
                };
                self.shelf.cache = Some(cache.unwrap_or(Cache { version: CACHE_VERSION, ..Cache::default() }));
            }
            Step::Token => match outcome {
                Outcome::Response(r) if r.status == 200 => {
                    let tokens = Tokens::grant(&r.body, self.strava.tokens.as_ref()).map_err(unavailable)?;
                    self.strava.tokens = Some(tokens);
                }
                Outcome::Response(r) if matches!(r.status, 400 | 401 | 403) => {
                    self.strava_end(ENDED);
                    return Err(unavailable(ENDED));
                }
                _ => return Err(unavailable(UNREACHABLE)),
            },
            Step::Get(call) => {
                let r = match outcome {
                    Outcome::Response(r) => r,
                    _ => return Err(unavailable(UNREACHABLE)),
                };
                let run = self.shelf.runs.get_mut(source).expect("a run");
                let kind = match &run.want {
                    Want::Send { kind, .. } => *kind,
                    _ => Kind::Route,
                };
                match r.status {
                    200..=299 => return self.strava_read(source, call, &r.body).map(|()| None),
                    401 if !run.retried => {
                        run.retried = true;
                        run.refreshed = false;
                        run.steps.push_front(Step::Get(call));
                        if let Some(t) = &mut self.strava.tokens {
                            t.expires_at = 0;
                        }
                    }
                    401 => {
                        self.strava_end(ENDED);
                        return Err(unavailable(ENDED));
                    }
                    403 => return Err(unavailable(FORBIDDEN)),
                    404 if matches!(call, Call::Detail | Call::Streams | Call::Export) => return Err(unavailable(kind.gone())),
                    429 => {
                        self.book().limited(now_ms);
                        return Err(unavailable(BUSY));
                    }
                    s => return Err(unavailable(format!("Strava didn't answer ({s}). Try again."))),
                }
            }
            Step::Save => {
                if let Err(why) = storage_reply(outcome) {
                    self.log.note(now_ms, format!("the Strava lists were not kept: {why}"));
                }
            }
            Step::Device => {
                let replacing = matches!(self.shelf.runs.get(source).map(|r| &r.want), Some(Want::Send { replace: Some(_), .. }));
                let raw = self.raw(outcome).map_err(|why| unavailable(format!("The route didn't reach the bike computer ({why}).")))?;
                let add = added(&raw, replacing).map_err(unavailable)?;
                if add.ok {
                    self.shelf.gpx = None;
                }
                return Ok(Some(Answer::Now(add.to_value())));
            }
        }
        Ok(None)
    }

    /// A Strava answer read into the run, the cache or the GPX to send.
    fn strava_read(&mut self, source: &str, call: Call, body: &[u8]) -> Result<(), DataError> {
        let athlete = self.strava_tokens().map(|t| t.athlete);
        let run = self.shelf.runs.get_mut(source).expect("a run");
        let cache = self.shelf.cache.get_or_insert_with(|| Cache { version: CACHE_VERSION, ..Cache::default() });
        let (kind, id, name) = match &run.want {
            Want::Send { kind, id, name, .. } => (*kind, id.clone(), name.clone()),
            _ => (Kind::Route, String::new(), String::new()),
        };
        let mut more = None;
        match call {
            Call::Routes(page) => {
                let (starred, held) = starred_routes(body).map_err(unavailable)?;
                run.routes.get_or_insert_with(Vec::new).extend(starred);
                if held >= PER_PAGE as usize && page < ROUTE_PAGES {
                    more = Some(page + 1);
                }
            }
            Call::Segments => {
                let segments = starred_segments(body).map_err(unavailable)?;
                if cache.athlete != athlete {
                    cache.details.clear();
                }
                cache.athlete = athlete;
                cache.fetched = true;
                cache.routes = run.routes.take().unwrap_or_default();
                cache.segments = segments;
                run.dirty = true;
            }
            Call::Detail => {
                if cache.athlete != athlete {
                    *cache = Cache { version: CACHE_VERSION, athlete, ..Cache::default() };
                }
                cache.details.insert(id, detail(body).map_err(unavailable)?);
                run.dirty = true;
            }
            Call::Streams => {
                let gpx = segment_gpx(&name, &streams(body).map_err(unavailable)?).map_err(unavailable)?;
                if gpx.len() > MOST_BYTES {
                    return Err(unavailable(BIG_ROUTE));
                }
                self.shelf.gpx = Some((key(kind, &id), gpx));
            }
            Call::Export => {
                match body.len() {
                    0 => return Err(unavailable(EMPTY_ROUTE)),
                    n if n > MOST_BYTES => return Err(unavailable(BIG_ROUTE)),
                    _ => {}
                }
                self.shelf.gpx = Some((key(kind, &id), body.to_vec()));
            }
        }
        // The next page only while the segments' read still fits after it.
        if let Some(page) = more {
            let now_ms = self.now_ms;
            if self.book().reads_left(now_ms) >= 2 {
                self.shelf.runs.get_mut(source).expect("a run").steps.push_front(Step::Get(Call::Routes(page)));
            } else {
                self.log.note(now_ms, format!("the starred routes stop at page {}: Strava's read budget", page - 1));
            }
        }
        Ok(())
    }
}
