use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, DataSource, HttpScheduling, Outcome, Request, Store, Value};
use serde_json::{json, Value as Json};

mod device;
mod diag;
mod fit;
mod link;
mod pairing;
mod pass;
mod routes;
mod state;
mod strava;
mod strava_pass;
mod strava_routes;
mod sync;
mod track;
mod wifi;

#[allow(dead_code, clippy::all)]
mod shapes {
    include!(concat!(env!("OUT_DIR"), "/shapes.rs"));
}
use shapes::{ContractValue, Fit, Outcome as Done};
use pairing::Bonding;
use state::{Account, Companion, Event, Link, Sync};
use std::collections::{HashMap, HashSet};
use wifi::{Flight, Next, Write};

#[derive(Default)]
pub struct Vana {
    companion: Companion,
    secrets_loaded: bool,
    flights: HashMap<String, Flight>,
    record: Record,
    /// The last write of the manifest failed: the record in hand may not be
    /// the one on disk, so no receipt goes out until a write succeeds.
    manifest_unsaved: bool,
    /// The sync pass and the upload jobs, by `job_key`.
    jobs: HashMap<String, pass::Job>,
    /// Background fetches started since launch, by id.
    enqueued: HashSet<String>,
    puts_in_flight: HashSet<String>,
    utc_offset_min: i64,
    /// The phone's clock as the Swift module last read it.
    now_ms: f64,
    /// The phone's zone, minutes east of UTC, as the module last read it;
    /// none from a module too old to tell it.
    phone_offset_min: Option<i64>,
    log: diag::Log,
    /// The Swift module has answered this data module. Until it has, each
    /// request says `fresh`: the module outlives a data module (a dev
    /// client's Open Project, an update of the data module), and its events
    /// are changes, so a new one has to be told where the link stands.
    heard: bool,
    /// What `latest` and `track` wait on, by source.
    charting: HashMap<String, Charting>,
    /// The ride file the charts last read, by name, and what it holds.
    charted: Option<(String, track::Ride)>,
    /// The device's last list of rides: each id and the name it is kept
    /// under, and whether the list was complete.
    listed: HashMap<String, String>,
    listed_whole: bool,
    /// `fit` reads a phone-only ride's file before it writes the copy to share.
    fit_reading: bool,
    hiding: Option<Hiding>,
    adding: Option<routes::Adding>,
    strava: strava::Link,
    /// Strava's reads and polls some job waits on, so another job leaves them be.
    strava_in_flight: HashSet<String>,
    /// Starred routes and segments, and their sends to the bike computer.
    shelf: strava_routes::Shelf,
}

/// Where a delete stands: it hides the ride on the device, then forgets
/// the phone's copy, then removes its file.
enum Hiding {
    Device(String),
    Manifest { name: String, entry: sync::RideEntry },
    File(String),
}

/// A chart source's request in flight.
enum Charting {
    Manifest,
    /// The ride's file on the phone, and the device's id for it.
    File { name: String, id: String },
    /// The ride's file from the device, not on the phone yet.
    Device(String),
}

#[derive(Default)]
pub(crate) enum Record {
    #[default]
    Unread,
    /// Set aside as `MANIFEST_BAD` before a new manifest replaces it.
    Unparsed(Vec<u8>),
    /// Never overwritten.
    Unreadable(String),
    Read(sync::Manifest),
}

const BOND: &str = "vana.bond";
/// The secret that holds the cloud's sync token.
const CLOUD_TOKEN: &str = "vana.cloud";
/// A FIT file can be a megabyte at about 40 KB/s.
const FIT_TIMEOUT_MS: u32 = 120_000;
const NOT_CONNECTED: &str = "Not connected to the bike computer";
const TOPIC: &str = "vana.link";

fn native(request: Json) -> Answer {
    let mut request = Request::native(request.to_string().into_bytes());
    request.http = HttpScheduling::Ordered;
    Answer::Later(request)
}

fn arg(args: &[Value], i: usize) -> String {
    args.get(i).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// The Swift module's JSON reply.
fn module(outcome: Outcome) -> Result<Json, String> {
    match outcome {
        Outcome::Response(r) if r.status == 200 => serde_json::from_slice(&r.body).map_err(|e| e.to_string()),
        Outcome::Response(r) => Err(refusal(&r.body)),
        _ => Err(NO_MODULE.into()),
    }
}

/// Why the module failed a call. The Swift module's failure is its words;
/// the Kotlin module's arrives as `{"error": "Error", "message": words}`.
fn refusal(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body).trim().to_string();
    match serde_json::from_str::<Json>(&text) {
        Ok(v) => v["message"].as_str().map_or(text, str::to_string),
        Err(_) => text,
    }
}

const NO_MODULE: &str = "Bluetooth needs the VANA phone app";
const STRAVA_UNAVAILABLE: &str = "Strava is unavailable in this build.";
const GONE: &str = "This phone no longer has the ride's file.";

fn deleted() -> Value {
    Done { ok: true, text: "Deleted the ride".into() }.to_value()
}

