//! Fixed-slot, append-only ride records with commit-last recovery.
//!
//! The host exporter reads the same layout: a 256-byte slot, a 32-byte
//! header, four 48-byte samples, CRC and a separate aligned commit word.
//! `encode` leaves the commit erased; media must program the body before
//! `commit_word`.
//!
//! Sample bytes 46..48 hold the smoothed barometric altitude as FIT's
//! `altitude` field, (metres + 500) * 5 as u16, with 0xFFFF for none.
//!
//! Sample byte 37 marks the first sample of each lap with why the lap began
//! ([`LapStart`]); 0xFF is none. Values 6 to 254 are reserved and read as
//! none.
//!
//! Occupied invalid slots consume capacity and mark gaps; they are never free
//! space. Scanning recovers an open ride at its last committed active duration,
//! excluding downtime. The final slot is reserved for a terminal record.

use crate::ride::load::{Effort, PowerLoad};
use firmware_services::checksum::crc32;
use firmware_services::le::{get_u16, get_u32, get_u64, put_u16, put_u32, put_u64};

pub const SECTOR_SIZE: usize = 4096;
pub const SLOT_SIZE: usize = 256;
pub const SLOTS_PER_SECTOR: usize = SECTOR_SIZE / SLOT_SIZE;
#[cfg(any(test, feature = "testing"))]
pub const REGION_SIZE: usize = 1024 * 1024;
#[cfg(any(test, feature = "testing"))]
pub const SECTORS: usize = REGION_SIZE / SECTOR_SIZE;
#[cfg(any(test, feature = "testing"))]
pub const SLOTS: usize = REGION_SIZE / SLOT_SIZE;
#[cfg(any(test, feature = "testing"))]
pub const GEOMETRY: device_api::storage::Geometry = device_api::storage::Geometry {
    capacity: REGION_SIZE,
    program_size: 4,
    erase_size: SECTOR_SIZE,
    durable: true,
};

pub const fn sectors(capacity: usize) -> usize {
    capacity / SECTOR_SIZE
}
pub const SAMPLES_PER_BATCH: usize = 4;
pub const HISTORY_CAPACITY: usize = 4;
/// The longest gap between two samples that still counts as ridden time,
/// as the odometer caps its steps.
pub const MAX_STEP_MS: u64 = 3000;

const MAGIC: [u8; 4] = *b"RIDE";
pub const VERSION: u8 = 2;
const HEADER_SIZE: usize = 32;
const SAMPLE_SIZE: usize = 48;
pub(crate) const COMMIT_OFFSET: usize = 252;
const COMMITTED: u32 = 0x434f_4d54;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(not(target_os = "none"), derive(Hash))]
pub enum Status {
    #[default]
    Scanning,
    /// The medium holds no log yet.
    NeedsInit,
    /// Data this version did not write: only FORMAT erases it.
    Foreign,
    Formatting,
    Clearing,
    Ready,
    Recording,
    Paused,
    Saved,
    Recovered,
    Full,
    Error,
    /// The device has no such medium.
    Unsupported,
    /// The medium should exist but cannot be reached.
    Unavailable,
    /// Rides are there but recovery metadata cannot be trusted; kept untouched.
    Corrupt,
}

impl Status {
    /// The journal can start or continue a ride, room permitting.
    pub const fn usable(self) -> bool {
        matches!(
            self,
            Self::Ready | Self::Recording | Self::Paused | Self::Saved | Self::Recovered
        )
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::Corrupt => "corrupt",
            Self::Scanning => "scanning",
            Self::NeedsInit => "needs_init",
            Self::Foreign => "foreign",
            Self::Formatting => "formatting",
            Self::Clearing => "clearing",
            Self::Ready => "ready",
            Self::Recording => "recording",
            Self::Paused => "paused",
            Self::Saved => "saved",
            Self::Recovered => "recovered",
            Self::Full => "full",
            Self::Error => "error",
        }
    }

    pub const fn short(self) -> &'static [u8] {
        match self {
            Self::Scanning => b"SCAN",
            Self::NeedsInit => b"INIT",
            Self::Foreign => b"FOREIGN",
            Self::Formatting => b"FORMAT",
            Self::Clearing => b"CLEAR",
            Self::Ready => b"READY",
            Self::Recording => b"REC",
            Self::Paused => b"PAUSE",
            Self::Saved => b"SAVED",
            Self::Recovered => b"RECOV",
            Self::Full => b"FULL",
            Self::Error => b"ERROR",
            Self::Unsupported => b"NONE",
            Self::Unavailable => b"NOMEDIA",
            Self::Corrupt => b"CORRUPT",
        }
    }
}

#[repr(C, align(4))]
pub struct Sector(pub [u8; SECTOR_SIZE]);

impl Sector {
    pub const fn new() -> Self {
        Self([0; SECTOR_SIZE])
    }
}

impl Default for Sector {
    fn default() -> Self {
        Self::new()
    }
}

#[repr(C, align(4))]
#[derive(Clone)]
pub struct Slot(pub [u8; SLOT_SIZE]);

impl Default for Slot {
    fn default() -> Self {
        Self([0; SLOT_SIZE])
    }
}

#[repr(C, align(4))]
pub struct Commit(pub [u8; 4]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Kind {
    Start = 1,
    Samples = 2,
    Pause = 3,
    Resume = 4,
    Finish = 5,
    Recovered = 6,
    Full = 7,
}

/// A fixed byte in every slot (offset 7), summary (offset 4) and open-ride
/// catalog (offset 3); decode rejects any other value.
pub const RECORDED_LIVE: u8 = 2;

/// Why a lap began, kept on its first sample.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(target_os = "none"), derive(Hash))]
#[repr(u8)]
pub enum LapStart {
    /// The ride's first sample: this ride keeps its laps. Not a boundary.
    Ride = 0,
    /// The rider's lap closed the lap before.
    Manual = 1,
    /// The automatic distance lap closed it.
    Distance = 2,
    /// A workout step that lasts a time, or until it is marked, ended.
    Step = 3,
    /// A workout step that lasts a distance ended.
    DistanceStep = 4,
    /// The rider passed the ride's start point.
    Position = 5,
}

impl LapStart {
    const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Ride),
            1 => Some(Self::Manual),
            2 => Some(Self::Distance),
            3 => Some(Self::Step),
            4 => Some(Self::DistanceStep),
            5 => Some(Self::Position),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Ride => "ride",
            Self::Manual => "manual",
            Self::Distance => "distance",
            Self::Step => "step",
            Self::DistanceStep => "distance_step",
            Self::Position => "position",
        }
    }
}

