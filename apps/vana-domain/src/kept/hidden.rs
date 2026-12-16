//! The rides the rider deleted on the device, which the RIDES page and the
//! phone's listing leave out. Their records stay in the journal until it is
//! cleared; only this list of keys is written. One file on FILES,
//! `hidden-rides.dat`, beside the course.
//!
//! Persisted, little-endian:
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 0..4 | magic `VHID` |
//! | 4 | version, 1 |
//! | 5 | key length, 13 |
//! | 6 | keys `n`, up to [`CAPACITY`] |
//! | 7 | zero |
//! | 8.. | `n` keys of 13 bytes: journal (`i` internal, `b` bulk), then the ride id, its START slot and its start in UTC seconds (0 when unknown), u32 each |
//! | 8+13n.. | CRC32 of every byte before it |
//!
//! A key names a ride by what does not move while the journal keeps it, not
//! by its place in a list. A file of another version is foreign: it is never
//! read or written over, and nothing more can be hidden while it stays. A
//! file of this version that does not decode is damaged: it hides nothing,
//! and the next hide replaces it. Ride ids start over when a journal is
//! cleared, and [`forget`] then drops that journal's keys.
use super::{RETRY_MS, StoreError};
use crate::ride::index::Activity;
use crate::ride::{another_version, medium::Medium};
use device_api::bulk::{ReadWrite, SECTOR_SIZE};
use firmware_services::checksum::crc32;
use firmware_services::le::{get_u32, put_u32};
use firmware_services::{files, volume};

const FILE: &str = "hidden-rides.dat";
pub const VERSION: u8 = 1;
const MAGIC: &[u8; 4] = b"VHID";
const HEAD: usize = 8;
const KEY_LENGTH: usize = 13;
/// Keys kept, as many as an index lists of one journal.
pub const CAPACITY: usize = crate::ride::index::KEPT;
pub const MAX_SIZE: usize = HEAD + CAPACITY * KEY_LENGTH + 4;

/// One hidden ride.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// `b'i'` for the internal journal, `b'b'` for the bulk log.
    pub journal: u8,
    pub ride_id: u32,
    pub start_slot: u32,
    /// UTC seconds of the ride's start; 0 when it has none.
    pub start_s: u32,
}

impl Key {
    pub fn of(medium: Medium, ride: &Activity) -> Self {
        let start_s = ride.start_utc_ms.map_or(0, |ms| ms / 1000);
        Self {
            journal: medium.journal(),
            ride_id: ride.ride_id,
            start_slot: u32::try_from(ride.start_slot).unwrap_or(u32::MAX),
            start_s: u32::try_from(start_s).unwrap_or(u32::MAX),
        }
    }
}

pub type Keys = heapless::Vec<Key, CAPACITY>;

/// `keys` as the file's bytes into `out`; how many.
pub fn encode(keys: &[Key], out: &mut [u8; MAX_SIZE]) -> usize {
    let keys = &keys[..keys.len().min(CAPACITY)];
    out[..4].copy_from_slice(MAGIC);
    out[4] = VERSION;
    out[5] = KEY_LENGTH as u8;
    out[6] = keys.len() as u8;
    out[7] = 0;
    for (index, key) in keys.iter().enumerate() {
        let at = HEAD + index * KEY_LENGTH;
        out[at] = key.journal;
        put_u32(out, at + 1, key.ride_id);
        put_u32(out, at + 5, key.start_slot);
        put_u32(out, at + 9, key.start_s);
    }
    let body = HEAD + keys.len() * KEY_LENGTH;
    let crc = crc32(&out[..body]);
    put_u32(out, body, crc);
    body + 4
}

