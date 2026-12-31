use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MANIFEST: &str = "app:/data/sync.json";
pub const MANIFEST_BAD: &str = "app:/data/sync.json.bad";
pub const RIDES: &str = "https://cycling.computer/api/phone/rides";
/// How long a ride waits after its first, second, third and later faults.
pub const BACKOFF_MS: [f64; 4] = [30_000.0, 120_000.0, 600_000.0, 3_600_000.0];

#[derive(Serialize, Deserialize, Default, Debug, Clone, PartialEq)]
pub struct Manifest {
    #[serde(default)]
    pub rides: BTreeMap<String, RideEntry>,
    #[serde(default)]
    pub last_sync_ms: Option<f64>,
    /// The device's sync revision the last pass that ran its whole plan
    /// acknowledged.
    #[serde(default)]
    pub acked: Option<u32>,
    #[serde(default, rename = "login")]
    pub login_id: String,
    #[serde(default)]
    pub expired: bool,
    /// Files the cloud refused (4xx), by path: each is sent again once its wait ends.
    #[serde(default)]
    pub refused_uploads: BTreeMap<String, Backoff>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RideEntry {
    Kept {
        id: String,
        confirm: Option<Receipt>,
        #[serde(default)]
        recorded: bool,
        #[serde(default)]
        owner: Option<String>,
        /// Retry the receipt if present, otherwise pull the replacement export.
        #[serde(default)]
        retry: Option<Backoff>,
    },
    /// Something on the way failed, not the ride: it is downloaded again
    /// once its backoff ends, however often that takes. A skip an earlier
    /// build kept reads as one of these.
    #[serde(alias = "skipped")]
    Waiting {
        #[serde(flatten)]
        backoff: Backoff,
        #[serde(default)]
        owner: Option<String>,
    },
    /// The device refuses it for good (422: `no_clock`, `empty`, `bad_clock`).
    Refused { why: String },
}

impl RideEntry {
    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::Kept { owner, .. } | Self::Waiting { owner, .. } => owner.as_deref(),
            Self::Refused { .. } => None,
        }
    }

    fn pull_retry(&self) -> Option<&Backoff> {
        match self {
            Self::Waiting { backoff, .. } => Some(backoff),
            Self::Kept { confirm: None, retry, .. } => retry.as_ref(),
            _ => None,
        }
    }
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

/// `X-Receipt` of the export the phone kept, and that file's CRC trailer.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Receipt {
    pub receipt: u32,
    pub crc: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Upload {
    pub name: String,
    pub login_id: String,
}

impl Upload {
    pub fn id(&self) -> String {
        format!("domain:{}:{}", self.login_id, self.name)
    }

    pub fn parse(id: &str) -> Option<Upload> {
        let (login, name) = id.strip_prefix("domain:")?.split_once(':')?;
        Some(Upload { name: name.into(), login_id: login.into() })
    }

