//! The segments VANA keeps: up to [`SEGMENTS`] starred Strava segments the
//! phone sends, on FILES apart from the course library. Their summaries are
//! listed in `segments.dat`, the index, read at boot; each one's path is a
//! record (`ride::segment::path`) in one of [`PACKS`] pack files,
//! `segments-<n>.dat`, of up to [`PER_PACK`] records each, read only when an
//! attempt starts. Fourteen files hold all 100, at most 33 KiB a pack and
//! 7 KiB the index.
//!
//! The file store commits one file at a time, so every change writes in an
//! order whose cut at any point leaves a store that reads. A new path is
//! written by rewriting the pack with the fewest listed records with those
//! records and the new one (a pack has room for one more than any pack
//! lists while fewer than `PACKS * PER_PACK` are listed), then the index.
//! The index entry names its record's pack and key, the record's CRC, so a
//! cut before the index leaves a record no entry names, and the index
//! before it still reads its old record, which the pack kept. A record no
//! entry names is dropped by the next rewrite of its pack; a removal writes
//! only the index. A same path sent again writes only the index.
//!
//! Index, little-endian:
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 0..4 | magic `VSGI` |
//! | 4 | version, 1 |
//! | 5 | entry length, 68 |
//! | 6 | entries `n`, up to 100 |
//! | 7 | zero |
//! | 8.. | `n` entries of 68 bytes, oldest first |
//! | 8+68n.. | CRC32 of every byte before it |
//!
//! Each entry:
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 0..8 | Strava id, not 0 |
//! | 8..12 | its record's key |
//! | 12 | its pack, 1 to 13 |
//! | 13 | name length, up to 24 |
//! | 14..16 | first bearing, in 4096ths of a turn clockwise from north |
//! | 16..40 | the name, as a course name holds it, zero padded |
//! | 40..44 | distance in metres |
//! | 44..48 | PR in milliseconds, `0xffffffff` unknown |
//! | 48..52 | CRC32 of the GPX file as sent |
//! | 52..60 | the start: latitude, then longitude, in 1e-7 degrees (i32 each) |
//! | 60..68 | the end, likewise |
//!
//! A pack: magic `VSGP`, version 1, a zero byte, its record count (u16),
//! then the records.
//!
//! The index is replaced in one atomic commit. An index of another version
//! is foreign: no segment loads, and it is never written over. One of this
//! version that does not decode lists nothing, and the next segment sent
//! replaces it.
use super::course::{self as stored, error, open};
use super::{RETRY_MS, StoreError};
use crate::ride::another_version;
use crate::ride::course::Point;
use crate::ride::geo::Frame;
use crate::ride::segment::path::{self, Head, PathPoint, RECORD_HEAD};
use crate::ride::segment::{Placed, SEGMENTS, Summary};
use device_api::bulk::{ReadWrite, SECTOR_SIZE};
use firmware_services::checksum::Crc32;
use firmware_services::files;
use firmware_services::le::{get_u16, get_u32, put_u16, put_u32};

pub use crate::kept::library::Store;

/// Pack files, and the records each holds.
pub const PACKS: u8 = 13;
pub const PER_PACK: usize = 8;
const _: () = assert!(
    PACKS as usize * PER_PACK > SEGMENTS,
    "a pack always has room"
);
const INDEX: &str = "segments.dat";
pub const VERSION: u8 = 1;
const MAGIC: &[u8; 4] = b"VSGI";
const PACK_MAGIC: &[u8; 4] = b"VSGP";
pub const PACK_VERSION: u8 = 1;
const HEAD: usize = 8;
const ENTRY: usize = 68;
pub const MAX_INDEX: usize = HEAD + SEGMENTS * ENTRY + 4;
const PACK_HEAD: usize = 8;
pub const MAX_PACK: usize = PACK_HEAD + PER_PACK * path::RECORD_MAX;

/// One segment the index lists. All zero bytes are a valid entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub summary: Summary,
    pub pack: u8,
    /// Its record's key, which the record must carry.
    pub key: u32,
}

/// The segments kept, oldest first. All zero bytes are an empty index; it
/// lives beside the breadcrumb (PSRAM on the device).
#[repr(C)]
pub struct Index {
    len: u32,
    entries: [Entry; SEGMENTS],
}

impl Default for Index {
    fn default() -> Self {
        Self::new()
    }
}

