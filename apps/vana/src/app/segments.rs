//! Live segments in the ride: the kept segments' index
//! (`kept::segments`), read at boot and when the card becomes ready, and
//! the engine (`ride::segment`) fed each fresh fix while a ride records.
//! An accept reads the offered segment's path from the card into PSRAM,
//! placed in the ride's frame. Screens read the state through
//! [`Runtime::segment`] and [`Runtime::segment_live`]; the terminal's
//! `SEGMENT` reports it and `SEGMENT ACCEPT` and `SEGMENT DISCARD` answer
//! the offer as the device's buttons will.
use super::Runtime;
use super::navigation::To;
use crate::screens::ride::RidePage;
use crate::screens::segment::{Note, Shown};
use device_api::bulk::ReadWrite;
use firmware_services::why;
use vana_domain::kept::segments::{self as store, Index, Kept};
use vana_domain::ride::course::follow;
use vana_domain::ride::current::Outing;
use vana_domain::ride::geo::distance;
use vana_domain::ride::segment::{Engine, Event, Fix, Live, PATH, Placed, State, Summary, Upload};
use vana_draw::chrome::Tone;

/// A fix this far on from the one before counts as moving, as following a
/// course reckons it.
const MOVING_M: f32 = 2.0;

/// Room for segments, beside the breadcrumb (PSRAM on the device): the
/// index, an upload as it streams in and the path of the attempt. All zero
/// bytes are valid.
#[repr(C)]
pub struct SegmentRoom {
    pub index: Index,
    pub upload: Upload,
    pub(super) path: [Placed; PATH],
}

impl SegmentRoom {
    pub const fn new() -> Self {
        Self {
            index: Index::new(),
            upload: Upload::new(),
            path: [Placed {
                east: 0.0,
                north: 0.0,
                along: 0.0,
                ele_dm: 0,
            }; PATH],
        }
    }
}

impl Default for SegmentRoom {
    fn default() -> Self {
        Self::new()
    }
}

/// The segments kept and the engine of the ride under way.
pub struct SegmentWork {
    pub(super) room: &'static mut SegmentRoom,
    pub(super) engine: Engine,
    pub(super) kept: Kept,
    /// Points of the attempt's path in `room.path`.
    pub(super) path_len: u16,
    outing: Option<Outing>,
    last_fix_ms: Option<u64>,
    last_at: Option<(f32, f32)>,
    /// START was pressed: the next service reads the path and accepts.
    pub(super) accept: bool,
    /// What the offer or the segment page shows, refreshed before a frame.
    pub(super) shown: Shown,
    /// The last finished attempt and when it finished, for its note.
    pub(super) note: Option<(u64, Note)>,
}

#[cfg(not(target_os = "none"))]
impl why::State for SegmentWork {
    fn fields(&self, out: &mut why::Fields<'_>) {
        out.field("kept", &self.kept);
        out.field("segments", &self.room.index.entries().len());
        out.field("engine", &self.engine);
        out.field("path_len", &self.path_len);
        out.field("outing", &self.outing);
        out.field("last_fix_ms", &self.last_fix_ms);
        out.field("accept", &self.accept);
        out.field("note", &self.note);
    }
}

impl SegmentWork {
    /// The segments' state in `room`, which may be zeroed memory.
    pub fn new(room: &'static mut SegmentRoom) -> Self {
        Self {
            room,
            engine: Engine::new(),
            kept: Kept::default(),
            path_len: 0,
            outing: None,
            last_fix_ms: None,
            last_at: None,
            accept: false,
            shown: Shown::EMPTY,
            note: None,
        }
    }

    pub(super) fn path(&self) -> &[Placed] {
        &self.room.path[..usize::from(self.path_len)]
    }

    /// The store changed: the ride's engine starts over on it.
    pub(super) fn changed(&mut self) {
        self.engine.reset();
        self.path_len = 0;
        self.accept = false;
        self.note = None;
    }
}

impl Runtime {
    /// Without room for segments none is kept or offered.
    pub fn attach_segments(&mut self, work: &'static mut SegmentWork) {
        self.segments = Some(work);
    }

    /// Read the kept segments while unread, and once the card is ready.
    pub(super) fn service_segments(&mut self, media: &mut impl ReadWrite, now: u64) {
        let ready = self.ride.bulk().status().usable();
        let Some(work) = self.segments.as_deref_mut() else {
            return;
        };
        if work.kept.service(ready, media, &mut work.room.index, now) {
            log::info!(
                target: "sdk.segment",
                "read store={} segments={}",
                work.kept.store.name(),
                work.room.index.entries().len()
            );
            work.changed();
        }
        if core::mem::take(&mut work.accept)
            && let Err(error) = self.accept_segment(media)
        {
            log::warn!(target: "sdk.segment", "start_failed error={error}");
            self.navigation.toast("SEGMENT NOT READ", Tone::Alert, now);
        }
    }

