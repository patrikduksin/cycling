//! The courses VANA keeps: up to [`COURSES`] on FILES, each in files of its
//! own ([`Files`]), listed in `courses.dat` with what the device's list and
//! the phone show of each. One of them may be active: the course loaded,
//! which a ride follows. Selecting another loads it; removing the active
//! one leaves no course loaded.
//!
//! The file store commits one file at a time, so every change writes in an
//! order whose cut at any point leaves a library that reads. A course goes
//! to a slot no entry uses (there is one more slot than courses, so a
//! replacement never writes over the course it replaces), then its turns,
//! then the index; only after the index are the files of a course it no
//! longer lists removed. A cut before the index leaves files no entry
//! names, which the next course written to that slot replaces; a cut after
//! it leaves files of a course that is gone, likewise. Each entry holds its
//! course's key (`course::key`), so files that are not its own read as
//! damaged, never as another course.
//!
//! Before the library VANA kept one course, in `course.dat`. Without an
//! index that course is the library's one entry, active, read in place
//! ([`Files::LEGACY`]): nothing is rewritten, and the index written by the
//! first change lists it where it is. Only an index that no longer lists it
//! removes `course.dat`.
//!
//! Persisted, little-endian:
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 0..4 | magic `VCLB` |
//! | 4 | version, 1 |
//! | 5 | entry length, 52 |
//! | 6 | entries `n`, up to 5 |
//! | 7 | zero |
//! | 8..12 | the active course's id, 0 for none |
//! | 12..16 | the id the next course takes |
//! | 16.. | `n` entries of 52 bytes, oldest first |
//! | 16+52n.. | CRC32 of every byte before it |
//!
//! Each entry:
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 0..4 | id, from 1 |
//! | 4 | files: 0 for `course.dat`, else the slot, 1 to 6 |
//! | 5 | source: 0 GPX, 1 Strava route, 2 Strava segment |
//! | 6 | name length, up to 24 |
//! | 7 | zero |
//! | 8..32 | the name, as a course name holds it, zero padded |
//! | 32..36 | distance in metres |
//! | 36..40 | total ascent in metres, 0 without elevations |
//! | 40..48 | the start: latitude, then longitude, in 1e-7 degrees (i32 each) |
//! | 48..52 | the course's key |
//!
//! The index is replaced in one atomic commit. A file of another version
//! is foreign: no course loads, and it is never written over. A file of
//! this version that does not decode lists nothing, and the next course
//! added replaces it.
use super::course::{self as stored, Files};
use super::{RETRY_MS, StoreError};
use crate::ride::another_version;
use crate::ride::course::turns::Turn;
use crate::ride::course::{self, Course, NAME, Point, Summary, name_byte};
use device_api::bulk::{ReadWrite, SECTOR_SIZE};
use firmware_services::checksum::crc32;
use firmware_services::files;
use firmware_services::le::{get_u32, put_u32};

/// Courses the library holds.
pub const COURSES: usize = 5;
/// File slots: one more than courses, so a new course always has one free.
const SLOTS: u8 = COURSES as u8 + 1;
const FILE: &str = "courses.dat";
pub const VERSION: u8 = 1;
const MAGIC: &[u8; 4] = b"VCLB";
const HEAD: usize = 16;
const ENTRY: usize = 52;
pub const MAX_SIZE: usize = HEAD + COURSES * ENTRY + 4;
/// The id `course.dat` takes in a library without an index.
const LEGACY_ID: u32 = 1;

/// Where a course came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    Gpx,
    StravaRoute,
    StravaSegment,
}

impl Source {
    const ALL: [Self; 3] = [Self::Gpx, Self::StravaRoute, Self::StravaSegment];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Gpx => "gpx",
            Self::StravaRoute => "strava-route",
            Self::StravaSegment => "strava-segment",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.name() == text)
    }

    const fn code(self) -> u8 {
        self as u8
    }
}

/// One course the library lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Stable while the course is kept; never given to another.
    pub id: u32,
    pub files: Files,
    pub source: Source,
    name: [u8; NAME],
    name_len: u8,
    pub distance_m: u32,
    pub ascent_m: u32,
    pub start: Point,
    /// The course's key, which its file must end with.
    pub key: u32,
}

impl Entry {
    const BLANK: Self = Self {
        id: 0,
        files: Files::LEGACY,
        source: Source::Gpx,
        name: [0; NAME],
        name_len: 0,
        distance_m: 0,
        ascent_m: 0,
        start: Point {
            lat_e7: 0,
            lon_e7: 0,
        },
        key: 0,
    };

