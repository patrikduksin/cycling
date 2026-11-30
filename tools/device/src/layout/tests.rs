use super::*;

fn c606() -> Layout {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    Layout::selected(&root, Some("c606")).unwrap()
}

fn image(layout: &Layout, version: &[u8], payload: usize) -> Vec<u8> {
    let mut segment = vec![0u8; 0x50 + payload];
    segment[0..4].copy_from_slice(&APP_DESC_MAGIC.to_le_bytes());
    segment[0x10..0x10 + version.len()].copy_from_slice(version);
    segment[0x30..0x30 + layout.project.len()].copy_from_slice(&layout.project);
    let mut data = vec![0u8; 24];
    data[0] = 0xE9;
    data[1] = 1;
    data[12] = 9;
    data[23] = 1;
    data.extend_from_slice(&0x3C00_0020u32.to_le_bytes());
    data.extend_from_slice(&(segment.len() as u32).to_le_bytes());
    data.extend_from_slice(&segment);
    let checksum = segment.iter().fold(0xEFu8, |sum, byte| sum ^ byte);
    let end = (data.len() + 16) & !15;
    data.resize(end, 0);
    data[end - 1] = checksum;
    let hash = Sha256::digest(&data);
    data.extend_from_slice(&hash);
    data
}

fn metadata(layout: &Layout, sequences: [u32; 2]) -> Metadata {
    let mut data = vec![0xFF; layout.metadata.size as usize];
    let mut offset = 0;
    for &(kind, subtype, address, size) in &layout.partitions {
        let entry = &mut data[offset..offset + 32];
        entry[..2].copy_from_slice(&0x50AAu16.to_le_bytes());
        entry[2] = kind;
        entry[3] = subtype;
        entry[4..8].copy_from_slice(&address.to_le_bytes());
        entry[8..12].copy_from_slice(&size.to_le_bytes());
        entry[12..28].fill(0);
        entry[28..32].fill(0);
        offset += 32;
    }
    let digest = md5::Md5::digest(&data[..offset]);
    data[offset..offset + 2].copy_from_slice(&0xEBEBu16.to_le_bytes());
    data[offset + 16..offset + 32].copy_from_slice(&digest);
    for (index, sequence) in sequences.into_iter().enumerate() {
        let at = (layout.otadata + index as u32 * SECTOR) as usize;
        data[at..at + 4].copy_from_slice(&sequence.to_le_bytes());
        data[at + 24..at + 28].fill(0);
        data[at + 28..at + 32].copy_from_slice(&ota_crc(sequence).to_le_bytes());
    }
    Metadata(data)
}

#[test]
fn the_c606_manifest_caps_images_below_the_owned_ranges() {
    let layout = c606();
    assert_eq!(
        layout.slots,
        [
            Range {
                offset: 0x20000,
                size: 0x73A000
            },
            Range {
                offset: 0x760000,
                size: 0x73A000
            }
        ]
    );
    assert_eq!(layout.image_cap, 0xD96000 - 0x760000);
    assert_eq!(
        layout.metadata,
        Range {
            offset: 0x8000,
            size: 0xF000 - 0x8000
        }
    );
    assert_eq!(layout.owned.len(), 5);
    assert_eq!(layout.flash_size, 16 << 20);
}

#[test]
fn only_a_complete_cycling_image_under_the_cap_is_flashable() {
    let layout = c606();
    let good = image(&layout, b"0.1.0", 100);
    assert!(
        !CyclingImage::parse(good.clone(), &layout)
            .unwrap()
            .maintenance
    );
    let maintenance =
        CyclingImage::parse(image(&layout, b"0.1.0+maintenance", 100), &layout).unwrap();
    assert!(maintenance.maintenance);

    let mut tail = good.clone();
    tail.push(0);
    assert!(CyclingImage::parse(tail, &layout).is_err());
    let mut corrupt = good.clone();
    corrupt[40] ^= 1;
    assert!(CyclingImage::parse(corrupt, &layout).is_err());
    let mut stranger = image(&layout, b"0.1.0", 100);
    stranger[0x50] = b'x';
    assert!(CyclingImage::parse(stranger, &layout).is_err());
    let huge = image(&layout, b"0.1.0", layout.image_cap as usize);
    assert_eq!(
        CyclingImage::parse(huge, &layout).unwrap_err(),
        "Image overlaps the reserved slot-B ride/settings storage"
    );
}

