//! Named volumes inside the owned block region.
//!
//! Relative owned sectors 0 and 1 hold two copies of a volume table: magic,
//! version, generation, the region size it was planned for and up to
//! `MAX_VOLUMES` named extents, sealed by a CRC32. Readers take the valid copy
//! of the newest generation. Writers write first the copy that does not hold
//! the current table, so a cut leaves either table whole. Each volume is an
//! independent block device ([`Volume`]) whose relative sector 0 is its first
//! sector, so a mechanism written for the whole region (the sector log) runs
//! unchanged inside it, and no access through a volume can reach another
//! volume or the table.
//!
//! [`create`], an explicit initialize, writes a table and refuses one it does
//! not understand. Only [`replace`] writes over a foreign table. The default
//! plan ends with `STORE`, which takes the rest of the region.

use crate::le::{get_u16, get_u32, get_u64, put_u16, put_u32, put_u64};
use crate::sealed::{self, Medium, SEAL_AT};
use device_api::bulk::{self, Error as MediaError, OwnedInfo, ReadWrite, SECTOR_SIZE};

pub type Sector = [u8; SECTOR_SIZE];
pub type Name = [u8; 8];

pub const MAGIC: &[u8; 16] = b"CYCLING-VOLUMES\0";
pub const VERSION: u8 = 2;
pub const MAX_VOLUMES: usize = 8;
/// Sectors before any volume: both table copies.
pub const TABLE: u64 = 2;
/// The default plan starts volumes on 1 MiB boundaries.
pub const ALIGN: u64 = 2048;

/// Rides: the sector log of VANA ride records.
pub const RIDES: Name = *b"RIDES\0\0\0";
/// Host-written read-mostly terrain pack (`crate::pack`).
pub const TERRAIN: Name = *b"TERRAIN\0";
/// Small named files (`crate::files`).
pub const FILES: Name = *b"FILES\0\0\0";
/// Growable files in directories (`crate::store`), such as ride traces.
pub const STORE: Name = *b"STORE\0\0\0";

const MIB: u64 = 2048;
/// Default sizes: about 2,000 h of rides, a terrain pack of several hundred MB
/// with room to grow, and a small file store. STORE takes the rest.
pub const RIDES_SECTORS: u64 = 1024 * MIB;
pub const FILES_SECTORS: u64 = 256 * MIB;
pub const TERRAIN_SECTORS: u64 = 1280 * MIB;
/// The least STORE takes: a store's metadata and a few chunks.
pub const STORE_MIN: u64 = 2 * MIB;

pub const VERSION_AT: usize = 16;
const COUNT_AT: usize = 18;
const SECTOR_SIZE_AT: usize = 20;
const GENERATION_AT: usize = 24;
const PLANNED_AT: usize = 32;
const ENTRIES: usize = 64;
const ENTRY: usize = 32;
const ENTRY_RESERVED: core::ops::Range<usize> = 8..16;
const ENTRY_START_AT: usize = 16;
const ENTRY_SECTORS_AT: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Media(MediaError),
    /// A valid table this version cannot use: another version or extents
    /// that do not fit this region. Never overwritten.
    Foreign,
    /// The named volume is not in the table, or there is no table.
    Missing,
    /// The region is too small for any plan.
    Small,
}

impl From<MediaError> for Error {
    fn from(error: MediaError) -> Self {
        Self::Media(error)
    }
}

/// A named extent of owned sectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub name: Name,
    pub start: u64,
    pub sectors: u64,
}

impl Extent {
    /// The name without padding.
    pub fn label(&self) -> &str {
        label(&self.name)
    }
}