    fn new(id: u32, files: Files, source: Source, ascent_m: u32, summary: &Summary) -> Self {
        Self {
            id,
            files,
            source,
            name: summary.name,
            name_len: summary.name_len,
            distance_m: summary.length_m,
            ascent_m,
            start: summary.start,
            key: summary.key,
        }
    }

    /// The course's name: capitals, digits, space and `-._'`.
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..usize::from(self.name_len)]).unwrap_or("")
    }
}

/// The courses kept, oldest first, and which is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Library {
    entries: [Entry; COURSES],
    len: u8,
    /// The active course's id, 0 for none.
    active: u32,
    next_id: u32,
}

impl Default for Library {
    fn default() -> Self {
        Self::new()
    }
}

impl Library {
    pub const fn new() -> Self {
        Self {
            entries: [Entry::BLANK; COURSES],
            len: 0,
            active: 0,
            next_id: 1,
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries[..usize::from(self.len)]
    }

    pub fn get(&self, id: u32) -> Option<&Entry> {
        self.entries().iter().find(|entry| entry.id == id)
    }

    pub fn active(&self) -> Option<&Entry> {
        self.get(self.active)
    }

    pub fn is_full(&self) -> bool {
        usize::from(self.len) == COURSES
    }

    fn position(&self, id: u32) -> Option<usize> {
        self.entries().iter().position(|entry| entry.id == id)
    }

    fn uses(&self, files: Files) -> bool {
        self.entries().iter().any(|entry| entry.files == files)
    }

    /// A slot no entry uses; there is always one.
    fn free_slot(&self) -> Files {
        (1..=SLOTS)
            .map(Files::slot)
            .find(|files| !self.uses(*files))
            .expect("one more slot than courses")
    }

    fn push(&mut self, entry: Entry) {
        self.entries[usize::from(self.len)] = entry;
        self.len += 1;
    }

    fn remove_at(&mut self, at: usize) -> Entry {
        let entry = self.entries[at];
        self.entries.copy_within(at + 1..usize::from(self.len), at);
        self.len -= 1;
        if self.active == entry.id {
            self.active = 0;
        }
        entry
    }
}

/// `library` as the index's bytes into `out`; how many.
pub fn encode(library: &Library, out: &mut [u8; MAX_SIZE]) -> usize {
    let entries = library.entries();
    out[..4].copy_from_slice(MAGIC);
    out[4] = VERSION;
    out[5] = ENTRY as u8;
    out[6] = entries.len() as u8;
    out[7] = 0;
    put_u32(out, 8, library.active);
    put_u32(out, 12, library.next_id);
    for (index, entry) in entries.iter().enumerate() {
        let bytes = &mut out[HEAD + index * ENTRY..HEAD + (index + 1) * ENTRY];
        put_u32(bytes, 0, entry.id);
        bytes[4] = entry.files.number();
        bytes[5] = entry.source.code();
        bytes[6] = entry.name_len;
        bytes[7] = 0;
        bytes[8..8 + NAME].copy_from_slice(&entry.name);
        put_u32(bytes, 32, entry.distance_m);
        put_u32(bytes, 36, entry.ascent_m);
        put_u32(bytes, 40, entry.start.lat_e7 as u32);
        put_u32(bytes, 44, entry.start.lon_e7 as u32);
        put_u32(bytes, 48, entry.key);
    }
    let body = HEAD + entries.len() * ENTRY;
    let crc = crc32(&out[..body]);
    put_u32(out, body, crc);
    body + 4
}

/// What the index's `bytes` list, or why they list nothing.
pub fn decode(bytes: &[u8]) -> Result<Library, StoreError> {
    if another_version(bytes, MAGIC, VERSION) {
        return Err(StoreError::Foreign);
    }
    let count = usize::from(*bytes.get(6).ok_or(StoreError::Damaged)?);
    let body = HEAD + count * ENTRY;
    if count > COURSES
        || bytes.len() != body + 4
        || bytes[..4] != *MAGIC
        || bytes[5] != ENTRY as u8
        || bytes[7] != 0
        || crc32(&bytes[..body]) != get_u32(bytes, body)
    {
        return Err(StoreError::Damaged);
    }
    let mut library = Library {
        active: get_u32(bytes, 8),
        next_id: get_u32(bytes, 12),
        ..Library::new()
    };
    for bytes in bytes[HEAD..body].as_chunks::<ENTRY>().0 {
        let entry = entry_of(bytes).ok_or(StoreError::Damaged)?;
        if entry.id >= library.next_id
            || library.get(entry.id).is_some()
            || library.uses(entry.files)
        {
            return Err(StoreError::Damaged);
        }
        library.push(entry);
    }
    if library.active != 0 && library.active().is_none() {
        return Err(StoreError::Damaged);
    }
    Ok(library)
}

fn entry_of(bytes: &[u8; ENTRY]) -> Option<Entry> {
    let id = get_u32(bytes, 0);
    let name_len = bytes[6];
    let name = &bytes[8..8 + NAME];
    let source = Source::ALL.get(usize::from(bytes[5])).copied()?;
    let named = usize::from(name_len) <= NAME
        && name[..usize::from(name_len)].iter().all(|&b| name_byte(b))
        && name[usize::from(name_len)..].iter().all(|&b| b == 0);
    if id == 0 || bytes[4] > SLOTS || bytes[7] != 0 || !named {
        return None;
    }
    let start = Point::new(get_u32(bytes, 40) as i32, get_u32(bytes, 44) as i32)?;
    let mut entry = Entry {
        id,
        files: Files::slot(bytes[4]),
        source,
        name_len,
        distance_m: get_u32(bytes, 32),
        ascent_m: get_u32(bytes, 36),
        start,
        key: get_u32(bytes, 48),
        ..Entry::BLANK
    };
    entry.name.copy_from_slice(name);
    Some(entry)
}

fn index_name() -> files::Name {
    files::Name::new(FILE).expect("a valid file name")
}

/// What the index lists; `None` without one.
fn read_index(media: &mut impl ReadWrite) -> Result<Option<Library>, StoreError> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = stored::open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(stored::error)?;
    let Some(entry) = dir
        .find(&mut store, &index_name(), &mut sector)
        .map_err(stored::error)?
    else {
        return Ok(None);
    };
    let mut bytes = [0; MAX_SIZE];
    let length = (entry.length as usize).min(MAX_SIZE);
    let n = dir
        .read(&mut store, &entry, 0, &mut bytes[..length], &mut sector)
        .map_err(stored::error)?;
    if entry.length as usize > MAX_SIZE {
        return Err(match another_version(&bytes, MAGIC, VERSION) {
            true => StoreError::Foreign,
            false => StoreError::Damaged,
        });
    }
    decode(&bytes[..n]).map(Some)
}