const LAP_BYTE: usize = 37;
const NO_LAP: u8 = 0xff;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(target_os = "none"), derive(Hash))]
pub struct Sample {
    pub active_ms: u64,
    pub utc_ms: Option<u64>,
    pub location_e7: Option<(i32, i32)>,
    pub heart_bpm: Option<u16>,
    pub cadence_tenths: Option<u16>,
    pub battery_percent: Option<u8>,
    pub speed_mm_s: Option<u32>,
    pub power_watts: Option<u16>,
    pub gradient_tenths: Option<i16>,
    pub altitude: Option<Altitude>,
    /// This sample is the first of a lap; see [`LapStart`].
    pub lap: Option<LapStart>,
}

impl Sample {
    pub const fn new() -> Self {
        Self {
            active_ms: 0,
            utc_ms: None,
            location_e7: None,
            heart_bpm: None,
            cadence_tenths: None,
            battery_percent: None,
            speed_mm_s: None,
            power_watts: None,
            gradient_tenths: None,
            altitude: None,
            lap: None,
        }
    }
}

impl Default for Sample {
    fn default() -> Self {
        Self::new()
    }
}

impl Sample {
    /// This sample without a battery reading above 100 %, which a slot cannot hold.
    pub fn without_impossible_battery(mut self) -> Self {
        self.battery_percent = self.battery_percent.filter(|percent| *percent <= 100);
        self
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    pub ride_id: u32,
    pub sequence: u32,
    pub active_ms: u64,
    pub samples: [Sample; SAMPLES_PER_BATCH],
    pub count: u8,
}

impl Entry {
    pub const fn event(kind: Kind, ride_id: u32, sequence: u32, active_ms: u64) -> Self {
        Self {
            kind,
            ride_id,
            sequence,
            active_ms,
            samples: [Sample {
                active_ms: 0,
                utc_ms: None,
                location_e7: None,
                heart_bpm: None,
                cadence_tenths: None,
                battery_percent: None,
                speed_mm_s: None,
                power_watts: None,
                gradient_tenths: None,
                altitude: None,
                lap: None,
            }; SAMPLES_PER_BATCH],
            count: 0,
        }
    }

    pub fn batch(ride_id: u32, sequence: u32, samples: &[Sample]) -> Option<Self> {
        if samples.is_empty() || samples.len() > SAMPLES_PER_BATCH {
            return None;
        }
        let mut entry = Self::event(Kind::Samples, ride_id, sequence, samples.last()?.active_ms);
        entry.samples[..samples.len()].copy_from_slice(samples);
        entry.count = samples.len() as u8;
        Some(entry)
    }
}

pub fn encode(entry: &Entry) -> Slot {
    let mut slot = Slot([0xff; SLOT_SIZE]);
    slot.0[..4].copy_from_slice(&MAGIC);
    slot.0[4] = VERSION;
    slot.0[5] = entry.kind as u8;
    slot.0[6] = entry.count;
    slot.0[7] = RECORDED_LIVE;
    put_u32(&mut slot.0, 8, entry.ride_id);
    put_u32(&mut slot.0, 12, entry.sequence);
    put_u64(&mut slot.0, 16, entry.active_ms);
    put_u16(&mut slot.0, 24, u16::from(entry.count) * SAMPLE_SIZE as u16);
    slot.0[26..28].fill(0);
    slot.0[28..32].fill(0);
    for (index, sample) in entry.samples[..usize::from(entry.count)].iter().enumerate() {
        encode_sample(
            sample,
            &mut slot.0[HEADER_SIZE + index * SAMPLE_SIZE..][..SAMPLE_SIZE],
        );
    }
    let crc = crc32(&slot.0[..COMMIT_OFFSET]);
    put_u32(&mut slot.0, 28, crc);
    slot
}

pub fn decode(slot: &Slot) -> Option<Entry> {
    let count = usize::from(slot.0[6]);
    if slot.0[..4] != MAGIC
        || slot.0[4] != VERSION
        || count > SAMPLES_PER_BATCH
        || get_u16(&slot.0, 24) as usize != count * SAMPLE_SIZE
        || slot.0[26..28] != [0, 0]
        || get_u32(&slot.0, COMMIT_OFFSET) != COMMITTED
    {
        return None;
    }
    let stored_checksum = get_u32(&slot.0, 28);
    let mut checked = slot.clone();
    checked.0[28..32].fill(0);
    if crc32(&checked.0[..COMMIT_OFFSET]) != stored_checksum {
        return None;
    }
    let kind = match slot.0[5] {
        1 => Kind::Start,
        2 => Kind::Samples,
        3 => Kind::Pause,
        4 => Kind::Resume,
        5 => Kind::Finish,
        6 => Kind::Recovered,
        7 => Kind::Full,
        _ => return None,
    };
    if slot.0[7] != RECORDED_LIVE || (kind == Kind::Samples) != (count > 0) {
        return None;
    }
    let mut samples = [Sample::default(); SAMPLES_PER_BATCH];
    for (index, sample) in samples[..count].iter_mut().enumerate() {
        *sample = decode_sample(&slot.0[HEADER_SIZE + index * SAMPLE_SIZE..][..SAMPLE_SIZE])?;
    }
    let active_ms = get_u64(&slot.0, 16);
    if kind == Kind::Samples && samples[count - 1].active_ms != active_ms {
        return None;
    }
    Some(Entry {
        kind,
        ride_id: get_u32(&slot.0, 8),
        sequence: get_u32(&slot.0, 12),
        active_ms,
        samples,
        count: count as u8,
    })
}

pub fn commit_word() -> Commit {
    Commit(COMMITTED.to_le_bytes())
}

pub fn recommittable(slot: &Slot) -> Option<Entry> {
    if get_u32(&slot.0, COMMIT_OFFSET) & COMMITTED != COMMITTED {
        return None;
    }
    let mut whole = slot.clone();
    whole.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
    decode(&whole)
}

pub fn tear(slot: &mut [u8]) {
    slot[COMMIT_OFFSET..SLOT_SIZE].fill(0xff);
}

pub fn erased(slot: &[u8]) -> bool {
    slot.iter().all(|byte| *byte == 0xff)
}

/// Whether an invalid slot can be this journal's own interrupted append: its
/// magic and version bytes are programmed, or partly programmed (NOR flash only
/// clears bits), but never all still erased. The commit word is programmed
/// after the record, so a slot that holds it was never torn.
fn torn_append(slot: &[u8]) -> bool {
    let expected = [MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3], VERSION];
    slot.len() == SLOT_SIZE
        && get_u32(slot, COMMIT_OFFSET) != COMMITTED
        && !erased(&slot[..expected.len()])
        && slot
            .iter()
            .zip(expected)
            .all(|(byte, bits)| byte & bits == bits)
}

