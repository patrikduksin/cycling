use super::link::tests::device;
use super::shapes::{ContractValue, Device as View};
use super::state::{Link, Sync};
use super::sync::{phone_id, phone_name, Fault, Listed, Manifest, Read, RideEntry, BACKOFF_MS, PASSES_PER_REFUSAL, MANIFEST, MANIFEST_BAD};
use super::{Vana, BOND, CLOUD_TOKEN};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, DataSource, FailureKind, Outcome, Request, Response, Store, Value};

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
    refused: Option<(&'static str, &'static str)>,
}

fn ride(id: &'static str, ride: u32, start: i64, fit: Vec<u8>) -> Ride {
    Ride { id, ride, start: Some(start), fit, receipt: None, refused: None }
}

/// The bike computer's routes, as `apps/vana/src/app/phone.rs` serves them.
#[derive(Default)]
struct Bike {
    rides: Vec<Ride>,
    refuse_workout: bool,
    refuse_time: bool,
    workout: Option<Vec<u8>>,
    heard: Vec<String>,
    /// The sync revision it publishes, and what the phone wrote back.
    revision: u32,
    acked: Option<u32>,
    /// Ride lists answered while the journal is still read: the first ride only.
    indexing: u32,
    /// FIT requests answered busy, with a Retry-After.
    fit_busy: u32,
    /// Each FIT response names more bytes than it carries.
    cut_fit: bool,
    /// What `/api/synced` answers instead of checking the receipt.
    confirm_status: Option<&'static str>,
    /// `GET /api/workouts` answers with a body that does not read.
    garbled_today: bool,
    /// The recorder is busy: every route but the status answers 503 `ride`.
    riding: bool,
    /// The request that starts a ride, as `METHOD /path` begins.
    ride_from: Option<&'static str>,
    /// Workout pushes answered busy, with a Retry-After.
    workout_busy: u32,
    /// Rides whose FIT file takes longer than a wake: the channel ends under
    /// the download unless the app is on screen.
    too_long: Vec<&'static str>,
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
        self.riding |= self.ride_from.is_some_and(|p| format!("{method} {path}").starts_with(p));
        let route = path.split('?').next().unwrap();
        let retry = || vec![("Retry-After", "2".to_string())];
        match (method.as_str(), route) {
            (_, r) if self.riding && r != "/api/status" => reply("503 Service Unavailable", &[("Retry-After", "60".to_string())], b"{\"error\":\"ride\"}"),
            ("PUT", "/api/time") if self.refuse_time => reply("409 Conflict", &[], b"{\"error\":\"busy\"}"),
            ("PUT", "/api/time") => reply("204 No Content", &[], b""),
            ("DELETE", "/api/phone") => reply("204 No Content", &[], b""),
            ("GET", "/api/activities") => {
                let indexing = self.indexing > 0;
                self.indexing = self.indexing.saturating_sub(1);
                let listed = if indexing { &self.rides[..1] } else { &self.rides[..] };
                let list: Vec<Json> = listed.iter().map(|r| json!({ "id": r.id, "ride": r.ride, "start": r.start, "unsaved": r.receipt.is_some() })).collect();
                reply("200 OK", &[], json!({ "indexing": indexing, "activities": list }).to_string().as_bytes())
            }
            ("GET", fit) if fit.ends_with(".fit") => {
                let id = fit.trim_start_matches("/api/activities/").trim_end_matches(".fit");
                let r = self.rides.iter().find(|r| r.id == id).unwrap();
                if let Some((status, code)) = r.refused {
                    return reply(status, &[], json!({ "error": code }).to_string().as_bytes());
                }
                if self.fit_busy > 0 {
                    self.fit_busy -= 1;
                    return reply("503 Service Unavailable", &retry(), b"{\"error\":\"busy\"}");
                }
                let headers: Vec<(&str, String)> = r.receipt.map(|n| ("X-Receipt", n.to_string())).into_iter().collect();
                let mut whole = reply("200 OK", &headers, &r.fit);
                if self.cut_fit {
                    let length = format!("Content-Length: {}", r.fit.len());
                    let at = whole.windows(length.len()).position(|w| w == length.as_bytes()).unwrap();
                    whole.splice(at..at + length.len(), format!("Content-Length: {}", r.fit.len() + 10).into_bytes());
                }
                whole
            }
            ("POST", "/api/synced") if self.confirm_status.is_some() => reply(self.confirm_status.unwrap(), &retry(), b"{\"error\":\"busy\"}"),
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
            ("PUT", "/api/workouts") if self.refuse_workout => reply("422 Unprocessable Entity", &[], b"{\"error\":\"bad_workout\"}"),
            ("PUT", "/api/workouts") if self.workout_busy > 0 => {
                self.workout_busy -= 1;
                reply("503 Service Unavailable", &retry(), b"{\"error\":\"busy\"}")
            }
            ("PUT", "/api/workouts") => {
                self.workout = Some(body);
                reply("204 No Content", &[], b"")
            }
            ("GET", "/api/workouts") if self.garbled_today => reply("200 OK", &[], b"{\"store\":"),
            ("GET", "/api/workouts") => reply("200 OK", &[], br#"{"store":"ok","workout":{"name":"Threshold 2x20","minutes":70,"steps":5}}"#),
            _ => panic!("{method} {path}"),
        }
    }
}

/// The phone: the data source, its secrets and files, the Swift module's
/// pipe to `bike`, and the cloud.
#[derive(Clone, Copy)]
enum CloudPut {
    NoAnswer,
    Status(u16),
}

struct Phone {
    vana: Vana,
    store: Store,
    bike: Bike,
    strava: strava::Strava,
    files: HashMap<String, Vec<u8>>,
    refuse: HashMap<String, &'static str>,
    /// The cloud's workout: its ETag and its codec bytes.
    cloud_workout: Option<(String, Vec<u8>)>,
    cloud_status: Option<u16>,
    /// Background-transfer calls, in order; the phone's log's apart.
    transfers: Vec<Json>,
    logs: Vec<Json>,
    transfer_error: Option<&'static str>,
    ops: Vec<Json>,
    events: Vec<Json>,
    /// The peripheral's connection, and the channel open in it (0: none).
    linked: bool,
    channel: u32,
    opened: u32,
    /// The requests the channel serves, in order, before it drops.
    drop_after: Option<Vec<&'static str>>,
    /// Requests that said the data module had heard nothing yet.
    fresh: usize,
    /// The pairing's last order was Rest.
    resting: bool,
    /// The module pairs through the accessory sheet, and iOS holds an accessory.
    sheet: bool,
    accessory: bool,
    cloud_gets: u32,
    put_answer: CloudPut,
    puts: Vec<String>,
    puts_with_channel_open: Vec<bool>,
    /// How many device requests came before each direct upload.
    heard_at_put: Vec<usize>,
    in_cloud: HashMap<String, Vec<u8>>,
    /// Writes of the manifest.
    manifest_writes: usize,
    /// The phone's clock, as the Swift module reads it.
    clock: f64,
    /// The phone's zone, minutes east of UTC; none from an older module.
    offset_min: Option<i64>,
    /// The app is on screen: no wake's time runs out.
    shown: bool,
    /// How much the bike had heard each time the cloud was asked.
    heard_at_cloud: Vec<usize>,
}

fn ok(v: Json) -> Outcome {
    Outcome::Response(Response { status: 200, headers: Vec::new(), body: v.to_string().into_bytes() })
}

fn failed(why: &str) -> Outcome {
    Outcome::Response(Response { status: 500, headers: Vec::new(), body: why.as_bytes().to_vec() })
}

impl Phone {
    fn new(bike: Bike, token: bool) -> Phone {
        let mut secrets = vec![(BOND.to_string(), b"bonded".to_vec())];
        if token {
            secrets.push((CLOUD_TOKEN.to_string(), b"t0ken".to_vec()));
        }
        Phone::with(bike, secrets)
    }

    fn with(bike: Bike, secrets: Vec<(String, Vec<u8>)>) -> Phone {
        Phone {
            resting: false,
            sheet: false,
            accessory: false,
            cloud_gets: 0,
            put_answer: CloudPut::NoAnswer,
            puts: Vec::new(),
            puts_with_channel_open: Vec::new(),
            heard_at_put: Vec::new(),
            in_cloud: HashMap::new(),
            manifest_writes: 0,
            clock: NOW_MS,
            offset_min: Some(-300),
            shown: false,
            heard_at_cloud: Vec::new(),
            store: Store::new(Vana::default().grants(), secrets),
            vana: Vana::default(),
            bike,
            strava: strava::Strava::default(),
            files: HashMap::new(),
            refuse: HashMap::new(),
            cloud_workout: None,
            cloud_status: None,
            transfers: Vec::new(),
            logs: Vec::new(),
            transfer_error: None,
            ops: Vec::new(),
            events: vec![json!({ "powered": "on" })],
            linked: false,
            channel: 0,
            opened: 0,
            drop_after: None,
            fresh: 0,
        }
    }

    /// The rider taps Set Up on the accessory sheet.
    fn set_up(&mut self) -> &mut Phone {
        self.accessory = true;
        self.events.push(json!({ "accessory": true }));
        self.events.push(json!({ "sheet": "closed" }));
        self
    }

    fn near(&mut self) -> &mut Phone {
        self.linked = true;
        self.bike.acked = None;
        self.events.push(json!({ "connected": "VANA" }));
        self.events.push(json!({ "bonded": true }));
        self.events.push(json!({ "revision": self.bike.revision }));
        self
    }

    /// The device's revision moves, as a ride ends, and it notifies.
    fn ride_ends(&mut self) -> &mut Phone {
        self.bike.revision += 1;
        self.events.push(json!({ "revision": self.bike.revision }));
        self
    }

    fn close_channel(&mut self) {
        if self.channel != 0 {
            self.events.push(json!({ "closed": self.channel }));
            self.channel = 0;
        }
    }

    fn leave(&mut self) {
        self.close_channel();
        self.linked = false;
        self.events.push(json!({ "disconnected": "supervision timeout" }));
    }

    /// The app launched again: nothing kept but its files and secrets; iOS
    /// restores the connected peripheral.
    fn relaunch(&mut self) {
        self.vana = Vana::default();
        self.events.push(json!({ "powered": "on" }));
        self.channel = 0;
        if self.linked {
            self.near();
        }
    }

    /// A new data module in the same process, as a dev client's Open
    /// Project or an update of the data module brings: the Swift module, its
    /// link and its channel stay, and the events it held were the old one's.
    fn new_module(&mut self) {
        self.vana = Vana::default();
    }

    /// Where the link stands, as the Swift module tells a data module that
    /// has heard nothing from it yet.
    fn standing(&self) -> Vec<Json> {
        let mut events = vec![json!({ "mode": if self.sheet { "sheet" } else { "scan" } })];
        if self.sheet {
            events.push(json!({ "accessory": self.accessory }));
            events.push(json!({ "foreground": true }));
        }
        events.push(json!({ "powered": "on" }));
        if self.linked {
            events.push(json!({ "connected": "VANA" }));
            events.push(json!({ "bonded": true }));
            events.push(json!({ "revision": self.bike.revision }));
        }
        events
    }

    /// The channels the module opened.
    fn channels(&self) -> u32 {
        self.opened
    }

