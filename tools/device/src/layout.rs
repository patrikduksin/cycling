//! The flash geometry of a device manifest, and what the bytes in it say: the
//! partition table, the OTA selection records and the application images.

use std::collections::BTreeMap;
use std::path::Path;

use md5::Digest as _;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::Result;

pub const SECTOR: u32 = 0x1000;
const APP_DESC_MAGIC: u32 = 0xABCD_5432;
/// Descriptor version suffix of the bulk-maintenance build, which speaks only
/// the binary maintenance protocol.
const MAINTENANCE_MARK: &[u8] = b"+maintenance";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    pub fn name(self) -> char {
        match self {
            Slot::A => 'A',
            Slot::B => 'B',
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub offset: u32,
    pub size: u32,
}

impl Range {
    pub fn end(self) -> u32 {
        self.offset + self.size
    }
}

#[derive(Debug)]
pub struct Layout {
    pub name: String,
    project: Vec<u8>,
    pub flash_size: u32,
    pub slots: [Range; 2],
    /// The largest image either slot holds: below the owned ranges that close slot B.
    pub image_cap: u32,
    /// Every flash range VANA owns; a flash must leave each byte of them unchanged.
    pub owned: Vec<(String, Range)>,
    /// The partition table sector through the end of otadata.
    pub metadata: Range,
    /// otadata's offset inside `metadata`.
    otadata: u32,
    partitions: Vec<(u8, u8, u32, u32)>,
}

#[derive(Deserialize)]
struct Manifest {
    build: Build,
    partitions: Partitions,
    owned: BTreeMap<String, Owned>,
}

#[derive(Deserialize)]
struct Build {
    package: String,
    flash: FlashSpec,
}

#[derive(Deserialize)]
struct FlashSpec {
    size: String,
}

#[derive(Deserialize)]
struct Partitions {
    table: u32,
    rows: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    subtype: String,
    offset: u32,
    size: u32,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Owned {
    Flash {
        offset: u32,
        size: u32,
        within: String,
    },
    Memory {},
}

fn partition_type(kind: &str, subtype: &str) -> Option<(u8, u8)> {
    let code = match (kind, subtype) {
        ("app", "factory") => (0x00, 0x00),
        ("app", "ota_0") => (0x00, 0x10),
        ("app", "ota_1") => (0x00, 0x11),
        ("data", "ota") => (0x01, 0x00),
        ("data", "phy") => (0x01, 0x01),
        ("data", "nvs") => (0x01, 0x02),
        ("data", "coredump") => (0x01, 0x03),
        _ => return None,
    };
    Some(code)
}

impl Layout {
    /// The manifest `CYCLING_DEVICE` (or `--device`) names, else the only one there is.
    pub fn selected(root: &Path, name: Option<&str>) -> Result<Layout> {
        let devices = root.join("devices");
        let name = match name {
            Some(name) => name.to_owned(),
            None => {
                let mut found: Vec<String> = std::fs::read_dir(&devices)
                    .map_err(|error| format!("{}: {error}", devices.display()))?
                    .filter_map(|entry| entry.ok())
                    .filter(|entry| entry.path().join("device.toml").is_file())
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                found.sort();
                match found.as_slice() {
                    [one] => one.clone(),
                    _ => {
                        return Err(format!(
                            "pass --device: there are {} device manifests ({})",
                            found.len(),
                            found.join(", ")
                        ));
                    }
                }
            }
        };
        let path = devices.join(&name).join("device.toml");
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("no device manifest {}: {error}", path.display()))?;
        Layout::parse(&name, &text).map_err(|error| format!("{}: {error}", path.display()))
    }

    pub fn parse(name: &str, text: &str) -> Result<Layout> {
        let manifest: Manifest = toml::from_str(text).map_err(|error| error.to_string())?;
        let flash_size = match manifest.build.flash.size.as_str() {
            size if size.ends_with("MB") => size[..size.len() - 2]
                .parse::<u32>()
                .map_err(|_| format!("flash size {size} is not a number of MB"))?
                .checked_mul(1 << 20)
                .ok_or("flash size overflows")?,
            size => return Err(format!("flash size {size} must be given in MB")),
        };
        let rows = &manifest.partitions.rows;
        let find = |subtype: &str| rows.iter().find(|row| row.subtype == subtype);
        let slot = |subtype| {
            find(subtype)
                .filter(|row| row.kind == "app")
                .map(|row| Range {
                    offset: row.offset,
                    size: row.size,
                })
                .ok_or(format!("the manifest has no application slot {subtype}"))
        };
        let slots = [slot("ota_0")?, slot("ota_1")?];
        let otadata = find("ota").ok_or("the manifest has no otadata partition")?;
        let table = manifest.partitions.table;
        if slots[0].size != slots[1].size || slots[0].offset >= slots[1].offset {
            return Err("there must be slots ota_0 then ota_1 of equal size".into());
        }
        if otadata.size != 2 * SECTOR || otadata.offset + otadata.size > slots[0].offset {
            return Err("otadata must be two sectors before the application slots".into());
        }
        if !table.is_multiple_of(SECTOR) || table + SECTOR > otadata.offset {
            return Err("the partition table must be a sector before otadata".into());
        }
        if slots[1].end() > flash_size {
            return Err("the slots extend past the flash".into());
        }
        let partitions = rows
            .iter()
            .map(|row| {
                let (kind, subtype) = partition_type(&row.kind, &row.subtype)
                    .ok_or(format!("partition {} has an unknown type", row.name))?;
                Ok((kind, subtype, row.offset, row.size))
            })
            .collect::<Result<Vec<_>>>()?;

        let mut owned = Vec::new();
        for (region, range) in &manifest.owned {
            let Owned::Flash {
                offset,
                size,
                within,
            } = range
            else {
                continue;
            };
            let range = Range {
                offset: *offset,
                size: *size,
            };
            let partition = rows.iter().find(|row| &row.name == within).ok_or(format!(
                "owned range {region} is within unknown partition {within}"
            ))?;
            if range.size == 0
                || !range.offset.is_multiple_of(SECTOR)
                || !range.size.is_multiple_of(SECTOR)
                || range.offset < partition.offset
                || range.end() > partition.offset + partition.size
            {
                return Err(format!(
                    "owned range {region} must be whole sectors inside {within}"
                ));
            }
            owned.push((region.clone(), range));
        }
        let mut image_cap = slots[0].size;
        for slot in slots {
            for (_, range) in &owned {
                if slot.offset <= range.offset && range.offset < slot.end() {
                    image_cap = image_cap.min(range.offset - slot.offset);
                }
            }
        }
        if image_cap == 0 {
            return Err("owned ranges leave no room for the application image".into());
        }
        Ok(Layout {
            name: name.to_owned(),
            project: manifest.build.package.into_bytes(),
            flash_size,
            slots,
            image_cap,
            owned,
            metadata: Range {
                offset: table,
                size: otadata.offset + otadata.size - table,
            },
            otadata: otadata.offset - table,
            partitions,
        })
    }

    pub fn slot(&self, slot: Slot) -> Range {
        self.slots[slot.index()]
    }

    /// Everything below the first application slot: the bootloader, partition
    /// table, otadata and the data partitions.
    pub fn boot_zone(&self) -> u32 {
        self.slots[0].offset
    }

    /// The bootloader region the backup manifest hashes: everything before the partition table.
    pub fn bootloader(&self) -> Range {
        Range {
            offset: 0,
            size: self.metadata.offset,
        }
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned())
    }
}

