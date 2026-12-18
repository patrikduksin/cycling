use super::*;
use crate::ride::index::KEPT;
use crate::ride::log::{Entry, Kind, Slot, commit_word, encode as encode_slot};
use crate::testing::{Region, formatted, put};
use device_api::bulk::{Error as MediaError, OwnedInfo};
use std::vec::Vec;

const LOG: u64 = 0x5eed_0001;

fn slot(entry: &Entry) -> Slot {
    let mut slot = encode_slot(entry);
    slot.0[252..].copy_from_slice(&commit_word().0);
    slot
}

/// An index of rides `1..=rides`, each a START and a FINISH; the last one
/// left open when `open_last`.
fn index_of(rides: u32, open_last: bool) -> Index {
    let mut index = Index::new();
    for ride in 1..=rides {
        index.accept(Some(&slot(&Entry::event(Kind::Start, ride, 0, 0))));
        if !(open_last && ride == rides) {
            index.accept(Some(&slot(&Entry::event(Kind::Finish, ride, 1, 0))));
        }
    }
    index.finish();
    index
}

fn held(ids: &[u32]) -> Held {
    Held {
        log: LOG,
        ids: ids.iter().copied().collect(),
    }
}

fn bytes(held: &Held) -> std::vec::Vec<u8> {
    let mut out = [0; MAX_SIZE];
    let n = encode(held, &mut out);
    out[..n].to_vec()
}

/// The rides of `index` the device still lists, oldest first.
fn listed(on_phone: &OnPhone, index: &Index, open: Option<u32>, hidden: &[u32]) -> Vec<u32> {
    index
        .rides()
        .filter(|ride| !hidden.contains(&ride.ride_id))
        .filter(|ride| {
            !on_phone.retires(
                Some(LOG),
                open,
                index,
                |r| hidden.contains(&r.ride_id),
                ride,
            )
        })
        .map(|ride| ride.ride_id)
        .collect()
}

fn confirmed(ids: &[u32]) -> (OnPhone, Region) {
    let mut card = formatted();
    let mut on_phone = OnPhone::new();
    assert!(on_phone.service(true, &mut card, 0));
    for id in ids {
        on_phone.confirm(LOG, *id, None, &mut card, 0).unwrap();
    }
    (on_phone, card)
}

#[test]
fn the_file_round_trips_and_damage_or_another_version_is_refused() {
    let file = bytes(&held(&[2, 5, 9]));
    assert_eq!(file.len(), HEAD + 3 * ID_LENGTH + 4);
    assert_eq!(decode(&file).unwrap(), held(&[2, 5, 9]));
    assert_eq!(decode(&bytes(&held(&[]))).unwrap(), held(&[]));
    let mut damaged = file.clone();
    damaged[17] ^= 1;
    assert_eq!(decode(&damaged), Err(StoreError::Damaged));
    assert_eq!(decode(&file[..file.len() - 1]), Err(StoreError::Damaged));
    assert_eq!(
        decode(&bytes(&held(&[5, 2]))),
        Err(StoreError::Damaged),
        "ids are ascending"
    );
    let mut other = file.clone();
    other[4] = VERSION + 1;
    assert_eq!(decode(&other), Err(StoreError::Foreign));
    let full: std::vec::Vec<u32> = (1..=CAPACITY as u32).collect();
    assert_eq!(bytes(&held(&full)).len(), MAX_SIZE);
}

#[test]
fn only_confirmed_rides_beyond_the_newest_three_leave_the_list() {
    let index = index_of(6, false);
    let (on_phone, _) = confirmed(&[1, 3, 4, 5, 6]);
    // Ride 2 is not on the phone: it stays, though it is old.
    assert_eq!(listed(&on_phone, &index, None, &[]), [2, 4, 5, 6]);
    let (none, _) = confirmed(&[]);
    assert_eq!(listed(&none, &index, None, &[]), [1, 2, 3, 4, 5, 6]);
    let (all, _) = confirmed(&[1, 2, 3, 4, 5, 6]);
    assert_eq!(listed(&all, &index, None, &[]), [4, 5, 6]);
    // Three rides or fewer: every one stays, confirmed or not.
    assert_eq!(listed(&all, &index_of(3, false), None, &[]), [1, 2, 3]);
}

