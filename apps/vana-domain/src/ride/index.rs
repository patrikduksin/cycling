//! The rides a journal holds, found by reading its slots once, for lists
//! that need every ride rather than the four summaries a catalog keeps.
//!
//! An index is fed slots in order, one at a time, so a caller can spread a
//! large bulk log over many service steps. It keeps the newest `KEPT` rides,
//! each with the averages and the climb its samples give, by the ride
//! totals' rules.

use crate::ride::log::{self, Kind, MAX_STEP_MS, Slot};
use crate::ride::totals::Totals;

/// Rides an index keeps; older ones drop out first.
pub const KEPT: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Saved,
    Recovered,
    Full,
    /// The next ride started, or the journal ended, without a terminal record.
    Interrupted,
}

impl End {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Saved => "saved",
            Self::Recovered => "recovered",
            Self::Full => "full",
            Self::Interrupted => "interrupted",
        }
    }
}

/// One ride as an index found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Activity {
    pub ride_id: u32,
    pub start_slot: usize,
    /// UTC of the ride's start, from its first dated sample.
    pub start_utc_ms: Option<u64>,
    pub active_ms: u64,
    /// Wheel-speed distance; none without a wheel sensor.
    pub distance_mm: Option<u64>,
    pub samples: u32,
    pub with_position: u32,
    pub with_power: u32,
    pub with_heart: u32,
    /// Mean watts over the seconds with power, zeros included.
    pub avg_power: Option<u16>,
    pub normalized_power: Option<u16>,
    pub avg_heart_bpm: Option<u16>,
    /// Climbed, by the recorded altitude; none without one.
    pub ascent_dm: Option<u32>,
    pub end: Option<End>,
    previous_active_ms: Option<u64>,
    dated: bool,
}

impl Activity {
    fn new(ride_id: u32, start_slot: usize) -> Self {
        Self {
            ride_id,
            start_slot,
            start_utc_ms: None,
            active_ms: 0,
            distance_mm: None,
            samples: 0,
            with_position: 0,
            with_power: 0,
            with_heart: 0,
            avg_power: None,
            normalized_power: None,
            avg_heart_bpm: None,
            ascent_dm: None,
            end: None,
            previous_active_ms: Some(0),
            dated: false,
        }
    }
}

#[derive(Clone)]
#[cfg_attr(not(target_os = "none"), derive(Debug))]
pub struct Index {
    next: usize,
    rides: heapless::Deque<Activity, KEPT>,
    open: Option<Activity>,
    /// The open ride's totals, for its averages and climb.
    totals: Totals,
    /// Rides seen in total, including those dropped.
    seen: u32,
    done: bool,
}

impl Default for Index {
    fn default() -> Self {
        Self::new()
    }
}

impl Index {
    pub const fn new() -> Self {
        Self {
            next: 0,
            rides: heapless::Deque::new(),
            open: None,
            totals: Totals::new(),
            seen: 0,
            done: false,
        }
    }

    /// Start over in place, without a large temporary.
    pub fn reset(&mut self) {
        self.next = 0;
        self.rides.clear();
        self.open = None;
        self.totals = Totals::new();
        self.seen = 0;
        self.done = false;
    }

    /// The next slot to feed.
    pub fn next_slot(&self) -> usize {
        self.next
    }

    pub fn done(&self) -> bool {
        self.done
    }

    pub fn seen(&self) -> u32 {
        self.seen
    }

