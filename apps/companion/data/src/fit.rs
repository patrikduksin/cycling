//! A FIT activity file read back for the ride's charts. VANA writes it
//! (`apps/vana-domain/src/ride/fit.rs`): little-endian definitions, one
//! `record` (20) per sample and a `session` (18) at the end. This reader
//! takes any FIT writer's file all the same: either byte order, compressed
//! timestamp headers and developer fields, which it skips. It keeps only
//! what the charts and the headline numbers need, and checks no CRC: a file
//! cut short reads up to the cut.

/// Seconds from the Unix epoch to the FIT epoch, 1989-12-31T00:00:00Z.
pub const FIT_EPOCH_UNIX_S: i64 = 631_065_600;

const RECORD: u16 = 20;
const SESSION: u16 = 18;
const TIMESTAMP: u8 = 253;

/// One sample: invalid fields are `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Record {
    /// FIT seconds.
    pub ts: Option<u32>,
    pub power: Option<u16>,
    pub heart: Option<u8>,
    /// Semicircles, latitude then longitude.
    pub position: Option<(i32, i32)>,
    pub distance_cm: Option<u32>,
    pub altitude_m: Option<f64>,
}

/// The ride's totals as the writer worked them out.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Session {
    pub start: Option<u32>,
    pub timer_ms: Option<u32>,
    pub distance_cm: Option<u32>,
    pub avg_heart: Option<u8>,
    pub avg_power: Option<u16>,
    pub ascent_m: Option<u16>,
    pub normalized_power: Option<u16>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Activity {
    pub records: Vec<Record>,
    pub session: Option<Session>,
}

#[derive(Clone)]
struct Definition {
    global: u16,
    big: bool,
    /// Field number, size and base type, in record order.
    fields: Vec<(u8, u8, u8)>,
    /// Bytes of developer fields after the fields.
    developer: usize,
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let slice = self.bytes.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(slice)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
}

/// A field's value as an integer, or `None` for the base type's invalid
/// value, a size that is not one value, or a type that is not an integer.
fn integer(bytes: &[u8], base: u8, big: bool) -> Option<i64> {
    let unsigned = |n: usize| -> Option<u64> {
        let b = bytes.get(..n).filter(|_| bytes.len() == n)?;
        Some(if big { b.iter().fold(0, |v, &x| v << 8 | u64::from(x)) } else { b.iter().rev().fold(0, |v, &x| v << 8 | u64::from(x)) })
    };
    match base {
        0x00 | 0x02 | 0x0d => unsigned(1).filter(|v| *v != 0xff).map(|v| v as i64),
        0x01 => unsigned(1).filter(|v| *v != 0x7f).map(|v| v as u8 as i8 as i64),
        0x0a => unsigned(1).filter(|v| *v != 0).map(|v| v as i64),
        0x83 => unsigned(2).filter(|v| *v != 0x7fff).map(|v| v as u16 as i16 as i64),
        0x84 => unsigned(2).filter(|v| *v != 0xffff).map(|v| v as i64),
        0x8b => unsigned(2).filter(|v| *v != 0).map(|v| v as i64),
        0x85 => unsigned(4).filter(|v| *v != 0x7fff_ffff).map(|v| v as u32 as i32 as i64),
        0x86 => unsigned(4).filter(|v| *v != 0xffff_ffff).map(|v| v as i64),
        0x8c => unsigned(4).filter(|v| *v != 0).map(|v| v as i64),
        _ => None,
    }
}

