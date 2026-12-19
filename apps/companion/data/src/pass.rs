use crate::device;
use crate::diag::Ship;
use crate::pairing::{Bonding, Heard};
use crate::state::{Phase, Problem, Running, Sync};
use crate::sync::{
    fit_crc, header, plain_name, ride_file, Activities, Backoff, Fault, Landing, Pushed, Receipt, Refused, RideEntry, RideWork, Skip, Upload, CLOUD,
    MANIFEST, MANIFEST_BAD, WAITS_PER_REQUEST,
};
use crate::shapes::ContractValue;
use crate::{native, Record, Vana, FIT_TIMEOUT_MS};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, DataError, Outcome, Request};
use serde_json::{json, Value as Json};
use std::collections::{HashSet, VecDeque};

const DIRECT_TIMEOUT_MS: u32 = 20_000;

/// One request a job sends, and what its outcome means.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Load,
    KeepBad(Vec<u8>),
    Save,
    Events,
    /// Decide from the revision, the cloud's workout and the screens what
    /// this pass asks of the device.
    Plan,
    /// Ask the Swift module for a fresh channel.
    OpenChannel,
    Clock,
    Unbond,
    Forget,
    /// Close the channel unless a screen holds it.
    Release,
    /// Tell the device the phone did all it can for this revision now:
    /// written unless the pass was cut short.
    Ack(u32),
    ListRides,
    Ride(RideWork),
    /// The FIT file is downloaded; keep it.
    KeepFit { id: String, name: String, confirm: Option<Receipt>, fit: Vec<u8> },
    CloudWorkout,
    PushWorkout { etag: String, codec: Vec<u8>, waits: u32, after_ms: u32 },
    /// Read back the name of the workout just pushed.
    PushedName { etag: String },
    SendNow,
    /// One ride's upload as a plain request: it lands within the wake, where
    /// a background fetch iOS treats as discretionary and holds.
    Put(Upload),
    Pending,
    Upload(Upload),
    /// A background fetch ended.
    Mark(Upload, Landing),
    /// The cloud account changed: every file goes to the new one.
    Rebase,
    Retire(String),
    Done,
    /// Take in the log an earlier launch kept, once.
    ReadLog,
    SaveLog,
    /// Send the log to the cloud, if `Ship` says it is due.
    ShipLog(Ship),
    /// Queue Strava's next request, if one is due (`strava_pass`).
    StravaNext,
    StravaRefresh,
    StravaRead(String),
    StravaUpload { name: String, sha: String, fit: Vec<u8> },
    StravaPoll { sha: String, upload: u64 },
}

impl Step {
    fn needs_device(&self) -> bool {
        matches!(
            self,
            Step::OpenChannel
                | Step::Clock
                | Step::Unbond
                | Step::Ack(_)
                | Step::ListRides
                | Step::Ride(_)
                | Step::CloudWorkout
                | Step::PushWorkout { .. }
                | Step::PushedName { .. }
        )
    }

    /// The step asks the device something, so the pass changed what the phone knows.
    fn asks_device(&self) -> bool {
        self.needs_device() && !matches!(self, Step::CloudWorkout)
    }
}

#[derive(Debug)]
pub enum Stop {
    /// The link or the channel went, and why.
    Lost(String),
    Problem(Problem),
    /// The device is recording: everything but `/api/status` waits for the
    /// ride's end, whose revision brings the next pass.
    Ride,
}

impl From<String> for Stop {
    fn from(why: String) -> Stop {
        Stop::Lost(why)
    }
}

impl From<&str> for Stop {
    fn from(why: &str) -> Stop {
        Stop::Lost(why.into())
    }
}

#[derive(Default)]
pub struct Job {
    /// The source whose request carries the job. The runner keeps one
    /// request per mutation: that source's next call means this one's is gone.
    pub source: String,
    pub since_ms: f64,
    steps: VecDeque<Step>,
    wait: Option<Step>,
    problem: Option<Problem>,
    link_lost: Option<String>,
    /// A stop dropped the device's steps: the plan adds none.
    halted: bool,
    reached: bool,
    /// The pass was cut short of its plan, by the device being busy or
    /// something to ask again soon: no ack, so the device reminds the phone.
    incomplete: bool,
    /// The pass asked the device something.
    moved: bool,
    /// The app is on screen: no wake's time runs out under it.
    pub shown: bool,
    /// Uploads this job has sent directly once, and Strava's requests: a
    /// second try waits for the next job.
    pub(crate) tried: HashSet<String>,
    /// Strava asked to wait, or did not answer: nothing more goes to it in this job.
    pub(crate) strava_stop: bool,
}

impl Job {
    pub fn new(steps: impl IntoIterator<Item = Step>) -> Job {
        Job { steps: steps.into_iter().collect(), ..Job::default() }
    }

    /// The step in flight, for the log.
    pub fn at(&self) -> String {
        self.wait.as_ref().map_or("between steps".into(), |s| format!("{s:?}").chars().take(60).collect())
    }

    pub(crate) fn then(&mut self, steps: impl IntoIterator<Item = Step>) {
        for step in steps.into_iter().collect::<Vec<_>>().into_iter().rev() {
            self.steps.push_front(step);
        }
    }