/// The keys `bytes` hold, or why they hold none.
pub fn decode(bytes: &[u8]) -> Result<Keys, StoreError> {
    if another_version(bytes, MAGIC, VERSION) {
        return Err(StoreError::Foreign);
    }
    let count = usize::from(*bytes.get(6).ok_or(StoreError::Damaged)?);
    let body = HEAD + count * KEY_LENGTH;
    if bytes.len() != body + 4
        || bytes[..4] != *MAGIC
        || bytes[5] != KEY_LENGTH as u8
        || bytes[7] != 0
        || count > CAPACITY
        || crc32(&bytes[..body]) != get_u32(bytes, body)
    {
        return Err(StoreError::Damaged);
    }
    Ok(bytes[HEAD..body]
        .as_chunks::<KEY_LENGTH>()
        .0
        .iter()
        .map(|key| Key {
            journal: key[0],
            ride_id: get_u32(key, 1),
            start_slot: get_u32(key, 5),
            start_s: get_u32(key, 9),
        })
        .collect())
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

/// The file's bytes into `out`, how many; none without a file.
fn read(
    store: &mut impl ReadWrite,
    dir: &files::Dir,
    out: &mut [u8; MAX_SIZE],
    sector: &mut files::Sector,
) -> Result<Option<usize>, StoreError> {
    let Some(entry) = dir.find(store, &name(), sector).map_err(error)? else {
        return Ok(None);
    };
    // One byte past the largest file, so a longer one reads as damaged.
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

fn keys_of(bytes: &[u8; MAX_SIZE], length: Option<usize>) -> Result<Keys, StoreError> {
    match length {
        None => Ok(Keys::new()),
        Some(n) if n > MAX_SIZE => match another_version(&bytes[..], MAGIC, VERSION) {
            true => Err(StoreError::Foreign),
            false => Err(StoreError::Damaged),
        },
        Some(n) => decode(&bytes[..n]),
    }
}

/// The stored keys; none when the store has no file.
#[inline(never)]
pub fn load(media: &mut impl ReadWrite) -> Result<Keys, StoreError> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(error)?;
    let mut bytes = [0; MAX_SIZE];
    let length = read(&mut store, &dir, &mut bytes, &mut sector)?;
    keys_of(&bytes, length)
}

/// Store `keys` in place of the file there, in one atomic commit, or delete
/// it when there are none. A foreign file is kept, and the save refused.
#[inline(never)]
pub fn save(media: &mut impl ReadWrite, keys: &[Key]) -> Result<(), StoreError> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(error)?;
    let mut bytes = [0; MAX_SIZE];
    let length = read(&mut store, &dir, &mut bytes, &mut sector)?;
    if let Err(StoreError::Foreign) = keys_of(&bytes, length) {
        return Err(StoreError::Foreign);
    }
    if keys.is_empty() {
        return match files::delete(&mut store, &name(), &mut sector) {
            Ok(()) | Err(files::Error::NotFound) => Ok(()),
            Err(failed) => Err(error(failed)),
        };
    }
    let n = encode(keys, &mut bytes);
    files::write(&mut store, &name(), &bytes[..n], &mut sector).map_err(error)?;
    Ok(())
}

/// Drop every key of `journal`, as its ride ids start over. Writes only
/// when the file holds one; a foreign or damaged file is left as it is.
pub fn forget(media: &mut impl ReadWrite, journal: u8) -> Result<(), StoreError> {
    let keys = match load(media) {
        Ok(keys) => keys,
        Err(StoreError::Damaged) => return Ok(()),
        Err(error) => return Err(error),
    };
    if keys.iter().all(|key| key.journal != journal) {
        return Ok(());
    }
    let kept: Keys = keys
        .into_iter()
        .filter(|key| key.journal != journal)
        .collect();
    save(media, &kept)
}

/// What the file held when it was last read or written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Store {
    /// Not read yet, or to be read again.
    #[default]
    Unread,
    /// The keys in memory are the stored ones, or there is no file.
    Kept,
    /// No card, no FILES volume or no formatted file store.
    Unavailable,
    /// A file of this version that does not decode: it hides nothing.
    Damaged,
    /// A file of another version: it hides nothing and stays.
    Foreign,
}

impl Store {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unread => "reading",
            Self::Kept => "kept",
            Self::Unavailable => "unavailable",
            Self::Damaged => "damaged",
            Self::Foreign => "foreign",
        }
    }
}

