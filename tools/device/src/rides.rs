//! The ride journals behind `rides/` and `internal/rides/` in `cargo dev files`.
//!
//! An export reads a journal's immutable slot prefix into `ride-slots.bin`
//! and decodes it ride by ride into JSON and GPX files and a manifest. The
//! internal journal is read a slot at a time over the line console
//! (`EXPORT SLOT n`, each CRC checked). The MMC ride log is read in batches
//! through the transfer session (`RIDES_READ`): an invalid sector container
//! is exported as a zero slot, listed in the manifest, and its raw sector
//! kept for diagnosis.
//!
//! A clear first proves the device still holds exactly what a named export
//! holds: [`VerifiedExport`] is the only way to name the prefix to clear, and
//! it exists only after the export's files matched its manifest and the
//! device's slots matched the export, on one console session.

use std::fs::File;
use std::io::{BufWriter, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::console::{Console, REPLY_SECONDS, Reply, fields};
use crate::layout::hex;
use crate::transfer::{self, Link, Op, Session, u32_at};

const VERSION: u8 = 2;
const SLOT_SIZE: usize = 256;
const COMMIT: u32 = 0x434F_4D54;
const MAX_SLOTS: u64 = 4096;
/// Bulk record 0 follows the log's superblocks and checkpoints in its volume.
const BULK_LOG_DATA: u64 = 16;
/// The length `RIDES_READ` gives a sector with no valid record of the epoch.
const RIDES_NONE: u16 = u16::MAX;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Medium {
    /// The journal in the internal flash, used while the MMC has no ride log.
    Internal,
    /// The RIDES volume's log on the MMC.
    Bulk,
}

impl Medium {
    pub fn name(self) -> &'static str {
        match self {
            Medium::Internal => "internal",
            Medium::Bulk => "bulk",
        }
    }

    fn export(self) -> &'static str {
        match self {
            Medium::Internal => "EXPORT",
            Medium::Bulk => "EXPORT BULK",
        }
    }
}

fn ok(console: &mut Console, command: &str) -> Result<Reply> {
    let reply = console.command(command, REPLY_SECONDS)?;
    if reply.status != "OK" {
        return Err(format!("{command}: {} {}", reply.status, reply.data));
    }
    Ok(reply)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    upper_bound: u64,
    status: String,
    bulk: Option<Bulk>,
}

#[derive(Clone, Debug, PartialEq)]
struct Bulk {
    store: u64,
    generation: u64,
    capacity: u64,
}

impl Info {
    pub fn json(&self) -> Value {
        let mut info = json!({
            "version": VERSION,
            "slot_size": SLOT_SIZE,
            "upper_bound": self.upper_bound,
            "status": self.status,
        });
        if let Some(bulk) = &self.bulk {
            info["medium"] = json!("bulk");
            info["store_id"] = json!(format!("{:016x}", bulk.store));
            info["generation"] = json!(bulk.generation);
            info["capacity"] = json!(bulk.capacity);
        }
        info
    }
}

pub fn info(console: &mut Console, medium: Medium) -> Result<Info> {
    let reply = ok(console, &format!("{} INFO", medium.export()))?;
    let parts: Vec<&str> = reply.data.split_whitespace().collect();
    let expected = if medium == Medium::Bulk { 8 } else { 5 };
    let malformed = || format!("malformed export info: {}", reply.data);
    if parts.len() != expected || parts[0] != "INFO" {
        return Err(malformed());
    }
    let number = |at: usize| parts[at].parse::<u64>().map_err(|_| malformed());
    let (version, slot_size, upper) = (number(1)?, number(2)?, number(3)?);
    let bulk = match medium {
        Medium::Internal => None,
        Medium::Bulk => Some(Bulk {
            store: u64::from_str_radix(parts[5], 16).map_err(|_| malformed())?,
            generation: number(6)?,
            capacity: number(7)?,
        }),
    };
    let limit = bulk.as_ref().map_or(MAX_SLOTS, |bulk| bulk.capacity);
    if version != u64::from(VERSION) || slot_size != SLOT_SIZE as u64 || upper > limit {
        return Err(format!(
            "unsupported or out-of-bounds export info: {}",
            reply.data
        ));
    }
    Ok(Info {
        upper_bound: upper,
        status: parts[4].to_owned(),
        bulk,
    })
}

