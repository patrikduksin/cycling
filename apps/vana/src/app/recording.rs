//! The glue of one recording pass. `Runtime::record` runs `Ride`'s pass steps
//! and does between them what only the runtime can, in the order
//! `ride::current` describes.
use super::Runtime;
use device_api::bulk::ReadWrite;
use vana_domain::ride::log::{Sample, Status};
use vana_domain::ride::medium::Medium;
use vana_domain::ride::settle::{self, Saved};
use vana_domain::ride::storage::RideStorage;

impl Runtime {
    /// Where both ride journals stood when their boot scans ended; `None`
    /// while either still scans. A scan step writes nothing, so this is the
    /// media as they were at power-on.
    pub fn journals_at_boot(&self) -> Option<vana_domain::ride::current::Journals> {
        self.ride.journals_at_boot()
    }

    pub fn recorder_busy(&self) -> bool {
        self.ride.busy()
    }

    /// Rides on a volatile journal that the phone has not confirmed: every
    /// controlled way of losing RAM waits until this is false.
    pub fn holds_unsynced(&self) -> bool {
        self.sync.count() > 0
    }

    /// Pause or resume the ride from its speed source (see `ride::auto`),
    /// through the same request path as the buttons.
    pub(super) fn auto_control(&mut self, now: u64) {
        // A ride moving to internal media keeps its automatic pause: the
        // continuation passes through Ready and Recording before it pauses.
        // An unread host completion is the host's own and stays put.
        if self.ride.pending() || self.ride.moving() {
            return;
        }
        let motion = self.readings.motion;
        let pedaling = self.readings.pedaling;
        // END RIDE? holds the pause as AUTO PAUSE off would: riding on only
        // reminds, so the ride never resumes under the question.
        let asking = self.navigation.page() == crate::screens::workout::Page::EndRide;
        let automatic = self.preferences.options.auto_pause && !asking;
        if let Some(call) = self.ride.auto_update(now, motion, pedaling, automatic) {
            self.ride_auto(call, now);
        }
    }

    pub(super) fn record(
        &mut self,
        store: &mut impl RideStorage,
        bulk: &mut impl ReadWrite,
        now: u64,
        sample: Sample,
    ) {
        let clock = self.latency_clock;
        let clock = &|| clock.map_or(now, |clock| clock());
        let serviced = self.ride.service(store, bulk, now, sample, clock);
        for medium in serviced.reset.into_iter().flatten() {
            // The reset has reported its outcome already; a card that
            // refuses keeps the old records, as a card that is out does.
            let _ = settle::reset(medium, bulk, store.hidden_region());
            self.relist(medium);
        }
        if self.ride.open_pass(&serviced, now, &sample) {
            self.notices.clear_lap_toast();
            self.training.player = self.training.start();
            self.training.events.clear();
            // The last workout's summary belongs to the ride it ended with.
            self.training.last = None;
            self.ride
                .set_laps_by_distance(self.training.player.is_none());
        }
        self.protect_open_ride();
        let ended = self.ride.finish_pass();
        let (ride, player) = (&self.ride, self.training.player.as_ref());
        let saved = |medium: Medium| Saved {
            medium,
            summary: ride
                .recorder(medium)
                .summaries()
                .iter()
                .flatten()
                .last()
                .copied(),
            player,
        };
        let finished = ended.iter().any(Option::is_some);
        settle::settle(ended.map(|ended| ended.map(saved)), bulk);
        self.ride.after_settle(now);
        // The ride saved its workout's record: the next ride is free.
        if finished {
            self.revise_for_phone();
            let played = self.training.player.is_some();
            self.leave_workout();
            if played && let Err(error) = self.clear_today(bulk) {
                log::warn!(target: "workout", "VANA_WORKOUT today_not_cleared error={error:?}");
            }
        }
        // Stamp milestones after the synchronous writes, so their cost shows:
        // storage once neither journal scans, recording once the ride does.
        let done = clock().max(now);
        let ride = &self.ride;
        if serviced.was_scanning && !ride.scanning() {
            let status = ride.recorder(ride.medium()).status();
            self.timing
                .storage(done, status.name(), status != Status::Error);
        }
        if ride.active().status() == Status::Recording {
            self.timing.recording(done);
        }
        self.ride_serviced(serviced.before, now);
    }
}
