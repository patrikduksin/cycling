//! The sync pass and the cloud uploads as requests, one at a time. A job is
//! a queue of steps; each step sends one request and, on its outcome,
//! changes the manifest and puts the steps that follow at the front. The
//! manifest is written after every change, so a job cut short loses at
//! most the request in flight.

use crate::device;
use crate::sync::{
    fit_crc, header, ride_file, LIST_TIMEOUT_MS, RETRY_MS, ride_name, trace_file, Activities, Manifest, Pushed, Receipt, RideEntry, RideWork, Trace, TraceEntry,
    Traces, Upload, CLOUD, MANIFEST, PIECE,
};
use crate::shapes::ContractValue;
use crate::{native, stored, Vana, CLOUD_TOKEN, FIT_TIMEOUT_MS};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, Outcome, Request, Store};
use serde_json::{json, Value as Json};
use std::collections::VecDeque;

/// One request a job sends, and what its outcome means.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// The channel, the handshake and the clock (`Vana::connect`).
    Open,
    Load,
    Save,
    ListRides,
    Ride(RideWork),
    /// The FIT file is downloaded; keep it.
    KeepFit { id: String, name: String, confirm: Option<Receipt>, fit: Vec<u8> },
    CloudWorkout,
    PushWorkout { etag: String, codec: Vec<u8> },
    /// Read back the name of the workout just pushed.
    PushedName { etag: String },
    ListTraces,
    /// How much of the trace the phone holds.
    Stat(Trace),
    Piece { trace: Trace, offset: u64 },
    /// The device was still sizing the trace (503): ask again after its Retry-After.
    Retry { trace: Trace, offset: u64 },
    Append { trace: Trace, offset: u64, size: u64, bytes: Vec<u8> },
    /// Start a background fetch for each file the cloud lacks.
    Pending,
    Upload(Upload),
    /// A background fetch ended; `true` when every request in it succeeded.
    Mark(Upload, bool),
    Retire(String),
    /// Tell the Swift module the pass ended; `more` when it stopped short.
    Done { more: bool },
}

#[derive(Default)]
pub struct Job {
    steps: VecDeque<Step>,
    wait: Option<Step>,
    problem: String,
}

impl Job {
    pub fn new(steps: impl IntoIterator<Item = Step>) -> Job {
        Job { steps: steps.into_iter().collect(), ..Job::default() }
    }

    fn then(&mut self, steps: impl IntoIterator<Item = Step>) {
        for step in steps.into_iter().collect::<Vec<_>>().into_iter().rev() {
            self.steps.push_front(step);
        }
    }

    /// A device step failed: keep what is kept, say why, and end the pass.
    fn stop(&mut self, why: String) {
        let done = self.steps.iter().any(|s| matches!(s, Step::Done { .. }));
        self.steps.clear();
        self.steps.push_back(Step::Save);
        if done {
            self.steps.push_back(Step::Done { more: true });
        }
        self.problem = why;
    }
}

/// The steps of one pass on a connect.
pub fn pass() -> Job {
    Job::new([Step::Open, Step::Load, Step::ListRides, Step::CloudWorkout, Step::ListTraces, Step::Pending, Step::Done { more: false }])
}

fn storage(op: &str, args: Json) -> Answer {
    Answer::Later(Request::storage(json!({ "version": 1, "op": op, "args": args }).to_string().into_bytes()))
}

/// The bytes of a `fs.readFile` reply, or why there are none.
fn read(outcome: Outcome) -> Result<Vec<u8>, String> {
    let Outcome::Storage(bytes) = outcome else { return Err("expected a storage result".into()) };
    let v: Json = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if let Some(e) = v.get("error") {
        return Err(e.to_string());
    }
    B64.decode(v["base64"].as_str().unwrap_or_default()).map_err(|e| e.to_string())
}

fn stat_size(outcome: Outcome) -> u64 {
    match outcome {
        Outcome::Storage(bytes) => serde_json::from_slice::<Json>(&bytes).ok().and_then(|v| v["size"].as_u64()).unwrap_or(0),
        _ => 0,
    }
}

/// The head and the body of a response the device sent.
fn split(response: &[u8]) -> (String, &[u8]) {
    let at = response.windows(4).position(|w| w == b"\r\n\r\n").map_or(response.len(), |i| i + 4);
    let (head, body) = response.split_at(at);
    (String::from_utf8_lossy(head).into_owned(), body)
}

