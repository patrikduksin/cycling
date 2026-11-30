//! The phone's downloads of the stored traces, answered by the composition
//! from the card it reads unrecorded: a trace's bytes never pass through
//! VANA, so sending one adds nothing to the trace being recorded (a read
//! of STORE through the recorded card would carry every byte it read).
//! VANA authorizes the request and hands it over
//! (`device_api::server::Server::answer_traces`); [`Downloads::serve`]
//! then writes the whole response and finishes it, in bounded passes.
//!
//! - `GET /api/traces` lists the newest [`LISTED`] files in [`TRACES`],
//!   newest first, at once: `{"traces":[{"name":"000147-927348ac.trace",
//!   "size":N,"open":false},{"name":"000146-0c1d2e3f.trace","open":false},
//!   ...]}`. `open` marks this session's file, which grows. `size` is there
//!   once known this boot; this session's file always has one.
//! - `GET /api/traces/<name>?offset=N&length=M` sends bytes `N..` of one,
//!   at most `M` of them, up to its size when the request came. The bytes
//!   are what `cargo dev store get` assembles: every record that reads back,
//!   in order. `X-Trace-Size` is that size. 404 for no such file, 416 for
//!   an offset past its end, 503 `{"error":"indexing"}` with `Retry-After`
//!   while its size is still unknown after [`SIZING_MS`], and 503
//!   `{"error":"busy"}` with `Retry-After` while the card is not idle.
//!
//! A record's length is in its sector only, so a file's size is learned
//! by reading it: this session's file holds what its drain wrote; any
//! other is read through once a boot, one card read per 486 bytes, in the
//! passes no request needs, newest first and the file the phone asked for
//! before the rest. No pass reads more than about [`READS`] sectors.
//!
//! Reading a file notes how many of its bytes come before every
//! [`STRIDE`]th chunk, and where the last body sent ended, so a later
//! request starts near its offset rather than at the file's start. A file
//! that reads back to fewer bytes than its size said ends there: the body
//! that found it ends short, and the phone's retry gets the size it reads.
use super::spool::{Card, File, TRACES};
use crate::http::{Head, query_value};
use crate::store::{self, Dir, Error, Name, Next, PAYLOAD, Reader, Sector, Store};
use crate::volume::{self, Layout, Volume};
use core::fmt::Write;
use device_api::bulk::{Error as MediaError, OwnedInfo, ReadWrite, SECTOR_SIZE};
use device_api::server::{Method, Request, Server};

/// Files the list names at most.
pub const LISTED: usize = 32;
/// Card reads a pass starts work within, about 5 ms on the C606's card. A
/// pass that lists the files, opens one or enters its next chunk reads the
/// chunk table once more (9 sectors on the C606).
pub const READS: usize = 12;
/// Chunks between the places a read notes.
const STRIDE: u32 = 4;
/// Places noted per file: with [`STRIDE`], about the first 31 MB.
const MARKS: usize = 32;
/// A file request waits this long for its size before it answers 503.
pub const SIZING_MS: u64 = 1_000;
/// The `Retry-After` of a 503, in seconds.
const RETRY_S: u64 = 2;
/// Response bytes held for the transport: a head, or the whole list.
const TEXT: usize = 3_328;
const PATH: &str = "/api/traces";

/// What a session's trace file is to the downloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recording<'a> {
    /// Until this session's file opens or recording ends: a crash's
    /// salvage may still append to the newest trace.
    Settling,
    /// This session's file and the bytes it holds on the card.
    Open(&'a Name, u64),
    /// No file this session.
    Off,
}

impl<'a> Recording<'a> {
    pub fn of(file: &'a File) -> Self {
        match file {
            File::Waiting | File::Staging(..) => Self::Settling,
            File::Open(_, _, drain) => Self::Open(drain.name(), drain.durable()),
            File::Off(_) | File::Ended(_) => Self::Off,
        }
    }

    /// The bytes on the card of `name` when it is this session's file.
    fn open_size(self, name: &Name) -> Option<u64> {
        match self {
            Self::Open(open, size) if open == name => Some(size),
            _ => None,
        }
    }

    fn open(self) -> Option<Name> {
        match self {
            Self::Open(name, _) => Some(*name),
            _ => None,
        }
    }
}

