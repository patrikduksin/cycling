use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, DataSource, HttpScheduling, Outcome, Request, Store, Value};
use serde_json::{json, Value as Json};

mod aead;
mod device;
mod diag;
mod link;
mod pass;
mod state;
mod sync;
mod wifi;

#[allow(dead_code, clippy::all)]
mod shapes {
    include!(concat!(env!("OUT_DIR"), "/shapes.rs"));
}
use link::Pairing;
use shapes::{ContractValue, Fit, Outcome as Done};
use state::{Account, Companion, Event, Link, Pending, Sync};
use std::collections::{HashMap, HashSet};
use wifi::{Flight, Next, Write};

#[derive(Default)]
pub struct Vana {
    companion: Companion,
    secrets_loaded: bool,
    flights: HashMap<String, Flight>,
    /// A reply failed to authenticate: the channel closes before the source answers.
    torn: bool,
    /// What a source answers once its channel has closed.
    closing: HashMap<String, Result<Value, String>>,
    record: Record,
    /// The last write of the manifest failed: the record in hand may not be
    /// the one on disk, so no receipt goes out until a write succeeds.
    manifest_unsaved: bool,
    /// The sync pass and the upload jobs, by `job_key`.
    jobs: HashMap<String, pass::Job>,
    /// Background fetches started since launch, by id.
    enqueued: HashSet<String>,
    utc_offset_min: i64,
    /// The phone's clock as the Swift module last read it.
    now_ms: f64,
    log: diag::Log,
    /// The Swift module has answered this data module. Until it has, each
    /// request says `fresh`: the module outlives a data module (a dev
    /// client's Open Project, an update of the data module), and its events
    /// are changes, so a new one has to be told where the link stands.
    heard: bool,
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

/// The secret that holds the pairing link.
const PAIRING: &str = "vana.pairing";
/// The secret that holds the cloud's sync token.
const CLOUD_TOKEN: &str = "vana.cloud";
/// A FIT file can be a megabyte at about 40 KB/s.
const FIT_TIMEOUT_MS: u32 = 120_000;
const NOT_CONNECTED: &str = "Not connected to the bike computer";
/// Why the Swift module failed an exchange whose channel the device closed;
/// VanaLink.swift `peerClosed` says the same.
const PEER_CLOSED: &str = "closed by the bike computer";
const TOPIC: &str = "vana.link";

/// Requests leave in the order Rust sealed them: the device refuses a frame
/// whose counter is not the next one.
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
        Outcome::Response(r) => Err(String::from_utf8_lossy(&r.body).trim().to_string()),
        _ => Err(NO_MODULE.into()),
    }
}

const NO_MODULE: &str = "Bluetooth needs the iPhone app";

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

impl Vana {
    fn load_secrets(&mut self, store: &Store) {
        if std::mem::replace(&mut self.secrets_loaded, true) {
            return;
        }
        self.companion.pairing.saved = store.get(PAIRING).and_then(|l| Pairing::parse(l).ok());
        self.companion.cloud = store.get(CLOUD_TOKEN).map(|t| Account(t.to_string()));
    }

    fn module_reply(&mut self, outcome: Outcome) -> Result<Json, String> {
        let r = module(outcome)?;
        // Only the Swift module's replies carry events; an extension's do not.
        self.heard |= r["events"].is_array();
        if let Some(now_ms) = r["unix_ms"].as_f64() {
            self.now_ms = now_ms;
            self.log.clock(now_ms);
        }
        for event in r["events"].as_array().into_iter().flatten().filter_map(Event::parse) {
            let known = self.companion.link.peer().and_then(|p| p.revision);
            match &event {
                Event::Revision(n) if known == Some(*n) => {}
                Event::PoweredOn => {}
                e => self.log.note(self.now_ms, e.said()),
            }
            self.companion.link.on(event);
        }
        Ok(r)
    }

    fn view(&self) -> shapes::Device {
        let empty = sync::Manifest::default();
        let manifest = match &self.record {
            Record::Read(m) => m,
            _ => &empty,
        };
        state::view(&self.companion, manifest, self.now_ms, self.utc_offset_min)
    }

    fn expire_pending(&mut self) -> bool {
        let stale = self.companion.pairing.pending.as_ref().is_some_and(|p| self.now_ms - p.since_ms > state::CODE_VALID_MS);
        if stale {
            self.companion.pairing.pending = None;
        }
        stale
    }

