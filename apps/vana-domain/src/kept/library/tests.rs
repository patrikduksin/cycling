use super::*;
use crate::kept::course::{self as stored, Files};
use crate::ride::course::Builder;
use crate::ride::course::tests::{empty, road};
use crate::testing::{Region, formatted, put};
use device_api::bulk::{self, Error as MediaError, OwnedInfo};
use firmware_services::volume;
use std::boxed::Box;
use std::vec::Vec;

const LEGACY: Files = Files::LEGACY;

/// A course along a winding road of `km`, named `name`.
fn course(name: &str, seed: u64) -> Box<Course> {
    let mut course = empty();
    let mut builder = Builder::new();
    builder.start(&mut course, &mut ());
    for point in road(1.0 + seed as f64 * 0.25, 10.0, seed) {
        builder.push(&mut course, point, &mut ());
    }
    builder.finish(&mut course, &mut ());
    course.set_name(name.as_bytes());
    course
}

fn new(replace: Replace, activate: bool) -> New {
    New {
        source: Source::Gpx,
        ascent_m: 120,
        replace,
        activate,
    }
}

/// Add a course of `seed` to the library on `region`: its entry.
fn added(region: &mut Region, seed: u64, replace: Replace, activate: bool) -> Entry {
    let mut course = course("ROAD", seed);
    add(region, &mut course, None, new(replace, activate))
        .unwrap()
        .1
}

fn ids(library: &Library) -> Vec<u32> {
    library.entries().iter().map(|entry| entry.id).collect()
}

/// The bytes of the file `name`, if it is there.
fn file(region: &mut Region, name: &str) -> Option<Vec<u8>> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = volume::open(region, &volume::FILES, &mut sector).unwrap();
    let dir = files::mount(&mut store, &mut sector).unwrap();
    let entry = dir
        .find(&mut store, &files::Name::new(name).unwrap(), &mut sector)
        .unwrap()?;
    let mut bytes = std::vec![0; entry.length as usize];
    dir.read(&mut store, &entry, 0, &mut bytes, &mut sector)
        .unwrap();
    Some(bytes)
}

fn file_count(region: &mut Region) -> usize {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = volume::open(region, &volume::FILES, &mut sector).unwrap();
    files::mount(&mut store, &mut sector).unwrap().len()
}

/// The course `kept` loads, as a restart reads it.
fn reloaded(region: &mut Region) -> (Kept, Box<Course>) {
    let mut kept = Kept::default();
    let mut course = empty();
    let seen = Seen {
        ready: true,
        uploading: false,
    };
    assert!(kept.service(seen, region, &mut course, 0).read);
    (kept, course)
}

/// The index's `bytes` with their CRC made right again.
fn sealed(mut bytes: Vec<u8>) -> Vec<u8> {
    let body = bytes.len() - 4;
    let crc = crc32(&bytes[..body]);
    put_u32(&mut bytes, body, crc);
    bytes
}

#[test]
fn the_index_round_trips_and_damage_or_another_version_is_refused() {
    let mut region = formatted();
    for seed in 1..=3 {
        added(&mut region, seed, Replace::Nothing, seed == 2);
    }
    let bytes = file(&mut region, FILE).unwrap();
    assert_eq!(bytes.len(), HEAD + 3 * ENTRY + 4);
    let library = decode(&bytes).unwrap();
    assert_eq!(read(&mut region).unwrap(), library);
    assert_eq!(ids(&library), [1, 2, 3]);
    assert_eq!(library.active().unwrap().id, 2);
    let mut out = [0; MAX_SIZE];
    let n = encode(&library, &mut out);
    assert_eq!(out[..n], bytes[..]);

    let mut flipped = bytes.clone();
    flipped[HEAD + 9] ^= 1;
    assert_eq!(decode(&flipped), Err(StoreError::Damaged));
    assert_eq!(decode(&bytes[..bytes.len() - 1]), Err(StoreError::Damaged));
    let mut foreign = bytes.clone();
    foreign[4] = VERSION + 1;
    assert_eq!(decode(&foreign), Err(StoreError::Foreign));
    // Entries that check by their CRC but make no library.
    let broken: [(usize, u8); 6] = [
        (HEAD + 4, SLOTS + 1), // no such slot
        (HEAD + ENTRY + 4, 1), // two entries in one slot
        (HEAD + ENTRY, 1),     // two entries of one id
        (HEAD + 5, 3),         // no such source
        (HEAD + 8, b'a'),      // a name byte no course takes
        (8, 9),                // the active id lists nothing
    ];
    for (at, value) in broken {
        let mut changed = bytes.clone();
        changed[at] = value;
        assert_eq!(decode(&sealed(changed)), Err(StoreError::Damaged), "{at}");
    }
}

