//! The C606 eMMC, simulated sparsely. Written sectors outlive a power loss;
//! never-written sectors return stale bytes. A failed write leaves the
//! controller failed until the next boot, and every write is verified.
use crate::storage::StorageFault;
use device_api::bulk::{self, Error, OwnedInfo, ReadWrite, SECTOR_SIZE};
use firmware_services::trace::{Medium, StorageError, StorageOp};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

/// Sectors in the C606 eMMC, all of them cycling's.
pub const C606_SECTORS: u64 = 7_733_248;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Presence {
    /// The board has no bulk storage.
    #[default]
    Absent,
    /// The medium did not initialize this boot.
    Missing,
    Ready,
}

/// Fail the sector write after `after` succeed, counting each sector of a
/// run: `partial` bytes reach the sector, the run's earlier sectors are written,
/// then the controller stays failed until the next boot. With `power_cut`
/// the device lost power there, and internal flash fails with it.
#[derive(Clone, Copy, Debug)]
pub struct BulkFault {
    pub after: u32,
    pub partial: usize,
    pub power_cut: bool,
}

#[derive(Clone)]
struct Region {
    presence: Presence,
    sectors: u64,
    written: HashMap<u64, Box<[u8; SECTOR_SIZE]>>,
    fault: Option<BulkFault>,
    failed: bool,
    lost: crate::storage::PowerLost,
    reads: u64,
    writes: u64,
    /// Entropy state; it survives reboots like a hardware source would not repeat.
    entropy: u64,
    attempts: u32,
}

pub struct SimBulk {
    region: Rc<RefCell<Region>>,
    actor: Actor,
    tap: Option<crate::compare::Tap>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Actor {
    Device,
    Host,
}

impl Default for SimBulk {
    fn default() -> Self {
        Self::on(
            Rc::new(RefCell::new(Region {
                presence: Presence::Absent,
                sectors: C606_SECTORS,
                written: HashMap::new(),
                fault: None,
                failed: false,
                lost: Default::default(),
                reads: 0,
                writes: 0,
                entropy: 0x5eed,
                attempts: 0,
            })),
            Actor::Device,
        )
    }
}

/// What a region holds, to save it: the sectors written and the state a
/// boot keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub presence: Presence,
    pub sectors: u64,
    pub entropy: u64,
    pub written: Vec<(u64, [u8; SECTOR_SIZE])>,
}

impl SimBulk {
    fn on(region: Rc<RefCell<Region>>, actor: Actor) -> Self {
        Self {
            region,
            actor,
            tap: None,
        }
    }

    pub fn image(&self) -> Image {
        let region = self.region.borrow();
        let mut written: Vec<_> = region
            .written
            .iter()
            .map(|(&sector, bytes)| (sector, **bytes))
            .collect();
        written.sort_unstable_by_key(|&(sector, _)| sector);
        Image {
            presence: region.presence,
            sectors: region.sectors,
            entropy: region.entropy,
            written,
        }
    }

    pub fn restore(&self, image: &Image) {
        let mut region = self.region.borrow_mut();
        region.presence = image.presence;
        region.sectors = image.sectors;
        region.entropy = image.entropy;
        region.written = image
            .written
            .iter()
            .map(|&(sector, bytes)| (sector, Box::new(bytes)))
            .collect();
    }

    /// A separate region holding the same sectors and state.
    pub fn copy(&self) -> Self {
        Self::on(
            Rc::new(RefCell::new(self.region.borrow().clone())),
            Actor::Device,
        )
    }

    pub fn untapped(&self) -> Self {
        Self::on(self.region.clone(), self.actor)
    }

    /// The same region as a host reaches it over USB.
    pub fn host(&self) -> Self {
        Self::on(self.region.clone(), Actor::Host)
    }

    /// A host's copy of the sectors on a card that is present and working,
    /// whatever this boot's controller does.
    pub fn inspect(&self) -> Self {
        let copy = self.copy();
        {
            let mut region = copy.region.borrow_mut();
            region.presence = Presence::Ready;
            region.fault = None;
            region.failed = false;
            region.lost = Default::default();
        }
        Self::on(copy.region, Actor::Host)
    }

    /// A write fault is armed, or one failed the controller this boot.
    pub fn faulted(&self) -> bool {
        let region = self.region.borrow();
        region.fault.is_some() || region.failed
    }

    pub fn begin_pass(&self) {
        self.region.borrow_mut().attempts = 0;
    }

    pub fn presence(&self) -> Presence {
        self.region.borrow().presence
    }

    pub fn set_presence(&self, presence: Presence) {
        self.region.borrow_mut().presence = presence;
    }

    /// Another card's entropy source: it gives other values from now on.
    pub fn reseed_entropy(&self, seed: u64) {
        self.region.borrow_mut().entropy = seed | 1;
    }

    /// Shrink the region, to reach full media quickly.
    pub fn set_sectors(&self, sectors: u64) {
        self.region.borrow_mut().sectors = sectors;
    }

    pub fn fail(&self, fault: BulkFault) {
        self.region.borrow_mut().fault = Some(fault);
    }

    pub(crate) fn share_power(&self, lost: crate::storage::PowerLost) {
        self.region.borrow_mut().lost = lost;
    }

    /// Power returns: the controller recovers and faults clear.
    pub(crate) fn begin_boot(&self) {
        let mut region = self.region.borrow_mut();
        region.fault = None;
        region.failed = false;
    }

    pub(crate) fn tapped(self, tap: Option<crate::compare::Tap>) -> Self {
        Self { tap, ..self }
    }

