use super::*;
use crate::ride::geo::Frame;
use crate::testing::{Region, formatted, put as put_file};
use device_api::bulk::{Error as MediaError, OwnedInfo};
use firmware_services::volume;
use std::boxed::Box;
use std::vec::Vec;

/// A path of `n` points north from a start `seed` km east.
fn path(seed: u64, n: usize) -> Vec<PathPoint> {
    (0..n)
        .map(|k| PathPoint {
            at: Point::new(k as i32 * 900, seed as i32 * 90_000).unwrap(),
            along_dm: k as u32 * 100,
            ele_dm: 1_000 + k as i32,
        })
        .collect()
}

fn summary(id: u64, points: &[PathPoint], name: &str) -> Summary {
    let mut summary = Summary::BLANK;
    summary.id = id;
    summary.distance_m = points.last().unwrap().along_dm / 10;
    summary.pr_ms = crate::ride::segment::NO_PR;
    summary.crc = id as u32 ^ 0x89ab_cdef;
    summary.start = points[0].at;
    summary.end = points.last().unwrap().at;
    summary.set_name(name.as_bytes());
    summary
}

fn index() -> Box<Index> {
    Box::new(Index::new())
}

fn add(region: &mut impl ReadWrite, index: &mut Index, id: u64, seed: u64) -> Entry {
    let points = path(seed, 200);
    put(region, index, summary(id, &points, "ALTO"), &points).unwrap()
}

fn read_back(region: &mut impl ReadWrite) -> Result<Box<Index>, StoreError> {
    let mut index = index();
    read(region, &mut index).map(|()| index)
}

fn ids(index: &Index) -> Vec<u64> {
    index.summaries().map(|s| s.id).collect()
}

fn loaded(region: &mut impl ReadWrite, entry: &Entry) -> Result<Vec<Placed>, StoreError> {
    let mut out = std::vec![Placed::default(); crate::ride::segment::PATH];
    let n = load(region, entry, &Frame::at((0, 0)), &mut out)?;
    out.truncate(n);
    Ok(out)
}

fn files_of(region: &mut Region) -> Vec<(std::string::String, u32)> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = volume::open(region, &volume::FILES, &mut sector).unwrap();
    let dir = files::mount(&mut store, &mut sector).unwrap();
    let mut out = Vec::new();
    for at in 0..files::DIR_SECTORS {
        for entry in dir
            .entries(&mut store, at, &mut sector)
            .unwrap()
            .iter()
            .flatten()
        {
            out.push((entry.name.as_str().into(), entry.length));
        }
    }
    out
}

#[test]
fn segments_are_kept_read_back_and_loaded() {
    let mut region = formatted();
    let mut kept = index();
    let first = add(&mut region, &mut kept, 123_456, 1);
    let second = add(&mut region, &mut kept, u64::MAX - 1, 2);
    assert_eq!(first.pack, 1);
    assert_eq!(second.pack, 2, "the emptiest pack");
    let index = read_back(&mut region).unwrap();
    assert_eq!(ids(&index), [123_456, u64::MAX - 1]);
    assert_eq!(index.entries(), kept.entries());
    let entry = index.get(123_456).unwrap();
    assert_eq!(entry.summary.name(), "ALTO");
    assert_eq!(entry.summary.pr_ms(), None);
    let path = loaded(&mut region, entry).unwrap();
    assert_eq!(path.len(), 200);
    assert_eq!(path[199].along, 1_990.0);
    assert_eq!(path[3].ele_dm, 1_003);
}

#[test]
fn a_segment_sent_again_replaces_the_one_of_its_id() {
    let mut region = formatted();
    let mut index = index();
    let old = add(&mut region, &mut index, 5, 1);
    let pack = files_of(&mut region);
    // The same path, a new name and PR: only the index changes.
    let points = path(1, 200);
    let mut renamed = summary(5, &points, "  alto   las palmas ");
    renamed.pr_ms = 1_122_000;
    let same = put(&mut region, &mut index, renamed, &points).unwrap();
    assert_eq!((same.key, same.pack), (old.key, old.pack));
    assert_eq!(same.summary.name(), "ALTO LAS PALMAS");
    let after = files_of(&mut region);
    assert_eq!(
        after.iter().find(|f| f.0 == "segments-1.dat"),
        pack.iter().find(|f| f.0 == "segments-1.dat")
    );
    // Another path: a new record, the old one dropped at the next rewrite.
    let new = add(&mut region, &mut index, 5, 9);
    assert_ne!(new.key, old.key);
    assert_eq!(ids(&index), [5]);
    let entry = read_back(&mut region).unwrap().entries()[0];
    let path = loaded(&mut region, &entry).unwrap();
    assert_eq!(
        path[0],
        Placed::of(&Frame::at((0, 0)), &self::path(9, 1)[0])
    );
    assert!(loaded(&mut region, &old).is_err() || old.pack != new.pack);
    assert_eq!(
        read_back(&mut region)
            .unwrap()
            .get(5)
            .unwrap()
            .summary
            .pr_ms(),
        None
    );
}

#[test]
fn a_removed_segment_is_gone_and_an_unknown_one_refused() {
    let mut region = formatted();
    let mut index = index();
    add(&mut region, &mut index, 1, 1);
    add(&mut region, &mut index, 2, 2);
    add(&mut region, &mut index, 3, 3);
    assert_eq!(remove(&mut region, &mut index, 2).unwrap().summary.id, 2);
    assert_eq!(remove(&mut region, &mut index, 2), Err(Refusal::Unknown));
    assert_eq!(ids(&read_back(&mut region).unwrap()), [1, 3]);
    assert_eq!(ids(&index), [1, 3]);
}

