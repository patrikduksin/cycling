//! The files one kept course is in: its points (`ride::course`) and the
//! turns found as it uploaded (`ride::course::stored`), each written in one
//! atomic commit. [`super::library`] decides which course is in which files.
use super::StoreError;
use crate::ride::course::stored::{self, Stored};
use crate::ride::course::turns::Turn;
use crate::ride::course::{Course, DecodeError, Point, Summary, decode, encode, summarize};
use device_api::bulk::{ReadWrite, SECTOR_SIZE};
use firmware_services::checksum::Crc32;
use firmware_services::{files, volume};

/// The files of one course: slot 0 is `course.dat` and `course-turns.dat`,
/// where VANA kept its one course before the library; slot `n` is
/// `course-n.dat` and `course-n-turns.dat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Files(u8);

impl Files {
    /// The single course's files, which the library reads but never writes.
    pub const LEGACY: Self = Self(0);

    pub const fn slot(slot: u8) -> Self {
        Self(slot)
    }

    pub const fn number(self) -> u8 {
        self.0
    }

    fn course(self) -> files::Name {
        self.name("")
    }

    fn turns(self) -> files::Name {
        self.name("-turns")
    }

    fn name(self, suffix: &str) -> files::Name {
        use core::fmt::Write;
        let mut text = heapless::String::<{ files::NAME }>::new();
        let _ = match self.0 {
            0 => write!(text, "course{suffix}.dat"),
            n => write!(text, "course-{n}{suffix}.dat"),
        };
        files::Name::new(&text).expect("a valid file name")
    }
}

pub(super) fn error(error: files::Error) -> StoreError {
    use device_api::bulk::Error as Media;
    match error {
        files::Error::Media(Media::Failed) | files::Error::Stale => StoreError::Media,
        files::Error::Full | files::Error::TooLarge => StoreError::Full,
        files::Error::Mismatch => StoreError::Damaged,
        _ => StoreError::Unavailable,
    }
}

pub(super) fn open<'a, M: ReadWrite>(
    media: &'a mut M,
    sector: &mut files::Sector,
) -> Result<volume::Volume<'a, M>, StoreError> {
    volume::open(media, &volume::FILES, sector).map_err(|error| match error {
        volume::Error::Media(device_api::bulk::Error::Failed) => StoreError::Media,
        _ => StoreError::Unavailable,
    })
}

/// Hand the file `name`, of its length, to `decode` with a reader of it;
/// `None` without the file.
fn read_file<T>(
    media: &mut impl ReadWrite,
    name: &files::Name,
    decode: impl FnOnce(u32, &mut dyn FnMut(u32, &mut [u8]) -> Result<(), files::Error>) -> T,
) -> Result<Option<T>, StoreError> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(error)?;
    let Some(entry) = dir.find(&mut store, name, &mut sector).map_err(error)? else {
        return Ok(None);
    };
    let mut read = |offset: u32, out: &mut [u8]| -> Result<(), files::Error> {
        let mut sector = [0; SECTOR_SIZE];
        let n = dir.read(&mut store, &entry, offset, out, &mut sector)?;
        if n == out.len() {
            Ok(())
        } else {
            Err(files::Error::Range)
        }
    };
    Ok(Some(decode(entry.length, &mut read)))
}

fn decoded<T>(result: Result<T, DecodeError<files::Error>>) -> Result<T, StoreError> {
    match result {
        Ok(value) => Ok(value),
        Err(DecodeError::Read(files::Error::Range)) | Err(DecodeError::Damaged) => {
            Err(StoreError::Damaged)
        }
        Err(DecodeError::Read(read)) => Err(error(read)),
    }
}

/// The course in `files` into `course`; empty when there is none.
pub fn load(
    media: &mut impl ReadWrite,
    files: Files,
    course: &mut Course,
) -> Result<(), StoreError> {
    course.clear();
    match read_file(media, &files.course(), |length, read| {
        decode(length, read, &mut *course)
    })? {
        None => Ok(()),
        Some(result) => decoded(result),
    }
}

/// What a library lists of the course in `files`, read without holding its
/// points; `None` when there is none.
pub fn summary(media: &mut impl ReadWrite, files: Files) -> Result<Option<Summary>, StoreError> {
    read_file(media, &files.course(), |length, read| {
        summarize(length, read)
    })?
    .map(decoded)
    .transpose()
}

