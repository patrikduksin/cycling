//! Starred routes and segments: the protocol on its own, then a phone that
//! reads them from a fake Strava and sends them to a fake bike computer.

use super::link::tests::device;
use super::shapes::{ContractValue, RouteAdd, StravaLibrary};
use super::state::{Link, Peer};
use super::strava::{App, Tokens, API, SECRET};
use super::strava_pass::ENDED;
use super::strava_routes::{clock, kept_name, segment_gpx, starred_routes, starred_segments, streams, BUSY, CACHE, NOT_CONNECTED, NO_PATH, NO_STRAVA};
use super::tests::{ok, reply};
use super::{Record, Vana, BOND};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, DataSource, FailureKind, Outcome, Request, Response, Store, Value};
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, HashMap};

const NOW_MS: f64 = 1_795_500_720_000.0;
const NOW_S: i64 = (NOW_MS / 1000.0) as i64;
const SIX_HOURS: i64 = 6 * 3600;

fn answer(status: u16, body: Vec<u8>) -> Outcome {
    Outcome::Response(Response { status, headers: Vec::new(), body })
}

fn route(id: &str, name: &str, starred: bool) -> Json {
    json!({ "id": 1, "id_str": id, "name": name, "distance": 42_150.0, "elevation_gain": 612.4, "starred": starred, "type": 1, "sub_type": 1 })
}

fn segment(id: u64, name: &str) -> Json {
    json!({
        "id": id, "name": name, "activity_type": "Ride", "distance": 2450.0, "average_grade": 7.42,
        "elevation_high": 410.0, "elevation_low": 228.0, "start_latlng": [50.08, 14.42], "end_latlng": [50.09, 14.43],
    })
}

const ROUTE_GPX: &[u8] = br#"<?xml version="1.0"?><gpx><metadata><name>Col du Pin</name></metadata><trk><trkseg><trkpt lat="45.0" lon="6.0"/><trkpt lat="45.1" lon="6.1"/></trkseg></trk></gpx>"#;

/// Strava's API as the Routes screen meets it.
struct Strava {
    access: String,
    refresh: String,
    rotations: u32,
    routes: Vec<Json>,
    starred: Vec<Json>,
    details: BTreeMap<String, Json>,
    streams: BTreeMap<String, Json>,
    exports: BTreeMap<String, Vec<u8>>,
    /// Statuses the API answers instead, one a request.
    refuse: Vec<u16>,
    offline: bool,
    heard: Vec<String>,
}

impl Default for Strava {
    fn default() -> Strava {
        let mut details = BTreeMap::new();
        details.insert("229781".into(), json!({ "id": 229781, "name": "Hawk Hill", "distance": 2450.0, "average_grade": 7.42, "start_latlng": [50.08, 14.42], "end_latlng": [50.09, 14.43], "athlete_segment_stats": { "pr_elapsed_time": 245, "effort_count": 9 } }));
        let mut streams = BTreeMap::new();
        streams.insert(
            "229781".into(),
            json!({
                "latlng": { "data": [[50.08, 14.42], [50.085, 14.425], [50.09, 14.43]], "series_type": "distance" },
                "altitude": { "data": [228.0, 320.5, 410.0] },
                "distance": { "data": [0.0, 1200.0, 2450.0] },
            }),
        );
        let mut exports = BTreeMap::new();
        exports.insert("3344556677889900112".into(), ROUTE_GPX.to_vec());
        Strava {
            access: "a1".into(),
            refresh: "r1".into(),
            rotations: 0,
            routes: vec![route("3344556677889900112", "Col du Pin", true), route("3344556677889900999", "Commute", false)],
            starred: vec![segment(229781, "Hawk Hill"), segment(4411, "Café & Côte <Sprint>")],
            details,
            streams,
            exports,
            refuse: Vec::new(),
            offline: false,
            heard: Vec::new(),
        }
    }
}

