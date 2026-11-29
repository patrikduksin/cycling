//! The sync pass against a fake bike computer, a fake cloud and the phone's
//! files: what reaches each of them, and what a pass cut short resumes.

use super::link::tests::{pairing, Device};
use super::shapes::{ContractValue, SyncStatus};
use super::sync::{Manifest, MANIFEST};
use super::{Vana, CLOUD_TOKEN, PAIRING};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, DataSource, Outcome, Response, Store, Value};

use serde_json::{json, Value as Json};
use std::collections::HashMap;

const NOW_MS: f64 = 1_795_500_720_000.0;

/// A FIT file: a header, `n` bytes of records and a CRC trailer.
fn fit(n: usize, crc: u16) -> Vec<u8> {
    let mut f: Vec<u8> = (0..14 + n).map(|i| (i % 251) as u8).collect();
    f.extend(crc.to_le_bytes());
    f
}

struct Ride {
    id: &'static str,
    ride: u32,
    start: Option<i64>,
    fit: Vec<u8>,
    /// The receipt a volatile journal's export carries.
    receipt: Option<u32>,
}

struct Trace {
    name: &'static str,
    bytes: Vec<u8>,
    open: bool,
}

/// The bike computer's routes, as `apps/vana/src/app/phone.rs` serves them.
#[derive(Default)]
struct Bike {
    rides: Vec<Ride>,
    traces: Vec<Trace>,
    /// Firmware that serves `/api/traces`.
    trace_routes: bool,
    /// Piece requests answered 503 while the firmware still sizes the trace.
    sizing: u32,
    workout: Option<Vec<u8>>,
    heard: Vec<String>,
}

fn reply(status: &str, headers: &[(&str, String)], body: &[u8]) -> Vec<u8> {
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        head += &format!("{k}: {v}\r\n");
    }
    [head.as_bytes(), b"\r\n", body].concat()
}

fn query(path: &str, key: &str) -> Option<u64> {
    path.split_once('?')?.1.split('&').find_map(|kv| kv.strip_prefix(&format!("{key}="))?.parse().ok())
}

impl Bike {
    fn serve(&mut self, plain: &[u8]) -> Vec<u8> {
        let at = plain.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&plain[..at]).into_owned();
        let body = plain[at + 4..].to_vec();
        let mut line = head.split(' ');
        let (method, path) = (line.next().unwrap().to_string(), line.next().unwrap().to_string());
        self.heard.push(format!("{method} {path}"));
        let route = path.split('?').next().unwrap();
        match (method.as_str(), route) {
            ("PUT", "/api/time") => reply("204 No Content", &[], b""),
            ("GET", "/api/activities") => {
                let list: Vec<Json> =
                    self.rides.iter().map(|r| json!({ "id": r.id, "ride": r.ride, "start": r.start, "unsaved": r.receipt.is_some() })).collect();
                reply("200 OK", &[], json!({ "indexing": false, "activities": list }).to_string().as_bytes())
            }
            ("GET", fit) if fit.ends_with(".fit") => {
                let id = fit.trim_start_matches("/api/activities/").trim_end_matches(".fit");
                let r = self.rides.iter().find(|r| r.id == id).unwrap();
                let headers: Vec<(&str, String)> = r.receipt.map(|n| ("X-Receipt", n.to_string())).into_iter().collect();
                reply("200 OK", &headers, &r.fit)
            }
            ("POST", "/api/synced") => {
                let r = self.rides.iter().find(|r| path.contains(&format!("activity={}&", r.id))).unwrap();
                let crc = u16::from_le_bytes([r.fit[r.fit.len() - 2], r.fit[r.fit.len() - 1]]);
                match r.receipt {
                    Some(n) if query(&path, "receipt") == Some(n.into()) && query(&path, "crc") == Some(crc.into()) => {
                        reply("204 No Content", &[], b"")
                    }
                    Some(_) => reply("409 Conflict", &[], b"{\"error\":\"not_this_export\"}"),
                    None => reply("404 Not Found", &[], b"{\"error\":\"not_protected\"}"),
                }
            }
            ("PUT", "/api/workouts") => {
                self.workout = Some(body);
                reply("204 No Content", &[], b"")
            }
            ("GET", "/api/workouts") => reply("200 OK", &[], br#"{"store":"ok","workout":{"name":"Threshold 2x20","minutes":70,"steps":5}}"#),
            ("GET", _) if !self.trace_routes => reply("404 Not Found", &[], b"{\"error\":\"not_found\"}"),
            ("GET", "/api/traces") => {
                let list: Vec<Json> =
                    self.traces.iter().map(|t| json!({ "name": t.name, "size": t.bytes.len(), "open": t.open })).collect();
                reply("200 OK", &[], json!({ "traces": list }).to_string().as_bytes())
            }
            ("GET", _) if self.sizing > 0 => {
                self.sizing -= 1;
                reply("503 Service Unavailable", &[("Retry-After", "2".into())], b"{\"error\":\"indexing\"}")
            }
            ("GET", trace) => {
                let name = trace.trim_start_matches("/api/traces/");
                let t = self.traces.iter().find(|t| t.name == name).unwrap();
                let (offset, length) = (query(&path, "offset").unwrap() as usize, query(&path, "length").unwrap() as usize);
                if offset >= t.bytes.len() {
                    return reply("416 Range Not Satisfiable", &[], b"");
                }
                let piece = &t.bytes[offset..(offset + length).min(t.bytes.len())];
                reply("200 OK", &[("X-Trace-Size", t.bytes.len().to_string())], piece)
            }
            _ => panic!("{method} {path}"),
        }
    }
}

