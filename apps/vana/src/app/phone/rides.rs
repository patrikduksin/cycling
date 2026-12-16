//! What the RIDES page reads from the phone's indexes: the rides both
//! journals keep, newest first, without the hidden ones, and the hide it
//! asks for, which the next service step writes.
use super::{MEDIA, Readiness, Work, newer};
use crate::app::Runtime;
use crate::screens::workout::Page;
use device_api::bulk::ReadWrite;
use firmware_services::why;
use vana_domain::kept::StoreError;
use vana_domain::kept::hidden::Key;
use vana_domain::ride::index::Activity;
use vana_domain::ride::medium::Medium;
use vana_domain::ride::storage::RideStorage;

/// The rides the indexes list, newest first as `/api/activities` lists
/// them, without the hidden ones nor the one being hidden.
pub(in crate::app) struct Listed<'a> {
    work: &'a Work,
    taken: [usize; 2],
}

impl Iterator for Listed<'_> {
    type Item = (Medium, Activity);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let heads: [Option<Activity>; 2] = core::array::from_fn(|medium| {
                let rides = self.work.indexes[medium].rides();
                rides.rev().nth(self.taken[medium]).copied()
            });
            let medium = newer(heads.map(|ride| ride.map(|r| r.start_utc_ms)))?;
            let ride = heads[medium]?;
            self.taken[medium] += 1;
            let key = Key::of(MEDIA[medium], &ride);
            if !self.work.hidden.hides(&key) && self.work.hiding != Some(key) {
                return Some((MEDIA[medium], ride));
            }
        }
    }
}

/// How a hide the page asked for ended, until the page reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum Hid {
    Done,
    Failed(StoreError),
}

impl Runtime {
    /// The rides the page lists; none without the phone's memory.
    pub(in crate::app) fn listed_rides(&self) -> Option<Listed<'_>> {
        let work = self.phone.work.as_deref()?;
        Some(Listed {
            work,
            taken: [0; 2],
        })
    }

    /// The indexes or the hidden rides are still being read.
    pub(in crate::app) fn rides_reading(&self) -> bool {
        self.indexing()
    }

    /// The page opens: list again a journal that grew or failed since its
    /// index finished, as a ride may have ended while no phone was served.
    pub(in crate::app) fn relist_stale(&mut self) {
        for (index, medium) in MEDIA.into_iter().enumerate() {
            let Readiness::Ready(limit) = self.indexable(medium) else {
                continue;
            };
            if let Some(work) = self.phone.work.as_deref_mut() {
                let listed = &mut work.indexes[index];
                if listed.done() && listed.next_slot() != limit {
                    listed.reset();
                }
            }
        }
    }

    /// Hide `key` at the next service step; false without the phone's
    /// memory or while another hide waits.
    pub(in crate::app) fn ask_hide(&mut self, key: Key) -> bool {
        let Some(work) = self.phone.work.as_deref_mut() else {
            return false;
        };
        if work.hiding.is_some() {
            return false;
        }
        work.hiding = Some(key);
        work.hid = None;
        true
    }

    /// How the last hide ended, once: the page reads it.
    pub(in crate::app) fn take_hid(&mut self) -> Option<Hid> {
        self.phone.work.as_deref_mut()?.hid.take()
    }

    /// Write the hide the page asked for, saved before it counts.
    pub(super) fn hide_asked(
        &mut self,
        store: &mut impl RideStorage,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        let Some(work) = self.phone.work.as_deref_mut() else {
            return;
        };
        let Some(key) = work.hiding.take() else {
            return;
        };
        let Work {
            indexes, hidden, ..
        } = work;
        let listed = |key: &Key| {
            MEDIA
                .into_iter()
                .zip(indexes.iter())
                .any(|(medium, index)| index.rides().any(|ride| Key::of(medium, ride) == *key))
        };
        let result = hidden.hide(key, listed, bulk, store, now);
        why!(
            "rides.hide",
            ride = key.ride_id,
            journal = key.journal,
            failed = result.err()
        );
        work.hid = Some(match result {
            Ok(()) => Hid::Done,
            Err(error) => {
                log::warn!(target: "phone", "VANA_RIDES hide_failed error={error:?}");
                Hid::Failed(error)
            }
        });
        if result.is_ok() {
            self.revise_for_phone();
        }
        self.display.redraw();
    }

    /// Without a phone to serve, list rides while the RIDES page shows,
    /// and draw it again once they are listed.
    pub(super) fn index_for_page(
        &mut self,
        store: &mut impl RideStorage,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        if self.navigation.page() == Page::Rides && self.phone.work.is_some() {
            self.index_shown(store, bulk, now);
        }
    }

    /// One indexing step, which draws the RIDES page again when it ends the
    /// listing the page waits for.
    pub(super) fn index_shown(
        &mut self,
        store: &mut impl RideStorage,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        let reading = self.indexing();
        self.index_step(store, bulk, now);
        if reading && !self.indexing() && self.navigation.page() == Page::Rides {
            self.display.redraw();
        }
    }
}
