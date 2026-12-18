//! Strava's steps in a job: the pass, a launch's and the screen's own run
//! end with them. Each step is one request; `StravaNext` picks the next
//! until nothing is due, this run's share is spent or Strava asks to wait.

use crate::pass::{missing, storage, storage_reply, Step};
use crate::strava::{self, poll_key, read_key, Reply, Tokens, Work, API, REFRESH_KEY};
use crate::sync::ride_file;
use crate::{Record, Vana};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use exact_runner::{Answer, Outcome, Request};
use serde_json::json;

const UPLOAD_TIMEOUT_MS: u32 = 60_000;
const TIMEOUT_MS: u32 = 15_000;
pub(crate) const ENDED: &str = "Strava ended the connection. Connect again.";

pub(crate) fn post_form(url: &str, body: String) -> Answer {
    let mut post = Request::get(url).timeout(TIMEOUT_MS);
    post.method = "POST".into();
    post.headers.push(("Content-Type".into(), "application/x-www-form-urlencoded".into()));
    post.body = body.into_bytes();
    Answer::Later(post)
}

/// The key a Strava step keeps in this run's `tried`, and in flight.
fn key(step: &Step) -> Option<String> {
    match step {
        Step::StravaRead(name) | Step::StravaUpload { name, .. } => Some(read_key(name)),
        Step::StravaPoll { sha, .. } => Some(poll_key(sha)),
        _ => None,
    }
}

impl Vana {
    /// Queue the next of Strava's requests in `key`'s job, if one is due.
    pub(crate) fn strava_next(&mut self, key: &str) {
        let now_ms = self.now_ms;
        let (Some(_), Some(tokens)) = (&self.strava.app, &self.strava.tokens) else { return };
        let (athlete, due, held) = (tokens.athlete, tokens.due(now_ms), self.strava.refresh_held(now_ms));
        let (Some(job), Record::Read(m)) = (self.jobs.get_mut(key), &mut self.record) else { return };
        if job.strava_stop {
            return;
        }
        m.strava.for_athlete(athlete);
        if due {
            // Refreshed once this run and still due: the clock is off, or Strava is.
            if !held && job.tried.insert(REFRESH_KEY.into()) {
                job.then([Step::StravaRefresh, Step::StravaNext]);
            }
            return;
        }
        if !m.strava.can_spend(now_ms) {
            return;
        }
        let tried: std::collections::HashSet<String> = job.tried.union(&self.strava_in_flight).cloned().collect();
        let step = match m.strava.next(&m.kept_names(), &tried, now_ms) {
            Some(Work::Poll { .. }) if !m.strava.can_read(now_ms) => return,
            Some(Work::Poll { sha, upload }) => Step::StravaPoll { sha, upload },
            Some(Work::Read(name)) => Step::StravaRead(name),
            None => return,
        };
        let k = self::key(&step).expect("a Strava request has a key");
        job.tried.insert(k.clone());
        self.strava_in_flight.insert(k);
        job.then([step, Step::StravaNext]);
    }

    pub(crate) fn strava_start(&mut self, step: &Step) -> Option<Answer> {
        let now_ms = self.now_ms;
        let (app, tokens) = (self.strava.app.as_ref()?, self.strava.tokens.as_ref()?);
        let api = |method: &str, path: String| {
            let mut r = Request::get(&format!("{API}{path}"));
            r.method = method.into();
            r.headers.push(("Authorization".into(), format!("Bearer {}", tokens.access)));
            r
        };
        let answer = match step {
            Step::StravaRefresh => return Some(post_form(&format!("{API}/oauth/token"), app.refresh(&tokens.refresh))),
            Step::StravaRead(name) => return Some(storage("fs.readFile", json!({ "path": ride_file(name) }))),
            Step::StravaUpload { sha, fit, .. } => {
                let (content_type, body) = strava::multipart(fit, sha);
                let mut post = api("POST", "/api/v3/uploads".into()).timeout(UPLOAD_TIMEOUT_MS);
                post.headers.push(("Content-Type".into(), content_type));
                post.body = body;
                post
            }
            Step::StravaPoll { upload, .. } => api("GET", format!("/api/v3/uploads/{upload}")).timeout(TIMEOUT_MS),
            _ => return None,
        };
        if let Record::Read(m) = &mut self.record {
            match step {
                Step::StravaPoll { .. } => m.strava.spend_read(now_ms),
                _ => m.strava.spend(now_ms),
            }
        }
        Some(Answer::Later(answer))
    }