    fn storage(&mut self, payload: &[u8]) -> Outcome {
        let v: Json = serde_json::from_slice(payload).unwrap();
        let path = v["args"]["path"].as_str().unwrap().to_string();
        let bytes = || serde_json::from_value::<Vec<u8>>(v["args"]["bytes"].clone()).unwrap();
        let op = v["op"].as_str().unwrap();
        if let Some(e) = self.refuse.get(&format!("{op} {path}")) {
            return Outcome::Storage(json!({ "error": e }).to_string().into_bytes());
        }
        let answer = match op {
            "fs.readFile" => self.files.get(&path).map_or(json!({ "error": "ENOENT" }), |b| json!({ "base64": B64.encode(b) })),
            "fs.writeFile" | "fs.atomicWriteFile" => {
                self.manifest_writes += usize::from(path == MANIFEST);
                self.files.insert(path, bytes());
                Json::Null
            }
            "fs.appendFile" => {
                self.files.entry(path).or_default().extend(bytes());
                Json::Null
            }
            "fs.stat" => self.files.get(&path).map_or(json!({ "error": "ENOENT" }), |b| json!({ "size": b.len() })),
            "fs.rm" => self.files.remove(&path).map_or(json!({ "error": "ENOENT" }), |_| Json::Null),
            op => panic!("{op}"),
        };
        Outcome::Storage(answer.to_string().into_bytes())
    }

    fn reply(&mut self, mut v: Json) -> Outcome {
        v["events"] = Json::Array(std::mem::take(&mut self.events));
        v["unix_ms"] = json!(self.clock);
        if let Some(m) = self.offset_min {
            v["utc_offset_min"] = json!(m);
        }
        ok(v)
    }

    /// The channel ends under the pass: `why` as the Swift module says who ended it.
    fn drop_channel(&mut self, why: &str) -> Outcome {
        self.close_channel();
        failed(why)
    }

    fn swift(&mut self, op: &Json) -> Outcome {
        if op["fresh"] == true {
            self.fresh += 1;
            self.events = self.standing();
        }
        for order in op["do"].as_array().into_iter().flatten() {
            self.ops.push(json!({ "op": order }));
            match order.as_str().unwrap() {
                "look" => self.resting = false,
                "rest" => {
                    self.resting = true;
                    if self.linked {
                        self.leave();
                    }
                }
                "remove" if self.accessory => {
                    self.accessory = false;
                    self.events.push(json!({ "accessory": false }));
                }
                _ => {}
            }
        }
        match op["op"].as_str().unwrap() {
            "events" => self.reply(json!({})),
            "exchange" => {
                if self.channel == 0 || op["channel"].as_u64() != Some(self.channel.into()) {
                    return failed("channel closed");
                }
                // As a wake that ran out of time ends it.
                if self.drop_after.as_ref().is_some_and(Vec::is_empty) {
                    return self.drop_channel("the app's background time ended");
                }
                let send = B64.decode(op["send"].as_str().unwrap()).unwrap();
                let bike = &mut self.bike;
                let served = bike.heard.len();
                let frames = device(&send, |plain| bike.serve(plain));
                let heard = self.bike.heard[served..].last().cloned().unwrap_or_default();
                if let Some(drop_after) = self.drop_after.as_mut() {
                    let wanted = drop_after.remove(0);
                    assert!(heard.starts_with(wanted), "the channel served {heard}, not {wanted}");
                }
                if !self.shown && self.bike.too_long.iter().any(|id| heard == format!("GET /api/activities/{id}.fit")) {
                    return self.drop_channel("the app's background time ended");
                }
                self.reply(json!({ "frames": B64.encode(frames) }))
            }
            "open" => {
                self.ops.push(op.clone());
                if !self.linked {
                    return failed("not connected");
                }
                self.close_channel();
                self.opened += 1;
                self.channel = self.opened;
                self.events.push(json!({ "opened": 129, "channel": self.channel }));
                self.reply(json!({}))
            }
            "close" => {
                self.ops.push(op.clone());
                self.close_channel();
                self.reply(json!({}))
            }
            "ack" => {
                self.ops.push(op.clone());
                if !self.linked {
                    return failed("not connected");
                }
                self.bike.acked = op["revision"].as_u64().map(|n| n as u32);
                self.reply(json!({}))
            }
            _ => {
                self.ops.push(op.clone());
                self.reply(json!({}))
            }
        }
    }

    fn cloud(&mut self, request: &Request) -> Outcome {
        assert!(request.headers.iter().any(|(k, v)| k == "Authorization" && v.starts_with("Bearer ")));
        if request.method == "PUT" {
            return self.put(request);
        }
        assert_eq!(request.url, "https://sync.cycling.computer/v1/workout");
        self.cloud_gets += 1;
        self.heard_at_cloud.push(self.bike.heard.len());
        if let Some(status) = self.cloud_status {
            return Outcome::Response(Response { status, headers: Vec::new(), body: Vec::new() });
        }
        Outcome::Response(match &self.cloud_workout {
            Some((etag, codec)) => Response { status: 200, headers: vec![("ETag".into(), etag.clone())], body: codec.clone() },
            None => Response { status: 204, headers: Vec::new(), body: Vec::new() },
        })
    }

    fn put(&mut self, request: &Request) -> Outcome {
        assert!(request.body.is_empty() && request.timeout_ms.is_some());
        let file = request.body_from.as_ref().expect("a ride goes up from its file");
        self.puts.push(request.url.clone());
        self.puts_with_channel_open.push(self.channel != 0);
        self.heard_at_put.push(self.bike.heard.len());
        let CloudPut::Status(status) = self.put_answer else {
            return Outcome::Failed { kind: FailureKind::Network, message: "The network connection was lost.".into() };
        };
        if (200..300).contains(&status) {
            self.in_cloud.insert(request.url.clone(), self.files[file].clone());
        }
        Outcome::Response(Response { status, headers: Vec::new(), body: Vec::new() })
    }

    fn run(&mut self, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let answer = self.vana.answer(&mut self.store, source, args);
        self.drive(source, args, answer)
    }

    /// Answer each request `source` sends until it settles.
    fn drive(&mut self, source: &str, args: &[Value], mut answer: Result<Answer, DataError>) -> Result<Answer, DataError> {
        loop {
            let Ok(Answer::Later(request)) = &answer else { return answer };
            let outcome = self.outcome(&request.clone());
            answer = self.vana.parse(&mut self.store, source, args, outcome);
        }
    }

    fn outcome(&mut self, request: &Request) -> Outcome {
        if request.is_auth() || request.url.starts_with(crate::strava::API) {
            self.strava.serve(request, self.clock)
        } else if let Some(payload) = &request.storage {
            self.storage(payload)
        } else if request.is_native() {
            let body: Json = serde_json::from_slice(&request.body).unwrap();
            let log = body["args"]["id"].as_str().is_some_and(|id| id.starts_with("log:"));
            if body.get("extension").is_some() && log {
                self.logs.push(body.clone());
                ok(json!({ "id": body["args"]["id"], "result": "" }))
            } else if body.get("extension").is_some() {
                self.transfers.push(body.clone());
                match self.transfer_error {
                    Some(e) if body["send"] == "backgroundFetch" => ok(json!({ "error": e })),
                    _ => ok(json!({ "id": body["args"]["id"], "result": "" })),
                }
            } else {
                self.swift(&body)
            }
        } else {
            self.cloud(request)
        }
    }

    fn later(&mut self, ms: f64) -> &mut Phone {
        self.clock += ms;
        self
    }

    /// The device reminds the phone of a revision it has not acknowledged,
    /// every 30 s while no ride holds it, as `app::sync` does.
    fn remind(&mut self) -> &mut Phone {
        if self.reminds() {
            self.events.push(json!({ "revision": self.bike.revision }));
        }
        self
    }

    fn reminds(&self) -> bool {
        self.linked && !self.bike.riding && self.bike.acked != Some(self.bike.revision)
    }

    fn settle(&mut self, source: &str, args: &[Value]) -> View {
        let Ok(Answer::Now(v)) = self.run(source, args) else { panic!("{source} did not settle") };
        let view = self.vana.view();
        assert_eq!(v, view.to_value());
        view
    }

    fn pass(&mut self) -> View {
        self.settle("pass", &[])
    }

    /// The pass the app runs as it comes to the front.
    fn opened(&mut self) -> View {
        self.shown = true;
        let v = self.settle("pass", &[Value::str("app")]);
        self.shown = false;
        v
    }

    /// A background fetch ended with these HTTP statuses.
    fn landed(&mut self, id: &str, statuses: &[u16]) -> View {
        let ok = !statuses.is_empty() && statuses.iter().all(|s| (200..300).contains(s));
        let statuses = Value::list(statuses.iter().map(|s| Value::Number(f64::from(*s))).collect());
        self.settle("uploaded", &[Value::str(id), Value::Bool(ok), statuses])
    }

    fn device(&mut self) -> View {
        self.settle("device", &[Value::Number(0.0)])
    }

    fn manifest(&self) -> Manifest {
        match Manifest::read(&self.files[MANIFEST]) {
            Read::Read(m) => m,
            Read::Bad(_) => panic!("the manifest does not read"),
        }
    }

    /// The background fetches started, by id.
    fn uploads(&self) -> Vec<String> {
        self.transfers.iter().filter(|t| t["send"] == "backgroundFetch").map(|t| t["args"]["id"].as_str().unwrap().to_string()).collect()
    }

    fn heard(&self, prefix: &str) -> usize {
        self.bike.heard.iter().filter(|h| h.starts_with(prefix)).count()
    }

    fn op(&self, name: &str) -> Vec<&Json> {
        self.ops.iter().filter(|o| o["op"] == name).collect()
    }
}

fn two_rides() -> Bike {
    Bike {
        rides: vec![
            Ride { receipt: Some(7), ..ride("i0-16", 16, 1_795_400_000, fit(3000, 0xbeef)) },
            ride("f12-17", 17, 1_795_500_720, fit(500, 0x1234)),
        ],
        ..Bike::default()
    }
}

fn kept(m: &Manifest, name: &str) -> (Option<u32>, bool) {
    match &m.rides[name] {
        RideEntry::Kept { confirm, uploaded, .. } => (confirm.map(|r| r.receipt), *uploaded),
        other => panic!("{name} not kept: {other:?}"),
    }
}

#[test]
fn a_pass_keeps_each_ride_once_confirms_its_receipt_and_uploads_it() {
    let mut phone = Phone::new(two_rides(), true);
    let v = phone.near().pass();
    assert_eq!(phone.files["app:/data/ride-ride16-1795400000.fit"], phone.bike.rides[0].fit);
    assert_eq!(phone.files["app:/data/ride-ride17-1795500720.fit"], phone.bike.rides[1].fit);
    assert_eq!(phone.heard("POST /api/synced?activity=i0-16&receipt=7&crc=48879"), 1, "{:?}", phone.bike.heard);
    assert_eq!(phone.heard("POST /api/synced"), 1, "a durable ride needs no receipt");
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000"), (None, false));
    assert_eq!(phone.uploads(), ["ride:0:ride16-1795400000", "ride:0:ride17-1795500720"]);
    let upload = &phone.transfers[0]["args"]["requests"][0];
    assert_eq!(upload["url"], "https://sync.cycling.computer/v1/rides/ride16-1795400000.fit");
    assert_eq!(upload["method"], "PUT");
    assert_eq!(upload["bodyFrom"], "app:/data/ride-ride16-1795400000.fit");
    assert_eq!(upload["headers"][0]["value"], "Bearer t0ken");
    assert_eq!((v.status.as_str(), v.line.as_str()), ("Connected", "Synced 06:12"));
    assert_eq!(v.rides, "2 on phone · 2 uploading");
    assert!(v.connected && !v.failed);
    assert_eq!(phone.op("ack").last().unwrap()["revision"], phone.bike.revision, "a full pass acknowledges its revision");
    assert_eq!(phone.op("close").len(), 1, "the pass lets its channel go");

    phone.pass();
    assert_eq!(phone.channels(), 1, "an unchanged revision opens no channel");
    assert_eq!(phone.heard("GET /api/activities/"), 2, "each FIT file once");
    assert_eq!(phone.heard("PUT /api/time"), 1, "the second pass runs on the session the first opened");
    assert_eq!(phone.uploads().len(), 2, "a fetch on its way is not started again");
}

