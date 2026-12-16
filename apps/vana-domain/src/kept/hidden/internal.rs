//! The internal journal's hidden rides, in the two sectors of internal flash
//! that `Region::Hidden` reserves for them, so a device without a card
//! keeps them. The region is a [`Journal`] (`C606`, version 2) of its own:
//! its newest committed record holds the bytes of the card's
//! `hidden-rides.dat` (magic `VHID`, version 1), with keys of the internal
//! journal (`i`) only.
//!
//! Erased sectors hold no record and hide nothing. Sectors that are no
//! journal of this format, a record that is not `VHID`, a `VHID` of another
//! version, or one longer than this version writes, are foreign: never
//! written over, and nothing more is hidden while they stay. A `VHID` record
//! of this version that does not decode is damaged: it hides nothing, and
//! the next hide replaces it. A sector a cut left torn gives way to the
//! other, which holds the record before it.
use super::{CAPACITY, Key, Keys, MAGIC, MAX_SIZE, StoreError, decode, encode};
use device_api::storage::{OwnedFlash, Region};
use firmware_services::storage::{Error, Journal, Record, SECTOR_COUNT, Tip};

/// The newest record's keys, and the scan the next save follows: none when
/// the journal could not be read.
#[inline(never)]
pub fn load(flash: impl OwnedFlash) -> (Option<Tip>, Result<Keys, StoreError>) {
    load_in(&mut Journal::new(flash, Region::Hidden))
}

/// Store `keys` after the record `tip` names, in one commit; the scan that
/// names it. A save that failed but committed reads back as saved.
#[inline(never)]
pub fn save(flash: impl OwnedFlash, tip: Tip, keys: &[Key]) -> Result<Tip, StoreError> {
    save_in(&mut Journal::new(flash, Region::Hidden), tip, keys)
}

/// Drop every key, as the internal journal's ride ids start over. Writes
/// only when the record holds one; a foreign or damaged record is left as
/// it is.
#[inline(never)]
pub fn forget(flash: impl OwnedFlash) -> Result<(), StoreError> {
    let mut journal = Journal::new(flash, Region::Hidden);
    match load_in(&mut journal) {
        (Some(tip), Ok(keys)) if !keys.is_empty() => save_in(&mut journal, tip, &[]).map(drop),
        (_, Ok(_) | Err(StoreError::Damaged)) => Ok(()),
        (_, Err(error)) => Err(error),
    }
}

fn load_in<F: OwnedFlash>(journal: &mut Journal<F>) -> (Option<Tip>, Result<Keys, StoreError>) {
    let mut bytes = [0; MAX_SIZE];
    let read = match read(journal, &mut bytes) {
        // A commit word a cut left marginal read whole, then torn: the save
        // behind it was whole, so commit it again and read again.
        Err(Error::ReadbackFailed) => {
            for sector in 0..SECTOR_COUNT {
                let _ = journal.recommit(sector);
            }
            read(journal, &mut bytes)
        }
        read => read,
    };
    match read {
        Ok((tip, None)) => (Some(tip), Ok(Keys::new())),
        Ok((tip, Some(record))) => (Some(tip), keys(&bytes[..record.length])),
        Err(error) => (None, Err(refused(error))),
    }
}

fn save_in<F: OwnedFlash>(
    journal: &mut Journal<F>,
    tip: Tip,
    keys: &[Key],
) -> Result<Tip, StoreError> {
    let mut bytes = [0; MAX_SIZE];
    let n = encode(keys, &mut bytes);
    let mut after = tip;
    match journal.save_after(&mut after, &bytes[..n]) {
        Ok(_) => Ok(after),
        Err(error) => match load_in(journal) {
            (Some(tip), Ok(stored)) if stored[..] == keys[..keys.len().min(CAPACITY)] => Ok(tip),
            _ => Err(refused(error)),
        },
    }
}

/// One scan, and the newest record it names read into `output`.
fn read<F: OwnedFlash>(
    journal: &mut Journal<F>,
    output: &mut [u8],
) -> Result<(Tip, Option<Record>), Error<F::Error>> {
    let tip = journal.tip()?;
    Ok((tip, journal.read(tip, output)?))
}

fn keys(bytes: &[u8]) -> Result<Keys, StoreError> {
    if bytes.get(..MAGIC.len()) != Some(&MAGIC[..]) {
        return Err(StoreError::Foreign);
    }
    decode(bytes)
}

