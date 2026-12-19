//! What the phone keeps of the bike computer, and what is left to move. A
//! sync pass runs Rides while the device's sync revision differs from the
//! one the phone last acknowledged (`acked`), and only then asks the cloud
//! for the Workout, so a wake's time goes to the device; each
//! step reads this manifest, does one request, and writes the manifest
//! back, so a pass the channel or the app cut short starts again where the
//! files on the phone say it stopped. The ack says the phone did all it can
//! for that revision now, not that everything is on the phone: a ride
//! stays protected on the device until its own receipt, so a ride waiting
//! out a backoff is pulled on the phone's schedule, not on the device's
//! reminders. A ride too long for a wake goes last, after the ack, and
//! comes once the app is on screen. The manifest lives in
//! `app:/data/sync.json`; the files beside it.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MANIFEST: &str = "app:/data/sync.json";
pub const MANIFEST_BAD: &str = "app:/data/sync.json.bad";
pub const CLOUD: &str = "https://sync.cycling.computer";
pub const WAITS_PER_REQUEST: u32 = 30;
pub const PASSES_PER_REFUSAL: u32 = 3;
/// How long a ride waits after its first, second, third and later faults.
pub const BACKOFF_MS: [f64; 4] = [30_000.0, 120_000.0, 600_000.0, 3_600_000.0];

#[derive(Serialize, Deserialize, Default, Debug, Clone, PartialEq)]
pub struct Manifest {
    #[serde(default)]
    pub rides: BTreeMap<String, RideEntry>,
    /// The cloud workout last put on the device.
    #[serde(default)]
    pub workout: Option<Pushed>,
    #[serde(default)]
    pub workout_refused: Option<Refused>,
    #[serde(default)]
    pub last_sync_ms: Option<f64>,
    /// The device's sync revision the last pass that ran its whole plan
    /// acknowledged.
    #[serde(default)]
    pub acked: Option<u32>,
    /// The cloud account's generation: each new account counts one more,
    /// and a background fetch counts only for the one it started under.
    #[serde(default)]
    pub account: u32,
    /// The generation whose token the cloud refused (401): nothing goes up
    /// under it, and the Device line says so, until another token comes.
    #[serde(default)]
    pub refused_token: Option<u32>,
    /// Files the cloud refused (4xx), by path: each is sent again once its wait ends.
    #[serde(default)]
    pub refused_uploads: BTreeMap<String, Backoff>,
    /// What went up to Strava.
    #[serde(default)]
    pub strava: Box<crate::strava::Book>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RideEntry {
    Kept {
        id: String,
        confirm: Option<Receipt>,
        uploaded: bool,
        /// The device did not confirm the receipt: asked again from then.
        #[serde(default)]
        retry: Option<Backoff>,
    },
    /// Something on the way failed, not the ride: it is downloaded again
    /// once its backoff ends, however often that takes. A skip an earlier
    /// build kept reads as one of these.
    #[serde(alias = "skipped")]
    Waiting(Backoff),
    /// The device refuses it for good (422: `no_clock`, `empty`, `bad_clock`).
    Refused { why: String },
}

/// What failed a ride, for the Device line.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Fault {
    /// The phone could not write the file.
    Storage,
    /// The file arrived short.
    Download,
    /// The device answered with something other than the file.
    #[default]
    Device,
    /// The device did not confirm the receipt.
    Receipt,
    /// The wake's time ran out while the file came: it comes best with the app on screen.
    Cut,
    /// The cloud refused the upload; `why` is its status.
    Cloud,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Backoff {
    #[serde(default)]
    pub fault: Fault,
    pub why: String,
    pub attempts: u32,
    /// Phone time the next attempt may start; 0 is now.
    #[serde(default)]
    pub next_ms: f64,
}

impl Backoff {
    pub fn after(previous: Option<&Backoff>, fault: Fault, why: String, now_ms: f64) -> Backoff {
        let attempts = previous.map_or(1, |b| b.attempts + 1);
        let wait = BACKOFF_MS[(attempts as usize - 1).min(BACKOFF_MS.len() - 1)];
        Backoff { fault, why, attempts, next_ms: now_ms + wait }
    }

    /// A wake ended under the ride's download. Once could be a wake that
    /// came late: the next pass asks again. From the second time in a row
    /// it waits out a backoff, and comes when the app is on screen.
    pub fn cut(previous: Option<&Backoff>, why: String, now_ms: f64) -> Backoff {
        let attempts = previous.filter(|b| b.fault == Fault::Cut).map_or(1, |b| b.attempts + 1);
        let wait = match attempts {
            1 => 0.0,
            n => BACKOFF_MS[(n as usize - 2).min(BACKOFF_MS.len() - 1)],
        };
        Backoff { fault: Fault::Cut, why, attempts, next_ms: now_ms + wait }
    }

