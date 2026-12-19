//! Strava: one account on the phone, and each ride the phone keeps uploaded
//! to it once. The app's id and secret are built into the rider's own APK
//! (`STRAVA_CLIENT_ID`, `STRAVA_CLIENT_SECRET`); a build without them, and
//! every build that is not Android, has no Strava. The tokens are a secret beside the cloud's; what went up is
//! the sync manifest's `strava` book, keyed by the FIT file's SHA-256, which
//! is also the upload's `external_id`, so Strava itself refuses a second
//! copy. A pass ends with Strava's work: a token refresh when one is due,
//! a poll of each upload still processing, then the rides not up yet, a few
//! at a time and within Strava's request budget.

use crate::sync::{Backoff, Fault};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub const API: &str = "https://www.strava.com";
/// Strava admits it for the app's callback domain, `localhost`.
pub const CALLBACK: &str = "vana://localhost";
/// The secret that holds the tokens.
pub const SECRET: &str = "vana.strava";
const SCOPE: &str = "read,read_all,activity:write";
/// Rides a single run of Strava's work uploads; the rest come with the next.
pub const UPLOADS_PER_RUN: usize = 3;
/// Polls of one upload while the app is on screen; past them, one a pass.
pub const POLLS: u32 = 10;
/// A token this close to its end is refreshed first. Tokens last six hours.
const REFRESH_MARGIN_S: i64 = 600;
/// Strava's limits are 200 requests a quarter hour and 2000 a day (UTC);
/// these leave room for the rider's other apps.
const QUARTER_MS: f64 = 900_000.0;
const DAY_MS: f64 = 86_400_000.0;
const QUARTER_BUDGET: u32 = 180;
const DAY_BUDGET: u32 = 1800;
/// Reads (GETs) have their own limits inside those, 100 a quarter hour and
/// 1000 a day.
const READ_QUARTER_BUDGET: u32 = 90;
const READ_DAY_BUDGET: u32 = 900;
/// A request Strava did not answer, or answered with its own fault, is not
/// asked again before this, doubling with each failure up to the cap.
const RETRY_FIRST_MS: f64 = 30_000.0;
const RETRY_CAP_MS: f64 = 900_000.0;

/// The app's credentials, as this build was given them.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub id: String,
    pub secret: String,
}

impl App {
    /// Only an Android build carries the credentials: the web app and the dev
    /// server serve their code to anyone who asks for it.
    pub fn built() -> Option<App> {
        #[cfg(target_os = "android")]
        let built = (option_env!("STRAVA_CLIENT_ID"), option_env!("STRAVA_CLIENT_SECRET"));
        #[cfg(not(target_os = "android"))]
        let built: (Option<&str>, Option<&str>) = (None, None);
        match built {
            (Some(id), Some(secret)) if !id.trim().is_empty() && !secret.trim().is_empty() => {
                Some(App { id: id.trim().into(), secret: secret.trim().into() })
            }
            _ => None,
        }
    }

    pub fn authorize_url(&self, state: &str) -> String {
        format!(
            "{API}/oauth/mobile/authorize?client_id={}&redirect_uri={}&response_type=code&approval_prompt=auto&scope={SCOPE}&state={state}",
            encode(&self.id),
            encode(CALLBACK)
        )
    }

    pub fn exchange(&self, code: &str) -> String {
        form(&[("client_id", &self.id), ("client_secret", &self.secret), ("code", code), ("grant_type", "authorization_code")])
    }

    pub fn refresh(&self, refresh_token: &str) -> String {
        form(&[("client_id", &self.id), ("client_secret", &self.secret), ("refresh_token", refresh_token), ("grant_type", "refresh_token")])
    }
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect::<Vec<_>>().join("&")
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b'+', _) => {
                out.push(b' ');
                i += 1;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn param(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1.split('#').next().unwrap_or_default();
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (decode(k) == key).then(|| decode(v))
    })
}

/// A `state` no one else can guess, from the host's random bytes.
pub fn fresh_state(random: &[u8; 16]) -> String {
    hex(random)
}

/// The wait after a request that got no answer, or a 5xx, once `previous` was waited out.
pub fn retry(previous: Option<&Backoff>, why: String, now_ms: f64) -> Backoff {
    let attempts = previous.map_or(1, |b| b.attempts + 1);
    let wait = (RETRY_FIRST_MS * 2f64.powi(attempts.min(16) as i32 - 1)).min(RETRY_CAP_MS);
    Backoff { fault: Fault::Cloud, why, attempts, next_ms: now_ms + wait }
}