    /// An HTTP request over the session, `after_ms` from now.
    fn send(&mut self, method: &str, path: &str, body: &str, after_ms: u32, timeout_ms: u32) -> Result<Answer, DataError> {
        self.exchange(method, path, body.as_bytes(), after_ms, timeout_ms).map_err(DataError::Unavailable)
    }

    fn exchange(&mut self, method: &str, path: &str, body: &[u8], after_ms: u32, timeout_ms: u32) -> Result<Answer, String> {
        let Some((channel, session)) = self.companion.link.session() else { return Err(NOT_CONNECTED.into()) };
        let frames = session.request(&http_request(method, path, body));
        Ok(native(json!({
            "op": "exchange", "channel": channel, "send": B64.encode(frames), "until": "end", "after_ms": after_ms, "timeout_ms": timeout_ms,
        })))
    }

    fn get(&mut self, path: &str) -> Result<Answer, DataError> {
        self.send("GET", path, "", 0, 15_000)
    }

    fn write(&mut self, write: &Write, after_ms: u32) -> Result<Answer, DataError> {
        self.send(write.method(), write.path(), &write.body(), after_ms, 15_000)
    }

    /// The device's response to an exchange, opened. The Swift module counts
    /// the frames the device sent since the channel opened, `nonce_d` first.
    fn response(&mut self, outcome: Outcome) -> Result<Vec<u8>, String> {
        let r = self.module_reply(outcome).inspect_err(|_| self.companion.link.channel_lost())?;
        let at = r["at"].as_u64().and_then(|at| at.checked_sub(1)).ok_or("the Bluetooth module lost count of frames")?;
        let frames = bytes(&r, "frames")?;
        let Some((_, session)) = self.companion.link.session() else { return Err(NOT_CONNECTED.into()) };
        session.response(at, &frames).inspect_err(|_| {
            self.companion.link.channel_lost();
            self.torn = true;
        })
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

    /// A request to the Swift module says `fresh` until the module has answered.
    fn fresh(&self, answer: Result<Answer, DataError>) -> Result<Answer, DataError> {
        let Ok(Answer::Later(mut request)) = answer else { return answer };
        if !self.heard && request.is_native() {
            if let Ok(Json::Object(mut body)) = serde_json::from_slice::<Json>(&request.body) {
                if body.contains_key("op") {
                    body.insert("fresh".into(), Json::Bool(true));
                    request.body = Json::Object(body).to_string().into_bytes();
                }
            }
        }
        Ok(Answer::Later(request))
    }

    /// Answer `source` with `then` once the channel has closed: a broken
    /// session is not used again.
    fn close(&mut self, source: &str, then: Result<Value, String>) -> Answer {
        self.closing.insert(source.into(), then);
        native(json!({ "op": "close" }))
    }
}

impl DataSource for Vana {
    fn query(&mut self, source: &str, _: &[Value]) -> Result<Value, DataError> {
        Err(DataError::DeferredAtBake { message: format!("{source} asks the phone"), warning: false })
    }

    fn answer(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        self.log.called();
        let answer = self.ask(store, source, args);
        self.settle_log(&answer);
        self.fresh(answer)
    }

    fn parse(&mut self, store: &mut Store, source: &str, args: &[Value], outcome: Outcome) -> Result<Answer, DataError> {
        let answer = self.resume(store, source, args, outcome);
        self.settle_log(&answer);
        self.fresh(answer)
    }

    fn app_id(&self) -> &str {
        "computer.cycling.vana"
    }

