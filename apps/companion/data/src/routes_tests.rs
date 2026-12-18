use super::routes::{gpx_name, upload_path, upload_timeout_ms, MOST_BYTES, NOT_CONNECTED};
use super::shapes::{ContractValue, Outcome as Done, Route, RouteAdd, Routes};
use super::tests::{ok, reply, Bench};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, Value};
use serde_json::{json, Value as Json};

const PICKED: &str = "app:/tmp/picked/7.gpx";

const TWO: &str = r#"{"store":"kept","max":5,"courses":[
    {"id":1,"name":"HILL LOOP","distance_m":42100,"ascent_m":610,"source":"gpx","active":true,"start_lat":50.0810000,"start_lon":14.4280000},
    {"id":3,"name":"KOM","distance_m":2450,"ascent_m":181,"source":"strava-segment","active":false,"start_lat":-33.8700000,"start_lon":151.2100000}]}"#;

fn gpx(bytes: usize) -> Vec<u8> {
    let mut file = br#"<?xml version="1.0"?><gpx><trk><trkseg><trkpt lat="50.0" lon="14.0"/><trkpt lat="50.1" lon="14.1"/></trkseg></trk></gpx>"#.to_vec();
    file.resize(bytes.max(file.len()), b' ');
    file
}

fn picked(bytes: &[u8]) -> Bench {
    let mut bench = Bench::connected();
    bench.files.push((PICKED.into(), bytes.to_vec()));
    bench
}

fn add(name: &str, replace: f64) -> [Value; 3] {
    [Value::str(PICKED), Value::str(name), Value::Number(replace)]
}

fn kept(id: u32, name: &str) -> String {
    let entry = format!(
        r#"{{"id":{id},"name":"{name}","distance_m":42100,"ascent_m":610,"source":"gpx","active":false,"start_lat":50.0000000,"start_lon":14.0000000}}"#
    );
    reply("201 Created", &entry)
}

fn routes(answer: Result<Answer, DataError>) -> Routes {
    let Ok(Answer::Now(v)) = answer else { panic!("routes, not {answer:?}") };
    Routes::from_value(&v).unwrap()
}

fn outcome(answer: Result<Answer, DataError>) -> RouteAdd {
    let Ok(Answer::Now(v)) = answer else { panic!("an add's outcome, not {answer:?}") };
    RouteAdd::from_value(&v).unwrap()
}

fn refused(why: &str) -> Result<Answer, DataError> {
    Err(DataError::Unavailable(why.into()))
}

#[test]
fn the_routes_show_distance_ascent_source_the_loaded_one_and_how_many_of_five() {
    let mut bench = Bench::connected();
    let r = routes(bench.run("routes", &[], &[&ok(TWO)]));
    assert_eq!(bench.heard, [json!({ "method": "GET", "path": "/api/courses", "body": "", "after_ms": 0 })]);
    assert!(r.known && r.ready && !r.full);
    assert_eq!((r.summary.as_str(), r.note.as_str()), ("2 of 5", ""));
    let hill = Route {
        id: 1.0,
        name: "HILL LOOP".into(),
        distance: "42.1 km".into(),
        ascent: "610 m".into(),
        source: "GPX".into(),
        active: true,
    };
    assert_eq!(r.routes[0], hill);
    let kom = &r.routes[1];
    assert_eq!((kom.id, kom.distance.as_str(), kom.source.as_str(), kom.active), (3.0, "2.5 km", "Strava segment", false));
}