#[test]
fn the_highest_valid_record_selects_and_a_selection_replaces_the_older_one() {
    let layout = c606();
    let running_b = metadata(&layout, [3, 4]);
    running_b.check_partitions(&layout).unwrap();
    assert_eq!(running_b.selected(&layout).unwrap(), Slot::B);
    assert_eq!(
        InactiveSlot::of(&running_b, &layout).unwrap().slot(),
        Slot::A
    );

    let selection = running_b.selection(&layout, Slot::A).unwrap();
    assert_eq!(selection.address, layout.metadata.offset + layout.otadata);
    assert_eq!(selection.expected.selected(&layout).unwrap(), Slot::A);
    assert_eq!(
        selection.expected.0[..layout.otadata as usize],
        running_b.0[..layout.otadata as usize]
    );
    let back = selection.expected.selection(&layout, Slot::B).unwrap();
    assert_eq!(back.expected.selected(&layout).unwrap(), Slot::B);
    assert_eq!(
        back.address,
        layout.metadata.offset + layout.otadata + SECTOR
    );

    let mut tampered = running_b.clone();
    tampered.0[40] ^= 1;
    assert!(tampered.check_partitions(&layout).is_err());
    assert!(
        metadata(&layout, [0xFFFF_FFFF, 0])
            .selected(&layout)
            .is_err()
    );
}

#[test]
fn a_restore_writes_the_application_zone_first_and_the_bootloader_last() {
    let layout = c606();
    let backup = Backup {
        identity: String::new(),
        flash: vec![0u8; layout.flash_size as usize],
        stock: Vec::new(),
        bootloader_sha256: String::new(),
    };
    let mut current = backup.flash.clone();
    for offset in [0x0, 0x1000, 0x8000, 0x30000, 0x32000, 0x60000] {
        current[offset] = 1;
    }
    let plan: Vec<(u32, u32)> = backup
        .restore_plan(&current, &layout)
        .unwrap()
        .iter()
        .map(|run| (run.range.offset, run.range.size))
        .collect();
    assert_eq!(
        plan,
        [
            (0x30000, 0x3000),
            (0x60000, 0x1000),
            (0x8000, 0x1000),
            (0x0, 0x2000)
        ]
    );
}

#[test]
fn no_write_reaches_an_owned_range_or_outside_its_place() {
    let layout = c606();
    let running_a = metadata(&layout, [1, 0xFFFF_FFFF]);
    let target = InactiveSlot::of(&running_a, &layout).unwrap();
    assert_eq!(target.slot(), Slot::B);
    let fits = CyclingImage::parse(image(&layout, b"0.1.0", 1000), &layout).unwrap();
    let write = Write::Image {
        slot: target,
        image: &fits,
    };
    let range = Range {
        offset: write.address(&layout),
        size: write.bytes().len() as u32,
    };
    assert_eq!(range.offset, 0x760000);
    crate::rom::allowed(&write, range, &layout).unwrap();

    let edge = Range {
        offset: 0x760000,
        size: layout.image_cap,
    };
    crate::rom::allowed(&write, edge, &layout).unwrap();
    let over = Range {
        offset: 0x760000,
        size: layout.image_cap + SECTOR,
    };
    assert!(crate::rom::allowed(&write, over, &layout).is_err());

    let selection = running_a.selection(&layout, Slot::B).unwrap();
    let write = Write::Selection(&selection);
    let range = Range {
        offset: write.address(&layout),
        size: SECTOR,
    };
    assert!(range.offset >= 0xD000 && range.end() <= 0xF000);
    crate::rom::allowed(&write, range, &layout).unwrap();
    assert!(
        crate::rom::allowed(
            &write,
            Range {
                offset: 0x8000,
                size: SECTOR
            },
            &layout
        )
        .is_err()
    );
    assert!(
        crate::rom::allowed(
            &write,
            Range {
                offset: 0x0,
                size: SECTOR
            },
            &layout
        )
        .is_err()
    );
}

#[test]
fn a_misspelled_owned_range_fails_the_manifest_instead_of_losing_its_protection() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join("devices/c606/device.toml")).unwrap();
    let typo = text.replacen("within = \"ota_1\"", "witin = \"ota_1\"", 1);
    assert_ne!(typo, text);
    assert!(Layout::parse("c606", &typo).is_err());
    let gap = text.replacen(
        "size = 0x2000, within = \"ota_1\"",
        "size = 0x1000, within = \"ota_1\"",
        1,
    );
    assert_ne!(gap, text);
    assert!(Layout::parse("c606", &gap).is_err());
}