fn read_internal_slot(console: &mut Console, index: u64) -> Result<Vec<u8>> {
    let reply = ok(console, &format!("EXPORT SLOT {index}"))?;
    let parts: Vec<&str> = reply.data.split_whitespace().collect();
    if parts.len() != 4 || parts[0] != "SLOT" || parts[1] != index.to_string() {
        return Err(format!("wrong slot response to SLOT {index}"));
    }
    let data = decode_hex(parts[3]).ok_or("malformed slot response")?;
    let crc = u32::from_str_radix(parts[2], 16).map_err(|_| "malformed slot response")?;
    if data.len() != SLOT_SIZE || crc32fast::hash(&data) != crc {
        return Err(format!("short or corrupt slot {index}"));
    }
    Ok(data)
}

/// Hand `each` every slot of the prefix `info` bounds, in order, with whether
/// its container held a valid record; an invalid one is a zero slot.
fn each_slot(
    console: &mut Console,
    info: &Info,
    mut each: impl FnMut(u64, &[u8], bool) -> Result<()>,
) -> Result<()> {
    let Some(bulk) = &info.bulk else {
        for index in 0..info.upper_bound {
            each(index, &read_internal_slot(console, index)?, true)?;
        }
        return Ok(());
    };
    transfer::with(console.transfer()?, |session| {
        read_log(session, bulk.store, info.upper_bound, each)
    })?;
    Ok(())
}

/// The MMC ride log's records `0..upper` of epoch `store`, in batches; a
/// record that is not one whole slot is an invalid container.
pub fn read_log<L: Link>(
    session: &mut Session<L>,
    store: u64,
    upper: u64,
    mut each: impl FnMut(u64, &[u8], bool) -> Result<()>,
) -> Result<()> {
    let (zero, mut index) = ([0u8; SLOT_SIZE], 0u64);
    while index < upper {
        let wanted = u32::try_from(upper - index).unwrap_or(u32::MAX);
        let answer = session.call(Op::RidesRead, index, wanted, &store.to_le_bytes(), &[])?;
        let next = index + u64::from(answer.count);
        if answer.count == 0 || answer.arg != next || next > upper {
            return Err(format!(
                "RidesRead from {index} answered {} records ending at {}",
                answer.count, answer.arg
            ));
        }
        let (data, mut at) = (&answer.data, 0usize);
        for record in index..next {
            let length = data
                .get(at..at + 2)
                .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
                .ok_or("a RidesRead reply ended early")?;
            at += 2;
            if length == RIDES_NONE {
                each(record, &zero, false)?;
                continue;
            }
            let payload = data
                .get(at..at + usize::from(length))
                .ok_or("a RidesRead reply ended early")?;
            at += payload.len();
            if payload.len() == SLOT_SIZE {
                each(record, payload, true)?;
            } else {
                each(record, &zero, false)?;
            }
        }
        index = next;
    }
    Ok(())
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

/// Owned MMC sector of bulk record 0: the RIDES volume's start plus the log metadata.
fn bulk_data_start(console: &mut Console) -> Result<u64> {
    let reply = ok(console, "VOLUME STATUS")?;
    let found = reply.fields();
    if found.get("layout").map(String::as_str) != Some("volumes") {
        return Err(format!("no RIDES volume: {}", reply.data));
    }
    let start = found
        .get("rides")
        .and_then(|rides| rides.split('+').next()?.parse::<u64>().ok())
        .ok_or_else(|| format!("no RIDES volume: {}", reply.data))?;
    Ok(start + BULK_LOG_DATA)
}

fn read_owned_sector(console: &mut Console, sector: u64) -> Result<Vec<u8>> {
    let mut data = Vec::with_capacity(512);
    for offset in [0, 256] {
        let reply = ok(console, &format!("MMC OWNED READ {sector} {offset} 256"))?;
        let found = reply.fields();
        let chunk = found.get("data").and_then(|text| decode_hex(text));
        let crc = found
            .get("crc32")
            .and_then(|text| u32::from_str_radix(text, 16).ok());
        match (chunk, crc) {
            (Some(chunk), Some(crc))
                if chunk.len() == 256
                    && crc32fast::hash(&chunk) == crc
                    && found.get("sector") == Some(&sector.to_string()) =>
            {
                data.extend_from_slice(&chunk);
            }
            _ => return Err(format!("short or corrupt owned sector {sector}")),
        }
    }
    Ok(data)
}

const LAP_STARTS: [&str; 6] = [
    "ride",
    "manual",
    "distance",
    "step",
    "distance_step",
    "position",
];

#[derive(Clone, Debug, Default, PartialEq)]
struct Sample {
    active_ms: u64,
    utc_ms: Option<u64>,
    utc_derived: bool,
    latitude_e7: Option<i32>,
    longitude_e7: Option<i32>,
    heart_bpm: Option<u16>,
    cadence_tenths: Option<u16>,
    speed_mm_s: Option<u32>,
    power_watts: Option<u16>,
    gradient_tenths: Option<i16>,
    battery_percent: Option<u8>,
    altitude_m: Option<f64>,
    lap: Option<&'static str>,
}

impl Sample {
    fn json(&self) -> Value {
        let mut sample = json!({
            "active_ms": self.active_ms,
            "utc_ms": self.utc_ms,
            "latitude_e7": self.latitude_e7,
            "longitude_e7": self.longitude_e7,
            "heart_bpm": self.heart_bpm,
            "cadence_tenths": self.cadence_tenths,
            "speed_mm_s": self.speed_mm_s,
            "power_watts": self.power_watts,
            "gradient_tenths": self.gradient_tenths,
            "battery_percent": self.battery_percent,
            "altitude_m": self.altitude_m,
            "lap": self.lap,
        });
        if self.utc_derived {
            sample["utc_derived"] = json!(true);
        }
        sample
    }

    fn location(&self) -> Option<(f64, f64)> {
        let (lat, lon) = (
            f64::from(self.latitude_e7?) / 1e7,
            f64::from(self.longitude_e7?) / 1e7,
        );
        ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon))
    }
}