#[test]
fn a_full_store_refuses_a_new_id_and_stays_within_its_files() {
    let mut region = formatted();
    let mut index = index();
    for id in 1..=SEGMENTS as u64 {
        let points = path(id, crate::ride::segment::PATH);
        put(&mut region, &mut index, summary(id, &points, "S"), &points).unwrap();
    }
    let points = path(200, 10);
    assert_eq!(
        put(&mut region, &mut index, summary(101, &points, "S"), &points),
        Err(Refusal::Full)
    );
    // Replacing any of the hundred still finds a pack with room.
    for id in [1, 50, 100, 7] {
        let points = path(id + 300, crate::ride::segment::PATH);
        put(&mut region, &mut index, summary(id, &points, "R"), &points).unwrap();
    }
    let index = read_back(&mut region).unwrap();
    assert_eq!(index.entries().len(), SEGMENTS);
    for entry in index.entries() {
        assert_eq!(
            loaded(&mut region, entry).unwrap().len(),
            crate::ride::segment::PATH
        );
    }
    let files = files_of(&mut region);
    assert_eq!(files.len(), PACKS as usize + 1, "{files:?}");
    for (name, length) in &files {
        let most = if name == INDEX { MAX_INDEX } else { MAX_PACK };
        assert!(
            *length as usize <= most && *length <= files::MAX_FILE,
            "{name} {length}"
        );
    }
    const { assert!(MAX_PACK < 34 * 1024 && MAX_INDEX < 7 * 1024) };
}

/// A medium whose writes stop, all of them, after `left`.
struct Cut {
    region: Region,
    left: usize,
}

impl ReadWrite for Cut {
    fn entropy(&mut self) -> u64 {
        0
    }
    fn owned_info(&mut self) -> Result<OwnedInfo, MediaError> {
        self.region.owned_info()
    }
    fn owned_read(&mut self, index: u64, out: &mut [u8]) -> Result<(), MediaError> {
        self.region.owned_read(index, out)
    }
    fn owned_write(&mut self, index: u64, input: &[u8]) -> Result<(), MediaError> {
        if self.left == 0 {
            return Err(MediaError::Failed);
        }
        self.left -= 1;
        self.region.owned_write(index, input)
    }
}

#[test]
fn a_power_cut_at_any_write_leaves_the_store_before_or_after() {
    let mut base = formatted();
    let mut index = index();
    for id in 1..=9 {
        add(&mut base, &mut index, id, id);
    }
    let before = read_back(&mut base).unwrap();
    let old = *before.get(4).unwrap();
    let new_points = path(77, 150);
    for left in 0.. {
        let mut cut = Cut {
            region: base.clone(),
            left,
        };
        let mut index = read_back(&mut cut.region).unwrap();
        let result = put(
            &mut cut,
            &mut index,
            summary(4, &new_points, "NEW"),
            &new_points,
        );
        let on_card = read_back(&mut cut.region).unwrap();
        assert_eq!(
            index.entries(),
            on_card.entries(),
            "memory follows the card at {left}"
        );
        let entry = *on_card.get(4).unwrap();
        let path = loaded(&mut cut.region, &entry).unwrap();
        if entry == old {
            assert_eq!(path.len(), 200, "{left}");
        } else {
            assert_eq!(entry.summary.name(), "NEW", "{left}");
            assert_eq!(path.len(), 150, "{left}");
        }
        for other in before.entries().iter().filter(|e| e.summary.id != 4) {
            assert_eq!(on_card.get(other.summary.id), Some(other), "{left}");
            assert!(loaded(&mut cut.region, other).is_ok(), "{left}");
        }
        if result.is_ok() {
            assert!(left > 0);
            break;
        }
    }
}

#[test]
fn an_index_of_another_version_is_foreign_and_never_written() {
    let mut region = formatted();
    let mut index = index();
    add(&mut region, &mut index, 1, 1);
    let mut bytes = std::vec![0; 8];
    bytes[..4].copy_from_slice(b"VSGI");
    bytes[4] = 2;
    put_file(&mut region, INDEX, &bytes);
    assert_eq!(read_back(&mut region).err(), Some(StoreError::Foreign));
    let mut kept = Kept::default();
    assert_eq!(
        kept.ready(&mut region, &mut index, 0),
        Err(StoreError::Foreign)
    );
    assert_eq!(kept.store, Store::Foreign);
    assert!(index.entries().is_empty());
}

#[test]
fn a_damaged_index_lists_nothing_until_the_next_segment_replaces_it() {
    let mut region = formatted();
    let mut index = index();
    add(&mut region, &mut index, 1, 1);
    put_file(&mut region, INDEX, b"VSGI\x01\x44\x01\x00garbage");
    assert_eq!(read_back(&mut region).err(), Some(StoreError::Damaged));
    let mut kept = Kept::default();
    assert_eq!(kept.ready(&mut region, &mut index, 0), Ok(()));
    assert_eq!(kept.store, Store::Damaged);
    add(&mut region, &mut index, 2, 2);
    assert_eq!(ids(&read_back(&mut region).unwrap()), [2]);
}

#[test]
fn without_a_formatted_store_nothing_is_kept() {
    let mut region = Region::default();
    let mut index = index();
    assert_eq!(read(&mut region, &mut index), Err(StoreError::Unavailable));
    let points = path(1, 10);
    assert_eq!(
        put(&mut region, &mut index, summary(1, &points, "A"), &points),
        Err(Refusal::Store(StoreError::Unavailable))
    );
    assert!(index.entries().is_empty());
    let mut kept = Kept::default();
    assert!(kept.service(false, &mut region, &mut index, 0));
    assert_eq!(kept.store, Store::Unavailable);
    assert!(!kept.service(false, &mut region, &mut index, 1));
}