    /// Feed slot `self.next_slot()`; `None` for a slot the medium could not
    /// read as a container, which counts as invalid.
    pub fn accept(&mut self, slot: Option<&Slot>) {
        self.next += 1;
        let Some(entry) = slot.and_then(log::decode) else {
            return;
        };
        if entry.kind == Kind::Start {
            self.close(End::Interrupted);
            self.open = Some(Activity::new(entry.ride_id, self.next - 1));
            self.totals = Totals::new();
            self.seen += 1;
            return;
        }
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if entry.ride_id != open.ride_id {
            return;
        }
        open.active_ms = open.active_ms.max(entry.active_ms);
        match entry.kind {
            Kind::Samples => {
                for sample in &entry.samples[..usize::from(entry.count)] {
                    if !open.dated
                        && let Some(offset) =
                            sample.utc_ms.and_then(|u| u.checked_sub(sample.active_ms))
                    {
                        open.start_utc_ms = Some(offset);
                        open.dated = true;
                    }
                    let elapsed = sample
                        .active_ms
                        .saturating_sub(open.previous_active_ms.unwrap_or(sample.active_ms))
                        .min(MAX_STEP_MS);
                    open.previous_active_ms = Some(sample.active_ms);
                    let step = sample
                        .speed_mm_s
                        .map(|speed| u64::from(speed) * elapsed / 1000);
                    if let Some(step) = step {
                        open.distance_mm = Some(open.distance_mm.unwrap_or(0) + step);
                    }
                    self.totals.add(elapsed, step.unwrap_or(0), sample, None);
                    if let Some(altitude) = sample.altitude {
                        self.totals.follow_altitude_dm(altitude.dm());
                    }
                    open.samples += 1;
                    open.with_position += u32::from(sample.location_e7.is_some());
                    open.with_power += u32::from(sample.power_watts.is_some());
                    open.with_heart += u32::from(sample.heart_bpm.is_some());
                }
            }
            Kind::Resume => open.previous_active_ms = Some(entry.active_ms),
            Kind::Pause | Kind::Start => {}
            Kind::Finish => self.close(End::Saved),
            Kind::Recovered => self.close(End::Recovered),
            Kind::Full => self.close(End::Full),
        }
    }

    fn close(&mut self, end: End) {
        if let Some(mut ride) = self.open.take() {
            let totals = &self.totals;
            ride.end = Some(end);
            ride.avg_power = totals.avg_power();
            ride.normalized_power = totals.normalized_power();
            ride.avg_heart_bpm = totals.avg_heart_bpm();
            ride.ascent_dm = totals.altitude_dm().map(|_| totals.ascent_dm());
            if self.rides.is_full() {
                self.rides.pop_front();
            }
            let _ = self.rides.push_back(ride);
        }
    }

    /// Every slot up to the journal's end was fed.
    pub fn finish(&mut self) {
        // A ride still open at the end is the ride being recorded, or one
        // recovery has not closed yet: list it as interrupted.
        self.close(End::Interrupted);
        self.done = true;
    }

    /// Rides found, oldest first.
    pub fn rides(&self) -> impl DoubleEndedIterator<Item = &Activity> {
        self.rides.iter()
    }

