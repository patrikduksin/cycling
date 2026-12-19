use super::fit::decode;
use super::link::tests::device;
use super::shapes::{ContractValue, Fit, Joined, Network, Outcome as Done, Profile, Ride, Rides, Today, Wifi};
use super::state::{Link, Peer};
use super::track;
use super::track_tests::vana_ride;
use super::{Record, Vana, BOND};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, DataSource, Outcome, Response, Store, Value};
use serde_json::{json, Value as Json};

const NOW_MS: u64 = 1_795_500_720_000;

fn module_reply(v: Json) -> Outcome {
    Outcome::Response(Response { status: 200, headers: Vec::new(), body: v.to_string().into_bytes() })
}

/// One request the device heard, read back: method, path, body, and when the phone sent it.
fn heard(plain: &[u8], native: &Json) -> Json {
    let text = String::from_utf8_lossy(plain);
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let mut line = head.lines().next().unwrap().split(' ');
    json!({ "method": line.next(), "path": line.next(), "body": body, "after_ms": native["after_ms"] })
}

pub(super) struct Bench {
    pub(super) vana: Vana,
    pub(super) store: Store,
    pub(super) heard: Vec<Json>,
    pub(super) natives: Vec<Json>,
    saved: Option<Json>,
    /// What `fs.readFile` reads, by path; any other storage request answers `null`.
    pub(super) files: Vec<(String, Vec<u8>)>,
}

impl Bench {
    fn kept(word: Option<&str>) -> Bench {
        let secrets = word.map(|w| (BOND.to_string(), w.as_bytes().to_vec()));
        let store = Store::new(Vana::default().grants(), secrets);
        // One the Swift module has answered: sync_tests drives a new one.
        let vana = Vana { heard: true, ..Vana::default() };
        Bench { vana, store, heard: Vec::new(), natives: Vec::new(), saved: None, files: Vec::new() }
    }

    pub(super) fn bonded() -> Bench {
        Bench::kept(Some("bonded"))
    }

    pub(super) fn connected() -> Bench {
        let mut bench = Bench::bonded();
        bench.vana.companion.link = Link::Connected(Peer { channel: Some(1), ..Peer::default() });
        bench
    }

    /// What the Swift module does with one request: `reply` is the device's HTTP response.
    fn swift(&mut self, request: &Json, reply: &str) -> Outcome {
        self.natives.push(request.clone());
        match request["op"].as_str().unwrap() {
            "exchange" => {
                let send = B64.decode(request["send"].as_str().unwrap()).unwrap();
                let mut plain = Vec::new();
                let frames = device(&send, |p| {
                    plain = p.to_vec();
                    reply.as_bytes().to_vec()
                });
                self.heard.push(heard(&plain, request));
                module_reply(json!({ "frames": B64.encode(frames), "unix_ms": NOW_MS }))
            }
            "open" if !self.vana.companion.link.ready() => {
                Outcome::Response(Response { status: 500, headers: Vec::new(), body: b"not connected".to_vec() })
            }
            "events" | "close" => module_reply(json!({ "events": [] })),
            op => panic!("unexpected op {op}"),
        }
    }

    /// Answer `source`, playing one device reply per HTTP request, until it answers now.
    pub(super) fn run(&mut self, source: &str, args: &[Value], replies: &[&str]) -> Result<Answer, DataError> {
        let mut answer = self.vana.answer(&mut self.store, source, args);
        let mut replies = replies.iter();
        loop {
            let Ok(Answer::Later(request)) = &answer else {
                return answer;
            };
            let outcome = match &request.storage {
                Some(payload) => {
                    let saved: Json = serde_json::from_slice(payload).unwrap();
                    let read = self.files.iter().find(|(path, _)| saved["op"] == "fs.readFile" && saved["args"]["path"] == path.as_str());
                    let outcome = read.map_or_else(|| Outcome::Storage(b"null".to_vec()), |(_, bytes)| file(bytes));
                    self.saved = Some(saved);
                    outcome
                }
                None => {
                    let native: Json = serde_json::from_slice(&request.body).unwrap();
                    let reply = if native["op"] == "exchange" { replies.next().expect("a reply for each request") } else { &"" };
                    self.swift(&native, reply)
                }
            };
            answer = self.vana.parse(&mut self.store, source, args, outcome);
        }
    }
}

fn ask(source: &str, args: &[Value], raw: &str) -> Result<Answer, DataError> {
    Bench::connected().run(source, args, &[raw])
}

/// Drive one Wi-Fi write through the device's replies; the requests it sent and its answer.
fn fly(source: &str, args: &[Value], replies: &[String]) -> (Vec<Json>, Result<Answer, DataError>) {
    let mut bench = Bench::connected();
    let replies: Vec<&str> = replies.iter().map(String::as_str).collect();
    let answer = bench.run(source, args, &replies);
    (bench.heard, answer)
}

#[test]
fn a_reply_that_does_not_frame_drops_the_channel_and_the_link_stays() {
    let mut bench = Bench::connected();
    bench.vana.answer(&mut bench.store, "today", &[]).unwrap();
    let cut = module_reply(json!({ "frames": B64.encode([5, 0, b'H']) }));
    assert_eq!(bench.vana.parse(&mut bench.store, "today", &[], cut), Err(DataError::Unavailable("the bike computer sent half a frame".into())));
    assert!(bench.vana.companion.link.peer().is_some(), "the peripheral stays connected");
    assert_eq!(
        bench.vana.answer(&mut bench.store, "wifi", &[]),
        Err(DataError::Unavailable("Not connected to the bike computer".into())),
        "the channel out of step is not used again"
    );
}

#[test]
fn a_join_without_a_channel_never_sends_the_password() {
    let mut bench = Bench::bonded();
    let answer = bench.vana.answer(&mut bench.store, "join", &join_args());
    assert_eq!(answer, Err(DataError::Unavailable("Not connected to the bike computer".into())));
    assert!(bench.natives.is_empty());
}