#[test]
fn five_courses_fit_and_a_sixth_is_refused_unless_it_replaces_one() {
    let mut region = formatted();
    for seed in 1..=5 {
        let entry = added(&mut region, seed, Replace::Nothing, seed == 2);
        assert_eq!(entry.id, seed as u32);
        assert_eq!(entry.files, Files::slot(seed as u8));
        assert_eq!(entry.ascent_m, 120);
    }
    let before = read(&mut region).unwrap();
    assert!(before.is_full());
    let mut sixth = course("SIXTH", 6);
    assert_eq!(
        add(&mut region, &mut sixth, None, new(Replace::Nothing, true)),
        Err(Refusal::Full)
    );
    assert_eq!(
        add(
            &mut region,
            &mut sixth,
            None,
            new(Replace::Course(99), false)
        ),
        Err(Refusal::Unknown)
    );
    assert_eq!(
        read(&mut region).unwrap(),
        before,
        "a refusal changes nothing"
    );

    // A replacement takes the place and slot of nothing it replaces: a new
    // id in the old one's place, in the free slot.
    let (after, entry) = add(
        &mut region,
        &mut sixth,
        None,
        new(Replace::Course(3), false),
    )
    .unwrap();
    assert_eq!((entry.id, entry.files), (6, Files::slot(6)));
    assert_eq!(entry.name(), "SIXTH");
    assert_eq!(entry.distance_m, sixth.length_m());
    assert_eq!(entry.start, sixth.points()[0]);
    assert_eq!(ids(&after), [1, 2, 6, 4, 5]);
    assert_eq!(after.active().unwrap().id, 2);
    assert_eq!(file(&mut region, "course-3.dat"), None, "its files go");

    // Full and replacing whatever is active: that one, and it stays active.
    let entry = added(&mut region, 7, Replace::WhenFull, false);
    let library = read(&mut region).unwrap();
    assert_eq!(ids(&library), [1, 7, 6, 4, 5]);
    assert_eq!(library.active().unwrap().id, entry.id);
    assert_eq!(entry.files, Files::slot(3), "the slot freed before");

    // With none active, the oldest.
    select(&mut region, None).unwrap();
    added(&mut region, 8, Replace::WhenFull, false);
    let library = read(&mut region).unwrap();
    assert_eq!(ids(&library), [8, 7, 6, 4, 5]);
    assert!(library.active().is_none());
    // Not full: nothing is replaced.
    remove(&mut region, 4).unwrap();
    added(&mut region, 9, Replace::WhenFull, false);
    assert_eq!(ids(&read(&mut region).unwrap()), [8, 7, 6, 5, 9]);
}