impl Strava {
    fn serve(&mut self, r: &Request, now_ms: f64) -> Outcome {
        let path = r.url.strip_prefix(API).unwrap().to_string();
        self.heard.push(format!("{} {path}", r.method));
        if self.offline {
            return Outcome::Failed { kind: FailureKind::Network, message: "The network connection was lost.".into() };
        }
        let json = |status: u16, v: Json| answer(status, v.to_string().into_bytes());
        if path == "/oauth/token" {
            let body = String::from_utf8_lossy(&r.body).into_owned();
            return if body.contains(&format!("refresh_token={}", self.refresh)) {
                self.rotations += 1;
                self.access = format!("a{}", self.rotations + 1);
                json(200, json!({ "access_token": self.access, "refresh_token": self.refresh, "expires_at": (now_ms / 1000.0) as i64 + SIX_HOURS }))
            } else {
                json(400, json!({ "message": "Bad Request" }))
            };
        }
        assert_eq!(r.method, "GET");
        let bearer = r.headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.clone());
        if bearer != Some(format!("Bearer {}", self.access)) {
            return json(401, json!({ "message": "Authorization Error" }));
        }
        if !self.refuse.is_empty() {
            return json(self.refuse.remove(0), json!({ "message": "Rate Limit Exceeded" }));
        }
        let route = path.split('?').next().unwrap();
        let found = |v: Option<Json>| v.map_or_else(|| json(404, json!({ "message": "Record Not Found" })), |v| json(200, v));
        match route.strip_prefix("/api/v3/").unwrap().split('/').collect::<Vec<_>>().as_slice() {
            ["athletes", "7", "routes"] => {
                let query = path.split_once('?').map_or("", |(_, q)| q);
                let number = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}="))?.parse::<usize>().ok());
                let (page, per_page) = (number("page").unwrap_or(1), number("per_page").unwrap_or(30));
                json(200, Json::Array(self.routes.iter().skip((page - 1) * per_page).take(per_page).cloned().collect()))
            }
            ["segments", "starred"] => json(200, Json::Array(self.starred.clone())),
            ["segments", id] => found(self.details.get(*id).cloned()),
            ["segments", id, "streams"] => found(self.streams.get(*id).cloned()),
            ["routes", id, "export_gpx"] => match self.exports.get(*id) {
                Some(gpx) => answer(200, gpx.clone()),
                None => json(404, json!({ "message": "Record Not Found" })),
            },
            other => panic!("Strava has no {other:?}"),
        }
    }

    fn count(&self, prefix: &str) -> usize {
        self.heard.iter().filter(|h| h.starts_with(prefix)).count()
    }
}

/// A phone with Strava connected, its files, and a bike computer that answers
/// each `PUT /api/courses` with the next of `replies`.
struct Desk {
    vana: Vana,
    store: Store,
    strava: Strava,
    files: HashMap<String, Vec<u8>>,
    replies: Vec<String>,
    /// What the bike computer heard: `METHOD path`, and each body.
    heard: Vec<String>,
    bodies: Vec<Vec<u8>>,
}

fn tokens(access: &str, expires_at: i64) -> Tokens {
    Tokens { access: access.into(), refresh: "r1".into(), expires_at, athlete: 7, name: "Patrik V".into() }
}

impl Desk {
    fn new(tokens: Option<Tokens>) -> Desk {
        let mut secrets = vec![(BOND.to_string(), b"bonded".to_vec())];
        secrets.extend(tokens.map(|t| (SECRET.to_string(), t.word().into_bytes())));
        let mut desk = Desk {
            vana: Vana::default(),
            store: Store::new(Vana::default().grants(), secrets),
            strava: Strava::default(),
            files: HashMap::new(),
            replies: Vec::new(),
            heard: Vec::new(),
            bodies: Vec::new(),
        };
        desk.relaunch();
        desk
    }

    fn connected() -> Desk {
        Desk::new(Some(tokens("a1", NOW_S + SIX_HOURS)))
    }

    /// A new launch: nothing kept but the files and secrets.
    fn relaunch(&mut self) {
        self.vana = Vana { heard: true, now_ms: NOW_MS, ..Vana::default() };
        self.vana.strava.app = Some(App { id: "4242".into(), secret: "s3cret".into() });
        self.vana.companion.link = Link::Connected(Peer { channel: Some(1), ..Peer::default() });
    }

    fn away(mut self) -> Desk {
        self.vana.companion.link = Link::default();
        self
    }

    fn run(&mut self, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let mut answer = self.vana.answer(&mut self.store, source, args);
        loop {
            let Ok(Answer::Later(request)) = &answer else { return answer };
            let outcome = self.outcome(&request.clone());
            answer = self.vana.parse(&mut self.store, source, args, outcome);
        }
    }