pub fn label(name: &Name) -> &str {
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    core::str::from_utf8(&name[..end]).unwrap_or("?")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table {
    pub generation: u64,
    /// Region sectors when the table was planned. The region may grow later.
    pub planned: u64,
    volumes: [Option<Extent>; MAX_VOLUMES],
}

impl Table {
    pub fn volumes(&self) -> impl Iterator<Item = &Extent> {
        self.volumes.iter().flatten()
    }

    pub fn find(&self, name: &Name) -> Option<Extent> {
        self.volumes().find(|v| v.name == *name).copied()
    }

    /// Sectors after the last volume, reserved for later volumes.
    pub fn unallocated(&self, sectors: u64) -> u64 {
        sectors.saturating_sub(self.end())
    }

    fn end(&self) -> u64 {
        let end = self.volumes().map(|v| v.start + v.sectors).max();
        end.unwrap_or(TABLE)
    }

    fn store_extent(&self, sectors: u64) -> Option<Extent> {
        let start = self.end().next_multiple_of(ALIGN);
        let rest = sectors.saturating_sub(start);
        (rest >= STORE_MIN).then_some(Extent {
            name: STORE,
            start,
            sectors: rest,
        })
    }

    fn encode(&self, sector: &mut Sector) {
        sector.fill(0);
        sector[..16].copy_from_slice(MAGIC);
        sector[VERSION_AT] = VERSION;
        put_u16(sector, COUNT_AT, self.volumes().count() as u16);
        put_u32(sector, SECTOR_SIZE_AT, SECTOR_SIZE as u32);
        put_u64(sector, GENERATION_AT, self.generation);
        put_u64(sector, PLANNED_AT, self.planned);
        for (index, volume) in self.volumes().enumerate() {
            let entry = &mut sector[ENTRIES + index * ENTRY..][..ENTRY];
            entry[..8].copy_from_slice(&volume.name);
            put_u64(entry, ENTRY_START_AT, volume.start);
            put_u64(entry, ENTRY_SECTORS_AT, volume.sectors);
        }
    }
}

/// What the table sectors hold.
// Without an allocator there is no boxing; a layout is read once per use.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Table(Table),
    /// Neither copy is a table: an unformatted region.
    Blank,
    /// Neither table copy validates, but the default plan's RIDES volume
    /// holds a log: the table was damaged. [`create`] rewrites the default
    /// table, which restores access when the region used it.
    Lost,
}

impl Layout {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Table(_) => "volumes",
            Self::Blank => "blank",
            Self::Lost => "lost",
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum Replica {
    Table(Table),
    Foreign,
    Invalid,
}

fn decode(sector: &Sector, region: u64) -> Replica {
    if sector[..16] != MAGIC[..] || !sealed::whole(sector) {
        return Replica::Invalid;
    }
    let count = usize::from(get_u16(sector, COUNT_AT));
    if sector[VERSION_AT..COUNT_AT] != [VERSION, 0]
        || get_u32(sector, SECTOR_SIZE_AT) != SECTOR_SIZE as u32
        || count > MAX_VOLUMES
        || sector[40..ENTRIES].iter().any(|b| *b != 0)
        || sector[ENTRIES + count * ENTRY..SEAL_AT]
            .iter()
            .any(|b| *b != 0)
    {
        return Replica::Foreign;
    }
    let mut volumes = [None; MAX_VOLUMES];
    // Extents are sorted, disjoint, after the table area and inside the region.
    let mut end = TABLE;
    for (index, slot) in volumes.iter_mut().take(count).enumerate() {
        let entry = &sector[ENTRIES + index * ENTRY..][..ENTRY];
        let mut name = [0; 8];
        name.copy_from_slice(&entry[..8]);
        let start = get_u64(entry, ENTRY_START_AT);
        let sectors = get_u64(entry, ENTRY_SECTORS_AT);
        if name[0] == 0
            || entry[ENTRY_RESERVED].iter().any(|b| *b != 0)
            || start < end
            || sectors == 0
            || start.checked_add(sectors).is_none_or(|e| e > region)
        {
            return Replica::Foreign;
        }
        end = start + sectors;
        *slot = Some(Extent {
            name,
            start,
            sectors,
        });
    }
    for (index, a) in volumes.iter().flatten().enumerate() {
        if volumes
            .iter()
            .flatten()
            .skip(index + 1)
            .any(|b| b.name == a.name)
        {
            return Replica::Foreign;
        }
    }
    Replica::Table(Table {
        generation: get_u64(sector, 24),
        planned: get_u64(sector, 32),
        volumes,
    })
}

/// Read both table copies: two sector reads, two more when neither is valid.
pub fn read(media: &mut impl Medium, sector: &mut Sector) -> Result<Layout, Error> {
    let region = media.sectors()?;
    let mut copies = [Replica::Invalid, Replica::Invalid];
    for (index, copy) in copies.iter_mut().enumerate() {
        media.read_sectors(index as u64, sector)?;
        *copy = decode(sector, region);
    }
    match copies {
        [Replica::Foreign, _] | [_, Replica::Foreign] => Err(Error::Foreign),
        [Replica::Table(a), Replica::Table(b)] => {
            Ok(Layout::Table(if b.generation > a.generation {
                b
            } else {
                a
            }))
        }
        [Replica::Table(t), _] | [_, Replica::Table(t)] => Ok(Layout::Table(t)),
        [Replica::Invalid, Replica::Invalid] => {
            // Records of a lost table's log must not look like a blank region.
            let Ok(table) = plan(region) else {
                return Ok(Layout::Blank);
            };
            let rides = table.find(&RIDES).ok_or(Error::Small)?;
            for copy in 0..2 {
                media.read_sectors(rides.start + copy, sector)?;
                if crate::sector_log::is_superblock(sector) {
                    return Ok(Layout::Lost);
                }
            }
            Ok(Layout::Blank)
        }
    }
}

/// The default layout for a region of `sectors`: RIDES, FILES and TERRAIN at
/// their default sizes and STORE over the rest, or RIDES alone on a region
/// too small for them (test and simulator media).
pub fn plan(sectors: u64) -> Result<Table, Error> {
    let mut table = Table {
        generation: 1,
        planned: sectors,
        volumes: [None; MAX_VOLUMES],
    };
    if sectors >= ALIGN + RIDES_SECTORS + FILES_SECTORS + TERRAIN_SECTORS {
        let mut start = ALIGN;
        for (slot, (name, size)) in table.volumes.iter_mut().zip([
            (RIDES, RIDES_SECTORS),
            (FILES, FILES_SECTORS),
            (TERRAIN, TERRAIN_SECTORS),
        ]) {
            *slot = Some(Extent {
                name,
                start,
                sectors: size,
            });
            start += size;
        }
        table.volumes[3] = table.store_extent(sectors);
    } else {
        // Small media keep the table area minimal and give rides the rest.
        let rides = sectors.checked_sub(TABLE).filter(|s| *s > 0);
        table.volumes[0] = Some(Extent {
            name: RIDES,
            start: TABLE,
            sectors: rides.ok_or(Error::Small)?,
        });
    }
    Ok(table)
}

/// Write the default table over a blank or lost one and return it. An
/// existing table is returned unchanged; a foreign one is refused. Writes two
/// sectors when it creates a table.
pub fn create(media: &mut impl Medium, sector: &mut Sector) -> Result<Table, Error> {
    let layout = read(media, sector)?;
    if let Layout::Table(table) = layout {
        return Ok(table);
    }
    let table = plan(media.sectors()?)?;
    table.encode(sector);
    for copy in [1, 0] {
        media.write_sealed(copy, sector)?;
    }
    Ok(table)
}

/// Write the default table over whatever the table sectors hold, a foreign
/// table included. Copy 1 goes first: a region that read foreign still does
/// until copy 0 is written too.
pub fn replace(media: &mut impl Medium, sector: &mut Sector) -> Result<Table, Error> {
    let table = plan(media.sectors()?)?;
    table.encode(sector);
    for copy in [1, 0] {
        media.write_sealed(copy, sector)?;
    }
    Ok(table)
}

/// The volume named `name`, from the current table.
pub fn open<'a, M: ReadWrite>(
    media: &'a mut M,
    name: &Name,
    sector: &mut Sector,
) -> Result<Volume<'a, M>, Error> {
    match read(media, sector)? {
        Layout::Table(table) => {
            let extent = table.find(name).ok_or(Error::Missing)?;
            Ok(Volume::new(media, extent))
        }
        Layout::Blank | Layout::Lost => Err(Error::Missing),
    }
}