    /// Where the device's work ends: the uploads, the close and the end come after it.
    fn device_end(&self) -> usize {
        self.steps.iter().position(|s| matches!(s, Step::Pending | Step::SendNow | Step::Release | Step::Done)).unwrap_or(self.steps.len())
    }

    /// A screen's hold joined this job: it ends with the channel open, or
    /// closed once the screen lets go.
    pub fn hold(&mut self, held: bool) {
        match held {
            // A plan still to come reads `held` itself.
            true if self.steps.contains(&Step::Plan) || self.steps.contains(&Step::OpenChannel) => {}
            true => {
                let at = self.steps.iter().position(|s| matches!(s, Step::Release | Step::Done)).unwrap_or(self.steps.len());
                self.steps.insert(at, Step::OpenChannel);
            }
            false if self.steps.contains(&Step::Release) => {}
            false => self.steps.push_back(Step::Release),
        }
    }

    /// The app came to the front while this job runs: a ride a wake cut
    /// short comes in it, even once its plan has run.
    pub fn show(&mut self, cut_waiting: bool) {
        let planned = !self.steps.contains(&Step::Plan) && !self.steps.contains(&Step::ListRides);
        if std::mem::replace(&mut self.shown, true) || !cut_waiting || !planned || self.halted {
            return;
        }
        let at = self.device_end();
        let release = (!self.steps.contains(&Step::Release)).then_some(Step::Release);
        for step in [Some(Step::OpenChannel), Some(Step::ListRides), release].into_iter().flatten().rev() {
            self.steps.insert(at, step);
        }
    }

    fn stop(&mut self, stop: Stop) {
        self.steps.retain(|s| !s.needs_device());
        self.halted = true;
        match stop {
            Stop::Lost(why) => self.link_lost = self.link_lost.take().or(Some(why)),
            Stop::Problem(p) => self.fault(p),
            Stop::Ride => self.incomplete = true,
        }
    }

    /// A problem the pass goes on past: it still runs its plan and acks.
    fn fault(&mut self, problem: Problem) {
        self.problem = self.problem.take().or(Some(problem));
    }
}

/// The steps of one pass: `Plan` adds the device's, and asks the cloud
/// once the device's files are pulled. Each upload gets its background
/// fetch before it is sent directly: a wake that ends under the direct
/// request still leaves the fetch to land it. Strava's work comes last.
pub fn pass() -> Job {
    Job::new([Step::Load, Step::ReadLog, Step::Events, Step::Plan, Step::Pending, Step::SendNow, Step::Release, Step::Done, Step::StravaNext])
}

/// Strava's work alone, as the app on screen moves it on: the module's
/// events first, for the clock its budget is counted by.
pub fn strava() -> Job {
    Job::new([Step::Events, Step::Load, Step::StravaNext])
}

pub fn forget() -> Job {
    Job::new([Step::OpenChannel, Step::Unbond, Step::Forget])
}

/// A wake's note: the log is kept, and sent once it has grown. The
/// module's events bring the clock the bound is measured by.
pub fn note() -> Job {
    Job::new([Step::Events, Step::ReadLog, Step::SaveLog, Step::ShipLog(Ship::Note)])
}

pub fn storage(op: &str, args: Json) -> Answer {
    Answer::Later(Request::storage(json!({ "version": 1, "op": op, "args": args }).to_string().into_bytes()))
}

pub(crate) fn storage_reply(outcome: Outcome) -> Result<Json, String> {
    match outcome {
        Outcome::Storage(bytes) => {
            let v: Json = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            match v.get("error") {
                Some(e) => Err(e.as_str().map_or_else(|| e.to_string(), str::to_string)),
                None => Ok(v),
            }
        }
        Outcome::Failed { message, .. } => Err(message),
        _ => Err("expected a storage result".into()),
    }
}

/// background-transfer refuses an id it still holds: `TypeError` while its
/// fetch runs (Transfers.swift `start`), `InvalidStateError` while its files
/// are kept (BackgroundTransfer.kt).
fn already_fetching(why: &str) -> bool {
    why.contains("TypeError") || why.contains("InvalidStateError")
}