/// The card as one pass reads it, counting the reads.
struct Counted<'a, M: ?Sized> {
    media: &'a mut M,
    reads: usize,
}

impl<M: ?Sized> Counted<'_, M> {
    fn spent(&self) -> bool {
        self.reads >= READS
    }

    /// Records the next read may take: two at least, so one that does not
    /// read back and the next one get tried.
    fn left(&self) -> usize {
        READS.saturating_sub(self.reads).max(2)
    }
}

impl<M: ReadWrite + ?Sized> ReadWrite for Counted<'_, M> {
    fn owned_info(&mut self) -> Result<OwnedInfo, MediaError> {
        self.media.owned_info()
    }
    fn owned_read(
        &mut self,
        sector: u64,
        output: &mut [u8; SECTOR_SIZE],
    ) -> Result<(), MediaError> {
        self.reads += 1;
        self.media.owned_read(sector, output)
    }
    fn owned_write(&mut self, sector: u64, input: &[u8; SECTOR_SIZE]) -> Result<(), MediaError> {
        self.media.owned_write(sector, input)
    }
    fn entropy(&mut self) -> u64 {
        self.media.entropy()
    }
}

/// Response text appended as it is formatted.
struct Text<'a>(&'a mut heapless::Vec<u8, TEXT>);

impl Write for Text<'_> {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        self.0
            .extend_from_slice(text.as_bytes())
            .map_err(|_| core::fmt::Error)
    }
}

/// A record of a file and the bytes before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mark {
    record: u32,
    bytes: u64,
}

/// What reading one file taught.
#[derive(Clone, Debug)]
struct Known {
    id: u32,
    /// Bytes before record `k * STRIDE * chunk`, for each `k` in turn.
    marks: heapless::Vec<u64, MARKS>,
    /// The record after the furthest read.
    reached: Mark,
    /// Where the last body sent ended.
    last: Mark,
    /// Its size, once read to its end: never this session's file.
    size: Option<u64>,
    /// Of this session's file: bytes its drain wrote that do not read back.
    lost: u64,
    /// It did not read: left out of the list until the next boot.
    broken: bool,
}

impl Known {
    fn new(id: u32) -> Self {
        Self {
            id,
            marks: heapless::Vec::new(),
            reached: Mark::default(),
            last: Mark::default(),
            size: None,
            lost: 0,
            broken: false,
        }
    }

    /// The noted place furthest into the file that is not past `offset`;
    /// `stride` records apart.
    fn start(&self, offset: u64, stride: u32) -> Mark {
        let marks = self.marks.iter().enumerate().map(|(k, bytes)| Mark {
            record: k as u32 * stride,
            bytes: *bytes,
        });
        marks
            .chain([self.reached, self.last])
            .filter(|mark| mark.bytes <= offset)
            .max_by_key(|mark| (mark.bytes, mark.record))
            .unwrap_or_default()
    }
}

/// A read through one file, record by record.
#[derive(Clone, Copy, Debug)]
struct Walk {
    id: u32,
    name: Name,
    /// `None` until opened, and after the store changed.
    reader: Option<Reader>,
    at: Mark,
    /// Where it began: places before it are not noted.
    from: u32,
}

/// One step of a walk.
enum Step {
    /// A record of this many bytes, now in the piece buffer.
    Record(usize),
    Hole,
    End,
    /// The pass's reads ran out first.
    Pending,
    /// The medium failed, or the file is gone.
    Failed,
}

#[derive(Clone, Copy, Debug)]
struct Listed {
    name: Name,
    id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Learning the size, since this time.
    Sizing { since: u64 },
    /// Reading up to the offset; then this many body bytes, as the head
    /// said.
    Seeking { left: u64 },
    /// This many body bytes are still to send.
    Sending { left: u64 },
}

#[allow(clippy::large_enum_variant)]
enum Job {
    Idle,
    /// What `text` holds, then the end.
    Reply {
        id: u32,
    },
    File {
        id: u32,
        file: Listed,
        offset: u64,
        length: Option<u64>,
        phase: Phase,
    },
}

impl Job {
    fn id(&self) -> Option<u32> {
        match self {
            Self::Idle => None,
            Self::Reply { id } | Self::File { id, .. } => Some(*id),
        }
    }
}