/// The library without an index: the course in `course.dat`, active, or
/// nothing.
fn legacy(media: &mut impl ReadWrite) -> Result<Library, StoreError> {
    let mut library = Library::new();
    if let Some(summary) = stored::summary(media, Files::LEGACY)? {
        library.push(Entry::new(
            LEGACY_ID,
            Files::LEGACY,
            Source::Gpx,
            0,
            &summary,
        ));
        library.active = LEGACY_ID;
        library.next_id = LEGACY_ID + 1;
    }
    Ok(library)
}

/// The library on the card.
pub fn read(media: &mut impl ReadWrite) -> Result<Library, StoreError> {
    match read_index(media)? {
        Some(library) => Ok(library),
        None => legacy(media),
    }
}

/// The library a change starts from, and whether it has no index yet.
/// A damaged index, or a damaged `course.dat` without one, lists nothing
/// and is replaced; a foreign index refuses the change.
fn current(media: &mut impl ReadWrite) -> Result<(Library, bool), StoreError> {
    match read_index(media) {
        Ok(Some(library)) => Ok((library, false)),
        Err(StoreError::Damaged) => Ok((Library::new(), false)),
        Err(error) => Err(error),
        Ok(None) => match legacy(media) {
            Ok(library) => Ok((library, true)),
            Err(StoreError::Damaged) => Ok((Library::new(), true)),
            Err(error) => Err(error),
        },
    }
}

fn save_index(media: &mut impl ReadWrite, library: &Library) -> Result<(), StoreError> {
    let mut bytes = [0; MAX_SIZE];
    let n = encode(library, &mut bytes);
    stored::write(media, &index_name(), |put| put(&bytes[..n]))
}