#[test]
fn the_active_course_loads_and_another_selected_replaces_it() {
    let mut region = formatted();
    let first = course("FIRST", 1);
    let second = course("SECOND", 2);
    let (mut kept, mut memory) = reloaded(&mut region);
    assert_eq!(kept.store, Store::Kept);
    assert!(memory.is_empty() && kept.library().entries().is_empty());

    // Added and active: the course in memory is the stored one.
    let mut upload = course("FIRST", 1);
    let a = kept
        .add(
            &mut region,
            &mut upload,
            None,
            new(Replace::Nothing, true),
            0,
        )
        .unwrap();
    assert_eq!(kept.store, Store::Kept);
    assert_eq!(kept.active_files(), Some(a.files));
    // Added, not active: the active one is read back in its place.
    memory = course("SECOND", 2);
    let b = kept
        .add(
            &mut region,
            &mut memory,
            None,
            new(Replace::Nothing, false),
            0,
        )
        .unwrap();
    assert_eq!(kept.store, Store::Kept);
    assert_eq!(memory.points(), first.points());
    assert_eq!(b.name(), "SECOND");
    assert_eq!(reloaded(&mut region).1.points(), first.points());

    kept.select(&mut region, &mut memory, Some(b.id), 0)
        .unwrap();
    assert_eq!(memory.points(), second.points());
    assert_eq!(memory.name(), "SECOND");
    assert_eq!(kept.active_files(), Some(b.files));
    assert_eq!(reloaded(&mut region).1.points(), second.points());
    assert_eq!(
        kept.select(&mut region, &mut memory, Some(77), 0),
        Err(Refusal::Unknown)
    );
    assert_eq!(memory.points(), second.points(), "a refusal keeps it");

    // Removing a course that is not active leaves the loaded one.
    kept.remove(&mut region, &mut memory, a.id).unwrap();
    assert_eq!(memory.points(), second.points());
    assert_eq!(file(&mut region, "course-1.dat"), None);
    // Removing the active one leaves none loaded.
    kept.remove(&mut region, &mut memory, b.id).unwrap();
    assert!(memory.is_empty());
    assert_eq!(kept.store, Store::Kept);
    assert!(kept.active_files().is_none());
    assert_eq!(
        kept.remove(&mut region, &mut memory, b.id),
        Err(Refusal::Unknown)
    );
    let (kept, memory) = reloaded(&mut region);
    assert!(memory.is_empty() && kept.library().entries().is_empty());
    assert_eq!(file_count(&mut region), 1, "only the index stays");

    // Selecting none unloads the course.
    let entry = added(&mut region, 3, Replace::Nothing, true);
    let (mut kept, mut memory) = reloaded(&mut region);
    assert!(!memory.is_empty());
    kept.select(&mut region, &mut memory, None, 0).unwrap();
    assert!(memory.is_empty());
    assert!(read(&mut region).unwrap().get(entry.id).is_some());
}

#[test]
fn an_active_course_whose_file_is_not_its_own_reads_as_damaged() {
    let mut region = formatted();
    let entry = added(&mut region, 1, Replace::Nothing, true);
    stored::save(&mut region, entry.files, &course("OTHER", 4)).unwrap();
    let (kept, memory) = reloaded(&mut region);
    assert_eq!(kept.store, Store::Damaged);
    assert!(memory.is_empty());
    assert_eq!(kept.library().entries().len(), 1, "still listed");
}

#[test]
fn the_single_course_kept_before_the_library_joins_it_in_place() {
    let mut region = formatted();
    let old = course("OLD ROUTE", 2);
    stored::save(&mut region, LEGACY, &old).unwrap();
    stored::save_turns(&mut region, LEGACY, course::key(&old), &[], false).unwrap();
    let old_file = file(&mut region, "course.dat").unwrap();

    let (kept, memory) = reloaded(&mut region);
    assert_eq!(kept.store, Store::Kept);
    assert_eq!(memory.points(), old.points());
    let library = kept.library();
    assert_eq!(ids(library), [LEGACY_ID]);
    let entry = library.active().unwrap();
    assert_eq!(entry.files, LEGACY);
    assert_eq!(entry.name(), "OLD ROUTE");
    assert_eq!(entry.distance_m, old.length_m());
    assert_eq!(entry.ascent_m, 0, "the old file has no elevations");
    assert_eq!(file(&mut region, FILE), None, "reading writes nothing");

    // The first change writes an index that lists it where it is.
    let new_entry = added(&mut region, 3, Replace::Nothing, false);
    assert_eq!(new_entry.id, LEGACY_ID + 1);
    let library = read(&mut region).unwrap();
    assert_eq!(ids(&library), [LEGACY_ID, new_entry.id]);
    assert_eq!(library.active().unwrap().files, LEGACY);
    assert_eq!(file(&mut region, "course.dat"), Some(old_file));
    assert_eq!(reloaded(&mut region).1.points(), old.points());

    // Only an index that no longer lists it removes it.
    remove(&mut region, LEGACY_ID).unwrap();
    assert_eq!(file(&mut region, "course.dat"), None);
    assert_eq!(file(&mut region, "course-turns.dat"), None);
    assert!(reloaded(&mut region).1.is_empty());
}