fn refused<E>(error: Error<E>) -> StoreError {
    match error {
        Error::UnrecognizedJournal | Error::OutputTooSmall => StoreError::Foreign,
        Error::UnsupportedGeometry => StoreError::Unavailable,
        Error::PayloadTooLarge => StoreError::Full,
        Error::Flash(_) | Error::ReadbackFailed | Error::NoRecord => StoreError::Media,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::JournalFlash;
    use firmware_services::storage::{HEADER_SIZE, SECTOR_SIZE};

    fn key(ride_id: u32) -> Key {
        Key {
            journal: b'i',
            ride_id,
            start_slot: ride_id * 100,
            start_s: 1_789_000_000 + ride_id,
        }
    }

    fn region() -> JournalFlash {
        JournalFlash::of(Region::Hidden)
    }

    fn saved(flash: &mut JournalFlash, keys: &[Key]) {
        let (tip, held) = load(&mut *flash);
        held.unwrap();
        save(&mut *flash, tip.unwrap(), keys).unwrap();
    }

    /// A record of `payload` straight into the journal, whatever it holds.
    fn record(flash: &mut JournalFlash, payload: &[u8]) {
        Journal::new(&mut *flash, Region::Hidden)
            .save(payload)
            .unwrap();
    }

    #[test]
    fn an_erased_region_hides_nothing_and_writes_nothing() {
        let mut flash = region();
        let (tip, keys) = load(&mut flash);
        assert!(tip.is_some() && tip.unwrap().newest().is_none());
        assert_eq!(keys.unwrap().len(), 0);
        assert_eq!(forget(&mut flash), Ok(()));
        assert_eq!(flash.mutations, 0, "nothing to forget");
        assert!(flash.bytes.iter().all(|byte| *byte == 0xff));
    }

    #[test]
    fn keys_survive_a_reopen_and_each_save_takes_the_other_sector() {
        let mut flash = region();
        saved(&mut flash, &[key(1)]);
        let first = flash.bytes.clone();
        saved(&mut flash, &[key(1), key(2)]);
        assert_eq!(
            first[..SECTOR_SIZE],
            flash.bytes[..SECTOR_SIZE],
            "the first record stays while the second goes beside it"
        );
        assert_ne!(first[SECTOR_SIZE..], flash.bytes[SECTOR_SIZE..]);
        saved(&mut flash, &[key(3)]);
        assert_ne!(first[..SECTOR_SIZE], flash.bytes[..SECTOR_SIZE]);
        let mut reopened = JournalFlash::of(Region::Hidden);
        reopened.bytes = flash.bytes.clone();
        assert_eq!(load(&mut reopened).1.unwrap().as_slice(), &[key(3)]);
        let payload = &reopened.bytes[HEADER_SIZE..HEADER_SIZE + 4];
        assert_eq!(payload, MAGIC, "the card file's record, in the journal");
    }

    #[test]
    fn a_damaged_sector_gives_way_to_the_other() {
        let mut flash = region();
        saved(&mut flash, &[key(1)]);
        saved(&mut flash, &[key(1), key(2)]);
        // The newest record, in the second sector, loses a payload bit.
        flash.bytes[SECTOR_SIZE + HEADER_SIZE + 9] ^= 1;
        assert_eq!(load(&mut flash).1.unwrap().as_slice(), &[key(1)]);
        saved(&mut flash, &[key(1), key(4)]);
        assert_eq!(load(&mut flash).1.unwrap().as_slice(), &[key(1), key(4)]);
    }

    #[test]
    fn a_damaged_record_hides_nothing_and_the_next_save_replaces_it() {
        let mut flash = region();
        let mut damaged = [0; MAX_SIZE];
        let n = encode(&[key(1)], &mut damaged);
        damaged[10] ^= 1;
        record(&mut flash, &damaged[..n]);
        let (tip, keys) = load(&mut flash);
        assert_eq!(keys, Err(StoreError::Damaged));
        assert_eq!(forget(&mut flash), Ok(()), "left as it is");
        save(&mut flash, tip.unwrap(), &[key(2)]).unwrap();
        assert_eq!(load(&mut flash).1.unwrap().as_slice(), &[key(2)]);
    }

    #[test]
    fn another_version_magic_or_journal_is_foreign_and_never_written_over() {
        let mut other = [0; MAX_SIZE];
        let n = encode(&[key(1)], &mut other);
        other[4] = super::super::VERSION + 1;
        let mut longer = std::vec![0; MAX_SIZE + 1];
        longer[..4].copy_from_slice(MAGIC);
        for payload in [&other[..n], b"VCRS\x01".as_slice(), &longer] {
            let mut flash = region();
            record(&mut flash, payload);
            assert_eq!(load(&mut flash).1, Err(StoreError::Foreign), "{payload:?}");
            let before = flash.bytes.clone();
            assert_eq!(forget(&mut flash), Err(StoreError::Foreign));
            assert_eq!(flash.bytes, before);
        }
        // Bytes of no journal, such as a stock image's.
        let mut flash = region();
        flash.bytes[..8].copy_from_slice(b"stockimg");
        flash.bytes[SECTOR_SIZE..SECTOR_SIZE + 8].copy_from_slice(b"stockimg");
        let before = flash.bytes.clone();
        assert_eq!(load(&mut flash), (None, Err(StoreError::Foreign)));
        assert_eq!(forget(&mut flash), Err(StoreError::Foreign));
        assert_eq!(flash.bytes, before);
    }

    #[test]
    fn forget_drops_every_key_and_a_reopen_finds_none() {
        let mut flash = region();
        saved(&mut flash, &[key(1), key(2)]);
        assert_eq!(forget(&mut flash), Ok(()));
        let (tip, keys) = load(&mut flash);
        assert_eq!(keys.unwrap().len(), 0);
        assert!(
            tip.unwrap().newest().is_some(),
            "an empty record, not an erase"
        );
    }

    #[test]
    fn without_the_region_nothing_is_kept() {
        assert_eq!(
            load(device_api::Absent),
            (None, Err(StoreError::Unavailable))
        );
        assert_eq!(forget(device_api::Absent), Err(StoreError::Unavailable));
    }

    #[test]
    fn a_save_cut_by_power_leaves_the_old_keys_or_the_new() {
        use crate::testing::{Cut, Rng};
        let mut rng = Rng::new(7);
        for seed in 0..200 {
            let mut flash = region();
            saved(&mut flash, &[key(1)]);
            flash.cut = Some(Cut {
                at: flash.mutations + rng.below(4),
                seed: rng.next(),
            });
            let (tip, _) = load(&mut flash);
            let _ = save(&mut flash, tip.unwrap(), &[key(1), key(2)]);
            for read in 0..4 {
                flash.power_on(seed * 4 + read);
                let held = load(&mut flash).1.unwrap();
                assert!(
                    held.as_slice() == [key(1)] || held.as_slice() == [key(1), key(2)],
                    "seed {seed} read {read}: {held:?}"
                );
            }
        }
    }
}