    fn outcome(&mut self, request: &Request) -> Outcome {
        if request.url.starts_with(API) {
            return self.strava.serve(request, NOW_MS);
        }
        if let Some(payload) = &request.storage {
            let v: Json = serde_json::from_slice(payload).unwrap();
            let path = v["args"]["path"].as_str().unwrap().to_string();
            let answer = match v["op"].as_str().unwrap() {
                "fs.readFile" => self.files.get(&path).map_or(json!({ "error": "ENOENT" }), |b| json!({ "base64": B64.encode(b) })),
                "fs.atomicWriteFile" => {
                    self.files.insert(path, serde_json::from_value(v["args"]["bytes"].clone()).unwrap());
                    Json::Null
                }
                op => panic!("{op}"),
            };
            return Outcome::Storage(answer.to_string().into_bytes());
        }
        let native: Json = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(native["op"], "exchange");
        let send = B64.decode(native["send"].as_str().unwrap()).unwrap();
        let reply = if self.replies.is_empty() { reply("500 Internal Server Error", "") } else { self.replies.remove(0) };
        let (mut line, mut body) = (String::new(), Vec::new());
        let frames = device(&send, |plain| {
            let at = plain.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            line = String::from_utf8_lossy(&plain[..at]).lines().next().unwrap().rsplit_once(' ').unwrap().0.to_string();
            body = plain[at + 4..].to_vec();
            reply.as_bytes().to_vec()
        });
        self.heard.push(line);
        self.bodies.push(body);
        Outcome::Response(Response { status: 200, headers: Vec::new(), body: json!({ "frames": B64.encode(frames), "unix_ms": NOW_MS }).to_string().into_bytes() })
    }

    fn library(&mut self, source: &str) -> StravaLibrary {
        match self.run(source, &[]) {
            Ok(Answer::Now(v)) => StravaLibrary::from_value(&v).unwrap(),
            other => panic!("{source}: {other:?}"),
        }
    }

    fn send(&mut self, kind: &str, id: &str, name: &str, replace: f64) -> Result<RouteAdd, DataError> {
        let args = [Value::str(kind), Value::str(id), Value::str(name), Value::Number(replace)];
        self.run("stravaSend", &args).map(|a| match a {
            Answer::Now(v) => RouteAdd::from_value(&v).unwrap(),
            other => panic!("a send's outcome, not {other:?}"),
        })
    }

    fn stored_tokens(&self) -> Option<Tokens> {
        Tokens::read(self.store.get(SECRET))
    }

    fn book(&mut self) -> &mut crate::strava::Book {
        match &mut self.vana.record {
            Record::Read(m) => &mut m.strava,
            _ => panic!("the manifest was not read"),
        }
    }
}