/// iOS says `ENOENT`; Android's filesystem says `No such file or directory (os error 2)`.
pub(crate) fn missing(why: &str) -> bool {
    why.contains("ENOENT") || why.contains("No such file or directory") || why.contains("os error 2)")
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

fn refusal(status: u16, body: &[u8]) -> String {
    serde_json::from_slice::<Json>(body).ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or_else(|| status.to_string())
}

fn retry_after_ms(head: &str) -> Option<u32> {
    header(head, "Retry-After").and_then(|s| s.parse::<u32>().ok()).map(|s| s.clamp(1, 30) * 1000)
}

impl Vana {
    pub(crate) fn drive(&mut self, key: &str) -> Result<Answer, DataError> {
        loop {
            let job = self.jobs.get_mut(key).expect("a job runs");
            let Some(step) = job.steps.pop_front() else {
                // The pairing's orders go before the job answers: nothing else may ask the module soon.
                if self.companion.pairing.has_orders() {
                    job.steps.push_back(Step::Events);
                    continue;
                }
                self.jobs.remove(key);
                return Ok(Answer::Now(self.view().to_value()));
            };
            if self.local(key, &step) {
                continue;
            }
            if let Some(what) = logged(&step) {
                self.log.note(self.now_ms, what);
            }
            match self.start(&step) {
                Ok(Some(answer)) => {
                    let job = self.jobs.get_mut(key).expect("a job runs");
                    job.moved |= step.asks_device();
                    job.wait = Some(step);
                    return Ok(answer);
                }
                Ok(None) => {}
                Err(stop) => self.jobs.get_mut(key).expect("a job runs").stop(stop),
            }
        }
    }

    /// The outcome of `key`'s request in flight.
    pub(crate) fn step(&mut self, key: &str, outcome: Outcome) -> Result<Answer, DataError> {
        let Some(step) = self.jobs.get_mut(key).and_then(|j| j.wait.take()) else {
            return Err(DataError::Unavailable("the sync lost its place".into()));
        };
        let result = self.finish(key, step, outcome);
        let job = self.jobs.get_mut(key).expect("a job runs");
        if let Err(stop) = result {
            job.stop(stop);
        }
        self.drive(key)
    }

    fn job(&mut self, key: &str) -> &mut Job {
        self.jobs.get_mut(key).expect("a job runs")
    }

    fn manifest(&mut self) -> &mut crate::sync::Manifest {
        match &mut self.record {
            Record::Read(m) => m,
            _ => unreachable!("device steps run after Load"),
        }
    }

    /// Run `step` here when it sends nothing; whether it was one of those.
    fn local(&mut self, key: &str, step: &Step) -> bool {
        match step {
            Step::Load => match std::mem::replace(&mut self.record, Record::Unread) {
                Record::Unparsed(bytes) => self.job(key).then([Step::KeepBad(bytes)]),
                Record::Unreadable(why) => {
                    self.record = Record::Unreadable(why.clone());
                    self.job(key).stop(Stop::Problem(Problem::Manifest(why)));
                    self.job(key).steps.retain(|s| !matches!(s, Step::Pending));
                }
                Record::Unread => return false,
                read @ Record::Read(_) => self.record = read,
            },
            Step::SendNow => {
                let Record::Read(m) = &self.record else { return true };
                let mut now = m.pending_uploads(self.now_ms);
                now.retain(|u| !self.puts_in_flight.contains(&u.id()));
                let job = self.job(key);
                now.retain(|u| job.tried.insert(u.id()));
                job.then(now.into_iter().map(Step::Put));
            }
            Step::Pending => {
                let Record::Read(m) = &self.record else { return true };
                let fresh: Vec<Step> = m.pending_uploads(self.now_ms).into_iter().filter(|u| !self.enqueued.contains(&u.id())).map(Step::Upload).collect();
                self.job(key).then(fresh);
            }
            Step::Mark(upload, landing) => {
                self.enqueued.remove(&upload.id());
                if let Record::Read(m) = &mut self.record {
                    m.land(upload, *landing, self.now_ms);
                }
            }
            Step::Rebase => {
                if let Record::Read(m) = &mut self.record {
                    m.forget_uploads();
                }
            }
            Step::Plan => self.plan(key),
            Step::StravaNext => self.strava_next(key),
            Step::OpenChannel if self.companion.link.ready() => self.job(key).reached = true,
            Step::Release if self.companion.held || self.companion.link.channel().is_none() => {}
            Step::Ack(_) if self.job(key).incomplete => {}
            // A receipt lets the device drop its copy: only for a ride the record on disk holds.
            Step::Ride(RideWork::Confirm { name, .. }) if self.manifest_unsaved => {
                self.log.note(self.now_ms, format!("the receipt for {name} waits: the sync record is not saved"));
            }
            Step::Done => self.done(key),
            Step::ShipLog(ship) => {
                let now_ms = self.now_ms;
                let refused = matches!(&self.record, Record::Read(m) if m.token_refused());
                // The cloud keeps one log per account, named for the phone.
                let log = self.companion.cloud.as_ref().map(|_| Upload::Log("phone".into())).filter(|u| !refused && !self.enqueued.contains(&u.id()));
                if let Some(upload) = log.filter(|_| self.log.ship_due(now_ms, *ship)) {
                    self.log.shipped(now_ms);
                    self.job(key).then([Step::Upload(upload)]);
                }
            }
            Step::Upload(_) | Step::Put(_) if self.companion.cloud.is_none() => {}
            Step::Put(upload) if self.puts_in_flight.contains(&upload.id()) => {}
            Step::CloudWorkout if self.companion.cloud.is_none() || self.companion.link.peer().is_none() => {}
            Step::Save if !matches!(self.record, Record::Read(_)) => {}
            Step::ReadLog if self.log.read => {}
            Step::SaveLog if !self.log.unsaved => {}
            Step::Upload(upload) if self.enqueued.contains(&upload.id()) => {}
            _ => return false,
        }
        true
    }

    /// The request that begins `step`, or `None` when it needs none.
    fn start(&mut self, step: &Step) -> Result<Option<Answer>, Stop> {
        Ok(Some(match step {
            Step::Load => storage("fs.readFile", json!({ "path": MANIFEST })),
            Step::KeepBad(bytes) => storage("fs.writeFile", json!({ "path": MANIFEST_BAD, "bytes": bytes })),
            Step::Save => storage("fs.atomicWriteFile", json!({ "path": MANIFEST, "bytes": self.manifest().bytes() })),
            Step::Events => native(json!({ "op": "events" })),
            Step::OpenChannel => native(json!({ "op": "open" })),
            Step::Clock => self.exchange("PUT", &clock_path(self.now_ms, self.phone_offset_min), &[], 0, 15_000)?,
            Step::Unbond => self.exchange("DELETE", "/api/phone", &[], 0, 15_000)?,
            // An unbond the device never heard, as away from it, leaves it holding the bond.
            Step::Forget => {
                if !matches!(self.companion.pairing.bond, Bonding::Forgotten(_)) {
                    self.companion.pairing.forget(Heard::Kept);
                }
                native(json!({ "op": "events" }))
            }
            Step::Release => native(json!({ "op": "close" })),
            Step::Ack(revision) => native(json!({ "op": "ack", "revision": revision })),
            Step::ListRides => self.exchange("GET", "/api/activities", &[], 0, 15_000)?,
            Step::Ride(RideWork::Pull { ride, .. }) => self.exchange("GET", &format!("/api/activities/{}.fit", ride.id), &[], 0, FIT_TIMEOUT_MS)?,
            Step::Ride(RideWork::Confirm { id, receipt: r, .. }) => {
                self.exchange("POST", &format!("/api/synced?activity={id}&receipt={}&crc={}", r.receipt, r.crc), &[], 0, 15_000)?
            }
            Step::KeepFit { name, fit, .. } => storage("fs.writeFile", json!({ "path": ride_file(name), "bytes": fit })),
            Step::CloudWorkout => {
                let token = self.companion.cloud.as_ref().map_or("", |a| a.0.as_str());
                let mut get = Request::get(&format!("{CLOUD}/v1/workout"));
                get.headers.push(("Authorization".into(), format!("Bearer {token}")));
                get.timeout_ms = Some(15_000);
                Answer::Later(get)
            }
            Step::PushWorkout { codec, after_ms, .. } => {
                self.companion.link.progress(|r| *r = Running { step: Phase::Workout, done: 0, total: 1 });
                self.exchange("PUT", "/api/workouts", codec, *after_ms, 15_000)?
            }
            Step::PushedName { .. } => self.exchange("GET", "/api/workouts", &[], 0, 15_000)?,
            Step::Upload(upload) => {
                let token = self.companion.cloud.as_ref().map_or(String::new(), |a| a.0.clone());
                self.enqueued.insert(upload.id());
                let request = json!({
                    "url": upload.url(), "method": "PUT", "bodyFrom": upload.file(),
                    "headers": [{ "name": "Authorization", "value": format!("Bearer {token}") }],
                });
                let args = json!({ "id": upload.id(), "title": "VANA sync", "requests": [request] });
                Answer::Later(Request::native(json!({ "extension": "background-transfer", "send": "backgroundFetch", "args": args }).to_string().into_bytes()))
            }
            Step::Put(upload) => {
                let token = self.companion.cloud.as_ref().map_or(String::new(), |a| a.0.clone());
                self.puts_in_flight.insert(upload.id());
                let mut put = Request::get(&upload.url()).body_from(upload.file()).timeout(DIRECT_TIMEOUT_MS);
                put.method = "PUT".into();
                put.headers.push(("Authorization".into(), format!("Bearer {token}")));
                Answer::Later(put)
            }
            Step::Retire(id) => Answer::Later(Request::native(
                json!({ "extension": "background-transfer", "send": "retireBackgroundFetch", "args": { "id": id } }).to_string().into_bytes(),
            )),
            Step::ReadLog => storage("fs.readFile", json!({ "path": crate::diag::FILE })),
            Step::SaveLog => {
                self.log.unsaved = false;
                storage("fs.atomicWriteFile", json!({ "path": crate::diag::FILE, "bytes": self.log.bytes() }))
            }
            Step::StravaRefresh | Step::StravaRead(_) | Step::StravaUpload { .. } | Step::StravaPoll { .. } => return Ok(self.strava_start(step)),
            Step::SendNow | Step::Pending | Step::Mark(..) | Step::Rebase | Step::Plan | Step::Done | Step::ShipLog(_) | Step::StravaNext => {
                return Ok(None)
            }
        }))
    }

    /// The device's response, opened; a ride holding it off stops the pass's device work.
    fn reply(&mut self, outcome: Outcome) -> Result<Vec<u8>, Stop> {
        let response = self.response(outcome)?;
        let (head, body) = split(&response);
        if status(&head) == 503 && refusal(503, body) == "ride" {
            self.log.note(self.now_ms, "the bike computer is recording: the rest waits for the ride's end");
            return Err(Stop::Ride);
        }
        Ok(response)
    }

    fn http(&mut self, outcome: Outcome) -> Result<(u16, String, Vec<u8>), Stop> {
        let response = self.reply(outcome)?;
        let (head, body) = split(&response);
        Ok((status(&head), head, body.to_vec()))
    }

    /// What `step`'s outcome changes, and the steps it adds.
    fn finish(&mut self, key: &str, step: Step, outcome: Outcome) -> Result<(), Stop> {
        let mut then = Vec::new();
        match step {
            Step::SendNow | Step::Pending | Step::Mark(..) | Step::Rebase | Step::Plan | Step::Done | Step::ShipLog(_) | Step::StravaNext => {}
            step @ (Step::StravaRefresh | Step::StravaRead(_) | Step::StravaUpload { .. } | Step::StravaPoll { .. }) => {
                then = self.strava_finish(key, step, outcome);
            }
            Step::ReadLog => {
                let kept = storage_reply(outcome).ok().and_then(|v| B64.decode(v["base64"].as_str()?).ok()).unwrap_or_default();
                self.log.merge(&kept);
            }
            Step::SaveLog => {
                if let Err(why) = storage_reply(outcome) {
                    self.log.unsaved = true;
                    self.log.note(self.now_ms, format!("the log was not saved: {why}"));
                }
            }
            Step::Load => {
                self.load(outcome);
                then.push(Step::Load);
            }
            Step::KeepBad(_) => match storage_reply(outcome) {
                Ok(_) => self.record = Record::Read(Default::default()),
                Err(why) => {
                    self.record = Record::Unreadable(why.clone());
                    self.job(key).steps.retain(|s| !matches!(s, Step::Pending));
                    return Err(Stop::Problem(Problem::Manifest(why)));
                }
            },
            // The record in hand still steers this launch; the pass goes on.
            Step::Save => {
                let saved = storage_reply(outcome);
                self.manifest_unsaved = saved.is_err();
                if let Err(why) = saved {
                    self.job(key).fault(Problem::Storage(why));
                }
            }
            Step::Events => {
                let _ = self.module_reply(outcome);
            }
            Step::OpenChannel => {
                self.module_reply(outcome)?;
                if !self.companion.link.ready() {
                    return Err("no channel came".into());
                }
                self.job(key).reached = true;
            }
            Step::Clock => {
                self.response(outcome)?;
                if let Some(peer) = self.companion.link.peer() {
                    peer.clocked = true;
                }
                self.job(key).reached = true;
            }
            Step::Unbond => {
                let (heard, said) = match self.response(outcome).map(|r| status(&split(&r).0)) {
                    Ok(200..=299) => (Heard::Forgot, "the bike computer forgot this phone".into()),
                    Ok(status) => (Heard::Kept, format!("the bike computer kept this phone ({status})")),
                    Err(why) => (Heard::Kept, format!("the bike computer kept this phone ({why})")),
                };
                self.log.note(self.now_ms, said);
                self.companion.pairing.forget(heard);
            }
            // Its request carried the forget's orders to the Swift module.
            Step::Forget => {
                let _ = self.module_reply(outcome);
                self.companion.link.forgotten();
                self.companion.sync = Sync::default();
            }
            Step::Release => {
                let _ = self.module_reply(outcome);
                self.companion.link.channel_lost();
            }
            Step::Ack(revision) => {
                self.module_reply(outcome)?;
                if let Some(peer) = self.companion.link.peer() {
                    peer.acked = Some(revision);
                }
                if let Record::Read(m) = &mut self.record {
                    if m.acked != Some(revision) {
                        m.acked = Some(revision);
                        then.push(Step::Save);
                    }
                }
            }
            Step::ListRides => {
                let body = device::body(&String::from_utf8_lossy(&self.reply(outcome)?)).map(str::to_string)?;
                let mut listed: Activities = device::json(&body)?;
                let named = listed.activities.len();
                listed.activities.retain(|l| plain_name(&l.id));
                if listed.activities.len() < named {
                    self.log.note(self.now_ms, format!("{} rides with unusable ids left alone", named - listed.activities.len()));
                }
                // A list taken while the device reads its journal may lack rides: no ack.
                self.job(key).incomplete |= listed.indexing;
                if !listed.indexing {
                    self.manifest().forget_unlisted(&listed.activities);
                }
                let (now_ms, shown) = (self.now_ms, self.job(key).shown);
                let (work, last) = self.manifest().ride_work(&listed.activities, now_ms, shown);
                let pulls = work.iter().chain(&last).filter(|w| matches!(w, RideWork::Pull { .. })).count() as u32;
                self.companion.link.progress(|r| *r = Running { step: Phase::Rides, done: 0, total: pulls });
                if self.manifest_unsaved {
                    then.push(Step::Save);
                }
                then.extend(work.into_iter().map(Step::Ride));
                // A ride a wake cut short goes after the ack, last of the device's work: it holds back nothing else.
                let job = self.job(key);
                let at = job.device_end();
                for (i, w) in last.into_iter().enumerate() {
                    job.steps.insert(at + i, Step::Ride(w));
                }
            }
            Step::Ride(RideWork::Pull { ride, name }) => {
                let (status, head, fit) = match self.http(outcome) {
                    Err(Stop::Lost(why)) => {
                        let steps = self.cut_ride(name, why.clone());
                        return finish_with(self.job(key), steps, Stop::Lost(why));
                    }
                    reply => reply?,
                };
                match status {
                    200 => match device::saved(&head, fit.len() as u64).map(|()| fit_crc(&fit)) {
                        Ok(Some(crc)) => {
                            let confirm = header(&head, "X-Receipt").and_then(|r| r.parse().ok()).map(|receipt| Receipt { receipt, crc });
                            then.push(Step::KeepFit { name, id: ride.id, confirm, fit });
                        }
                        Ok(None) => then.extend(self.refuse_ride(name, "empty".into())),
                        Err(why) => then.extend(self.wait_ride(name, Fault::Download, why)),
                    },
                    409 => self.companion.link.progress(|r| r.done += 1),
                    // The device's word that the ride will never export.
                    422 => then.extend(self.refuse_ride(name, refusal(422, &fit))),
                    s => then.extend(self.wait_ride(name, Fault::Device, refusal(s, &fit))),
                }
            }
            Step::KeepFit { id, name, confirm, .. } => {
                // Backed off, so a full phone does not download the ride every
                // pass; the others still come, and the pass still acks.
                if let Err(why) = storage_reply(outcome) {
                    then.extend(self.wait_ride(name, Fault::Storage, why.clone()));
                    self.job(key).fault(Problem::Storage(why));
                    self.job(key).then(then);
                    return Ok(());
                }
                let account = self.manifest().account;
                self.manifest().rides.insert(name.clone(), RideEntry::Kept { id: id.clone(), confirm, uploaded: false, retry: None });
                self.companion.link.progress(|r| r.done += 1);
                then.push(Step::Save);
                then.push(Step::Upload(Upload::Ride { name: name.clone(), account }));
                if let Some(r) = confirm {
                    then.push(Step::Ride(RideWork::Confirm { id, name, receipt: r }));
                }
                // A ride a screen's late list brings: sent directly once the device's work is done.
                let job = self.job(key);
                if !job.steps.contains(&Step::SendNow) {
                    let at = job.steps.iter().position(|s| matches!(s, Step::Release | Step::Done)).unwrap_or(job.steps.len());
                    job.steps.insert(at, Step::SendNow);
                }
            }
            Step::Ride(RideWork::Confirm { name, .. }) => {
                let (status, _, body) = self.http(outcome)?;
                let now_ms = self.now_ms;
                let manifest = self.manifest();
                match status {
                    // Confirmed, or a ride that needs no receipt.
                    204 | 200 | 404 => {
                        if let Some(RideEntry::Kept { confirm, retry, .. }) = manifest.rides.get_mut(&name) {
                            *confirm = None;
                            *retry = None;
                        }
                    }
                    // Another export since: the next pass downloads it again.
                    409 => {
                        manifest.rides.remove(&name);
                        self.job(key).incomplete = true;
                    }
                    // Not confirmed: asked again once its backoff ends, on the phone's own schedule.
                    s => {
                        if let Some(RideEntry::Kept { retry, .. }) = manifest.rides.get_mut(&name) {
                            *retry = Some(Backoff::after(retry.as_ref(), Fault::Receipt, refusal(s, &body), now_ms));
                        }
                    }
                }
                then.push(Step::Save);
            }
            Step::CloudWorkout => match outcome {
                Outcome::Response(r) if r.status == 200 || r.status == 204 => {
                    // The cloud took the token again: what it refused goes up once more.
                    if self.manifest().refused_token.take().is_some() {
                        then.push(Step::Save);
                    }
                    let etag = r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("etag")).map(|(_, v)| v.clone()).unwrap_or_default();
                    let m = self.manifest();
                    let pushed = m.workout.as_ref().is_some_and(|w| w.etag == etag);
                    let given_up = m.workout_refused.as_ref().is_some_and(|w| w.etag == etag && w.skip.exhausted());
                    if r.status == 200 && !pushed && !given_up && !r.body.is_empty() {
                        if let Some(peer) = self.companion.link.peer() {
                            peer.pass.get_or_insert(Running { step: Phase::Workout, done: 0, total: 1 });
                        }
                        then.extend([Step::OpenChannel, Step::PushWorkout { etag, codec: r.body, waits: 0, after_ms: 0 }]);
                    }
                }
                Outcome::Response(r) if r.status == 401 || r.status == 403 => self.job(key).problem = Some(Problem::Account),
                _ => {}
            },
            Step::PushWorkout { etag, codec, waits, .. } => {
                let (status, head, body) = self.http(outcome)?;
                match (status, retry_after_ms(&head)) {
                    (200..=299, _) => then.push(Step::PushedName { etag }),
                    // Busy, not refused: wait as a ride does; past its bound the next pass pushes it.
                    (503, Some(after_ms)) if waits < WAITS_PER_REQUEST => then.push(Step::PushWorkout { etag, codec, waits: waits + 1, after_ms }),
                    (503, Some(_)) => self.job(key).incomplete = true,
                    _ => {
                        let m = self.manifest();
                        let previous = m.workout_refused.as_ref().filter(|w| w.etag == etag).map(|w| &w.skip);
                        m.workout_refused = Some(Refused { skip: Skip::again(previous, refusal(status, &body)), etag });
                        then.push(Step::Save);
                    }
                }
            }
            Step::PushedName { etag } => {
                // The PUT took it: a name that does not read back costs the name, not another push.
                let raw = String::from_utf8_lossy(&self.response(outcome)?).into_owned();
                let name = device::body(&raw).and_then(device::today).map(|t| t.name).unwrap_or_else(|why| {
                    self.log.note(self.now_ms, format!("the pushed workout's name did not read back: {why}"));
                    "Workout".into()
                });
                let m = self.manifest();
                m.workout = Some(Pushed { etag, name });
                m.workout_refused = None;
                then.push(Step::Save);
            }
            Step::Upload(upload) => {
                let started = self.module_reply(outcome).and_then(|v| v.get("error").map_or(Ok(()), |e| Err(e.to_string())));
                if started.is_err_and(|why| !already_fetching(&why)) {
                    self.enqueued.remove(&upload.id());
                }
            }
            Step::Put(upload) => {
                let id = upload.id();
                self.puts_in_flight.remove(&id);
                let landing = match &outcome {
                    Outcome::Response(r) => Landing::of((200..300).contains(&r.status), &[f64::from(r.status)]),
                    _ => Landing::Failed,
                };
                match landing {
                    // Its background fetch, started before it, still lands it.
                    Landing::Failed => self.log.note(self.now_ms, format!("{id} did not land now: in the background")),
                    landing => {
                        let now_ms = self.now_ms;
                        self.manifest().land(&upload, landing, now_ms);
                        then.push(Step::Save);
                        // The cloud has answered: the fetch held for it would only ask again.
                        if self.enqueued.remove(&id) {
                            then.push(Step::Retire(id));
                        }
                    }
                }
            }
            Step::Retire(_) => {}
        }
        self.job(key).then(then);
        Ok(())
    }

    /// What the pass asks of the device: rides while the revision is not
    /// the one last acknowledged or once one waiting out a backoff is due,
    /// then the cloud's workout when the bike
    /// lacks it, and a channel for any of them or for a screen. The
    /// device's files come before the cloud is asked: a wake's time goes to
    /// them first. The revision is acknowledged once the plan has run, rides
    /// still waiting or not: the device keeps each ride until its receipt,
    /// and stops reminding.
    fn plan(&mut self, key: &str) {
        if self.job(key).halted {
            return;
        }
        let held = self.companion.held;
        let shown = self.job(key).shown;
        let (acked, due) = match &self.record {
            Record::Read(m) => (m.acked, m.due(self.now_ms, shown)),
            _ => return,
        };
        if !self.companion.pairing.paired() {
            return;
        }
        let Some(peer) = self.companion.link.peer() else { return };
        let revision = peer.revision;
        let fresh = revision.is_some() && revision != acked;
        let rides = fresh || (revision.is_some() && due);
        let mut steps = Vec::new();
        let clock = !peer.clocked;
        if held || rides || clock {
            steps.push(Step::OpenChannel);
            if clock {
                steps.push(Step::Clock);
            }
            if rides {
                steps.push(Step::ListRides);
                peer.pass = Some(Running { step: Phase::Rides, done: 0, total: 0 });
            }
        }
        steps.push(Step::CloudWorkout);
        if let Some(revision) = revision.filter(|r| fresh || peer.acked != Some(*r)) {
            steps.push(Step::Ack(revision));
        }
        let job = self.job(key);
        job.reached |= revision.is_some() && !rides;
        job.then(steps);
    }

    fn done(&mut self, key: &str) {
        let job = self.job(key);
        let (problem, link_lost, reached, incomplete, moved) = (job.problem.take(), job.link_lost.clone(), job.reached, job.incomplete, job.moved);
        let acked = self.companion.link.peer().and_then(|p| p.acked);
        let revision = self.companion.link.peer().and_then(|p| p.revision);
        let end = match (&problem, &link_lost) {
            (Some(why), _) => format!("failed: {}", why.sentence()),
            (None, Some(why)) => format!("cut short: {why}"),
            (None, None) if !reached => "nothing reached the bike computer".into(),
            (None, None) if incomplete => "left work for a later pass".into(),
            (None, None) => "complete".into(),
        };
        let said = match (revision, acked) {
            (Some(r), Some(a)) if r == a => format!("acked {r}"),
            (Some(r), _) => format!("revision {r} not acked"),
            (None, _) => "no revision".into(),
        };
        self.log.note(self.now_ms, format!("pass end: {end}; {said}"));
        if let Some(peer) = self.companion.link.peer() {
            peer.pass = None;
        }
        let mut then = Vec::new();
        match &problem {
            // A record the phone cannot read leaves it nothing to do for this
            // revision until it reads again: the device stops reminding.
            Some(Problem::Manifest(_)) => then.extend(revision.filter(|r| acked != Some(*r)).map(Step::Ack)),
            Some(_) => {}
            // A pass that asked the device nothing changed nothing: the record stays as it is.
            None if reached && link_lost.is_none() && moved => {
                if let Record::Read(m) = &mut self.record {
                    m.last_sync_ms = Some(self.now_ms);
                    then.push(Step::Save);
                }
            }
            None => {}
        }
        then.push(Step::SaveLog);
        match (&problem, moved || link_lost.is_some()) {
            (Some(_), _) => then.push(Step::ShipLog(Ship::Problem)),
            (None, true) => then.push(Step::ShipLog(Ship::Pass)),
            (None, false) => {}
        }
        match problem {
            Some(why) => self.companion.sync = Sync::Failed { at_ms: self.now_ms, why },
            None if reached && link_lost.is_none() => self.companion.sync = Sync::Idle { last_ms: Some(self.now_ms) },
            None => {}
        }
        self.job(key).then(then);
    }

    /// A ride that failed on the way waits out its backoff, never given up:
    /// without its receipt the device keeps it.
    fn wait_ride(&mut self, name: String, fault: Fault, why: String) -> Vec<Step> {
        let now_ms = self.now_ms;
        let m = self.manifest();
        let previous = match m.rides.get(&name) {
            Some(RideEntry::Waiting(b)) => Some(b),
            _ => None,
        };
        let backoff = Backoff::after(previous, fault, why, now_ms);
        m.rides.insert(name, RideEntry::Waiting(backoff));
        self.companion.link.progress(|r| r.done += 1);
        vec![Step::Save]
    }

    /// The channel went under the ride's download, as at a wake's end.
    fn cut_ride(&mut self, name: String, why: String) -> Vec<Step> {
        let now_ms = self.now_ms;
        let m = self.manifest();
        let previous = match m.rides.get(&name) {
            Some(RideEntry::Waiting(b)) => Some(b),
            _ => None,
        };
        let backoff = Backoff::cut(previous, why, now_ms);
        self.log.note(now_ms, format!("{name} cut short, {} in a row", backoff.attempts));
        self.manifest().rides.insert(name, RideEntry::Waiting(backoff));
        vec![Step::Save]
    }

    /// A pass the runner let go of while a ride downloaded: the wake ended under it.
    pub(crate) fn let_go(&mut self, job: &Job) -> bool {
        let Some(Step::Ride(RideWork::Pull { name, .. })) = &job.wait else { return false };
        if !matches!(self.record, Record::Read(_)) {
            return false;
        }
        self.cut_ride(name.clone(), "the app let the download go".into());
        true
    }

    pub(crate) fn let_go_upload(&mut self, job: &Job) {
        if let Some(Step::Put(upload)) = &job.wait {
            self.puts_in_flight.remove(&upload.id());
        }
        self.let_go_strava(job.wait.as_ref());
    }

    fn refuse_ride(&mut self, name: String, why: String) -> Vec<Step> {
        self.manifest().rides.insert(name, RideEntry::Refused { why });
        self.companion.link.progress(|r| r.done += 1);
        vec![Step::Save]
    }

    pub(crate) fn load(&mut self, outcome: Outcome) {
        if matches!(self.record, Record::Read(_) | Record::Unparsed(_)) {
            return;
        }
        self.record = match storage_reply(outcome) {
            Ok(v) => match B64.decode(v["base64"].as_str().unwrap_or_default()) {
                Ok(bytes) => match crate::sync::Manifest::read(&bytes) {
                    crate::sync::Read::Read(m) => Record::Read(m),
                    crate::sync::Read::Bad(bytes) => Record::Unparsed(bytes),
                },
                Err(e) => Record::Unreadable(e.to_string()),
            },
            Err(why) if missing(&why) => Record::Read(Default::default()),
            Err(why) => Record::Unreadable(why),
        };
        if let (Record::Read(m), Sync::Idle { last_ms: last @ None }) = (&self.record, &mut self.companion.sync) {
            *last = m.last_sync_ms;
        }
    }
}