/// The clock carries the phone's zone, which VANA then shows; an older
/// module that does not tell it, or a zone VANA cannot keep, sends the time
/// alone, as before.
#[test]
fn the_clock_carries_the_phones_zone_when_the_module_tells_it() {
    let clocks = |offset_min: Option<i64>| {
        let mut phone = Phone::new(two_rides(), true);
        phone.offset_min = offset_min;
        phone.near().pass();
        phone.bike.heard.iter().filter(|h| h.starts_with("PUT /api/time")).cloned().collect::<Vec<_>>()
    };
    let time = format!("PUT /api/time?unix_ms={}", NOW_MS as u64);
    assert_eq!(clocks(Some(-300)), [format!("{time}&offset_min=-300")]);
    assert_eq!(clocks(Some(345)), [format!("{time}&offset_min=345")]);
    assert_eq!(clocks(None), [time.clone()]);
    assert_eq!(clocks(Some(-310)), [time.clone()]);
    assert_eq!(clocks(Some(900)), [time]);
}

#[test]
fn the_manifest_outlives_the_app() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.relaunch();
    let v = phone.pass();
    assert_eq!(phone.heard("GET /api/activities/"), 2);
    assert_eq!(phone.uploads().len(), 4, "after a relaunch the uploads not yet heard of start again");
    assert_eq!(v.rides, "2 on phone · 2 uploading");
}

#[test]
fn a_receipt_the_channel_lost_is_quoted_on_the_next_pass() {
    let mut phone = Phone::new(two_rides(), true);
    phone.drop_after = Some(vec!["PUT /api/time", "GET /api/activities", "GET /api/activities/"]);
    let v = phone.near().pass();
    assert_eq!((v.status.as_str(), v.line.as_str(), v.failed), ("Connected", "Not synced yet", false), "the link outlives the channel");
    assert!(phone.op("ack").is_empty(), "a pass cut short acknowledges nothing");
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000"), (Some(7), false));
    phone.drop_after = None;
    let v = phone.pass();
    assert_eq!(phone.heard("POST /api/synced?activity=i0-16&receipt=7"), 1);
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 1, "the kept copy is not downloaded again");
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000"), (None, false));
    assert_eq!(v.line, "Synced 06:12");
}

#[test]
fn a_ride_id_reused_after_a_journal_clear_is_still_pulled() {
    let mut phone = Phone::new(Bike { rides: vec![ride("i0-1", 1, 1_795_400_000, fit(100, 1))], ..Bike::default() }, true);
    phone.near().pass();
    phone.bike.rides = vec![ride("i0-1", 1, 1_795_480_000, fit(200, 2))];
    phone.ride_ends().pass();
    assert_eq!(phone.heard("GET /api/activities/i0-1.fit"), 2);
    assert_eq!(phone.files["app:/data/ride-ride1-1795480000.fit"], phone.bike.rides[0].fit);
    assert_eq!(phone.manifest().rides.len(), 2, "both rides are kept");
}

/// The device keeps its newest three card rides once the phone confirmed
/// them: a ride it stops listing stays kept here and is never asked for.
#[test]
fn a_ride_the_device_no_longer_lists_after_its_receipt_stays_on_the_phone() {
    let card = |id, n: u32, start, receipt| Ride { receipt: Some(receipt), ..ride(id, n, start, fit(100 + n as usize, n as u16)) };
    let rides = vec![
        card("b0-1", 1, 1_795_100_000, 11),
        card("b0-2", 2, 1_795_200_000, 12),
        card("b0-3", 3, 1_795_300_000, 13),
        card("b0-4", 4, 1_795_400_000, 14),
    ];
    let mut phone = Phone::new(Bike { rides, ..Bike::default() }, true);
    phone.near().pass();
    assert_eq!(phone.heard("POST /api/synced"), 4, "each card ride confirmed by its receipt");
    phone.bike.rides.remove(0);
    phone.ride_ends().pass();
    let m = phone.manifest();
    assert_eq!(kept(&m, "ride1-1795100000").0, None);
    assert_eq!(phone.heard("GET /api/activities/b0-1.fit"), 1, "never asked for again");
    assert_eq!(phone.files["app:/data/ride-ride1-1795100000.fit"], fit(101, 1));
    let listed: Vec<Listed> = phone.bike.rides.iter().map(|r| Listed { id: r.id.into(), ride: r.ride, start: r.start }).collect();
    assert_eq!(m.phone_only(&listed), ["ride1-1795100000"]);
    assert_eq!(m.kept_as(&phone_id("ride1-1795100000")), Some("ride1-1795100000"));
    assert_eq!(m.kept_as("b0-1"), Some("ride1-1795100000"));
}

#[test]
fn a_phone_only_id_names_only_a_plain_kept_name_and_forgetting_keeps_the_rest() {
    assert_eq!(phone_name(&phone_id("ride5-1795100000")), Some("ride5-1795100000"));
    assert_eq!(phone_name("b0-5"), None, "a device id");
    assert_eq!(phone_name("phone-../sync.json"), None);
    let mut m: Manifest = serde_json::from_value(json!({ "rides": {
        "ride5-1795100000": { "state": "kept", "id": "b0-5", "confirm": null, "uploaded": true },
        "ride6-1795200000": { "state": "waiting", "fault": "device", "why": "busy", "attempts": 1, "next_ms": 0 }
    } }))
    .unwrap();
    assert_eq!(m.forget_kept("ride6-1795200000"), None, "only a kept ride");
    assert!(matches!(m.forget_kept("ride5-1795100000"), Some(RideEntry::Kept { .. })));
    assert_eq!(m.rides.len(), 1);
    assert!(m.phone_only(&[]).is_empty());
}

#[test]
fn a_ride_the_device_refuses_is_skipped_and_the_rest_still_syncs() {
    let mut bike = two_rides();
    bike.rides[0].refused = Some(("422 Unprocessable Entity", "no_clock"));
    let mut phone = Phone::new(bike, true);
    phone.cloud_workout = Some(("\"a\"".into(), b"VW".to_vec()));
    let v = phone.near().pass();
    assert_eq!(phone.manifest().rides["ride16-1795400000"], RideEntry::Refused { why: "no_clock".into() });
    assert_eq!(kept(&phone.manifest(), "ride17-1795500720"), (None, false), "the next ride still syncs");
    assert_eq!(phone.bike.workout.as_deref(), Some(&b"VW"[..]), "the workout still goes");
    assert_eq!((v.line.as_str(), v.failed), ("Synced 06:12", false));
    assert_eq!(v.rides, "1 on phone · 1 uploading · 1 skipped");

    assert_eq!(phone.bike.acked, Some(phone.bike.revision), "a refusal for good leaves nothing to wait for");

    phone.ride_ends();
    for _ in 0..3 {
        phone.later(BACKOFF_MS[3]).remind().pass();
    }
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 1, "asked for once, then left alone");
}

#[test]
fn a_workout_the_device_refuses_is_skipped_and_the_revision_still_acked() {
    let mut phone = Phone::new(Bike { refuse_workout: true, ..Bike::default() }, true);
    phone.cloud_workout = Some(("\"a\"".into(), b"VW".to_vec()));
    let v = phone.near().pass();
    assert_eq!(v.workout, "Refused by the bike computer");
    assert!(!v.failed);
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
    for _ in 0..PASSES_PER_REFUSAL + 1 {
        phone.pass();
    }
    assert_eq!(phone.heard("PUT /api/workouts"), PASSES_PER_REFUSAL as usize, "bounded per ETag");
    phone.bike.refuse_workout = false;
    phone.cloud_workout = Some(("\"b\"".into(), b"VW2".to_vec()));
    let v = phone.pass();
    assert_eq!(v.workout, "Threshold 2x20 on bike", "a new workout is tried afresh");
}

#[test]
fn the_workout_goes_to_the_bike_once_per_etag() {
    let mut phone = Phone::new(Bike::default(), true);
    let v = phone.near().pass();
    assert_eq!(phone.heard("PUT /api/workouts"), 0, "the cloud has none");
    assert_eq!(v.workout, "None from the cloud");
    let codec = vec![b'V', b'W', 1, 0, 0xff, 0x80];
    phone.cloud_workout = Some(("\"a\"".into(), codec.clone()));
    let v = phone.pass();
    assert_eq!(phone.bike.workout.as_ref(), Some(&codec), "the codec bytes, unchanged");
    assert_eq!(v.workout, "Threshold 2x20 on bike");
    phone.pass();
    assert_eq!(phone.heard("PUT /api/workouts"), 1);
    phone.cloud_workout = Some(("\"b\"".into(), codec));
    phone.pass();
    assert_eq!(phone.heard("PUT /api/workouts"), 2);
}

#[test]
fn a_cloud_that_refuses_the_token_says_so() {
    let mut phone = Phone::new(Bike::default(), true);
    phone.cloud_status = Some(401);
    let v = phone.near().pass();
    assert!(v.failed);
    assert_eq!(v.line, "The cloud refused this phone. Open the link from cycling.computer again.");
    phone.cloud_status = Some(503);
    let v = phone.pass();
    assert_eq!((v.line.as_str(), v.failed), ("Synced 06:12", false), "an unreachable cloud is no failure; the next pass asks again");
}

#[test]
fn an_upload_that_lands_is_marked_and_retired_and_one_that_fails_starts_again() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    let v = phone.settle("uploaded", &[Value::str("ride:0:ride16-1795400000"), Value::Bool(true)]);
    assert_eq!(v.rides, "2 on phone · 1 uploading");
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000"), (None, true));
    assert_eq!(phone.transfers.last().unwrap()["send"], "retireBackgroundFetch");
    assert_eq!(phone.transfers.last().unwrap()["args"]["id"], "ride:0:ride16-1795400000");

    phone.run("uploaded", &[Value::str("ride:0:ride17-1795500720"), Value::Bool(false)]).unwrap();
    assert_eq!(kept(&phone.manifest(), "ride17-1795500720"), (None, false));
    phone.run("upload", &[]).unwrap();
    assert_eq!(phone.uploads(), ["ride:0:ride16-1795400000", "ride:0:ride17-1795500720", "ride:0:ride17-1795500720"]);
    let v = phone.settle("uploaded", &[Value::str("ride:0:ride17-1795500720"), Value::Bool(true)]);
    assert_eq!(v.rides, "2 on phone · all in cloud");
}

/// An earlier build's trace upload lands under an id this build does not
/// know: it is retired, so it stops coming back at each launch.
#[test]
fn an_upload_this_build_does_not_know_is_retired() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.settle("uploaded", &[Value::str("trace:0:000008-cb3576aa"), Value::Bool(true)]);
    assert_eq!(phone.transfers.last().unwrap()["send"], "retireBackgroundFetch");
    assert_eq!(phone.transfers.last().unwrap()["args"]["id"], "trace:0:000008-cb3576aa");
}

#[test]
fn an_upload_that_did_not_start_is_tried_again_without_a_relaunch() {
    let mut phone = Phone::new(two_rides(), true);
    phone.transfer_error = Some("QuotaExceededError");
    phone.near().pass();
    assert_eq!(phone.uploads().len(), 4, "each tried as it is kept and again as the pass ends");
    phone.transfer_error = None;
    phone.run("upload", &[]).unwrap();
    assert_eq!(phone.uploads().len(), 6, "both start again");
    phone.run("upload", &[]).unwrap();
    assert_eq!(phone.uploads().len(), 6, "and only once they are on their way");
}

#[test]
fn without_a_cloud_token_the_rides_stay_on_the_phone() {
    let mut phone = Phone::new(two_rides(), false);
    let v = phone.near().pass();
    assert!(phone.uploads().is_empty());
    assert_eq!(v.rides, "2 on phone · cloud not connected");
    assert_eq!(v.workout, "Cloud not connected");
    let Ok(Answer::Now(_)) = phone.run("cloud", &[Value::str(" t0ken ")]) else { panic!() };
    assert_eq!(phone.store.get(CLOUD_TOKEN), Some("t0ken"));
    phone.run("upload", &[]).unwrap();
    assert_eq!(phone.uploads().len(), 2);
}