struct Entry {
    kind: u8,
    ride_id: u32,
    sequence: u32,
    active_ms: u64,
    samples: Vec<Sample>,
}

fn le16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn le64(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

/// One slot: None when erased, Err when it is not a valid record.
fn decode_slot(data: &[u8]) -> std::result::Result<Option<Entry>, ()> {
    if data.len() != SLOT_SIZE || data.iter().all(|&b| b == 0xff) {
        return Ok(None);
    }
    let count = usize::from(data[6]);
    if &data[..4] != b"RIDE"
        || data[4] != VERSION
        || !(1..8).contains(&data[5])
        || data[7] != 2
        || count > 4
        || usize::from(le16(data, 24)) != count * 48
        || data[26..28] != [0, 0]
        || u32_at(data, 252) != COMMIT
    {
        return Err(());
    }
    let mut checked = data[..252].to_vec();
    checked[28..32].fill(0);
    if crc32fast::hash(&checked) != u32_at(data, 28) || (data[5] == 2) != (count > 0) {
        return Err(());
    }
    let mut samples = Vec::with_capacity(count);
    for index in 0..count {
        let value = &data[32 + index * 48..80 + index * 48];
        let flags = u32_at(value, 16);
        if flags & !0x1FB != 0 {
            return Err(());
        }
        let has = |bit: u32| flags & bit != 0;
        let battery = has(32).then_some(value[36]);
        if battery.is_some_and(|battery| battery > 100) {
            return Err(());
        }
        let altitude = le16(value, 46);
        samples.push(Sample {
            active_ms: le64(value, 0),
            utc_ms: has(1).then(|| le64(value, 8)),
            utc_derived: false,
            latitude_e7: has(2).then(|| u32_at(value, 20) as i32),
            longitude_e7: has(2).then(|| u32_at(value, 24) as i32),
            heart_bpm: has(8).then(|| le16(value, 32)),
            cadence_tenths: has(16).then(|| le16(value, 34)),
            speed_mm_s: has(64).then(|| u32_at(value, 40)),
            power_watts: has(128).then(|| le16(value, 38)),
            gradient_tenths: has(256).then(|| le16(value, 44) as i16),
            battery_percent: battery,
            // FIT's encoding: (metres + 500) * 5, 0xFFFF for none.
            altitude_m: (altitude != 0xFFFF)
                .then(|| (f64::from(altitude) / 5.0 - 500.0) * 10.0)
                .map(|tenths| tenths.round() / 10.0),
            lap: LAP_STARTS.get(usize::from(value[37])).copied(),
        });
    }
    let active_ms = le64(data, 16);
    if samples
        .last()
        .is_some_and(|last| last.active_ms != active_ms)
    {
        return Err(());
    }
    Ok(Some(Entry {
        kind: data[5],
        ride_id: u32_at(data, 8),
        sequence: u32_at(data, 12),
        active_ms,
        samples,
    }))
}

struct Ride {
    ride_id: u32,
    start_slot: usize,
    end_slot: Option<usize>,
    terminal: &'static str,
    gap: bool,
    records: Vec<usize>,
    samples: Vec<Sample>,
    /// Indices into `samples`, one list per GPX track segment.
    segments: Vec<Vec<usize>>,
    next_sequence: u32,
    active_ms: u64,
    last_utc: Option<u64>,
    /// Samples without UTC since this running stretch began, dated once one has it.
    untimed: Option<Vec<usize>>,
    start_identity: String,
}

impl Ride {
    /// A pause, gap or reboot: active time stops advancing with the clock.
    fn new_run(&mut self) {
        self.untimed = Some(Vec::new());
    }

    fn break_segment(&mut self) {
        if self
            .segments
            .last()
            .is_some_and(|segment| !segment.is_empty())
        {
            self.segments.push(Vec::new());
        }
    }

    fn gap(&mut self) {
        self.gap = true;
        self.break_segment();
        self.new_run();
    }

    /// Date untimed samples that precede the first UTC sample of their running
    /// stretch: without pause, gap or reboot between them, active time and UTC
    /// advance together, so the anchor dates them exactly to the device clock.
    fn date_run(&mut self, anchor: usize) {
        let (anchor_active, anchor_utc) = (
            self.samples[anchor].active_ms,
            self.samples[anchor].utc_ms.unwrap(),
        );
        for index in self.untimed.take().unwrap_or_default() {
            let sample = &mut self.samples[index];
            if sample.active_ms <= anchor_active && anchor_utc + sample.active_ms >= anchor_active {
                sample.utc_ms = Some(anchor_utc + sample.active_ms - anchor_active);
                sample.utc_derived = true;
            }
        }
    }

    fn add(&mut self, sample: Sample) {
        let index = self.samples.len();
        let timed = sample.utc_ms.is_some();
        self.samples.push(sample);
        if self.untimed.is_some() {
            if timed {
                self.date_run(index);
            } else {
                self.untimed.as_mut().unwrap().push(index);
            }
        }
        let sample = &self.samples[index];
        let missing = sample.latitude_e7.is_none();
        let invalid = !missing && sample.location().is_none();
        let backwards =
            matches!((sample.utc_ms, self.last_utc), (Some(utc), Some(last)) if utc < last);
        if let Some(utc) = sample.utc_ms {
            self.last_utc = Some(utc);
        }
        if missing || invalid || backwards {
            self.break_segment();
            if missing || invalid {
                return;
            }
        }
        self.segments.last_mut().unwrap().push(index);
    }

    fn laps(&self) -> Value {
        if self.samples.iter().all(|sample| sample.lap.is_none()) {
            return Value::Null;
        }
        let starts =
            self.samples.iter().enumerate().filter(|(index, sample)| {
                *index == 0 || !matches!(sample.lap, None | Some("ride"))
            });
        Value::Array(
            starts
                .enumerate()
                .map(|(number, (index, sample))| {
                    json!({
                        "lap": number + 1,
                        "started_by": if index == 0 { "ride" } else { sample.lap.unwrap() },
                        "sample": index,
                        "active_ms": sample.active_ms,
                        "utc_ms": sample.utc_ms,
                        "latitude_e7": sample.latitude_e7,
                        "longitude_e7": sample.longitude_e7,
                    })
                })
                .collect(),
        )
    }

    fn json(&self) -> Value {
        json!({
            "ride_id": self.ride_id,
            "start_slot": self.start_slot,
            "end_slot": self.end_slot,
            "terminal": self.terminal,
            "gap": self.gap,
            "records": self.records,
            "samples": self.samples.iter().map(Sample::json).collect::<Vec<_>>(),
            "next_sequence": self.next_sequence,
            "active_ms": self.active_ms,
            "laps": self.laps(),
        })
    }
}

/// Decodes slots in order and hands over each ride once it ends; only the
/// ride being decoded is held, so memory follows the longest ride.
#[derive(Default)]
struct Decoder {
    current: Option<Ride>,
    seen: std::collections::BTreeSet<u32>,
    invalid: Vec<usize>,
}

impl Decoder {
    fn slot(&mut self, index: usize, raw: &[u8]) -> Result<Option<Ride>> {
        let entry = match decode_slot(raw) {
            Ok(Some(entry)) => entry,
            outcome => {
                if outcome.is_err() {
                    self.invalid.push(index);
                }
                if let Some(ride) = &mut self.current {
                    ride.gap = true;
                    ride.segments.push(Vec::new());
                    ride.new_run();
                }
                return Ok(None);
            }
        };
        if entry.kind == 1 {
            if !self.seen.insert(entry.ride_id) {
                return Err(format!("duplicate ride id {}", entry.ride_id));
            }
            let mut ride = Ride {
                ride_id: entry.ride_id,
                start_slot: index,
                end_slot: None,
                terminal: "interrupted",
                gap: false,
                records: vec![index],
                samples: Vec::new(),
                segments: vec![Vec::new()],
                next_sequence: entry.sequence + 1,
                active_ms: 0,
                last_utc: None,
                untimed: None,
                start_identity: hex(&Sha256::digest(raw)),
            };
            ride.new_run();
            return Ok(self.current.replace(ride).map(|mut ended| {
                ended.gap = true;
                ended
            }));
        }
        let Some(ride) = &mut self.current else {
            return Ok(None);
        };
        if entry.ride_id != ride.ride_id {
            ride.gap();
            return Ok(None);
        }
        ride.records.push(index);
        if entry.sequence != ride.next_sequence {
            ride.gap();
            if entry.sequence < ride.next_sequence {
                return Ok(None);
            }
        }
        ride.next_sequence = entry.sequence + 1;
        ride.active_ms = entry.active_ms;
        match entry.kind {
            2 => entry
                .samples
                .into_iter()
                .for_each(|sample| ride.add(sample)),
            3 | 4 => {
                ride.break_segment();
                ride.new_run();
            }
            5..=7 => {
                ride.terminal = ["saved", "recovered", "full"][usize::from(entry.kind - 5)];
                ride.end_slot = Some(index);
                return Ok(self.current.take());
            }
            _ => {}
        }
        Ok(None)
    }

    fn finish(&mut self) -> Option<Ride> {
        self.current.take().map(|mut ride| {
            ride.gap = true;
            ride
        })
    }
}

fn gpx_time(utc_ms: u64) -> String {
    let (seconds, millis) = (utc_ms / 1000, utc_ms % 1000);
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

fn gpx(ride: &Ride) -> std::result::Result<String, &'static str> {
    // Year 9999 ends in 253402300800 s: later stamps are outside GPX's xsd:dateTime here.
    let representable = |utc: Option<u64>| utc.is_none_or(|utc| utc < 253_402_300_800_000);
    let segments: Vec<&Vec<usize>> = ride.segments.iter().filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Err("no valid location samples");
    }
    if segments
        .iter()
        .flat_map(|segment| segment.iter())
        .any(|&index| !representable(ride.samples[index].utc_ms))
    {
        return Err("UTC timestamp outside GPX host range");
    }
    let mut out = String::from(
        "<?xml version='1.0' encoding='utf-8'?>\n<gpx xmlns=\"http://www.topografix.com/GPX/1/1\" version=\"1.1\" creator=\"cycling\">",
    );
    if let Value::Array(laps) = ride.laps() {
        for lap in laps.iter().skip(1) {
            let (Some(lat), Some(lon)) =
                (lap["latitude_e7"].as_i64(), lap["longitude_e7"].as_i64())
            else {
                continue;
            };
            let (lat, lon) = (lat as f64 / 1e7, lon as f64 / 1e7);
            if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                continue;
            }
            out += &format!("<wpt lat=\"{lat:.7}\" lon=\"{lon:.7}\">");
            if let Some(utc) = lap["utc_ms"]
                .as_u64()
                .filter(|&utc| representable(Some(utc)))
            {
                out += &format!("<time>{}</time>", gpx_time(utc));
            }
            out += &format!(
                "<name>LAP {}</name><type>{}</type></wpt>",
                lap["lap"],
                lap["started_by"].as_str().unwrap_or("")
            );
        }
    }
    out += &format!("<trk><name>Ride {}</name>", ride.ride_id);
    let mut points = 0;
    for segment in segments {
        out += "<trkseg>";
        for &index in segment {
            let sample = &ride.samples[index];
            let Some((lat, mut lon)) = sample.location() else {
                continue;
            };
            if lon == 180.0 {
                lon = -180.0;
            }
            out += &format!("<trkpt lat=\"{lat:.7}\" lon=\"{lon:.7}\">");
            if let Some(altitude) = sample.altitude_m {
                out += &format!("<ele>{altitude:.1}</ele>");
            }
            if let Some(utc) = sample.utc_ms {
                out += &format!("<time>{}</time>", gpx_time(utc));
            }
            out += "</trkpt>";
            points += 1;
        }
        out += "</trkseg>";
    }
    if points == 0 {
        return Err("no valid location samples");
    }
    out += "</trk></gpx>";
    Ok(out)
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap() + "\n").map_err(io(path))
}