#[test]
fn a_damaged_course_without_an_index_is_replaced_by_the_first_course() {
    let mut region = formatted();
    put(&mut region, "course.dat", b"VCRS not a course");
    let (kept, memory) = reloaded(&mut region);
    assert_eq!(kept.store, Store::Damaged);
    assert!(memory.is_empty());
    let entry = added(&mut region, 1, Replace::Nothing, true);
    assert_eq!(entry.id, 1);
    assert_eq!(file(&mut region, "course.dat"), None);
    let (kept, memory) = reloaded(&mut region);
    assert_eq!(kept.store, Store::Kept);
    assert!(!memory.is_empty());
}

#[test]
fn a_damaged_index_lists_nothing_until_a_course_replaces_it() {
    let mut region = formatted();
    added(&mut region, 1, Replace::Nothing, true);
    let mut bytes = file(&mut region, FILE).unwrap();
    bytes[HEAD + 9] ^= 1;
    put(&mut region, FILE, &bytes);
    let (kept, memory) = reloaded(&mut region);
    assert_eq!(kept.store, Store::Damaged);
    assert!(memory.is_empty() && kept.library().entries().is_empty());
    assert_eq!(remove(&mut region, 1), Err(Refusal::Unknown));
    added(&mut region, 2, Replace::Nothing, true);
    assert_eq!(reloaded(&mut region).0.store, Store::Kept);
}

#[test]
fn a_foreign_index_is_kept_and_refuses_every_change() {
    let mut region = formatted();
    added(&mut region, 1, Replace::Nothing, true);
    let mut bytes = file(&mut region, FILE).unwrap();
    bytes[4] = VERSION + 1;
    let bytes = sealed(bytes);
    put(&mut region, FILE, &bytes);
    let (kept, memory) = reloaded(&mut region);
    assert_eq!(kept.store, Store::Foreign);
    assert!(memory.is_empty());
    let foreign = Err(Refusal::Store(StoreError::Foreign));
    let mut upload = course("NEW", 2);
    assert_eq!(
        add(&mut region, &mut upload, None, new(Replace::WhenFull, true)).map(drop),
        foreign
    );
    assert_eq!(select(&mut region, Some(1)).map(drop), foreign);
    assert_eq!(remove(&mut region, 1).map(drop), foreign);
    assert_eq!(file(&mut region, FILE), Some(bytes), "never written over");
}

#[test]
fn without_a_formatted_store_or_room_nothing_changes() {
    let mut blank = Region::default();
    let mut upload = course("NOWHERE", 1);
    assert_eq!(
        add(&mut blank, &mut upload, None, new(Replace::Nothing, true)),
        Err(Refusal::Store(StoreError::Unavailable))
    );
    assert_eq!(read(&mut blank), Err(StoreError::Unavailable));

    // A store whose directory is full refuses the course cleanly.
    let mut region = formatted();
    added(&mut region, 1, Replace::Nothing, true);
    let before = read(&mut region).unwrap();
    for n in 0.. {
        let mut sector = [0; SECTOR_SIZE];
        let mut store = volume::open(&mut region, &volume::FILES, &mut sector).unwrap();
        let name = files::Name::new(&std::format!("x{n}.dat")).unwrap();
        if files::write(&mut store, &name, b"x", &mut sector).is_err() {
            break;
        }
    }
    let mut upload = course("NO ROOM", 2);
    assert_eq!(
        add(&mut region, &mut upload, None, new(Replace::Nothing, true)),
        Err(Refusal::Store(StoreError::Full))
    );
    assert_eq!(read(&mut region).unwrap(), before);
    assert!(!reloaded(&mut region).1.is_empty());
}