    /// Taps the result of one command on a run of `count` sectors.
    fn fold_device_result(
        &self,
        op: StorageOp,
        sector: u64,
        count: usize,
        result: Result<(), Error>,
    ) -> Result<(), Error> {
        if let Some(tap) = &self.tap {
            let folded = result.map_err(StorageError::from_bulk);
            let len = (count * SECTOR_SIZE) as u64;
            tap.storage(Medium::Bulk, op, sector, len, folded);
        }
        result
    }

    fn attempt(&self, op: StorageOp, sector: u64, count: usize) -> Result<(), Error> {
        let answer = self
            .answer(op, sector, count)
            .map_err(|fault| fault.error.bulk());
        self.fold_device_result(op, sector, count, answer)
    }

    /// A digest of every sector written, to compare two media.
    pub fn digest(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let region = self.region.borrow();
        let mut sectors: Vec<_> = region.written.iter().collect();
        sectors.sort_unstable_by_key(|(sector, _)| **sector);
        let mut hasher = DefaultHasher::new();
        for (sector, bytes) in sectors {
            sector.hash(&mut hasher);
            bytes.hash(&mut hasher);
        }
        hasher.finish()
    }

    pub fn writes(&self) -> u64 {
        self.region.borrow().writes
    }

    pub fn reads(&self) -> u64 {
        self.region.borrow().reads
    }

    /// Damage a sector so it no longer verifies.
    pub fn corrupt(&self, sector: u64) {
        self.region
            .borrow_mut()
            .written
            .insert(sector, Box::new([0x5a; SECTOR_SIZE]));
    }

    pub fn sector(&self, sector: u64) -> [u8; SECTOR_SIZE] {
        let region = self.region.borrow();
        region
            .written
            .get(&sector)
            .map_or_else(|| stale(sector), |bytes| **bytes)
    }

    fn answer(&self, op: StorageOp, sector: u64, count: usize) -> Result<(), StorageFault> {
        let mut region = self.region.borrow_mut();
        let attempt = region.attempts;
        if self.actor == Actor::Device {
            region.attempts += 1;
        }
        let failure = |error: Error| StorageFault {
            medium: Medium::Bulk,
            attempt,
            op,
            at: sector,
            landed: 0,
            error: StorageError::from_bulk(error),
        };
        let fault = match region.presence {
            _ if region.lost.get() => Some(failure(Error::Unavailable)),
            Presence::Absent => Some(failure(Error::Unsupported)),
            Presence::Missing => Some(failure(Error::Unavailable)),
            Presence::Ready if region.failed => Some(failure(Error::Failed)),
            Presence::Ready => None,
        };
        if let Some(fault) = fault {
            return Err(fault);
        }
        let end = sector.checked_add(count as u64);
        if op != StorageOp::Info && end.is_none_or(|end| end > region.sectors) {
            return Err(failure(Error::Range));
        }
        Ok(())
    }
}

/// Deterministic leftovers of the filesystem that used to be here.
fn stale(sector: u64) -> [u8; SECTOR_SIZE] {
    let mut bytes = [0u8; SECTOR_SIZE];
    let mut state = sector.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1;
    for chunk in bytes.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk.copy_from_slice(&state.to_le_bytes());
    }
    bytes
}

impl ReadWrite for SimBulk {
    fn entropy(&mut self) -> u64 {
        let mut region = self.region.borrow_mut();
        let mut state = region.entropy;
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        region.entropy = state;
        state
    }
    fn owned_info(&mut self) -> Result<OwnedInfo, Error> {
        self.attempt(StorageOp::Info, 0, 0)?;
        Ok(OwnedInfo {
            start_sector: 0,
            sectors: self.region.borrow().sectors,
            sector_size: SECTOR_SIZE as u16,
        })
    }

    fn owned_read(&mut self, sector: u64, output: &mut [u8]) -> Result<(), Error> {
        let run = bulk::sectors_mut(output)?;
        self.attempt(StorageOp::Read, sector, run.len())?;
        self.region.borrow_mut().reads += run.len() as u64;
        for (at, output) in (sector..).zip(run) {
            *output = self.sector(at);
        }
        Ok(())
    }

    fn owned_write(&mut self, sector: u64, input: &[u8]) -> Result<(), Error> {
        let run = bulk::sectors(input)?;
        let written = self.write(sector, run);
        self.fold_device_result(StorageOp::Write, sector, run.len(), written)
    }
}

impl SimBulk {
    /// The run lands one sector after another, so a fault tears any sector
    /// of it and leaves the earlier ones written.
    fn write(&mut self, sector: u64, run: &[[u8; SECTOR_SIZE]]) -> Result<(), Error> {
        self.answer(StorageOp::Write, sector, run.len())
            .map_err(|fault| fault.error.bulk())?;
        for (at, input) in (sector..).zip(run) {
            let mut region = self.region.borrow_mut();
            if let Some(fault) = region.fault.as_mut() {
                if fault.after == 0 {
                    let partial = fault.partial.min(SECTOR_SIZE);
                    let power_cut = fault.power_cut;
                    region.lost.set(power_cut);
                    region.fault = None;
                    region.failed = true;
                    drop(region);
                    self.tear(at, input, partial);
                    return Err(Error::Failed);
                }
                fault.after -= 1;
            }
            region.written.insert(at, Box::new(*input));
            region.writes += 1;
        }
        Ok(())
    }

    fn tear(&self, sector: u64, input: &[u8; SECTOR_SIZE], partial: usize) {
        if partial == 0 {
            return;
        }
        let partial = partial.min(SECTOR_SIZE);
        let mut torn = self.sector(sector);
        torn[..partial].copy_from_slice(&input[..partial]);
        self.region
            .borrow_mut()
            .written
            .insert(sector, Box::new(torn));
    }
}