impl Index {
    pub const fn new() -> Self {
        const BLANK: Entry = Entry {
            summary: Summary::BLANK,
            pack: 0,
            key: 0,
        };
        Self {
            len: 0,
            entries: [BLANK; SEGMENTS],
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries[..self.len as usize]
    }

    pub fn get(&self, id: u64) -> Option<&Entry> {
        self.entries().iter().find(|entry| entry.summary.id == id)
    }

    pub fn position(&self, id: u64) -> Option<usize> {
        self.entries()
            .iter()
            .position(|entry| entry.summary.id == id)
    }

    pub fn is_full(&self) -> bool {
        self.len as usize == SEGMENTS
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    fn push(&mut self, entry: Entry) {
        self.entries[self.len as usize] = entry;
        self.len += 1;
    }

    fn remove_at(&mut self, at: usize) -> Entry {
        let entry = self.entries[at];
        self.entries.copy_within(at + 1..self.len as usize, at);
        self.len -= 1;
        entry
    }

    /// The summaries, in the order the engine reads them.
    pub fn summaries(&self) -> impl Iterator<Item = &Summary> {
        self.entries().iter().map(|entry| &entry.summary)
    }

    fn listed(&self, pack: u8) -> usize {
        self.entries().iter().filter(|e| e.pack == pack).count()
    }

    /// The pack with the fewest listed records, lowest first.
    fn emptiest(&self) -> u8 {
        (1..=PACKS)
            .min_by_key(|&pack| self.listed(pack))
            .expect("packs")
    }

    fn lists(&self, pack: u8, head: &Head) -> bool {
        self.entries()
            .iter()
            .any(|e| e.pack == pack && e.summary.id == head.id && e.key == head.key)
    }
}

fn encode_entry(entry: &Entry) -> [u8; ENTRY] {
    let mut bytes = [0; ENTRY];
    let s = &entry.summary;
    put_u32(&mut bytes, 0, s.id as u32);
    put_u32(&mut bytes, 4, (s.id >> 32) as u32);
    put_u32(&mut bytes, 8, entry.key);
    bytes[12] = entry.pack;
    let (name, len) = s.name_bytes();
    bytes[13] = len;
    put_u16(&mut bytes, 14, s.bearing);
    bytes[16..40].copy_from_slice(name);
    put_u32(&mut bytes, 40, s.distance_m);
    put_u32(&mut bytes, 44, s.pr_ms);
    put_u32(&mut bytes, 48, s.crc);
    put_u32(&mut bytes, 52, s.start.lat_e7 as u32);
    put_u32(&mut bytes, 56, s.start.lon_e7 as u32);
    put_u32(&mut bytes, 60, s.end.lat_e7 as u32);
    put_u32(&mut bytes, 64, s.end.lon_e7 as u32);
    bytes
}

fn decode_entry(bytes: &[u8]) -> Option<Entry> {
    let id = u64::from(get_u32(bytes, 0)) | u64::from(get_u32(bytes, 4)) << 32;
    let pack = bytes[12];
    let point = |at| Point::new(get_u32(bytes, at) as i32, get_u32(bytes, at + 4) as i32);
    let mut summary = Summary::BLANK;
    summary.id = id;
    summary.distance_m = get_u32(bytes, 40);
    summary.pr_ms = get_u32(bytes, 44);
    summary.crc = get_u32(bytes, 48);
    summary.start = point(52)?;
    summary.end = point(60)?;
    summary.bearing = get_u16(bytes, 14);
    let named = summary.take_name(&bytes[16..40], bytes[13]);
    (id != 0 && (1..=PACKS).contains(&pack) && named && summary.bearing < 4096).then_some(Entry {
        summary,
        pack,
        key: get_u32(bytes, 8),
    })
}

fn name(file: &str) -> files::Name {
    files::Name::new(file).expect("a valid file name")
}

fn pack_name(pack: u8) -> files::Name {
    use core::fmt::Write;
    let mut text = heapless::String::<{ files::NAME }>::new();
    let _ = write!(text, "segments-{pack}.dat");
    name(&text)
}

/// Read the index on the card into `index`: empty without one. A damaged
/// or foreign index leaves `index` empty.
pub fn read(media: &mut impl ReadWrite, index: &mut Index) -> Result<(), StoreError> {
    index.clear();
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(error)?;
    let Some(file) = dir
        .find(&mut store, &name(INDEX), &mut sector)
        .map_err(error)?
    else {
        return Ok(());
    };
    let mut head = [0u8; HEAD];
    let n = dir
        .read(&mut store, &file, 0, &mut head, &mut sector)
        .map_err(error)?;
    if another_version(&head[..n], MAGIC, VERSION) {
        return Err(StoreError::Foreign);
    }
    let count = usize::from(head[6]);
    let body = HEAD + count * ENTRY;
    if n < HEAD
        || head[..4] != *MAGIC
        || head[5] != ENTRY as u8
        || head[7] != 0
        || count > SEGMENTS
        || file.length as usize != body + 4
    {
        return Err(StoreError::Damaged);
    }
    let mut crc = Crc32::new().update(&head);
    let mut bytes = [0u8; ENTRY];
    for k in 0..count {
        let at = (HEAD + k * ENTRY) as u32;
        dir.read(&mut store, &file, at, &mut bytes, &mut sector)
            .map_err(error)?;
        crc = crc.update(&bytes);
        let entry = decode_entry(&bytes);
        match entry {
            Some(entry) if index.get(entry.summary.id).is_none() => index.push(entry),
            _ => {
                index.clear();
                return Err(StoreError::Damaged);
            }
        }
    }
    let mut sum = [0u8; 4];
    dir.read(&mut store, &file, body as u32, &mut sum, &mut sector)
        .map_err(error)?;
    if crc.finish() != u32::from_le_bytes(sum) {
        index.clear();
        return Err(StoreError::Damaged);
    }
    Ok(())
}

fn save_index(media: &mut impl ReadWrite, index: &Index) -> Result<(), StoreError> {
    stored::write(media, &name(INDEX), |put| {
        let entries = index.entries();
        let head = [*MAGIC, [VERSION, ENTRY as u8, entries.len() as u8, 0]];
        let mut crc = Crc32::new();
        for part in &head {
            put(part);
            crc = crc.update(part);
        }
        for entry in entries {
            let bytes = encode_entry(entry);
            put(&bytes);
            crc = crc.update(&bytes);
        }
        put(&crc.finish().to_le_bytes());
    })
}

/// Whole sectors to a writer, and a short last one at the end, with the
/// CRC of everything written.
struct Sink<'s, 'm, M: ReadWrite> {
    writer: files::Writer,
    store: &'s mut firmware_services::volume::Volume<'m, M>,
    held: [u8; SECTOR_SIZE],
    filled: usize,
    crc: Crc32,
}

/// Rewrite `pack` with the records the index lists there, read from the
/// pack on the card, and the record of `points` for `id`.
fn write_pack(
    media: &mut impl ReadWrite,
    index: &Index,
    pack: u8,
    id: u64,
    points: &[PathPoint],
) -> Result<(), StoreError> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(error)?;
    let file = dir
        .find(&mut store, &pack_name(pack), &mut sector)
        .map_err(error)?;
    // The records to keep: where each is in the old pack, and how long.
    let mut kept = [(0u32, 0u32); PER_PACK];
    let mut count = 0;
    if let Some(file) = &file {
        let mut head = [0u8; PACK_HEAD];
        dir.read(&mut store, file, 0, &mut head, &mut sector)
            .map_err(error)?;
        let records = match head[..4] == *PACK_MAGIC && head[4] == PACK_VERSION {
            true => usize::from(get_u16(&head, 6)),
            false => 0,
        };
        let mut at = PACK_HEAD as u32;
        for _ in 0..records {
            let mut bytes = [0u8; RECORD_HEAD];
            let n = dir
                .read(&mut store, file, at, &mut bytes, &mut sector)
                .map_err(error)?;
            let Some(head) = Head::decode(&bytes).filter(|_| n == RECORD_HEAD) else {
                break;
            };
            let len = head.bytes() as u32;
            if at + len > file.length {
                break;
            }
            if count < PER_PACK - 1 && index.lists(pack, &head) {
                kept[count] = (at, len);
                count += 1;
            }
            at += len;
        }
    }
    let kept = &kept[..count];
    let length = PACK_HEAD
        + kept.iter().map(|&(_, len)| len as usize).sum::<usize>()
        + path::record_len(points.len());
    let writer = dir
        .begin(&mut store, &pack_name(pack), length as u32, &mut sector)
        .map_err(error)?;
    let mut sink = Sink {
        writer,
        store: &mut store,
        held: [0; SECTOR_SIZE],
        filled: 0,
        crc: Crc32::new(),
    };
    let mut head = [0u8; PACK_HEAD];
    head[..4].copy_from_slice(PACK_MAGIC);
    head[4] = PACK_VERSION;
    put_u16(&mut head, 6, (kept.len() + 1) as u16);
    sink.put(&head)?;
    if let Some(file) = &file {
        for &(at, len) in kept {
            let mut done = 0;
            while done < len {
                let room = (SECTOR_SIZE - sink.filled).min((len - done) as usize);
                let filled = sink.filled;
                dir.read(
                    &mut *sink.store,
                    file,
                    at + done,
                    &mut sink.held[filled..filled + room],
                    &mut sector,
                )
                .map_err(error)?;
                sink.took(room)?;
                done += room as u32;
            }
        }
    }
    let mut failed = None;
    path::encode(id, points, |bytes| {
        if failed.is_none() {
            failed = sink.put(bytes).err();
        }
    });
    if let Some(failed) = failed {
        return Err(failed);
    }
    sink.finish(&mut sector)
}

impl<M: ReadWrite> Sink<'_, '_, M> {
    fn put(&mut self, mut bytes: &[u8]) -> Result<(), StoreError> {
        while !bytes.is_empty() {
            let n = bytes.len().min(SECTOR_SIZE - self.filled);
            self.held[self.filled..self.filled + n].copy_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            self.took(n)?;
        }
        Ok(())
    }

