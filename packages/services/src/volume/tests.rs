use super::*;
use crate::checksum::crc32;
use crate::sector_log::{self, Recovery, Step};
use crate::testing::{Media, Order, Tear};

const C606: u64 = 7_733_248;
const TAG: &[u8; 16] = b"TEST-LOG-SCHEMA1";

fn sector() -> Sector {
    [0; SECTOR_SIZE]
}

#[test]
fn the_default_plan_fits_the_c606_region_in_disjoint_aligned_volumes() {
    let table = plan(C606).unwrap();
    let rides = table.find(&RIDES).unwrap();
    let files = table.find(&FILES).unwrap();
    let terrain = table.find(&TERRAIN).unwrap();
    assert_eq!((rides.start, rides.sectors), (2048, 2_097_152));
    assert_eq!(files.start, rides.start + rides.sectors);
    assert_eq!(terrain.start, files.start + files.sectors);
    assert_eq!(terrain.sectors * 512, 1280 << 20);
    for volume in table.volumes() {
        assert_eq!(volume.start % ALIGN, 0, "{}", volume.label());
    }
    let store = table.find(&STORE).unwrap();
    assert_eq!(
        (store.start, store.sectors),
        (terrain.start + terrain.sectors, 2_488_320)
    );
    assert_eq!(table.unallocated(C606), 0);
    // About 2,000 hours of one-record-per-second rides.
    assert!(rides.sectors / 3600 > 580);
}

#[test]
fn the_c606_store_can_address_its_whole_volume() {
    let store = plan(C606).unwrap().find(&STORE).unwrap();
    let data = store.sectors - crate::store::DATA;
    assert!(data <= crate::store::MAX_CHUNKS as u64 * u64::from(crate::store::CHUNK));
}

#[test]
fn small_regions_give_rides_everything_after_the_table() {
    let table = plan(100).unwrap();
    assert_eq!(table.volumes().count(), 1);
    assert_eq!(table.find(&RIDES).unwrap().start, TABLE);
    assert_eq!(table.find(&RIDES).unwrap().sectors, 98);
    assert_eq!(plan(2), Err(Error::Small));
}

#[test]
fn create_writes_two_sectors_only_over_a_blank_region_and_is_idempotent() {
    let mut media = Media::new(C606);
    let mut s = sector();
    assert_eq!(read(&mut media, &mut s), Ok(Layout::Blank));
    let table = create(&mut media, &mut s).unwrap();
    assert_eq!(media.writes, 2);
    assert_eq!(read(&mut media, &mut s), Ok(Layout::Table(table)));
    assert_eq!(create(&mut media, &mut s), Ok(table));
    assert_eq!(media.writes, 2);
    // One damaged copy is enough.
    media.set(0, [0xa5; SECTOR_SIZE]);
    assert_eq!(read(&mut media, &mut s), Ok(Layout::Table(table)));
}

#[test]
fn a_cut_while_creating_leaves_a_whole_table_or_the_old_region() {
    for (at, order) in (0..2).flat_map(|at| Order::ALL.map(|order| (at, order))) {
        for tear in [Tear::Old, Tear::Prefix(100), Tear::Prefix(511), Tear::New] {
            let mut media = Media::new(C606);
            media.order = order;
            let mut s = sector();
            media.cut = Some((at, tear));
            assert!(create(&mut media, &mut s).is_err());
            media.reboot();
            match read(&mut media, &mut s).unwrap() {
                Layout::Blank => {}
                Layout::Table(table) => assert_eq!(table, plan(C606).unwrap()),
                Layout::Lost => panic!("never lost"),
            }
        }
    }
}

