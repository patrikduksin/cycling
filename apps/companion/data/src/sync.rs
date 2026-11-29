//! What the phone keeps of the bike computer, and what is left to move. A
//! sync pass runs Rides, then Workout, then Traces on every connect; each
//! step reads this manifest, does one request, and writes the manifest
//! back, so a pass the channel or the app cut short starts again where the
//! files on the phone say it stopped. The manifest lives in
//! `app:/data/sync.json`; the files beside it.

use crate::device::Civil;
use crate::shapes::SyncStatus;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MANIFEST: &str = "app:/data/sync.json";
pub const CLOUD: &str = "https://sync.cycling.computer";
/// One trace request: about six seconds of the channel.
pub const PIECE: u64 = 256 * 1024;
/// The device sizes each closed trace once per boot before it lists it, about a minute for 70 MB.
pub const LIST_TIMEOUT_MS: u32 = 180_000;
/// The device's `Retry-After` while it is still sizing a trace.
pub const RETRY_MS: u32 = 2_000;

#[derive(Serialize, Deserialize, Default, Debug, Clone, PartialEq)]
pub struct Manifest {
    /// By the device's activity id.
    #[serde(default)]
    pub rides: BTreeMap<String, RideEntry>,
    /// By the device's trace name.
    #[serde(default)]
    pub traces: BTreeMap<String, TraceEntry>,
    /// The cloud workout last put on the device.
    #[serde(default)]
    pub workout: Option<Pushed>,
    #[serde(default)]
    pub last_sync_ms: Option<f64>,
}

/// A ride whose FIT file is on the phone.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct RideEntry {
    pub name: String,
    /// The receipt the device still waits for; `None` once it has it, or
    /// when the ride sits on a durable journal that needs none.
    pub confirm: Option<Receipt>,
    pub uploaded: bool,
}

/// `X-Receipt` of the export the phone kept, and that file's CRC trailer.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Receipt {
    pub receipt: u32,
    pub crc: u16,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct TraceEntry {
    pub bytes_local: u64,
    pub size_seen: u64,
    pub complete: bool,
    pub uploaded: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Pushed {
    pub etag: String,
    pub name: String,
}

/// One file on its way to the cloud. Its `id` names the background fetch,
/// so the fetch's end finds the file again.
#[derive(Debug, Clone, PartialEq)]
pub enum Upload {
    Ride(String),
    Trace(String),
}

impl Upload {
    pub fn id(&self) -> String {
        match self {
            Upload::Ride(name) => format!("ride:{name}"),
            Upload::Trace(name) => format!("trace:{name}"),
        }
    }

    pub fn parse(id: &str) -> Option<Upload> {
        match id.split_once(':')? {
            ("ride", name) => Some(Upload::Ride(name.into())),
            ("trace", name) => Some(Upload::Trace(name.into())),
            _ => None,
        }
    }

    pub fn file(&self) -> String {
        match self {
            Upload::Ride(name) => ride_file(name),
            Upload::Trace(name) => trace_file(name),
        }
    }

    pub fn url(&self) -> String {
        match self {
            Upload::Ride(name) => format!("{CLOUD}/v1/rides/{name}.fit"),
            Upload::Trace(name) => format!("{CLOUD}/v1/traces/{}.trace", name.trim_end_matches(".trace")),
        }
    }
}

pub fn ride_file(name: &str) -> String {
    format!("app:/data/ride-{name}.fit")
}

pub fn trace_file(name: &str) -> String {
    format!("app:/data/trace-{name}")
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
    pub activities: Vec<Listed>,
}

/// A trace as `GET /api/traces` lists it, newest first.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct Trace {
    pub name: String,
    pub size: u64,
    pub open: bool,
}

#[derive(Deserialize)]
pub struct Traces {
    pub traces: Vec<Trace>,
}

/// What the Rides step does for one ride.
#[derive(Debug, Clone, PartialEq)]
pub enum RideWork {
    /// Download its FIT file and keep it.
    Pull(Listed),
    /// Quote the receipt of the copy the phone already keeps.
    Confirm(String, Receipt),
}

/// The name a ride keeps on the phone and in the cloud: its number and its
/// start in Unix seconds, which a wiped journal's reused numbers do not share.
pub fn ride_name(ride: &Listed) -> String {
    match ride.start {
        Some(start) => format!("ride{}-{start}", ride.ride),
        None => format!("ride{}-{}", ride.ride, ride.id),
    }
}

impl Manifest {
    pub fn read(bytes: &[u8]) -> Manifest {
        serde_json::from_slice(bytes).unwrap_or_default()
    }

    pub fn bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a manifest serializes")
    }

    /// The device's rides, in its order: receipts first, then downloads.
    pub fn ride_work(&self, listed: &[Listed]) -> Vec<RideWork> {
        let confirms = listed.iter().filter_map(|l| Some(RideWork::Confirm(l.id.clone(), self.rides.get(&l.id)?.confirm?)));
        let pulls = listed.iter().filter(|l| !self.rides.contains_key(&l.id)).cloned().map(RideWork::Pull);
        confirms.chain(pulls).collect()
    }

    /// Closed traces the phone does not hold whole, as listed.
    pub fn traces_to_pull(&self, listed: &[Trace]) -> Vec<Trace> {
        listed.iter().filter(|t| !t.open && !self.traces.get(&t.name).is_some_and(|e| e.complete)).cloned().collect()
    }

    pub fn pending_uploads(&self) -> Vec<Upload> {
        let rides = self.rides.values().filter(|r| !r.uploaded).map(|r| Upload::Ride(r.name.clone()));
        let traces = self.traces.iter().filter(|(_, t)| t.complete && !t.uploaded).map(|(name, _)| Upload::Trace(name.clone()));
        rides.chain(traces).collect()
    }

    pub fn mark_uploaded(&mut self, upload: &Upload) {
        match upload {
            Upload::Ride(name) => self.rides.values_mut().filter(|r| &r.name == name).for_each(|r| r.uploaded = true),
            Upload::Trace(name) => {
                if let Some(t) = self.traces.get_mut(name) {
                    t.uploaded = true;
                }
            }
        }
    }

    /// The Device tab's lines; `cloud` whether a sync token is kept.
    pub fn status(&self, utc_offset_min: i64, cloud: bool, problem: &str) -> SyncStatus {
        let last = match self.last_sync_ms {
            Some(ms) => {
                let c = Civil::of(ms as i64 / 1000 + utc_offset_min * 60);
                format!("{} {} {}, {}", c.weekday(), c.day, c.month_name(), c.clock())
            }
            None => "Not yet".into(),
        };
        let uploads = self.pending_uploads();
        let rides = uploads.iter().filter(|u| matches!(u, Upload::Ride(_))).count();
        let traces = uploads.len() - rides;
        let waiting = match (rides, traces) {
            (0, 0) => "Nothing".into(),
            (r, 0) => plural(r, "ride"),
            (0, t) => plural(t, "trace"),
            (r, t) => format!("{}, {}", plural(r, "ride"), plural(t, "trace")),
        };
        SyncStatus {
            last,
            waiting: if cloud || uploads.is_empty() { waiting } else { format!("{waiting} (cloud not connected)") },
            workout: self.workout.as_ref().map_or("None from the cloud".into(), |w| w.name.clone()),
            problem: problem.into(),
            cloud,
        }
    }
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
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