#[test]
fn a_manifest_that_does_not_read_is_kept_aside_before_a_new_one_replaces_it() {
    let mut phone = Phone::new(two_rides(), true);
    phone.files.insert(MANIFEST.into(), b"{not json".to_vec());
    phone.near().pass();
    assert_eq!(phone.files[MANIFEST_BAD], b"{not json");
    assert_eq!(phone.manifest().rides.len(), 2);
}

#[test]
fn a_manifest_an_earlier_build_kept_traces_in_still_reads() {
    let mut phone = Phone::new(two_rides(), true);
    let earlier = r#"{"rides":{},"traces":{"boot-8":{"bytes_local":10,"size":10,"state":{"state":"complete","uploaded":false}}},"acked":3}"#;
    phone.files.insert(MANIFEST.into(), earlier.as_bytes().to_vec());
    phone.near().pass();
    assert!(!phone.files.contains_key(MANIFEST_BAD));
    assert_eq!(phone.manifest().rides.len(), 2);
    assert!(phone.uploads().iter().all(|u| u.starts_with("ride:")), "{:?}", phone.uploads());
    assert!(!String::from_utf8_lossy(&phone.files[MANIFEST]).contains("traces"));
}

#[test]
fn a_manifest_that_cannot_be_read_is_never_overwritten() {
    let mut phone = Phone::new(two_rides(), true);
    phone.files.insert(MANIFEST.into(), b"{\"rides\":{}}".to_vec());
    phone.refuse.insert(format!("fs.readFile {MANIFEST}"), "EACCES");
    let v = phone.near().pass();
    assert_eq!(phone.files[MANIFEST], b"{\"rides\":{}}");
    assert_eq!(phone.heard("GET /api/activities"), 0, "nothing is pulled that could not be recorded");
    assert!(v.failed);
    assert_eq!(v.line, "This phone could not read its sync record (EACCES).");
    assert!(!phone.reminds(), "the phone can do nothing more for the revision: the device stops waking it");
    let writes = |p: &Phone| p.files.get(MANIFEST).cloned();
    let before = writes(&phone);
    phone.settle("upload", &[]);
    assert_eq!(writes(&phone), before);
}

#[test]
fn a_late_second_read_does_not_overwrite_the_manifest_in_hand() {
    let mut phone = Phone::new(two_rides(), true);
    let Ok(Answer::Later(tab_read)) = phone.vana.answer(&mut phone.store, "device", &[Value::Number(0.0)]) else { panic!() };
    let stale = phone.storage(tab_read.storage.as_ref().unwrap());
    phone.near().pass();
    assert_eq!(phone.manifest().rides.len(), 2);
    phone.vana.parse(&mut phone.store, "device", &[Value::Number(0.0)], stale).unwrap();
    phone.pass();
    assert_eq!(phone.heard("GET /api/activities/"), 2, "the rides in hand are not forgotten and pulled again");
}

#[test]
fn a_pass_with_no_channel_only_uploads() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.leave();
    phone.transfers.clear();
    phone.vana.enqueued.clear();
    let heard = phone.bike.heard.len();
    let v = phone.pass();
    assert_eq!(phone.bike.heard.len(), heard, "nothing goes to a bike computer that is not there");
    assert_eq!(phone.uploads().len(), 2, "the cloud needs no bike computer");
    assert_eq!((v.status.as_str(), v.line.as_str()), ("Not Connected", "Synced 06:12"), "the last sync stands");
}

#[test]
fn a_ride_list_taken_while_the_device_indexes_is_not_acked() {
    let mut phone = Phone::new(Bike { indexing: 1, ..two_rides() }, true);
    phone.near().pass();
    assert_eq!(phone.manifest().rides.len(), 1, "the ride listed so far is taken");
    assert!(phone.op("ack").is_empty(), "a list the device was still indexing is no full pass");
    phone.remind().pass();
    assert_eq!(phone.manifest().rides.len(), 2);
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
}

#[test]
fn a_receipt_the_device_does_not_confirm_is_asked_again_after_a_backoff() {
    let mut phone = Phone::new(two_rides(), true);
    phone.bike.confirm_status = Some("500 Internal Server Error");
    let v = phone.near().pass();
    assert_eq!(phone.bike.acked, Some(phone.bike.revision), "the plan ran: the device keeps the ride without its receipt");
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000").0, Some(7), "the receipt waits");
    assert_eq!((v.line.as_str(), v.failed), ("The bike computer did not confirm a ride (busy). Trying again at 06:12.", true));
    phone.later(BACKOFF_MS[0] - 1000.0).remind().pass();
    phone.relaunch();
    phone.remind().pass();
    assert_eq!(phone.heard("POST /api/synced"), 1, "not asked again before its backoff, relaunch or not");
    phone.later(1000.0).remind().pass();
    assert_eq!(phone.heard("POST /api/synced"), 2, "asked again once it ends");
    phone.later(BACKOFF_MS[1] - 1000.0).remind().pass();
    assert_eq!(phone.heard("POST /api/synced"), 2, "each failure waits longer");
    phone.bike.confirm_status = None;
    phone.later(1000.0).remind().pass();
    assert_eq!(phone.heard("POST /api/synced"), 3);
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000").0, None);
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 1, "the kept copy is never downloaded again");

    let mut phone = Phone::new(two_rides(), true);
    phone.bike.confirm_status = Some("409 Conflict");
    phone.near().pass();
    assert!(phone.op("ack").is_empty(), "another export since: no ack");
    phone.bike.confirm_status = None;
    phone.remind().pass();
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 2, "the next pass pulls the export again");
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000").0, None);
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
}

#[test]
fn a_ride_the_phone_cannot_save_waits_out_a_backoff_across_a_relaunch_and_is_never_skipped() {
    let mut phone = Phone::new(two_rides(), true);
    let fit = "fs.writeFile app:/data/ride-ride16-1795400000.fit";
    phone.refuse.insert(fit.into(), "ENOSPC");
    let v = phone.near().pass();
    assert!(v.failed);
    assert_eq!(v.line, "This phone could not save a file (ENOSPC).");
    assert_eq!(kept(&phone.manifest(), "ride17-1795500720"), (None, false), "the next ride still comes");
    assert_eq!(phone.bike.acked, Some(phone.bike.revision), "the plan ran: a full phone does not wake every 30 s");
    assert!(!phone.reminds());

    // Every wait ends later than the one before, up to an hour, and the
    // ride is downloaded only once each ends, relaunch or not.
    let mut pulls = 1;
    for (i, wait) in BACKOFF_MS.iter().chain([BACKOFF_MS[3]; 3].iter()).enumerate() {
        let RideEntry::Waiting(b) = &phone.manifest().rides["ride16-1795400000"] else { panic!("the ride gave up") };
        assert_eq!((b.fault, b.attempts, b.next_ms), (Fault::Storage, i as u32 + 1, phone.clock + wait), "attempt {}", i + 1);
        phone.later(wait - 1000.0).remind().pass();
        if i == 2 {
            phone.relaunch();
            let v = phone.remind().pass();
            assert_eq!((v.line.as_str(), v.failed), ("This phone could not save a ride (ENOSPC). Trying again at 06:24.", true), "the relaunch still says why");
            assert_eq!(v.rides, "1 on phone · 1 uploading · 1 waiting");
        }
        assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), pulls, "not before its backoff ends");
        phone.later(1000.0).remind().pass();
        pulls += 1;
        assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), pulls, "once it ends");
    }

    phone.refuse.remove(fit);
    phone.later(BACKOFF_MS[3]).remind().pass();
    assert_eq!(phone.files["app:/data/ride-ride16-1795400000.fit"], phone.bike.rides[0].fit);
    let v = phone.pass();
    assert_eq!((v.line.as_str(), v.failed, v.rides.as_str()), ("Synced 11:24", false, "2 on phone · 2 uploading"));
}

#[test]
fn a_download_cut_short_every_time_waits_and_is_never_skipped() {
    let mut phone = Phone::new(Bike { cut_fit: true, ..two_rides() }, true);
    phone.near().pass();
    for wait in BACKOFF_MS.iter().chain([BACKOFF_MS[3]; 2].iter()) {
        phone.later(*wait).remind().pass();
    }
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 7);
    assert_eq!(phone.heard("GET /api/activities/f12-17.fit"), 7, "each ride waits on its own, the pass goes on");
    assert!(phone.files.keys().all(|f| !f.ends_with(".fit")), "no partial file is kept");
    assert!(matches!(&phone.manifest().rides["ride16-1795400000"], RideEntry::Waiting(b) if b.fault == Fault::Download));
    phone.bike.cut_fit = false;
    phone.later(BACKOFF_MS[3]).remind().pass();
    assert_eq!(phone.manifest().rides.len(), 2);
}

#[test]
fn a_skip_an_earlier_build_kept_is_tried_again() {
    let mut phone = Phone::new(two_rides(), true);
    let old = br#"{"rides":{"ride16-1795400000":{"state":"skipped","why":"not saved: ENOSPC","attempts":3}},"acked":null}"#;
    phone.files.insert(MANIFEST.into(), old.to_vec());
    phone.near().pass();
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000"), (None, false));
}

#[test]
fn a_pushed_workout_whose_name_does_not_read_back_is_not_pushed_again() {
    let mut phone = Phone::new(Bike { garbled_today: true, ..Bike::default() }, true);
    phone.cloud_workout = Some(("\"a\"".into(), b"VW".to_vec()));
    phone.near().pass();
    phone.remind().pass();
    let v = phone.remind().pass();
    assert_eq!(phone.heard("PUT /api/workouts"), 1, "the PUT took it");
    assert_eq!((v.workout.as_str(), v.failed), ("Workout on bike", false));
}

#[test]
fn a_busy_ride_download_or_receipt_waits_out_a_backoff_and_the_pass_still_acks() {
    let mut phone = Phone::new(Bike { fit_busy: 1, ..two_rides() }, true);
    phone.near().pass();
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 1, "busy is a fault the phone waits out, not a wait inside the pass");
    assert!(matches!(&phone.manifest().rides["ride16-1795400000"], RideEntry::Waiting(b) if b.fault == Fault::Device));
    assert_eq!(kept(&phone.manifest(), "ride17-1795500720"), (None, false));
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));

    let mut phone = Phone::new(Bike { confirm_status: Some("503 Service Unavailable"), ..two_rides() }, true);
    phone.near().pass();
    assert!(matches!(&phone.manifest().rides["ride16-1795400000"], RideEntry::Kept { retry: Some(_), .. }), "a busy receipt waits out its backoff");
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
}

#[test]
fn names_the_device_sends_that_are_not_plain_file_names_are_left_alone() {
    let mut bike = two_rides();
    bike.rides.push(ride("../../x", 18, 1_795_500_800, fit(10, 3)));
    let mut phone = Phone::new(bike, true);
    phone.near().pass();
    assert_eq!(phone.heard("GET /api/activities/.."), 0);
    assert_eq!(phone.manifest().rides.len(), 2);
    assert!(phone.files.keys().all(|f| !f.contains("..")), "{:?}", phone.files.keys());
    for (name, plain) in [("boot-8", true), ("i0-16", true), ("", false), ("a..b", false), ("a/b", false), ("a b", false)] {
        assert_eq!(super::sync::plain_name(name), plain, "{name}");
    }
    assert!(super::sync::plain_name(&"a".repeat(96)) && !super::sync::plain_name(&"a".repeat(97)));
}

