use crate::ride::laps::Marks;
use crate::ride::log::{SAMPLES_PER_BATCH, Sample};

#[cfg_attr(test, derive(Clone, Hash))]
pub(super) struct Batch {
    samples: heapless::Vec<Sample, SAMPLES_PER_BATCH>,
    pub(super) laps: Marks,
}

impl Batch {
    pub(super) const fn new() -> Self {
        Self {
            samples: heapless::Vec::new(),
            laps: Marks::new(),
        }
    }
}

impl Default for Batch {
    fn default() -> Self {
        Self::new()
    }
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

    /// A full batch takes nothing, and keeps its lap marks.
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

#[derive(Clone, Copy)]
#[cfg_attr(not(target_os = "none"), derive(Debug))]
#[cfg_attr(test, derive(Hash))]
pub(super) struct Slots {
    len: usize,
    next: usize,
}

impl Slots {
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

    pub(super) fn advance(&mut self) {
        self.next = (self.next + 1).min(self.len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ride::log::LapStart;

    #[test]
    fn a_full_batch_takes_no_sample_and_keeps_its_lap_marks() {
        let mut batch = Batch::default();
        for at in 0..SAMPLES_PER_BATCH as u64 {
            assert!(batch.take(Sample::default(), at * 1_000));
        }
        batch.laps.push(LapStart::Manual);
        assert!(!batch.take(Sample::default(), 9_000));
        assert_eq!(batch.len(), SAMPLES_PER_BATCH);
        assert!(batch.laps.lap_waiting());
        batch.clear();
        assert!(batch.take(Sample::default(), 9_000));
        assert_eq!(batch.stored()[0].lap, Some(LapStart::Manual));
    }
}
