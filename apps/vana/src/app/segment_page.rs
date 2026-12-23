//! The live segment on the screen: its offer over the ride page, which ACT
//! starts and MOVE or BACK discards, the attempt's ride page, which opens as
//! the attempt is accepted or starts and MOVE pages away from and back to,
//! and the note a finished attempt leaves in the toast band. What the offer
//! and the page show is refreshed before each frame into the segments' work
//! area (PSRAM on the device), so the frame's `View` only borrows it.
use super::Runtime;
use crate::compose::builtin::ScreenId;
use crate::compose::registry::SEGMENT_PROFILE;
use crate::screens::ride::RidePage;
use crate::screens::segment::{Note, Shown};
use crate::screens::workout::Page;
use firmware_services::why;
use vana_domain::ride::segment::State;

/// How long a finished attempt's note shows.
pub(super) const NOTE_MS: u64 = 15_000;

impl Runtime {
    /// The offer shows: on the ride, not paused, a segment offered.
    pub(super) fn segment_asks(&self) -> bool {
        self.navigation.page() == Page::Ride
            && !self.paused_screen_shown()
            && self
                .segments
                .as_deref()
                .is_some_and(|work| work.engine.offered().is_some())
    }

    /// A segment is armed or under way, so its page is in the deck.
    pub(super) fn segment_on(&self) -> bool {
        matches!(self.segment(), Some(State::Armed(_) | State::Active(_)))
    }

    /// Answer the offer: START asks the next service to read the segment's
    /// path and accept it, which needs the card; DISCARD drops it for the
    /// ride.
    pub(super) fn answer_segment(&mut self, yes: bool) {
        if !self.segment_asks() {
            why!("segment.unasked", yes);
            return;
        }
        why!("segment.answered", yes);
        if !yes {
            self.discard_segment();
            return;
        }
        if let Some(work) = self.segments.as_deref_mut() {
            work.accept = true;
        }
        self.display.redraw();
    }

    /// Fill what the offer or the segment page shows, while one shows.
    #[inline(never)]
    pub(super) fn refresh_segment(&mut self, now: u64) {
        let asks = self.segment_asks();
        let page = self.navigation.page() == Page::Ride
            && self.navigation.ride_page() == RidePage::Segment;
        if !asks && !page {
            return;
        }
        let rect = self
            .composition
            .laids()
            .get(ScreenId::RideSegment)
            .and_then(|laid| laid.box_of(SEGMENT_PROFILE));
        let live = self.segment_live(now);
        let Some(work) = self.segments.as_deref_mut() else {
            return;
        };
        let place = match work.engine.state() {
            State::Offered(offer) | State::Armed(offer) => offer.segment,
            State::Active(attempt) => attempt.segment,
            _ => return,
        };
        let Some(entry) = work.room.index.entries().get(usize::from(place)) else {
            return;
        };
        work.shown = Shown::of(&entry.summary, asks, live);
        if let Some(rect) = rect.filter(|_| !asks) {
            let path = &work.room.path[..usize::from(work.path_len)];
            let along = live.map_or(0.0, |live| live.along_m as f32);
            work.shown.profile.lay(path, along, rect);
        }
    }

    /// What the offer or the segment page shows, while one shows.
    pub(super) fn segment_shown(&self) -> Option<&Shown> {
        let work = self.segments.as_deref()?;
        let asks = work.shown.offer && self.segment_asks();
        let page = !work.shown.offer
            && self.navigation.ride_page() == RidePage::Segment
            && self.segment_on();
        (asks || page).then_some(&work.shown)
    }

    /// The note the last finished attempt leaves, while it shows.
    pub(super) fn segment_note(&self, now: u64) -> Option<Note> {
        let (at, note) = self.segments.as_deref()?.note?;
        (now.saturating_sub(at) < NOTE_MS).then_some(note)
    }
}
