//! The card's rides the phone holds a whole copy of, and the rule that
//! keeps the device's own list of card rides short: once the phone has
//! confirmed a ride and [`KEEP`] newer card rides are listed, the device
//! lists it no more. The bulk log is append-only, so no ride is erased:
//! its records stay until the log is cleared, the host's export still
//! takes them, and only this file of ride ids is written, on FILES beside
//! `hidden-rides.dat`.
//!
//! A ride id counts only for the log whose store id the file names. Every
//! initialize or clear of the bulk log starts a store with a new random id
//! and ride ids from 1, so ids of an earlier log never name a ride of the
//! next one, and the first confirmation for the new log replaces them.
//!
//! Persisted, little-endian:
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 0..4 | magic `VPHN` |
//! | 4 | version, 1 |
//! | 5 | id length, 4 |
//! | 6 | ids `n`, up to [`CAPACITY`] |
//! | 7 | zero |
//! | 8..16 | the bulk log's store id (u64) |
//! | 16.. | `n` ride ids (u32 each), ascending |
//! | 16+4n.. | CRC32 of every byte before it |
//!
//! The file is replaced in one atomic commit of the file store, so a power
//! cut leaves the ids before or after a confirmation, never a mix. A file of
//! another version is foreign: it is never read or written over, and no
//! ride leaves the list while it stays. A file of this version that does
//! not decode holds no ride, and the next confirmation replaces it. Losing
//! ids only brings rides back to the list; nothing here can make a ride
//! leave it that the phone did not confirm.
use super::hidden::Store;
use super::{RETRY_MS, StoreError};
use crate::ride::another_version;
use crate::ride::index::{Activity, Index};
use device_api::bulk::{ReadWrite, SECTOR_SIZE};
use firmware_services::checksum::crc32;
use firmware_services::le::{get_u32, get_u64, put_u32, put_u64};
use firmware_services::{files, volume};

/// Card rides the device keeps listed however many the phone holds.
pub const KEEP: usize = 3;
/// Ride ids kept, as many as an index lists of one journal.
pub const CAPACITY: usize = crate::ride::index::KEPT;
const FILE: &str = "phone-rides.dat";
pub const VERSION: u8 = 1;
const MAGIC: &[u8; 4] = b"VPHN";
const HEAD: usize = 16;
const ID_LENGTH: usize = 4;
pub const MAX_SIZE: usize = HEAD + CAPACITY * ID_LENGTH + 4;

pub type Ids = heapless::Vec<u32, CAPACITY>;

/// What the file holds: the log its ids belong to, and the ids.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub log: u64,
    pub ids: Ids,
}

/// `held` as the file's bytes into `out`; how many.
pub fn encode(held: &Held, out: &mut [u8; MAX_SIZE]) -> usize {
    let ids = &held.ids[..held.ids.len().min(CAPACITY)];
    out[..4].copy_from_slice(MAGIC);
    out[4] = VERSION;
    out[5] = ID_LENGTH as u8;
    out[6] = ids.len() as u8;
    out[7] = 0;
    put_u64(out, 8, held.log);
    for (index, id) in ids.iter().enumerate() {
        put_u32(out, HEAD + index * ID_LENGTH, *id);
    }
    let body = HEAD + ids.len() * ID_LENGTH;
    let crc = crc32(&out[..body]);
    put_u32(out, body, crc);
    body + 4
}

/// What `bytes` hold, or why they hold nothing.
pub fn decode(bytes: &[u8]) -> Result<Held, StoreError> {
    if another_version(bytes, MAGIC, VERSION) {
        return Err(StoreError::Foreign);
    }
    let count = usize::from(*bytes.get(6).ok_or(StoreError::Damaged)?);
    let body = HEAD + count * ID_LENGTH;
    if bytes.len() != body + 4
        || bytes[..4] != *MAGIC
        || bytes[5] != ID_LENGTH as u8
        || bytes[7] != 0
        || count > CAPACITY
        || crc32(&bytes[..body]) != get_u32(bytes, body)
    {
        return Err(StoreError::Damaged);
    }
    let ids: Ids = bytes[HEAD..body]
        .as_chunks::<ID_LENGTH>()
        .0
        .iter()
        .map(|id| get_u32(id, 0))
        .collect();
    if !ids.is_sorted_by(|a, b| a < b) {
        return Err(StoreError::Damaged);
    }
    Ok(Held {
        log: get_u64(bytes, 8),
        ids,
    })
}