#[test]
fn forget_asks_the_bike_computer_to_drop_the_bond_then_the_module_forgets_it() {
    let mut bench = Bench::connected();
    let Ok(Answer::Now(v)) = bench.run("unpair", &[], &["HTTP/1.1 204 No Content\r\n\r\n"]) else { panic!() };
    assert_eq!(bench.heard, [json!({ "method": "DELETE", "path": "/api/phone", "body": "", "after_ms": 0 })]);
    assert_eq!(bench.natives.last().unwrap(), &json!({ "op": "events", "do": ["rest"] }));
    let view = bench.vana.view();
    assert_eq!(v, view.to_value());
    assert!(!view.paired && view.again && !view.failed, "the rider forgets VANA in Settings too");
    assert_eq!(bench.store.get(BOND), Some("forgot"));
}

#[test]
fn forget_away_from_the_bike_computer_still_forgets_it_here() {
    let mut bench = Bench::bonded();
    bench.vana.companion.link = Link::Connected(Peer::default());
    let Ok(Answer::Now(_)) = bench.run("unpair", &[], &[]) else { panic!() };
    assert!(bench.heard.is_empty());
    let ops: Vec<&Json> = bench.natives.iter().map(|n| &n["op"]).collect();
    assert_eq!(ops, ["open", "events"]);
    assert_eq!(bench.natives[1]["do"], json!(["rest"]), "this iPhone lets go all the same");
    assert_eq!(bench.store.get(BOND), Some("kept"));
    let view = bench.vana.view();
    assert_eq!((view.line.as_str(), view.failed), ("The bike computer was not reached and still knows this phone. On it, open Phone and tap Forget.", true));
}

#[test]
fn pair_again_looks_once_more_and_clears_the_refusal() {
    let mut bench = Bench::kept(Some("refused"));
    let Ok(Answer::Now(v)) = bench.run("look", &[], &[]) else { panic!() };
    assert_eq!(bench.natives, [json!({ "op": "events", "do": ["look"] })]);
    assert_eq!(v, bench.vana.view().to_value());
    assert!(!bench.vana.view().again);
    assert_eq!(bench.store.get(BOND), None, "a launch starts unpaired until iOS bonds");
}