/// The records and session of a FIT file, or why it is not one.
pub fn decode(bytes: &[u8]) -> Result<Activity, String> {
    let header = usize::from(*bytes.first().ok_or("the ride's file is empty")?);
    if header < 12 || bytes.len() < header || bytes.get(8..12) != Some(b".FIT") {
        return Err("the ride's file is not a FIT file".into());
    }
    let data = u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes")) as usize;
    let end = match header.checked_add(data) {
        Some(end) if data > 0 && end <= bytes.len() => end,
        _ => bytes.len().saturating_sub(2).max(header),
    };
    let mut cursor = Cursor { bytes: &bytes[..end], at: header };
    let mut definitions: [Option<Definition>; 16] = Default::default();
    let mut activity = Activity::default();
    let mut last_ts: Option<u32> = None;
    while cursor.at < end {
        let Some(head) = cursor.byte() else { break };
        if head & 0x80 == 0 && head & 0x40 != 0 {
            let Some(fixed) = cursor.take(5) else { break };
            let big = fixed[1] == 1;
            let global = if big { u16::from_be_bytes([fixed[2], fixed[3]]) } else { u16::from_le_bytes([fixed[2], fixed[3]]) };
            let Some(raw) = cursor.take(usize::from(fixed[4]) * 3) else { break };
            let fields = raw.chunks(3).map(|f| (f[0], f[1], f[2])).collect();
            let mut developer = 0;
            if head & 0x20 != 0 {
                let Some(count) = cursor.byte() else { break };
                let Some(raw) = cursor.take(usize::from(count) * 3) else { break };
                developer = raw.chunks(3).map(|f| usize::from(f[1])).sum();
            }
            definitions[usize::from(head & 0x0f)] = Some(Definition { global, big, fields, developer });
            continue;
        }
        let (local, compressed) = match head & 0x80 {
            0 => (head & 0x0f, None),
            _ => ((head >> 5) & 0x03, Some(u32::from(head & 0x1f))),
        };
        let definition = definitions[usize::from(local)].clone().ok_or_else(|| format!("the ride's file uses message {local} before defining it"))?;
        let size: usize = definition.fields.iter().map(|f| usize::from(f.1)).sum::<usize>() + definition.developer;
        let Some(body) = cursor.take(size) else { break };
        let mut ts = compressed.and_then(|offset| {
            let last = last_ts?;
            let rolled = (last & !0x1f).wrapping_add(offset);
            Some(if offset < last & 0x1f { rolled.wrapping_add(0x20) } else { rolled })
        });
        let mut record = Record::default();
        let mut session = Session::default();
        let mut at = 0;
        for &(number, size, base) in &definition.fields {
            let value = integer(&body[at..at + usize::from(size)], base, definition.big);
            at += usize::from(size);
            if number == TIMESTAMP {
                ts = value.map(|v| v as u32).or(ts);
                continue;
            }
            match definition.global {
                RECORD => match number {
                    0 => record.position = value.map(|lat| (lat as i32, record.position.map_or(i32::MAX, |p| p.1))),
                    1 => record.position = value.map(|lon| (record.position.map_or(i32::MAX, |p| p.0), lon as i32)),
                    2 => record.altitude_m = record.altitude_m.or(value.map(|v| v as f64 / 5.0 - 500.0)),
                    3 => record.heart = value.map(|v| v as u8),
                    5 => record.distance_cm = value.map(|v| v as u32),
                    7 => record.power = value.map(|v| v as u16),
                    78 => record.altitude_m = value.map(|v| v as f64 / 5.0 - 500.0).or(record.altitude_m),
                    _ => {}
                },
                SESSION => match number {
                    2 => session.start = value.map(|v| v as u32),
                    8 => session.timer_ms = value.map(|v| v as u32),
                    9 => session.distance_cm = value.map(|v| v as u32),
                    16 => session.avg_heart = value.map(|v| v as u8),
                    20 => session.avg_power = value.map(|v| v as u16),
                    22 => session.ascent_m = value.map(|v| v as u16),
                    34 => session.normalized_power = value.map(|v| v as u16),
                    _ => {}
                },
                _ => {}
            }
        }
        if ts.is_some() {
            last_ts = ts;
        }
        match definition.global {
            RECORD => {
                record.ts = ts;
                // A latitude without its longitude, or the other way, is no position.
                record.position = record.position.filter(|&(lat, lon)| lat != i32::MAX && lon != i32::MAX);
                activity.records.push(record);
            }
            SESSION => activity.session = Some(session),
            _ => {}
        }
    }
    Ok(activity)
}