/// The phone: the data source, its secrets and files, the Swift module's
/// pipe to `bike`, and the cloud.
struct Phone {
    vana: Vana,
    store: Store,
    device: Device,
    bike: Bike,
    files: HashMap<String, Vec<u8>>,
    /// The cloud's workout: its ETag and its codec bytes.
    cloud_workout: Option<(String, Vec<u8>)>,
    /// Background-transfer calls, in order.
    transfers: Vec<Json>,
    /// Ops the Swift module heard other than exchanges.
    ops: Vec<Json>,
    /// Exchanges until the channel drops.
    drop_after: Option<usize>,
}

fn ok(v: Json) -> Outcome {
    Outcome::Response(Response { status: 200, headers: Vec::new(), body: v.to_string().into_bytes() })
}

impl Phone {
    fn new(bike: Bike, token: bool) -> Phone {
        let mut secrets = vec![(PAIRING.to_string(), pairing().link().into_bytes())];
        if token {
            secrets.push((CLOUD_TOKEN.to_string(), b"t0ken".to_vec()));
        }
        Phone {
            store: Store::new(Vana::default().grants(), secrets),
            vana: Vana::default(),
            device: Device::new(pairing()),
            bike,
            files: HashMap::new(),
            cloud_workout: None,
            transfers: Vec::new(),
            ops: Vec::new(),
            drop_after: None,
        }
    }

    /// The app launched again: nothing kept but its files and secrets.
    fn relaunch(&mut self) {
        self.vana = Vana::default();
    }

    fn storage(&mut self, payload: &[u8]) -> Outcome {
        let v: Json = serde_json::from_slice(payload).unwrap();
        let path = v["args"]["path"].as_str().unwrap().to_string();
        let bytes = || serde_json::from_value::<Vec<u8>>(v["args"]["bytes"].clone()).unwrap();
        let answer = match v["op"].as_str().unwrap() {
            "fs.readFile" => self.files.get(&path).map_or(json!({ "error": "ENOENT" }), |b| json!({ "base64": B64.encode(b) })),
            "fs.writeFile" | "fs.atomicWriteFile" => {
                self.files.insert(path, bytes());
                Json::Null
            }
            "fs.appendFile" => {
                self.files.entry(path).or_default().extend(bytes());
                Json::Null
            }
            "fs.stat" => self.files.get(&path).map_or(json!({ "error": "ENOENT" }), |b| json!({ "size": b.len() })),
            op => panic!("{op}"),
        };
        Outcome::Storage(answer.to_string().into_bytes())
    }