/// The hidden rides in memory, read from the file and written through it.
#[derive(Clone, Debug, Default)]
pub struct Hidden {
    keys: Keys,
    store: Store,
    retry_at: u64,
    /// The bulk medium was usable at the last service.
    card_ready: bool,
}

impl Hidden {
    pub const fn new() -> Self {
        Self {
            keys: Keys::new(),
            store: Store::Unread,
            retry_at: 0,
            card_ready: false,
        }
    }

    pub fn store(&self) -> Store {
        self.store
    }

    /// Read the file again at the next service: something else, such as a
    /// clear, may have changed it.
    pub fn reread(&mut self) {
        self.store = Store::Unread;
        self.retry_at = 0;
    }

    pub fn hides(&self, key: &Key) -> bool {
        self.keys.contains(key)
    }

    fn took(&mut self, result: Result<Keys, StoreError>, now: u64) {
        self.keys.clear();
        self.store = match result {
            Ok(keys) => {
                self.keys = keys;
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

    /// Read the file while it is unread, or once the card that was not
    /// ready is; `ready` says whether it is now. Whether it read.
    pub fn service(&mut self, ready: bool, media: &mut impl ReadWrite, now: u64) -> bool {
        if ready && !self.card_ready && self.store == Store::Unavailable {
            self.store = Store::Unread;
        }
        self.card_ready = ready;
        if self.store != Store::Unread || now < self.retry_at {
            return false;
        }
        let result = load(media);
        if let Err(error) = result {
            log::warn!(target: "sdk.hidden", "load_failed error={error:?}");
        }
        self.took(result, now);
        true
    }

    /// Hide `key`, saved before it counts. A full list makes room by
    /// dropping the oldest key `listed` no longer finds, else the oldest.
    pub fn hide(
        &mut self,
        key: Key,
        listed: impl Fn(&Key) -> bool,
        media: &mut impl ReadWrite,
        now: u64,
    ) -> Result<(), StoreError> {
        if self.hides(&key) {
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
        let mut keys = self.keys.clone();
        if keys.is_full() {
            let at = keys.iter().position(|key| !listed(key)).unwrap_or(0);
            keys.remove(at);
        }
        let _ = keys.push(key);
        save(media, &keys)?;
        self.keys = keys;
        self.store = Store::Kept;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{formatted, put};

    fn key(ride_id: u32) -> Key {
        Key {
            journal: b'b',
            ride_id,
            start_slot: ride_id * 100,
            start_s: 1_789_000_000 + ride_id,
        }
    }

    fn bytes(keys: &[Key]) -> std::vec::Vec<u8> {
        let mut out = [0; MAX_SIZE];
        let n = encode(keys, &mut out);
        out[..n].to_vec()
    }

    #[test]
    fn keys_round_trip_and_damage_is_refused() {
        let keys = [
            key(1),
            key(2),
            Key {
                journal: b'i',
                ..key(3)
            },
        ];
        let file = bytes(&keys);
        assert_eq!(file.len(), HEAD + 3 * KEY_LENGTH + 4);
        assert_eq!(decode(&file).unwrap().as_slice(), &keys);
        assert_eq!(decode(&bytes(&[])).unwrap().len(), 0);
        let mut damaged = file.clone();
        damaged[12] ^= 1;
        assert_eq!(decode(&damaged), Err(StoreError::Damaged));
        assert_eq!(decode(&file[..file.len() - 1]), Err(StoreError::Damaged));
        assert_eq!(decode(&[]), Err(StoreError::Damaged));
    }

    #[test]
    fn another_version_is_foreign() {
        let mut other = bytes(&[key(1)]);
        other[4] = VERSION + 1;
        assert_eq!(decode(&other), Err(StoreError::Foreign));
    }

    #[test]
    fn the_list_holds_its_capacity_and_drops_a_ride_no_longer_listed_first() {
        let mut card = formatted();
        let mut hidden = Hidden::new();
        assert!(hidden.service(true, &mut card, 0));
        assert_eq!(hidden.store(), Store::Kept);
        for ride in 1..=CAPACITY as u32 {
            hidden.hide(key(ride), |_| true, &mut card, 0).unwrap();
        }
        assert_eq!(load(&mut card).unwrap().len(), CAPACITY);
        let max = bytes(&load(&mut card).unwrap()).len();
        assert_eq!(max, MAX_SIZE);
        // Ride 5 has left the list: it makes room first.
        hidden
            .hide(key(40), |key| key.ride_id != 5, &mut card, 0)
            .unwrap();
        assert!(!hidden.hides(&key(5)) && hidden.hides(&key(1)) && hidden.hides(&key(40)));
        // Every ride still listed: the oldest goes.
        hidden.hide(key(41), |_| true, &mut card, 0).unwrap();
        assert!(!hidden.hides(&key(1)) && hidden.hides(&key(41)));
        assert_eq!(load(&mut card).unwrap().len(), CAPACITY);
    }

    #[test]
    fn hidden_rides_survive_a_reopen_and_a_clear_forgets_its_journal() {
        let mut card = formatted();
        let internal = Key {
            journal: b'i',
            ..key(7)
        };
        let mut hidden = Hidden::new();
        hidden.hide(key(3), |_| true, &mut card, 0).unwrap();
        hidden.hide(internal, |_| true, &mut card, 0).unwrap();
        let mut reopened = Hidden::new();
        reopened.service(true, &mut card, 0);
        assert!(reopened.hides(&key(3)) && reopened.hides(&internal));
        assert!(!reopened.hides(&key(4)));
        forget(&mut card, b'b').unwrap();
        assert_eq!(load(&mut card).unwrap().as_slice(), &[internal]);
        forget(&mut card, b'i').unwrap();
        assert!(load(&mut card).unwrap().is_empty());
        let mut sector = [0; SECTOR_SIZE];
        let mut store = volume::open(&mut card, &volume::FILES, &mut sector).unwrap();
        let dir = files::mount(&mut store, &mut sector).unwrap();
        assert_eq!(dir.find(&mut store, &name(), &mut sector), Ok(None));
    }

    #[test]
    fn a_foreign_file_is_refused_and_kept() {
        let mut card = formatted();
        let mut foreign = bytes(&[key(1)]);
        foreign[4] = VERSION + 1;
        put(&mut card, FILE, &foreign);
        let mut hidden = Hidden::new();
        hidden.service(true, &mut card, 0);
        assert_eq!(hidden.store(), Store::Foreign);
        assert!(!hidden.hides(&key(1)));
        assert_eq!(
            hidden.hide(key(2), |_| true, &mut card, 0),
            Err(StoreError::Foreign)
        );
        assert_eq!(save(&mut card, &[key(2)]), Err(StoreError::Foreign));
        assert_eq!(forget(&mut card, b'b'), Err(StoreError::Foreign));
        assert_eq!(load(&mut card), Err(StoreError::Foreign));
    }

    #[test]
    fn a_damaged_file_hides_nothing_and_the_next_hide_replaces_it() {
        let mut card = formatted();
        let mut damaged = bytes(&[key(1)]);
        damaged[10] ^= 1;
        put(&mut card, FILE, &damaged);
        let mut hidden = Hidden::new();
        hidden.service(true, &mut card, 0);
        assert_eq!(hidden.store(), Store::Damaged);
        assert_eq!(forget(&mut card, b'b'), Ok(()));
        hidden.hide(key(2), |_| true, &mut card, 0).unwrap();
        assert_eq!(load(&mut card).unwrap().as_slice(), &[key(2)]);
    }

    #[test]
    fn without_a_file_store_nothing_is_hidden_until_the_card_is_ready() {
        let mut blank = crate::testing::Region::default();
        let mut hidden = Hidden::new();
        hidden.service(false, &mut blank, 0);
        assert_eq!(hidden.store(), Store::Unavailable);
        assert_eq!(
            hidden.hide(key(1), |_| true, &mut blank, 0),
            Err(StoreError::Unavailable)
        );
        let mut card = formatted();
        assert!(!hidden.service(false, &mut card, 0), "still not ready");
        assert!(hidden.service(true, &mut card, 0), "read once it is");
        assert_eq!(hidden.store(), Store::Kept);
    }
}