#[test]
fn another_cloud_account_gets_every_file_and_the_old_accounts_fetches_do_not_count() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.settle("uploaded", &[Value::str("ride:0:ride16-1795400000"), Value::Bool(true)]);
    assert!(kept(&phone.manifest(), "ride16-1795400000").1);
    let Ok(Answer::Now(_)) = phone.run("cloud", &[Value::str("n3w")]) else { panic!("the token is taken") };
    let m = phone.manifest();
    assert_eq!((kept(&m, "ride16-1795400000").1, kept(&m, "ride17-1795500720").1), (false, false), "the new account has neither");
    let sent: Vec<_> = phone.transfers.iter().filter(|t| t["send"] == "backgroundFetch").skip(2).collect();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|t| t["args"]["requests"][0]["headers"][0]["value"] == "Bearer n3w"));

    phone.settle("uploaded", &[Value::str("ride:0:ride17-1795500720"), Value::Bool(true)]);
    assert!(!kept(&phone.manifest(), "ride17-1795500720").1, "the old token's fetch is not in the new account");
    phone.run("upload", &[]).unwrap();
    assert_eq!(phone.transfers.iter().rfind(|t| t["send"] == "backgroundFetch").unwrap()["args"]["id"], "ride:1:ride17-1795500720");
    phone.settle("uploaded", &[Value::str("ride:1:ride17-1795500720"), Value::Bool(true)]);
    assert!(kept(&phone.manifest(), "ride17-1795500720").1);
}

/// A screen that shows while a pass ends, past its plan, still gets its channel.
#[test]
fn a_screen_that_joins_a_pass_past_its_plan_still_gets_a_channel() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    let wake = [Value::str("wake")];
    let mut answer = phone.vana.answer(&mut phone.store, "pass", &wake);
    loop {
        let Ok(Answer::Later(request)) = &answer else { panic!("the pass ended before its log was saved") };
        let saving_log = request.storage.as_ref().is_some_and(|p| String::from_utf8_lossy(p).contains(super::diag::FILE));
        if saving_log {
            break;
        }
        let outcome = phone.outcome(&request.clone());
        answer = phone.vana.parse(&mut phone.store, "pass", &wake, outcome);
    }
    let Ok(Answer::Now(_)) = phone.vana.answer(&mut phone.store, "hold", &[Value::Bool(true)]) else { panic!("joins the pass") };
    phone.drive("pass", &wake, answer).unwrap();
    assert!(phone.vana.view().ready, "the screen has a session");
    assert_eq!(phone.channels(), 2);
    phone.settle("hold", &[Value::Bool(false)]);
    assert!(!phone.vana.view().ready);
}

/// A screen that lets go while a pass has yet to plan still closes its channel.
#[test]
fn a_screen_that_lets_go_during_a_pass_closes_its_channel() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.settle("hold", &[Value::Bool(true)]);
    let wake = [Value::str("wake")];
    let answer = phone.vana.answer(&mut phone.store, "pass", &wake);
    assert!(matches!(answer, Ok(Answer::Later(_))), "the pass asks before its plan");
    let Ok(Answer::Now(_)) = phone.vana.answer(&mut phone.store, "hold", &[Value::Bool(false)]) else { panic!("joins the pass") };
    phone.drive("pass", &wake, answer).unwrap();
    assert!(!phone.vana.view().ready, "the channel goes with the screen");
}

/// iOS relaunched the app with the peripheral still connected: `standBy`
/// adopts it as a fresh connect, so the data module hears `connected` and
/// the revision, and the module has the channel's PSM and the ack again.
#[test]
fn the_swift_pipe_adopts_a_peripheral_ios_restored_connected() {
    let swift = include_str!("../../modules/apple/VanaLink.swift");
    let body = |name: &str| swift.split(name).nth(1).unwrap().split("\n    }\n").next().unwrap().to_string();
    assert!(body("fileprivate func standBy()").contains("p.state != .disconnected { return use(p) }"), "a held peripheral is used, not passed over");
    assert!(body("private func use(_ p: CBPeripheral)").contains("case .connected: connected(p)"));
    let connected = body("private func connected(_ p: CBPeripheral)");
    assert!(connected.contains(r#"emit(["connected":"#) && connected.contains("discoverServices"));
    assert!(!body("willRestoreState").contains("linked"), "only connected(p) marks the link");
    assert!(body("didDisconnectPeripheral").contains("if looking { central.connect(p) }"), "a rested bike computer is not reconnected");
    assert!(body("func stream(_ s: Stream").contains("closeChannel(Self.peerClosed)"));
    assert_eq!(swift.matches("closeChannel(Self.peerClosed)").count(), 1, "only the device's own close says so");
}

#[test]
fn forgetting_the_bike_computer_keeps_the_rides_on_the_phone() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.run("unpair", &[]).unwrap();
    assert_eq!(phone.heard("DELETE /api/phone"), 1, "the bike computer drops the bond first");
    assert!(phone.resting && !phone.linked, "then the module lets the peripheral go and stops looking");
    let v = phone.device();
    assert!(!v.paired && v.again);
    assert_eq!(v.rides, "2 on phone · 2 uploading");
    assert_eq!(phone.vana.companion.sync, Sync::Idle { last_ms: None });
    phone.relaunch();
    assert!(phone.device().again, "a launch still says to forget Bike Computer in Settings");
}

#[test]
fn through_the_accessory_sheet_vana_offers_it_and_set_up_pairs_with_no_pair_again() {
    let mut phone = Phone::with(two_rides(), vec![(CLOUD_TOKEN.to_string(), b"t0ken".to_vec())]);
    phone.sheet = true;
    let v = phone.device();
    assert_eq!(phone.op("offer").len(), 1, "opened unpaired, VANA offers the sheet");
    assert!(phone.op("look").is_empty(), "nothing is set up to look for");
    assert_eq!((v.paired, v.again, v.line.as_str()), (false, true, "Tap Set Up on the card your phone shows."));
    phone.set_up();
    let v = phone.device();
    assert_eq!(phone.op("look").len(), 1, "set up, it connects by itself");
    assert_eq!(v.line, "Bring the bike computer close and tap Pair Again.");
    phone.near();
    assert!(phone.pass().paired);
    phone.relaunch();
    phone.device();
    assert_eq!(phone.op("offer").len(), 1, "bonded, a launch offers no sheet");
    phone.run("unpair", &[]).unwrap();
    assert_eq!((phone.op("rest").len(), phone.op("remove").len()), (1, 1), "iOS removes the accessory and its keys");
    assert!(!phone.accessory && !phone.linked);
    let v = phone.device();
    assert_eq!((v.paired, v.again, v.sheet), (false, true, true));
    assert_eq!(v.line, "Forgotten. Tap Pair Again to set the bike computer up once more.");
    phone.relaunch();
    phone.device();
    assert_eq!(phone.op("offer").len(), 2, "unpaired, each open offers the sheet again");
}

#[test]
fn through_the_sheet_pair_again_removes_the_accessory_then_offers_it() {
    let mut phone = Phone::new(two_rides(), true);
    (phone.sheet, phone.accessory) = (true, true);
    phone.near().pass();
    phone.leave();
    phone.events.push(json!({ "unbonded": "removed" }));
    let v = phone.device();
    assert_eq!(v.line, "The bike computer forgot this phone. Tap Pair Again to set it up once more.");
    assert_eq!(phone.op("rest").len(), 1, "a bond that failed is not connected to again");
    assert!(phone.op("offer").is_empty(), "iOS still holds the accessory: no sheet by itself");
    phone.run("look", &[]).unwrap();
    let ops: Vec<&str> = phone.ops.iter().map(|o| o["op"].as_str().unwrap()).filter(|o| ["rest", "remove", "offer"].contains(o)).collect();
    assert_eq!(ops, ["rest", "rest", "remove", "offer"], "the sheet shows once iOS removed the accessory");
}

#[test]
fn a_new_iphone_pairs_on_the_first_link_and_then_syncs() {
    let mut phone = Phone::with(two_rides(), vec![(CLOUD_TOKEN.to_string(), b"t0ken".to_vec())]);
    let v = phone.device();
    assert_eq!((v.paired, v.line.as_str()), (false, "Bring the bike computer close and keep VANA open."));
    phone.linked = true;
    phone.events.push(json!({ "connected": "VANA" }));
    let v = phone.device();
    assert_eq!((v.paired, v.status.as_str()), (false, "Pairing"));
    phone.pass();
    assert!(phone.op("open").is_empty(), "nothing asks the device before the bond");
    phone.events.push(json!({ "bonded": true }));
    phone.events.push(json!({ "revision": phone.bike.revision }));
    let v = phone.pass();
    assert_eq!((v.paired, v.line.as_str()), (true, "Synced 06:12"));
    assert_eq!(phone.manifest().rides.len(), 2);
    assert_eq!(phone.store.get(BOND), Some("bonded"));
    phone.relaunch();
    assert!(phone.device().paired, "the bond outlives the app");
}

#[test]
fn a_link_that_fails_for_its_bond_stops_until_pair_again() {
    let lost = "The bike computer forgot this phone. In your phone’s Bluetooth settings, forget Bike Computer, then tap Pair Again.";
    let refused = "The bike computer did not pair. On it, open Phone and tap Forget, then tap Pair Again.";
    for (why, line) in [("removed", lost), ("refused", refused)] {
        let mut phone = Phone::new(two_rides(), true);
        phone.near().pass();
        phone.leave();
        phone.events.push(json!({ "unbonded": why }));
        let v = phone.device();
        assert_eq!((v.paired, v.again, v.failed, v.line.as_str()), (false, true, true, line), "{why}");
        phone.pass();
        assert_eq!(phone.channels(), 1, "{why}: nothing asks the device without a bond");
        phone.run("look", &[]).unwrap();
        assert!(!phone.resting, "{why}: Pair Again looks once more");
        phone.near();
        assert!(phone.pass().paired, "{why}");
    }
}

/// The bike computer forgot this iPhone while iOS kept its keys: each link
/// ends before it encrypts, whatever error iOS gives, and the Swift module
/// says `unbonded: removed` on the second. A wake hears it, as the app may
/// be in the background: the bond reads as lost and the link rests.
#[test]
fn a_bonded_link_the_bike_computer_refuses_reads_as_forgotten_and_rests_from_a_wake() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    let refused = "CBErrorDomain 7: The specified device has disconnected from us. (not encrypted)";
    phone.close_channel();
    phone.events.push(json!({ "disconnected": refused }));
    phone.events.push(json!({ "connected": "VANA" }));
    phone.events.push(json!({ "unbonded": "removed" }));
    phone.events.push(json!({ "disconnected": refused }));
    phone.linked = false;
    let looks = phone.op("look").len();
    phone.settle("pass", &[Value::str("wake")]);
    assert_eq!(phone.op("rest").len(), 1, "the wake's pass tells the link to rest");
    assert_eq!(phone.store.get(BOND), Some("lost"));
    let lines = phone.vana.log.lines();
    assert_eq!(lines.iter().filter(|l| **l == format!("link lost: {refused}")).count(), 2, "each disconnect logs iOS's error: {lines:?}");
    assert!(lines.contains(&"the bike computer removed the bond".to_string()));
    let v = phone.device();
    assert_eq!((v.paired, v.again, v.failed), (false, true, true));
    assert_eq!(v.line, "The bike computer forgot this phone. In your phone’s Bluetooth settings, forget Bike Computer, then tap Pair Again.");
    phone.relaunch();
    phone.device();
    assert_eq!(phone.op("rest").len(), 2, "a launch rests again");
    assert_eq!(phone.op("look").len(), looks, "and never looks by itself");
}