    /// `n` more bytes are in `held`.
    fn took(&mut self, n: usize) -> Result<(), StoreError> {
        self.crc = self.crc.update(&self.held[self.filled..self.filled + n]);
        self.filled += n;
        if self.filled == SECTOR_SIZE {
            self.writer.write(self.store, &self.held).map_err(error)?;
            self.filled = 0;
        }
        Ok(())
    }

    fn finish(mut self, sector: &mut files::Sector) -> Result<(), StoreError> {
        self.writer
            .write(self.store, &self.held[..self.filled])
            .map_err(error)?;
        self.writer
            .commit(self.store, self.crc.finish(), core::slice::from_mut(sector))
            .map_err(error)?;
        Ok(())
    }
}

/// Why the store refused a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It holds [`SEGMENTS`] and the id is new.
    Full,
    /// No segment has that id.
    Unknown,
    Store(StoreError),
}

impl From<StoreError> for Refusal {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Keep `summary` with its path `points`, in place of the segment of its
/// id: its entry. `index` is the store's, as read; it is left as the card
/// lists it whatever the outcome.
pub fn put(
    media: &mut impl ReadWrite,
    index: &mut Index,
    summary: Summary,
    points: &[PathPoint],
) -> Result<Entry, Refusal> {
    let at = index.position(summary.id);
    if at.is_none() && index.is_full() {
        return Err(Refusal::Full);
    }
    let key = path::key(summary.id, points);
    let same = at.map(|at| index.entries[at]).filter(|old| old.key == key);
    let pack = match same {
        Some(old) => old.pack,
        None => {
            let pack = index.emptiest();
            write_pack(media, index, pack, summary.id, points)?;
            pack
        }
    };
    let entry = Entry { summary, pack, key };
    let before = at.map(|at| index.entries[at]);
    match at {
        Some(at) => index.entries[at] = entry,
        None => index.push(entry),
    }
    if let Err(error) = save_index(media, index) {
        match (at, before) {
            (Some(at), Some(before)) => index.entries[at] = before,
            _ => index.len -= 1,
        }
        return Err(error.into());
    }
    Ok(entry)
}

/// Remove the segment `id`: the entry it was.
pub fn remove(media: &mut impl ReadWrite, index: &mut Index, id: u64) -> Result<Entry, Refusal> {
    let at = index.position(id).ok_or(Refusal::Unknown)?;
    let entry = index.remove_at(at);
    if let Err(error) = save_index(media, index) {
        index.entries.copy_within(at..index.len as usize, at + 1);
        index.entries[at] = entry;
        index.len += 1;
        return Err(error.into());
    }
    Ok(entry)
}

/// Read the path of `entry` into `out`, placed in `frame`: how many points.
pub fn load(
    media: &mut impl ReadWrite,
    entry: &Entry,
    frame: &Frame,
    out: &mut [Placed],
) -> Result<usize, StoreError> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(error)?;
    let file = dir
        .find(&mut store, &pack_name(entry.pack), &mut sector)
        .map_err(error)?
        .ok_or(StoreError::Damaged)?;
    let mut head = [0u8; PACK_HEAD];
    dir.read(&mut store, &file, 0, &mut head, &mut sector)
        .map_err(error)?;
    if head[..4] != *PACK_MAGIC || head[4] != PACK_VERSION {
        return Err(StoreError::Damaged);
    }
    let mut at = PACK_HEAD as u32;
    for _ in 0..get_u16(&head, 6) {
        let mut bytes = [0u8; RECORD_HEAD];
        dir.read(&mut store, &file, at, &mut bytes, &mut sector)
            .map_err(error)?;
        let record = Head::decode(&bytes).ok_or(StoreError::Damaged)?;
        if record.id != entry.summary.id || record.key != entry.key {
            at += record.bytes() as u32;
            continue;
        }
        if record.points > out.len() {
            return Err(StoreError::Damaged);
        }
        let mut crc = Crc32::new().update(&bytes[4..]);
        let mut chunk = [0u8; 16 * path::POINT_BYTES];
        let mut done = 0;
        while done < record.points {
            let n = (record.points - done).min(16);
            let bytes = &mut chunk[..n * path::POINT_BYTES];
            let offset = at + (RECORD_HEAD + done * path::POINT_BYTES) as u32;
            dir.read(&mut store, &file, offset, bytes, &mut sector)
                .map_err(error)?;
            crc = crc.update(bytes);
            for (k, point) in bytes
                .as_chunks::<{ path::POINT_BYTES }>()
                .0
                .iter()
                .enumerate()
            {
                let point = PathPoint::decode(point).ok_or(StoreError::Damaged)?;
                out[done + k] = Placed::of(frame, &point);
            }
            done += n;
        }
        return match crc.finish() == entry.key {
            true => Ok(record.points),
            false => Err(StoreError::Damaged),
        };
    }
    Err(StoreError::Damaged)
}