/// Remove the files `before` used that `after`, now on the card, does not.
/// What fails stays as files no entry names.
fn tidy(media: &mut impl ReadWrite, before: &Library, after: &Library, unindexed: bool) {
    let legacy = unindexed && !before.uses(Files::LEGACY);
    let gone = before
        .entries()
        .iter()
        .map(|entry| entry.files)
        .chain(legacy.then_some(Files::LEGACY))
        .filter(|files| !after.uses(*files));
    for files in gone {
        if let Err(error) = stored::delete(media, files) {
            log::warn!(target: "sdk.course", "library_tidy_failed slot={} error={error:?}", files.number());
        }
    }
}

/// Why the library refused a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It holds [`COURSES`] and was not asked to replace one.
    Full,
    /// No course has that id.
    Unknown,
    Store(StoreError),
}

impl From<StoreError> for Refusal {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Which course a new one takes the place of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replace {
    /// None: a full library refuses it.
    Nothing,
    /// The course of this id.
    Course(u32),
    /// When full, the active course, or the oldest without one.
    WhenFull,
}

/// A course to add, beside its points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct New {
    pub source: Source,
    pub ascent_m: u32,
    pub replace: Replace,
    /// Make it the active course. A course that replaces the active one is
    /// active either way.
    pub activate: bool,
}

/// Add `course`, with the `turns` found as it uploaded (and whether there
/// were more), to the library on `media`: the library after, and its
/// entry. A course without a name is named `COURSE <id>`.
pub fn add(
    media: &mut impl ReadWrite,
    course: &mut Course,
    turns: Option<(&[Turn], bool)>,
    new: New,
) -> Result<(Library, Entry), Refusal> {
    let (before, unindexed) = current(media)?;
    let mut after = before;
    let replaced = match new.replace {
        Replace::Course(id) => Some(after.position(id).ok_or(Refusal::Unknown)?),
        Replace::WhenFull if after.is_full() => Some(after.position(after.active).unwrap_or(0)),
        _ if after.is_full() => return Err(Refusal::Full),
        _ => None,
    };
    let id = after.next_id;
    let files = after.free_slot();
    if course.name().is_empty() {
        use core::fmt::Write;
        let mut name = heapless::String::<NAME>::new();
        let _ = write!(name, "COURSE {id}");
        course.set_name(name.as_bytes());
    }
    stored::save(media, files, course)?;
    let summary = Summary::of(course);
    let turned = match turns {
        Some((turns, full)) => stored::save_turns(media, files, summary.key, turns, full),
        None => stored::delete_turns(media, files),
    };
    if let Err(error) = turned {
        log::warn!(target: "sdk.course", "turns_not_saved error={error:?}");
    }
    let entry = Entry::new(id, files, new.source, new.ascent_m, &summary);
    let mut activate = new.activate;
    match replaced {
        Some(at) => {
            activate |= after.entries[at].id == after.active;
            after.entries[at] = entry;
        }
        None => after.push(entry),
    }
    after.next_id = id.saturating_add(1);
    if activate {
        after.active = id;
    }
    save_index(media, &after)?;
    tidy(media, &before, &after, unindexed);
    Ok((after, entry))
}

/// Make the course `id` the active one, or none: the library after.
pub fn select(media: &mut impl ReadWrite, id: Option<u32>) -> Result<Library, Refusal> {
    let (before, unindexed) = current(media)?;
    let id = id.unwrap_or(0);
    if id != 0 && before.get(id).is_none() {
        return Err(Refusal::Unknown);
    }
    let after = Library {
        active: id,
        ..before
    };
    if after != before || unindexed {
        save_index(media, &after)?;
        tidy(media, &before, &after, unindexed);
    }
    Ok(after)
}

/// Remove the course `id`: the library after, the entry it was, and
/// whether it was the active course.
pub fn remove(media: &mut impl ReadWrite, id: u32) -> Result<(Library, Entry, bool), Refusal> {
    let (before, unindexed) = current(media)?;
    let at = before.position(id).ok_or(Refusal::Unknown)?;
    let mut after = before;
    let entry = after.remove_at(at);
    save_index(media, &after)?;
    tidy(media, &before, &after, unindexed);
    Ok((after, entry, before.active == id))
}

/// What the library and the loaded course are, as last read or written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Store {
    /// Not read yet, or the course in memory is not the active one.
    #[default]
    Unread,
    /// The course in memory is the active one, or there is none.
    Kept,
    /// No card, no FILES volume or no formatted file store.
    Unavailable,
    /// The index or the active course's file does not decode; it stays
    /// until replaced.
    Damaged,
    /// The index is of another version: kept, never written over.
    Foreign,
}