    fn swift(&mut self, op: &Json) -> Outcome {
        match op["op"].as_str().unwrap() {
            "connect" if op["keep"] == true => ok(json!({ "kept": true })),
            "connect" => {
                self.device = Device::new(pairing());
                ok(json!({ "ok": true, "name": "VANA", "psm": 129, "ms": 300, "random": B64.encode([0xa0; 16]) }))
            }
            "exchange" => {
                if self.drop_after == Some(0) {
                    return Outcome::Response(Response { status: 500, headers: Vec::new(), body: b"channel closed".to_vec() });
                }
                self.drop_after = self.drop_after.map(|n| n - 1);
                let send = B64.decode(op["send"].as_str().unwrap()).unwrap();
                let at = if op["until"] == "frame" { 0 } else { self.device.sent + 1 };
                let bike = &mut self.bike;
                let frames = self.device.receive(&send, |plain| bike.serve(plain));
                ok(json!({ "at": at, "frames": B64.encode(frames), "unix_ms": NOW_MS }))
            }
            _ => {
                self.ops.push(op.clone());
                ok(json!({ "ok": true }))
            }
        }
    }

    fn cloud(&mut self, url: &str, headers: &[(String, String)]) -> Outcome {
        assert_eq!(url, "https://sync.cycling.computer/v1/workout");
        assert!(headers.contains(&("Authorization".into(), "Bearer t0ken".into())));
        Outcome::Response(match &self.cloud_workout {
            Some((etag, codec)) => Response { status: 200, headers: vec![("ETag".into(), etag.clone())], body: codec.clone() },
            None => Response { status: 204, headers: Vec::new(), body: Vec::new() },
        })
    }

    fn run(&mut self, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let mut answer = self.vana.answer(&mut self.store, source, args);
        loop {
            let Ok(Answer::Later(request)) = &answer else { return answer };
            let outcome = if let Some(payload) = &request.storage {
                self.storage(&payload.clone())
            } else if request.is_native() {
                let body: Json = serde_json::from_slice(&request.body).unwrap();
                if body.get("extension").is_some() {
                    self.transfers.push(body.clone());
                    ok(json!({ "id": body["args"]["id"], "result": "" }))
                } else {
                    self.swift(&body)
                }
            } else {
                let (url, headers) = (request.url.clone(), request.headers.clone());
                self.cloud(&url, &headers)
            };
            answer = self.vana.parse(&mut self.store, source, args, outcome);
        }
    }

    /// Answer `source` to its end: the sync status it answers.
    fn settle(&mut self, source: &str, args: &[Value]) -> SyncStatus {
        let Ok(Answer::Now(v)) = self.run(source, args) else { panic!("{source} did not settle") };
        let s = self.vana.status(&self.store);
        assert_eq!(v, s.to_value());
        s
    }

    fn pass(&mut self) -> SyncStatus {
        self.settle("pass", &[])
    }

    fn manifest(&self) -> Manifest {
        Manifest::read(&self.files[MANIFEST])
    }

    /// The background fetches started, by id.
    fn uploads(&self) -> Vec<String> {
        self.transfers.iter().filter(|t| t["send"] == "backgroundFetch").map(|t| t["args"]["id"].as_str().unwrap().to_string()).collect()
    }

    fn heard(&self, prefix: &str) -> usize {
        self.bike.heard.iter().filter(|h| h.starts_with(prefix)).count()
    }
}

fn two_rides() -> Bike {
    Bike {
        rides: vec![
            Ride { id: "i0-16", ride: 16, start: Some(1_795_400_000), fit: fit(3000, 0xbeef), receipt: Some(7) },
            Ride { id: "f12-17", ride: 17, start: Some(1_795_500_720), fit: fit(500, 0x1234), receipt: None },
        ],
        ..Bike::default()
    }
}