    /// Its wait has ended, or ends further off than any wait: the clock moved back.
    pub fn due(&self, now_ms: f64) -> bool {
        self.next_ms <= now_ms || self.next_ms - now_ms > BACKOFF_MS[BACKOFF_MS.len() - 1]
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Skip {
    pub why: String,
    pub attempts: u32,
}

impl Skip {
    pub fn again(previous: Option<&Skip>, why: String) -> Skip {
        Skip { why, attempts: previous.map_or(1, |s| s.attempts + 1) }
    }

    pub fn exhausted(&self) -> bool {
        self.attempts >= PASSES_PER_REFUSAL
    }
}

/// `X-Receipt` of the export the phone kept, and that file's CRC trailer.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Receipt {
    pub receipt: u32,
    pub crc: u16,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Pushed {
    pub etag: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Refused {
    pub etag: String,
    pub skip: Skip,
}

/// One file on its way to the cloud. Its `id` names the background fetch,
/// so the fetch's end finds the file again, and the account generation it
/// started under, which outlives a relaunch.
#[derive(Debug, Clone, PartialEq)]
pub enum Upload {
    Ride { name: String, account: u32 },
    /// The phone's log, under the pairing's id.
    Log(String),
}

impl Upload {
    pub fn id(&self) -> String {
        match self {
            Upload::Ride { name, account } => format!("ride:{account}:{name}"),
            Upload::Log(name) => format!("log:{name}"),
        }
    }

    /// An id without a generation is an earlier build's, started under the first account.
    pub fn parse(id: &str) -> Option<Upload> {
        let (kind, rest) = id.split_once(':')?;
        let (account, name) = match rest.split_once(':') {
            Some((account, name)) => (account.parse().ok()?, name.to_string()),
            None => (0, rest.to_string()),
        };
        match kind {
            "ride" => Some(Upload::Ride { name, account }),
            "log" => Some(Upload::Log(rest.into())),
            _ => None,
        }
    }

    pub fn file(&self) -> String {
        match self {
            Upload::Ride { name, .. } => ride_file(name),
            Upload::Log(_) => crate::diag::FILE.into(),
        }
    }

    pub fn url(&self) -> String {
        match self {
            Upload::Ride { name, .. } => format!("{CLOUD}/v1/rides/{name}.fit"),
            Upload::Log(name) => format!("{CLOUD}/v1/logs/{name}.jsonl"),
        }
    }
}

pub fn ride_file(name: &str) -> String {
    format!("app:/data/ride-{name}.fit")
}

/// A ride as `GET /api/activities` lists it.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct Listed {
    pub id: String,
    pub ride: u32,
    pub start: Option<i64>,
}

#[derive(Deserialize)]
pub struct Activities {
    /// The device is still reading its journal: the list may lack rides.
    #[serde(default)]
    pub indexing: bool,
    pub activities: Vec<Listed>,
}

/// A name the device chose that the phone can put in a file path and a URL:
/// `[A-Za-z0-9._-]{1,96}`, never `..`.
pub fn plain_name(name: &str) -> bool {
    (1..=96).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !name.contains("..")
}

/// How a background fetch ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Landing {
    Landed,
    /// The cloud answered with this 4xx: the file waits out a backoff.
    Refused(u16),
    /// No answer, or the cloud's own fault: sent again with the next pass.
    Failed,
}

impl Landing {
    /// `statuses` are the fetch's HTTP statuses, one per request.
    pub fn of(ok: bool, statuses: &[f64]) -> Landing {
        match statuses.iter().map(|s| *s as u16).find(|s| (400..500).contains(s)) {
            _ if ok => Landing::Landed,
            Some(status) => Landing::Refused(status),
            None => Landing::Failed,
        }
    }
}

/// What the Rides step does for one ride.
#[derive(Debug, Clone, PartialEq)]
pub enum RideWork {
    /// Download its FIT file and keep it under `name`.
    Pull { ride: Listed, name: String },
    Confirm { id: String, name: String, receipt: Receipt },
}

/// The name a ride keeps on the phone and in the cloud: its number and its
/// start in Unix seconds, which a wiped journal's reused numbers do not share.
pub fn ride_name(ride: &Listed) -> String {
    match ride.start {
        Some(start) => format!("ride{}-{start}", ride.ride),
        None => format!("ride{}-{}", ride.ride, ride.id),
    }
}

/// What a ride kept only on the phone is shown under: its kept name behind
/// this prefix, which no id the device makes starts with, so the device is
/// never asked for it.
const ON_PHONE: &str = "phone-";

pub fn phone_id(name: &str) -> String {
    format!("{ON_PHONE}{name}")
}

/// The kept name a phone-only ride's id names.
pub fn phone_name(id: &str) -> Option<&str> {
    id.strip_prefix(ON_PHONE).filter(|name| plain_name(name))
}

/// A kept name's start and ride number, as `ride_name` made it.
pub(crate) fn order(name: &str) -> (Option<i64>, u32) {
    let (number, rest) = name.strip_prefix("ride").and_then(|n| n.split_once('-')).unwrap_or_default();
    (rest.parse().ok(), number.parse().unwrap_or_default())
}

pub enum Read {
    Read(Manifest),
    Bad(Vec<u8>),
}

impl Manifest {
    pub fn read(bytes: &[u8]) -> Read {
        serde_json::from_slice(bytes).map_or_else(|_| Read::Bad(bytes.to_vec()), Read::Read)
    }