    pub fn file(&self) -> String {
        ride_file(&self.name)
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
    pub fn of(status: u16) -> Landing {
        match status {
            200 | 201 => Landing::Landed,
            400..=499 => Landing::Refused(status),
            _ => Landing::Failed,
        }
    }
}

/// What the Rides step does for one ride.
#[derive(Debug, Clone, PartialEq)]
pub enum RideWork {
    /// Download its FIT file and keep it under `name`.
    Pull { ride: Listed, name: String },
    Check { ride: Listed, name: String, receipt: Receipt },
    Confirm { id: String, name: String, receipt: Receipt },
}

pub fn ride_name(ride: &Listed) -> String {
    match ride.start {
        Some(start) => format!("ride{}-{start}", ride.ride),
        None => format!("ride{}-{}", ride.ride, ride.id),
    }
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
            (false, Some(RideEntry::Kept { .. } | RideEntry::Waiting { .. })) => bare,
            _ => name,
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
                Some(RideEntry::Kept { confirm: Some(r), retry, .. }) if retry.as_ref().is_none_or(|b| b.due(now_ms)) => {
                    confirms.push(RideWork::Check { ride: l.clone(), name, receipt: *r })
                }
                Some(entry) => match entry.pull_retry() {
                    Some(b) if b.fault == Fault::Cut && (shown || b.due(now_ms)) => last.push(pull),
                    Some(b) if b.fault != Fault::Cut && b.due(now_ms) => pulls.push(pull),
                    _ => {}
                },
            }
        }
        confirms.extend(pulls);
        (confirms, last)
    }

    /// A complete list no longer has these rides: nothing of theirs is left to wait for.
    pub fn forget_unlisted(&mut self, listed: &[Listed]) {
        let names: std::collections::HashSet<String> = listed.iter().map(|l| self.name_of(l)).collect();
        self.rides.retain(|name, r| names.contains(name) || !matches!(r, RideEntry::Waiting { .. }));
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
                RideEntry::Waiting { backoff: b, .. } | RideEntry::Kept { retry: Some(b), .. } => Some(b),
                _ => None,
            })
            .min_by(|a, b| a.next_ms.total_cmp(&b.next_ms))
    }

    /// A waiting ride's backoff has ended, or one a wake cut short waits
    /// and the app is on screen.
    pub fn due(&self, now_ms: f64, shown: bool) -> bool {
        self.waiting_ride().is_some_and(|b| b.due(now_ms))
            || (shown && self.cut_ride())
            || self.rides.values().any(|r| matches!(r, RideEntry::Kept { confirm: Some(_), retry: None, .. }))
    }

    /// A ride a wake cut short waits for the app.
    pub fn cut_ride(&self) -> bool {
        self.rides.values().filter_map(RideEntry::pull_retry).any(|b| b.fault == Fault::Cut)
    }

    pub fn retry_pull(&mut self, name: String, rider: Option<String>, fault: Fault, why: String, now_ms: f64) -> u32 {
        let entry = self.rides.get(&name);
        let previous = entry.and_then(RideEntry::pull_retry);
        let backoff = match fault {
            Fault::Cut => Backoff::cut(previous, why, now_ms),
            _ => Backoff::after(previous, fault, why, now_ms),
        };
        let attempts = backoff.attempts;
        let owner = entry.and_then(RideEntry::owner).map(str::to_owned).or(rider);
        if let Some(RideEntry::Kept { retry, .. }) = self.rides.get_mut(&name) {
            *retry = Some(backoff);
        } else {
            self.rides.insert(name, RideEntry::Waiting { backoff, owner });
        }
        attempts
    }

    pub fn bind(&mut self, rider: &crate::state::Account) -> bool {
        let new_login = self.login_id != rider.login_id;
        if new_login {
            self.login_id.clone_from(&rider.login_id);
            self.expired = false;
            self.refused_uploads.clear();
        }
        self.claim_unassigned_rides(&rider.id) || new_login
    }

    fn claim_unassigned_rides(&mut self, rider_id: &str) -> bool {
        let mut claimed = false;
        for ride in self.rides.values_mut() {
            let RideEntry::Kept { owner, .. } = ride else { continue };
            if owner.is_none() {
                *owner = Some(rider_id.to_owned());
                claimed = true;
            }
        }
        claimed
    }

    pub fn pending_uploads(&self, now_ms: f64, rider: Option<&crate::state::Account>) -> Vec<Upload> {
        let Some(rider) = rider.filter(|r| self.login_id == r.login_id && !self.expired) else { return Vec::new() };
        self.rides.iter().filter_map(|(name, r)| match r {
            RideEntry::Kept { recorded: false, owner: Some(owner), .. } if owner == &rider.id =>
                Some(Upload { name: name.clone(), login_id: self.login_id.clone() }),
            _ => None,
        }).filter(|u| self.refused_uploads.get(&u.file()).is_none_or(|b| b.due(now_ms))).collect()
    }

    /// The refused file tried again first.
    pub fn refused_upload(&self) -> Option<&Backoff> {
        self.refused_uploads.values().min_by(|a, b| a.next_ms.total_cmp(&b.next_ms))
    }

    /// What a fetch's end changes, if it started under the current account.
    pub fn land(&mut self, upload: &Upload, landing: Landing, now_ms: f64) {
        if upload.login_id != self.login_id { return; }
        let Some(RideEntry::Kept { recorded, .. }) = self.rides.get_mut(&upload.name) else { return };
        if *recorded { return; }
        match landing {
            Landing::Failed => {}
            Landing::Landed => {
                self.refused_uploads.remove(&upload.file());
                *recorded = true;
            }
            Landing::Refused(401) => self.expired = true,
            Landing::Refused(status) => {
                let previous = self.refused_uploads.get(&upload.file());
                let backoff = Backoff::after(previous, Fault::Cloud, status.to_string(), now_ms);
                self.refused_uploads.insert(upload.file(), backoff);
            }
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

fn fit_crc16(bytes: &[u8]) -> u16 {
    const TABLE: [u16; 16] = [
        0x0000, 0xcc01, 0xd801, 0x1400, 0xf001, 0x3c00, 0x2800, 0xe401,
        0xa001, 0x6c00, 0x7800, 0xb401, 0x5000, 0x9c01, 0x8801, 0x4400,
    ];
    let mut crc = 0u16;
    for &byte in bytes {
        crc ^= u16::from(byte);
        for _ in 0..2 {
            crc = (crc >> 4) ^ TABLE[usize::from(crc & 15)];
        }
    }
    crc
}

pub fn fit_crc(fit: &[u8]) -> Result<u16, String> {
    let header = usize::from(fit.first().copied().unwrap_or_default());
    if !matches!(header, 12 | 14) || fit.len() <= header + 2 || &fit[8..12] != b".FIT" {
        return Err("invalid FIT header".into());
    }
    let size = u32::from_le_bytes(fit[4..8].try_into().unwrap()) as usize;
    if size != fit.len() - header - 2 {
        return Err("invalid FIT length".into());
    }
    let end = fit.len() - 2;
    let crc = u16::from_le_bytes([fit[end], fit[end + 1]]);
    let check_header = header == 14 && fit[12..14] != [0, 0];
    if (check_header && fit_crc16(&fit[..header]) != 0) || fit_crc16(&fit[..end]) != crc {
        return Err("invalid FIT checksum".into());
    }
    Ok(crc)
}