/// Active duration at `now`, bounded by an already accepted stop request.
pub fn active_at(accumulated_ms: u64, running_since: u64, stop_at: Option<u64>, now: u64) -> u64 {
    accumulated_ms.saturating_add(stop_at.unwrap_or(now).saturating_sub(running_since))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(target_os = "none"), derive(Hash))]
pub struct Recovery {
    pub ride_id: u32,
    pub next_sequence: u32,
    pub active_ms: u64,
    pub gap: bool,
    pub summary: Summary,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(not(target_os = "none"), derive(Hash))]
pub struct Summary {
    pub ride_id: u32,
    pub recovered: bool,
    pub full: bool,
    pub gap: bool,
    pub active_ms: u64,
    pub first_utc_ms: Option<u64>,
    pub distance_mm: Option<u64>,
    pub gps_samples: u32,
    pub heart_average: Option<u16>,
    pub cadence_average: Option<u16>,
    // Wide enough for a ride as long as the bulk log (thousands of hours).
    heart_sum: u64,
    heart_count: u32,
    cadence_sum: u64,
    cadence_count: u32,
}

impl Summary {
    pub fn started(ride_id: u32) -> Self {
        Self {
            ride_id,
            ..Self::default()
        }
    }

    /// Account one sample; returns the active time it covers.
    pub fn add_sample(&mut self, sample: Sample) -> u64 {
        let elapsed = step_ms(
            (self.active_ms != 0).then_some(self.active_ms),
            sample.active_ms,
        );
        self.first_utc_ms = self.first_utc_ms.or(sample.utc_ms);
        self.gps_samples = self
            .gps_samples
            .saturating_add(u32::from(sample.location_e7.is_some()));
        if let Some(value) = sample.heart_bpm {
            self.heart_sum = self.heart_sum.saturating_add(u64::from(value));
            self.heart_count = self.heart_count.saturating_add(1);
        }
        if let Some(value) = sample.cadence_tenths {
            self.cadence_sum = self.cadence_sum.saturating_add(u64::from(value));
            self.cadence_count = self.cadence_count.saturating_add(1);
        }
        if let Some(speed) = sample.speed_mm_s {
            self.distance_mm = Some(
                self.distance_mm
                    .unwrap_or(0)
                    .saturating_add(u64::from(speed) * elapsed / 1000),
            );
        }
        self.active_ms = sample.active_ms;
        elapsed
    }

    /// Persisted size of one summary in a bulk checkpoint.
    pub const ENCODED: usize = 72;

    /// Encode for a bulk checkpoint, including the running sums an open ride
    /// needs to keep averaging after reboot.
    pub fn encode(&self, bytes: &mut [u8]) {
        bytes[..Self::ENCODED].fill(0);
        put_u32(bytes, 0, self.ride_id);
        bytes[4] = RECORDED_LIVE;
        bytes[5] = u8::from(self.first_utc_ms.is_some())
            | u8::from(self.distance_mm.is_some()) << 1
            | u8::from(self.heart_average.is_some()) << 2
            | u8::from(self.cadence_average.is_some()) << 3
            | u8::from(self.recovered) << 5
            | u8::from(self.full) << 6
            | u8::from(self.gap) << 7;
        put_u64(bytes, 8, self.active_ms);
        put_u64(bytes, 16, self.first_utc_ms.unwrap_or(0));
        put_u64(bytes, 24, self.distance_mm.unwrap_or(0));
        put_u16(bytes, 32, self.heart_average.unwrap_or(0));
        put_u16(bytes, 34, self.cadence_average.unwrap_or(0));
        put_u32(bytes, 40, self.gps_samples);
        put_u32(bytes, 44, self.heart_count);
        put_u32(bytes, 48, self.cadence_count);
        put_u64(bytes, 56, self.heart_sum);
        put_u64(bytes, 64, self.cadence_sum);
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let flags = bytes[5];
        if bytes[4] != RECORDED_LIVE
            || flags & 1 << 4 != 0
            || bytes[6..8] != [0, 0]
            || bytes[36..40] != [0; 4]
            || bytes[52..56] != [0; 4]
        {
            return None;
        }
        let has = |bit: u8| flags & (1 << bit) != 0;
        Some(Self {
            ride_id: get_u32(bytes, 0),
            recovered: has(5),
            full: has(6),
            gap: has(7),
            active_ms: get_u64(bytes, 8),
            first_utc_ms: has(0).then(|| get_u64(bytes, 16)),
            distance_mm: has(1).then(|| get_u64(bytes, 24)),
            gps_samples: get_u32(bytes, 40),
            heart_average: has(2).then(|| get_u16(bytes, 32)),
            cadence_average: has(3).then(|| get_u16(bytes, 34)),
            heart_sum: get_u64(bytes, 56),
            heart_count: get_u32(bytes, 44),
            cadence_sum: get_u64(bytes, 64),
            cadence_count: get_u32(bytes, 48),
        })
    }