fn status(head: &str) -> u16 {
    head.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0)
}

impl Vana {
    fn manifest(&mut self) -> &mut Manifest {
        self.manifest.get_or_insert_with(Manifest::default)
    }

    /// Run `key`'s job until it sends a request or ends; its end answers
    /// the sync status.
    pub(crate) fn drive(&mut self, store: &mut Store, key: &str) -> Result<Answer, DataError> {
        loop {
            let job = self.jobs.get_mut(key).expect("a job runs");
            let Some(step) = job.steps.pop_front() else {
                let job = self.jobs.remove(key).expect("a job runs");
                if !job.problem.is_empty() {
                    self.problem = job.problem;
                }
                return Ok(Answer::Now(self.status(store).to_value()));
            };
            if self.local(key, &step) {
                continue;
            }
            match self.start(store, &step) {
                Ok(Some(answer)) => {
                    self.jobs.get_mut(key).expect("a job runs").wait = Some(step);
                    return Ok(answer);
                }
                Ok(None) => {}
                Err(why) => self.jobs.get_mut(key).expect("a job runs").stop(why),
            }
        }
    }

    /// The outcome of `key`'s request in flight.
    pub(crate) fn step(&mut self, store: &mut Store, key: &str, outcome: Outcome) -> Result<Answer, DataError> {
        let Some(step) = self.jobs.get_mut(key).and_then(|j| j.wait.take()) else {
            return Err(DataError::Unavailable("the sync lost its place".into()));
        };
        if step == Step::Open {
            match self.connect(outcome) {
                // The handshake has more to say.
                Ok(Answer::Later(request)) => {
                    self.jobs.get_mut(key).expect("a job runs").wait = Some(Step::Open);
                    return Ok(Answer::Later(request));
                }
                Ok(Answer::Now(_)) => {}
                Err(why) => {
                    self.session = None;
                    self.opening = None;
                    self.jobs.get_mut(key).expect("a job runs").stop(why);
                }
            }
            return self.drive(store, key);
        }
        if let Err(why) = self.finish(key, step, outcome) {
            // The channel may be gone or out of step: the next pass opens a new one.
            self.session = None;
            self.jobs.get_mut(key).expect("a job runs").stop(why);
        }
        self.drive(store, key)
    }

    pub(crate) fn status(&self, store: &Store) -> crate::shapes::SyncStatus {
        let manifest = self.manifest.clone().unwrap_or_default();
        manifest.status(self.utc_offset_min, store.get(CLOUD_TOKEN).is_some(), &self.problem)
    }

    /// Run `step` here when it sends nothing; whether it was one of those.
    fn local(&mut self, key: &str, step: &Step) -> bool {
        match step {
            Step::Pending => {
                let fresh: Vec<Step> =
                    self.manifest().pending_uploads().into_iter().filter(|u| !self.enqueued.contains(&u.id())).map(Step::Upload).collect();
                self.jobs.get_mut(key).expect("a job runs").then(fresh);
            }
            Step::Mark(upload, ok) => {
                self.enqueued.remove(&upload.id());
                if *ok {
                    self.manifest().mark_uploaded(upload);
                }
            }
            _ => return false,
        }
        true
    }