/// Validate a stock-compatible ESP32-S3 application and return its extent.
pub fn image_length(data: &[u8]) -> Result<usize> {
    require(
        data.len() >= 24 && data[0] == 0xE9,
        "Invalid ESP image header",
    )?;
    require(
        (1..=16).contains(&data[1]) && u16::from_le_bytes([data[12], data[13]]) == 9,
        "Image must target ESP32-S3",
    )?;
    let mut offset = 24;
    let mut checksum = 0xEFu8;
    for _ in 0..data[1] {
        require(offset + 8 <= data.len(), "Truncated segment header")?;
        let size = u32_at(data, offset + 4) as usize;
        offset += 8;
        require(offset + size <= data.len(), "Truncated segment")?;
        checksum = data[offset..offset + size]
            .iter()
            .fold(checksum, |sum, byte| sum ^ byte);
        offset += size;
    }
    let end = (offset + 16) & !15;
    require(
        end <= data.len() && data[end - 1] == checksum,
        "ESP checksum mismatch",
    )?;
    require(data[23] == 1, "Expected appended SHA-256")?;
    require(
        data.len() >= end + 32 && data[end..end + 32] == Sha256::digest(&data[..end])[..],
        "ESP SHA-256 mismatch",
    )?;
    Ok(end + 32)
}