    pub fn finish(&mut self, kind: Kind, active_ms: u64, gap: bool) {
        self.active_ms = active_ms;
        self.recovered = kind == Kind::Recovered;
        self.full = kind == Kind::Full;
        self.gap |= gap;
        let average = |sum: u64, count: u32| {
            (count != 0).then(|| (sum / u64::from(count)).min(u64::from(u16::MAX)) as u16)
        };
        self.heart_average = average(self.heart_sum, self.heart_count);
        self.cadence_average = average(self.cadence_sum, self.cadence_count);
    }
}

/// Active time a sample covers, `last_ms` being the previous sample's (none
/// before the first, which covers at most a second).
pub fn step_ms(last_ms: Option<u64>, active_ms: u64) -> u64 {
    match last_ms {
        Some(last) => active_ms.saturating_sub(last),
        None => active_ms.min(1000),
    }
    .min(MAX_STEP_MS)
}

/// How a ride read back from its journal divides its active time: each
/// sample covers the time since the sample, start or resume before it, and
/// a pause or the finish holds the last sample's speed and power up to its
/// own moment, as the live totals do. The saved ride's summary and its FIT
/// export both step through one, so they add up the same time.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timeline {
    /// A start or resume waiting for the next sample.
    pending: Option<u64>,
    paused: bool,
    previous_ms: Option<u64>,
    last: Option<(Option<u32>, Option<u16>)>,
}

impl Timeline {
    /// A start or resume at `active_ms`.
    pub fn start(&mut self, active_ms: u64) {
        self.paused = false;
        self.last = None;
        self.pending = Some(active_ms);
    }

    /// Step to the next sample: the start or resume it is the first sample
    /// of, if any, and the active time it covers (none for a first sample
    /// whose start was lost).
    pub fn sample(&mut self, sample: &Sample) -> (Option<u64>, u64) {
        let started = self.pending.take();
        if started.is_some() {
            self.previous_ms = started;
            self.paused = false;
        }
        let elapsed = sample
            .active_ms
            .saturating_sub(self.previous_ms.unwrap_or(sample.active_ms))
            .min(MAX_STEP_MS);
        self.previous_ms = Some(sample.active_ms);
        self.last = Some((sample.speed_mm_s, sample.power_watts));
        (started, elapsed)
    }

    /// Samples are being recorded: a stretch has begun and not paused.
    pub fn running(&self) -> bool {
        !self.paused && self.pending.is_none()
    }

    /// Recording stops at `active_ms`, for a pause or the finish: the time
    /// since the last sample, and that sample's speed and power held over
    /// it, while running.
    pub fn hold(&mut self, active_ms: u64) -> Option<(u64, Sample)> {
        let (true, Some(previous), Some((speed_mm_s, power_watts))) =
            (self.running(), self.previous_ms, self.last)
        else {
            return None;
        };
        let elapsed = active_ms.saturating_sub(previous).min(MAX_STEP_MS);
        if elapsed == 0 {
            return None;
        }
        self.previous_ms = Some(active_ms);
        let held = Sample {
            speed_mm_s,
            power_watts,
            ..Sample::default()
        };
        Some((elapsed, held))
    }

    /// A pause: samples stop until the next start or resume.
    pub fn pause(&mut self) {
        self.pending = None;
        self.paused = true;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(target_os = "none"), derive(Hash))]
pub struct Catalog {
    pub next_slot: usize,
    pub next_ride_id: u32,
    pub completed: u16,
    pub invalid_slots: u16,
    pub valid_slots: u16,
    pub recovery: Option<Recovery>,
    pub summaries: [Option<Summary>; HISTORY_CAPACITY],
    pub summary_count: u8,
    pub foreign_slot: bool,
}

impl Catalog {
    pub const fn new() -> Self {
        Self {
            next_slot: 0,
            next_ride_id: 0,
            completed: 0,
            invalid_slots: 0,
            valid_slots: 0,
            recovery: None,
            summaries: [const { None }; HISTORY_CAPACITY],
            summary_count: 0,
            foreign_slot: false,
        }
    }
}

impl Default for Catalog {
    fn default() -> Self {
        Self::new()
    }
}

impl Catalog {
    pub fn foreign(&self) -> bool {
        self.valid_slots == 0 && self.foreign_slot
    }

    pub fn push_summary(&mut self, summary: Summary) {
        if usize::from(self.summary_count) < HISTORY_CAPACITY {
            self.summaries[usize::from(self.summary_count)] = Some(summary);
            self.summary_count += 1;
        } else {
            self.summaries.rotate_left(1);
            self.summaries[HISTORY_CAPACITY - 1] = Some(summary);
        }
    }
}

#[derive(Default)]
pub struct Scanner {
    sector: usize,
    sectors: Option<usize>,
    next_slot: usize,
    completed: u16,
    invalid_slots: u16,
    valid_slots: u16,
    open: Option<Recovery>,
    summaries: [Option<Summary>; HISTORY_CAPACITY],
    summary_count: u8,
    /// The latest record's ride; ids count up and wrap past zero, so the
    /// largest on record is not the newest.
    last_ride_id: u32,
    foreign_slot: bool,
    /// The ride the last accepted slot completed, for the ride index.
    completed_now: Option<Summary>,
    newest: Option<usize>,
}

