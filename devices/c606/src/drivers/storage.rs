//! Sole physical flash owner. Reservations are fixed, never caller-selected.
//! No access to stock, boot metadata, eFuses or the vendor filesystem is exposed.
//!
//! A write or erase stalls the other core for each ROM call (esp-storage's
//! auto-park) and masks this core's interrupts across the whole call. The
//! stall can land while the other core holds the scheduler, heap or critical
//! section lock; an interrupt taken here before the unpark would spin on it
//! forever. Masked, the writer takes no lock until the other core runs again.

use device_api::storage::AccessError;
use device_api::storage::Geometry;
use device_api::storage::OwnedFlash;
use device_api::storage::Region;
use esp_storage::FlashStorage;
use esp_storage::FlashStorageError;

pub type Error = AccessError<FlashStorageError>;

pub struct Backend<'d> {
    flash: FlashStorage<'d>,
}

impl<'d> Backend<'d> {
    pub fn new(flash: esp_hal::peripherals::FLASH<'d>) -> Self {
        Self {
            flash: FlashStorage::new(flash).multicore_auto_park(),
        }
    }
    fn address(
        base: u32,
        capacity: usize,
        offset: usize,
        length: usize,
        alignment: usize,
    ) -> Result<u32, Error> {
        device_api::storage::checked_range(capacity, offset, length, alignment)?;
        let relative = u32::try_from(offset).map_err(|_| AccessError::OutOfBounds)?;
        base.checked_add(relative).ok_or(AccessError::OutOfBounds)
    }
    fn region(region: Region) -> (u32, usize) {
        crate::fitted::owned(region)
    }
}

impl OwnedFlash for Backend<'_> {
    type Error = Error;
    fn availability(&self, _region: Region) -> device_api::observation::Availability {
        if crate::capabilities::power::ACCESS.closed() {
            device_api::observation::Availability::Initializing
        } else {
            device_api::observation::Availability::Ready
        }
    }
    fn geometry(&self, region: Region) -> Geometry {
        Geometry {
            capacity: Self::region(region).1,
            program_size: FlashStorage::WRITE_SIZE,
            erase_size: FlashStorage::ERASE_SIZE,
            durable: crate::fitted::durable(region),
        }
    }
    fn read(&mut self, region: Region, offset: usize, output: &mut [u8]) -> Result<(), Error> {
        let _access = crate::capabilities::power::ACCESS
            .enter()
            .map_err(|_| AccessError::Unavailable)?;
        let (base, capacity) = Self::region(region);
        let address = Self::address(base, capacity, offset, output.len(), 1)?;
        // Adapt arbitrary byte reads to the physical four-byte read granularity.
        // Every aligned word remains inside this sector-aligned reservation.
        let mut address = address;
        let mut output = output;
        if output.is_empty() {
            return Ok(());
        }
        #[repr(align(4))]
        struct Word([u8; 4]);
        let mut word = Word([0; 4]);
        let head = address as usize % 4;
        if head != 0 {
            self.flash
                .read_nor(address - head as u32, &mut word.0)
                .map_err(AccessError::Device)?;
            let count = output.len().min(4 - head);
            output[..count].copy_from_slice(&word.0[head..head + count]);
            address += count as u32;
            output = &mut output[count..];
        }
        let middle = output.len() / 4 * 4;
        if middle != 0 {
            self.flash
                .read_nor(address, &mut output[..middle])
                .map_err(AccessError::Device)?;
            address += middle as u32;
            output = &mut output[middle..];
        }
        if !output.is_empty() {
            self.flash
                .read_nor(address, &mut word.0)
                .map_err(AccessError::Device)?;
            output.copy_from_slice(&word.0[..output.len()]);
        }
        Ok(())
    }
    fn program(&mut self, region: Region, offset: usize, bytes: &[u8]) -> Result<(), Error> {
        let _access = crate::capabilities::power::ACCESS
            .enter()
            .map_err(|_| AccessError::Unavailable)?;
        let (base, capacity) = Self::region(region);
        let address = Self::address(
            base,
            capacity,
            offset,
            bytes.len(),
            FlashStorage::WRITE_SIZE,
        )?;
        crate::cores::masked(|| self.flash.write_nor(address, bytes)).map_err(AccessError::Device)
    }
    fn erase(&mut self, region: Region, offset: usize, length: usize) -> Result<(), Error> {
        let _access = crate::capabilities::power::ACCESS
            .enter()
            .map_err(|_| AccessError::Unavailable)?;
        let (base, capacity) = Self::region(region);
        let address = Self::address(base, capacity, offset, length, FlashStorage::ERASE_SIZE)?;
        // Sector by sector: esp-storage erases aligned 64 KiB as one block,
        // longer than the GPS ring holds with this core's interrupts masked.
        let sector = FlashStorage::SECTOR_SIZE;
        for at in (address..address + length as u32).step_by(sector as usize) {
            crate::cores::masked(|| self.flash.erase(at, at + sector))
                .map_err(AccessError::Device)?;
        }
        Ok(())
    }
}
