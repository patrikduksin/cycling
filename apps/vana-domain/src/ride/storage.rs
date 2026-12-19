//! Ride layout adapter over an exclusively borrowed byte reservation.

use crate::ride::log::Commit;
use crate::ride::log::SECTOR_SIZE;
use crate::ride::log::SLOT_SIZE;
use crate::ride::log::Sector;
use crate::ride::log::Slot;
use device_api::storage::AccessError;
use device_api::storage::Geometry;
use device_api::storage::OwnedFlash;
use device_api::storage::checked_range;
use firmware_services::storage::AppStorage;

pub trait RideStorage {
    type Error;
    /// The ride reservation: its size, which sets the journal's sectors and
    /// slots, and whether it survives power-off.
    fn ride_geometry(&mut self) -> Geometry;
    fn ride_sectors(&mut self) -> usize {
        crate::ride::log::sectors(self.ride_geometry().capacity)
    }
    fn ride_slots(&mut self) -> usize {
        self.ride_sectors() * crate::ride::log::SLOTS_PER_SECTOR
    }
    fn ride_read_sector(&mut self, sector: usize, output: &mut Sector) -> Result<(), Self::Error>;
    fn ride_read_slot(&mut self, slot: usize, output: &mut Slot) -> Result<(), Self::Error>;
    fn ride_erase_sector(&mut self, sector: usize) -> Result<(), Self::Error>;
    fn ride_write_slot(&mut self, slot: usize, data: &Slot) -> Result<(), Self::Error>;
    fn ride_commit_slot(&mut self, slot: usize, commit: &Commit) -> Result<(), Self::Error>;
    /// The reservation that keeps the internal journal's rides the rider
    /// deleted (`kept::hidden`); a storage without one answers as absent.
    fn hidden_region(&mut self) -> impl OwnedFlash + '_ {
        device_api::Absent
    }
}

fn journal_offset<E>(
    geometry: Geometry,
    index: usize,
    stride: usize,
    within: usize,
    length: usize,
) -> Result<usize, AccessError<E>> {
    let offset = index
        .checked_mul(stride)
        .and_then(|v| v.checked_add(within))
        .ok_or(AccessError::OutOfBounds)?;
    let journal = crate::ride::log::sectors(geometry.capacity) * SECTOR_SIZE;
    checked_range(journal, offset, length, 1)?;
    Ok(offset)
}

impl<B: OwnedFlash> RideStorage for AppStorage<'_, B> {
    type Error = AccessError<B::Error>;
    fn ride_geometry(&mut self) -> Geometry {
        self.data().geometry()
    }
    fn ride_read_sector(&mut self, sector: usize, output: &mut Sector) -> Result<(), Self::Error> {
        let at = journal_offset(self.ride_geometry(), sector, SECTOR_SIZE, 0, output.0.len())?;
        self.data()
            .read(at, &mut output.0)
            .map_err(AccessError::Device)
    }
    fn ride_read_slot(&mut self, slot: usize, output: &mut Slot) -> Result<(), Self::Error> {
        let at = journal_offset(self.ride_geometry(), slot, SLOT_SIZE, 0, output.0.len())?;
        self.data()
            .read(at, &mut output.0)
            .map_err(AccessError::Device)
    }
    fn ride_erase_sector(&mut self, sector: usize) -> Result<(), Self::Error> {
        let at = journal_offset(self.ride_geometry(), sector, SECTOR_SIZE, 0, SECTOR_SIZE)?;
        self.data()
            .erase(at, SECTOR_SIZE)
            .map_err(AccessError::Device)
    }
    fn ride_write_slot(&mut self, slot: usize, data: &Slot) -> Result<(), Self::Error> {
        let at = journal_offset(self.ride_geometry(), slot, SLOT_SIZE, 0, data.0.len())?;
        self.data()
            .program(at, &data.0)
            .map_err(AccessError::Device)
    }
    fn ride_commit_slot(&mut self, slot: usize, commit: &Commit) -> Result<(), Self::Error> {
        let at = journal_offset(
            self.ride_geometry(),
            slot,
            SLOT_SIZE,
            SLOT_SIZE - 4,
            commit.0.len(),
        )?;
        self.data()
            .program(at, &commit.0)
            .map_err(AccessError::Device)
    }
    fn hidden_region(&mut self) -> impl OwnedFlash + '_ {
        self.hidden()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Backend;
    impl OwnedFlash for Backend {
        fn availability(
            &self,
            _region: device_api::storage::Region,
        ) -> device_api::observation::Availability {
            device_api::observation::Availability::Ready
        }
        type Error = ();
        fn geometry(&self, _: device_api::storage::Region) -> Geometry {
            Geometry {
                capacity: crate::ride::log::REGION_SIZE,
                program_size: 4,
                erase_size: 4096,
                durable: true,
            }
        }
        fn read(
            &mut self,
            _: device_api::storage::Region,
            _: usize,
            _: &mut [u8],
        ) -> Result<(), ()> {
            panic!("out of range read reached media")
        }
        fn program(
            &mut self,
            _: device_api::storage::Region,
            _: usize,
            _: &[u8],
        ) -> Result<(), ()> {
            panic!("out of range program reached media")
        }
        fn erase(&mut self, _: device_api::storage::Region, _: usize, _: usize) -> Result<(), ()> {
            panic!("out of range erase reached media")
        }
    }
    #[test]
    fn invalid_ride_indices_never_reach_the_backend() {
        let mut backend = Backend;
        let mut store = AppStorage::new(&mut backend);
        for index in [crate::ride::log::SLOTS, usize::MAX] {
            assert_eq!(
                store.ride_read_slot(index, &mut Slot::default()),
                Err(AccessError::OutOfBounds)
            );
            assert_eq!(
                store.ride_write_slot(index, &Slot::default()),
                Err(AccessError::OutOfBounds)
            );
            assert_eq!(
                store.ride_commit_slot(index, &crate::ride::log::commit_word()),
                Err(AccessError::OutOfBounds)
            );
        }
        for index in [crate::ride::log::SECTORS, usize::MAX] {
            assert_eq!(
                store.ride_read_sector(index, &mut Sector::default()),
                Err(AccessError::OutOfBounds)
            );
            assert_eq!(
                store.ride_erase_sector(index),
                Err(AccessError::OutOfBounds)
            );
        }
    }
}