    /// Give the engine the ride's newest fix, once.
    #[inline(never)]
    pub(super) fn observe_segments(&mut self, now: u64) {
        let Some(work) = self.segments.as_deref_mut() else {
            return;
        };
        let outing = self.ride.outing();
        if outing != work.outing {
            work.changed();
            work.outing = outing;
            work.last_fix_ms = None;
            work.last_at = None;
        }
        if outing.is_none() {
            return;
        }
        let Some((frame, at, taken_ms, heading)) =
            self.track.as_deref().and_then(|track| track.last_fix())
        else {
            return;
        };
        if work.last_fix_ms == Some(taken_ms) {
            return;
        }
        let travelled = work.last_at.map(|last| distance(last, at));
        work.last_fix_ms = Some(taken_ms);
        work.last_at = Some(at);
        let speed = self.readings.live.speed_mm_s;
        let fix = Fix {
            at,
            heading,
            moving: travelled.is_some_and(|m| m >= MOVING_M) && speed.is_none_or(follow::moving),
            taken_ms,
        };
        let tally = self.ride.totals().tally();
        let path = &work.room.path[..usize::from(work.path_len)];
        let event = work
            .engine
            .observe(fix, work.room.index.entries(), &frame, path, tally);
        let Some(event) = event else {
            return;
        };
        why!("segment.event", event, now);
        log::info!(target: "sdk.segment", "event={event:?} state={:?}", work.engine.state());
        match (event, *work.engine.state()) {
            (Event::Started, _) => self.navigation.go(To::RidePage(RidePage::Segment)),
            (Event::Finished, State::Finished(finish)) => {
                let pr_ms = self
                    .segment_summary(finish.segment)
                    .and_then(Summary::pr_ms);
                let note = Note {
                    elapsed_ms: finish.elapsed_ms,
                    pr_ms,
                    delta_ms: finish.pr_delta_ms,
                    distance_m: finish.distance_m,
                };
                if let Some(work) = self.segments.as_deref_mut() {
                    work.note = Some((now, note));
                }
            }
            (Event::Abandoned, _) => self.navigation.toast("OFF SEGMENT", Tone::Warn, now),
            _ => {}
        }
        let Some(work) = self.segments.as_deref_mut() else {
            return;
        };
        if matches!(event, Event::Ignored | Event::Finished | Event::Abandoned) {
            work.path_len = 0;
        }
        self.display.redraw();
    }

    /// Accept the segment offered: read its path and start its attempt,
    /// backdated to its start line once crossed.
    pub(super) fn accept_segment(
        &mut self,
        media: &mut impl ReadWrite,
    ) -> Result<(), &'static str> {
        let Some(work) = self.segments.as_deref_mut() else {
            return Err("STATE");
        };
        let Some(k) = work.engine.offered() else {
            return Err("STATE");
        };
        let Some((frame, ..)) = self.track.as_deref().and_then(|track| track.last_fix()) else {
            return Err("STATE");
        };
        let entry = work.room.index.entries()[usize::from(k)];
        match store::load(media, &entry, &frame, &mut work.room.path) {
            Ok(n) => work.path_len = n as u16,
            Err(error) => {
                log::warn!(target: "sdk.segment", "path_not_read id={} error={error:?}", entry.summary.id);
                work.engine.discard();
                return Err("STATE");
            }
        }
        let path = &work.room.path[..usize::from(work.path_len)];
        if !work.engine.accept(&entry.summary, path) {
            return Err("STATE");
        }
        why!("segment.accepted", id = entry.summary.id);
        self.navigation.go(To::RidePage(RidePage::Segment));
        self.display.redraw();
        Ok(())
    }

    /// Discard the offer or the attempt: that segment is not offered again
    /// this ride.
    pub(super) fn discard_segment(&mut self) -> bool {
        let Some(work) = self.segments.as_deref_mut() else {
            return false;
        };
        let discarded = work.engine.discard();
        if discarded {
            work.path_len = 0;
            why!("segment.discarded");
            self.display.redraw();
        }
        discarded
    }

    /// The live segment's state; none without room for segments.
    pub fn segment(&self) -> Option<&State> {
        self.segments.as_deref().map(|work| work.engine.state())
    }

    /// The attempt's figures at `now`, during one.
    pub fn segment_live(&self, now: u64) -> Option<Live> {
        let work = self.segments.as_deref()?;
        work.engine.live(now, work.path())
    }

    /// The kept segment at `place` among them, as the state names it.
    pub fn segment_summary(&self, place: u8) -> Option<&Summary> {
        let work = self.segments.as_deref()?;
        let entry = work.room.index.entries().get(usize::from(place))?;
        Some(&entry.summary)
    }

    /// The attempt's path placed in the ride's frame, for its profile.
    pub fn segment_path(&self) -> &[Placed] {
        self.segments.as_deref().map_or(&[], |work| work.path())
    }

    /// The segments kept, as last read or changed.
    pub fn segments(&self) -> Option<&Index> {
        self.segments.as_deref().map(|work| &work.room.index)
    }
}