fn write_exports(output: &Path, raw: &Path, header: Value) -> Result<Value> {
    let mut file = File::open(raw).map_err(io(raw))?;
    let mut digest = Sha256::new();
    let mut decoder = Decoder::default();
    let mut rides = Vec::new();
    let mut write = |ride: Ride| -> Result<()> {
        write_json(
            &output.join(format!("ride-{}.json", ride.ride_id)),
            &ride.json(),
        )?;
        let gpx_name = format!("ride-{}.gpx", ride.ride_id);
        let (gpx_file, gpx_error) = match gpx(&ride) {
            Ok(text) => {
                let path = output.join(&gpx_name);
                std::fs::write(&path, text).map_err(io(&path))?;
                (Some(gpx_name), None)
            }
            Err(why) => (None, Some(why)),
        };
        rides.push(json!({
            "ride_id": ride.ride_id,
            "terminal": ride.terminal,
            "samples": ride.samples.len(),
            "gpx": gpx_file,
            "gpx_error": gpx_error,
            "start_identity": ride.start_identity,
        }));
        Ok(())
    };
    let mut slot = vec![0u8; SLOT_SIZE];
    let mut index = 0;
    loop {
        match file.read_exact(&mut slot) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(io(raw)(error)),
        }
        digest.update(&slot);
        if let Some(ride) = decoder.slot(index, &slot)? {
            write(ride)?;
        }
        index += 1;
    }
    if let Some(ride) = decoder.finish() {
        write(ride)?;
    }
    let mut manifest = header;
    manifest["raw_file"] = json!(raw.file_name().unwrap().to_string_lossy());
    manifest["raw_sha256"] = json!(hex(&digest.finalize()));
    manifest["invalid_slots"] = json!(decoder.invalid);
    let count = rides.len();
    manifest["rides"] = Value::Array(rides);
    let partial = output.join("manifest.json.partial");
    write_json(&partial, &manifest)?;
    std::fs::rename(&partial, output.join("manifest.json")).map_err(io(output))?;
    manifest["ride_count"] = json!(count);
    Ok(manifest)
}

