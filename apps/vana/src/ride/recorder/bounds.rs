//! The recorder's two bounded counts, whose fields only this module writes:
//! the samples waiting for their batch record, and the next slot to append.
use crate::ride::laps::Marks;
use crate::ride::log::{SAMPLES_PER_BATCH, Sample};

/// Samples waiting for one batch record, never more than it holds, and the
/// lap marks waiting for a sample of their own.
#[derive(Default)]
#[cfg_attr(test, derive(Clone, Hash))]
pub(super) struct Batch {
    samples: heapless::Vec<Sample, SAMPLES_PER_BATCH>,
    pub(super) laps: Marks,
}

impl Batch {
    pub(super) fn full(&self) -> bool {
        self.samples.is_full()
    }

    pub(super) fn len(&self) -> usize {
        self.samples.len()
    }

    pub(super) fn stored(&self) -> &[Sample] {
        &self.samples
    }

    pub(super) fn clear(&mut self) {
        self.samples.clear();
    }

    /// Store `sample` at `active_ms` with the oldest waiting lap mark; a full
    /// batch takes nothing and keeps its marks.
    pub(super) fn take(&mut self, sample: Sample, active_ms: u64) -> bool {
        if self.full() {
            return false;
        }
        let mut sample = sample.without_impossible_battery();
        sample.active_ms = active_ms;
        sample.lap = self.laps.pop();
        let _ = self.samples.push(sample);
        true
    }
}

/// The medium's slots, the reserved terminal slot included, and the next
/// one to append, which is never past them.
#[derive(Clone, Copy)]
#[cfg_attr(not(target_os = "none"), derive(Debug))]
#[cfg_attr(test, derive(Hash))]
pub(super) struct Slots {
    len: usize,
    next: usize,
}

impl Slots {
    /// What a scan found; a head past the medium reads as a full medium.
    pub(super) fn scanned(len: usize, next: usize) -> Self {
        Self {
            len,
            next: next.min(len),
        }
    }

    pub(super) fn empty(len: usize) -> Self {
        Self { len, next: 0 }
    }

    pub(super) fn len(self) -> usize {
        self.len
    }

    pub(super) fn next(self) -> usize {
        self.next
    }

    /// The next slot was appended.
    pub(super) fn advance(&mut self) {
        self.next = (self.next + 1).min(self.len);
    }
}