/// iOS's error for a bike computer that refuses the keys is not one code,
/// so the Swift module counts links to the bonded peripheral that end with
/// a read under the bond unanswered, and stops reconnecting once it reports.
#[test]
fn the_swift_link_reads_refused_keys_from_links_that_never_encrypt() {
    let swift = include_str!("../../modules/apple/VanaLink.swift");
    let body = |name: &str| swift.split(name).nth(1).unwrap().split("\n    }\n").next().unwrap().to_string();
    let disconnect = body("didDisconnectPeripheral");
    assert!(disconnect.contains("Self.unbonded(error) ?? keysRefused(p, error)"), "explicit codes first, then the count");
    assert!(disconnect.find("lost(error)") < disconnect.find("disconnected(said)"), "the reason is read before the link's flags go");
    let refused = body("private func keysRefused(");
    for said in ["askedUnderBond, !bonded, !range, kept", "CBError.connectionTimeout", "Self.peripheralKey", "Self.forgottenAfter"] {
        assert!(refused.contains(said), "{said}");
    }
    assert!(body("private func unbond(").contains("looking = false"), "a failed bond is not reconnected until the data module says look");
    assert!(body("private func disconnected(").contains("askedUnderBond = false"), "each link counts once");
    assert!(body("didUpdateValueFor c: CBCharacteristic").contains("unencrypted = 0"), "a link that encrypts ends the run");
}

#[test]
fn the_device_tab_before_any_sync_writes_nothing() {
    let mut phone = Phone::new(Bike::default(), true);
    let v = phone.device();
    assert_eq!((v.status.as_str(), v.line.as_str(), v.rides.as_str()), ("Not Connected", "Looking for your bike computer", "None yet"));
    assert!(!phone.files.contains_key(MANIFEST), "reading the tab writes nothing");
    phone.near();
    let v = phone.device();
    assert_eq!((v.status.as_str(), v.ready), ("Connected", false), "the peripheral's connection is Connected; no channel yet");
}

#[test]
fn without_the_swift_module_the_device_tab_answers_and_says_why() {
    let mut phone = Phone::new(Bike::default(), true);
    let no_module = || Outcome::Failed { kind: exact_runner::FailureKind::Unsupported, message: "no native module".into() };
    let Ok(Answer::Later(read)) = phone.vana.answer(&mut phone.store, "device", &[Value::Number(0.0)]) else { panic!() };
    let read = phone.storage(read.storage.as_ref().unwrap());
    let Ok(Answer::Later(_)) = phone.vana.parse(&mut phone.store, "device", &[Value::Number(0.0)], read) else { panic!() };
    let Ok(Answer::Now(v)) = phone.vana.parse(&mut phone.store, "device", &[Value::Number(0.0)], no_module()) else {
        panic!("a failed module call ends the ask")
    };
    assert_eq!(v, phone.vana.view().to_value());
    assert_eq!(phone.vana.view().line, "Bluetooth needs the VANA phone app");
}

#[test]
fn a_device_that_answers_the_clock_with_an_error_still_syncs() {
    let mut phone = Phone::new(two_rides(), true);
    phone.bike.refuse_time = true;
    let v = phone.near().pass();
    assert!(!v.failed, "{}", v.line);
    assert_eq!(v.status, "Connected");
    assert_eq!(phone.op("close").len(), 1, "closed once, at the end of the pass");
}

#[test]
fn an_upload_already_on_its_way_is_not_started_again() {
    let mut phone = Phone::new(two_rides(), true);
    phone.transfer_error = Some("TypeError");
    phone.near().pass();
    assert_eq!(phone.uploads().len(), 2, "the fetch under that id runs; the pass ends without asking again");
    phone.run("upload", &[]).unwrap();
    assert_eq!(phone.uploads().len(), 2);
}

#[test]
fn the_link_shows_connected_before_any_channel() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near();
    let v = phone.device();
    assert_eq!((v.status.as_str(), v.connected, v.ready), ("Connected", true, false));
    assert!(phone.op("open").is_empty(), "reading the tab opens no channel");
}

#[test]
fn each_new_link_sets_the_clock_once_even_with_nothing_new() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    let lists = phone.heard("GET /api/activities");
    phone.leave();
    phone.near();
    assert_eq!(phone.bike.acked, None, "a new link starts unacknowledged");
    let v = phone.pass();
    assert_eq!(phone.channels(), 2, "the new link opens a channel for the clock");
    assert_eq!(phone.heard("PUT /api/time"), 2);
    assert_eq!(phone.heard("GET /api/activities"), lists, "nothing new is asked for");
    assert_eq!(phone.bike.acked, Some(phone.bike.revision), "the device stops reminding");
    assert_eq!(phone.op("close").len(), 2, "the channel closes after the clock");
    assert_eq!(v.line, "Synced 06:12");
    phone.pass();
    assert_eq!((phone.channels(), phone.op("ack").len()), (2, 2), "one clock and one ack per link");
}

/// Drive `source` until the bike computer has heard `heard` requests, then
/// drop the call, as the runner forgets a mutation's request when the same
/// mutation is sent again: no outcome reaches the data source.
fn abandon(phone: &mut Phone, source: &str, args: &[Value], heard: usize) {
    let mut answer = phone.vana.answer(&mut phone.store, source, args);
    while phone.bike.heard.len() < heard {
        let Ok(Answer::Later(request)) = &answer else { panic!("{source} ended before {heard} requests") };
        let outcome = match &request.storage {
            Some(payload) => phone.storage(&payload.clone()),
            None if request.is_native() => phone.swift(&serde_json::from_slice(&request.body).unwrap()),
            None => phone.cloud(&request.clone()),
        };
        answer = phone.vana.parse(&mut phone.store, source, args, outcome);
    }
}

/// Tonight's failure: the Today screen's hold ran the pass at connect; the
/// phone locked, the screen let go, and that second `held` send made the
/// runner drop the first one's request mid-pass. Every revision reminder
/// after that joined a job nothing would ever move again.
#[test]
fn a_pass_whose_request_the_runner_let_go_does_not_block_the_next() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near();
    abandon(&mut phone, "hold", &[Value::Bool(true)], 2);
    assert!(phone.op("ack").is_empty(), "cut before the ack");
    let v = phone.settle("hold", &[Value::Bool(false)]);
    assert!(!v.ready, "letting go closes the channel");
    assert_eq!(phone.bike.acked, Some(phone.bike.revision), "the pass that replaced it finished and acked");
    assert_eq!(phone.manifest().rides.len(), 2);
    assert!(phone.vana.jobs.is_empty(), "no job is left behind");

    // A wake while the pass runs under the screen still joins it, as before.
    phone.ride_ends();
    let next = phone.bike.heard.len() + 1;
    abandon(&mut phone, "hold", &[Value::Bool(true)], next);
    let Ok(Answer::Now(_)) = phone.vana.answer(&mut phone.store, "pass", &[Value::str("wake")]) else { panic!("joins") };
    assert!(phone.vana.log.lines().iter().any(|l| l.starts_with("joins the pass hold's")));
}

/// The device rebooted under a locked phone: the link went and came back,
/// and its reminders must reach the device through a pass each.
#[test]
fn a_reconnect_after_a_let_go_pass_opens_a_channel_on_the_first_reminder() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near();
    abandon(&mut phone, "pass", &[Value::str("show")], 2);
    phone.leave();
    phone.near();
    let opened = phone.channels();
    phone.settle("pass", &[Value::str("wake")]);
    assert_eq!(phone.channels(), opened + 1, "the reminder's pass opens a channel");
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
}

/// The log keeps what happened across launches and goes to the cloud after each pass.
#[test]
fn the_log_says_what_each_pass_did_and_reaches_the_cloud() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near();
    phone.settle("pass", &[Value::str("wake")]);
    phone.settle("note", &[Value::str("wake vanalink")]);
    let lines = phone.vana.log.lines();
    for want in ["link connected", "revision 0", "channel 1 opened", "pass wake", "open a channel", "list rides", "ack ", "pass end: complete; acked", "note wake vanalink"] {
        assert!(lines.iter().any(|l| l.contains(want)), "{want} in {lines:?}");
    }
    let sent = &phone.logs[0]["args"]["requests"][0];
    assert_eq!(sent["url"], "https://sync.cycling.computer/v1/logs/phone.jsonl");
    assert_eq!(sent["bodyFrom"], super::diag::FILE);
    assert_eq!(phone.logs.len(), 1, "the note does not send the log again while it is on its way");
    let kept = String::from_utf8(phone.files[super::diag::FILE].clone()).unwrap();
    assert!(kept.lines().all(|l| serde_json::from_str::<Json>(l).is_ok()));

    phone.settle("uploaded", &[Value::str("log:phone"), Value::Bool(true)]);
    phone.relaunch();
    phone.settle("pass", &[Value::str("wake")]);
    let lines = phone.vana.log.lines();
    assert!(lines.iter().filter(|l| l.starts_with("pass end")).count() >= 2, "the earlier launch's lines are kept: {lines:?}");
    let sends = phone.logs.iter().filter(|l| l["send"] == "backgroundFetch").count();
    assert_eq!(sends, 2, "sent again once the first landed and was retired");
}

#[test]
fn the_ack_waits_for_a_full_pass() {
    let mut phone = Phone::new(Bike { indexing: 1000, ..two_rides() }, false);
    phone.near().pass();
    assert!(phone.op("ack").is_empty(), "a list taken while the device indexes leaves rides for later");
    assert_eq!(phone.manifest().acked, None);
    assert_eq!(phone.op("close").len(), 1, "the channel still goes");

    phone.bike.indexing = 0;
    phone.drop_after = Some(vec!["GET /api/activities"]);
    phone.pass();
    assert!(phone.op("ack").is_empty(), "a pass the channel cut short acknowledges nothing");
    assert!(matches!(phone.vana.companion.link, Link::Connected(_)), "losing the channel keeps the link");
    assert!(phone.op("rest").is_empty(), "losing the channel lets nothing go");
}

#[test]
fn a_pass_cut_short_resumes_on_the_devices_reminder() {
    let mut phone = Phone::new(two_rides(), false);
    phone.drop_after = Some(vec!["PUT /api/time", "GET /api/activities", "GET /api/activities/", "POST /api/synced"]);
    phone.near().pass();
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000"), (None, false));
    assert!(phone.op("ack").is_empty());

    phone.drop_after = None;
    phone.remind().pass();
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 1, "the ride held is not asked again");
    assert_eq!(phone.heard("GET /api/activities/f12-17.fit"), 1);
    assert_eq!(phone.files["app:/data/ride-ride17-1795500720.fit"], phone.bike.rides[1].fit);
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
    assert_eq!(phone.manifest().acked, Some(phone.bike.revision));
}

#[test]
fn a_new_cloud_workout_opens_a_channel_for_it_alone() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    let lists = phone.heard("GET /api/activities");
    phone.cloud_workout = Some(("\"b\"".into(), b"VW2".to_vec()));
    let v = phone.pass();
    assert_eq!(phone.channels(), 2);
    assert_eq!(phone.bike.workout.as_deref(), Some(&b"VW2"[..]));
    assert_eq!(phone.heard("GET /api/activities"), lists, "the rides are not asked for again");
    assert_eq!(v.workout, "Threshold 2x20 on bike");
    phone.pass();
    assert_eq!(phone.channels(), 2, "the same ETag opens nothing");
}

#[test]
fn a_screen_holds_the_channel_and_letting_go_closes_it() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    let v = phone.settle("hold", &[Value::Bool(true)]);
    assert!(v.ready, "a screen gets a session");
    assert_eq!((phone.channels(), phone.op("close").len()), (2, 1));
    phone.ride_ends().pass();
    assert_eq!((phone.channels(), phone.op("close").len()), (2, 1), "a pass under a screen keeps its channel");
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
    let v = phone.settle("hold", &[Value::Bool(false)]);
    assert!(!v.ready);
    assert_eq!(phone.op("close").len(), 2);
    assert!(matches!(phone.vana.companion.link, Link::Connected(_)));
}