pub fn export(console: &mut Console, output: &Path, medium: Medium) -> Result<Value> {
    let metadata = info(console, medium)?;
    let partial = output.join("ride-slots.bin.partial");
    let mut raw = BufWriter::new(File::create(&partial).map_err(io(&partial))?);
    let mut invalid_containers = Vec::new();
    let started = Instant::now();
    each_slot(console, &metadata, |index, slot, valid| {
        if !valid {
            invalid_containers.push(index);
        }
        raw.write_all(slot).map_err(io(&partial))?;
        if index % 256 == 255 {
            eprint!(
                "\rslot {}/{} in {:.0} s",
                index + 1,
                metadata.upper_bound,
                started.elapsed().as_secs_f64()
            );
        }
        Ok(())
    })?;
    raw.flush().map_err(io(&partial))?;
    drop(raw);
    if metadata.upper_bound >= 256 {
        eprintln!();
    }
    let mut header = metadata.json();
    if medium == Medium::Bulk {
        let start = bulk_data_start(console)?;
        let mut sectors = Vec::new();
        for &index in &invalid_containers {
            let sector = start + index;
            let bytes = read_owned_sector(console, sector)?;
            let name = format!("invalid-sector-{sector}.bin");
            let path = output.join(&name);
            std::fs::write(&path, &bytes).map_err(io(&path))?;
            sectors.push(json!({"index": index, "sector": sector, "file": name, "sha256": hex(&Sha256::digest(&bytes))}));
        }
        header["invalid_containers"] = json!(invalid_containers);
        header["invalid_sectors"] = Value::Array(sectors);
        header["data_start"] = json!(start);
    }
    if info(console, medium)? != metadata {
        return Err("the ride prefix changed during the export".into());
    }
    let canonical = output.join("ride-slots.bin");
    std::fs::rename(&partial, &canonical).map_err(io(&canonical))?;
    write_exports(output, &canonical, header)
}