/// The shape of the course in `files` in up to `out.len()` of its points
/// (`course::outline`); `None` when there is none.
pub fn outline(
    media: &mut impl ReadWrite,
    files: Files,
    out: &mut [Point],
) -> Result<Option<usize>, StoreError> {
    read_file(media, &files.course(), |length, read| {
        crate::ride::course::outline(length, read, &mut *out)
    })?
    .map(decoded)
    .transpose()
}

/// Store `course` in `files`, replacing the file there in one atomic
/// commit. A store the host has not formatted is not formatted here.
pub fn save(media: &mut impl ReadWrite, files: Files, course: &Course) -> Result<(), StoreError> {
    write(media, &files.course(), |put| encode(course, put))
}

/// Write the file `encode` gives, twice: once for its length and CRC, then
/// to the store.
pub(super) fn write(
    media: &mut impl ReadWrite,
    name: &files::Name,
    encode: impl Fn(&mut dyn FnMut(&[u8])),
) -> Result<(), StoreError> {
    let mut length = 0u32;
    let mut crc = Crc32::new();
    encode(&mut |bytes| {
        length += bytes.len() as u32;
        crc = crc.update(bytes);
    });
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    let dir = files::mount(&mut store, &mut sector).map_err(error)?;
    let mut writer = dir
        .begin(&mut store, name, length, &mut sector)
        .map_err(error)?;
    // Whole sectors to the writer, and the short last one at the end.
    let mut held = [0u8; SECTOR_SIZE];
    let mut filled = 0;
    let mut failed = None;
    encode(&mut |mut bytes| {
        while !bytes.is_empty() && failed.is_none() {
            let n = bytes.len().min(SECTOR_SIZE - filled);
            held[filled..filled + n].copy_from_slice(&bytes[..n]);
            filled += n;
            bytes = &bytes[n..];
            if filled == SECTOR_SIZE {
                failed = writer.write(&mut store, &held).err();
                filled = 0;
            }
        }
    });
    if let Some(failed) = failed {
        return Err(error(failed));
    }
    writer.write(&mut store, &held[..filled]).map_err(error)?;
    writer
        .commit(&mut store, crc.finish(), core::slice::from_mut(&mut sector))
        .map_err(error)?;
    Ok(())
}

/// The turns stored in `files` for the course `key` into `turns`: how
/// many, or `None` when there are none of this course's that decode.
pub fn load_turns(
    media: &mut impl ReadWrite,
    files: Files,
    key: u32,
    turns: &mut [Turn],
) -> Result<Option<Stored>, StoreError> {
    let read = read_file(media, &files.turns(), |length, read| {
        stored::decode(length, read, turns)
    })?;
    match read {
        None | Some(Err(files::Error::Range)) => Ok(None),
        Some(Ok(stored)) => Ok(stored.filter(|stored| stored.key == key)),
        Some(Err(failed)) => Err(error(failed)),
    }
}

/// Store `turns` of the course `key` in `files`, replacing the file there
/// in one atomic commit.
pub fn save_turns(
    media: &mut impl ReadWrite,
    files: Files,
    key: u32,
    turns: &[Turn],
    full: bool,
) -> Result<(), StoreError> {
    write(media, &files.turns(), |put| {
        stored::encode(key, turns, full, put)
    })
}

/// Remove the turns stored in `files`.
pub fn delete_turns(media: &mut impl ReadWrite, files: Files) -> Result<(), StoreError> {
    remove(media, &files.turns())
}

/// Remove the course in `files`, and then the turns stored beside it. A
/// cut between leaves turns that name no course.
pub fn delete(media: &mut impl ReadWrite, files: Files) -> Result<(), StoreError> {
    remove(media, &files.course())?;
    if let Err(error) = delete_turns(media, files) {
        log::warn!(target: "sdk.course", "turns_not_deleted error={error:?}");
    }
    Ok(())
}

pub(super) fn remove(media: &mut impl ReadWrite, name: &files::Name) -> Result<(), StoreError> {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = open(media, &mut sector)?;
    match files::delete(&mut store, name, &mut sector) {
        Ok(()) | Err(files::Error::NotFound) => Ok(()),
        Err(failed) => Err(error(failed)),
    }
}
