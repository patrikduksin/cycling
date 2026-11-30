//! The one way a card store writes its medium.
//!
//! A store sees its volume only as a [`Medium`]. It reads any sector, but it
//! writes only three kinds:
//!
//! - a sealed sector: CRC32 of its first 508 bytes in its last four, set by
//!   the write itself, so a reader that checks [`whole`] never takes a torn
//!   header or record for a written one;
//! - a body sector, whose checksum a sealed sector written after it holds;
//! - zeros, which break the seal of a header so the store reads as never
//!   formatted.
//!
//! A header may also go out first as a body with its seal set and its magic
//! zeroed, so that a cut of the sealed write after it leaves either the whole
//! header or no magic.
//!
//! The design assumes a cut tears at most the sector being written. Every
//! store therefore commits by one sealed write that holds the checksum of
//! what came before it, so a cut at any write leaves the store as it was
//! before that write or after it.

use crate::checksum::crc32;
use crate::le::{get_u32, put_u32};
use device_api::bulk::{Error, ReadWrite, SECTOR_SIZE};

pub type Sector = [u8; SECTOR_SIZE];

pub const SEAL_AT: usize = SECTOR_SIZE - 4;

pub fn seal(sector: &mut Sector) {
    let checksum = crc32(&sector[..SEAL_AT]);
    put_u32(sector, SEAL_AT, checksum);
}

pub fn whole(sector: &Sector) -> bool {
    get_u32(sector, SEAL_AT) == crc32(&sector[..SEAL_AT])
}

/// A store's whole view of its medium. Code bounded only by this trait has
/// no raw write.
pub trait Medium {
    fn sectors(&mut self) -> Result<u64, Error>;
    fn read_sector(&mut self, at: u64, output: &mut Sector) -> Result<(), Error>;
    fn write_sealed(&mut self, at: u64, sector: &mut Sector) -> Result<(), Error>;
    /// Write a sector whose checksum a sealed sector written later holds.
    fn write_body(&mut self, at: u64, sector: &Sector) -> Result<(), Error>;
    /// Zero `sector` and write it, breaking whatever seal the target held.
    fn write_zeros(&mut self, at: u64, sector: &mut Sector) -> Result<(), Error>;
    /// Unpredictable bits for naming a new store; see [`ReadWrite::entropy`].
    fn random(&mut self) -> u64;
}

impl<B: ReadWrite + ?Sized> Medium for B {
    fn sectors(&mut self) -> Result<u64, Error> {
        Ok(self.owned_info()?.sectors)
    }

    fn read_sector(&mut self, at: u64, output: &mut Sector) -> Result<(), Error> {
        self.owned_read(at, output)
    }

    fn write_sealed(&mut self, at: u64, sector: &mut Sector) -> Result<(), Error> {
        seal(sector);
        self.owned_write(at, sector)
    }

    fn write_body(&mut self, at: u64, sector: &Sector) -> Result<(), Error> {
        self.owned_write(at, sector)
    }

    fn write_zeros(&mut self, at: u64, sector: &mut Sector) -> Result<(), Error> {
        sector.fill(0);
        self.owned_write(at, sector)
    }

    fn random(&mut self) -> u64 {
        self.entropy()
    }
}