#[test]
fn hidden_rides_do_not_count_among_the_three_kept() {
    let index = index_of(6, false);
    let (all, _) = confirmed(&[1, 2, 3, 4, 5, 6]);
    assert_eq!(listed(&all, &index, None, &[5]), [3, 4, 6]);
}

#[test]
fn the_open_ride_and_an_incomplete_index_never_leave() {
    let (all, _) = confirmed(&[1, 2, 3, 4, 5, 6]);
    let mut partial = Index::new();
    for ride in 1..=6 {
        partial.accept(Some(&slot(&Entry::event(Kind::Start, ride, 0, 0))));
        partial.accept(Some(&slot(&Entry::event(Kind::Finish, ride, 1, 0))));
    }
    assert!(!partial.done());
    assert_eq!(listed(&all, &partial, None, &[]), [1, 2, 3, 4, 5, 6]);
    let index = index_of(6, false);
    let first = index.rides().next().unwrap();
    assert!(!all.retires(Some(LOG), Some(1), &index, |_| false, first));
    assert!(!all.retires(None, None, &index, |_| false, first), "no log");
    assert!(!all.retires(Some(LOG + 1), None, &index, |_| false, first));
    let mut open = *first;
    open.end = None;
    assert!(!all.retires(Some(LOG), None, &index, |_| false, &open));
}

#[test]
fn ids_of_another_log_go_with_the_next_confirmation() {
    let (mut on_phone, mut card) = confirmed(&[1, 2]);
    assert!(on_phone.holds(LOG, 1));
    assert!(
        !on_phone.holds(LOG + 1, 1),
        "a new log's ride 1 is not ours"
    );
    on_phone.confirm(LOG + 1, 3, None, &mut card, 0).unwrap();
    assert_eq!(load(&mut card).unwrap().log, LOG + 1);
    assert_eq!(load(&mut card).unwrap().ids.as_slice(), &[3]);
    assert!(!on_phone.holds(LOG, 1) && on_phone.holds(LOG + 1, 3));
}

#[test]
fn a_full_file_makes_room_only_below_the_oldest_listed_ride() {
    let all: std::vec::Vec<u32> = (1..=CAPACITY as u32).collect();
    let (mut on_phone, mut card) = confirmed(&all);
    let next = CAPACITY as u32 + 1;
    assert_eq!(
        on_phone.confirm(LOG, next, None, &mut card, 0),
        Err(StoreError::Full),
        "nothing is known to be unlisted"
    );
    assert_eq!(
        on_phone.confirm(LOG, next, Some(1), &mut card, 0),
        Err(StoreError::Full)
    );
    assert_eq!(load(&mut card).unwrap().ids.len(), CAPACITY, "unchanged");
    on_phone.confirm(LOG, next, Some(3), &mut card, 0).unwrap();
    let ids = load(&mut card).unwrap().ids;
    assert_eq!((ids[0], ids[ids.len() - 1]), (3, next));
    assert_eq!(KEPT, CAPACITY);
}

#[test]
fn the_file_reads_back_after_a_restart() {
    let (_, mut card) = confirmed(&[4, 2]);
    let mut reopened = OnPhone::new();
    assert!(reopened.reading());
    reopened.service(true, &mut card, 0);
    assert!(reopened.holds(LOG, 2) && reopened.holds(LOG, 4));
    assert!(!reopened.holds(LOG, 3));
}

#[test]
fn a_foreign_file_is_kept_and_no_ride_leaves() {
    let mut card = formatted();
    let mut foreign = bytes(&held(&[1, 2]));
    foreign[4] = VERSION + 1;
    put(&mut card, FILE, &foreign);
    let mut on_phone = OnPhone::new();
    on_phone.service(true, &mut card, 0);
    assert_eq!(on_phone.store(), Store::Foreign);
    assert!(!on_phone.holds(LOG, 1));
    assert_eq!(
        on_phone.confirm(LOG, 3, None, &mut card, 0),
        Err(StoreError::Foreign)
    );
    assert_eq!(save(&mut card, &held(&[3])), Err(StoreError::Foreign));
    assert_eq!(load(&mut card), Err(StoreError::Foreign));
}