impl Store {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unread => "reading",
            Self::Kept => "kept",
            Self::Unavailable => "unavailable",
            Self::Damaged => "damaged",
            Self::Foreign => "foreign",
        }
    }
}

/// The library as last read or written, and whether the loaded course is
/// its active one.
#[derive(Clone, Copy, Debug, Default)]
pub struct Kept {
    pub store: Store,
    library: Library,
    retry_at: u64,
    /// The bulk medium was usable at the last service.
    card_ready: bool,
}

state!(Kept {
    store,
    library,
    retry_at,
    card_ready,
});

#[derive(Clone, Copy, Debug)]
pub struct Seen {
    /// The bulk medium is usable.
    pub ready: bool,
    pub uploading: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Out {
    pub read: bool,
}

impl Kept {
    pub fn library(&self) -> &Library {
        &self.library
    }

    /// The files of the active course, whose turns the loaded course reads.
    pub fn active_files(&self) -> Option<Files> {
        self.library.active().map(|entry| entry.files)
    }

    /// The result of reading or writing the library and the active course.
    fn took(&mut self, result: Result<(), StoreError>, now: u64) {
        if let Err(error) = result {
            log::warn!(target: "sdk.course", "load_failed error={error:?}");
        }
        self.store = match result {
            Ok(()) => Store::Kept,
            Err(StoreError::Media) => {
                self.retry_at = now.saturating_add(RETRY_MS);
                Store::Unread
            }
            Err(StoreError::Damaged) => Store::Damaged,
            Err(StoreError::Foreign) => Store::Foreign,
            Err(StoreError::Unavailable | StoreError::Full) => Store::Unavailable,
        };
    }

    /// Read the library and load its active course into `course`.
    fn load(&mut self, media: &mut impl ReadWrite, course: &mut Course) -> Result<(), StoreError> {
        course.clear();
        self.library = Library::new();
        self.library = read(media)?;
        self.load_active(media, course)
    }

    fn load_active(
        &self,
        media: &mut impl ReadWrite,
        course: &mut Course,
    ) -> Result<(), StoreError> {
        course.clear();
        let Some(entry) = self.library.active() else {
            return Ok(());
        };
        stored::load(media, entry.files, course)?;
        if course.is_empty() || course::key(course) != entry.key {
            course.clear();
            return Err(StoreError::Damaged);
        }
        Ok(())
    }

    /// Read the library and its active course while unread, unless an
    /// upload is under way, and once the card that was not ready is.
    pub fn service(
        &mut self,
        seen: Seen,
        media: &mut impl ReadWrite,
        course: &mut Course,
        now: u64,
    ) -> Out {
        let Seen { ready, uploading } = seen;
        if ready && !self.card_ready && self.store == Store::Unavailable {
            self.store = Store::Unread;
        }
        self.card_ready = ready;
        if self.store != Store::Unread || uploading || now < self.retry_at {
            return Out::default();
        }
        let result = self.load(media, course);
        self.took(result, now);
        Out { read: true }
    }

    /// Add the course built in `course` (see [`add`]). When it is not the
    /// active one, the active course is read back into `course`.
    pub fn add(
        &mut self,
        media: &mut impl ReadWrite,
        course: &mut Course,
        turns: Option<(&[Turn], bool)>,
        new: New,
        now: u64,
    ) -> Result<Entry, Refusal> {
        let (library, entry) = add(media, course, turns, new)?;
        self.library = library;
        let result = match library.active == entry.id {
            true => Ok(()),
            false => self.load_active(media, course),
        };
        self.took(result, now);
        Ok(entry)
    }

    /// Make the course `id` (or none) the active one and load it into
    /// `course`.
    pub fn select(
        &mut self,
        media: &mut impl ReadWrite,
        course: &mut Course,
        id: Option<u32>,
        now: u64,
    ) -> Result<(), Refusal> {
        self.library = select(media, id)?;
        let result = self.load_active(media, course);
        self.took(result, now);
        result.map_err(Refusal::Store)
    }

    /// Remove the course `id`; removing the active one empties `course`.
    pub fn remove(
        &mut self,
        media: &mut impl ReadWrite,
        course: &mut Course,
        id: u32,
    ) -> Result<Entry, Refusal> {
        let (library, entry, was_active) = remove(media, id)?;
        self.library = library;
        if was_active {
            course.clear();
            self.store = Store::Kept;
        }
        Ok(entry)
    }
}

#[cfg(test)]
mod tests;