    /// What a Strava step's outcome changes, and the steps it adds.
    pub(crate) fn strava_finish(&mut self, key: &str, step: Step, outcome: Outcome) -> Vec<Step> {
        let now_ms = self.now_ms;
        let in_flight = self::key(&step);
        let mut then = Vec::new();
        match step {
            Step::StravaRefresh => match outcome {
                Outcome::Response(r) if r.status == 200 => match Tokens::grant(&r.body, self.strava.tokens.as_ref()) {
                    Ok(tokens) => {
                        self.strava.tokens = Some(tokens);
                        self.strava.refresh_wait = None;
                    }
                    Err(why) => self.strava_unrefreshed(key, why),
                },
                Outcome::Response(r) if matches!(r.status, 400 | 401 | 403) => self.strava_end(ENDED),
                Outcome::Response(r) => self.strava_unrefreshed(key, format!("the Strava token was not refreshed ({})", r.status)),
                Outcome::Failed { message, .. } => self.strava_unrefreshed(key, format!("the Strava token was not refreshed ({message})")),
                _ => self.strava_unrefreshed(key, "the Strava token was not refreshed".into()),
            },
            Step::StravaRead(name) => {
                let fit = storage_reply(outcome).and_then(|v| B64.decode(v["base64"].as_str().unwrap_or_default()).map_err(|e| e.to_string()));
                match (fit, &mut self.record) {
                    (Ok(fit), Record::Read(m)) => {
                        let sha = strava::sha256(&fit);
                        if m.strava.read(&name, &sha, now_ms) {
                            then.push(Step::StravaUpload { name, sha, fit });
                            return then;
                        }
                        then.push(Step::Save);
                    }
                    (Err(why), Record::Read(m)) if missing(&why) => {
                        m.strava.gone(&name);
                        self.log.note(now_ms, format!("{name} has no file on this phone: not for Strava"));
                        then.push(Step::Save);
                    }
                    (Err(why), _) if missing(&why) => {}
                    (Err(why), _) => self.log.note(now_ms, format!("{name} was not read for Strava: {why}")),
                    _ => {}
                }
            }
            Step::StravaUpload { sha, .. } | Step::StravaPoll { sha, .. } => {
                let reply = match outcome {
                    Outcome::Response(r) => strava::reply(r.status, &r.body),
                    Outcome::Failed { message, .. } => Reply::Retry(message),
                    _ => Reply::Retry("no answer".into()),
                };
                let job = self.jobs.get_mut(key).expect("a job runs");
                match reply {
                    // A token Strava no longer takes before it ends: refreshed once, then asked again.
                    Reply::Unauthorized if !job.tried.contains(REFRESH_KEY) => {
                        if let Some(t) = &mut self.strava.tokens {
                            t.expires_at = 0;
                        }
                        if let Some(k) = &in_flight {
                            job.tried.remove(k);
                        }
                    }
                    Reply::Unauthorized => self.strava_end(ENDED),
                    Reply::Forbidden => self.strava_end("Strava no longer lets VANA upload. Connect again and allow it."),
                    Reply::Limited => {
                        if let Record::Read(m) = &mut self.record {
                            m.strava.limited(now_ms);
                        }
                        self.strava_stop(key, "Strava's request limit: the rest waits".into());
                        then.push(Step::Save);
                    }
                    Reply::Retry(why) => {
                        self.strava_stop(key, format!("Strava did not answer: {why}"));
                        if let Record::Read(m) = &mut self.record {
                            m.strava.land(&sha, &Reply::Retry(why), now_ms);
                        }
                        then.push(Step::Save);
                    }
                    reply => {
                        if let Record::Read(m) = &mut self.record {
                            m.strava.land(&sha, &reply, now_ms);
                        }
                        then.push(Step::Save);
                    }
                }
            }
            _ => {}
        }
        if let Some(k) = in_flight {
            self.strava_in_flight.remove(&k);
        }
        then
    }

    /// Nothing more goes to Strava in this run.
    fn strava_stop(&mut self, key: &str, why: String) {
        self.log.note(self.now_ms, why);
        if let Some(job) = self.jobs.get_mut(key) {
            job.strava_stop = true;
        }
    }

    /// A refresh that got no answer: the next waits out a growing backoff.
    fn strava_unrefreshed(&mut self, key: &str, why: String) {
        self.strava.refresh_wait = Some(strava::retry(self.strava.refresh_wait.as_ref(), why.clone(), self.now_ms));
        self.strava_stop(key, why);
    }

    pub(crate) fn strava_end(&mut self, why: &str) {
        self.log.note(self.now_ms, format!("strava: {why}"));
        self.strava.ended(why);
    }

    /// A job the runner let go of while it waited on Strava.
    pub(crate) fn let_go_strava(&mut self, step: Option<&Step>) {
        if let Some(k) = step.and_then(key) {
            self.strava_in_flight.remove(&k);
        }
    }
}