#[test]
fn tables_this_version_cannot_use_are_foreign_and_never_replaced() {
    let mut media = Media::new(C606);
    let mut s = sector();
    create(&mut media, &mut s).unwrap();
    let good = media.get(0);
    // Semantic damage resealed, so only the checks below can catch it.
    let reseal = |offset: usize, value: u8| {
        let mut changed = good;
        changed[offset] = value;
        let checksum = crc32(&changed[..SEAL_AT]);
        changed[SEAL_AT..].copy_from_slice(&checksum.to_le_bytes());
        changed
    };
    let unnamed = ENTRIES;
    let second_start = ENTRIES + ENTRY + ENTRY_START_AT;
    let third_sectors = ENTRIES + 2 * ENTRY + ENTRY_SECTORS_AT;
    for (offset, value) in [
        (VERSION_AT, 1),
        (VERSION_AT + 1, 1),
        (ENTRIES + ENTRY_RESERVED.start, 1),
        (SECTOR_SIZE_AT + 1, 0),
        (COUNT_AT, 9),
        (unnamed, 0),
        (ENTRIES + ENTRY_RESERVED.start + 2, 1),
        (second_start + 1, 0),
        (third_sectors + 7, 1),
        (SEAL_AT - 1, 1),
    ] {
        media.set(0, reseal(offset, value));
        media.set(1, good);
        let writes = media.writes;
        assert_eq!(read(&mut media, &mut s), Err(Error::Foreign), "{offset}");
        assert_eq!(create(&mut media, &mut s), Err(Error::Foreign), "{offset}");
        assert_eq!(media.writes, writes);
    }
    // A region that shrank under its table is foreign too.
    media.set(0, good);
    media.sectors = 5_000_000;
    assert_eq!(read(&mut media, &mut s), Err(Error::Foreign));
    // Duplicate names.
    media.sectors = C606;
    let mut changed = good;
    changed.copy_within(ENTRIES..ENTRIES + 8, ENTRIES + ENTRY);
    let checksum = crc32(&changed[..SEAL_AT]);
    changed[SEAL_AT..].copy_from_slice(&checksum.to_le_bytes());
    media.set(0, changed);
    assert_eq!(read(&mut media, &mut s), Err(Error::Foreign));
}

#[test]
fn only_replace_writes_over_a_foreign_table_and_a_cut_leaves_it_foreign() {
    let mut media = Media::new(C606);
    let mut s = sector();
    let table = create(&mut media, &mut s).unwrap();
    let mut other = media.get(0);
    other[16] = 1;
    let checksum = crc32(&other[..SEAL_AT]);
    other[SEAL_AT..].copy_from_slice(&checksum.to_le_bytes());
    media.set(0, other);
    media.set(1, other);
    assert_eq!(replace(&mut media, &mut s), Ok(table));
    let new = media.get(0);
    media.set(0, other);
    assert_eq!(read(&mut media, &mut s), Err(Error::Foreign));
    media.set(0, new);
    assert_eq!(read(&mut media, &mut s), Ok(Layout::Table(table)));
}

#[test]
fn the_newest_generation_wins() {
    let mut media = Media::new(C606);
    let mut s = sector();
    let mut table = create(&mut media, &mut s).unwrap();
    table.generation = 2;
    table.volumes[2].as_mut().unwrap().sectors -= ALIGN;
    table.encode(&mut s);
    media.write_sealed(1, &mut s).unwrap();
    assert_eq!(read(&mut media, &mut s), Ok(Layout::Table(table)));
}

#[test]
fn a_volume_is_its_own_device_and_cannot_reach_its_neighbours() {
    let mut media = Media::new(C606);
    let mut s = sector();
    let table = create(&mut media, &mut s).unwrap();
    let files = table.find(&FILES).unwrap();
    let mut volume = Volume::new(&mut media, files);
    let info = volume.owned_info().unwrap();
    assert_eq!(
        (info.start_sector, info.sectors),
        (1000 + files.start, files.sectors)
    );
    volume.owned_write(0, &[1; SECTOR_SIZE]).unwrap();
    volume
        .owned_write(files.sectors - 1, &[2; SECTOR_SIZE])
        .unwrap();
    assert_eq!(
        volume.owned_write(files.sectors, &[3; SECTOR_SIZE]),
        Err(MediaError::Range)
    );
    assert_eq!(volume.owned_read(u64::MAX, &mut s), Err(MediaError::Range));
    assert_eq!(media.get(files.start), [1; SECTOR_SIZE]);
    assert_eq!(media.get(files.start + files.sectors - 1), [2; SECTOR_SIZE]);
    assert_eq!(media.writes, 4);
}