/// The code Strava's callback carries, once its `state` is this sign-in's
/// and the rider allowed uploads and private reads.
pub fn callback(url: &str, state: &str) -> Result<String, String> {
    if param(url, "state").as_deref() != Some(state) {
        return Err("That Strava answer was for another sign-in. Connect again.".into());
    }
    if let Some(error) = param(url, "error") {
        return Err(match error.as_str() {
            "access_denied" => "Strava was not connected: the access was denied.".into(),
            e => format!("Strava refused the connection ({e})."),
        });
    }
    let scope = param(url, "scope").unwrap_or_default();
    let granted: HashSet<&str> = scope.split([',', ' ']).collect();
    if !granted.contains("activity:write") || !granted.contains("read_all") {
        return Err("VANA needs to upload activities and read private ones. Connect again and allow both.".into());
    }
    param(url, "code").filter(|c| !c.is_empty()).ok_or_else(|| "Strava sent no code. Connect again.".into())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
    /// Unix seconds.
    pub expires_at: i64,
    pub athlete: u64,
    pub name: String,
}

#[derive(Deserialize)]
struct Grant {
    access_token: String,
    refresh_token: String,
    expires_at: i64,
    #[serde(default)]
    athlete: Option<Athlete>,
}

#[derive(Deserialize)]
struct Athlete {
    id: u64,
    #[serde(default)]
    firstname: Option<String>,
    #[serde(default)]
    lastname: Option<String>,
}

impl Tokens {
    pub fn read(word: Option<&str>) -> Option<Tokens> {
        serde_json::from_str(word?).ok()
    }

    pub fn word(&self) -> String {
        serde_json::to_string(self).expect("tokens serialize")
    }

    /// `POST /oauth/token`'s answer. A refresh names no athlete, and may
    /// name a new refresh token: the newest is kept.
    pub fn grant(body: &[u8], previous: Option<&Tokens>) -> Result<Tokens, String> {
        let g: Grant = serde_json::from_slice(body).map_err(|e| format!("Strava's token did not read ({e})."))?;
        let (athlete, name) = match (g.athlete, previous) {
            (Some(a), _) => {
                let name = [a.firstname, a.lastname].into_iter().flatten().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                (a.id, name.collect::<Vec<_>>().join(" "))
            }
            (None, Some(p)) => (p.athlete, p.name.clone()),
            (None, None) => return Err("Strava's token names no athlete.".into()),
        };
        Ok(Tokens { access: g.access_token, refresh: g.refresh_token, expires_at: g.expires_at, athlete, name })
    }