    /// The request that begins `step`, or `None` when it needs none.
    fn start(&mut self, store: &mut Store, step: &Step) -> Result<Option<Answer>, String> {
        let token = store.get(CLOUD_TOKEN).map(str::to_string);
        Ok(Some(match step {
            Step::Open => self.open(store, true)?,
            Step::Load if self.manifest.is_some() => return Ok(None),
            Step::Load => storage("fs.readFile", json!({ "path": MANIFEST })),
            // Never write a manifest that was not read first.
            Step::Save if self.manifest.is_none() => return Ok(None),
            Step::Save => {
                let bytes = self.manifest().bytes();
                storage("fs.atomicWriteFile", json!({ "path": MANIFEST, "bytes": bytes }))
            }
            Step::ListRides => self.request("GET", "/api/activities", &[], 15_000)?,
            Step::Ride(RideWork::Pull(ride)) => self.request("GET", &format!("/api/activities/{}.fit", ride.id), &[], FIT_TIMEOUT_MS)?,
            Step::Ride(RideWork::Confirm(id, r)) => {
                self.request("POST", &format!("/api/synced?activity={id}&receipt={}&crc={}", r.receipt, r.crc), &[], 15_000)?
            }
            Step::KeepFit { name, fit, .. } => storage("fs.writeFile", json!({ "path": ride_file(name), "bytes": fit })),
            Step::CloudWorkout => {
                let Some(token) = token else { return Ok(None) };
                let mut get = Request::get(&format!("{CLOUD}/v1/workout"));
                get.headers.push(("Authorization".into(), format!("Bearer {token}")));
                get.timeout_ms = Some(15_000);
                Answer::Later(get)
            }
            Step::PushWorkout { codec, .. } => self.request("PUT", "/api/workouts", codec, 15_000)?,
            Step::PushedName { .. } => self.request("GET", "/api/workouts", &[], 15_000)?,
            Step::ListTraces => self.request("GET", "/api/traces", &[], LIST_TIMEOUT_MS)?,
            Step::Stat(trace) => storage("fs.stat", json!({ "path": trace_file(&trace.name) })),
            Step::Piece { trace, offset } => {
                self.request("GET", &format!("/api/traces/{}?offset={offset}&length={PIECE}", trace.name), &[], 60_000)?
            }
            Step::Retry { trace, offset } => {
                self.exchange("GET", &format!("/api/traces/{}?offset={offset}&length={PIECE}", trace.name), &[], RETRY_MS, 60_000)?
            }
            Step::Append { trace, bytes, .. } => storage("fs.appendFile", json!({ "path": trace_file(&trace.name), "bytes": bytes })),
            Step::Upload(upload) => {
                let Some(token) = token else { return Ok(None) };
                self.enqueued.insert(upload.id());
                let request = json!({
                    "url": upload.url(), "method": "PUT", "bodyFrom": upload.file(),
                    "headers": [{ "name": "Authorization", "value": format!("Bearer {token}") }],
                });
                let args = json!({ "id": upload.id(), "title": "VANA sync", "requests": [request] });
                Answer::Later(Request::native(json!({ "extension": "background-transfer", "send": "backgroundFetch", "args": args }).to_string().into_bytes()))
            }
            Step::Retire(id) => Answer::Later(Request::native(
                json!({ "extension": "background-transfer", "send": "retireBackgroundFetch", "args": { "id": id } }).to_string().into_bytes(),
            )),
            Step::Done { more } => native(json!({ "op": "done", "more": more })),
            Step::Pending | Step::Mark(..) => return Ok(None),
        }))
    }