    pub fn bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a manifest serializes")
    }

    /// The name `ride` is kept under: the one it was first kept with. A
    /// ride listed before the device knew its start keeps the name it got
    /// then, so it is not pulled and uploaded a second time.
    pub fn name_of(&self, ride: &Listed) -> String {
        let name = ride_name(ride);
        let bare = ride_name(&Listed { start: None, ..ride.clone() });
        match (self.rides.contains_key(&name), self.rides.get(&bare)) {
            (false, Some(RideEntry::Kept { .. })) => bare,
            _ => name,
        }
    }

    /// The rides kept on the phone, as (name, the device's id), oldest first:
    /// by start, a ride kept before the device knew its start first.
    fn kept(&self) -> Vec<(&str, &str)> {
        let mut kept: Vec<(&str, &str)> = self
            .rides
            .iter()
            .filter_map(|(name, r)| match r {
                RideEntry::Kept { id, .. } => Some((name.as_str(), id.as_str())),
                _ => None,
            })
            .collect();
        kept.sort_by_key(|(name, _)| order(name));
        kept
    }

    /// The newest ride kept on the phone.
    pub fn newest_kept(&self) -> Option<(&str, &str)> {
        self.kept().pop()
    }

    /// The names of the rides kept on the phone, newest first.
    pub fn kept_names(&self) -> Vec<&str> {
        self.kept().into_iter().rev().map(|(name, _)| name).collect()
    }

    /// The ids the rides on Strava show under: each one's phone-only id,
    /// and the device's id when the newest ride kept under it is on Strava.
    pub fn on_strava(&self) -> Vec<String> {
        let mut newest: BTreeMap<&str, &str> = BTreeMap::new();
        let mut ids = Vec::new();
        for (name, id) in self.kept() {
            newest.insert(id, name);
            if self.strava.on_strava(name) {
                ids.push(phone_id(name));
            }
        }
        ids.extend(newest.into_iter().filter(|(_, name)| self.strava.on_strava(name)).map(|(id, _)| id.to_string()));
        ids
    }

    /// The name of the newest ride kept under the device's `id`, or the one
    /// a phone-only ride's id names.
    pub fn kept_as(&self, id: &str) -> Option<&str> {
        if let Some(name) = phone_name(id) {
            return self.kept().into_iter().find(|(kept, _)| *kept == name).map(|(name, _)| name);
        }
        self.kept().into_iter().rev().find(|(_, i)| *i == id).map(|(name, _)| name)
    }

    /// The names of the rides kept on the phone that `listed`, the device's
    /// list, does not have, newest first.
    pub fn phone_only(&self, listed: &[Listed]) -> Vec<&str> {
        let on_device: std::collections::HashSet<String> = listed.iter().map(|l| self.name_of(l)).collect();
        let mut names: Vec<&str> = self.kept().into_iter().map(|(name, _)| name).filter(|name| !on_device.contains(*name)).collect();
        names.reverse();
        names
    }

    /// Forget the ride kept under `name`, and what it was.
    pub fn forget_kept(&mut self, name: &str) -> Option<RideEntry> {
        match self.rides.get(name) {
            Some(RideEntry::Kept { .. }) => self.rides.remove(name),
            _ => None,
        }
    }

    /// The work `listed` asks for at `now_ms`, and the pulls a wake cut
    /// short, which go last: a ride whose backoff runs past `now_ms` waits
    /// for a later pass, unless a cut-short one and the app is on screen.
    pub fn ride_work(&self, listed: &[Listed], now_ms: f64, shown: bool) -> (Vec<RideWork>, Vec<RideWork>) {
        let mut confirms = Vec::new();
        let mut pulls = Vec::new();
        let mut last = Vec::new();
        for l in listed {
            let name = self.name_of(l);
            let pull = RideWork::Pull { ride: l.clone(), name: name.clone() };
            match self.rides.get(&name) {
                None => pulls.push(pull),
                Some(RideEntry::Waiting(b)) if b.fault == Fault::Cut && (shown || b.due(now_ms)) => last.push(pull),
                Some(RideEntry::Waiting(b)) if b.fault != Fault::Cut && b.due(now_ms) => pulls.push(pull),
                Some(RideEntry::Kept { confirm: Some(r), retry, .. }) if retry.as_ref().is_none_or(|b| b.due(now_ms)) => {
                    confirms.push(RideWork::Confirm { id: l.id.clone(), name, receipt: *r })
                }
                Some(RideEntry::Waiting(_) | RideEntry::Kept { .. } | RideEntry::Refused { .. }) => {}
            }
        }
        confirms.extend(pulls);
        (confirms, last)
    }