    pub fn due(&self, now_ms: f64) -> bool {
        self.expires_at - (now_ms / 1000.0) as i64 <= REFRESH_MARGIN_S
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn external_id(sha: &str) -> String {
    format!("{sha}.fit")
}

/// `POST /api/v3/uploads`'s body and its Content-Type: the FIT file as it
/// was synced. The boundary is drawn from the file's hash, which the file
/// cannot hold.
pub fn multipart(fit: &[u8], sha: &str) -> (String, Vec<u8>) {
    let boundary = format!("vana-{}", &sha[..32.min(sha.len())]);
    let field = |name: &str, value: &str| format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n");
    let mut body = [field("data_type", "fit"), field("external_id", &external_id(sha))].concat().into_bytes();
    body.extend(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n", external_id(sha))
            .as_bytes(),
    );
    body.extend(fit);
    body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// What an upload's or its poll's answer says.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// On Strava, as this activity when Strava named it.
    Done(Option<u64>),
    /// Strava is still reading it: poll this upload.
    Processing(u64),
    /// Strava will never take this file.
    Refused(String),
    /// The token: refresh it once, then the account is gone.
    Unauthorized,
    /// The rider took the upload permission away.
    Forbidden,
    /// Over Strava's request budget: wait for the next window.
    Limited,
    /// Strava refused it for now (a 4xx): it waits out a backoff.
    Later(String),
    /// No answer, or Strava's own fault: asked again after a growing wait.
    Retry(String),
}

#[derive(Deserialize)]
struct Upload {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    activity_id: Option<u64>,
}

pub fn reply(status: u16, body: &[u8]) -> Reply {
    let message = || {
        serde_json::from_slice::<Json>(body).ok().and_then(|v| v["message"].as_str().map(str::to_string)).unwrap_or_else(|| status.to_string())
    };
    match status {
        200..=299 => match serde_json::from_slice::<Upload>(body) {
            Ok(Upload { activity_id: Some(id), .. }) => Reply::Done(Some(id)),
            Ok(Upload { error: Some(e), .. }) if !e.trim().is_empty() => match duplicate_of(&e) {
                Some(activity) => Reply::Done(activity),
                None => Reply::Refused(e),
            },
            Ok(Upload { id: Some(id), .. }) => Reply::Processing(id),
            _ => Reply::Retry("Strava's answer did not read".into()),
        },
        401 => Reply::Unauthorized,
        403 => Reply::Forbidden,
        429 => Reply::Limited,
        400..=499 => Reply::Later(message()),
        _ => Reply::Retry(message()),
    }
}

/// An upload error that says Strava has the file already, and the activity
/// it names: `… duplicate of <a href='/activities/123'>…</a>`.
pub fn duplicate_of(error: &str) -> Option<Option<u64>> {
    let at = error.find("duplicate of")?;
    let rest = &error[at..];
    let digits = |from: &str| -> Option<u64> {
        let tail = &rest[rest.find(from)? + from.len()..];
        tail.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
    };
    Some(digits("/activities/").or_else(|| digits("activity ")))
}

/// Where one file's upload stands.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Entry {
    /// Its poll waits out `wait` after one got no answer.
    Uploading {
        upload: u64,
        polls: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait: Option<Backoff>,
    },
    Done { activity: Option<u64> },
    Waiting(Backoff),
    Refused { why: String },
}

/// The requests spent in the current quarter hour and day.
#[derive(Serialize, Deserialize, Default, Debug, Clone, PartialEq)]
pub struct Spent {
    quarter: u64,
    in_quarter: u32,
    day: u64,
    in_day: u32,
    /// The reads among them, in the same windows.
    #[serde(default)]
    reads_in_quarter: u32,
    #[serde(default)]
    reads_in_day: u32,
}

/// The next request Strava's work makes.
#[derive(Debug, Clone, PartialEq)]
pub enum Work {
    Poll { sha: String, upload: u64 },
    /// Read the ride's file, then upload it unless Strava has it.
    Read(String),
}

#[derive(Serialize, Deserialize, Default, Debug, Clone, PartialEq)]
pub struct Book {
    /// The athlete the entries are for.
    #[serde(default)]
    pub athlete: Option<u64>,
    /// By the FIT file's SHA-256.
    #[serde(default)]
    pub rides: BTreeMap<String, Entry>,
    /// Each kept ride's SHA-256, by its kept name, once read.
    #[serde(default)]
    pub names: BTreeMap<String, String>,
    /// Kept rides whose file this phone no longer has: never read again.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub gone: BTreeSet<String>,
    #[serde(default)]
    pub spent: Spent,
    /// After a 429, nothing goes to Strava before this phone time.
    #[serde(default)]
    pub limited_until_ms: f64,
}

impl Book {
    /// Another athlete's account holds none of the last one's rides.
    pub fn for_athlete(&mut self, athlete: u64) {
        if self.athlete != Some(athlete) {
            self.rides.clear();
            self.athlete = Some(athlete);
        }
    }

    fn entry(&self, name: &str) -> Option<&Entry> {
        self.rides.get(self.names.get(name)?)
    }

    pub fn on_strava(&self, name: &str) -> bool {
        matches!(self.entry(name), Some(Entry::Done { .. }))
    }

    /// A kept ride that still has to go up at `now_ms`.
    fn pending(&self, name: &str, now_ms: f64) -> bool {
        if self.gone.contains(name) {
            return false;
        }
        match self.entry(name) {
            None => true,
            Some(Entry::Waiting(b)) => b.due(now_ms),
            Some(_) => false,
        }
    }