#[test]
fn the_swift_pipe_keeps_the_link_without_timers() {
    let swift = include_str!("../../modules/apple/VanaLink.swift");
    assert!(!swift.contains("withServices: nil"), "scan for the sync service only");
    let disconnect = swift.split("didDisconnectPeripheral").nth(1).unwrap().split("\n    }\n").next().unwrap();
    assert!(disconnect.contains("central.connect(p)"), "a disconnect asks to connect again at once");
    for gone in ["attemptSeconds", "scheduleRetry", "backoff", "raiseSync", "watchdog"] {
        assert!(!swift.contains(gone), "{gone} is gone");
    }
    let timers = swift.matches("asyncAfter").count();
    assert_eq!(timers, 3, "only an exchange's delay and timeout and a replaced channel's reopen wait; none touches the link");
}

/// A dev client opened its project, or the data module was updated, while
/// the link was up: no event moves, and the new data module still learns
/// that the bike computer is connected, and syncs over it.
#[test]
fn a_new_data_module_hears_the_link_it_did_not_see_come_up() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.new_module();
    assert!(phone.device().connected, "the link the old data module saw come up");
    phone.ride_ends().pass();
    assert_eq!(phone.bike.acked, Some(phone.bike.revision), "and syncs over it");
}

/// The Swift module is asked where the link stands once per data module:
/// every request says so until a reply has come.
#[test]
fn each_data_module_asks_where_the_link_stands_once() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.device();
    assert_eq!(phone.fresh, 1);
    phone.new_module();
    phone.device();
    phone.pass();
    assert_eq!(phone.fresh, 2);
}

/// What the Phone's `standing` stands for: a `fresh` request drops the
/// events held for the data module before and tells where the link stands.
#[test]
fn the_swift_pipe_tells_a_fresh_data_module_where_the_link_stands() {
    let swift = include_str!("../../modules/apple/VanaLink.swift");
    let later = swift.split("final class Link").nth(1).unwrap().split("func later(").nth(1).unwrap().split("switch").next().unwrap();
    assert!(later.contains(r#"request["fresh"] as? Bool == true"#), "before the op runs");
    assert!(later.split("fresh").nth(1).unwrap().contains(r#"request["do"]"#), "the pairing's orders after the introduction, before the op");
    let introduce = swift.split("private func introduce()").nth(1).unwrap().split("\n    }\n").next().unwrap();
    for said in ["events = []", r#"["powered": powered]"#, r#"["connected":"#, r#"["bonded": true]"#, r#"["revision": revision]"#] {
        assert!(introduce.contains(said), "{said}");
    }
    assert!(!introduce.contains("closeChannel"), "a second fresh request must not close the channel the first opened");
}

fn log_sends(phone: &Phone) -> usize {
    phone.logs.iter().filter(|l| l["send"] == "backgroundFetch").count()
}

#[test]
fn a_pass_that_ran_its_plan_acks_while_rides_wait_and_wakes_before_the_backoff_cost_nothing() {
    let mut phone = Phone::new(Bike { cut_fit: true, ..two_rides() }, true);
    phone.near().pass();
    assert_eq!(phone.bike.acked, Some(phone.bike.revision), "the phone did all it can for the revision: rides waiting or not");
    assert!(!phone.reminds(), "so the device stops waking a locked phone");
    assert!(matches!(phone.manifest().rides["ride16-1795400000"], RideEntry::Waiting(_)), "the ride waits, kept on the device without its receipt");

    let (channels, heard, writes, logs) = (phone.channels(), phone.bike.heard.len(), phone.manifest_writes, log_sends(&phone));
    let last = phone.manifest().last_sync_ms;
    for _ in 0..20 {
        phone.later(1000.0).pass();
    }
    assert_eq!((phone.channels(), phone.bike.heard.len()), (channels, heard), "a wake before the backoff ends costs no channel and no request");
    assert_eq!((phone.manifest_writes, phone.manifest().last_sync_ms), (writes, last), "nor a write of the record");
    assert_eq!(log_sends(&phone), logs, "nor an upload of the log");

    phone.later(BACKOFF_MS[0]).pass();
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 2, "the phone's own schedule pulls a due ride, no reminder needed");
}

#[test]
fn a_workout_the_device_holds_off_is_pushed_once_it_can_take_it() {
    let mut phone = Phone::new(Bike::default(), true);
    phone.near().pass();
    phone.bike.riding = true;
    phone.cloud_workout = Some(("\"w1\"".into(), b"VW".to_vec()));
    for _ in 0..4 {
        phone.later(60_000.0).pass();
    }
    assert!(phone.manifest().workout_refused.is_none(), "a ride holding the device off is no refusal");
    phone.bike.riding = false;
    let v = phone.ride_ends().pass();
    assert_eq!(phone.bike.workout.as_deref(), Some(&b"VW"[..]));
    assert_eq!(v.workout, "Threshold 2x20 on bike");

    let mut phone = Phone::new(Bike { workout_busy: 2, ..Bike::default() }, true);
    phone.cloud_workout = Some(("\"w1\"".into(), b"VW".to_vec()));
    phone.near().pass();
    assert_eq!(phone.heard("PUT /api/workouts"), 3, "a busy device is asked again after each Retry-After");
    assert_eq!(phone.bike.workout.as_deref(), Some(&b"VW"[..]));
}

#[test]
fn an_old_accounts_fetch_that_ends_after_a_relaunch_does_not_count_for_the_new_one() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    let old = phone.uploads().into_iter().find(|u| u.contains("ride17")).unwrap();
    phone.transfer_error = Some("TypeError: already fetching");
    let Ok(Answer::Now(_)) = phone.run("cloud", &[Value::str("n3w")]) else { panic!("the token is taken") };
    phone.relaunch();
    phone.transfer_error = None;
    phone.settle("uploaded", &[Value::str(&old), Value::Bool(true)]);
    assert!(!kept(&phone.manifest(), "ride17-1795500720").1, "the old token's fetch is not in the new account, relaunch or not");

    phone.run("upload", &[]).unwrap();
    let new = phone.uploads().into_iter().rfind(|u| u.contains("ride17")).unwrap();
    assert_ne!(new, old);
    phone.settle("uploaded", &[Value::str(&new), Value::Bool(true)]);
    assert!(kept(&phone.manifest(), "ride17-1795500720").1);
}

#[test]
fn the_rides_come_and_the_revision_is_acked_whether_or_not_the_cloud_answers() {
    let mut phone = Phone::new(two_rides(), true);
    phone.cloud_status = Some(503);
    phone.near().pass();
    assert_eq!((phone.bike.acked, phone.manifest().rides.len()), (Some(phone.bike.revision), 2));

    let mut phone = Phone::new(two_rides(), false);
    phone.near().pass();
    assert_eq!((phone.bike.acked, phone.manifest().rides.len()), (Some(phone.bike.revision), 2));
}

#[test]
fn a_ride_waiting_out_a_backoff_is_due_when_the_clock_moves_back() {
    let mut phone = Phone::new(Bike { cut_fit: true, ..two_rides() }, true);
    phone.near().pass();
    phone.later(-86_400_000.0).pass();
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), 2, "a wait that ends further off than any wait is over");
}

#[test]
fn a_wake_sends_the_log_only_once_it_grew_and_at_most_every_few_minutes() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    assert_eq!(log_sends(&phone), 1, "a pass that asked the device something sends the log");
    phone.settle("uploaded", &[Value::str("log:phone"), Value::Bool(true)]);
    for _ in 0..4 {
        phone.later(60_000.0).settle("note", &[Value::str("wake vanalink")]);
        phone.pass();
    }
    assert_eq!(log_sends(&phone), 1, "resting passes and wakes within minutes send nothing");
    phone.later(super::diag::SHIP_EVERY_MS);
    for _ in 0..super::diag::SHIP_GROWTH {
        phone.settle("note", &[Value::str("wake vanalink")]);
    }
    assert_eq!(log_sends(&phone), 2, "the grown log goes once");
}

/// The phone's log showed each locked wake start 30 s before its pass
/// opened a channel: the wake's line carried the clock of the reply before
/// the app slept, one reminder earlier.
#[test]
fn a_wake_is_logged_at_its_own_time_not_the_last_reply_before_the_app_slept() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.later(30_000.0).ride_ends();
    phone.settle("pass", &[Value::str("wake")]);
    let kept: Vec<Json> = String::from_utf8(phone.vana.log.bytes()).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let at = |what: &str| kept.iter().rev().find(|l| l["what"] == what).map(|l| l["t"].as_f64().unwrap());
    assert_eq!(at("pass wake"), Some(phone.clock), "{kept:?}");
    assert_eq!(at("open a channel"), Some(phone.clock));

    let landed = phone.clock;
    phone.later(3_600_000.0).landed("ride:0:ride16-1795400000", &[200]);
    phone.later(3_600_000.0).ride_ends().pass();
    let kept: Vec<Json> = String::from_utf8(phone.vana.log.bytes()).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let line = kept.iter().find(|l| l["what"].as_str().unwrap().starts_with("uploaded ride:0:ride16")).unwrap();
    assert_eq!(line["t"], landed, "a call that read no clock keeps the last reply's time, not a later wake's");
}

#[test]
fn a_ride_too_long_for_a_wake_goes_last_waits_out_a_backoff_and_comes_once_the_app_is_open() {
    let mut bike = two_rides();
    bike.too_long = vec!["i0-16"];
    let mut phone = Phone::new(bike, true);
    phone.near().pass();
    assert!(phone.op("ack").is_empty(), "a pass cut short acknowledges nothing");
    let cut = |phone: &Phone| match &phone.manifest().rides["ride16-1795400000"] {
        RideEntry::Waiting(b) if b.fault == Fault::Cut => b.attempts,
        other => panic!("not cut short: {other:?}"),
    };
    assert_eq!(cut(&phone), 1, "the ride the wake cut short is recorded");

    phone.remind().pass();
    assert_eq!(phone.bike.heard.last().unwrap(), "GET /api/activities/i0-16.fit", "it goes last: {:?}", phone.bike.heard);
    assert_eq!(kept(&phone.manifest(), "ride17-1795500720"), (None, false), "the next ride is not held behind it");
    assert_eq!(phone.bike.acked, Some(phone.bike.revision), "it holds no ack");
    assert_eq!(cut(&phone), 2);

    let fits = phone.heard("GET /api/activities/i0-16.fit");
    let v = phone.later(BACKOFF_MS[0] / 2.0).remind().pass();
    assert_eq!(phone.heard("GET /api/activities/i0-16.fit"), fits, "cut short twice in a row, it waits out a backoff");
    assert_eq!((v.line.as_str(), v.failed), ("A long ride waits for you to open VANA.", false));

    let v = phone.opened();
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000"), (None, false), "on screen it comes, backoff or not");
    assert_eq!(v.line, "Synced 06:12");
}

#[test]
fn a_pass_pulls_from_the_bike_computer_before_it_asks_the_cloud() {
    let mut phone = Phone::new(two_rides(), true);
    phone.cloud_workout = Some(("\"a\"".into(), b"VW".to_vec()));
    phone.near().pass();
    let before = &phone.bike.heard[..phone.heard_at_cloud[0]];
    assert!(before.iter().any(|h| h == "GET /api/activities/f12-17.fit"), "the cloud was asked after only {before:?}");
    assert_eq!(phone.bike.workout.as_deref(), Some(&b"VW"[..]), "the workout still goes");
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
}

#[test]
fn no_receipt_goes_out_for_a_ride_the_manifest_did_not_save() {
    let mut phone = Phone::new(two_rides(), true);
    phone.refuse.insert(format!("fs.atomicWriteFile {MANIFEST}"), "ENOSPC");
    phone.near().pass();
    assert_eq!(phone.heard("POST /api/synced"), 0, "the device keeps a ride the phone may not have recorded");
    phone.refuse.clear();
    phone.ride_ends().pass();
    assert_eq!(phone.heard("POST /api/synced?activity=i0-16&receipt=7"), 1, "quoted once the record is saved");
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000").0, None);
}