    /// A complete list no longer has these rides: nothing of theirs is left to wait for.
    pub fn forget_unlisted(&mut self, listed: &[Listed]) {
        let names: std::collections::HashSet<String> = listed.iter().map(|l| self.name_of(l)).collect();
        self.rides.retain(|name, r| names.contains(name) || !matches!(r, RideEntry::Waiting(_)));
        for (name, r) in &mut self.rides {
            if let RideEntry::Kept { confirm, retry, .. } = r {
                if !names.contains(name) {
                    *confirm = None;
                    *retry = None;
                }
            }
        }
    }

    /// The ride whose backoff ends first, of those waiting for one.
    pub fn waiting_ride(&self) -> Option<&Backoff> {
        self.rides
            .values()
            .filter_map(|r| match r {
                RideEntry::Waiting(b) => Some(b),
                RideEntry::Kept { confirm: Some(_), retry: Some(b), .. } => Some(b),
                _ => None,
            })
            .min_by(|a, b| a.next_ms.total_cmp(&b.next_ms))
    }

    /// A waiting ride's backoff has ended, or one a wake cut short waits
    /// and the app is on screen.
    pub fn due(&self, now_ms: f64, shown: bool) -> bool {
        self.waiting_ride().is_some_and(|b| b.due(now_ms)) || (shown && self.cut_ride())
    }

    /// A ride a wake cut short waits for the app.
    pub fn cut_ride(&self) -> bool {
        self.rides.values().any(|r| matches!(r, RideEntry::Waiting(b) if b.fault == Fault::Cut))
    }

    /// The files to send now: none under a refused token, and none still
    /// waiting out a refusal.
    pub fn pending_uploads(&self, now_ms: f64) -> Vec<Upload> {
        if self.token_refused() {
            return Vec::new();
        }
        let rides = self.rides.iter().filter_map(|(name, r)| match r {
            RideEntry::Kept { uploaded: false, .. } => Some(Upload::Ride { name: name.clone(), account: self.account }),
            _ => None,
        });
        rides.filter(|u| self.refused_uploads.get(&u.file()).is_none_or(|b| b.due(now_ms))).collect()
    }

    pub fn token_refused(&self) -> bool {
        self.refused_token == Some(self.account)
    }

    /// The refused file tried again first.
    pub fn refused_upload(&self) -> Option<&Backoff> {
        self.refused_uploads.values().min_by(|a, b| a.next_ms.total_cmp(&b.next_ms))
    }

    /// What a fetch's end changes, if it started under the current account.
    pub fn land(&mut self, upload: &Upload, landing: Landing, now_ms: f64) {
        match (upload, landing) {
            (Upload::Log(_), _) | (_, Landing::Failed) => {}
            (Upload::Ride { account, .. }, _) if *account != self.account => {}
            (_, Landing::Landed) => {
                self.refused_uploads.remove(&upload.file());
                self.mark_uploaded(upload);
            }
            (_, Landing::Refused(401)) => self.refused_token = Some(self.account),
            (_, Landing::Refused(status)) => {
                let previous = self.refused_uploads.get(&upload.file());
                let backoff = Backoff::after(previous, Fault::Cloud, status.to_string(), now_ms);
                self.refused_uploads.insert(upload.file(), backoff);
            }
        }
    }

    /// Another cloud account: none of the files is in it yet, and the
    /// fetches the last one started do not count for it.
    pub fn forget_uploads(&mut self) {
        self.account += 1;
        self.refused_uploads.clear();
        for ride in self.rides.values_mut() {
            if let RideEntry::Kept { uploaded, .. } = ride {
                *uploaded = false;
            }
        }
    }

    fn mark_uploaded(&mut self, upload: &Upload) {
        match upload {
            Upload::Ride { name, .. } => {
                if let Some(RideEntry::Kept { uploaded, .. }) = self.rides.get_mut(name) {
                    *uploaded = true;
                }
            }
            Upload::Log(_) => {}
        }
    }
}

/// A response's header, by name, case-insensitive.
pub fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.split("\r\n").skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// A FIT file's CRC trailer: its last two bytes, little-endian.
pub fn fit_crc(fit: &[u8]) -> Option<u16> {
    match fit {
        [.., lo, hi] if fit.len() >= 14 => Some(u16::from_le_bytes([*lo, *hi])),
        _ => None,
    }
}