    /// What to ask next, of the rides kept under `kept` (newest first),
    /// leaving out what this run `tried`: polls first, then the rides.
    pub fn next(&self, kept: &[&str], tried: &HashSet<String>, now_ms: f64) -> Option<Work> {
        // A poll is a read: with the read budget spent, uploads still go.
        let reads = self.can_read(now_ms);
        let poll = self.rides.iter().filter(|_| reads).find_map(|(sha, e)| match e {
            Entry::Uploading { upload, wait, .. } if waited(wait, now_ms) && !tried.contains(&poll_key(sha)) => {
                Some(Work::Poll { sha: sha.clone(), upload: *upload })
            }
            _ => None,
        });
        if poll.is_some() {
            return poll;
        }
        if tried.iter().filter(|k| k.starts_with(READ)).count() >= UPLOADS_PER_RUN {
            return None;
        }
        kept.iter().find(|name| !tried.contains(&read_key(name)) && self.pending(name, now_ms)).map(|name| Work::Read(name.to_string()))
    }

    /// The app on screen has polls or uploads to move on now, not only
    /// rides waiting out a backoff.
    pub fn busy(&self, kept: &[&str], now_ms: f64) -> bool {
        let polling = self.can_read(now_ms)
            && self.rides.values().any(|e| matches!(e, Entry::Uploading { polls, wait, .. } if *polls < POLLS && waited(wait, now_ms)));
        (polling || kept.iter().any(|name| self.pending(name, now_ms))) && self.can_spend(now_ms)
    }

    /// The ride kept under `name` reads as `sha`. Whether it is to be uploaded.
    pub fn read(&mut self, name: &str, sha: &str, now_ms: f64) -> bool {
        self.names.insert(name.into(), sha.into());
        self.pending(name, now_ms)
    }

    /// The ride kept under `name` has no file on this phone.
    pub fn gone(&mut self, name: &str) {
        self.gone.insert(name.into());
    }

    pub fn land(&mut self, sha: &str, reply: &Reply, now_ms: f64) {
        let previous = self.rides.get(sha);
        let entry = match reply {
            Reply::Done(activity) => Entry::Done { activity: *activity },
            Reply::Processing(upload) => {
                let polls = match previous {
                    Some(Entry::Uploading { upload: u, polls, .. }) if u == upload => polls + 1,
                    _ => 0,
                };
                Entry::Uploading { upload: *upload, polls, wait: None }
            }
            Reply::Retry(why) => match previous {
                Some(Entry::Uploading { upload, polls, wait }) => {
                    Entry::Uploading { upload: *upload, polls: *polls, wait: Some(retry(wait.as_ref(), why.clone(), now_ms)) }
                }
                Some(Entry::Waiting(b)) => Entry::Waiting(retry(Some(b), why.clone(), now_ms)),
                _ => Entry::Waiting(retry(None, why.clone(), now_ms)),
            },
            Reply::Refused(why) => Entry::Refused { why: why.clone() },
            Reply::Later(why) => {
                let previous = match previous {
                    Some(Entry::Waiting(b)) => Some(b),
                    _ => None,
                };
                Entry::Waiting(Backoff::after(previous, Fault::Cloud, why.clone(), now_ms))
            }
            Reply::Unauthorized | Reply::Forbidden | Reply::Limited => return,
        };
        self.rides.insert(sha.into(), entry);
    }

    /// A 429: nothing more until the next quarter hour.
    pub fn limited(&mut self, now_ms: f64) {
        self.limited_until_ms = ((now_ms / QUARTER_MS).floor() + 1.0) * QUARTER_MS;
    }

    pub fn can_spend(&self, now_ms: f64) -> bool {
        let (quarter, day) = windows(now_ms);
        let in_quarter = if self.spent.quarter == quarter { self.spent.in_quarter } else { 0 };
        let in_day = if self.spent.day == day { self.spent.in_day } else { 0 };
        self.limited_until_ms <= now_ms && in_quarter < QUARTER_BUDGET && in_day < DAY_BUDGET
    }

    /// Whether a read may go out at `now_ms`, within both budgets.
    pub fn can_read(&self, now_ms: f64) -> bool {
        self.reads_left(now_ms) > 0
    }

    /// The reads that may still go out at `now_ms`, within both budgets.
    pub fn reads_left(&self, now_ms: f64) -> u32 {
        if !self.can_spend(now_ms) {
            return 0;
        }
        let (quarter, day) = windows(now_ms);
        let s = &self.spent;
        let (q, d) = (s.quarter == quarter, s.day == day);
        let left = |same: bool, budget: u32, spent: u32| budget.saturating_sub(if same { spent } else { 0 });
        [
            left(q, READ_QUARTER_BUDGET, s.reads_in_quarter),
            left(d, READ_DAY_BUDGET, s.reads_in_day),
            left(q, QUARTER_BUDGET, s.in_quarter),
            left(d, DAY_BUDGET, s.in_day),
        ]
        .into_iter()
        .min()
        .unwrap_or(0)
    }