impl Scanner {
    /// Scan one slot, as `accept_slot`, and return the summary of the ride
    /// it completed, if it completed one, with that ride's power. The caller
    /// lends the `load` that follows the open ride's power; only the ride
    /// index does, so the catalog scanners skip that work and its memory.
    pub fn accept_completing(
        &mut self,
        index: usize,
        bytes: &[u8],
        load: &mut PowerLoad,
    ) -> Option<(Summary, Option<Effort>)> {
        self.completed_now = None;
        self.accept_with(index, bytes, Some(&mut *load));
        self.completed_now
            .take()
            .map(|summary| (summary, load.effort()))
    }

    pub fn over(sectors: usize) -> Self {
        Self {
            sectors: Some(sectors),
            ..Self::default()
        }
    }

    pub fn next_sector(&self) -> Option<usize> {
        self.sectors
            .is_some_and(|sectors| self.sector < sectors)
            .then_some(self.sector)
    }

    pub fn accept(&mut self, sector: &Sector) {
        let base = self.sector * SLOTS_PER_SECTOR;
        for index in 0..SLOTS_PER_SECTOR {
            self.accept_slot(base + index, &sector.0[index * SLOT_SIZE..][..SLOT_SIZE]);
        }
        self.sector += 1;
    }

    /// Continue from a catalog persisted at `catalog.next_slot`, as if every
    /// earlier slot had been scanned.
    pub fn resume(catalog: &Catalog) -> Self {
        Self {
            sector: 0,
            sectors: None,
            next_slot: catalog.next_slot,
            completed: catalog.completed,
            invalid_slots: catalog.invalid_slots,
            valid_slots: catalog.valid_slots,
            open: catalog.recovery,
            summaries: catalog.summaries,
            summary_count: catalog.summary_count,
            last_ride_id: catalog.next_ride_id.wrapping_sub(1),
            foreign_slot: catalog.foreign_slot,
            completed_now: None,
            newest: None,
        }
    }

    pub fn newest(&self) -> Option<usize> {
        self.newest
    }

    /// Scan one slot at `index`; erased slots are unused, not gaps.
    pub fn accept_slot(&mut self, index: usize, bytes: &[u8]) {
        self.accept_with(index, bytes, None);
    }

    fn accept_with(&mut self, index: usize, bytes: &[u8], load: Option<&mut PowerLoad>) {
        if erased(bytes) {
            return;
        }
        self.next_slot = index + 1;
        let mut slot = Slot::default();
        slot.0.copy_from_slice(bytes);
        let Some(entry) = decode(&slot) else {
            self.foreign_slot |= !torn_append(bytes);
            self.gap(1);
            return;
        };
        self.newest = Some(index);
        self.apply(entry, load);
    }

    /// Slots `from..to` are occupied but unreadable as records.
    pub fn skip(&mut self, from: usize, to: usize) {
        self.next_slot = self.next_slot.max(to);
        self.foreign_slot = true;
        self.gap(to.saturating_sub(from));
    }

    fn gap(&mut self, slots: usize) {
        self.invalid_slots = self
            .invalid_slots
            .saturating_add(slots.min(usize::from(u16::MAX)) as u16);
        if let Some(open) = self.open.as_mut() {
            open.gap = true;
        }
    }

    /// The catalog of everything accepted so far.
    pub fn catalog(&self) -> Catalog {
        Catalog {
            next_slot: self.next_slot,
            next_ride_id: self.last_ride_id.wrapping_add(1).max(1),
            completed: self.completed,
            invalid_slots: self.invalid_slots,
            valid_slots: self.valid_slots,
            recovery: self.open,
            summaries: self.summaries,
            summary_count: self.summary_count,
            foreign_slot: self.foreign_slot,
        }
    }

    pub fn finish(&self) -> Option<Catalog> {
        self.sectors
            .is_none_or(|sectors| self.sector == sectors)
            .then(|| self.catalog())
    }

    fn apply(&mut self, entry: Entry, mut load: Option<&mut PowerLoad>) {
        self.valid_slots = self.valid_slots.saturating_add(1);
        self.last_ride_id = entry.ride_id;
        match entry.kind {
            Kind::Start => {
                self.open = Some(Recovery {
                    ride_id: entry.ride_id,
                    next_sequence: entry.sequence.wrapping_add(1),
                    active_ms: entry.active_ms,
                    gap: false,
                    summary: Summary::started(entry.ride_id),
                });
                if let Some(load) = load.as_deref_mut() {
                    *load = PowerLoad::default();
                }
            }
            Kind::Samples | Kind::Pause | Kind::Resume => {
                let Some(open) = self.open.as_mut() else {
                    return;
                };
                if entry.ride_id != open.ride_id || entry.sequence != open.next_sequence {
                    open.gap = true;
                    return;
                }
                open.next_sequence = open.next_sequence.wrapping_add(1);
                open.active_ms = entry.active_ms;
                if entry.kind == Kind::Samples {
                    for sample in &entry.samples[..usize::from(entry.count)] {
                        let elapsed = open.summary.add_sample(*sample);
                        if let (Some(load), Some(watts), true) =
                            (load.as_deref_mut(), sample.power_watts, elapsed > 0)
                        {
                            load.add(elapsed, watts);
                        }
                    }
                }
            }
            Kind::Finish | Kind::Recovered | Kind::Full => {
                let Some(open) = self.open else { return };
                if entry.ride_id == open.ride_id && entry.sequence == open.next_sequence {
                    self.completed = self.completed.saturating_add(1);
                    let mut summary = open.summary;
                    summary.finish(entry.kind, entry.active_ms, open.gap);
                    self.push_summary(summary);
                    self.open = None;
                } else if let Some(open) = self.open.as_mut() {
                    open.gap = true;
                }
            }
        }
    }