#[test]
fn a_pass_keeps_each_ride_once_confirms_its_receipt_and_uploads_it() {
    let mut phone = Phone::new(two_rides(), true);
    let s = phone.pass();
    assert_eq!(phone.files["app:/data/ride-ride16-1795400000.fit"], phone.bike.rides[0].fit);
    assert_eq!(phone.files["app:/data/ride-ride17-1795500720.fit"], phone.bike.rides[1].fit);
    assert_eq!(phone.heard("POST /api/synced?activity=i0-16&receipt=7&crc=48879"), 1, "{:?}", phone.bike.heard);
    assert_eq!(phone.heard("POST /api/synced"), 1, "a durable ride needs no receipt");
    assert!(phone.manifest().rides.values().all(|r| r.confirm.is_none()));
    assert_eq!(phone.uploads(), ["ride:ride16-1795400000", "ride:ride17-1795500720"]);
    let upload = &phone.transfers[0]["args"]["requests"][0];
    assert_eq!(upload["url"], "https://sync.cycling.computer/v1/rides/ride16-1795400000.fit");
    assert_eq!(upload["method"], "PUT");
    assert_eq!(upload["bodyFrom"], "app:/data/ride-ride16-1795400000.fit");
    assert_eq!(upload["headers"][0]["value"], "Bearer t0ken");
    assert_eq!(s.waiting, "2 rides");
    assert_eq!(s.last, "Tue 24 Nov, 06:12");
    assert_eq!(phone.ops.last().unwrap(), &json!({ "op": "done", "more": false }));

    phone.pass();
    assert_eq!(phone.heard("GET /api/activities/"), 2, "each FIT file once");
    assert_eq!(phone.heard("POST /api/synced"), 1);
    assert_eq!(phone.uploads().len(), 2, "a fetch on its way is not started again");
}

#[test]
fn the_manifest_outlives_the_app() {
    let mut phone = Phone::new(two_rides(), true);
    phone.pass();
    phone.relaunch();
    phone.pass();
    assert_eq!(phone.heard("GET /api/activities/"), 2);
    assert_eq!(phone.uploads().len(), 4, "after a relaunch the uploads not yet heard of start again");
}

#[test]
fn a_receipt_the_channel_lost_is_quoted_on_the_next_pass() {
    let mut phone = Phone::new(two_rides(), true);
    // The hello, the time, the list, the first FIT file; the receipt never arrives.
    phone.drop_after = Some(4);
    let s = phone.pass();
    assert_eq!(s.problem, "channel closed");
    assert_eq!(phone.ops.last().unwrap(), &json!({ "op": "done", "more": true }));
    assert!(phone.manifest().rides["i0-16"].confirm.is_some());
    phone.drop_after = None;
    let s = phone.pass();
    assert_eq!(phone.heard("POST /api/synced?activity=i0-16&receipt=7"), 1);
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 1, "the kept copy is not downloaded again");
    assert!(phone.manifest().rides.values().all(|r| r.confirm.is_none()));
    assert_eq!(s.problem, "");
}

fn traces() -> Bike {
    Bike {
        trace_routes: true,
        traces: vec![
            Trace { name: "boot-9", bytes: vec![9; 100], open: true },
            Trace { name: "boot-8", bytes: (0..600_000u32).map(|i| (i % 253) as u8).collect(), open: false },
        ],
        ..Bike::default()
    }
}

#[test]
fn a_trace_resumes_from_the_bytes_the_phone_holds_and_the_open_one_waits() {
    let mut phone = Phone::new(traces(), true);
    // The hello, the time, the rides, the trace list and one piece.
    phone.drop_after = Some(5);
    phone.pass();
    assert_eq!(phone.files["app:/data/trace-boot-8"].len(), 256 * 1024);
    phone.drop_after = None;
    phone.pass();
    assert_eq!(phone.heard("GET /api/traces/boot-8?offset=262144&length=262144"), 1, "{:?}", phone.bike.heard);
    assert_eq!(phone.heard("GET /api/traces/boot-8?offset=0"), 1);
    assert_eq!(phone.files["app:/data/trace-boot-8"], phone.bike.traces[1].bytes);
    assert_eq!(phone.heard("GET /api/traces/boot-9"), 0, "the growing trace is not read");
    assert!(!phone.files.contains_key("app:/data/trace-boot-9"));
    let kept = &phone.manifest().traces["boot-8"];
    assert!(kept.complete && kept.bytes_local == 600_000 && kept.size_seen == 600_000);
    assert_eq!(phone.uploads(), ["trace:boot-8"]);
    assert_eq!(phone.transfers[0]["args"]["requests"][0]["url"], "https://sync.cycling.computer/v1/traces/boot-8.trace");

    phone.pass();
    assert_eq!(phone.heard("GET /api/traces/boot-8"), 4, "a whole trace is not read again");
}