#[test]
fn a_run_moves_through_a_volume_only_when_all_of_it_lies_inside() {
    let mut media = Media::new(C606);
    let mut s = sector();
    let table = create(&mut media, &mut s).unwrap();
    let files = table.find(&FILES).unwrap();
    let mut volume = Volume::new(&mut media, files);
    let run: std::vec::Vec<u8> = (0..4 * SECTOR_SIZE)
        .map(|i| (i / SECTOR_SIZE) as u8 + 1)
        .collect();
    let last = files.sectors - 4;
    volume.owned_write(last, &run).unwrap();
    let mut back = std::vec![0; run.len()];
    volume.owned_read(last, &mut back).unwrap();
    assert_eq!(back, run);
    let writes = media.writes;
    let mut volume = Volume::new(&mut media, files);
    for at in [last + 1, files.sectors, u64::MAX - 1] {
        assert_eq!(volume.owned_write(at, &run), Err(MediaError::Range));
        assert_eq!(volume.owned_read(at, &mut back), Err(MediaError::Range));
    }
    assert_eq!(volume.owned_write(0, &run[..700]), Err(MediaError::Range));
    assert_eq!(volume.owned_read(0, &mut []), Err(MediaError::Range));
    assert_eq!(media.writes, writes, "a refused run writes nothing");
    for k in 0..4 {
        assert_eq!(
            media.get(files.start + last + k),
            [k as u8 + 1; SECTOR_SIZE]
        );
    }
    assert_ne!(media.get(files.start + files.sectors), [4; SECTOR_SIZE]);
}

#[test]
fn the_sector_log_runs_unchanged_inside_its_volume() {
    let mut media = Media::new(C606);
    let mut s = sector();
    create(&mut media, &mut s).unwrap();
    let mut rides = open(&mut media, &RIDES, &mut s).unwrap();
    let mut log = sector_log::format(&mut rides, TAG, 9, b"cat", &mut s).unwrap();
    assert_eq!(log.capacity(), RIDES_SECTORS - sector_log::DATA_START);
    for _ in 0..5 {
        log.append(&mut rides, b"ride", &mut s).unwrap();
    }
    log.checkpoint(&mut rides, b"cat", &mut s).unwrap();
    let mut recovery = Recovery::new(TAG, 32);
    let head = loop {
        match recovery.step(&mut rides, &mut s).unwrap() {
            Step::Done(log) => break log.head(),
            Step::Uncertain(_) => panic!("uncertain"),
            _ => {}
        }
    };
    assert_eq!(head, 5);
    // Nothing outside RIDES and the table was written.
    let rides = plan(C606).unwrap().find(&RIDES).unwrap();
    assert!(
        media
            .written
            .keys()
            .all(|k| *k < TABLE || (rides.start..rides.start + rides.sectors).contains(k))
    );
}

#[test]
fn a_lost_table_over_a_ride_log_is_not_blank_and_create_restores_it() {
    let mut media = Media::new(C606);
    let mut s = sector();
    let table = create(&mut media, &mut s).unwrap();
    let mut rides = open(&mut media, &RIDES, &mut s).unwrap();
    let mut log = sector_log::format(&mut rides, TAG, 9, b"cat", &mut s).unwrap();
    log.append(&mut rides, b"ride", &mut s).unwrap();
    media.set(0, [0xa5; SECTOR_SIZE]);
    media.set(1, [0; SECTOR_SIZE]);
    assert_eq!(read(&mut media, &mut s), Ok(Layout::Lost));
    assert_eq!(create(&mut media, &mut s), Ok(table));
    let mut rides = open(&mut media, &RIDES, &mut s).unwrap();
    assert_eq!(log.read(&mut rides, 0, &mut s).unwrap(), Some(&b"ride"[..]));
    // Small media have no other plan to check.
    let mut small = Media::new(100);
    assert_eq!(read(&mut small, &mut s), Ok(Layout::Blank));
}