    fn push_summary(&mut self, summary: Summary) {
        self.completed_now = Some(summary);
        if usize::from(self.summary_count) < HISTORY_CAPACITY {
            self.summaries[usize::from(self.summary_count)] = Some(summary);
            self.summary_count += 1;
        } else {
            self.summaries.rotate_left(1);
            self.summaries[HISTORY_CAPACITY - 1] = Some(summary);
        }
    }
}

fn encode_sample(sample: &Sample, bytes: &mut [u8]) {
    bytes.fill(0xff);
    put_u64(bytes, 0, sample.active_ms);
    let mut flags = 0u32;
    if let Some(value) = sample.utc_ms {
        flags |= 1;
        put_u64(bytes, 8, value);
    }
    if let Some((latitude, longitude)) = sample.location_e7 {
        flags |= 2;
        put_u32(bytes, 20, latitude as u32);
        put_u32(bytes, 24, longitude as u32);
    }
    if let Some(value) = sample.heart_bpm {
        flags |= 8;
        put_u16(bytes, 32, value);
    }
    if let Some(value) = sample.cadence_tenths {
        flags |= 16;
        put_u16(bytes, 34, value);
    }
    if let Some(value) = sample.battery_percent {
        flags |= 32;
        bytes[36] = value;
    }
    if let Some(value) = sample.speed_mm_s {
        flags |= 64;
        put_u32(bytes, 40, value);
    }
    if let Some(value) = sample.power_watts {
        flags |= 128;
        put_u16(bytes, 38, value);
    }
    if let Some(value) = sample.gradient_tenths {
        flags |= 256;
        put_u16(bytes, 44, value as u16);
    }
    if let Some(value) = sample.altitude {
        put_u16(bytes, 46, value.0);
    }
    bytes[LAP_BYTE] = sample.lap.map_or(NO_LAP, |lap| lap as u8);
    put_u32(bytes, 16, flags);
}

fn decode_sample(bytes: &[u8]) -> Option<Sample> {
    let flags = get_u32(bytes, 16);
    if flags & !0x1fb != 0 {
        return None;
    }
    let battery = (flags & 32 != 0).then_some(bytes[36]);
    if battery.is_some_and(|value| value > 100) {
        return None;
    }
    Some(Sample {
        active_ms: get_u64(bytes, 0),
        utc_ms: (flags & 1 != 0).then(|| get_u64(bytes, 8)),
        location_e7: (flags & 2 != 0)
            .then(|| (get_u32(bytes, 20) as i32, get_u32(bytes, 24) as i32)),
        heart_bpm: (flags & 8 != 0).then(|| get_u16(bytes, 32)),
        cadence_tenths: (flags & 16 != 0).then(|| get_u16(bytes, 34)),
        battery_percent: battery,
        speed_mm_s: (flags & 64 != 0).then(|| get_u32(bytes, 40)),
        power_watts: (flags & 128 != 0).then(|| get_u16(bytes, 38)),
        gradient_tenths: (flags & 256 != 0).then(|| get_u16(bytes, 44) as i16),
        altitude: Altitude::from_code(get_u16(bytes, 46)),
        lap: LapStart::from_byte(bytes[LAP_BYTE]),
    })
}

/// A barometric altitude as the journal keeps it: FIT's `altitude` code,
/// (metres + 500) * 5, so 0.2 m steps from -500 m to about 12.6 km. Holding
/// the code itself means a sample encodes and decodes exactly, whoever made
/// it; 0xFFFF, which means none, cannot be held.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(target_os = "none"), derive(Hash))]
pub struct Altitude(u16);

impl Altitude {
    /// Sea level, `from_dm(0)`, as a constant.
    pub const ZERO: Self = Self(2500);

    /// The nearest step to `altitude_dm` decimetres, clamped to the range.
    pub fn from_dm(altitude_dm: i32) -> Self {
        Self(((altitude_dm.saturating_add(1)).div_euclid(2) + 2500).clamp(0, 0xfffe) as u16)
    }

    fn from_code(code: u16) -> Option<Self> {
        (code != 0xffff).then_some(Self(code))
    }

    /// In decimetres: even, as the steps are 0.2 m.
    pub fn dm(self) -> i32 {
        (i32::from(self.0) - 2500) * 2
    }

    pub fn fit(self) -> u16 {
        self.0
    }
}