    /// What `step`'s outcome changes, and the steps it adds.
    fn finish(&mut self, key: &str, step: Step, outcome: Outcome) -> Result<(), String> {
        let mut then = Vec::new();
        match step {
            Step::Open | Step::Pending | Step::Mark(..) => {}
            Step::Load => self.manifest = Some(read(outcome).map(|b| Manifest::read(&b)).unwrap_or_default()),
            Step::Save => stored(outcome).map_err(|e| format!("could not keep the sync record: {e}"))?,
            Step::ListRides => {
                let body = self.body(outcome)?;
                let listed: Activities = device::json(&body)?;
                then.extend(self.manifest().ride_work(&listed.activities).into_iter().map(Step::Ride));
            }
            Step::Ride(RideWork::Pull(ride)) => {
                let response = self.response(outcome)?;
                let (head, fit) = split(&response);
                device::saved(&head, fit.len() as u64)?;
                let crc = fit_crc(fit).ok_or("the bike computer sent no FIT file")?;
                let confirm = header(&head, "X-Receipt").and_then(|r| r.parse().ok()).map(|receipt| Receipt { receipt, crc });
                then.push(Step::KeepFit { name: ride_name(&ride), id: ride.id, confirm, fit: fit.to_vec() });
            }
            Step::KeepFit { id, name, confirm, .. } => {
                stored(outcome).map_err(|e| format!("could not keep the ride: {e}"))?;
                self.manifest().rides.insert(id.clone(), RideEntry { name: name.clone(), confirm, uploaded: false });
                then.push(Step::Save);
                then.push(Step::Upload(Upload::Ride(name)));
                if let Some(r) = confirm {
                    then.push(Step::Ride(RideWork::Confirm(id, r)));
                }
            }
            Step::Ride(RideWork::Confirm(id, _)) => {
                let response = self.response(outcome)?;
                let manifest = self.manifest();
                match status(&split(&response).0) {
                    // Confirmed, or a ride that needs no receipt.
                    204 | 200 | 404 => {
                        if let Some(r) = manifest.rides.get_mut(&id) {
                            r.confirm = None;
                        }
                    }
                    // Another export since: the next pass downloads it again.
                    409 => {
                        manifest.rides.remove(&id);
                    }
                    s => return Err(device::refusal(s)),
                }
                then.push(Step::Save);
            }
            Step::CloudWorkout => match outcome {
                Outcome::Response(r) if r.status == 200 => {
                    let etag = r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("etag")).map(|(_, v)| v.clone()).unwrap_or_default();
                    if self.manifest().workout.as_ref().is_none_or(|w| w.etag != etag) && !r.body.is_empty() {
                        then.push(Step::PushWorkout { etag, codec: r.body });
                    }
                }
                Outcome::Response(r) if r.status == 204 => {}
                Outcome::Response(r) => self.problem_in(key, format!("the cloud answered {} for the workout", r.status)),
                Outcome::Failed { message, .. } => self.problem_in(key, format!("the cloud is out of reach ({message})")),
                _ => {}
            },
            Step::PushWorkout { etag, .. } => {
                self.body(outcome).map_err(|e| format!("the bike computer refused the workout ({e})"))?;
                then.push(Step::PushedName { etag });
            }
            Step::PushedName { etag } => {
                let today = device::today(&self.body(outcome)?)?;
                self.manifest().workout = Some(Pushed { etag, name: today.name });
                then.push(Step::Save);
            }
            Step::ListTraces => {
                let raw = self.raw(outcome)?;
                // A bike computer without the trace routes has nothing to give.
                if device::response(&raw)?.status == 404 {
                    return Ok(());
                }
                let listed: Traces = device::json(device::body(&raw)?)?;
                then.extend(self.manifest().traces_to_pull(&listed.traces).into_iter().map(Step::Stat));
            }
            Step::Stat(trace) => {
                let offset = stat_size(outcome);
                then.push(Step::Piece { trace, offset });
            }
            Step::Piece { trace, offset } | Step::Retry { trace, offset } => {
                let response = self.response(outcome)?;
                let (head, body) = split(&response);
                let size = header(&head, "X-Trace-Size").and_then(|s| s.parse().ok()).unwrap_or(trace.size);
                match status(&head) {
                    200 | 206 if !body.is_empty() && offset < size => {
                        then.push(Step::Append { trace, offset, size, bytes: body.to_vec() });
                    }
                    // At or past its end, or gone from the device: the phone keeps what it has.
                    200 | 206 | 404 | 416 => {
                        self.manifest().traces.insert(
                            trace.name.clone(),
                            TraceEntry { bytes_local: offset, size_seen: size, complete: true, uploaded: false },
                        );
                        then.extend([Step::Save, Step::Upload(Upload::Trace(trace.name))]);
                    }
                    503 => then.push(Step::Retry { trace, offset }),
                    s => return Err(device::refusal(s)),
                }
            }
            Step::Append { trace, offset, size, bytes } => {
                stored(outcome).map_err(|e| format!("could not keep the trace: {e}"))?;
                let offset = offset + bytes.len() as u64;
                self.manifest().traces.insert(trace.name.clone(), TraceEntry { bytes_local: offset, size_seen: size, ..TraceEntry::default() });
                then.extend([Step::Save, Step::Piece { trace, offset }]);
            }
            Step::Upload(upload) => {
                // A fetch already under this id is on its way; anything else waits for the next pass.
                if let Err(why) = crate::module(outcome).and_then(|v| v.get("error").map_or(Ok(()), |e| Err(e.to_string()))) {
                    if !why.contains("InvalidStateError") {
                        self.problem_in(key, format!("{} did not start uploading ({why})", upload.id()));
                    }
                }
            }
            Step::Retire(_) => {}
            Step::Done { .. } => {
                self.manifest().last_sync_ms = Some(self.now_ms);
                if self.jobs.get(key).is_some_and(|j| j.problem.is_empty()) {
                    self.problem.clear();
                }
                then.push(Step::Save);
            }
        }
        self.jobs.get_mut(key).expect("a job runs").then(then);
        Ok(())
    }

    fn problem_in(&mut self, key: &str, why: String) {
        self.jobs.get_mut(key).expect("a job runs").problem = why;
    }
}