#[test]
fn a_ride_downloads_to_a_file_for_the_share_sheet() {
    let args = [Value::str("f12-17"), Value::str("vana-2026-11-24-0712-ride17.fit")];
    let fit: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
    let response =
        [format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.ant.fit\r\nContent-Length: {}\r\n\r\n", fit.len()).as_bytes(), &fit]
            .concat();
    let mut bench = Bench::connected();
    let Ok(Answer::Later(request)) = bench.vana.answer(&mut bench.store, "fit", &args) else { panic!() };
    let native: Json = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(native["timeout_ms"], 120_000);
    let send = B64.decode(native["send"].as_str().unwrap()).unwrap();
    let frames = device(&send, |_| response.clone());
    let reply = module_reply(json!({ "frames": B64.encode(frames) }));
    let Ok(Answer::Later(write)) = bench.vana.parse(&mut bench.store, "fit", &args, reply) else { panic!() };
    let write: Json = serde_json::from_slice(write.storage.as_ref().unwrap()).unwrap();
    assert_eq!(write["op"], "fs.writeFile");
    assert_eq!(write["args"]["path"], "app:/cache/vana-2026-11-24-0712-ride17.fit");
    assert_eq!(serde_json::from_value::<Vec<u8>>(write["args"]["bytes"].clone()).unwrap(), fit);
    let want = Fit { path: "app:/cache/vana-2026-11-24-0712-ride17.fit".into() };
    assert_eq!(bench.vana.parse(&mut bench.store, "fit", &args, Outcome::Storage(b"null".to_vec())), Ok(Answer::Now(want.to_value())));
}

#[test]
fn a_short_download_is_not_saved() {
    let args = [Value::str("f12-17"), Value::str("ride.fit")];
    let short = "HTTP/1.1 200 OK\r\nContent-Length: 1048\r\n\r\nFIT";
    assert_eq!(Bench::connected().run("fit", &args, &[short]), Err(DataError::Unavailable("the download was cut short".into())));
}

pub(super) fn ok(json: &str) -> String {
    format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{json}", json.len())
}

#[test]
fn rides_are_dated_in_the_phones_zone_newest_first() {
    // The activity list streams with no Content-Length: the zero frame ends it.
    let raw = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nCache-Control: no-store\r\n\r\n".to_string()
        + r#"{"indexing":false,"activities":[{"id":"f12-17","ride":17,"medium":"files","start":1795500720,"duration_s":6130,"distance_m":48312,"samples":6130,"gps":true,"power":true,"heart":false,"end":"stopped","unsaved":false,"avg_power":212,"np":231,"avg_hr":null,"ascent_m":412},{"id":"i0-16","ride":16,"medium":"internal","start":null,"duration_s":905,"distance_m":null,"samples":905,"gps":false,"power":false,"heart":true,"end":"open","unsaved":true}]}"#;
    let rides = Rides {
        indexing: false,
        rides: vec![
            Ride {
                id: "f12-17".into(),
                title: "Tue 24 Nov, 07:12".into(),
                subtitle: "1:42:10 · 48.3 km".into(),
                power: true,
                heart: false,
                date: "Tue 24 Nov 2026".into(),
                start: "07:12".into(),
                moving: "1:42:10".into(),
                distance: "48.3 km".into(),
                speed: "28.4 km/h".into(),
                average_power: "212 W".into(),
                normalized_power: "231 W".into(),
                average_heart: "—".into(),
                climb: "412 m".into(),
                recorded: "GPS, Power".into(),
                file: "vana-2026-11-24-0712-ride17.fit".into(),
                phone: false,
            },
            Ride {
                id: "i0-16".into(),
                title: "Ride 16".into(),
                subtitle: "15:05".into(),
                power: false,
                heart: true,
                date: "Unknown".into(),
                start: "Unknown".into(),
                moving: "15:05".into(),
                distance: "Not recorded".into(),
                speed: "Not recorded".into(),
                average_power: "—".into(),
                normalized_power: "—".into(),
                average_heart: "—".into(),
                climb: "—".into(),
                recorded: "Heart rate".into(),
                file: "vana-ride16.fit".into(),
                phone: false,
            },
        ],
    };
    // 1795500720 is 2026-11-24 06:12 UTC; the phone is an hour east (CET).
    assert_eq!(ask("rides", &[Value::Number(60.0)], &raw), Ok(Answer::Now(rides.to_value())));
}

#[test]
fn a_ride_across_midnight_in_utc_takes_the_local_day() {
    let raw = ok(
        r#"{"indexing":true,"activities":[{"id":"f1-2","ride":2,"medium":"files","start":1795558800,"duration_s":59,"distance_m":0,"samples":59,"gps":false,"power":false,"heart":false,"end":"stopped","unsaved":false}]}"#,
    );
    let Ok(Answer::Now(v)) = ask("rides", &[Value::Number(-300.0)], &raw) else { panic!() };
    // 2026-11-24 22:20 UTC is 17:20 five hours west.
    let ride = Ride {
        id: "f1-2".into(),
        title: "Tue 24 Nov, 17:20".into(),
        subtitle: "0:59 · 0.0 km".into(),
        power: false,
        heart: false,
        date: "Tue 24 Nov 2026".into(),
        start: "17:20".into(),
        moving: "0:59".into(),
        distance: "0.0 km".into(),
        speed: "0.0 km/h".into(),
        average_power: "—".into(),
        normalized_power: "—".into(),
        average_heart: "—".into(),
        climb: "—".into(),
        recorded: "Time only".into(),
        file: "vana-2026-11-24-1720-ride2.fit".into(),
        phone: false,
    };
    assert_eq!(v, Rides { indexing: true, rides: vec![ride] }.to_value());
}

#[test]
fn todays_workout_or_none() {
    let planned = ok(r#"{"store":"ok","workout":{"name":"Sweet \"spot\" 3x12","minutes":45,"steps":12}}"#);
    let want = Today { planned: true, name: "Sweet \"spot\" 3x12".into(), detail: "45 min · 12 steps".into() };
    assert_eq!(ask("today", &[], &planned), Ok(Answer::Now(want.to_value())));

    let none = ok(r#"{"store":"ok","workout":null}"#);
    let want = Today { planned: false, name: "No workout today".into(), detail: String::new() };
    assert_eq!(ask("today", &[], &none), Ok(Answer::Now(want.to_value())));
}

#[test]
fn a_refusal_or_broken_reply_fails_the_resource() {
    let refused = "HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 20\r\n\r\n{\"error\":\"indexing\"}";
    assert_eq!(ask("rides", &[Value::Number(0.0)], refused), Err(DataError::Unavailable("the bike computer answered 503".into())));
    assert!(matches!(ask("today", &[], "HTTP/1.1 200 OK\r\n"), Err(DataError::Unavailable(_))));
    assert!(matches!(ask("today", &[], &ok(r#"{"store":"io","workout":null}"#)), Err(DataError::Unavailable(_))));
    let mut bench = Bench::connected();
    bench.vana.answer(&mut bench.store, "today", &[]).unwrap();
    let channel_closed = Outcome::Response(Response { status: 500, headers: Vec::new(), body: b"channel closed".to_vec() });
    assert_eq!(bench.vana.parse(&mut bench.store, "today", &[], channel_closed), Err(DataError::Unavailable("channel closed".into())));
    let mut bench = Bench::connected();
    bench.vana.answer(&mut bench.store, "today", &[]).unwrap();
    let kotlin = Outcome::module_refusal("Error", Some("channel closed"));
    assert_eq!(bench.vana.parse(&mut bench.store, "today", &[], kotlin), Err(DataError::Unavailable("channel closed".into())), "the Android module's failure says the same words");
}

#[test]
fn a_ride_shows_its_power_heart_rate_and_climb() {
    let raw = ok(
        r#"{"indexing":false,"activities":[{"id":"f3-4","ride":4,"medium":"files","start":null,"duration_s":3600,"distance_m":30000,"samples":3600,"gps":true,"power":true,"heart":true,"end":"stopped","unsaved":false,"avg_power":187,"np":204,"avg_hr":151,"ascent_m":0}]}"#,
    );
    let Ok(Answer::Now(v)) = ask("rides", &[Value::Number(0.0)], &raw) else { panic!() };
    let rides = Rides::from_value(&v).unwrap();
    let r = &rides.rides[0];
    let shown = [r.average_power.as_str(), r.normalized_power.as_str(), r.average_heart.as_str(), r.climb.as_str()];
    assert_eq!(shown, ["187 W", "204 W", "151 bpm", "0 m"]);
}

pub(super) fn reply(status: &str, json: &str) -> String {
    format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{json}", json.len())
}

#[test]
fn delete_hides_the_ride_on_the_bike_computer() {
    let mut bench = Bench::connected();
    let answer = bench.run("hide", &[Value::str("f12-17")], &[&reply("202 Accepted", r#"{"hidden":"f12-17"}"#)]);
    assert_eq!(bench.heard, [json!({ "method": "DELETE", "path": "/api/activities/f12-17", "body": "", "after_ms": 0 })]);
    assert_eq!(answer, Ok(Answer::Now(Done { ok: true, text: "Deleted the ride".into() }.to_value())));
}

#[test]
fn a_refused_delete_says_why() {
    let id = [Value::str("f12-17")];
    let cases = [
        (reply("404 Not Found", r#"{"error":"activity"}"#), "The bike computer no longer has this ride."),
        (reply("405 Method Not Allowed", ""), "This bike computer's firmware can't delete rides"),
        (reply("409 Conflict", r#"{"error":"busy"}"#), "The bike computer is still deleting another ride. Try again in a moment."),
        (reply("409 Conflict", r#"{"error":"ride"}"#), "The bike computer is recording a ride. Delete this one after the ride."),
        (reply("409 Conflict", r#"{"error":"unsaved"}"#), "This ride hasn't synced yet. Sync it, then delete it."),
        (reply("503 Service Unavailable", r#"{"error":"indexing"}"#), "The bike computer is still looking for rides. Try again in a moment."),
        (reply("500 Internal Server Error", ""), "the bike computer answered 500"),
    ];
    for (raw, why) in cases {
        assert_eq!(ask("hide", &id, &raw), Err(DataError::Unavailable(why.into())), "{raw}");
    }
}

const PROFILE: &str = r#"{"age":41,"weight_kg":72,"ftp":215,"lthr":159,"max_hr":179}"#;

#[test]
fn the_profile_reads_and_unset_fields_stay_empty() {
    let want = Profile {
        known: true,
        age: "41".into(),
        weight: "72".into(),
        ftp: "215".into(),
        lthr: "159 bpm".into(),
        max_hr: "179 bpm".into(),
    };
    let mut bench = Bench::connected();
    assert_eq!(bench.run("profile", &[], &[&ok(PROFILE)]), Ok(Answer::Now(want.to_value())));
    assert_eq!(bench.heard, [json!({ "method": "GET", "path": "/api/profile", "body": "", "after_ms": 0 })]);

    let unset = ok(r#"{"age":null,"weight_kg":null,"ftp":215,"lthr":159,"max_hr":null}"#);
    let Ok(Answer::Now(v)) = ask("profile", &[], &unset) else { panic!() };
    let p = Profile::from_value(&v).unwrap();
    assert_eq!((p.age.as_str(), p.weight.as_str(), p.ftp.as_str(), p.max_hr.as_str()), ("", "", "215", "—"));
}

#[test]
fn an_older_firmware_has_no_profile_and_does_not_fail() {
    let Ok(Answer::Now(v)) = ask("profile", &[], &reply("404 Not Found", r#"{"error":"route"}"#)) else { panic!() };
    assert!(!Profile::from_value(&v).unwrap().known);
}

#[test]
fn save_puts_only_the_filled_fields_in_the_query() {
    let mut bench = Bench::connected();
    let args = [Value::str("42"), Value::str(""), Value::str(" 230 ")];
    let saved = r#"{"age":42,"weight_kg":72,"ftp":230,"lthr":159,"max_hr":178}"#;
    let Ok(Answer::Now(v)) = bench.run("setProfile", &args, &[&ok(saved)]) else { panic!() };
    assert_eq!(bench.heard, [json!({ "method": "PUT", "path": "/api/profile?age=42&ftp=230", "body": "", "after_ms": 0 })]);
    let p = Profile::from_value(&v).unwrap();
    assert_eq!((p.age.as_str(), p.ftp.as_str(), p.max_hr.as_str()), ("42", "230", "178 bpm"));

    let mut bench = Bench::connected();
    bench.run("setProfile", &[Value::str("41"), Value::str("72"), Value::str("215")], &[&ok(PROFILE)]).unwrap();
    assert_eq!(bench.heard[0]["path"], "/api/profile?age=41&weight_kg=72&ftp=215");
}

#[test]
fn a_refused_profile_says_why_and_nothing_is_sent_for_nothing() {
    let args = [Value::str("9"), Value::str(""), Value::str("")];
    let refused = reply("400 Bad Request", r#"{"error":"profile"}"#);
    let why = "Age must be 10 to 99, weight 30 to 200 kg and FTP 50 to 600 W.";
    assert_eq!(ask("setProfile", &args, &refused), Err(DataError::Unavailable(why.into())));
    let old = reply("404 Not Found", "");
    assert_eq!(ask("setProfile", &args, &old), Err(DataError::Unavailable("Update the bike computer to edit the profile here.".into())));

    let mut bench = Bench::connected();
    let empty = [Value::str(""), Value::str(" "), Value::str("")];
    assert_eq!(bench.vana.answer(&mut bench.store, "setProfile", &empty), Err(DataError::Unavailable("Nothing to save.".into())));
    let typo = [Value::str("4o"), Value::str(""), Value::str("")];
    assert_eq!(bench.vana.answer(&mut bench.store, "setProfile", &typo), Err(DataError::Unavailable("Enter whole numbers.".into())));
    assert!(bench.natives.is_empty());
}

#[test]
fn average_speed_is_distance_over_moving_time() {
    assert_eq!(super::device::average_speed(Some(36_000), 3600), Some("36.0 km/h".into()));
    assert_eq!(super::device::average_speed(Some(48_312), 6130), Some("28.4 km/h".into()));
    assert_eq!(super::device::average_speed(None, 3600), None);
    assert_eq!(super::device::average_speed(Some(100), 0), None);
}

const STATION: &str = r#"{"configured":"home","state":"connected","online":true,"rssi":-58,"op":{"seq":7,"pending":false,"error":null},"networks":[{"ssid":"home","rssi":-58,"secure":true},{"ssid":"Neighbour 5G","rssi":-67,"secure":true},{"ssid":"Cafe","rssi":-81,"secure":false}]}"#;

#[test]
fn wifi_shows_the_current_network_and_the_scan() {
    let want = Wifi {
        configured: true,
        ssid: "home".into(),
        state: "Connected".into(),
        ink: "vana.green".into(),
        bars: 3.0,
        signal: "Strong signal".into(),
        networks: vec![
            Network { ssid: "home".into(), secure: true, bars: 3.0, signal: "Strong signal".into(), joined: true },
            Network { ssid: "Neighbour 5G".into(), secure: true, bars: 2.0, signal: "Fair signal".into(), joined: false },
            Network { ssid: "Cafe".into(), secure: false, bars: 1.0, signal: "Weak signal".into(), joined: false },
        ],
    };
    assert_eq!(ask("wifi", &[], &ok(STATION)), Ok(Answer::Now(want.to_value())));
}

#[test]
fn wifi_with_nothing_saved_is_not_set_up() {
    let body = r#"{"configured":null,"state":"off","online":false,"rssi":null,"op":{"seq":0,"pending":false,"error":null},"networks":[]}"#;
    let Ok(Answer::Now(v)) = ask("wifi", &[], &ok(body)) else { panic!() };
    let want = Wifi {
        configured: false,
        ssid: String::new(),
        state: "Not Set Up".into(),
        ink: "-exact-secondary-label".into(),
        bars: 0.0,
        signal: String::new(),
        networks: vec![],
    };
    assert_eq!(v, want.to_value());
}

#[test]
fn state_labels_and_signal_bars() {
    use super::wifi::{bars, state_label};
    let labels: Vec<_> = ["connected", "joining", "no_internet", "off", "failed", "idle"].map(state_label).into();
    assert_eq!(labels, ["Connected", "Joining…", "No Internet", "Not Set Up", "Failed", "Not Connected"]);
    assert_eq!([-40, -60, -61, -70, -71, -90].map(bars), [3, 3, 2, 2, 1, 1]);
}

fn accepted(seq: u32) -> String {
    let body = format!(r#"{{"seq":{seq}}}"#);
    format!("HTTP/1.1 202 Accepted\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

fn station(state: &str, seq: u32, pending: bool, error: Option<&str>) -> String {
    let error = error.map_or("null".into(), |e| format!("\"{e}\""));
    ok(&format!(
        r#"{{"configured":"home","state":"{state}","online":false,"rssi":-60,"op":{{"seq":{seq},"pending":{pending},"error":{error}}},"networks":[]}}"#
    ))
}

const BUSY: &str = "HTTP/1.1 409 Conflict\r\nContent-Length: 16\r\n\r\n{\"error\":\"busy\"}";

fn join_args() -> [Value; 2] {
    [Value::str("home"), Value::str("correct horse")]
}

#[test]
fn a_join_puts_the_network_then_polls_until_the_station_settles() {
    let replies = [accepted(8), station("joining", 8, true, None), station("connected", 8, false, None)];
    let (requests, answer) = fly("join", &join_args(), &replies);
    assert_eq!(requests[0]["method"], "PUT");
    assert_eq!(requests[0]["path"], "/api/wifi");
    assert_eq!(requests[0]["body"], r#"{"password":"correct horse","ssid":"home"}"#);
    assert!(requests[1..].iter().all(|r| r["method"] == "GET" && r["path"] == "/api/wifi" && r["after_ms"] == 1000));
    let want = Joined { outcome: "joined".into(), ssid: "home".into(), text: String::new() };
    assert_eq!(answer, Ok(Answer::Now(want.to_value())));
}

#[test]
fn a_join_reads_only_its_own_operation() {
    // The station still reports the scan before it (seq 7) as settled.
    let replies = [accepted(8), station("connected", 7, false, None), station("no_internet", 8, false, None)];
    let (_, answer) = fly("join", &join_args(), &replies);
    let want = Joined { outcome: "no_internet".into(), ssid: "home".into(), text: "Joined, no internet".into() };
    assert_eq!(answer, Ok(Answer::Now(want.to_value())));
}

#[test]
fn a_wrong_password_and_a_missing_network() {
    let (_, answer) = fly("join", &join_args(), &[accepted(3), station("failed", 3, false, Some("wrong_password"))]);
    let want = Joined { outcome: "wrong_password".into(), ssid: "home".into(), text: String::new() };
    assert_eq!(answer, Ok(Answer::Now(want.to_value())));
    let (_, answer) = fly("join", &join_args(), &[accepted(3), station("failed", 3, false, Some("network_not_found"))]);
    let want = Joined { outcome: "failed".into(), ssid: "home".into(), text: "The bike computer cannot find “home”.".into() };
    assert_eq!(answer, Ok(Answer::Now(want.to_value())));
}

#[test]
fn a_busy_device_is_retried_once() {
    let (requests, answer) = fly("join", &join_args(), &[BUSY.into(), accepted(4), station("connected", 4, false, None)]);
    assert_eq!(requests[1]["method"], "PUT");
    assert_eq!(requests[1]["after_ms"], 1500);
    assert!(matches!(answer, Ok(Answer::Now(_))));
    let (_, answer) = fly("join", &join_args(), &[BUSY.into(), BUSY.into()]);
    let want = Joined { outcome: "failed".into(), ssid: "home".into(), text: "Bike computer is busy".into() };
    assert_eq!(answer, Ok(Answer::Now(want.to_value())));
}

#[test]
fn a_join_gives_up_after_30_seconds() {
    let mut replies = vec![accepted(5)];
    replies.extend(std::iter::repeat_n(station("joining", 5, true, None), 31));
    let (requests, answer) = fly("join", &join_args(), &replies);
    assert_eq!(requests.len(), 32, "the PUT and a poll a second for 31 s");
    let want =
        Joined {
            outcome: "failed".into(), ssid: "home".into(), text: "The bike computer did not join “home” within 30 seconds.".into()
        };
    assert_eq!(answer, Ok(Answer::Now(want.to_value())));
}

#[test]
fn a_refused_password_says_why() {
    let refused = "HTTP/1.1 400 Bad Request\r\nContent-Length: 20\r\n\r\n{\"error\":\"password\"}";
    let (_, answer) = fly("join", &join_args(), &[refused.into()]);
    let want = Joined { outcome: "failed".into(), ssid: "home".into(), text: "The password must be 8 to 63 characters.".into() };
    assert_eq!(answer, Ok(Answer::Now(want.to_value())));
}

#[test]
fn a_scan_and_a_forget_finish_when_their_operation_does() {
    let (requests, answer) = fly("scan", &[], &[accepted(9), station("connected", 9, true, None), station("connected", 9, false, None)]);
    assert_eq!((requests[0]["method"].as_str(), requests[0]["path"].as_str()), (Some("POST"), Some("/api/wifi/scan")));
    assert_eq!(answer, Ok(Answer::Now(Done { ok: true, text: String::new() }.to_value())));
    let (requests, answer) = fly("forget", &[], &[accepted(2), station("off", 2, false, None)]);
    assert_eq!((requests[0]["method"].as_str(), requests[0]["path"].as_str()), (Some("DELETE"), Some("/api/wifi")));
    assert_eq!(answer, Ok(Answer::Now(Done { ok: true, text: "Forgot the network".into() }.to_value())));
}

#[test]
fn requests_leave_in_the_order_they_were_made() {
    let mut bench = Bench::connected();
    for source in ["rides", "today", "wifi", "profile"] {
        let Ok(Answer::Later(request)) = bench.vana.answer(&mut bench.store, source, &[]) else { panic!("{source}") };
        assert_eq!(request.http, exact_runner::HttpScheduling::Ordered, "{source}");
    }
}

fn storage_op(answer: Result<Answer, DataError>) -> Json {
    let Ok(Answer::Later(request)) = answer else { panic!("a storage request, not {answer:?}") };
    serde_json::from_slice(request.storage.as_ref().expect("a storage request")).unwrap()
}

fn file(bytes: &[u8]) -> Outcome {
    Outcome::Storage(json!({ "base64": B64.encode(bytes) }).to_string().into_bytes())
}

fn kept_rides() -> Json {
    json!({ "rides": {
        "ride5-f1-5": { "state": "kept", "id": "f1-5", "confirm": null, "uploaded": true },
        "ride16-1795400000": { "state": "kept", "id": "f9-16", "confirm": null, "uploaded": true },
        "ride17-1795500720": { "state": "kept", "id": "f12-17", "confirm": { "receipt": 3, "crc": 7 }, "uploaded": false },
        "ride18-1795600000": { "state": "waiting", "fault": "device", "why": "busy", "attempts": 1, "next_ms": 0 }
    } })
}

fn charted(id: &str, fit: &[u8], utc_offset_min: i64) -> Value {
    track::Ride::of(&decode(fit).unwrap()).track(id, utc_offset_min).to_value()
}

#[test]
fn latest_charts_the_newest_ride_kept_on_the_phone_and_reads_its_file_once() {
    let mut bench = Bench::bonded();
    let args = [Value::Number(60.0)];
    let read = storage_op(bench.vana.answer(&mut bench.store, "latest", &args));
    assert_eq!(read, json!({ "version": 1, "op": "fs.readFile", "args": { "path": "app:/data/sync.json" } }));
    let manifest = file(kept_rides().to_string().as_bytes());
    let read = storage_op(bench.vana.parse(&mut bench.store, "latest", &args, manifest));
    assert_eq!(read["args"]["path"], "app:/data/ride-ride17-1795500720.fit", "the newest start, not a waiting ride");
    let fit = vana_ride(false, true);
    let want = charted("f12-17", &fit, 60);
    assert_eq!(bench.vana.parse(&mut bench.store, "latest", &args, file(&fit)), Ok(Answer::Now(want.clone())));
    assert_eq!(bench.vana.answer(&mut bench.store, "latest", &args), Ok(Answer::Now(want)), "asked again after a pass, the same file is not read again");
}

#[test]
fn latest_with_no_ride_on_the_phone_says_so() {
    let mut bench = Bench::bonded();
    storage_op(bench.vana.answer(&mut bench.store, "latest", &[Value::Number(0.0)]));
    let missing = Outcome::Storage(json!({ "error": "ENOENT" }).to_string().into_bytes());
    let Ok(Answer::Now(v)) = bench.vana.parse(&mut bench.store, "latest", &[Value::Number(0.0)], missing) else { panic!() };
    assert_eq!(v, track::none().to_value());
    assert!(!track::none().found);
}

#[test]
fn a_ride_kept_on_the_phone_charts_from_its_file() {
    let mut bench = Bench::bonded();
    bench.vana.record = Record::Read(serde_json::from_value(kept_rides()).unwrap());
    let args = [Value::str("f9-16"), Value::Number(0.0)];
    let read = storage_op(bench.vana.answer(&mut bench.store, "track", &args));
    assert_eq!(read["args"]["path"], "app:/data/ride-ride16-1795400000.fit");
    let fit = vana_ride(true, true);
    assert_eq!(bench.vana.parse(&mut bench.store, "track", &args, file(&fit)), Ok(Answer::Now(charted("f9-16", &fit, 0))));
}

#[test]
fn a_ride_not_on_the_phone_yet_charts_from_the_bike_computer() {
    let mut bench = Bench::connected();
    bench.vana.record = Record::Read(serde_json::from_value(kept_rides()).unwrap());
    let args = [Value::str("f20-20"), Value::Number(0.0)];
    let Ok(Answer::Later(request)) = bench.vana.answer(&mut bench.store, "track", &args) else { panic!() };
    let native: Json = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(native["timeout_ms"], 120_000);
    let fit = vana_ride(false, false);
    let response = [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", fit.len()).as_bytes(), &fit].concat();
    let mut path = String::new();
    let frames = device(&B64.decode(native["send"].as_str().unwrap()).unwrap(), |plain| {
        path = String::from_utf8_lossy(plain).split(' ').nth(1).unwrap().to_string();
        response.clone()
    });
    assert_eq!(path, "/api/activities/f20-20.fit");
    let reply = module_reply(json!({ "frames": B64.encode(frames) }));
    assert_eq!(bench.vana.parse(&mut bench.store, "track", &args, reply), Ok(Answer::Now(charted("f20-20", &fit, 0))));
}

#[test]
fn a_kept_ride_whose_file_is_gone_asks_the_bike_computer_and_away_from_it_says_why() {
    let mut bench = Bench::bonded();
    bench.vana.record = Record::Read(serde_json::from_value(kept_rides()).unwrap());
    let args = [Value::str("f9-16"), Value::Number(0.0)];
    storage_op(bench.vana.answer(&mut bench.store, "track", &args));
    let gone = Outcome::Storage(json!({ "error": "No such file or directory (os error 2)" }).to_string().into_bytes());
    assert_eq!(bench.vana.parse(&mut bench.store, "track", &args, gone), Err(DataError::Unavailable("Not connected to the bike computer".into())));
}

#[test]
fn a_ride_file_that_does_not_read_is_an_error() {
    let mut bench = Bench::bonded();
    bench.vana.record = Record::Read(serde_json::from_value(kept_rides()).unwrap());
    let args = [Value::Number(0.0)];
    storage_op(bench.vana.answer(&mut bench.store, "latest", &args));
    assert_eq!(
        bench.vana.parse(&mut bench.store, "latest", &args, file(b"garbage")),
        Err(DataError::Unavailable("The ride's file did not read (the ride's file is not a FIT file).".into()))
    );
}

#[test]
fn a_reply_for_a_ride_another_track_replaced_leaves_the_newer_request_in_place() {
    let mut bench = Bench::bonded();
    bench.vana.record = Record::Read(serde_json::from_value(kept_rides()).unwrap());
    let first = [Value::str("f9-16"), Value::Number(0.0)];
    let second = [Value::str("f1-5"), Value::Number(0.0)];
    storage_op(bench.vana.answer(&mut bench.store, "track", &first));
    storage_op(bench.vana.answer(&mut bench.store, "track", &second));
    let older = vana_ride(true, true);
    assert_eq!(
        bench.vana.parse(&mut bench.store, "track", &first, file(&older)),
        Err(DataError::Unavailable("a newer ride's charts replaced this request".into()))
    );
    let newer = vana_ride(false, true);
    assert_eq!(bench.vana.parse(&mut bench.store, "track", &second, file(&newer)), Ok(Answer::Now(charted("f1-5", &newer, 0))));
}

#[test]
fn a_ride_cut_short_whose_clock_stepped_back_has_no_moving_time() {
    let record = |ts| crate::fit::Record { ts: Some(ts), ..Default::default() };
    let activity = crate::fit::Activity { records: vec![record(1_000), record(400)], session: None };
    assert_eq!(track::Ride::of(&activity).moving_s, None);
}

/// The device lists ride 17, which the phone keeps too; the phone also
/// keeps rides 16 and 5, which the device no longer lists.
const LISTS_17: &str = r#"{"indexing":false,"activities":[{"id":"f12-17","ride":17,"medium":"bulk","start":1795500720,"duration_s":6130,"distance_m":48312,"gps":true,"power":true,"heart":false,"end":"stopped","unsaved":false}]}"#;

fn ids(answer: Result<Answer, DataError>) -> Vec<String> {
    let Ok(Answer::Now(v)) = answer else { panic!("{answer:?}") };
    Rides::from_value(&v).unwrap().rides.into_iter().map(|r| r.id).collect()
}

fn with_kept(mut bench: Bench) -> Bench {
    bench.vana.record = Record::Read(serde_json::from_value(kept_rides()).unwrap());
    bench
}

#[test]
fn activities_lists_the_devices_rides_and_the_rides_only_the_phone_keeps_newest_first() {
    let mut bench = with_kept(Bench::connected());
    let answer = bench.run("rides", &[Value::Number(60.0), Value::Bool(true)], &[&ok(LISTS_17)]);
    let Ok(Answer::Now(v)) = &answer else { panic!("{answer:?}") };
    let rides = Rides::from_value(v).unwrap();
    let shown: Vec<(&str, &str, bool)> = rides.rides.iter().map(|r| (r.id.as_str(), r.subtitle.as_str(), r.phone)).collect();
    assert_eq!(
        shown,
        [
            ("f12-17", "1:42:10 · 48.3 km", false),
            ("phone-ride16-1795400000", "On phone", true),
            ("phone-ride5-f1-5", "On phone", true),
        ],
        "ride 17 once, from the device; a phone ride without a start last"
    );
    assert_eq!(rides.rides[1].title, "Mon 23 Nov, 03:13");
    assert_eq!(rides.rides[1].file, "vana-2026-11-23-0313-ride16.fit");
    assert_eq!(rides.rides[2].title, "Ride 5");
    assert_eq!(bench.heard.len(), 1, "one list, no ride asked for");
}

#[test]
fn away_from_the_bike_computer_activities_lists_the_rides_on_the_phone_and_asks_nothing() {
    let mut bench = with_kept(Bench::bonded());
    let away = ids(bench.run("rides", &[Value::Number(0.0), Value::Bool(false)], &[]));
    assert_eq!(away, ["phone-ride17-1795500720", "phone-ride16-1795400000", "phone-ride5-f1-5"]);
    let mut bench = with_kept(Bench::connected());
    assert_eq!(ids(bench.run("rides", &[Value::Number(0.0), Value::Bool(false)], &[])).len(), 3, "a device not ready yet");
    assert!(bench.heard.is_empty());
}

#[test]
fn a_phone_only_ride_charts_and_shares_from_its_file_and_never_asks_the_bike_computer() {
    let mut bench = with_kept(Bench::connected());
    let id = "phone-ride16-1795400000";
    let args = [Value::str(id), Value::Number(0.0)];
    let read = storage_op(bench.vana.answer(&mut bench.store, "track", &args));
    assert_eq!(read["args"]["path"], "app:/data/ride-ride16-1795400000.fit");
    let fit = vana_ride(true, true);
    assert_eq!(bench.vana.parse(&mut bench.store, "track", &args, file(&fit)), Ok(Answer::Now(charted(id, &fit, 0))));

    let share = [Value::str(id), Value::str("vana-2026-11-23-0233-ride16.fit")];
    let read = storage_op(bench.vana.answer(&mut bench.store, "fit", &share));
    assert_eq!(read, json!({ "version": 1, "op": "fs.readFile", "args": { "path": "app:/data/ride-ride16-1795400000.fit" } }));
    let write = storage_op(bench.vana.parse(&mut bench.store, "fit", &share, file(&fit)));
    assert_eq!(write["op"], "fs.writeFile");
    assert_eq!(write["args"]["path"], "app:/cache/vana-2026-11-23-0233-ride16.fit");
    assert_eq!(serde_json::from_value::<Vec<u8>>(write["args"]["bytes"].clone()).unwrap(), fit);
    let want = Fit { path: "app:/cache/vana-2026-11-23-0233-ride16.fit".into() };
    assert_eq!(bench.vana.parse(&mut bench.store, "fit", &share, Outcome::Storage(b"null".to_vec())), Ok(Answer::Now(want.to_value())));

    let gone = [Value::str("phone-ride99-1795000000"), Value::Number(0.0)];
    assert_eq!(bench.vana.answer(&mut bench.store, "track", &gone), Err(DataError::Unavailable("This phone no longer has the ride's file.".into())));
    let lost = [Value::str("phone-ride5-f1-5"), Value::Number(0.0)];
    storage_op(bench.vana.answer(&mut bench.store, "track", &lost));
    let missing = Outcome::Storage(json!({ "error": "ENOENT" }).to_string().into_bytes());
    assert_eq!(bench.vana.parse(&mut bench.store, "track", &lost, missing), Err(DataError::Unavailable("This phone no longer has the ride's file.".into())));
    assert!(bench.heard.is_empty(), "the bike computer is never asked: {:?}", bench.heard);
}

#[test]
fn deleting_a_phone_only_ride_forgets_it_then_removes_its_file() {
    let mut bench = with_kept(Bench::connected());
    let id = [Value::str("phone-ride16-1795400000")];
    let write = storage_op(bench.vana.answer(&mut bench.store, "hide", &id));
    assert_eq!(write["op"], "fs.atomicWriteFile");
    assert_eq!(write["args"]["path"], "app:/data/sync.json");
    let bytes: Vec<u8> = serde_json::from_value(write["args"]["bytes"].clone()).unwrap();
    let written: Json = serde_json::from_slice(&bytes).unwrap();
    assert!(written["rides"].get("ride16-1795400000").is_none() && written["rides"].get("ride17-1795500720").is_some(), "{written}");
    let rm = storage_op(bench.vana.parse(&mut bench.store, "hide", &id, Outcome::Storage(b"null".to_vec())));
    assert_eq!(rm, json!({ "version": 1, "op": "fs.rm", "args": { "path": "app:/data/ride-ride16-1795400000.fit" } }));
    assert_eq!(bench.vana.parse(&mut bench.store, "hide", &id, Outcome::Storage(b"null".to_vec())), Ok(Answer::Now(Done { ok: true, text: "Deleted the ride".into() }.to_value())));
    assert!(bench.heard.is_empty());
    let Record::Read(m) = &bench.vana.record else { panic!() };
    assert!(!m.rides.contains_key("ride16-1795400000"));
}

#[test]
fn a_delete_whose_manifest_write_fails_keeps_the_ride() {
    let mut bench = with_kept(Bench::bonded());
    let id = [Value::str("phone-ride16-1795400000")];
    storage_op(bench.vana.answer(&mut bench.store, "hide", &id));
    let full = Outcome::Storage(json!({ "error": "ENOSPC" }).to_string().into_bytes());
    assert_eq!(bench.vana.parse(&mut bench.store, "hide", &id, full), Err(DataError::Unavailable("This phone could not delete the ride (ENOSPC).".into())));
    let Record::Read(m) = &bench.vana.record else { panic!() };
    assert_eq!(m.kept_as("f9-16"), Some("ride16-1795400000"), "still kept, its file untouched");
}

#[test]
fn deleting_a_device_ride_hides_it_there_and_removes_the_phones_copy() {
    let mut bench = with_kept(Bench::connected());
    bench.run("rides", &[Value::Number(0.0), Value::Bool(true)], &[&ok(LISTS_17)]).unwrap();
    let answer = bench.run("hide", &[Value::str("f12-17")], &[&reply("202 Accepted", r#"{"hidden":"f12-17"}"#)]);
    assert_eq!(answer, Ok(Answer::Now(Done { ok: true, text: "Deleted the ride".into() }.to_value())));
    assert_eq!(bench.heard[1]["path"], "/api/activities/f12-17");
    assert_eq!(bench.saved.as_ref().unwrap()["op"], "fs.rm");
    assert_eq!(bench.saved.as_ref().unwrap()["args"]["path"], "app:/data/ride-ride17-1795500720.fit");
    let Record::Read(m) = &bench.vana.record else { panic!() };
    assert_eq!(m.kept_as("f12-17"), None);
}

#[test]
fn today_opens_the_newest_ride_as_phone_only_once_the_device_no_longer_lists_it() {
    let mut bench = with_kept(Bench::connected());
    let none = r#"{"indexing":false,"activities":[]}"#;
    bench.run("rides", &[Value::Number(0.0), Value::Bool(true)], &[&ok(none)]).unwrap();
    let args = [Value::Number(0.0)];
    storage_op(bench.vana.answer(&mut bench.store, "latest", &args));
    let fit = vana_ride(false, true);
    let want = charted("phone-ride17-1795500720", &fit, 0);
    assert_eq!(bench.vana.parse(&mut bench.store, "latest", &args, file(&fit)), Ok(Answer::Now(want)));
}