fn file_sha256(path: &Path, size: u64) -> Result<Option<String>> {
    let mut file = File::open(path).map_err(io(path))?;
    if file.metadata().map_err(io(path))?.len() != size {
        return Ok(None);
    }
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer).map_err(io(path))?;
        if read == 0 {
            return Ok(Some(hex(&digest.finalize())));
        }
        digest.update(&buffer[..read]);
    }
}

/// An export whose files match its manifest; what the device must still hold to be cleared.
pub struct ExportOnDisk {
    directory: PathBuf,
    manifest: Value,
    medium: Medium,
    upper_bound: u64,
    raw_sha256: String,
}

impl ExportOnDisk {
    pub fn medium(&self) -> Medium {
        self.medium
    }

    pub fn read(directory: &Path) -> Result<ExportOnDisk> {
        let path = directory.join("manifest.json");
        let manifest: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).map_err(io(&path))?)
                .map_err(|error| format!("{}: {error}", path.display()))?;
        let medium = if manifest["medium"] == "bulk" {
            Medium::Bulk
        } else {
            Medium::Internal
        };
        let limit = match medium {
            Medium::Bulk => manifest["capacity"].as_u64().unwrap_or(0),
            Medium::Internal => MAX_SLOTS,
        };
        let upper_bound = manifest["upper_bound"].as_u64().unwrap_or(u64::MAX);
        if manifest["slot_size"] != SLOT_SIZE || upper_bound > limit {
            return Err("unsupported export bounds".into());
        }
        let raw_sha256 = manifest["raw_sha256"].as_str().unwrap_or("").to_owned();
        let raw = directory.join(
            Path::new(manifest["raw_file"].as_str().unwrap_or("ride-slots.bin"))
                .file_name()
                .ok_or("the manifest names no raw file")?,
        );
        match file_sha256(&raw, upper_bound * SLOT_SIZE as u64)? {
            None => return Err("the export's length does not match its manifest".into()),
            Some(digest) if digest != raw_sha256 => {
                return Err("the export's digest does not match its manifest".into());
            }
            Some(_) => {}
        }
        if medium == Medium::Bulk {
            let containers = manifest["invalid_containers"].as_array();
            let sectors = manifest["invalid_sectors"].as_array();
            let (Some(containers), Some(sectors)) = (containers, sectors) else {
                return Err("the bulk export lacks its invalid container list".into());
            };
            if sectors
                .iter()
                .map(|entry| &entry["index"])
                .ne(containers.iter())
            {
                return Err("the bulk export's invalid sectors do not match its containers".into());
            }
            let start = manifest["data_start"].as_u64().unwrap_or(0);
            for entry in sectors {
                let index = entry["index"].as_u64().unwrap_or(u64::MAX);
                if index >= upper_bound || entry["sector"].as_u64() != Some(start + index) {
                    return Err("a bulk export invalid sector is out of bounds".into());
                }
                let file = Path::new(entry["file"].as_str().unwrap_or(""))
                    .file_name()
                    .map(|name| directory.join(name))
                    .ok_or("an invalid sector names no file")?;
                if file_sha256(&file, 512)?.as_deref() != entry["sha256"].as_str() {
                    return Err(format!(
                        "raw sector {} does not match its manifest",
                        entry["sector"]
                    ));
                }
            }
        }
        Ok(ExportOnDisk {
            directory: directory.to_owned(),
            manifest,
            medium,
            upper_bound,
            raw_sha256,
        })
    }
}