/// Bytes the image at the start of data occupies, or None until every segment header is present.
pub fn image_span(data: &[u8]) -> Result<Option<usize>> {
    require(
        data.len() >= 24 && data[0] == 0xE9 && (1..=16).contains(&data[1]),
        "Invalid ESP image header",
    )?;
    let mut offset = 24;
    for _ in 0..data[1] {
        if offset + 8 > data.len() {
            return Ok(None);
        }
        offset += 8 + u32_at(data, offset + 4) as usize;
    }
    Ok(Some(((offset + 16) & !15) + 32))
}

/// What a slot's first sector says it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contents {
    Cycling { maintenance: bool },
    Stock,
    Other,
}

impl Contents {
    pub fn of(header: &[u8], stock: &[u8], layout: &Layout) -> Contents {
        if is_cycling(header, layout) {
            Contents::Cycling {
                maintenance: speaks_maintenance(header),
            }
        } else if header.len() >= SECTOR as usize
            && stock.get(..SECTOR as usize) == Some(&header[..SECTOR as usize])
        {
            Contents::Stock
        } else {
            Contents::Other
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Contents::Cycling { maintenance: false } => "cycling",
            Contents::Cycling { maintenance: true } => "cycling maintenance",
            Contents::Stock => "stock",
            Contents::Other => "other",
        }
    }
}

fn trimmed(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|&byte| byte != 0)
        .map_or(0, |at| at + 1);
    &bytes[..end]
}

/// The application descriptor at the start of the first segment names this firmware.
pub fn is_cycling(header: &[u8], layout: &Layout) -> bool {
    header.len() >= 0x70
        && header[0] == 0xE9
        && u32_at(header, 0x20) == APP_DESC_MAGIC
        && trimmed(&header[0x50..0x70]) == layout.project
}

/// Whether a cycling image is the bulk-maintenance build, from its stored descriptor version.
fn speaks_maintenance(header: &[u8]) -> bool {
    header.len() >= 0x50 && trimmed(&header[0x30..0x50]).ends_with(MAINTENANCE_MARK)
}

/// A complete cycling application that fits under the owned ranges: the only
/// image a slot write takes.
#[derive(Debug)]
pub struct CyclingImage {
    bytes: Vec<u8>,
    pub maintenance: bool,
}

impl CyclingImage {
    pub fn parse(bytes: Vec<u8>, layout: &Layout) -> Result<CyclingImage> {
        require(
            image_length(&bytes)? == bytes.len(),
            "Image has bytes outside its validated image extent",
        )?;
        require(
            bytes.len() <= layout.image_cap as usize,
            "Image overlaps the reserved slot-B ride/settings storage",
        )?;
        require(
            is_cycling(&bytes, layout),
            "Image is not cycling firmware (application descriptor mismatch)",
        )?;
        let maintenance = speaks_maintenance(&bytes);
        Ok(CyclingImage { bytes, maintenance })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// The partition table sector through otadata, as read from the device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata(pub Vec<u8>);

/// One OTA selection record: its sequence and its sector inside otadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Record {
    sequence: u32,
    second: bool,
}

impl Metadata {
    /// The table must name the manifest's partitions with valid MD5 and no flags.
    pub fn check_partitions(&self, layout: &Layout) -> Result<()> {
        let data = &self.0;
        let mut entries = Vec::new();
        let mut offset = 0;
        loop {
            require(
                offset + 32 <= 0xC00 && offset + 32 <= data.len(),
                "Unexpected partition table",
            )?;
            let entry = &data[offset..offset + 32];
            let magic = u16::from_le_bytes([entry[0], entry[1]]);
            if magic == 0xEBEB {
                require(
                    md5::Md5::digest(&data[..offset])[..] == entry[16..32],
                    "Partition MD5 mismatch",
                )?;
                break;
            }
            require(magic == 0x50AA, "Unexpected partition table")?;
            require(
                u32_at(entry, 28) == 0,
                "Encrypted or flagged partition is unsupported",
            )?;
            entries.push((entry[2], entry[3], u32_at(entry, 4), u32_at(entry, 8)));
            offset += 32;
        }
        require(
            entries == layout.partitions,
            &format!(
                "Partition layout differs from devices/{}/device.toml",
                layout.name
            ),
        )
    }