    pub fn find(&self, start_slot: usize, ride_id: u32) -> Option<&Activity> {
        self.rides
            .iter()
            .find(|ride| ride.start_slot == start_slot && ride.ride_id == ride_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ride::log::{Entry, Sample, commit_word, encode};

    fn slot(entry: &Entry) -> Slot {
        let mut slot = encode(entry);
        slot.0[252..].copy_from_slice(&commit_word().0);
        slot
    }

    fn sample(active_ms: u64) -> Sample {
        Sample {
            active_ms,
            utc_ms: Some(1_789_000_000_000 + active_ms),
            speed_mm_s: Some(10_000),
            power_watts: Some(180),
            ..Sample::default()
        }
    }

    #[test]
    fn finds_rides_their_start_distance_and_end() {
        let slots = [
            slot(&Entry::event(Kind::Start, 1, 0, 0)),
            slot(&Entry::batch(1, 1, &[sample(1_000), sample(2_000)]).unwrap()),
            slot(&Entry::event(Kind::Pause, 1, 2, 2_000)),
            slot(&Entry::event(Kind::Resume, 1, 3, 2_000)),
            slot(&Entry::batch(1, 4, &[sample(3_000)]).unwrap()),
            slot(&Entry::event(Kind::Finish, 1, 5, 3_000)),
            Slot([0x11; 256]),
            slot(&Entry::event(Kind::Start, 2, 0, 0)),
            slot(&Entry::batch(2, 1, &[sample(1_000)]).unwrap()),
            slot(&Entry::event(Kind::Start, 3, 0, 0)),
        ];
        let mut index = Index::default();
        for slot in &slots {
            index.accept(Some(slot));
        }
        index.accept(None);
        index.finish();
        let rides: std::vec::Vec<_> = index.rides().copied().collect();
        assert_eq!(rides.len(), 3);
        assert_eq!(rides[0].start_slot, 0);
        assert_eq!(rides[0].end, Some(End::Saved));
        assert_eq!(rides[0].distance_mm, Some(30_000));
        assert_eq!(rides[0].samples, 3);
        assert_eq!(rides[0].with_power, 3);
        assert_eq!(rides[0].start_utc_ms, Some(1_789_000_000_000));
        assert_eq!(rides[0].active_ms, 3_000);
        assert_eq!(rides[0].avg_power, Some(180));
        assert_eq!(rides[0].avg_heart_bpm, None);
        assert_eq!(rides[0].ascent_dm, None, "no altitude was recorded");
        assert_eq!(rides[1].end, Some(End::Interrupted));
        assert_eq!(rides[2].start_slot, 9);
        assert!(index.find(7, 2).is_some());
        assert!(index.find(7, 1).is_none());
        assert_eq!(index.next_slot(), slots.len() + 1);
    }

    #[test]
    fn each_ride_keeps_its_own_averages_and_climb() {
        let climbing = |active_ms: u64, bpm: u16, metres: i32| Sample {
            heart_bpm: Some(bpm),
            power_watts: Some(200),
            altitude: Some(crate::ride::log::Altitude::from_dm(metres * 10)),
            ..sample(active_ms)
        };
        let samples: std::vec::Vec<Sample> = (1..=40)
            .map(|second| {
                climbing(
                    second * 1_000,
                    140 + (second % 2) as u16 * 10,
                    second as i32,
                )
            })
            .collect();
        let mut index = Index::default();
        index.accept(Some(&slot(&Entry::event(Kind::Start, 1, 0, 0))));
        for (seq, batch) in samples.chunks(4).enumerate() {
            let entry = Entry::batch(1, seq as u32 + 1, batch).unwrap();
            index.accept(Some(&slot(&entry)));
        }
        index.accept(Some(&slot(&Entry::event(Kind::Finish, 1, 11, 40_000))));
        index.accept(Some(&slot(&Entry::event(Kind::Start, 2, 0, 0))));
        index.accept(Some(&slot(&Entry::event(Kind::Finish, 2, 1, 0))));
        index.finish();
        let rides: std::vec::Vec<_> = index.rides().copied().collect();
        assert_eq!(rides[0].avg_power, Some(200));
        assert_eq!(rides[0].normalized_power, Some(200));
        assert_eq!(rides[0].avg_heart_bpm, Some(145));
        assert_eq!(rides[0].ascent_dm, Some(390), "1 m up to 40 m");
        assert_eq!(
            (
                rides[1].avg_power,
                rides[1].avg_heart_bpm,
                rides[1].ascent_dm
            ),
            (None, None, None),
            "the next ride starts from nothing"
        );
    }

    #[test]
    fn a_journal_gap_counts_no_more_than_the_odometer_step() {
        let fast = |active_ms| Sample {
            speed_mm_s: Some(u32::MAX),
            ..sample(active_ms)
        };
        let mut index = Index::default();
        for entry in [
            Entry::event(Kind::Start, 1, 0, 0),
            Entry::batch(1, 1, &[fast(1_000), fast(1 << 40)]).unwrap(),
            Entry::event(Kind::Finish, 1, 2, 1 << 40),
        ] {
            index.accept(Some(&slot(&entry)));
        }
        index.finish();
        let ride = index.rides().next().unwrap();
        assert_eq!(ride.distance_mm, Some(u64::from(u32::MAX) * 4));
    }

    #[test]
    fn keeps_the_newest_rides() {
        let mut index = Index::default();
        for ride in 0..(KEPT as u32 + 5) {
            index.accept(Some(&slot(&Entry::event(Kind::Start, ride + 1, 0, 0))));
            index.accept(Some(&slot(&Entry::event(Kind::Finish, ride + 1, 1, 0))));
        }
        index.finish();
        assert_eq!(index.rides().count(), KEPT);
        assert_eq!(index.rides().next().unwrap().ride_id, 6);
        assert_eq!(index.seen(), KEPT as u32 + 5);
    }
}