    /// One request to Strava's API goes out.
    pub fn spend(&mut self, now_ms: f64) {
        self.count(now_ms, false);
    }

    /// One read (a GET) goes out.
    pub fn spend_read(&mut self, now_ms: f64) {
        self.count(now_ms, true);
    }

    fn count(&mut self, now_ms: f64, read: bool) {
        let (quarter, day) = windows(now_ms);
        let s = &mut self.spent;
        let (same_quarter, same_day) = (s.quarter == quarter, s.day == day);
        s.in_quarter = if same_quarter { s.in_quarter + 1 } else { 1 };
        s.in_day = if same_day { s.in_day + 1 } else { 1 };
        let read = u32::from(read);
        s.reads_in_quarter = if same_quarter { s.reads_in_quarter + read } else { read };
        s.reads_in_day = if same_day { s.reads_in_day + read } else { read };
        (s.quarter, s.day) = (quarter, day);
    }

    /// The Strava section's line for the rides kept under `kept`.
    pub fn status(&self, kept: &[&str], now_ms: f64) -> String {
        let on = kept.iter().filter(|n| self.on_strava(n)).count();
        let uploading = kept.iter().filter(|n| matches!(self.entry(n), Some(Entry::Uploading { .. }))).count();
        let to_go = kept.iter().filter(|n| self.pending(n, now_ms) || matches!(self.entry(n), Some(Entry::Waiting(_)))).count();
        let refused = kept.iter().filter(|n| matches!(self.entry(n), Some(Entry::Refused { .. }))).count();
        let rides = |n: usize| if n == 1 { "1 ride".to_string() } else { format!("{n} rides") };
        let mut parts = vec![format!("{} on Strava", rides(on))];
        if uploading > 0 {
            parts.push(format!("{uploading} uploading"));
        }
        if to_go > 0 {
            parts.push(format!("{to_go} to upload"));
        }
        if refused > 0 {
            parts.push(format!("{refused} refused"));
        }
        if to_go > 0 && !self.can_spend(now_ms) {
            parts.push("waiting for Strava's limit".into());
        }
        parts.join(", ")
    }
}

const READ: &str = "strava:read:";

pub fn read_key(name: &str) -> String {
    format!("{READ}{name}")
}

pub fn poll_key(sha: &str) -> String {
    format!("strava:poll:{sha}")
}

pub const REFRESH_KEY: &str = "strava:refresh";

fn waited(wait: &Option<Backoff>, now_ms: f64) -> bool {
    wait.as_ref().is_none_or(|b| b.due(now_ms))
}

fn windows(now_ms: f64) -> (u64, u64) {
    ((now_ms / QUARTER_MS) as u64, (now_ms / DAY_MS) as u64)
}

/// The phone's side of the account: the app this build has, the tokens,
/// the sign-in in flight and the last thing that went wrong with it.
#[derive(Debug)]
pub struct Link {
    pub app: Option<App>,
    pub tokens: Option<Tokens>,
    pub signing_in: Option<SignIn>,
    pub problem: Option<String>,
    /// A token refresh that got no answer: the next waits this out.
    pub refresh_wait: Option<Backoff>,
}

impl Default for Link {
    fn default() -> Link {
        Link { app: App::built(), tokens: None, signing_in: None, problem: None, refresh_wait: None }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SignIn {
    /// In the browser, under this state.
    Browser(String),
    /// Trading the code for tokens.
    Token,
    /// Telling Strava to forget VANA.
    Deauthorize,
}

impl Link {
    /// Strava ended the connection: the tokens go, and the section says why.
    pub fn ended(&mut self, why: &str) {
        self.tokens = None;
        self.refresh_wait = None;
        self.problem = Some(why.into());
    }

    /// The token is due and its last refresh got no answer: nothing goes to
    /// Strava until that wait ends.
    pub fn refresh_held(&self, now_ms: f64) -> bool {
        self.tokens.as_ref().is_some_and(|t| t.due(now_ms)) && !waited(&self.refresh_wait, now_ms)
    }
}