#[test]
fn an_empty_library_a_full_one_and_a_card_not_read() {
    let r = routes(Bench::connected().run("routes", &[], &[&ok(r#"{"store":"kept","max":5,"courses":[]}"#)]));
    assert!(r.known && r.ready && !r.full && r.routes.is_empty());
    assert_eq!(r.summary, "0 of 5");

    let five: Vec<String> = (1..=5)
        .map(|id| format!(r#"{{"id":{id},"name":"R{id}","distance_m":1000,"ascent_m":0,"source":"strava-route","active":false,"start_lat":0.0,"start_lon":0.0}}"#))
        .collect();
    let full = format!(r#"{{"store":"kept","max":5,"courses":[{}]}}"#, five.join(","));
    let r = routes(Bench::connected().run("routes", &[], &[&ok(&full)]));
    assert!(r.full);
    assert_eq!((r.summary.as_str(), r.routes[4].source.as_str()), ("5 of 5", "Strava route"));

    for (store, note) in [
        ("unavailable", "The bike computer's card is unavailable."),
        ("reading", "The bike computer is still reading its card. Try again in a moment."),
        ("damaged", "The bike computer's route list didn't read."),
        ("foreign", "The bike computer's routes are from another firmware version."),
    ] {
        let body = format!(r#"{{"store":"{store}","max":5,"courses":[]}}"#);
        let r = routes(Bench::connected().run("routes", &[], &[&ok(&body)]));
        assert!(r.known && !r.ready, "{store}");
        assert_eq!(r.note, note);
    }
}

#[test]
fn an_older_firmware_has_no_routes_and_does_not_fail() {
    let r = routes(Bench::connected().run("routes", &[], &[&reply("404 Not Found", "")]));
    assert!(!r.known);
    assert_eq!(r.note, "Update the bike computer to manage routes here.");
    let busy = reply("503 Service Unavailable", r#"{"error":"ride"}"#);
    assert_eq!(Bench::connected().run("routes", &[], &[&busy]), refused("The bike computer is recording a ride. Manage routes after the ride."));
}

#[test]
fn add_gpx_reads_the_picked_file_and_sends_it_whole_under_its_name() {
    let file = gpx(0);
    let mut bench = picked(&file);
    let added = outcome(bench.run("addRoute", &add("Hill Loop.gpx", 0.0), &[&kept(4, "HILL LOOP")]));
    assert_eq!(added, RouteAdd { ok: true, full: false, text: "Added HILL LOOP".into() });
    let body = String::from_utf8(file.clone()).unwrap();
    assert_eq!(bench.heard, [json!({ "method": "PUT", "path": "/api/courses?name=Hill%20Loop&source=gpx", "body": body, "after_ms": 0 })]);
    let exchange = bench.natives.iter().find(|n| n["op"] == "exchange").unwrap();
    assert_eq!(exchange["timeout_ms"], json!(upload_timeout_ms(file.len())));
}

#[test]
fn a_full_library_asks_which_route_to_replace_then_sends_the_file_again_in_its_place() {
    let full = reply("409 Conflict", r#"{"error":"library_full","max":5}"#);
    let mut bench = picked(&gpx(0));
    let asked = outcome(bench.run("addRoute", &add("Col.gpx", 0.0), &[&full]));
    assert_eq!(asked, RouteAdd { ok: false, full: true, text: "The bike computer is full. Choose a route to replace.".into() });

    let replaced = outcome(bench.run("addRoute", &add("Col.gpx", 3.0), &[&kept(6, "COL")]));
    assert!(replaced.ok);
    assert_eq!(bench.heard[1]["path"], "/api/courses?name=Col&source=gpx&replace=3");

    let gone = reply("404 Not Found", r#"{"error":"course"}"#);
    let answer = picked(&gpx(0)).run("addRoute", &add("Col.gpx", 3.0), &[&gone]);
    assert_eq!(answer, refused("The bike computer no longer has the route to replace."));
}

#[test]
fn a_refused_file_says_why_in_the_riders_words() {
    let cases = [
        (reply("422 Unprocessable Entity", r#"{"error":"no_route","detail":"the file has no track or route of two points or more"}"#), "This file has no track the bike computer can follow."),
        (reply("422 Unprocessable Entity", r#"{"error":"coordinates"}"#), "This file has no track the bike computer can follow."),
        (reply("507 Insufficient Storage", r#"{"error":"full"}"#), "The bike computer's card is full."),
        (reply("503 Service Unavailable", r#"{"error":"storage"}"#), "The bike computer's card is unavailable."),
        (reply("503 Service Unavailable", r#"{"error":"unavailable","detail":"no formatted memory card to keep a course on"}"#), "The bike computer's card is unavailable."),
        (reply("503 Service Unavailable", r#"{"error":"foreign"}"#), "The bike computer's routes are from another firmware version."),
        (reply("503 Service Unavailable", r#"{"error":"ride"}"#), "The bike computer is recording a ride. Manage routes after the ride."),
        (reply("400 Bad Request", r#"{"error":"empty"}"#), "This file is empty."),
        (reply("404 Not Found", ""), "Update the bike computer to manage routes here."),
        (reply("500 Internal Server Error", ""), "the bike computer answered 500"),
    ];
    for (raw, why) in cases {
        assert_eq!(picked(&gpx(0)).run("addRoute", &add("Ride.gpx", 0.0), &[&raw]), refused(why), "{raw}");
    }
}

#[test]
fn a_file_that_is_not_gpx_empty_or_over_4_mb_never_reaches_the_bike_computer() {
    let mut bench = picked(&gpx(0));
    assert_eq!(bench.run("addRoute", &add("notes.txt", 0.0), &[]), refused("Choose a GPX file."));
    assert!(bench.natives.is_empty() && bench.heard.is_empty());

    for (bytes, why) in [(Vec::new(), "This file is empty."), (gpx(MOST_BYTES + 1), "This GPX file is over 4 MB. Choose a smaller one.")] {
        let mut bench = picked(&bytes);
        assert_eq!(bench.run("addRoute", &add("Big.gpx", 0.0), &[]), refused(why));
        assert!(bench.heard.is_empty());
    }

    let mut away = Bench::bonded();
    away.files.push((PICKED.into(), gpx(0)));
    assert_eq!(away.run("addRoute", &add("Ride.gpx", 0.0), &[]), refused(NOT_CONNECTED));
    assert_eq!(away.run("routes", &[], &[]), refused(NOT_CONNECTED));
    assert!(away.natives.is_empty());
}

/// The frames' lengths, as the device reads them off the channel.
fn frame_lengths(mut sent: &[u8]) -> Vec<usize> {
    let mut lengths = Vec::new();
    while let [lo, hi, rest @ ..] = sent {
        let n = u16::from_le_bytes([*lo, *hi]) as usize;
        lengths.push(n);
        sent = &rest[n..];
    }
    lengths
}

#[test]
fn a_4_mb_file_goes_up_in_one_exchange_of_frames_the_device_takes_with_time_to_cross() {
    let file = gpx(MOST_BYTES);
    let mut bench = picked(&file);
    assert!(outcome(bench.run("addRoute", &add("Tour.gpx", 0.0), &[&kept(2, "TOUR")])).ok);
    assert_eq!(bench.heard.len(), 1, "one request");
    assert_eq!(bench.heard[0]["body"].as_str().unwrap().len(), MOST_BYTES);

    let exchange: &Json = bench.natives.iter().find(|n| n["op"] == "exchange").unwrap();
    let sent = B64.decode(exchange["send"].as_str().unwrap()).unwrap();
    let lengths = frame_lengths(&sent);
    assert!(lengths.iter().all(|n| (1..=254).contains(n)), "each frame fits a 256-byte SDU");
    assert!(lengths.iter().sum::<usize>() > MOST_BYTES);
    // At 8 KB/s, the slowest the channel carries a file, the device still answers in time.
    assert!(exchange["timeout_ms"].as_u64().unwrap() >= 30_000 + MOST_BYTES as u64 / 8);
}

#[test]
fn delete_removes_the_route_and_one_already_gone_says_so() {
    let mut bench = Bench::connected();
    let answer = bench.run("dropRoute", &[Value::Number(3.0)], &[&reply("204 No Content", "")]);
    assert_eq!(bench.heard, [json!({ "method": "DELETE", "path": "/api/courses/3", "body": "", "after_ms": 0 })]);
    assert_eq!(answer, Ok(Answer::Now(Done { ok: true, text: "Deleted the route".into() }.to_value())));

    let gone = reply("404 Not Found", r#"{"error":"course"}"#);
    assert_eq!(Bench::connected().run("dropRoute", &[Value::Number(3.0)], &[&gone]), refused("The bike computer no longer has this route."));
    let busy = reply("503 Service Unavailable", r#"{"error":"ride"}"#);
    let answer = Bench::connected().run("dropRoute", &[Value::Number(3.0)], &[&busy]);
    assert_eq!(answer, refused("The bike computer is recording a ride. Manage routes after the ride."));
}

#[test]
fn a_routes_name_is_its_file_name_without_gpx_percent_encoded() {
    assert_eq!(gpx_name("Hill Loop.gpx").as_deref(), Ok("Hill Loop"));
    assert_eq!(gpx_name("downloads/Tour.GPX").as_deref(), Ok("Tour"));
    assert_eq!(gpx_name(".gpx").as_deref(), Ok("Route"));
    assert_eq!(gpx_name("ride.fit"), Err("Choose a GPX file.".into()));
    assert_eq!(gpx_name("gpx"), Err("Choose a GPX file.".into()));
    assert_eq!(gpx_name("Côte.gpx").as_deref(), Ok("Côte"));
    assert_eq!(upload_path("Côte & Col+1", None), "/api/courses?name=C%C3%B4te%20%26%20Col%2B1&source=gpx");
    assert_eq!(upload_path("a", Some(5)), "/api/courses?name=a&source=gpx&replace=5");
}