/// The phone's trace downloads: what reading the files taught, and the
/// response in progress. A few KB, kept where the composition keeps its
/// larger state.
pub struct Downloads {
    store: u64,
    /// The files in `traces/`, newest first, and the store generation they
    /// were listed at.
    files: heapless::Vec<Listed, { store::CAPACITY }>,
    listed: Option<u64>,
    known: heapless::Vec<Known, LISTED>,
    /// This session's file, as the last pass saw it.
    open: Option<Name>,
    /// A listed file may still wait for its size.
    to_size: bool,
    /// The file the phone asked for last before its size was known.
    wanted: Option<u32>,
    walk: Option<Walk>,
    job: Job,
    /// The request answered last: it is never answered twice.
    answered: Option<u32>,
    /// Response bytes still to write, ahead of everything else.
    text: heapless::Vec<u8, TEXT>,
    /// The record read last, and the part of it still to send.
    piece: [u8; PAYLOAD],
    piece_at: usize,
    piece_len: usize,
    /// Where the record in `piece` begins.
    piece_mark: Mark,
}

impl Default for Downloads {
    fn default() -> Self {
        Self::new()
    }
}

impl Downloads {
    pub const fn new() -> Self {
        Self {
            store: 0,
            files: heapless::Vec::new(),
            listed: None,
            known: heapless::Vec::new(),
            open: None,
            to_size: true,
            wanted: None,
            walk: None,
            job: Job::Idle,
            answered: None,
            text: heapless::Vec::new(),
            piece: [0; PAYLOAD],
            piece_at: 0,
            piece_len: 0,
            piece_mark: Mark {
                record: 0,
                bytes: 0,
            },
        }
    }