#[test]
fn a_file_the_cloud_refuses_waits_out_a_backoff_and_a_refused_token_is_said_once() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    assert_eq!(phone.uploads().len(), 2);
    let v = phone.landed("ride:0:ride16-1795400000", &[413]);
    assert!(v.line.starts_with("The cloud refused a file (413)."), "{}", v.line);
    phone.pass();
    assert_eq!(phone.uploads().len(), 2, "a refused file is not sent again at once");
    phone.later(BACKOFF_MS[0]).pass();
    assert_eq!(phone.uploads().len(), 3, "it is sent again once its wait ends");

    const TOKEN: &str = "The cloud refused this phone. Open the link from cycling.computer again.";
    let v = phone.landed("ride:0:ride17-1795500720", &[401]);
    assert_eq!((v.line.as_str(), v.failed), (TOKEN, true));
    phone.landed("ride:0:ride16-1795400000", &[401]);
    phone.relaunch();
    assert_eq!(phone.device().line, TOKEN, "said until a new token comes, across a relaunch");
    phone.cloud_status = Some(401);
    phone.later(BACKOFF_MS[3]).pass();
    assert_eq!(phone.uploads().len(), 3, "nothing goes up under a token the cloud refused");
    phone.cloud_status = None;
    let puts = phone.puts.len();
    let Ok(Answer::Now(_)) = phone.run("cloud", &[Value::str("n3w")]) else { panic!("the token is taken") };
    assert_eq!(phone.uploads().len(), 5, "a new token sends every file");
    assert_eq!(phone.puts.len(), puts, "in the background: the account screen waits for none of them");
    assert_ne!(phone.device().line, TOKEN);
}

#[test]
fn a_ride_listed_before_its_start_keeps_its_name_once_the_start_appears() {
    let mut phone = Phone::new(Bike { rides: vec![Ride { start: None, ..ride("i0-5", 5, 0, fit(100, 5)) }], ..Bike::default() }, true);
    phone.near().pass();
    assert_eq!(kept(&phone.manifest(), "ride5-i0-5"), (None, false));
    phone.bike.rides[0].start = Some(1_795_480_000);
    phone.ride_ends().pass();
    assert_eq!(phone.heard("GET /api/activities/i0-5.fit"), 1, "pulled once");
    assert_eq!(phone.uploads(), ["ride:0:ride5-i0-5"], "and uploaded once");
    assert_eq!(phone.manifest().rides.len(), 1);
}

/// The other way a wake ends under a download: the runner lets the pass's
/// request go, and the next pass starts over it.
#[test]
fn a_download_the_runner_let_go_counts_as_cut_short() {
    let mut bike = two_rides();
    bike.too_long = vec!["i0-16"];
    let mut phone = Phone::new(bike, true);
    phone.near();
    // The time and the list answered; the first FIT file's request is let go.
    abandon(&mut phone, "pass", &[], 2);
    phone.close_channel();
    phone.remind().pass();
    match &phone.manifest().rides["ride16-1795400000"] {
        RideEntry::Waiting(b) => assert_eq!((b.fault, b.attempts), (Fault::Cut, 2), "the let-go pull and this pass's cut"),
        other => panic!("not cut short: {other:?}"),
    }
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
}

#[test]
fn a_screen_that_joins_a_wake_after_its_plan_brings_the_ride_a_wake_cut_short() {
    let mut bike = two_rides();
    bike.too_long = vec!["i0-16"];
    let mut phone = Phone::new(bike, true);
    phone.near().pass();
    phone.remind().pass();
    let wake = [Value::str("wake")];
    let mut answer = phone.vana.answer(&mut phone.store, "pass", &wake);
    loop {
        let Ok(Answer::Later(request)) = &answer else { panic!("the pass ended before its log was saved") };
        if request.storage.as_ref().is_some_and(|p| String::from_utf8_lossy(p).contains(super::diag::FILE)) {
            break;
        }
        let outcome = phone.outcome(&request.clone());
        answer = phone.vana.parse(&mut phone.store, "pass", &wake, outcome);
    }
    assert!(matches!(phone.manifest().rides["ride16-1795400000"], RideEntry::Waiting(_)), "the wake left it to its backoff");
    phone.shown = true;
    let Ok(Answer::Now(_)) = phone.vana.answer(&mut phone.store, "hold", &[Value::Bool(true)]) else { panic!("joins the pass") };
    phone.drive("pass", &wake, answer).unwrap();
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000"), (None, false), "the screen's pass brings it");
}

const RIDE16: &str = "https://sync.cycling.computer/v1/rides/ride16-1795400000.fit";
const RIDE17: &str = "https://sync.cycling.computer/v1/rides/ride17-1795500720.fit";

#[test]
fn a_ride_pulled_in_a_wake_goes_to_the_cloud_in_the_same_wake() {
    let mut phone = Phone::new(two_rides(), true);
    phone.put_answer = CloudPut::Status(201);
    let v = phone.near().pass();
    assert_eq!(phone.puts, [RIDE16, RIDE17]);
    assert_eq!(phone.puts_with_channel_open, [true, true], "each goes while the channel still holds the wake");
    assert_eq!(phone.in_cloud[RIDE16], phone.bike.rides[0].fit);
    assert_eq!(phone.in_cloud[RIDE17], phone.bike.rides[1].fit);
    assert_eq!(phone.uploads(), ["ride:0:ride16-1795400000", "ride:0:ride17-1795500720"], "each kept with its background fetch");
    let retired: Vec<_> = phone.transfers.iter().filter(|t| t["send"] == "retireBackgroundFetch").map(|t| t["args"]["id"].clone()).collect();
    assert_eq!(retired, ["ride:0:ride16-1795400000", "ride:0:ride17-1795500720"], "and the fetch let go once the ride landed");
    let m = phone.manifest();
    assert_eq!((kept(&m, "ride16-1795400000"), kept(&m, "ride17-1795500720")), ((None, true), (None, true)), "saved as uploaded");
    assert_eq!(v.rides, "2 on phone · all in cloud");
    assert_eq!(phone.op("ack").last().unwrap()["revision"], phone.bike.revision);

    phone.pass();
    assert_eq!(phone.puts.len(), 2, "a ride in the cloud is not sent again");
}

#[test]
fn a_direct_upload_that_fails_goes_in_the_background_and_the_next_pass_sends_it_directly() {
    let mut phone = Phone::new(two_rides(), true);
    let v = phone.near().pass();
    assert_eq!(phone.puts.len(), 2, "tried at once");
    assert_eq!(phone.uploads(), ["ride:0:ride16-1795400000", "ride:0:ride17-1795500720"], "then left to the background");
    assert_eq!(v.rides, "2 on phone · 2 uploading");

    phone.put_answer = CloudPut::Status(201);
    let v = phone.later(60_000.0).pass();
    assert_eq!(phone.puts, [RIDE16, RIDE17, RIDE16, RIDE17]);
    assert_eq!(v.rides, "2 on phone · all in cloud");
    let retired: Vec<_> = phone.transfers.iter().filter(|t| t["send"] == "retireBackgroundFetch").map(|t| t["args"]["id"].clone()).collect();
    assert_eq!(retired, ["ride:0:ride16-1795400000", "ride:0:ride17-1795500720"], "the held fetches are let go");
    assert_eq!(phone.uploads().len(), 2, "and none started again");
}

#[test]
fn a_ride_that_lands_both_ways_is_kept_once() {
    let mut phone = Phone::new(two_rides(), true);
    phone.near().pass();
    phone.put_answer = CloudPut::Status(201);
    phone.run("upload", &[]).unwrap();
    let v = phone.landed("ride:0:ride16-1795400000", &[200]);
    let m = phone.manifest();
    assert_eq!(m.rides.len(), 2);
    assert_eq!(kept(&m, "ride16-1795400000"), (None, true));
    assert_eq!(v.rides, "2 on phone · all in cloud");
    assert_eq!(phone.in_cloud.len(), 2, "one file per ride in the cloud");
    assert!(m.refused_uploads.is_empty());
}

#[test]
fn a_direct_upload_the_cloud_refuses_waits_out_its_backoff_and_lets_its_background_fetch_go() {
    let mut phone = Phone::new(two_rides(), true);
    phone.put_answer = CloudPut::Status(413);
    phone.near().pass();
    let retired = phone.transfers.iter().filter(|t| t["send"] == "retireBackgroundFetch").count();
    assert_eq!(retired, 2, "a background fetch would be refused the same way");
    assert_eq!(phone.manifest().refused_uploads.len(), 2);
    phone.pass();
    assert_eq!(phone.puts.len(), 2, "not sent again until its backoff ends");
}

#[test]
fn a_direct_upload_the_runner_let_go_is_sent_again_by_the_next_pass() {
    let mut phone = Phone::new(two_rides(), true);
    phone.put_answer = CloudPut::Status(201);
    phone.near();
    let mut answer = phone.vana.answer(&mut phone.store, "pass", &[Value::str("wake")]);
    loop {
        let Ok(Answer::Later(request)) = answer else { panic!("the pass ended before its upload") };
        if request.method == "PUT" {
            break;
        }
        let outcome = phone.outcome(&request);
        answer = phone.vana.parse(&mut phone.store, "pass", &[Value::str("wake")], outcome);
    }
    assert!(!kept(&phone.manifest(), "ride16-1795400000").1);
    assert_eq!(phone.uploads(), ["ride:0:ride16-1795400000", "ride:0:ride17-1795500720"], "a wake that ends now leaves each to its background fetch");
    let v = phone.pass();
    assert_eq!(phone.puts, [RIDE16, RIDE17], "the one let go goes again");
    assert_eq!(v.rides, "2 on phone · all in cloud");
}

#[test]
fn a_ride_a_wake_cut_short_downloads_before_the_direct_uploads() {
    let mut bike = two_rides();
    bike.too_long = vec!["i0-16"];
    let mut phone = Phone::new(bike, true);
    phone.near().pass();
    phone.bike.too_long.clear();
    let before = phone.puts.len();
    phone.remind().pass();
    let pulled = phone.bike.heard.iter().rposition(|h| h == "GET /api/activities/i0-16.fit").expect("pulled");
    assert!(phone.heard_at_put[before..].iter().all(|&heard| heard > pulled), "the device's work comes first");
    assert_eq!(phone.puts[before..], [RIDE16, RIDE17]);
}

#[test]
fn a_pass_sends_each_upload_directly_once() {
    let mut bike = two_rides();
    bike.too_long = vec!["i0-16"];
    let mut phone = Phone::new(bike, true);
    phone.near().pass();
    phone.remind().pass();
    let wake = [Value::str("wake")];
    let mut answer = phone.vana.answer(&mut phone.store, "pass", &wake);
    let before = phone.puts.len();
    loop {
        let Ok(Answer::Later(request)) = &answer else { panic!("the pass ended before its log was saved") };
        if request.storage.as_ref().is_some_and(|p| String::from_utf8_lossy(p).contains(super::diag::FILE)) {
            break;
        }
        let outcome = phone.outcome(&request.clone());
        answer = phone.vana.parse(&mut phone.store, "pass", &wake, outcome);
    }
    phone.shown = true;
    let Ok(Answer::Now(_)) = phone.vana.answer(&mut phone.store, "hold", &[Value::Bool(true)]) else { panic!("joins the pass") };
    phone.drive("pass", &wake, answer).unwrap();
    assert_eq!(kept(&phone.manifest(), "ride16-1795400000"), (None, false), "the screen's pass brings it");
    assert_eq!(phone.puts[before..], [RIDE17, RIDE16], "the late ride goes directly; the one that failed waits for the next pass");
}

#[test]
fn a_sync_record_not_yet_written_is_missing_in_either_platform_s_words() {
    assert!(crate::pass::missing("ENOENT"));
    assert!(crate::pass::missing("filesystem: No such file or directory (os error 2)"));
    assert!(!crate::pass::missing("filesystem: Permission denied (os error 13)"));
}

#[path = "strava_tests.rs"]
mod strava;