/// The device holds exactly the export: the only key to [`clear`].
pub struct VerifiedExport<'a> {
    export: &'a ExportOnDisk,
    console: &'a mut Console,
}

pub fn verify<'a>(
    console: &'a mut Console,
    export: &'a ExportOnDisk,
) -> Result<VerifiedExport<'a>> {
    let medium = export.medium;
    let current = info(console, medium)?;
    let mut digest = Sha256::new();
    let mut invalid = Vec::new();
    each_slot(console, &current, |index, slot, valid| {
        if !valid {
            invalid.push(index);
        }
        digest.update(slot);
        Ok(())
    })?;
    if medium == Medium::Bulk {
        let manifest = &export.manifest;
        if !invalid.is_empty() {
            // Zero placeholders stand in for invalid containers: the raw sectors behind them must match.
            let start = bulk_data_start(console)?;
            if Some(start) != manifest["data_start"].as_u64() {
                return Err(
                    "bulk records moved since the export; create and verify a new export".into(),
                );
            }
            let sectors: Vec<String> = invalid
                .iter()
                .map(|&index| {
                    read_owned_sector(console, start + index).map(|raw| hex(&Sha256::digest(&raw)))
                })
                .collect::<Result<_>>()?;
            let kept: Vec<&str> = manifest["invalid_sectors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| entry["sha256"].as_str())
                .collect();
            if sectors != kept {
                return Err("the device's invalid sectors do not match the export".into());
            }
        }
        if json!(invalid) != manifest["invalid_containers"] {
            return Err("the device's invalid sectors do not match the export".into());
        }
        if current.json()["store_id"] != manifest["store_id"] {
            return Err(
                "the bulk store changed after the export; create and verify a new export".into(),
            );
        }
    }
    if info(console, medium)? != current || current.upper_bound != export.upper_bound {
        return Err("the journal advanced after the export; create and verify a new export".into());
    }
    if hex(&digest.finalize()) != export.raw_sha256 {
        return Err("the device's journal does not match the export".into());
    }
    Ok(VerifiedExport { export, console })
}

