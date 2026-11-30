//! Raw read-only media and the block storage cycling owns.

use crate::capability::capability;

pub const SECTOR_SIZE: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    Unavailable,
    Range,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub sectors: u64,
    pub sector_size: u16,
    pub clock_hz: u32,
    pub bus_width: u8,
    pub reads: u32,
    pub failures: u32,
    pub last_read_us: u64,
}

/// Reads complete synchronously, including DMA cleanup on failure. Failed reads
/// never publish partial bytes. No write, erase, format or partition switch exists.
#[capability(id = 3)]
pub trait Read {
    #[observe]
    fn info(&self) -> Result<Info, Error>;
    #[media(read)]
    fn read(
        &mut self,
        #[at] sector: u64,
        #[out] output: &mut [u8; SECTOR_SIZE],
    ) -> Result<(), Error>;
    #[request(refreshes)]
    fn clock(&mut self, hz: u32) -> Result<(), Error>;
    #[request(refreshes)]
    fn recover(&mut self) -> Result<(), Error>;
}

/// The whole sectors of a run buffer, or [`Error::Range`] for an empty one or
/// one that ends inside a sector.
pub fn sectors(run: &[u8]) -> Result<&[[u8; SECTOR_SIZE]], Error> {
    match run.as_chunks() {
        (sectors, []) if !sectors.is_empty() => Ok(sectors),
        _ => Err(Error::Range),
    }
}

/// [`sectors`] for a buffer a read fills.
pub fn sectors_mut(run: &mut [u8]) -> Result<&mut [[u8; SECTOR_SIZE]], Error> {
    match run.as_chunks_mut() {
        (sectors, []) if !sectors.is_empty() => Ok(sectors),
        _ => Err(Error::Range),
    }
}

/// The region the device reads and writes as its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnedInfo {
    pub start_sector: u64,
    pub sectors: u64,
    pub sector_size: u16,
}
impl OwnedInfo {
    pub fn address(self, relative: u64) -> Result<u64, Error> {
        if relative >= self.sectors {
            return Err(Error::Range);
        }
        self.start_sector.checked_add(relative).ok_or(Error::Range)
    }
}

/// No implicit initialization or formatting. Completion means programming
/// finished and readback matched.
/// A failed write may have changed any sector of its run and must never be
/// retried blindly.
///
/// Reads and writes move a run of contiguous sectors from `sector`: the
/// buffer holds one or more whole sectors ([`sectors`]), and a buffer of any
/// other length is [`Error::Range`]. One run costs the medium one command,
/// so sequential users pass the longest run they hold.
#[capability(id = 4)]
pub trait ReadWrite {
    #[request]
    fn owned_info(&mut self) -> Result<OwnedInfo, Error>;
    #[media(read)]
    fn owned_read(&mut self, #[at] sector: u64, #[out] output: &mut [u8]) -> Result<(), Error>;
    #[media(write)]
    fn owned_write(&mut self, #[at] sector: u64, #[input] input: &[u8]) -> Result<(), Error>;
    /// Unpredictable bits for naming a new store on this medium, so a
    /// reformat never reuses an identity whose sectors may remain. Boards
    /// without a hardware random source return 0.
    #[take]
    fn entropy(&mut self) -> u64;
}