pub fn transport_checksum(bytes: &[u8]) -> u32 {
    crc32(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(active_ms: u64) -> Sample {
        Sample {
            active_ms,
            utc_ms: Some(1_789_000_000_123),
            location_e7: Some((-333_646_900, -705_155_800)),
            battery_percent: Some(87),
            speed_mm_s: Some(12345),
            power_watts: Some(215),
            gradient_tenths: Some(-37),
            ..Sample::default()
        }
    }

    #[test]
    fn events_and_bounded_samples_round_trip() {
        let event = Entry::event(Kind::Pause, 4, 9, 12_345);
        let mut encoded = encode(&event);
        encoded.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
        assert_eq!(decode(&encoded), Some(event));

        let samples = [sample(1_000), sample(2_000), sample(3_000), sample(4_000)];
        let batch = Entry::batch(4, 10, &samples).unwrap();
        let mut encoded = encode(&batch);
        encoded.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
        assert_eq!(decode(&encoded), Some(batch));
        assert!(Entry::batch(1, 1, &[]).is_none());
    }

    fn committed(entry: &Entry) -> Slot {
        let mut slot = encode(entry);
        slot.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
        slot
    }

    #[test]
    fn lap_marks_round_trip_and_keep_the_ride_whole() {
        let marks = [
            Some(LapStart::Ride),
            Some(LapStart::Manual),
            Some(LapStart::Distance),
            Some(LapStart::Step),
        ];
        let samples = marks.map(|lap| Sample {
            lap,
            ..sample(1_000)
        });
        let entry = Entry::batch(2, 1, &samples).unwrap();
        let slot = committed(&entry);
        assert_eq!(decode(&slot), Some(entry));

        let ride = [
            committed(&Entry::event(Kind::Start, 2, 0, 0)),
            slot,
            committed(&Entry::event(Kind::Finish, 2, 2, 1_000)),
        ];
        let mut scan = Scanner::default();
        for (index, slot) in ride.iter().enumerate() {
            scan.accept_slot(index, &slot.0);
        }
        let catalog = scan.catalog();
        assert_eq!((catalog.invalid_slots, catalog.completed), (0, 1));
        assert!(!catalog.summaries[0].unwrap().gap);
    }

    #[test]
    fn the_position_mark_round_trips_and_later_values_read_as_none() {
        let marked = Sample {
            lap: Some(LapStart::Position),
            ..sample(1_000)
        };
        let slot = committed(&Entry::batch(2, 1, &[marked]).unwrap());
        assert_eq!(slot.0[32 + 37], 5);
        assert_eq!(
            decode(&slot).unwrap().samples[0].lap,
            Some(LapStart::Position)
        );
        for byte in 6..=254 {
            assert_eq!(LapStart::from_byte(byte), None, "{byte}");
        }
    }

    #[test]
    fn an_unmarked_or_reserved_lap_byte_reads_as_none() {
        let entry = Entry::batch(1, 1, &[sample(1_000)]).unwrap();
        let mut slot = committed(&entry);
        assert_eq!(slot.0[HEADER_SIZE + LAP_BYTE], 0xff);
        assert_eq!(decode(&slot).unwrap().samples[0].lap, None);
        slot.0[HEADER_SIZE + LAP_BYTE] = 0x42;
        let mut checked = slot.clone();
        checked.0[28..32].fill(0);
        put_u32(&mut slot.0, 28, crc32(&checked.0[..COMMIT_OFFSET]));
        let read = decode(&slot).unwrap();
        assert_eq!(read.samples[0].lap, None);
        assert_eq!(read.samples[0].power_watts, Some(215));
    }

    #[test]
    fn altitude_round_trips_in_its_sample_bytes() {
        let mut sample = sample(1_000);
        sample.altitude = Some(Altitude::from_dm(1_234));
        let encoded = encode(&Entry::batch(1, 1, &[sample]).unwrap());
        assert_eq!(get_u16(&encoded.0, HEADER_SIZE + 46), 3_117);
        let mut committed = encoded.clone();
        committed.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
        let back = decode(&committed).unwrap();
        assert_eq!(back.samples[0].altitude.map(Altitude::dm), Some(1_234));
        assert_eq!(Altitude::from_dm(1_235).dm(), 1_236);
        assert_eq!(Altitude::from_dm(-5_000).dm(), -5_000);
        assert_eq!(Altitude::from_dm(-9_000).dm(), -5_000);
        assert_eq!(Altitude::from_dm(i32::MAX).fit(), 0xfffe);
        assert_eq!(Altitude::from_dm(i32::MIN).fit(), 0);
        for dm in [-9_000, -5_001, 0, 1, 1_235, 126_000, i32::MAX] {
            let mut odd = sample;
            odd.altitude = Some(Altitude::from_dm(dm));
            let mut slot = encode(&Entry::batch(1, 1, &[odd]).unwrap());
            slot.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
            assert_eq!(decode(&slot).unwrap().samples[0], odd, "{dm}");
        }

        let mut none = committed.clone();
        none.0[HEADER_SIZE + 46..HEADER_SIZE + 48].fill(0xff);
        assert_eq!(
            decode_sample(&none.0[HEADER_SIZE..]).unwrap().altitude,
            None
        );
    }

    #[test]
    fn torn_corrupt_unknown_and_malformed_records_are_occupied_invalid() {
        let entry = Entry::event(Kind::Start, 1, 0, 0);
        let valid = encode(&entry);
        assert_eq!(decode(&valid), None);
        for offset in [0, 4, 5, 6, 7, 12, 28, 100, COMMIT_OFFSET] {
            let mut damaged = valid.clone();
            damaged.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
            damaged.0[offset] ^= 1;
            assert_eq!(decode(&damaged), None, "offset {offset}");
            assert!(!erased(&damaged.0));
        }

        let committed = commit_word();
        for prefix in 0..=3 {
            let mut torn = valid.clone();
            torn.0[COMMIT_OFFSET..COMMIT_OFFSET + prefix].copy_from_slice(&committed.0[..prefix]);
            assert_eq!(decode(&torn), None, "commit prefix {prefix}");
        }
        for prefix in [1, 31, 127, COMMIT_OFFSET - 1] {
            let mut torn = Slot([0xff; SLOT_SIZE]);
            torn.0[..prefix].copy_from_slice(&valid.0[..prefix]);
            assert_eq!(decode(&torn), None, "body prefix {prefix}");
        }
    }

    #[test]
    fn scanner_preserves_finished_and_recovers_last_committed_duration() {
        let mut sector = Sector([0xff; SECTOR_SIZE]);
        let entries = [
            Entry::event(Kind::Start, 1, 0, 0),
            Entry::event(Kind::Finish, 1, 1, 8_000),
            Entry::event(Kind::Start, 2, 0, 0),
            Entry::batch(2, 1, &[sample(1_000), sample(2_000)]).unwrap(),
        ];
        for (index, entry) in entries.iter().enumerate() {
            let mut slot = encode(entry);
            slot.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
            sector.0[index * SLOT_SIZE..][..SLOT_SIZE].copy_from_slice(&slot.0);
        }
        sector.0[4 * SLOT_SIZE] = 0;
        let mut scan = Scanner::over(SECTORS);
        scan.accept(&sector);
        for _ in 1..SECTORS {
            scan.accept(&Sector([0xff; SECTOR_SIZE]));
        }
        let catalog = scan.finish().unwrap();
        assert_eq!(catalog.completed, 1);
        assert_eq!(catalog.next_slot, 5);
        assert_eq!(catalog.invalid_slots, 1);
        assert_eq!(catalog.recovery.unwrap().active_ms, 2_000);
        assert!(catalog.recovery.unwrap().gap);
    }

    #[test]
    fn scanner_does_not_call_an_interrupted_ride_completed() {
        let mut sector = Sector([0xff; SECTOR_SIZE]);
        for index in 0..2 {
            let mut slot = encode(&Entry::event(Kind::Start, index + 1, 0, 0));
            slot.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
            sector.0[index as usize * SLOT_SIZE..][..SLOT_SIZE].copy_from_slice(&slot.0);
        }
        let mut scan = Scanner::over(SECTORS);
        scan.accept(&sector);
        for _ in 1..SECTORS {
            scan.accept(&Sector([0xff; SECTOR_SIZE]));
        }
        let catalog = scan.finish().unwrap();
        assert_eq!(catalog.completed, 0);
        assert_eq!(catalog.recovery.unwrap().ride_id, 2);
    }

    #[test]
    fn history_is_empty_or_keeps_four_latest_complete_summaries() {
        let mut empty = Scanner::over(SECTORS);
        for _ in 0..SECTORS {
            empty.accept(&Sector([0xff; SECTOR_SIZE]));
        }
        assert_eq!(empty.finish().unwrap().summary_count, 0);

        let mut sector = Sector([0xff; SECTOR_SIZE]);
        let mut index = 0;
        for ride_id in 1..=5 {
            let mut value = sample(60_000 + u64::from(ride_id) * 1_000);
            value.utc_ms = Some(1_789_000_000_000 + u64::from(ride_id));
            value.location_e7 = (ride_id == 5).then_some((-333_646_900, -705_155_800));
            value.heart_bpm = (ride_id == 5).then_some(72);
            value.cadence_tenths = (ride_id == 5).then_some(615);
            let entries = [
                Entry::event(Kind::Start, ride_id, 0, 0),
                Entry::batch(ride_id, 1, &[value]).unwrap(),
                Entry::event(
                    if ride_id == 4 {
                        Kind::Recovered
                    } else {
                        Kind::Finish
                    },
                    ride_id,
                    2,
                    value.active_ms,
                ),
            ];
            for entry in entries {
                let mut slot = encode(&entry);
                slot.0[COMMIT_OFFSET..].copy_from_slice(&commit_word().0);
                sector.0[index * SLOT_SIZE..][..SLOT_SIZE].copy_from_slice(&slot.0);
                index += 1;
            }
        }
        sector.0[index * SLOT_SIZE] = 0;
        let mut scan = Scanner::over(SECTORS);
        scan.accept(&sector);
        for _ in 1..SECTORS {
            scan.accept(&Sector([0xff; SECTOR_SIZE]));
        }
        let catalog = scan.finish().unwrap();
        assert_eq!(catalog.completed, 5);
        assert_eq!(catalog.invalid_slots, 1);
        assert_eq!(catalog.summary_count, 4);
        assert_eq!(catalog.summaries[0].unwrap().ride_id, 2);
        assert!(catalog.summaries[2].unwrap().recovered);
        let live = catalog.summaries[3].unwrap();
        // One sample 65 s in: the first covers at most a second at 12.3 m/s.
        assert_eq!(live.distance_mm, Some(12_345));
        assert_eq!(live.gps_samples, 1);
        assert_eq!(live.heart_average, Some(72));
        assert_eq!(live.cadence_average, Some(615));
        assert_eq!(live.first_utc_ms, Some(1_789_000_000_005));
    }

    #[test]
    fn a_ride_adds_up_its_recorded_speed_wheel_or_gps() {
        let at = |active_ms: u64, speed: Option<u32>| Sample {
            active_ms,
            speed_mm_s: speed,
            ..Sample::default()
        };
        let mut summary = Summary::started(1);
        // No speed yet: no distance, not zero.
        summary.add_sample(at(1_000, None));
        assert_eq!(summary.distance_mm, None);
        // 1 s steps at 10 m/s, a stop, then 1 s at 5 m/s.
        for second in 2..=4 {
            summary.add_sample(at(second * 1_000, Some(10_000)));
        }
        summary.add_sample(at(5_000, Some(0)));
        summary.add_sample(at(6_000, Some(5_000)));
        assert_eq!(summary.distance_mm, Some(35_000));
        // A hole in the log is ridden for the replay's longest step only.
        summary.add_sample(at(106_000, Some(10_000)));
        assert_eq!(summary.distance_mm, Some(65_000));
        summary.finish(Kind::Finish, 106_000, false);
        assert_eq!(summary.distance_mm, Some(65_000));
        // It survives a checkpoint and keeps adding.
        let mut bytes = [0; Summary::ENCODED];
        summary.encode(&mut bytes);
        let mut summary = Summary::decode(&bytes).unwrap();
        summary.add_sample(at(107_000, Some(10_000)));
        assert_eq!(summary.distance_mm, Some(75_000));
    }

    #[test]
    fn occupied_final_slot_is_reported_at_the_exact_capacity_boundary() {
        let mut scan = Scanner::over(SECTORS);
        for sector_index in 0..SECTORS {
            let mut sector = Sector([0xff; SECTOR_SIZE]);
            if sector_index == SECTORS - 1 {
                sector.0[(SLOTS_PER_SECTOR - 1) * SLOT_SIZE] = 0;
            }
            scan.accept(&sector);
        }
        let catalog = scan.finish().unwrap();
        assert_eq!(catalog.next_slot, SLOTS);
        assert_eq!(catalog.invalid_slots, 1);
    }

    #[test]
    fn accepted_pause_boundary_does_not_include_later_service_time() {
        assert_eq!(active_at(4_000, 10_000, Some(10_999), 11_001), 4_999);
        assert_eq!(active_at(4_000, 10_000, None, 11_001), 5_001);
        assert_eq!(active_at(4_000, 12_000, Some(10_999), 11_001), 4_000);
    }
}