/// `PUT /api/time`'s path: the phone's clock, and its zone when the module
/// told it and the device can keep it, whole quarter hours from UTC-12 to
/// UTC+14; the device refuses any other.
fn clock_path(now_ms: f64, offset_min: Option<i64>) -> String {
    let path = format!("/api/time?unix_ms={}", now_ms as u64);
    match offset_min.filter(|m| m % 15 == 0 && (-720..=840).contains(m)) {
        Some(m) => format!("{path}&offset_min={m}"),
        None => path,
    }
}

/// What the log says as `step` begins: the device's and the cloud's
/// requests, not each file the phone writes.
fn logged(step: &Step) -> Option<String> {
    Some(match step {
        Step::OpenChannel => "open a channel".into(),
        Step::Clock => "set the clock".into(),
        Step::Unbond => "unbond".into(),
        Step::Forget => "forget the bike computer".into(),
        Step::Ack(r) => format!("ack {r}"),
        Step::ListRides => "list rides".into(),
        Step::Ride(RideWork::Pull { ride, .. }) => format!("pull ride {}", ride.id),
        Step::CloudWorkout => "ask the cloud for the workout".into(),
        Step::PushWorkout { etag, .. } => format!("push workout {etag}"),
        Step::Release => "close the channel".into(),
        Step::Upload(u) => format!("upload {}", u.id()),
        Step::Put(u) => format!("upload {} now", u.id()),
        Step::StravaRefresh => "refresh the Strava token".into(),
        Step::StravaUpload { name, .. } => format!("upload {name} to Strava"),
        Step::StravaPoll { upload, .. } => format!("ask Strava about upload {upload}"),
        _ => return None,
    })
}

fn finish_with(job: &mut Job, then: Vec<Step>, stop: Stop) -> Result<(), Stop> {
    job.then(then);
    Err(stop)
}