fn error(error: files::Error) -> StoreError {
    use device_api::bulk::Error as Media;
    match error {
        files::Error::Media(Media::Failed) | files::Error::Stale => StoreError::Media,
        files::Error::Full | files::Error::TooLarge => StoreError::Full,
        files::Error::Mismatch => StoreError::Damaged,
        _ => StoreError::Unavailable,
    }
}

fn open<'a, M: ReadWrite>(
    media: &'a mut M,
    sector: &mut files::Sector,
) -> Result<volume::Volume<'a, M>, StoreError> {
    volume::open(media, &volume::FILES, sector).map_err(|error| match error {
        volume::Error::Media(device_api::bulk::Error::Failed) => StoreError::Media,
        _ => StoreError::Unavailable,
    })
}

fn name() -> files::Name {
    files::Name::new(FILE).expect("a valid file name")
}

/// The file's bytes into `out`, how many (one past the largest file for a
/// longer one); none without a file.
fn read(
    store: &mut impl ReadWrite,
    dir: &files::Dir,
    out: &mut [u8; MAX_SIZE],
    sector: &mut files::Sector,
) -> Result<Option<usize>, StoreError> {
    let Some(entry) = dir.find(store, &name(), sector).map_err(error)? else {
        return Ok(None);
    };
    let length = (entry.length as usize).min(MAX_SIZE);
    let n = dir
        .read(store, &entry, 0, &mut out[..length], sector)
        .map_err(error)?;
    Ok(Some(if entry.length as usize > MAX_SIZE {
        MAX_SIZE + 1
    } else {
        n
    }))
}

fn held_of(bytes: &[u8; MAX_SIZE], length: Option<usize>) -> Result<Held, StoreError> {
    match length {
        None => Ok(Held::default()),
        Some(n) if n > MAX_SIZE => match another_version(&bytes[..], MAGIC, VERSION) {
            true => Err(StoreError::Foreign),
            false => Err(StoreError::Damaged),
        },
        Some(n) => decode(&bytes[..n]),
    }
}

/// What the file holds; nothing when the store has no file.
#[inline(never)]
pub fn load(media: &mut impl ReadWrite) -> Result<Held, StoreError> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(error)?;
    let mut bytes = [0; MAX_SIZE];
    let length = read(&mut store, &dir, &mut bytes, &mut sector)?;
    held_of(&bytes, length)
}

/// Store `held` in place of the file there, in one atomic commit. A
/// foreign file is kept, and the save refused.
#[inline(never)]
pub fn save(media: &mut impl ReadWrite, held: &Held) -> Result<(), StoreError> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(error)?;
    let mut bytes = [0; MAX_SIZE];
    let length = read(&mut store, &dir, &mut bytes, &mut sector)?;
    if let Err(StoreError::Foreign) = held_of(&bytes, length) {
        return Err(StoreError::Foreign);
    }
    let n = encode(held, &mut bytes);
    files::write(&mut store, &name(), &bytes[..n], &mut sector).map_err(error)?;
    Ok(())
}

/// The card rides the phone holds, in memory as the file last gave them.
#[derive(Clone, Debug, Default)]
pub struct OnPhone {
    held: Held,
    store: Store,
    retry_at: u64,
    /// The card was usable at the last service.
    card_ready: bool,
}

impl OnPhone {
    pub const fn new() -> Self {
        Self {
            held: Held {
                log: 0,
                ids: Ids::new(),
            },
            store: Store::Unread,
            retry_at: 0,
            card_ready: false,
        }
    }

    pub fn store(&self) -> Store {
        self.store
    }

    /// The file is still to be read.
    pub fn reading(&self) -> bool {
        self.store == Store::Unread
    }