/// One volume as its own block device: relative sector 0 is its first sector
/// and every access past its end is out of range.
pub struct Volume<'a, M> {
    media: &'a mut M,
    extent: Extent,
}

impl<'a, M: ReadWrite> Volume<'a, M> {
    pub fn new(media: &'a mut M, extent: Extent) -> Self {
        Self { media, extent }
    }

    pub fn extent(&self) -> Extent {
        self.extent
    }

    /// The address of the run `bytes` holds from `sector`, or `Range` unless
    /// the whole run lies inside the volume.
    fn address(&self, sector: u64, bytes: &[u8]) -> Result<u64, MediaError> {
        let count = bulk::sectors(bytes)?.len() as u64;
        match sector.checked_add(count) {
            Some(end) if end <= self.extent.sectors => Ok(self.extent.start + sector),
            _ => Err(MediaError::Range),
        }
    }
}

impl<M: ReadWrite> ReadWrite for Volume<'_, M> {
    fn owned_info(&mut self) -> Result<OwnedInfo, MediaError> {
        let base = self.media.owned_info()?;
        if self.extent.start + self.extent.sectors > base.sectors {
            return Err(MediaError::Range);
        }
        Ok(OwnedInfo {
            start_sector: base.start_sector + self.extent.start,
            sectors: self.extent.sectors,
            sector_size: base.sector_size,
        })
    }

    fn owned_read(&mut self, sector: u64, output: &mut [u8]) -> Result<(), MediaError> {
        let address = self.address(sector, output)?;
        self.media.owned_read(address, output)
    }

    fn owned_write(&mut self, sector: u64, input: &[u8]) -> Result<(), MediaError> {
        let address = self.address(sector, input)?;
        self.media.owned_write(address, input)
    }

    fn entropy(&mut self) -> u64 {
        self.media.entropy()
    }
}

#[cfg(test)]
mod tests;