#[test]
fn a_trace_the_device_is_still_sizing_is_asked_again() {
    let mut phone = Phone::new(Bike { sizing: 2, ..traces() }, true);
    phone.pass();
    assert_eq!(phone.heard("GET /api/traces/boot-8?offset=0"), 3, "{:?}", phone.bike.heard);
    assert_eq!(phone.files["app:/data/trace-boot-8"], phone.bike.traces[1].bytes);
    assert!(phone.manifest().traces["boot-8"].complete);
}

#[test]
fn a_bike_computer_without_trace_routes_still_syncs() {
    let mut phone = Phone::new(two_rides(), true);
    assert_eq!(phone.pass().problem, "");
    assert_eq!(phone.heard("GET /api/traces"), 1);
}

#[test]
fn the_workout_goes_to_the_bike_once_per_etag() {
    let mut phone = Phone::new(Bike::default(), true);
    phone.pass();
    assert_eq!(phone.heard("PUT /api/workouts"), 0, "the cloud has none");
    let codec = vec![b'V', b'W', 1, 0, 0xff, 0x80];
    phone.cloud_workout = Some(("\"a\"".into(), codec.clone()));
    let s = phone.pass();
    assert_eq!(phone.bike.workout.as_ref(), Some(&codec), "the codec bytes, unchanged");
    assert_eq!(s.workout, "Threshold 2x20");
    phone.pass();
    assert_eq!(phone.heard("PUT /api/workouts"), 1);
    phone.cloud_workout = Some(("\"b\"".into(), codec));
    phone.pass();
    assert_eq!(phone.heard("PUT /api/workouts"), 2);
}

#[test]
fn an_upload_that_lands_is_marked_and_retired_and_one_that_fails_starts_again() {
    let mut phone = Phone::new(two_rides(), true);
    phone.pass();
    let s = phone.settle("uploaded", &[Value::str("ride:ride16-1795400000"), Value::Bool(true)]);
    assert_eq!(s.waiting, "1 ride");
    assert!(phone.manifest().rides["i0-16"].uploaded);
    assert_eq!(phone.transfers.last().unwrap()["send"], "retireBackgroundFetch");
    assert_eq!(phone.transfers.last().unwrap()["args"]["id"], "ride:ride16-1795400000");

    phone.run("uploaded", &[Value::str("ride:ride17-1795500720"), Value::Bool(false)]).unwrap();
    assert!(!phone.manifest().rides["f12-17"].uploaded);
    phone.run("upload", &[]).unwrap();
    assert_eq!(phone.uploads(), ["ride:ride16-1795400000", "ride:ride17-1795500720", "ride:ride17-1795500720"]);
}

#[test]
fn without_a_cloud_token_the_rides_stay_on_the_phone() {
    let mut phone = Phone::new(two_rides(), false);
    let s = phone.pass();
    assert!(phone.uploads().is_empty());
    assert_eq!(s.waiting, "2 rides (cloud not connected)");
    assert!(!s.cloud);
    let Ok(Answer::Now(_)) = phone.run("cloud", &[Value::str(" t0ken ")]) else { panic!() };
    assert_eq!(phone.store.get(CLOUD_TOKEN), Some("t0ken"));
    phone.run("upload", &[]).unwrap();
    assert_eq!(phone.uploads().len(), 2);
}

#[test]
fn the_status_before_any_sync() {
    let mut phone = Phone::new(Bike::default(), true);
    let s = phone.settle("syncStatus", &[Value::Number(60.0)]);
    assert_eq!((s.last.as_str(), s.waiting.as_str(), s.workout.as_str()), ("Not yet", "Nothing", "None from the cloud"));
    assert!(!phone.files.contains_key(MANIFEST), "reading the status writes nothing");
}