    fn records(&self, layout: &Layout) -> Result<Vec<Record>> {
        let mut valid = Vec::new();
        for second in [false, true] {
            let at = (layout.otadata + if second { SECTOR } else { 0 }) as usize;
            let record = self.0.get(at..at + 32).ok_or("Short metadata read")?;
            let sequence = u32_at(record, 0);
            let state = u32_at(record, 24);
            let crc = u32_at(record, 28);
            if !matches!(sequence, 0 | 0xFFFF_FFFF)
                && !matches!(state, 3 | 4)
                && ota_crc(sequence) == crc
            {
                valid.push(Record { sequence, second });
            }
        }
        require(!valid.is_empty(), "No valid OTA selection record")?;
        Ok(valid)
    }

    pub fn check_records(&self, layout: &Layout) -> Result<()> {
        self.records(layout).map(drop)
    }

    /// The slot the bootloader starts: the highest valid sequence selects (sequence - 1) % 2.
    pub fn selected(&self, layout: &Layout) -> Result<Slot> {
        let newest = self.records(layout)?.into_iter().max().unwrap();
        Ok(if (newest.sequence - 1) % 2 == 0 {
            Slot::A
        } else {
            Slot::B
        })
    }

    /// The selection record that boots `slot`, written over the older record.
    pub fn selection(&self, layout: &Layout, slot: Slot) -> Result<Selection> {
        let newest = self.records(layout)?.into_iter().max().unwrap();
        require(
            newest.sequence < 0xFFFF_FFFC,
            "OTA sequence needs manual inspection before rollover",
        )?;
        let mut sequence = newest.sequence + 1;
        if ((sequence - 1) % 2) as usize != slot.index() {
            sequence += 1;
        }
        let mut sector = vec![0xFF; SECTOR as usize];
        sector[..4].copy_from_slice(&sequence.to_le_bytes());
        sector[28..32].copy_from_slice(&ota_crc(sequence).to_le_bytes());
        let relative = layout.otadata + if newest.second { 0 } else { SECTOR };
        let mut expected = self.clone();
        expected.0[relative as usize..(relative + SECTOR) as usize].copy_from_slice(&sector);
        Ok(Selection {
            address: layout.metadata.offset + relative,
            sector,
            expected,
        })
    }
}

/// An OTA selection sector, planned against the metadata it was read with.
#[derive(Debug)]
pub struct Selection {
    address: u32,
    sector: Vec<u8>,
    /// The whole metadata region once the sector is written.
    pub expected: Metadata,
}

/// esp-idf's otadata CRC: crc32 over the sequence with an all-ones seed.
fn ota_crc(sequence: u32) -> u32 {
    let mut hasher = crc32fast::Hasher::new_with_initial(0xFFFF_FFFF);
    hasher.update(&sequence.to_le_bytes());
    hasher.finalize()
}

/// The verified private backup: complete, self-consistent and selecting stock.
pub struct Backup {
    pub identity: String,
    pub flash: Vec<u8>,
    pub stock: Vec<u8>,
    bootloader_sha256: String,
}

impl Backup {
    pub fn load(directory: &Path, layout: &Layout) -> Result<Backup> {
        let manifest = directory.join("manifest.json");
        let text = std::fs::read_to_string(&manifest)
            .map_err(|_| "No private backup; run cargo dev backup first".to_owned())?;
        let manifest: serde_json::Value =
            serde_json::from_str(&text).map_err(|error| format!("backup manifest: {error}"))?;
        let field = |name: &str| {
            manifest[name]
                .as_str()
                .map(str::to_owned)
                .ok_or(format!("backup manifest has no {name}"))
        };
        let read = |name: &str| {
            std::fs::read(directory.join(name)).map_err(|error| format!("backup {name}: {error}"))
        };
        let flash = read("flash.bin")?;
        let stock = read("stock.bin")?;
        require(
            flash.len() == layout.flash_size as usize
                && sha256_hex(&flash) == field("flash_sha256")?,
            "Backup flash.bin hash mismatch",
        )?;
        require(
            sha256_hex(&stock) == field("stock_sha256")?,
            "Backup stock.bin hash mismatch",
        )?;
        let slot_a = layout.slots[0].offset as usize;
        require(
            flash.get(slot_a..slot_a + stock.len()) == Some(&stock[..]),
            "stock.bin is not the backup slot A image",
        )?;
        let bootloader_sha256 = field("bootloader_region_sha256")?;
        require(
            sha256_hex(&flash[..layout.metadata.offset as usize]) == bootloader_sha256,
            "Backup bootloader region mismatch",
        )?;
        let metadata = Metadata(
            flash[layout.metadata.offset as usize..layout.metadata.end() as usize].to_vec(),
        );
        metadata.check_partitions(layout)?;
        require(
            metadata.selected(layout)? == Slot::A,
            "Backup does not select stock slot A",
        )?;
        Ok(Backup {
            identity: field("identity")?,
            flash,
            stock,
            bootloader_sha256,
        })
    }

