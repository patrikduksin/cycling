//! Sole physical flash owner. Reservations are fixed, never caller-selected.
//! No access to stock, boot metadata, eFuses or the vendor filesystem is exposed.
//!
//! Each 4 KiB of a read, each page program and each sector erase holds the
//! other core in RAM (`cores::park`) around the call. A read is held too: the ROM read
//! drives SPI1 on the bus the other core's cache fetches through, and
//! esp-storage holds nothing for it. esp-storage masks this core's interrupts
//! to level 5 around each ROM call, the only time the flash cache is off; the
//! parked core holds no lock, so between ROM calls this core's interrupts may
//! run and take any lock.

use device_api::storage::AccessError;
use device_api::storage::Geometry;
use device_api::storage::OwnedFlash;
use device_api::storage::Region;
use esp_storage::FlashStorage;
use esp_storage::FlashStorageError;

pub type Error = AccessError<FlashStorageError>;
/// The flash chip's program page.
const PAGE: u32 = 256;
/// About 0.2 ms of reading at the flash's 80 MHz DIO, under a page program.
const READ_CHUNK: u32 = 4096;

pub struct Backend<'d> {
    flash: FlashStorage<'d>,
}

impl<'d> Backend<'d> {
    pub fn new(flash: esp_hal::peripherals::FLASH<'d>) -> Self {
        Self {
            // SAFETY: every read, program and erase below holds `cores::park`,
            // which keeps the other core in a RAM handler that reads only
            // DRAM, with its interrupts masked, for the whole call: it
            // fetches nothing from flash while a write has the cache off.
            flash: unsafe { FlashStorage::new(flash).multicore_ignore() },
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
        // A chunk at a time, so a read holds the other core no longer than
        // a page program does.
        let mut at = address;
        let mut rest = output;
        while !rest.is_empty() {
            let chunk = (READ_CHUNK - at % READ_CHUNK).min(rest.len() as u32) as usize;
            let (now, later) = rest.split_at_mut(chunk);
            let _parked = crate::cores::park();
            self.read_words(at, now)?;
            at += chunk as u32;
            rest = later;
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
        // Page by page: a page program is the longest the other core waits.
        let mut at = address;
        let mut rest = bytes;
        while !rest.is_empty() {
            let page = (PAGE - at % PAGE).min(rest.len() as u32) as usize;
            let _parked = crate::cores::park();
            self.flash
                .write_nor(at, &rest[..page])
                .map_err(AccessError::Device)?;
            at += page as u32;
            rest = &rest[page..];
        }
        Ok(())
    }
    fn erase(&mut self, region: Region, offset: usize, length: usize) -> Result<(), Error> {
        let _access = crate::capabilities::power::ACCESS
            .enter()
            .map_err(|_| AccessError::Unavailable)?;
        let (base, capacity) = Self::region(region);
        let address = Self::address(base, capacity, offset, length, FlashStorage::ERASE_SIZE)?;
        // Sector by sector: esp-storage erases aligned 64 KiB as one block,
        // one ROM call longer than the GPS ring holds with this core's
        // interrupts masked; the other core runs between sectors.
        let sector = FlashStorage::SECTOR_SIZE;
        for at in (address..address + length as u32).step_by(sector as usize) {
            let _parked = crate::cores::park();
            self.flash
                .erase(at, at + sector)
                .map_err(AccessError::Device)?;
        }
        Ok(())
    }
}

impl Backend<'_> {
    /// Adapt arbitrary byte reads to the physical four-byte read granularity.
    /// Every aligned word remains inside the sector-aligned reservation.
    fn read_words(&mut self, mut address: u32, mut output: &mut [u8]) -> Result<(), Error> {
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
}