/// A region that fails every sector write after the first `writes`, as a
/// power cut does.
struct Cut {
    region: Region,
    writes: usize,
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
        for (index, input) in (index..).zip(bulk::sectors(input)?) {
            if self.writes == 0 {
                return Err(MediaError::Failed);
            }
            self.writes -= 1;
            self.region.owned_write(index, input)?;
        }
        Ok(())
    }
}

/// Cut `change` short after each number of sector writes in turn: every
/// cut leaves the library before or after it, and its active course loads.
/// Returns how many writes the whole change took.
fn cut_everywhere(region: &Region, mut change: impl FnMut(&mut Cut) -> bool) -> usize {
    let before = read(&mut region.clone()).unwrap();
    let mut after = None;
    for writes in 0.. {
        let mut media = Cut {
            region: region.clone(),
            writes,
        };
        let done = change(&mut media);
        let mut region = media.region;
        let library = read(&mut region).unwrap();
        let (kept, memory) = reloaded(&mut region);
        assert_eq!(kept.store, Store::Kept, "{writes} writes");
        assert_eq!(
            memory.is_empty(),
            library.active().is_none(),
            "{writes} writes"
        );
        assert!(file_count(&mut region) <= 2 * (SLOTS as usize + 1) + 1);
        if done {
            assert_ne!(library, before);
            return writes;
        }
        match after {
            None if library != before => after = Some(library),
            None => {}
            Some(after) => assert_eq!(library, after, "{writes} writes"),
        }
    }
    unreachable!()
}

#[test]
fn a_cut_at_any_write_leaves_a_library_that_reads() {
    let mut region = formatted();
    for seed in 1..=5 {
        added(&mut region, seed, Replace::Nothing, seed == 2);
    }
    // Replacing the active course in a full library.
    let writes = cut_everywhere(&region, |media| {
        let mut upload = course("NEW", 9);
        add(
            media,
            &mut upload,
            Some((&[], false)),
            new(Replace::Course(2), false),
        )
        .is_ok()
    });
    assert!(writes > 3, "{writes}");
    cut_everywhere(&region, |media| remove(media, 2).is_ok());
    cut_everywhere(&region, |media| select(media, Some(4)).is_ok());

    // Changes after a cut find their way: orphans are written over.
    let mut media = Cut {
        region: region.clone(),
        writes: 3,
    };
    let mut upload = course("CUT", 10);
    assert!(add(&mut media, &mut upload, None, new(Replace::Course(1), true)).is_err());
    let mut region = media.region;
    for seed in 11..30 {
        added(&mut region, seed, Replace::WhenFull, seed % 3 == 0);
        let library = read(&mut region).unwrap();
        assert!(library.is_full());
        assert!(file_count(&mut region) <= 2 * (SLOTS as usize + 1) + 1);
    }

    // Joining the single course kept before the library.
    let mut region = formatted();
    stored::save(&mut region, LEGACY, &course("OLD", 3)).unwrap();
    cut_everywhere(&region, |media| {
        let mut upload = course("NEW", 4);
        add(media, &mut upload, None, new(Replace::Nothing, true)).is_ok()
    });
    cut_everywhere(&region, |media| remove(media, LEGACY_ID).is_ok());
}

#[test]
fn sources_name_themselves_for_the_phone() {
    for source in Source::ALL {
        assert_eq!(Source::parse(source.name()), Some(source));
    }
    assert_eq!(Source::parse("strava"), None);
    let mut region = formatted();
    let mut upload = course("SEGMENT", 1);
    let new = New {
        source: Source::StravaSegment,
        ..new(Replace::Nothing, false)
    };
    add(&mut region, &mut upload, None, new).unwrap();
    assert_eq!(
        read(&mut region).unwrap().entries()[0].source,
        Source::StravaSegment
    );
    // A course without a name takes one from its id.
    let mut upload = course("", 2);
    let entry = add(&mut region, &mut upload, None, new).unwrap().1;
    assert_eq!(entry.name(), "COURSE 2");
    assert_eq!(upload.name(), "COURSE 2");
}