    pub fn metadata_sector(&self, layout: &Layout) -> &[u8] {
        let start = layout.metadata.offset as usize;
        &self.flash[start..start + SECTOR as usize]
    }

    pub fn bootloader_sha256(&self) -> &str {
        &self.bootloader_sha256
    }

    /// Runs of sectors that differ from the backup: the application zone first,
    /// then the boot zone sector by sector, top-down, the bootloader last.
    /// Application runs merge across identical gaps of up to 64 KiB.
    pub fn restore_plan<'a>(
        &'a self,
        current: &[u8],
        layout: &Layout,
    ) -> Result<Vec<RestoreRun<'a>>> {
        require(
            current.len() == self.flash.len() && current.len() == layout.flash_size as usize,
            "Restore needs complete flash images",
        )?;
        let gap = 0x10000;
        let mut application: Vec<Range> = Vec::new();
        let mut boot: Vec<Range> = Vec::new();
        for offset in differing_sectors(current, &self.flash) {
            let (runs, merge) = if offset < layout.boot_zone() {
                (&mut boot, 0)
            } else {
                (&mut application, gap)
            };
            match runs.last_mut() {
                Some(last) if offset - last.end() <= merge => {
                    last.size = offset + SECTOR - last.offset
                }
                _ => runs.push(Range {
                    offset,
                    size: SECTOR,
                }),
            }
        }
        Ok(application
            .into_iter()
            .chain(boot.into_iter().rev())
            .map(|range| RestoreRun {
                range,
                backup: self,
            })
            .collect())
    }
}

pub fn differing_sectors(actual: &[u8], expected: &[u8]) -> Vec<u32> {
    expected
        .chunks(SECTOR as usize)
        .zip(actual.chunks(SECTOR as usize))
        .enumerate()
        .filter(|(_, (want, have))| want != have)
        .map(|(index, _)| index as u32 * SECTOR)
        .collect()
}

/// A run of the verified backup to write back byte for byte.
pub struct RestoreRun<'a> {
    pub range: Range,
    backup: &'a Backup,
}

/// The only ways bytes reach the chip's flash. Each variant can only be made
/// from what makes it safe, so no write can name an owned range, the
/// partition table or the bootloader except a run of the verified backup.
pub enum Write<'a> {
    /// A cycling image into the slot the device does not boot.
    Image {
        slot: InactiveSlot,
        image: &'a CyclingImage,
    },
    /// One OTA selection sector inside otadata.
    Selection(&'a Selection),
    /// A run of the verified backup at its own address.
    Restore(&'a RestoreRun<'a>),
}

impl Write<'_> {
    pub fn address(&self, layout: &Layout) -> u32 {
        match self {
            Write::Image { slot, .. } => layout.slot(slot.0).offset,
            Write::Selection(selection) => selection.address,
            Write::Restore(run) => run.range.offset,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        match self {
            Write::Image { image, .. } => image.bytes(),
            Write::Selection(selection) => &selection.sector,
            Write::Restore(run) => {
                &run.backup.flash[run.range.offset as usize..run.range.end() as usize]
            }
        }
    }
}

/// The application slot the device is not running: the only slot a flash writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InactiveSlot(Slot);

impl InactiveSlot {
    pub fn of(metadata: &Metadata, layout: &Layout) -> Result<InactiveSlot> {
        Ok(InactiveSlot(metadata.selected(layout)?.other()))
    }

    pub fn slot(self) -> Slot {
        self.0
    }
}

#[cfg(test)]
mod tests;