fn kept(id: u32, name: &str, source: &str) -> String {
    let entry = format!(r#"{{"id":{id},"name":"{name}","distance_m":2450,"ascent_m":181,"source":"{source}","active":false,"start_lat":50.08,"start_lon":14.42}}"#);
    reply("201 Created", &entry)
}

fn refused(why: &str) -> Result<RouteAdd, DataError> {
    Err(DataError::Unavailable(why.into()))
}

#[test]
fn the_lists_come_from_the_phone_until_a_refresh_and_stay_after_a_relaunch() {
    let mut desk = Desk::connected();
    let none = desk.library("stravaLibrary");
    assert!(!none.fetched && none.routes.is_empty() && none.segments.is_empty());
    assert!(desk.strava.heard.is_empty(), "opening the screen asks Strava nothing");

    let read = desk.library("stravaRefresh");
    assert!(read.fetched);
    assert_eq!(desk.strava.heard, ["GET /api/v3/athletes/7/routes?page=1&per_page=200", "GET /api/v3/segments/starred?page=1&per_page=200"]);
    assert!(desk.files.contains_key(CACHE));

    desk.relaunch();
    assert_eq!(desk.library("stravaLibrary"), read);
    assert_eq!(desk.strava.heard.len(), 2, "a relaunch reads the phone's copy");
}

#[test]
fn a_refresh_lists_the_starred_routes_and_segments_with_their_numbers() {
    let mut desk = Desk::connected();
    desk.strava.starred[1]["athlete_pr_effort"] = json!({ "id": 1, "elapsed_time": 754 });
    let read = desk.library("stravaRefresh");
    assert_eq!(read.routes.len(), 1, "only the starred route");
    let col = &read.routes[0];
    assert_eq!((col.id.as_str(), col.name.as_str(), col.kept.as_str()), ("3344556677889900112", "Col du Pin", "COL DU PIN"));
    assert_eq!(col.detail, "42.1 km · 612 m climb");
    assert_eq!(col.pr, "");

    let [hawk, cafe] = read.segments.as_slice() else { panic!("two segments") };
    assert_eq!((hawk.id.as_str(), hawk.detail.as_str(), hawk.pr.as_str()), ("229781", "2.5 km · 7.4% average", ""));
    assert_eq!((cafe.name.as_str(), cafe.kept.as_str(), cafe.pr.as_str()), ("Café & Côte <Sprint>", "CAF CTE SPRINT", "PR 12:34"));
}

#[test]
fn nothing_starred_reads_as_empty_lists_not_as_never_read() {
    let mut desk = Desk::connected();
    desk.strava.routes = vec![route("1", "Own route", false)];
    desk.strava.starred.clear();
    let read = desk.library("stravaRefresh");
    assert!(read.fetched && read.routes.is_empty() && read.segments.is_empty());
}

/// `n` routes, every hundredth starred.
fn many_routes(n: usize) -> Vec<Json> {
    (0..n).map(|i| route(&format!("r{i}"), &format!("Route {i}"), i % 100 == 0)).collect()
}

fn route_pages(desk: &Desk) -> Vec<String> {
    let pages = desk.strava.heard.iter().filter_map(|h| h.strip_prefix("GET /api/v3/athletes/7/routes?page="));
    pages.map(|p| p.split('&').next().unwrap().to_string()).collect()
}

#[test]
fn starred_routes_are_read_from_each_page_until_a_short_one() {
    let mut desk = Desk::connected();
    desk.strava.routes = many_routes(450);
    let read = desk.library("stravaRefresh");
    let ids: Vec<&str> = read.routes.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["r0", "r100", "r200", "r300", "r400"]);
    assert_eq!(route_pages(&desk), ["1", "2", "3"]);
    assert_eq!(desk.strava.count("GET /api/v3/segments/starred"), 1);
}

#[test]
fn the_route_pages_stop_at_five_and_where_the_read_budget_ends() {
    let mut desk = Desk::connected();
    desk.strava.routes = many_routes(1500);
    let read = desk.library("stravaRefresh");
    assert_eq!(route_pages(&desk), ["1", "2", "3", "4", "5"]);
    assert_eq!(read.routes.len(), 10, "the starred of the first thousand");

    for _ in 0..80 {
        desk.book().spend_read(NOW_MS);
    }
    desk.strava.heard.clear();
    let read = desk.library("stravaRefresh");
    assert_eq!(route_pages(&desk), ["1", "2", "3"], "four reads left: three pages and the segments");
    assert_eq!(desk.strava.count("GET /api/v3/segments/starred"), 1);
    assert_eq!((read.routes.len(), read.segments.len()), (6, 2));
    assert!(!desk.book().can_read(NOW_MS));
}

#[test]
fn at_most_a_hundred_segments_from_one_request() {
    let mut desk = Desk::connected();
    desk.strava.starred = (0..150).map(|i| segment(1000 + i, &format!("S{i}"))).collect();
    let read = desk.library("stravaRefresh");
    assert_eq!(read.segments.len(), 100);
    assert_eq!(desk.strava.count("GET /api/v3/segments/starred"), 1);
}

#[test]
fn a_route_goes_up_as_strava_s_gpx_under_its_name() {
    let mut desk = Desk::connected();
    desk.replies.push(kept(4, "COL DU PIN", "strava-route"));
    let sent = desk.send("route", "3344556677889900112", "Col du Pin", 0.0).unwrap();
    assert_eq!(sent, RouteAdd { ok: true, full: false, text: "Added COL DU PIN".into() });
    assert_eq!(desk.strava.heard, ["GET /api/v3/routes/3344556677889900112/export_gpx"]);
    assert_eq!(desk.heard, ["PUT /api/courses?name=Col%20du%20Pin&source=strava-route"]);
    assert_eq!(desk.bodies[0], ROUTE_GPX);
}