#[test]
fn a_damaged_file_holds_nothing_and_the_next_confirmation_replaces_it() {
    let mut card = formatted();
    let mut damaged = bytes(&held(&[1, 2]));
    damaged[17] ^= 1;
    put(&mut card, FILE, &damaged);
    let mut on_phone = OnPhone::new();
    on_phone.service(true, &mut card, 0);
    assert_eq!(on_phone.store(), Store::Damaged);
    assert!(!on_phone.holds(LOG, 1));
    on_phone.confirm(LOG, 3, None, &mut card, 0).unwrap();
    assert_eq!(load(&mut card).unwrap(), held(&[3]));
}

#[test]
fn without_a_file_store_nothing_is_kept_until_the_card_is_ready() {
    let mut blank = Region::default();
    let mut on_phone = OnPhone::new();
    on_phone.service(false, &mut blank, 0);
    assert_eq!(on_phone.store(), Store::Unavailable);
    assert_eq!(
        on_phone.confirm(LOG, 1, None, &mut blank, 0),
        Err(StoreError::Unavailable)
    );
    let mut card = formatted();
    assert!(!on_phone.service(false, &mut card, 0), "still not ready");
    assert!(on_phone.service(true, &mut card, 0), "read once it is");
    assert_eq!(on_phone.store(), Store::Kept);
}

/// A card whose power is cut at its `cut_at`th write from now: that sector
/// is left torn, and every later write fails, as after power-off.
struct Cut {
    card: Region,
    writes: u64,
    cut_at: Option<u64>,
}

impl ReadWrite for Cut {
    fn entropy(&mut self) -> u64 {
        0
    }
    fn owned_info(&mut self) -> Result<OwnedInfo, MediaError> {
        self.card.owned_info()
    }
    fn owned_read(&mut self, index: u64, out: &mut [u8]) -> Result<(), MediaError> {
        self.card.owned_read(index, out)
    }
    fn owned_write(&mut self, index: u64, input: &[u8]) -> Result<(), MediaError> {
        let write = self.writes;
        self.writes += 1;
        match self.cut_at {
            Some(at) if write == at => {
                let mut torn = [0u8; SECTOR_SIZE];
                torn[..SECTOR_SIZE / 2].copy_from_slice(&input[..SECTOR_SIZE / 2]);
                torn[SECTOR_SIZE / 2..].fill(0xA5);
                self.card.owned_write(index, &torn)?;
                Err(MediaError::Failed)
            }
            Some(at) if write > at => Err(MediaError::Failed),
            _ => self.card.owned_write(index, input),
        }
    }
}

#[test]
fn a_power_cut_at_any_write_of_a_confirmation_leaves_the_ids_before_or_after_it() {
    let (_, before_card) = confirmed(&[1, 2, 3]);
    let writes = {
        let mut card = Cut {
            card: before_card.clone(),
            writes: 0,
            cut_at: None,
        };
        let mut on_phone = OnPhone::new();
        on_phone.service(true, &mut card, 0);
        on_phone.confirm(LOG, 4, None, &mut card, 0).unwrap();
        card.writes
    };
    assert!(writes > 0);
    for at in 0..writes {
        let mut card = Cut {
            card: before_card.clone(),
            writes: 0,
            cut_at: Some(at),
        };
        let mut on_phone = OnPhone::new();
        on_phone.service(true, &mut card, 0);
        assert!(on_phone.confirm(LOG, 4, None, &mut card, 0).is_err());
        assert!(
            !on_phone.holds(LOG, 4),
            "cut at {at}: a write that failed never counts"
        );
        // Power returns: the store holds the ids before or after.
        let mut card = card.card;
        let found = load(&mut card).unwrap_or_else(|e| panic!("cut at {at}: {e:?}"));
        assert!(
            found == held(&[1, 2, 3]) || found == held(&[1, 2, 3, 4]),
            "cut at {at}: {found:?}"
        );
        let mut reopened = OnPhone::new();
        reopened.service(true, &mut card, 0);
        reopened.confirm(LOG, 5, None, &mut card, 0).unwrap();
        assert!(reopened.holds(LOG, 5) && reopened.holds(LOG, 1));
    }
}