fn bytes(v: &Json, key: &str) -> Result<Vec<u8>, String> {
    B64.decode(v[key].as_str().unwrap_or_default()).map_err(|_| "the Bluetooth module sent bad bytes".to_string())
}

fn http_request(method: &str, path: &str, body: &[u8]) -> Vec<u8> {
    [format!("{method} {path} HTTP/1.1\r\nHost: vana\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(), body].concat()
}

/// Which job a source's request belongs to: one per upload, one of each other.
fn job_key(source: &str, args: &[Value]) -> String {
    match source {
        "uploaded" => format!("uploaded:{}", arg(args, 0)),
        "hold" | "pass" => "pass".into(),
        "stravaSync" => "strava".into(),
        _ => source.into(),
    }
}

fn stored(outcome: Outcome) -> Result<(), String> {
    match outcome {
        Outcome::Storage(bytes) => match serde_json::from_slice::<Json>(&bytes) {
            Ok(v) => v.get("error").and_then(Json::as_str).map_or(Ok(()), |e| Err(e.to_string())),
            Err(e) => Err(e.to_string()),
        },
        Outcome::Failed { message, .. } => Err(message),
        _ => Err("expected a storage result".into()),
    }
}

/// What a Wi-Fi write's source answers once its flight lands.
fn landed(write: &Write, next: Next) -> Result<Value, String> {
    Ok(match (write, next) {
        (Write::Join { ssid, .. }, next) => wifi::joined(ssid, next).to_value(),
        (_, Next::Failed(why)) => return Err(why),
        (Write::Scan, Next::Settled { error: Some(e), .. }) => return Err(format!("The scan failed ({e}).")),
        (Write::Forget, Next::Settled { error: Some(e), .. }) => return Err(format!("The bike computer kept the network ({e}).")),
        (Write::Scan, _) => Done { ok: true, text: String::new() }.to_value(),
        (Write::Forget, _) => Done { ok: true, text: "Forgot the network".into() }.to_value(),
    })
}

fn clouded() -> Value {
    Done { ok: true, text: "Rides upload to the cloud".into() }.to_value()
}

/// The `cloud` source answers its outcome, not the job's view.
fn cloud_settled(answer: Answer) -> Answer {
    match answer {
        Answer::Now(_) => Answer::Now(clouded()),
        later => later,
    }
}

fn offset(args: &[Value]) -> i64 {
    args.first().and_then(Value::as_number).unwrap_or_default() as i64
}

/// `latest(utcOffset)` and `track(id, utcOffset)`.
fn chart_offset(source: &str, args: &[Value]) -> i64 {
    offset(if source == "track" { args.get(1..).unwrap_or_default() } else { args })
}

impl Vana {
    fn load_secrets(&mut self, store: &Store) {
        if std::mem::replace(&mut self.secrets_loaded, true) {
            return;
        }
        self.companion.pairing.bond = Bonding::read(store.get(BOND));
        self.companion.cloud = store.get(CLOUD_TOKEN).map(|t| Account(t.to_string()));
        self.strava.tokens = strava::Tokens::read(store.get(strava::SECRET));
    }

    fn keep_strava(&mut self, store: &mut Store) {
        let word = self.strava.tokens.as_ref().map(strava::Tokens::word);
        if !self.secrets_loaded || store.get(strava::SECRET) == word.as_deref() {
            return;
        }
        let kept = match &word {
            Some(word) => store.set(strava::SECRET, word),
            None => store.forget(strava::SECRET),
        };
        if let Err(e) = kept {
            self.log.note(self.now_ms, format!("the Strava tokens were not kept: {e:?}"));
        }
    }

    fn strava_view(&self) -> shapes::Strava {
        let empty = sync::Manifest::default();
        let m = match &self.record {
            Record::Read(m) => m,
            _ => &empty,
        };
        let kept = m.kept_names();
        let tokens = self.strava.tokens.as_ref().filter(|_| self.strava.app.is_some());
        let book = tokens.map(|t| {
            let mut book = m.strava.clone();
            book.for_athlete(t.athlete);
            book
        });
        shapes::Strava {
            available: self.strava.app.is_some(),
            connected: tokens.is_some(),
            athlete: tokens.map(|t| if t.name.is_empty() { format!("Athlete {}", t.athlete) } else { t.name.clone() }).unwrap_or_default(),
            status: book.as_ref().map(|b| b.status(&kept, self.now_ms)).unwrap_or_default(),
            problem: self.strava.problem.clone().unwrap_or_default(),
            busy: book.as_ref().is_some_and(|b| b.busy(&kept, self.now_ms)) && !self.strava.refresh_held(self.now_ms),
            rides: m.on_strava(),
        }
    }

    /// `stravaConnect`'s next request: the code for tokens, once the browser's callback came.
    fn strava_signed_in(&mut self, outcome: Outcome) -> Result<Answer, DataError> {
        let unavailable = |why: String| DataError::Unavailable(why);
        let app = self.strava.app.clone().ok_or_else(|| unavailable(STRAVA_UNAVAILABLE.into()))?;
        match self.strava.signing_in.take() {
            Some(strava::SignIn::Browser(state)) => {
                let url = match outcome {
                    Outcome::Response(r) if r.status == 200 => String::from_utf8_lossy(&r.body).into_owned(),
                    Outcome::Response(r) if r.status == 499 => return Err(unavailable("Strava was not connected.".into())),
                    Outcome::Response(r) => return Err(unavailable(format!("Strava's sign-in did not open ({}).", String::from_utf8_lossy(&r.body).trim()))),
                    Outcome::Failed { message, .. } => return Err(unavailable(format!("Strava's sign-in did not open ({message})."))),
                    _ => return Err(unavailable("Strava's sign-in did not open.".into())),
                };
                let code = strava::callback(&url, &state).map_err(unavailable)?;
                self.strava.signing_in = Some(strava::SignIn::Token);
                Ok(strava_pass::post_form(&format!("{}/oauth/token", strava::API), app.exchange(&code)))
            }
            Some(strava::SignIn::Token) => match outcome {
                Outcome::Response(r) if r.status == 200 => {
                    let tokens = strava::Tokens::grant(&r.body, None).map_err(unavailable)?;
                    let text = format!("Connected to Strava as {}", tokens.name);
                    self.strava.tokens = Some(tokens);
                    self.strava.problem = None;
                    self.strava.refresh_wait = None;
                    Ok(Answer::Now(Done { ok: true, text }.to_value()))
                }
                Outcome::Response(r) => Err(unavailable(format!("Strava refused the sign-in ({}). Connect again.", r.status))),
                _ => Err(unavailable("Strava could not be reached. Connect again.".into())),
            },
            _ => Err(unavailable("the Strava sign-in lost its place".into())),
        }
    }

    fn module_reply(&mut self, outcome: Outcome) -> Result<Json, String> {
        let r = module(outcome)?;
        // Only the Swift module's replies carry events; an extension's do not.
        self.heard |= r["events"].is_array();
        if let Some(now_ms) = r["unix_ms"].as_f64() {
            self.now_ms = now_ms;
            self.log.clock(now_ms);
        }
        if let Some(offset) = r["utc_offset_min"].as_f64() {
            self.phone_offset_min = Some(offset as i64);
        }
        for event in r["events"].as_array().into_iter().flatten().filter_map(Event::parse) {
            let known = self.companion.link.peer().and_then(|p| p.revision);
            match &event {
                Event::Revision(n) if known == Some(*n) => {}
                Event::PoweredOn => {}
                e => self.log.note(self.now_ms, e.said()),
            }
            self.companion.pairing.on(&event);
            self.companion.link.on(event);
        }
        Ok(r)
    }

    fn keep_bond(&mut self, store: &mut Store) {
        let word = self.companion.pairing.bond.kept();
        if !self.secrets_loaded || store.get(BOND) == word {
            return;
        }
        let kept = match word {
            Some(word) => store.set(BOND, word),
            None => store.forget(BOND),
        };
        if let Err(e) = kept {
            self.log.note(self.now_ms, format!("the bond's state was not kept: {e:?}"));
        }
    }

    fn view(&self) -> shapes::Device {
        let empty = sync::Manifest::default();
        let manifest = match &self.record {
            Record::Read(m) => m,
            _ => &empty,
        };
        state::view(&self.companion, manifest, self.now_ms, self.utc_offset_min)
    }

    fn send(&mut self, method: &str, path: &str, body: &str, after_ms: u32, timeout_ms: u32) -> Result<Answer, DataError> {
        self.exchange(method, path, body.as_bytes(), after_ms, timeout_ms).map_err(DataError::Unavailable)
    }

    fn exchange(&mut self, method: &str, path: &str, body: &[u8], after_ms: u32, timeout_ms: u32) -> Result<Answer, String> {
        let Some(channel) = self.companion.link.channel() else { return Err(NOT_CONNECTED.into()) };
        let frames = link::request(&http_request(method, path, body));
        Ok(native(json!({
            "op": "exchange", "channel": channel, "send": B64.encode(frames), "after_ms": after_ms, "timeout_ms": timeout_ms,
        })))
    }

    fn get(&mut self, path: &str) -> Result<Answer, DataError> {
        self.send("GET", path, "", 0, 15_000)
    }

    fn write(&mut self, write: &Write, after_ms: u32) -> Result<Answer, DataError> {
        self.send(write.method(), write.path(), &write.body(), after_ms, 15_000)
    }

    fn response(&mut self, outcome: Outcome) -> Result<Vec<u8>, String> {
        let r = self.module_reply(outcome).inspect_err(|_| self.companion.link.channel_lost())?;
        link::response(&bytes(&r, "frames")?).inspect_err(|_| self.companion.link.channel_lost())
    }

    fn raw(&mut self, outcome: Outcome) -> Result<String, String> {
        Ok(String::from_utf8_lossy(&self.response(outcome)?).into_owned())
    }

    fn body(&mut self, outcome: Outcome) -> Result<String, String> {
        device::body(&self.raw(outcome)?).map(str::to_string)
    }

    fn settle_log(&mut self, answer: &Result<Answer, DataError>) {
        if self.jobs.is_empty() && !matches!(answer, Ok(Answer::Later(_))) {
            self.log.settled();
        }
    }

    /// A request to the Swift module says `fresh` until the module has
    /// answered, and carries the pairing's orders, which it carries out first.
    fn stamp(&mut self, answer: Result<Answer, DataError>) -> Result<Answer, DataError> {
        let Ok(Answer::Later(mut request)) = answer else { return answer };
        if !request.is_native() {
            return Ok(Answer::Later(request));
        }
        if let Ok(Json::Object(mut body)) = serde_json::from_slice::<Json>(&request.body) {
            if body.contains_key("op") {
                if !self.heard {
                    body.insert("fresh".into(), Json::Bool(true));
                }
                let orders: Vec<&str> = self.companion.pairing.take_orders().into_iter().map(|op| op.word()).collect();
                if !orders.is_empty() {
                    self.log.note(self.now_ms, format!("tell the link: {}", orders.join(", ")));
                    body.insert("do".into(), json!(orders));
                }
                request.body = Json::Object(body).to_string().into_bytes();
            }
        }
        Ok(Answer::Later(request))
    }

    /// A file the device sent whole: its body, once its head says all of it came.
    fn download(&mut self, outcome: Outcome) -> Result<Vec<u8>, String> {
        let response = self.response(outcome)?;
        let split = response.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4);
        let (head, body) = response.split_at(split.unwrap_or(response.len()));
        let head = String::from_utf8_lossy(head);
        match split {
            Some(_) => device::saved(&head, body.len() as u64),
            None => device::body(&head).and(Err("the bike computer sent no file".into())),
        }?;
        Ok(body.to_vec())
    }

    /// `latest`'s or `track`'s next request once the manifest is read: the
    /// ride's file on the phone, else, for `track`, the device's.
    fn chart(&mut self, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let utc_offset_min = chart_offset(source, args);
        let wanted = (source == "track").then(|| arg(args, 0));
        let empty = sync::Manifest::default();
        let manifest = match &self.record {
            Record::Read(m) => m,
            _ => &empty,
        };
        let kept = match &wanted {
            None => manifest.newest_kept().map(|(name, id)| {
                let gone = self.listed_whole && !self.listed.values().any(|listed| listed == name);
                (name.to_string(), if gone { sync::phone_id(name) } else { id.to_string() })
            }),
            Some(id) => manifest.kept_as(id).map(|name| (name.to_string(), id.clone())),
        };
        match (kept, wanted) {
            (None, None) => Ok(Answer::Now(track::none().to_value())),
            (None, Some(id)) if sync::phone_name(&id).is_some() => Err(DataError::Unavailable(GONE.into())),
            (None, Some(id)) => self.fetch_chart(source, id),
            (Some((name, id)), _) => match &self.charted {
                Some((charted, ride)) if *charted == name => Ok(Answer::Now(ride.track(&id, utc_offset_min).to_value())),
                _ => {
                    let read = pass::storage("fs.readFile", json!({ "path": sync::ride_file(&name) }));
                    self.charting.insert(source.into(), Charting::File { name, id });
                    Ok(read)
                }
            },
        }
    }

    fn fetch_chart(&mut self, source: &str, id: String) -> Result<Answer, DataError> {
        let get = self.send("GET", &format!("/api/activities/{id}.fit"), "", 0, FIT_TIMEOUT_MS)?;
        self.charting.insert(source.into(), Charting::Device(id));
        Ok(get)
    }

    fn charted(&mut self, source: &str, args: &[Value], outcome: Outcome) -> Result<Answer, DataError> {
        let utc_offset_min = chart_offset(source, args);
        let unreadable = |why: String| DataError::Unavailable(format!("The ride's file did not read ({why})."));
        let theirs = match self.charting.get(source) {
            Some(Charting::File { id, .. } | Charting::Device(id)) => source != "track" || *id == arg(args, 0),
            _ => true,
        };
        if !theirs {
            return Err(DataError::Unavailable("a newer ride's charts replaced this request".into()));
        }
        match self.charting.remove(source) {
            Some(Charting::Manifest) => {
                self.load(outcome);
                self.chart(source, args)
            }
            Some(Charting::File { name, id }) => match pass::storage_reply(outcome) {
                Ok(v) => {
                    let bytes = B64.decode(v["base64"].as_str().unwrap_or_default()).map_err(|e| unreadable(e.to_string()))?;
                    let ride = track::Ride::of(&fit::decode(&bytes).map_err(unreadable)?);
                    let view = ride.track(&id, utc_offset_min);
                    self.charted = Some((name, ride));
                    Ok(Answer::Now(view.to_value()))
                }
                Err(why) if pass::missing(&why) && sync::phone_name(&id).is_some() => Err(DataError::Unavailable(GONE.into())),
                Err(why) if pass::missing(&why) && source == "track" => self.fetch_chart(source, id),
                Err(why) => Err(unreadable(why)),
            },
            Some(Charting::Device(id)) => {
                let body = self.download(outcome).map_err(DataError::Unavailable)?;
                let ride = track::Ride::of(&fit::decode(&body).map_err(unreadable)?);
                Ok(Answer::Now(ride.track(&id, utc_offset_min).to_value()))
            }
            None => Err(DataError::Unavailable("the ride's charts lost their request".into())),
        }
    }

    /// The device's rides and, in date order among them, the rides kept
    /// only on the phone. `listed` is the device's list as the pass reads
    /// it, in the order of `rides`.
    fn with_phone_rides(&self, rides: shapes::Rides, listed: &[sync::Listed], utc_offset_min: i64) -> shapes::Rides {
        let Record::Read(m) = &self.record else { return rides };
        let mut device = rides.rides.into_iter().zip(listed.iter().map(|l| l.start)).peekable();
        let mut all = Vec::new();
        for name in m.phone_only(listed) {
            let start = sync::order(name).0;
            while let Some((ride, _)) = device.next_if(|(_, listed)| match (listed, start) {
                (Some(listed), Some(start)) => *listed >= start,
                _ => true,
            }) {
                all.push(ride);
            }
            all.push(device::phone_ride(name, utc_offset_min));
        }
        all.extend(device.map(|(ride, _)| ride));
        shapes::Rides { indexing: rides.indexing, rides: all }
    }

    /// Forget the phone's copy of the ride kept under `name`: the manifest
    /// without it first, then its file, so a failed write keeps both.
    fn forget_copy(&mut self, name: String) -> Result<Answer, DataError> {
        let Record::Read(m) = &mut self.record else {
            return Err(DataError::Unavailable("This phone is still reading its rides. Try again in a moment.".into()));
        };
        let Some(entry) = m.forget_kept(&name) else { return Ok(Answer::Now(deleted())) };
        let bytes = m.bytes();
        self.hiding = Some(Hiding::Manifest { name, entry });
        Ok(pass::storage("fs.atomicWriteFile", json!({ "path": sync::MANIFEST, "bytes": bytes })))
    }

    fn hid(&mut self, outcome: Outcome) -> Result<Answer, DataError> {
        match self.hiding.take() {
            Some(Hiding::Device(id)) => {
                self.raw(outcome).and_then(|raw| device::hidden(&raw)).map_err(DataError::Unavailable)?;
                match self.listed.get(&id).cloned() {
                    Some(name) => self.forget_copy(name),
                    None => Ok(Answer::Now(deleted())),
                }
            }
            Some(Hiding::Manifest { name, entry }) => match pass::storage_reply(outcome) {
                Ok(_) => {
                    self.manifest_unsaved = false;
                    self.hiding = Some(Hiding::File(name.clone()));
                    Ok(pass::storage("fs.rm", json!({ "path": sync::ride_file(&name) })))
                }
                Err(why) => {
                    if let Record::Read(m) = &mut self.record {
                        m.rides.entry(name).or_insert(entry);
                    }
                    Err(DataError::Unavailable(format!("This phone could not delete the ride ({why}).")))
                }
            },
            Some(Hiding::File(name)) => {
                if let Err(why) = pass::storage_reply(outcome).map(|_| ()).or_else(|why| if pass::missing(&why) { Ok(()) } else { Err(why) }) {
                    self.log.note(self.now_ms, format!("{name}'s file stays: {why}"));
                }
                Ok(Answer::Now(deleted()))
            }
            None => Err(DataError::Unavailable("the delete lost its request".into())),
        }
    }

    /// The Device tab once the Swift module has the pairing's orders.
    fn device_view(&mut self) -> Answer {
        match self.companion.pairing.has_orders() {
            true => native(json!({ "op": "events" })),
            false => Answer::Now(self.view().to_value()),
        }
    }
}

impl DataSource for Vana {
    fn query(&mut self, source: &str, _: &[Value]) -> Result<Value, DataError> {
        Err(DataError::DeferredAtBake {
            message: format!("{source} asks the phone"),
            warning: false,
            fact: false,
        })
    }

    fn answer(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        self.log.called();
        let answer = self.ask(store, source, args);
        self.keep_bond(store);
        self.keep_strava(store);
        self.settle_log(&answer);
        self.stamp(answer)
    }

    fn parse(&mut self, store: &mut Store, source: &str, args: &[Value], outcome: Outcome) -> Result<Answer, DataError> {
        let answer = self.resume(store, source, args, outcome);
        self.keep_bond(store);
        self.keep_strava(store);
        self.settle_log(&answer);
        self.stamp(answer)
    }

    fn app_id(&self) -> &str {
        "computer.cycling.vana"
    }

    fn grants(&self) -> &str {
        "device.bluetooth purpose.bluetooth\ndevice.bluetooth-background\ndevice.background-sync\ndevice.periodic-background-sync\nfs.read app:/cache\nfs.write app:/cache\nfs.read app:/tmp/picked\nfs.read app:/data\nfs.write app:/data\nnet.fetch https://sync.cycling.computer\nsecret.keep vana.bond\nsecret.keep vana.cloud\nnet.fetch https://www.strava.com\nauth.session https://www.strava.com\nauth.callback vana://localhost\nsecret.keep vana.strava"
    }
}

impl Vana {
    fn ask(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        self.load_secrets(store);
        match source {
            "device" => {
                store.observe_topic(TOPIC);
                self.utc_offset_min = offset(args);
                Ok(match self.record {
                    Record::Unread => pass::storage("fs.readFile", json!({ "path": sync::MANIFEST })),
                    _ => native(json!({ "op": "events" })),
                })
            }
            "look" => {
                self.companion.pairing.pair_again();
                Ok(self.device_view())
            }
            "unpair" => {
                let mut job = pass::forget();
                job.source = source.into();
                job.since_ms = self.now_ms;
                self.jobs.insert(source.into(), job);
                self.drive(source)
            }
            "pass" | "hold" | "upload" | "uploaded" | "note" | "stravaSync" => {
                let key = job_key(source, args);
                let why = args.iter().map(|a| a.as_str().map_or_else(|| format!("{a:?}"), str::to_string)).collect::<Vec<_>>().join(" ");
                // The screen moves Strava's work on every few seconds: not each a line.
                if source != "stravaSync" {
                    self.log.note(self.now_ms, format!("{source} {why}").trim_end().to_string());
                }
                if source == "hold" {
                    self.companion.held = args.first().and_then(Value::as_bool).unwrap_or(false);
                }
                // The app on screen: no wake's time runs out under the pass.
                let shown = (source == "hold" && self.companion.held) || (source == "pass" && arg(args, 0) == "app");
                // The runner keeps one request per mutation: a source's new
                // call means the request its running job waited on is gone,
                // and no outcome will move that job again.
                let orphans: Vec<String> = self.jobs.iter().filter(|(_, j)| j.source == source).map(|(k, _)| k.clone()).collect();
                let mut replaced = false;
                let mut cut = false;
                for k in orphans {
                    let job = self.jobs.remove(&k).expect("listed");
                    self.let_go_upload(&job);
                    self.log.note(self.now_ms, format!("{k}: its request was let go at {}; started again", job.at()));
                    if k == "pass" {
                        // Its session's next reply never came: a fresh channel.
                        self.companion.link.channel_lost();
                        replaced = true;
                        cut |= self.let_go(&job);
                    }
                }
                // One pass at a time: a screen's hold or a wake joins the one
                // running, whose own request is still in flight.
                let held = self.companion.held;
                let cut_waiting = matches!(&self.record, Record::Read(m) if m.cut_ride());
                if let Some(running) = self.jobs.get_mut("pass").filter(|_| key == "pass") {
                    if source == "hold" {
                        running.hold(held);
                    }
                    if shown {
                        running.show(cut_waiting);
                    }
                    let line = format!("joins the pass {}'s since {:.0} s, at {}", running.source, (self.now_ms - running.since_ms) / 1000.0, running.at());
                    self.log.note(self.now_ms, line);
                    return Ok(Answer::Now(self.view().to_value()));
                }
                let mut job = match source {
                    "hold" if self.companion.held || replaced => pass::pass(),
                    "hold" => pass::Job::new([pass::Step::Release]),
                    "note" => pass::note(),
                    "pass" => pass::pass(),
                    "stravaSync" => pass::strava(),
                    "upload" => pass::Job::new([pass::Step::Load, pass::Step::Pending, pass::Step::SendNow]),
                    // An id this build does not know, as an earlier build's trace
                    // upload, is only retired: it comes back at each launch until then.
                    _ if sync::Upload::parse(&arg(args, 0)).is_none() => pass::Job::new([pass::Step::Retire(arg(args, 0))]),
                    _ => {
                        let upload = sync::Upload::parse(&arg(args, 0)).expect("parsed above");
                        let ok = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                        let statuses: Vec<f64> = match args.get(2) {
                            Some(Value::List(items)) => items.iter().filter_map(Value::as_number).collect(),
                            _ => Vec::new(),
                        };
                        let landing = sync::Landing::of(ok, &statuses);
                        pass::Job::new([pass::Step::Load, pass::Step::Mark(upload, landing), pass::Step::Save, pass::Step::Retire(arg(args, 0))])
                    }
                };
                if cut {
                    job.then([pass::Step::Save]);
                }
                job.shown = shown;
                job.source = source.into();
                job.since_ms = self.now_ms;
                self.jobs.insert(key.clone(), job);
                self.drive(&key)
            }
            "cloud" => {
                let token = arg(args, 0);
                if token.trim().is_empty() {
                    return Err(DataError::Unavailable("That link carries no sync token.".into()));
                }
                store.set(CLOUD_TOKEN, token.trim()).map_err(|e| DataError::Unavailable(format!("{e:?}")))?;
                let before = self.companion.cloud.replace(Account(token.trim().into()));
                if let Sync::Failed { why: state::Problem::Account, .. } = self.companion.sync {
                    self.companion.sync = Sync::default();
                }
                if before.is_none_or(|a| a.0 == token.trim()) {
                    return Ok(Answer::Now(clouded()));
                }
                // Another account holds none of the files the last one had.
                let mut job = pass::Job::new([pass::Step::Load, pass::Step::Rebase, pass::Step::Save, pass::Step::Pending]);
                job.source = source.into();
                job.since_ms = self.now_ms;
                self.jobs.insert("cloud".into(), job);
                self.drive("cloud").map(cloud_settled)
            }
            // `rides(utcOffset, ready)`: away from the device, the rides on the phone.
            "rides" => match self.companion.link.channel() {
                Some(_) if args.get(1).and_then(Value::as_bool) != Some(false) => self.get("/api/activities"),
                _ => {
                    let none = shapes::Rides { indexing: false, rides: Vec::new() };
                    Ok(Answer::Now(self.with_phone_rides(none, &[], offset(args)).to_value()))
                }
            },
            "today" => self.get("/api/workouts"),
            "wifi" => self.get("/api/wifi"),
            "scan" | "join" | "forget" => {
                let write = match source {
                    "scan" => Write::Scan,
                    "join" => Write::Join { ssid: arg(args, 0), password: arg(args, 1) },
                    _ => Write::Forget,
                };
                let first = self.write(&write, 0)?;
                self.flights.insert(source.into(), Flight::new(write));
                Ok(first)
            }
            "fit" => {
                let id = arg(args, 0);
                let on_phone = sync::phone_name(&id).map(sync::ride_file);
                self.fit_reading = on_phone.is_some();
                match on_phone {
                    Some(path) => Ok(pass::storage("fs.readFile", json!({ "path": path }))),
                    None => self.send("GET", &format!("/api/activities/{id}.fit"), "", 0, FIT_TIMEOUT_MS),
                }
            }
            "latest" | "track" if matches!(self.record, Record::Unread) => {
                self.charting.insert(source.into(), Charting::Manifest);
                Ok(pass::storage("fs.readFile", json!({ "path": sync::MANIFEST })))
            }
            "latest" | "track" => {
                self.charting.remove(source);
                self.chart(source, args)
            }
            // A delete removes the ride wherever it is: the device hides it, the phone forgets its copy.
            "hide" => {
                let id = arg(args, 0);
                if let Some(name) = sync::phone_name(&id) {
                    return self.forget_copy(name.to_string());
                }
                let hide = self.send("DELETE", &format!("/api/activities/{id}"), "", 0, 15_000)?;
                self.hiding = Some(Hiding::Device(id));
                Ok(hide)
            }
            "strava" if matches!(self.record, Record::Unread) => {
                Ok(pass::storage("fs.readFile", json!({ "path": sync::MANIFEST })))
            }
            "strava" => Ok(Answer::Now(self.strava_view().to_value())),
            "stravaConnect" => {
                let app = self.strava.app.clone().ok_or_else(|| DataError::Unavailable(STRAVA_UNAVAILABLE.into()))?;
                let mut random = [0u8; 16];
                exact_data::crypto::random_bytes(store, &mut random)?;
                let state = strava::fresh_state(&random);
                self.strava.signing_in = Some(strava::SignIn::Browser(state.clone()));
                self.strava.problem = None;
                let session = exact_runner::auth::Session {
                    url: app.authorize_url(&state),
                    callback: strava::CALLBACK.into(),
                    state,
                    logout: false,
                    prepared: None,
                    ephemeral: false,
                    message: None,
                };
                Ok(Answer::Later(Request::auth(session.to_json().into_bytes())))
            }
            // Strava is told to forget VANA, and the phone forgets the tokens whatever it answers.
            "stravaDisconnect" => match self.strava.tokens.clone() {
                Some(tokens) => {
                    self.strava.signing_in = Some(strava::SignIn::Deauthorize);
                    let body = format!("access_token={}", tokens.access);
                    Ok(strava_pass::post_form(&format!("{}/oauth/deauthorize", strava::API), body))
                }
                None => Ok(Answer::Now(Done { ok: true, text: "Strava disconnected".into() }.to_value())),
            },
            "profile" => self.get("/api/profile"),
            "setProfile" => {
                let path = device::profile_path(&arg(args, 0), &arg(args, 1), &arg(args, 2)).map_err(DataError::Unavailable)?;
                self.send("PUT", &path, "", 0, 15_000)
            }
            "routes" | "dropRoute" => self.ask_routes(source, args),
            "addRoute" => self.add_route(args),
            "stravaLibrary" | "stravaRefresh" | "stravaSend" => self.ask_strava_routes(source, args),
            _ => Err(DataError::UnknownSource(source.into())),
        }
    }

    fn resume(&mut self, store: &mut Store, source: &str, args: &[Value], outcome: Outcome) -> Result<Answer, DataError> {
        if matches!(source, "pass" | "hold" | "upload" | "uploaded" | "note" | "unpair" | "stravaSync") {
            return self.step(&job_key(source, args), outcome);
        }
        match source {
            "strava" => {
                self.load(outcome);
                return Ok(Answer::Now(self.strava_view().to_value()));
            }
            "stravaConnect" => return self.strava_signed_in(outcome),
            "stravaLibrary" | "stravaRefresh" | "stravaSend" => return self.strava_routes_landed(source, outcome),
            "stravaDisconnect" => {
                if let Outcome::Response(r) = &outcome {
                    self.log.note(self.now_ms, format!("strava: deauthorize answered {}", r.status));
                }
                self.strava.signing_in = None;
                self.strava.tokens = None;
                self.strava.problem = None;
                return Ok(Answer::Now(Done { ok: true, text: "Strava disconnected".into() }.to_value()));
            }
            _ => {}
        }
        if source == "cloud" {
            return self.step("cloud", outcome).map(cloud_settled);
        }
        self.settle(store, source, args, outcome)
    }

    fn settle(&mut self, store: &mut Store, source: &str, args: &[Value], outcome: Outcome) -> Result<Answer, DataError> {
        let value = match source {
            "device" => {
                store.observe_topic(TOPIC);
                // The manifest's read comes first; a failed one is a read too.
                let read = matches!(outcome, Outcome::Storage(_)) || matches!(self.record, Record::Unread);
                if read {
                    self.load(outcome);
                    return Ok(native(json!({ "op": "events" })));
                }
                match self.module_reply(outcome) {
                    Ok(_) => return Ok(self.device_view()),
                    Err(why) if why == NO_MODULE => self.companion.link = Link::NoBluetooth(state::Radio::Unsupported),
                    Err(_) => {}
                }
                self.view().to_value()
            }
            "look" => {
                self.module_reply(outcome).map_err(DataError::Unavailable)?;
                return Ok(self.device_view());
            }
            "rides" => {
                let body = self.body(outcome).map_err(DataError::Unavailable)?;
                let rides = device::rides(&body, offset(args)).map_err(DataError::Unavailable)?;
                let listed = serde_json::from_str::<sync::Activities>(&body).map(|a| a.activities).unwrap_or_default();
                self.listed = listed
                    .iter()
                    .map(|l| {
                        let name = match &self.record {
                            Record::Read(m) => m.name_of(l),
                            _ => sync::ride_name(l),
                        };
                        (l.id.clone(), name)
                    })
                    .collect();
                self.listed_whole = !rides.indexing;
                self.with_phone_rides(rides, &listed, offset(args)).to_value()
            }
            "today" => {
                let body = self.body(outcome).map_err(DataError::Unavailable)?;
                device::today(&body).map_err(DataError::Unavailable)?.to_value()
            }
            "wifi" => self.body(outcome).and_then(|body| wifi::wifi(&body)).map_err(DataError::Unavailable)?.to_value(),
            "hide" => return self.hid(outcome),
            "profile" => self.raw(outcome).and_then(|raw| device::profile(&raw)).map_err(DataError::Unavailable)?.to_value(),
            "setProfile" => self.raw(outcome).and_then(|raw| device::saved_profile(&raw)).map_err(DataError::Unavailable)?.to_value(),
            "scan" | "join" | "forget" => {
                let mut flight = self.flights.remove(source).ok_or_else(|| DataError::Unavailable("the Wi-Fi request was lost".into()))?;
                let next = match self.raw(outcome) {
                    Ok(raw) => flight.advance(&raw),
                    Err(why) => Next::Failed(why),
                };
                let again = match next {
                    Next::Retry => self.write(&flight.write, wifi::RETRY_MS),
                    Next::Poll => self.send("GET", "/api/wifi", "", wifi::POLL_MS, 15_000),
                    next => return landed(&flight.write, next).map(Answer::Now).map_err(DataError::Unavailable),
                };
                let again = match again {
                    Ok(again) => again,
                    Err(e) => return landed(&flight.write, Next::Failed(e.to_string())).map(Answer::Now).map_err(DataError::Unavailable),
                };
                self.flights.insert(source.into(), flight);
                return Ok(again);
            }
            "fit" => {
                let path = format!("app:/cache/{}", arg(args, 1));
                if std::mem::take(&mut self.fit_reading) {
                    let unreadable = |why: String| DataError::Unavailable(format!("The ride's file did not read ({why})."));
                    let v = pass::storage_reply(outcome).map_err(unreadable)?;
                    let bytes = B64.decode(v["base64"].as_str().unwrap_or_default()).map_err(|e| unreadable(e.to_string()))?;
                    return Ok(pass::storage("fs.writeFile", json!({ "path": path, "bytes": bytes })));
                }
                if matches!(outcome, Outcome::Storage(_) | Outcome::Failed { .. }) {
                    stored(outcome).map_err(|e| DataError::Unavailable(format!("could not save the file: {e}")))?;
                    return Ok(Answer::Now(Fit { path }.to_value()));
                }
                let body = self.download(outcome).map_err(DataError::Unavailable)?;
                return Ok(pass::storage("fs.writeFile", json!({ "path": path, "bytes": body })));
            }
            "latest" | "track" => return self.charted(source, args, outcome),
            "routes" | "dropRoute" => return self.routes_answered(source, outcome),
            "addRoute" => return self.route_added(outcome),
            _ => return Err(DataError::UnknownSource(source.into())),
        };
        Ok(Answer::Now(value))
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod routes_tests;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod strava_routes_tests;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod track_tests;
