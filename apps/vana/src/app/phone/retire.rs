//! The card rides that leave the device's lists once the phone holds them
//! (`kept::on_phone`): the phone's confirmation of one, by its newest
//! export's receipt and CRC, and the one log line for each that leaves.
use super::Work;
use crate::app::Runtime;
use crate::app::sync::Confirmed;
use device_api::bulk::ReadWrite;
use firmware_services::why;
use vana_domain::kept::hidden::Key;
use vana_domain::ride::index::{Activity, KEPT};
use vana_domain::ride::medium::Medium;

/// What decides which card rides leave the lists: the bulk log the card
/// holds now, by its store id, and the ride open on it.
#[derive(Clone, Copy)]
pub(in crate::app) struct CardLog {
    log: Option<u64>,
    open: Option<u32>,
}

impl CardLog {
    pub(in crate::app) fn log(self) -> Option<u64> {
        self.log
    }
}

/// The card rides the log named as leaving the lists, so each is named
/// once. The first look after boot only learns those that had left.
pub(super) struct Retired {
    log: Option<u64>,
    ids: heapless::Vec<u32, KEPT>,
    pub(super) primed: bool,
}

impl Retired {
    pub(super) const fn new() -> Self {
        Self {
            log: None,
            ids: heapless::Vec::new(),
            primed: false,
        }
    }
}

impl Work {
    /// A card ride the phone holds that newer listed ones have pushed out
    /// of the device's lists.
    fn retires(&self, ride: &Activity, card: CardLog) -> bool {
        let hidden = |ride: &Activity| self.hides(&Key::of(Medium::Bulk, ride));
        let index = &self.indexes[1];
        self.on_phone
            .retires(card.log, card.open, index, hidden, ride)
    }

    /// No list shows the ride: hidden, or on the phone and retired here.
    pub(in crate::app) fn gone(&self, medium: Medium, ride: &Activity, card: CardLog) -> bool {
        self.hides(&Key::of(medium, ride)) || medium == Medium::Bulk && self.retires(ride, card)
    }
}

impl Runtime {
    /// The bulk log the card holds now and the ride open on it.
    pub(in crate::app) fn card_log(&self) -> CardLog {
        CardLog {
            log: self.ride.bulk_media().log().map(|log| log.store_id()),
            open: self.ride.bulk().open_ride_id(),
        }
    }

    /// Log each card ride that has left the lists since the last look,
    /// once. Nothing is decided here: the lists ask `Work::gone`.
    pub(in crate::app) fn note_retired(&mut self) {
        let card = self.card_log();
        let Some(work) = self.phone.work.as_deref_mut() else {
            return;
        };
        if work.on_phone.reading() || work.hidden.reading() || !work.indexes[1].done() {
            return;
        }
        if work.retired.log != card.log {
            work.retired.log = card.log;
            work.retired.ids.clear();
        }
        let primed = work.retired.primed;
        work.retired.primed = true;
        let mut left = heapless::Vec::<(u32, usize), KEPT>::new();
        for ride in work.indexes[1].rides() {
            if work.retires(ride, card) && !work.retired.ids.contains(&ride.ride_id) {
                let _ = left.push((ride.ride_id, ride.start_slot));
            }
        }
        for (ride_id, start_slot) in left {
            if work.retired.ids.is_full() {
                work.retired.ids.remove(0);
            }
            let _ = work.retired.ids.push(ride_id);
            if primed {
                why!("rides.retired", ride = ride_id, slot = start_slot);
                log::info!(
                    target: "phone",
                    "VANA_RIDES retire ride={ride_id} slot={start_slot} on_phone=1"
                );
            }
        }
    }

    /// The phone holds a whole copy of a card ride, as its newest export's
    /// receipt and CRC prove: kept on FILES before it counts. Without that
    /// export (another download since, or a restart) the phone downloads
    /// the ride again, and nothing changes here.
    #[inline(never)]
    pub(super) fn synced_card(
        &mut self,
        id: u32,
        (start_slot, ride_id): (usize, u32),
        (receipt, crc): (u32, u16),
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        let Some(log) = self.card_log().log else {
            return self.reply(id, 404, Some(r#"{"error":"not_protected"}"#));
        };
        if self.phone.w().on_phone.holds(log, ride_id) {
            return self.reply(id, 204, None);
        }
        let ride = (log, start_slot, ride_id);
        if self.sync.confirms_card(ride, receipt, crc) != Confirmed::Synced {
            return self.reply(id, 409, Some(r#"{"error":"not_this_export"}"#));
        }
        let work = self.phone.w();
        let index = &work.indexes[1];
        let oldest = index
            .done()
            .then(|| index.rides().next().map(|ride| ride.ride_id))
            .flatten();
        let kept = work.on_phone.confirm(log, ride_id, oldest, bulk, now);
        why!("phone.synced_card", ride = ride_id, failed = kept.err());
        if let Err(error) = kept {
            log::warn!(target: "phone", "VANA_PHONE synced_not_kept ride={ride_id} error={error:?}");
            return self.reply(id, 503, Some(r#"{"error":"storage"}"#));
        }
        self.sync.card_kept(ride);
        log::info!(target: "phone", "VANA_PHONE synced ride={ride_id} medium=bulk");
        self.note_retired();
        self.display.redraw();
        self.reply(id, 204, None);
    }
}