/// Clear the journal `verified` names, on the console that verified it.
pub fn clear(verified: VerifiedExport) -> Result<Value> {
    let VerifiedExport { export, console } = verified;
    let (word, status) = match export.medium {
        Medium::Internal => ("", "RIDE INTERNAL STATUS"),
        Medium::Bulk => ("BULK ", "RIDE BULK STATUS"),
    };
    let command = format!("RIDE {word}CLEAR CONFIRM {}", export.upper_bound);
    let result = mutate_once(console, &command, status, Duration::from_secs(90))?;
    if result.get("state").map(String::as_str) != Some("ready")
        || result.get("slot").map(String::as_str) != Some("0")
    {
        return Err("the clear completed without an empty ready journal".into());
    }
    let after = info(console, export.medium)?;
    if after.upper_bound != 0 || after.status != "ready" {
        return Err("the clear readback did not report an empty ready journal".into());
    }
    Ok(json!({
        "export": export.directory.display().to_string(),
        "medium": export.medium.name(),
        "raw_sha256": export.raw_sha256,
        "cleared_upper_bound": export.upper_bound,
        "result": result,
    }))
}

/// Accept once, then poll only status until that token completes.
///
/// BUSY queues nothing. A completion an earlier tool never read holds off
/// every later mutation, so one status read discards it and the command is
/// tried once more; an operation still in flight stays BUSY.
fn mutate_once(
    console: &mut Console,
    command: &str,
    status: &str,
    limit: Duration,
) -> Result<std::collections::BTreeMap<String, String>> {
    let deadline = Instant::now() + limit;
    let mut reply = console.command(command, REPLY_SECONDS)?;
    if reply.status == "BUSY" {
        ok(console, status)?;
        reply = console.command(command, REPLY_SECONDS)?;
    }
    if reply.status != "ACCEPTED" {
        return Err(format!("{command}: {} {}", reply.status, reply.data));
    }
    let token = fields(&reply.data)
        .get("token")
        .and_then(|token| token.parse::<u32>().ok())
        .filter(|&token| token != 0)
        .ok_or("the mutation was accepted with an invalid token; its outcome is uncertain")?
        .to_string();
    while Instant::now() < deadline {
        let result = ok(console, status)?.fields();
        if let Some(completed) = result.get("completed") {
            if *completed != token {
                return Err("a different mutation completed; the outcome is uncertain".into());
            }
            if result.get("result").map(String::as_str) != Some("OK") {
                return Err("the ride mutation failed; inspect the status before any retry".into());
            }
            return Ok(result);
        }
        if result.get("pending") != Some(&token) {
            return Err("the mutation's completion is missing; its outcome is uncertain".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!(
        "{command} did not complete within {} s; its outcome is uncertain: inspect {status} after a reboot and do not retry until scanning completes",
        limit.as_secs()
    ))
}

/// FIT activities through the firmware's own encoder (`apps/vana/src/bin/ride-fit.rs`).
pub fn write_fit(
    root: &Path,
    export: &Path,
    start_utc_ms: Option<u64>,
    device: Option<&str>,
) -> Result<Value> {
    let model =
        firmware_build::select(&root.join("devices"), device).map_err(|error| error.to_string())?;
    let mut command = match std::env::var_os("RIDE_FIT") {
        Some(built) => std::process::Command::new(built),
        None => {
            let mut cargo = crate::cargo(root);
            cargo.args([
                "run", "--quiet", "--locked", "-p", "vana", "--bin", "ride-fit", "--",
            ]);
            cargo
        }
    };
    let raw = export.join("ride-slots.bin");
    let export = export
        .canonicalize()
        .map_err(|error| format!("{}: {error}", export.display()))?;
    command
        .current_dir(root)
        .arg(export.join("ride-slots.bin"))
        .arg(&export)
        .args(["--product", model.model.product.as_str()])
        .args(["--fit-product", &model.model.fit_product.to_string()]);
    if let Some(start) = start_utc_ms {
        command.args(["--start-utc-ms", &start.to_string()]);
    }
    let out = command
        .output()
        .map_err(|error| format!("ride-fit did not start: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "FIT conversion failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let rides: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()
        .map_err(|error| format!("ride-fit printed something else: {error}"))?;
    write_json(
        &export.join("fit.json"),
        &json!({"raw_file": raw.file_name().unwrap().to_string_lossy(), "rides": rides}),
    )?;
    Ok(Value::Array(rides))
}

#[cfg(test)]
mod tests;