    fn grants(&self) -> &str {
        "device.bluetooth purpose.bluetooth\ndevice.bluetooth-background\ndevice.background-sync\ndevice.periodic-background-sync\nfs.read app:/cache\nfs.write app:/cache\nfs.read app:/data\nfs.write app:/data\nnet.fetch https://sync.cycling.computer\nsecret.keep vana.pairing\nsecret.keep vana.cloud"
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
            "pair" => {
                let pairing = Pairing::parse(&arg(args, 0)).map_err(DataError::Unavailable)?;
                let id = pairing.id_hex();
                // The module keeps the link to the bike computer it already
                // looks for; the new key still needs its own handshake.
                if self.companion.pairing.wanted_id().as_ref() == Some(&id) {
                    if let Some(peer) = self.companion.link.peer() {
                        peer.proved = false;
                        peer.struck = false;
                    }
                    self.companion.link.channel_lost();
                } else {
                    self.companion.link.lost();
                }
                self.companion.pairing.pending = Some(Pending { pairing, since_ms: self.now_ms });
                self.companion.pairing.refused = false;
                Ok(native(json!({ "op": "pair", "id": id })))
            }
            "unpair" => {
                store.forget(PAIRING).map_err(|e| DataError::Unavailable(format!("{e:?}")))?;
                self.companion.pairing = Default::default();
                self.companion.link.lost();
                self.companion.sync = Sync::default();
                Ok(native(json!({ "op": "forget" })))
            }
            "pass" | "hold" | "upload" | "uploaded" | "note" => {
                let key = job_key(source, args);
                let why = args.iter().map(|a| a.as_str().map_or_else(|| format!("{a:?}"), str::to_string)).collect::<Vec<_>>().join(" ");
                self.log.note(self.now_ms, format!("{source} {why}").trim_end().to_string());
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
                    "pass" if self.expire_pending() => pass::Job::new([pass::Step::LookFor, pass::Step::Load, pass::Step::Pending]),
                    "pass" => pass::pass(),
                    "upload" => pass::Job::new([pass::Step::Load, pass::Step::Pending]),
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
            "rides" => self.get("/api/activities"),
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
            "fit" => self.send("GET", &format!("/api/activities/{}.fit", arg(args, 0)), "", 0, FIT_TIMEOUT_MS),
            _ => Err(DataError::UnknownSource(source.into())),
        }
    }

    fn resume(&mut self, store: &mut Store, source: &str, args: &[Value], outcome: Outcome) -> Result<Answer, DataError> {
        if let Some(then) = self.closing.remove(source) {
            let _ = self.module_reply(outcome);
            return then.map(Answer::Now).map_err(DataError::Unavailable);
        }
        if matches!(source, "pass" | "hold" | "upload" | "uploaded" | "note") {
            return self.step(store, &job_key(source, args), outcome);
        }
        if source == "cloud" {
            return self.step(store, "cloud", outcome).map(cloud_settled);
        }
        let answer = self.settle(store, source, args, outcome);
        if !std::mem::take(&mut self.torn) {
            return answer;
        }
        Ok(self.close(
            source,
            match answer {
                Ok(Answer::Now(value)) => Ok(value),
                Err(DataError::Unavailable(why)) => Err(why),
                _ => Err("the link broke".into()),
            },
        ))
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
                if let Err(why) = self.module_reply(outcome) {
                    if why == NO_MODULE {
                        self.companion.link = Link::NoBluetooth(state::Radio::Unsupported);
                    }
                }
                if self.expire_pending() {
                    let aim = match self.companion.pairing.wanted_id() {
                        Some(id) => json!({ "op": "pair", "id": id }),
                        None => json!({ "op": "forget" }),
                    };
                    return Ok(native(aim));
                }
                self.view().to_value()
            }
            "pair" | "unpair" => {
                self.module_reply(outcome).map_err(DataError::Unavailable)?;
                if let Some(p) = &mut self.companion.pairing.pending {
                    p.since_ms = self.now_ms;
                }
                let text = if source == "pair" { "Pairing" } else { "Forgot the bike computer" };
                Done { ok: true, text: text.into() }.to_value()
            }
            "rides" | "today" => {
                let body = self.body(outcome).map_err(DataError::Unavailable)?;
                let read = match source {
                    "rides" => device::rides(&body, offset(args)).map(|v| v.to_value()),
                    _ => device::today(&body).map(|v| v.to_value()),
                };
                read.map_err(DataError::Unavailable)?
            }
            "wifi" => self.body(outcome).and_then(|body| wifi::wifi(&body)).map_err(DataError::Unavailable)?.to_value(),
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
                if matches!(outcome, Outcome::Storage(_) | Outcome::Failed { .. }) {
                    stored(outcome).map_err(|e| DataError::Unavailable(format!("could not save the file: {e}")))?;
                    return Ok(Answer::Now(Fit { path }.to_value()));
                }
                let response = self.response(outcome).map_err(DataError::Unavailable)?;
                let split = response.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4);
                let (head, body) = response.split_at(split.unwrap_or(response.len()));
                let head = String::from_utf8_lossy(head);
                match split {
                    Some(_) => device::saved(&head, body.len() as u64),
                    None => device::body(&head).and(Err("the bike computer sent no file".into())),
                }
                .map_err(DataError::Unavailable)?;
                return Ok(pass::storage("fs.writeFile", json!({ "path": path, "bytes": body })));
            }
            _ => return Err(DataError::UnknownSource(source.into())),
        };
        Ok(Answer::Now(value))
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod sync_tests;