#[test]
fn a_segment_goes_up_as_a_gpx_of_its_streams_and_its_details_are_kept_once() {
    let mut desk = Desk::connected();
    desk.library("stravaRefresh");
    desk.strava.heard.clear();
    desk.replies.push(kept(5, "HAWK HILL", "strava-segment"));
    assert!(desk.send("segment", "229781", "Hawk Hill", 0.0).unwrap().ok);
    assert_eq!(desk.strava.heard, ["GET /api/v3/segments/229781", "GET /api/v3/segments/229781/streams?keys=latlng,altitude,distance&key_by_type=true"]);
    assert_eq!(desk.heard, ["PUT /api/courses?name=Hawk%20Hill&source=strava-segment"]);
    let gpx = String::from_utf8(desk.bodies[0].clone()).unwrap();
    assert!(gpx.contains("<trk><name>Hawk Hill</name><trkseg>"), "{gpx}");
    assert!(gpx.contains(r#"<trkpt lat="50.0850000" lon="14.4250000"><ele>320.5</ele></trkpt>"#), "{gpx}");
    assert_eq!(gpx.matches("<trkpt ").count(), 3);

    let cache: Json = serde_json::from_slice(&desk.files[CACHE]).unwrap();
    assert_eq!(cache["details"]["229781"]["pr_s"], 245);
    assert_eq!(cache["details"]["229781"]["start"], json!([50.08, 14.42]));
    assert_eq!(desk.library("stravaLibrary").segments[0].pr, "PR 4:05");

    desk.strava.heard.clear();
    desk.replies.push(kept(5, "HAWK HILL", "strava-segment"));
    assert!(desk.send("segment", "229781", "Hawk Hill", 0.0).unwrap().ok);
    assert_eq!(desk.strava.heard, ["GET /api/v3/segments/229781/streams?keys=latlng,altitude,distance&key_by_type=true"], "the details were kept");
}

#[test]
fn a_full_library_asks_which_to_replace_and_sends_the_same_gpx_without_asking_strava_again() {
    let mut desk = Desk::connected();
    desk.replies.push(reply("409 Conflict", r#"{"error":"library_full","max":5}"#));
    let asked = desk.send("segment", "229781", "Hawk Hill", 0.0).unwrap();
    assert_eq!(asked, RouteAdd { ok: false, full: true, text: "The bike computer is full. Choose a route to replace.".into() });
    let strava_asked = desk.strava.heard.len();

    desk.replies.push(kept(3, "HAWK HILL", "strava-segment"));
    assert!(desk.send("segment", "229781", "Hawk Hill", 3.0).unwrap().ok);
    assert_eq!(desk.strava.heard.len(), strava_asked, "the GPX built for the first try");
    assert_eq!(desk.heard[1], "PUT /api/courses?name=Hawk%20Hill&source=strava-segment&replace=3");
    assert_eq!(desk.bodies[0], desk.bodies[1]);

    desk.replies.push(reply("409 Conflict", r#"{"error":"library_full","max":5}"#));
    desk.replies.push(reply("404 Not Found", r#"{"error":"course"}"#));
    assert!(desk.send("route", "3344556677889900112", "Col du Pin", 0.0).unwrap().full);
    assert_eq!(desk.send("route", "3344556677889900112", "Col du Pin", 2.0), refused("The bike computer no longer has the route to replace."));
}

#[test]
fn a_token_strava_refuses_is_refreshed_once_and_the_request_asked_again() {
    let mut desk = Desk::new(Some(tokens("stale", NOW_S + SIX_HOURS)));
    let read = desk.library("stravaRefresh");
    assert!(read.fetched);
    assert_eq!(desk.strava.count("POST /oauth/token"), 1);
    assert_eq!(desk.strava.count("GET /api/v3/athletes/7/routes"), 2);
    assert_eq!(desk.stored_tokens().unwrap().access, "a2");
}

#[test]
fn a_token_near_its_end_is_refreshed_before_the_first_request() {
    let mut desk = Desk::new(Some(tokens("a1", NOW_S + 60)));
    desk.replies.push(kept(4, "COL DU PIN", "strava-route"));
    assert!(desk.send("route", "3344556677889900112", "Col du Pin", 0.0).unwrap().ok);
    assert_eq!(desk.strava.heard, ["POST /oauth/token", "GET /api/v3/routes/3344556677889900112/export_gpx"]);
}

#[test]
fn a_refresh_strava_refuses_ends_the_connection() {
    let mut desk = Desk::new(Some(tokens("stale", NOW_S + SIX_HOURS)));
    desk.strava.refresh = "other".into();
    assert_eq!(desk.run("stravaRefresh", &[]), Err(DataError::Unavailable(ENDED.into())));
    assert_eq!(desk.stored_tokens(), None);
    assert_eq!(desk.vana.strava_view().problem, ENDED);
}

#[test]
fn strava_s_rate_limit_says_it_is_busy_and_nothing_more_goes_until_the_next_quarter_hour() {
    let mut desk = Desk::connected();
    desk.strava.refuse.push(429);
    assert_eq!(desk.run("stravaRefresh", &[]), Err(DataError::Unavailable(BUSY.into())));
    let asked = desk.strava.heard.len();
    assert_eq!(desk.run("stravaRefresh", &[]), Err(DataError::Unavailable(BUSY.into())));
    assert_eq!(desk.send("route", "3344556677889900112", "Col du Pin", 0.0), refused(BUSY));
    assert_eq!(desk.strava.heard.len(), asked, "no request while limited");
    assert!(!desk.library("stravaLibrary").fetched);
}

#[test]
fn the_read_budget_holds_refreshes_and_sends_short_of_strava_s_read_limit() {
    let mut desk = Desk::connected();
    desk.library("stravaRefresh");
    for _ in 0..86 {
        desk.book().spend_read(NOW_MS);
    }
    desk.replies.push(kept(5, "HAWK HILL", "strava-segment"));
    assert!(desk.send("segment", "229781", "Hawk Hill", 0.0).unwrap().ok, "89 and 90");
    let asked = desk.strava.heard.len();
    assert_eq!(desk.run("stravaRefresh", &[]), Err(DataError::Unavailable(BUSY.into())));
    assert_eq!(desk.strava.heard.len(), asked);
    assert!(desk.book().can_spend(NOW_MS), "uploads still have room");
}

#[test]
fn away_from_the_bike_computer_a_send_asks_strava_nothing() {
    let mut desk = Desk::connected().away();
    assert_eq!(desk.send("route", "3344556677889900112", "Col du Pin", 0.0), refused(NOT_CONNECTED));
    assert!(desk.strava.heard.is_empty());
    assert!(desk.library("stravaRefresh").fetched, "the lists still refresh");
}

#[test]
fn without_strava_there_is_nothing_to_read() {
    let mut desk = Desk::new(None);
    assert_eq!(desk.run("stravaRefresh", &[]), Err(DataError::Unavailable(NO_STRAVA.into())));
    assert_eq!(desk.send("route", "1", "R", 0.0), refused(NO_STRAVA));
    assert!(!desk.library("stravaLibrary").fetched);
}

#[test]
fn another_athlete_sees_none_of_the_last_one_s_lists() {
    let mut desk = Desk::connected();
    desk.library("stravaRefresh");
    let other = Tokens { athlete: 8, ..tokens("a1", NOW_S + SIX_HOURS) };
    desk.store.set(SECRET, &other.word()).unwrap();
    desk.relaunch();
    assert!(!desk.library("stravaLibrary").fetched);
}

#[test]
fn a_segment_without_a_path_or_gone_from_strava_says_so_and_sends_nothing() {
    let mut desk = Desk::connected();
    desk.strava.streams.insert("229781".into(), json!({ "distance": { "data": [0.0, 10.0] } }));
    assert_eq!(desk.send("segment", "229781", "Hawk Hill", 0.0), refused(NO_PATH));
    desk.strava.streams.insert("229781".into(), json!([]));
    assert_eq!(desk.send("segment", "229781", "Hawk Hill", 0.0), refused(NO_PATH));
    assert_eq!(desk.send("segment", "999", "Gone", 0.0), refused("Strava no longer has this segment."));
    assert_eq!(desk.send("route", "999", "Gone", 0.0), refused("Strava no longer has this route."));
    assert!(desk.heard.is_empty());

    desk.strava.offline = true;
    assert_eq!(desk.send("route", "3344556677889900112", "Col du Pin", 0.0), refused("Strava could not be reached. Try again."));
}

#[test]
fn a_route_the_bike_computer_refuses_says_why() {
    let mut desk = Desk::connected();
    desk.replies.push(reply("503 Service Unavailable", r#"{"error":"ride"}"#));
    assert_eq!(desk.send("route", "3344556677889900112", "Col du Pin", 0.0), refused("The bike computer is recording a ride. Manage routes after the ride."));
    desk.replies.push(ok(r#"{"id":2,"name":"COL DU PIN","distance_m":1,"ascent_m":0,"source":"strava-route","active":false,"start_lat":0,"start_lon":0}"#));
    assert!(desk.send("route", "3344556677889900112", "Col du Pin", 0.0).unwrap().ok, "the GPX read for the refused try goes again");
    assert_eq!(desk.strava.count("GET"), 1);
}

#[test]
fn the_gpx_escapes_the_name_and_leaves_out_what_strava_did_not_measure() {
    let points = [([50.0, 14.0], Some(200.0)), ([50.1, 14.1], None), ([f64::NAN, 14.2], Some(1.0)), ([50.2, 14.2], Some(f64::NAN))];
    let gpx = String::from_utf8(segment_gpx("Rock & Roll <KOM> \u{7}\"Côte\"", &points).unwrap()).unwrap();
    assert!(gpx.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gpx version=\"1.1\" creator=\"VANA\" xmlns=\"http://www.topografix.com/GPX/1/1\">"));
    assert!(gpx.contains("<name>Rock &amp; Roll &lt;KOM&gt; \"Côte\"</name>"), "{gpx}");
    assert!(gpx.contains(r#"<trkpt lat="50.0000000" lon="14.0000000"><ele>200.0</ele></trkpt>"#));
    assert!(gpx.contains(r#"<trkpt lat="50.1000000" lon="14.1000000"></trkpt>"#));
    assert!(gpx.contains(r#"<trkpt lat="50.2000000" lon="14.2000000"></trkpt>"#));
    assert_eq!(gpx.matches("<trkpt ").count(), 3, "the point with no real latitude is left out");
    assert!(gpx.ends_with("</trkseg></trk>\n</gpx>\n"));

    assert_eq!(segment_gpx("One", &[([50.0, 14.0], None)]), Err(NO_PATH.into()));
    assert_eq!(segment_gpx("None", &[]), Err(NO_PATH.into()));
}

#[test]
fn streams_read_keyed_by_type_or_as_a_list_and_altitude_is_optional() {
    let keyed = json!({ "latlng": { "data": [[1.0, 2.0], [3.0, 4.0]] }, "altitude": { "data": [10.0] } });
    assert_eq!(streams(keyed.to_string().as_bytes()), Ok(vec![([1.0, 2.0], Some(10.0)), ([3.0, 4.0], None)]));
    let listed = json!([{ "type": "distance", "data": [0.0, 5.0] }, { "type": "latlng", "data": [[1.0, 2.0], [3.0, 4.0]] }]);
    assert_eq!(streams(listed.to_string().as_bytes()), Ok(vec![([1.0, 2.0], None), ([3.0, 4.0], None)]));
    assert_eq!(streams(b"{}"), Ok(Vec::new()));
    assert!(streams(b"<html>").is_err());
}

#[test]
fn the_lists_read_strava_s_shapes() {
    let routes = json!([{ "id": 12, "name": "  ", "distance": 1000.0, "elevation_gain": 3.0, "starred": true }, { "id": 13, "name": "x" }]);
    let (read, held) = starred_routes(routes.to_string().as_bytes()).unwrap();
    assert_eq!((read.len(), read[0].id.as_str(), read[0].name.as_str()), (1, "12", "Route"));
    assert_eq!(held, 2, "the page's routes, starred or not");
    let segments = json!([{ "id": 1, "name": "A", "pr_time": 61 }, { "name": "no id" }]);
    let read = starred_segments(segments.to_string().as_bytes()).unwrap();
    assert_eq!((read.len(), read[0].pr_s, read[0].start), (1, Some(61), None));
    assert!(starred_routes(b"{\"message\":\"x\"}").is_err());
}

#[test]
fn the_name_the_bike_computer_keeps() {
    assert_eq!(kept_name("Col du Pin"), "COL DU PIN");
    assert_eq!(kept_name("  Hawk   Hill  "), "HAWK HILL");
    assert_eq!(kept_name("Café & Côte <Sprint>"), "CAF CTE SPRINT");
    assert_eq!(kept_name("O'Neill - Ridge_2.0"), "O'NEILL - RIDGE_2.0");
    assert_eq!(kept_name("A very long segment name that goes on"), "A VERY LONG SEGMENT NAME");
    assert_eq!(kept_name("Подъём"), "");
    assert_eq!((clock(59), clock(754), clock(3723)), ("0:59".to_string(), "12:34".to_string(), "1:02:03".to_string()));
}