    /// One pass: answer `handed`, the request VANA handed over, as far as
    /// the transport has room and the card allows, or with none, size the
    /// files the list cannot give a size yet. A request that went away is
    /// dropped. Only an idle card is read; a request that finds it busy is
    /// told when to ask again.
    #[allow(clippy::too_many_arguments)]
    pub fn serve(
        &mut self,
        server: &mut impl Server,
        handed: Option<u32>,
        bulk: &mut impl ReadWrite,
        recording: Recording<'_>,
        card: Card,
        now: u64,
        sector: &mut Sector,
    ) {
        if handed.is_none() || self.job.id() != handed {
            self.job = Job::Idle;
            self.text.clear();
            self.piece_len = 0;
        }
        if recording.open() != self.open {
            // The session's file opened or closed: one to size, maybe.
            self.open = recording.open();
            self.to_size = true;
        }
        let readable = card == Card::Idle && recording != Recording::Settling;
        if let Some(id) = handed {
            if !self.flush(server, id) {
                return;
            }
            if let Job::Reply { id } = self.job {
                return self.finish(server, id);
            }
            if self.answered == Some(id) {
                return;
            }
            if !readable {
                return self.refuse(server, id, r#"{"error":"busy"}"#, Some(RETRY_S));
            }
        } else if !readable || !self.to_size {
            return;
        }
        let mut raw = Counted {
            media: &mut *bulk,
            reads: 0,
        };
        let extent = match volume::read(&mut raw, sector) {
            Ok(Layout::Table(table)) => table.find(&volume::STORE),
            _ => None,
        };
        let reads = raw.reads;
        let Some(extent) = extent else {
            return self.unreadable(server, handed);
        };
        let mut volume = Volume::new(&mut *bulk, extent);
        let mut media = Counted {
            media: &mut volume,
            reads,
        };
        let Ok(store) = store::mount(&mut media, sector) else {
            return self.unreadable(server, handed);
        };
        if store.store_id() != self.store {
            self.store = store.store_id();
            self.known.clear();
            self.walk = None;
            self.listed = None;
        }
        if self.listed != Some(store.generation()) && self.list(&store, &mut media, sector).is_err()
        {
            return self.unreadable(server, handed);
        }
        match handed {
            Some(id) => self.answer(server, id, &store, &mut media, recording, now, sector),
            None => self.index(&store, &mut media, recording, sector),
        }
    }

    /// The store does not mount or list: a request hears so, and passes
    /// between requests stop reading until the next one.
    fn unreadable(&mut self, server: &mut impl Server, handed: Option<u32>) {
        self.to_size = false;
        if let Some(id) = handed {
            self.refuse(server, id, r#"{"error":"storage"}"#, None);
        }
    }

    /// Answer 503 with `json` and, when given, when to ask again, rather
    /// than hold the link; a body already under way ends short instead.
    fn refuse(&mut self, server: &mut impl Server, id: u32, json: &str, retry: Option<u64>) {
        if let Job::File {
            phase: Phase::Seeking { .. } | Phase::Sending { .. },
            ..
        } = self.job
        {
            return self.cut(server, id);
        }
        self.reply(id, 503, json, retry.map(|retry| ("Retry-After", retry)));
        if self.flush(server, id) {
            self.finish(server, id);
        }
    }

    /// The files in `traces/`, newest first; what files gone taught goes.
    fn list(
        &mut self,
        store: &Store,
        media: &mut impl ReadWrite,
        sector: &mut Sector,
    ) -> Result<(), Error> {
        let files = &mut self.files;
        files.clear();
        store.list(media, &Dir::new(TRACES)?, sector, |entry| {
            let _ = files.push(Listed {
                name: entry.name,
                id: entry.id,
            });
        })?;
        files.sort_unstable_by_key(|file| core::cmp::Reverse(file.id));
        let files = &self.files;
        self.known
            .retain(|known| files.iter().any(|f| f.id == known.id));
        self.listed = Some(store.generation());
        self.to_size = true;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn answer(
        &mut self,
        server: &mut impl Server,
        id: u32,
        store: &Store,
        media: &mut Counted<'_, impl ReadWrite>,
        recording: Recording<'_>,
        now: u64,
        sector: &mut Sector,
    ) {
        if matches!(self.job, Job::Idle) {
            let Some(request) = server.request().filter(|request| request.id == id) else {
                return;
            };
            self.start(&request, recording, now);
        }
        // Every turn reads a record, writes or changes the phase; the bound
        // only guards against a turn that does none.
        for _ in 0..4 * READS {
            if !self.flush(server, id) {
                return;
            }
            match self.job {
                Job::Idle => return,
                Job::Reply { id } => return self.finish(server, id),
                Job::File { .. } if media.spent() => return,
                Job::File { .. } => self.file_step(server, store, media, recording, now, sector),
            }
        }
    }

    /// Size the files the list has no size for, the one the phone asked
    /// for first, then newest first, while the pass has reads left.
    fn index(
        &mut self,
        store: &Store,
        media: &mut Counted<'_, impl ReadWrite>,
        recording: Recording<'_>,
        sector: &mut Sector,
    ) {
        while !media.spent() {
            let Some(file) = self.unsized_file(recording) else {
                self.to_size = false;
                return;
            };
            if let Ok(None) = self.size(file, store, media, recording, sector) {
                return;
            }
        }
    }

    fn unsized_file(&self, recording: Recording<'_>) -> Option<Listed> {
        let listed = &self.files[..self.files.len().min(LISTED)];
        let wanted = self
            .wanted
            .and_then(|id| listed.iter().find(|file| file.id == id));
        wanted
            .into_iter()
            .chain(listed)
            .find(|file| {
                recording.open_size(&file.name).is_none()
                    && self
                        .known
                        .iter()
                        .find(|known| known.id == file.id)
                        .is_none_or(|known| known.size.is_none() && !known.broken)
            })
            .copied()
    }

    /// The size of `file` this boot has learned, if any.
    fn known_size(&self, file: &Listed, recording: Recording<'_>) -> Option<u64> {
        let known = self.known.iter().find(|known| known.id == file.id);
        match recording.open_size(&file.name) {
            Some(durable) => Some(durable.saturating_sub(known.map_or(0, |known| known.lost))),
            None => known.and_then(|known| known.size),
        }
    }

    fn finish(&mut self, server: &mut impl Server, id: u32) {
        server.finish(id);
        self.answered = Some(id);
        self.job = Job::Idle;
        self.piece_len = 0;
    }

    /// Write what `text` holds, then the piece a body is sending; whether
    /// both are out.
    fn flush(&mut self, server: &mut impl Server, id: u32) -> bool {
        if !self.text.is_empty() {
            let n = server.write(id, &self.text);
            let rest = self.text.len() - n;
            self.text.copy_within(n.., 0);
            self.text.truncate(rest);
            if rest > 0 {
                return false;
            }
        }
        let Job::File {
            file,
            phase: Phase::Sending { left },
            ..
        } = &mut self.job
        else {
            return true;
        };
        if self.piece_len > 0 {
            let wanted = (self.piece_len as u64).min(*left) as usize;
            let n = server.write(id, &self.piece[self.piece_at..self.piece_at + wanted]);
            self.piece_at += n;
            self.piece_len -= n;
            *left -= n as u64;
            if n < wanted {
                return false;
            }
        }
        if *left == 0 {
            // The next request most likely starts where this body ended.
            let id_of = file.id;
            let last = match (self.piece_len, self.walk) {
                (0, Some(walk)) => Some(walk.at),
                (0, None) => None,
                _ => Some(self.piece_mark),
            };
            if let Some(last) = last {
                self.known(id_of).last = last;
            }
            self.finish(server, id);
        }
        true
    }

    fn reply(&mut self, id: u32, status: u16, json: &str, extra: Option<(&str, u64)>) {
        let mut head = Head::new(status)
            .header("Content-Type", "application/json")
            .header("Cache-Control", "no-store")
            .length(json.len());
        if let Some((name, value)) = extra {
            head = head.header(name, value);
        }
        self.text.clear();
        if let Some(head) = head.finish() {
            let _ = self.text.extend_from_slice(head.bytes());
        }
        let _ = self.text.extend_from_slice(json.as_bytes());
        self.job = Job::Reply { id };
    }

    fn start(&mut self, request: &Request, recording: Recording<'_>, now: u64) {
        let id = request.id;
        if request.method != Method::Get {
            return self.reply(id, 405, r#"{"error":"method"}"#, None);
        }
        let path = request.path.as_str();
        if path == PATH {
            return self.reply_list(id, recording);
        }
        let asked = path
            .strip_prefix(PATH)
            .and_then(|rest| rest.strip_prefix('/'))
            .and_then(|name| {
                let mut full = heapless::String::<{ store::NAME }>::new();
                full.push_str(TRACES).ok()?;
                full.push_str(name).ok()?;
                Name::new(&full).ok()
            });
        let file = asked.and_then(|name| self.files.iter().find(|f| f.name == name));
        let Some(&file) = file else {
            return self.reply(id, 404, r#"{"error":"trace"}"#, None);
        };
        let number = |key| query_value(&request.query, key).map(str::parse::<u64>);
        let (offset, length) = match (number("offset"), number("length")) {
            (Some(Err(_)), _) | (_, Some(Err(_))) => {
                return self.reply(id, 400, r#"{"error":"range"}"#, None);
            }
            (offset, length) => (
                offset.and_then(Result::ok).unwrap_or(0),
                length.and_then(Result::ok),
            ),
        };
        self.job = Job::File {
            id,
            file,
            offset,
            length,
            phase: Phase::Sizing { since: now },
        };
    }

    /// The whole list, from what this boot knows: no card read.
    fn reply_list(&mut self, id: u32, recording: Recording<'_>) {
        self.text.clear();
        let _ = self.text.extend_from_slice(br#"{"traces":["#);
        let mut first = true;
        for k in 0..self.files.len().min(LISTED) {
            let file = self.files[k];
            if self
                .known
                .iter()
                .any(|known| known.id == file.id && known.broken)
            {
                continue;
            }
            let size = self.known_size(&file, recording);
            let open = recording.open_size(&file.name).is_some();
            let short = file.name.as_str().strip_prefix(TRACES).unwrap_or("");
            let mut json = Text(&mut self.text);
            let comma = if first { "" } else { "," };
            let _ = write!(json, r#"{comma}{{"name":"{short}""#);
            if let Some(size) = size {
                let _ = write!(json, r#","size":{size}"#);
            }
            let _ = write!(json, r#","open":{open}}}"#);
            first = false;
        }
        let _ = self.text.extend_from_slice(b"]}");
        let head = Head::new(200)
            .header("Content-Type", "application/json")
            .header("Cache-Control", "no-store")
            .length(self.text.len())
            .finish();
        if let Some(head) = head {
            let n = head.bytes().len();
            if self.text.extend_from_slice(head.bytes()).is_ok() {
                self.text.rotate_right(n);
            }
        }
        self.job = Job::Reply { id };
    }

    /// The size of `file`: known already, or read on within the pass's
    /// reads.
    fn size(
        &mut self,
        file: Listed,
        store: &Store,
        media: &mut Counted<'_, impl ReadWrite>,
        recording: Recording<'_>,
        sector: &mut Sector,
    ) -> Result<Option<u64>, ()> {
        if let Some(size) = self.known_size(&file, recording) {
            return Ok(Some(size));
        }
        let reached = self.known(file.id).reached;
        self.aim(file, reached);
        while !media.spent() {
            match self.step(store, media, sector) {
                Step::Record(_) | Step::Hole => {}
                Step::Pending => return Ok(None),
                Step::End => {
                    let size = self.walk.map_or(0, |walk| walk.at.bytes);
                    self.known(file.id).size = Some(size);
                    return Ok(Some(size));
                }
                Step::Failed => {
                    self.known(file.id).broken = true;
                    return Err(());
                }
            }
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn file_step(
        &mut self,
        server: &mut impl Server,
        store: &Store,
        media: &mut Counted<'_, impl ReadWrite>,
        recording: Recording<'_>,
        now: u64,
        sector: &mut Sector,
    ) {
        let Job::File {
            id,
            file,
            offset,
            length,
            phase,
        } = self.job
        else {
            return;
        };
        match phase {
            Phase::Sizing { since } => {
                match self.size(file, store, media, recording, sector) {
                    Err(()) => self.reply(id, 503, r#"{"error":"storage"}"#, None),
                    Ok(None) if now.saturating_sub(since) >= SIZING_MS => {
                        // Passes between requests size it first.
                        self.wanted = Some(file.id);
                        self.to_size = true;
                        let retry = Some(("Retry-After", RETRY_S));
                        self.reply(id, 503, r#"{"error":"indexing"}"#, retry);
                    }
                    Ok(None) => {}
                    Ok(Some(size)) if offset > size => {
                        let size = Some(("X-Trace-Size", size));
                        self.reply(id, 416, r#"{"error":"range"}"#, size);
                    }
                    Ok(Some(size)) => self.head(id, file, offset, size, length, store),
                }
            }
            Phase::Seeking { left } => {
                let Some(walk) = self.walk else {
                    return self.cut(server, id);
                };
                if walk.at.bytes == offset {
                    return self.set_phase(Phase::Sending { left });
                }
                match self.step(store, media, sector) {
                    Step::Record(n) => {
                        let end = self.walk.map_or(0, |walk| walk.at.bytes);
                        if end > offset {
                            self.piece_at = n - (end - offset) as usize;
                            self.piece_len = n - self.piece_at;
                            self.set_phase(Phase::Sending { left });
                        }
                    }
                    Step::Hole | Step::Pending => {}
                    Step::End => self.ended(server, id, file, recording),
                    Step::Failed => self.cut(server, id),
                }
            }
            Phase::Sending { .. } => match self.step(store, media, sector) {
                Step::Record(n) => {
                    self.piece_at = 0;
                    self.piece_len = n;
                }
                Step::Hole | Step::Pending => {}
                Step::End => self.ended(server, id, file, recording),
                Step::Failed => self.cut(server, id),
            },
        }
    }

    /// The head of a body of `size - offset` bytes, at most `length`, and
    /// the walk to its first byte.
    fn head(
        &mut self,
        id: u32,
        file: Listed,
        offset: u64,
        size: u64,
        length: Option<u64>,
        store: &Store,
    ) {
        let left = (size - offset).min(length.unwrap_or(u64::MAX));
        let head = Head::new(200)
            .header("Content-Type", "application/octet-stream")
            .header("Cache-Control", "no-store")
            .header("X-Trace-Size", size)
            .length(left as usize)
            .finish();
        self.text.clear();
        if let Some(head) = head {
            let _ = self.text.extend_from_slice(head.bytes());
        }
        if left == 0 {
            self.job = Job::Reply { id };
            return;
        }
        let start = self
            .known(file.id)
            .start(offset, STRIDE * store.chunk_sectors());
        // A walk already between that place and the offset goes on.
        let on = self.walk.is_some_and(|walk| {
            walk.id == file.id && walk.at.bytes <= offset && walk.at.bytes >= start.bytes
        });
        if !on {
            self.walk = None;
            self.aim(file, start);
        }
        self.set_phase(Phase::Seeking { left });
    }

    fn set_phase(&mut self, to: Phase) {
        if let Job::File { phase, .. } = &mut self.job {
            *phase = to;
        }
    }

    /// The file ended before its body did: records its size counted no
    /// longer read back. It ends at what reads back from now on, and this
    /// response ends short, which the phone sees as a failed transfer and
    /// asks again.
    fn ended(&mut self, server: &mut impl Server, id: u32, file: Listed, recording: Recording<'_>) {
        let read = self.walk.map_or(0, |walk| walk.at.bytes);
        let known = self.known(file.id);
        match recording.open_size(&file.name) {
            Some(durable) => known.lost = durable.saturating_sub(read),
            None => known.size = Some(read),
        }
        self.cut(server, id);
    }

    /// End the response where it is.
    fn cut(&mut self, server: &mut impl Server, id: u32) {
        self.walk = None;
        self.finish(server, id);
    }

    fn known(&mut self, id: u32) -> &mut Known {
        let index = match self.known.iter().position(|known| known.id == id) {
            Some(index) => index,
            None => {
                if self.known.is_full()
                    && let Some(oldest) = (0..self.known.len()).min_by_key(|&i| self.known[i].id)
                {
                    self.known.swap_remove(oldest);
                }
                let _ = self.known.push(Known::new(id));
                self.known.len() - 1
            }
        };
        &mut self.known[index]
    }

    /// Walk `file` from `at`, unless the walk is already there.
    fn aim(&mut self, file: Listed, at: Mark) {
        if self
            .walk
            .is_some_and(|walk| walk.id == file.id && walk.at == at)
        {
            return;
        }
        self.walk = Some(Walk {
            id: file.id,
            name: file.name,
            reader: None,
            at,
            from: at.record,
        });
    }

    /// Read the walk's next record into `piece`, within the pass's reads,
    /// noting what it teaches.
    fn step(
        &mut self,
        store: &Store,
        media: &mut Counted<'_, impl ReadWrite>,
        sector: &mut Sector,
    ) -> Step {
        let Some(mut walk) = self.walk else {
            return Step::Failed;
        };
        let mut found = None;
        for _ in 0..2 {
            let reader = match walk.reader {
                Some(reader) => Ok(reader),
                None => store.reader_at(media, &walk.name, walk.at.record, sector),
            };
            let Ok(mut reader) = reader else {
                break;
            };
            let mut reads = media.left();
            match reader.next_within(store, media, &mut self.piece, sector, &mut reads) {
                // The store changed since the reader opened: open it again.
                Err(Error::Stale) if walk.reader.is_some() => walk.reader = None,
                Err(_) => break,
                Ok(None) => {
                    walk.reader = Some(reader);
                    self.walk = Some(walk);
                    return Step::Pending;
                }
                Ok(Some(next)) => {
                    walk.reader = Some(reader);
                    found = Some((next, reader.record(store)));
                    break;
                }
            }
        }
        let Some((next, after)) = found else {
            self.walk = None;
            return Step::Failed;
        };
        let before = walk.at;
        let (step, last) = match next {
            Next::Record(n) => {
                self.piece_mark = Mark {
                    record: after - 1,
                    bytes: before.bytes,
                };
                walk.at = Mark {
                    record: after,
                    bytes: before.bytes + n as u64,
                };
                (Step::Record(n), after - 1)
            }
            Next::Hole { to, .. } => {
                walk.at.record = to;
                (Step::Hole, to)
            }
            Next::End => {
                self.walk = Some(walk);
                return Step::End;
            }
        };
        self.walk = Some(walk);
        let stride = STRIDE * store.chunk_sectors();
        let known = self.known(walk.id);
        // Every place up to this record holds the bytes before it: the
        // records between had none.
        loop {
            let place = known.marks.len() as u32 * stride;
            if place < walk.from || place > last || known.marks.push(before.bytes).is_err() {
                break;
            }
        }
        if walk.at.record > known.reached.record {
            known.reached = walk.at;
        }
        step
    }
}

#[cfg(test)]
mod tests;