    /// Read the file again at the next service.
    pub fn reread(&mut self) {
        self.store = Store::Unread;
        self.retry_at = 0;
    }

    fn took(&mut self, result: Result<Held, StoreError>, now: u64) {
        if let Err(error) = result {
            log::warn!(target: "sdk.on_phone", "load_failed error={error:?}");
        }
        self.held = Held::default();
        self.store = match result {
            Ok(held) => {
                self.held = held;
                Store::Kept
            }
            Err(StoreError::Media) => {
                self.retry_at = now.saturating_add(RETRY_MS);
                Store::Unread
            }
            Err(StoreError::Damaged) => Store::Damaged,
            Err(StoreError::Foreign) => Store::Foreign,
            Err(StoreError::Unavailable | StoreError::Full) => Store::Unavailable,
        };
    }

    /// Read the file while it is unread, and once the card that was not
    /// ready is; `ready` says whether it is now. Whether it read.
    #[inline(never)]
    pub fn service(&mut self, ready: bool, media: &mut impl ReadWrite, now: u64) -> bool {
        if ready && !self.card_ready && self.store == Store::Unavailable {
            self.store = Store::Unread;
        }
        self.card_ready = ready;
        if self.store != Store::Unread || now < self.retry_at {
            return false;
        }
        self.took(load(media), now);
        true
    }

    /// The phone confirmed ride `ride_id` of log `log`.
    pub fn holds(&self, log: u64, ride_id: u32) -> bool {
        self.store == Store::Kept && self.held.log == log && self.held.ids.contains(&ride_id)
    }

    /// Keep that the phone holds ride `ride_id` of log `log`, saved before
    /// it counts. Ids of another log go. A full file makes room only from
    /// ids below `oldest_listed`, the oldest ride a complete index lists,
    /// which no index can list again; otherwise it refuses with `Full`.
    #[inline(never)]
    pub fn confirm(
        &mut self,
        log: u64,
        ride_id: u32,
        oldest_listed: Option<u32>,
        media: &mut impl ReadWrite,
        now: u64,
    ) -> Result<(), StoreError> {
        if self.holds(log, ride_id) {
            return Ok(());
        }
        if matches!(self.store, Store::Unread | Store::Unavailable) {
            self.took(load(media), now);
        }
        match self.store {
            Store::Kept | Store::Damaged => {}
            Store::Foreign => return Err(StoreError::Foreign),
            Store::Unread => return Err(StoreError::Media),
            Store::Unavailable => return Err(StoreError::Unavailable),
        }
        let mut ids = match self.store == Store::Kept && self.held.log == log {
            true => self.held.ids.clone(),
            false => Ids::new(),
        };
        if let Some(oldest) = oldest_listed {
            ids.retain(|id| *id >= oldest);
        }
        let at = ids.partition_point(|id| *id < ride_id);
        ids.insert(at, ride_id).map_err(|_| StoreError::Full)?;
        let held = Held { log, ids };
        save(media, &held)?;
        self.held = held;
        self.store = Store::Kept;
        Ok(())
    }

    /// Whether `ride`, a card ride `index` lists, leaves the device's
    /// lists: the phone confirmed it, it is closed and not the ride `open`,
    /// and [`KEEP`] newer rides `index` lists are not `hidden`. Nothing
    /// leaves until the index is complete and the file read for `log`, the
    /// log the card holds now.
    pub fn retires(
        &self,
        log: Option<u64>,
        open: Option<u32>,
        index: &Index,
        hidden: impl Fn(&Activity) -> bool,
        ride: &Activity,
    ) -> bool {
        let Some(log) = log else {
            return false;
        };
        if !index.done()
            || ride.end.is_none()
            || open == Some(ride.ride_id)
            || !self.holds(log, ride.ride_id)
        {
            return false;
        }
        index
            .rides()
            .rev()
            .filter(|kept| !hidden(kept))
            .nth(KEEP - 1)
            .is_some_and(|oldest_kept| ride.start_slot < oldest_kept.start_slot)
    }
}

#[cfg(test)]
mod tests;