/// The store as last read, and when to read it again.
#[derive(Clone, Copy, Debug, Default)]
pub struct Kept {
    pub store: Store,
    retry_at: u64,
    card_ready: bool,
}

crate::state!(Kept {
    store,
    retry_at,
    card_ready
});

impl Kept {
    /// What reading or writing the store did.
    pub fn took(&mut self, result: Result<(), StoreError>, now: u64) {
        if let Err(error) = result {
            log::warn!(target: "sdk.segment", "store_failed error={error:?}");
        }
        self.store = match result {
            Ok(()) => Store::Kept,
            Err(StoreError::Media) => {
                self.retry_at = now.saturating_add(RETRY_MS);
                Store::Unread
            }
            Err(StoreError::Damaged) => Store::Damaged,
            Err(StoreError::Foreign) => Store::Foreign,
            Err(StoreError::Unavailable | StoreError::Full) => Store::Unavailable,
        };
    }

    /// Read the index into `index` while unread, and once the card that was
    /// not ready is: whether it read.
    pub fn service(
        &mut self,
        ready: bool,
        media: &mut impl ReadWrite,
        index: &mut Index,
        now: u64,
    ) -> bool {
        if ready && !self.card_ready && self.store == Store::Unavailable {
            self.store = Store::Unread;
        }
        self.card_ready = ready;
        if self.store != Store::Unread || now < self.retry_at {
            return false;
        }
        let result = read(media, index);
        self.took(result, now);
        true
    }

    /// Before a change: read the index if it is not as the card holds it.
    /// A damaged one lists nothing and is replaced; a foreign one refuses.
    pub fn ready(
        &mut self,
        media: &mut impl ReadWrite,
        index: &mut Index,
        now: u64,
    ) -> Result<(), StoreError> {
        if self.store != Store::Kept {
            let result = read(media, index);
            self.took(result, now);
        }
        match self.store {
            Store::Kept | Store::Damaged => Ok(()),
            Store::Foreign => Err(StoreError::Foreign),
            Store::Unread => Err(StoreError::Media),
            Store::Unavailable => Err(StoreError::Unavailable),
        }
    }
}

impl core::borrow::Borrow<Summary> for Entry {
    fn borrow(&self) -> &Summary {
        &self.summary
    }
}

#[cfg(test)]
mod tests;
