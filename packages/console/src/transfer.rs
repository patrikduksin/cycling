//! Binary volume transfer session, independent of USB.
//!
//! `VOLUME TRANSFER` on the ordinary terminal hands the transport to this
//! session until `END` or an idle timeout. Requests and replies are a 36-byte
//! little-endian header followed by `length` payload bytes:
//!
//! | offset | request (`C6VQ`) / reply (`C6VP`) |
//! | --- | --- |
//! | 0 | magic |
//! | 4 | request: op u16, 0 u16 / reply: status u16, op u16 |
//! | 8 | id u32, strictly increasing within a session |
//! | 12 | arg u64 |
//! | 20 | count u32 |
//! | 24 | payload length u32, at most `MAX_PAYLOAD` |
//! | 28 | payload CRC32 |
//! | 32 | CRC32 of bytes 0..32 |
//!
//! Each request gets exactly one reply. Raw writes exist only for the
//! terrain pack's data sectors in order (`pack::Writer`) and file data before
//! its commit (`files::Writer`); every other write is a header or directory
//! commit owned by those mechanisms. RIDES is only read, a record at a time.
//!
//! The session keeps STORE mounted, and the reader of the file being pulled
//! open, across requests: a pull reads one sector per record (about 2 reads
//! per KB). `STORE_DELETE` changes the store under the app, which holds its
//! own metadata. After the session the app mounts STORE again and, when the
//! generation changed, reopens the files it held (`firmware_services::store`).

use device_api::bulk::ReadWrite;
use firmware_services::checksum::crc32;
use firmware_services::le::{get_u16, get_u32, get_u64, put_u16, put_u32, put_u64};
use firmware_services::volume::{self, Layout};
use firmware_services::{files, pack, sector_log, store};

pub const HEADER: usize = 36;
pub const MAX_PAYLOAD: usize = 4096;
pub const VERSION: u32 = 2;
pub const REQUEST: &[u8; 4] = b"C6VQ";
pub const REPLY: &[u8; 4] = b"C6VP";
/// The session ends after this long without a request.
pub const IDLE_MS: u64 = 30_000;

pub mod op {
    pub const HELLO: u16 = 1;
    pub const END: u16 = 2;
    pub const VOLUMES: u16 = 3;
    pub const TERRAIN_STATUS: u16 = 10;
    pub const TERRAIN_BEGIN: u16 = 11;
    pub const TERRAIN_RESUME: u16 = 12;
    pub const TERRAIN_WRITE: u16 = 13;
    pub const TERRAIN_VERIFY: u16 = 14;
    pub const TERRAIN_COMMIT: u16 = 15;
    pub const TERRAIN_CRC: u16 = 16;
    pub const FILES_STATUS: u16 = 20;
    pub const FILES_FORMAT: u16 = 21;
    pub const FILES_LIST: u16 = 22;
    pub const FILES_BEGIN: u16 = 23;
    pub const FILES_WRITE: u16 = 24;
    pub const FILES_COMMIT: u16 = 25;
    pub const FILES_READ: u16 = 26;
    pub const FILES_DELETE: u16 = 27;
    pub const FILES_STAT: u16 = 28;
    pub const STORE_STATUS: u16 = 30;
    pub const STORE_LIST: u16 = 31;
    pub const STORE_READ: u16 = 32;
    pub const STORE_DELETE: u16 = 33;
    pub const RIDES_READ: u16 = 40;
}

/// A `RIDES_READ` record's length when its sector holds no valid record of
/// the epoch asked for.
pub const RIDES_NONE: u16 = u16::MAX;

/// Reply statuses; the host maps them to messages.
pub mod status {
    pub const OK: u16 = 0;
    pub const INVALID: u16 = 1;
    pub const MEDIA: u16 = 2;
    pub const STATE: u16 = 3;
    pub const RANGE: u16 = 4;
    pub const MISMATCH: u16 = 5;
    pub const STALE: u16 = 6;
    pub const FULL: u16 = 7;
    pub const NOT_FOUND: u16 = 8;
    pub const FOREIGN: u16 = 9;
    pub const UNINITIALIZED: u16 = 10;
    pub const TOO_LARGE: u16 = 11;
    pub const CORRUPT: u16 = 12;
    pub const EMPTY: u16 = 13;
    /// `STORE_READ` reached records the medium lost: `arg` is the first,
    /// `count` how many.
    pub const HOLE: u16 = 14;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub op: u16,
    pub id: u32,
    pub arg: u64,
    pub count: u32,
    pub length: u32,
    pub payload_crc: u32,
}

/// Decode a request header; `None` if it is not one.
pub fn request(header: &[u8; HEADER]) -> Option<Request> {
    if header[..4] != REQUEST[..]
        || get_u32(header, 32) != crc32(&header[..32])
        || get_u16(header, 6) != 0
    {
        return None;
    }
    let request = Request {
        op: get_u16(header, 4),
        id: get_u32(header, 8),
        arg: get_u64(header, 12),
        count: get_u32(header, 20),
        length: get_u32(header, 24),
        payload_crc: get_u32(header, 28),
    };
    (request.length as usize <= MAX_PAYLOAD).then_some(request)
}

/// Encode a request header, for hosts and tests.
pub fn encode_request(request: &Request) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..4].copy_from_slice(REQUEST);
    put_u16(&mut header, 4, request.op);
    put_u32(&mut header, 8, request.id);
    put_u64(&mut header, 12, request.arg);
    put_u32(&mut header, 20, request.count);
    put_u32(&mut header, 24, request.length);
    put_u32(&mut header, 28, request.payload_crc);
    let checksum = crc32(&header[..32]);
    put_u32(&mut header, 32, checksum);
    header
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub arg: u64,
    pub count: u32,
    /// Payload bytes at the start of the output buffer.
    pub length: usize,
}

impl Reply {
    fn ok(arg: u64, count: u32, length: usize) -> Self {
        Self {
            status: status::OK,
            arg,
            count,
            length,
        }
    }
    fn error(status: u16) -> Self {
        Self {
            status,
            arg: 0,
            count: 0,
            length: 0,
        }
    }
}

pub fn encode_reply(request: &Request, reply: &Reply, payload: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..4].copy_from_slice(REPLY);
    put_u16(&mut header, 4, reply.status);
    put_u16(&mut header, 6, request.op);
    put_u32(&mut header, 8, request.id);
    put_u64(&mut header, 12, reply.arg);
    put_u32(&mut header, 20, reply.count);
    put_u32(&mut header, 24, payload.len() as u32);
    put_u32(&mut header, 28, crc32(payload));
    let checksum = crc32(&header[..32]);
    put_u32(&mut header, 32, checksum);
    header
}

fn volume_error(error: volume::Error) -> u16 {
    match error {
        volume::Error::Media(_) => status::MEDIA,
        volume::Error::Foreign => status::FOREIGN,
        volume::Error::Missing | volume::Error::Small => status::UNINITIALIZED,
    }
}

fn pack_error(error: pack::Error) -> u16 {
    match error {
        pack::Error::Media(_) => status::MEDIA,
        pack::Error::Foreign => status::FOREIGN,
        pack::Error::Empty => status::EMPTY,
        pack::Error::State => status::STATE,
        pack::Error::Range => status::RANGE,
        pack::Error::Mismatch => status::MISMATCH,
        pack::Error::Stale => status::STALE,
    }
}

fn files_error(error: files::Error) -> u16 {
    match error {
        files::Error::Media(_) => status::MEDIA,
        files::Error::Uninitialized => status::UNINITIALIZED,
        files::Error::Foreign => status::FOREIGN,
        files::Error::Corrupt => status::CORRUPT,
        files::Error::Name => status::INVALID,
        files::Error::TooLarge => status::TOO_LARGE,
        files::Error::Full => status::FULL,
        files::Error::NotFound => status::NOT_FOUND,
        files::Error::Stale => status::STALE,
        files::Error::Range => status::RANGE,
        files::Error::Mismatch => status::MISMATCH,
    }
}

fn store_error(error: store::Error) -> u16 {
    match error {
        store::Error::Media(_) => status::MEDIA,
        store::Error::Uninitialized => status::UNINITIALIZED,
        store::Error::Foreign => status::FOREIGN,
        store::Error::Corrupt => status::CORRUPT,
        store::Error::Name => status::INVALID,
        store::Error::Exists => status::STATE,
        store::Error::NotFound => status::NOT_FOUND,
        store::Error::Full => status::FULL,
        store::Error::Stale => status::STALE,
        store::Error::Range => status::RANGE,
    }
}

/// Fixed-size header encoding shared by `TERRAIN_*` replies: state (0 empty,
/// 1 writing, 2 ready), generation, length, CRC, tag, digest, stamp, the
/// volume's byte capacity and the session writer's cursor.
const TERRAIN_INFO: usize = 1 + 8 + 8 + 4 + 16 + 32 + 8 + 8 + 8;

fn terrain_info(header: Option<pack::Header>, capacity: u64, cursor: u64, out: &mut [u8]) -> usize {
    out[..TERRAIN_INFO].fill(0);
    if let Some(h) = header {
        out[0] = match h.state {
            pack::State::Writing => 1,
            pack::State::Ready => 2,
        };
        put_u64(out, 1, h.generation);
        put_u64(out, 9, h.spec.length);
        put_u32(out, 17, h.spec.crc);
        out[21..37].copy_from_slice(&h.spec.tag);
        out[37..69].copy_from_slice(&h.spec.digest);
        put_u64(out, 69, h.spec.stamp);
    }
    put_u64(out, 77, capacity);
    put_u64(out, 85, cursor);
    TERRAIN_INFO
}

/// Bytes before the entries of a `VOLUMES` reply.
const TABLE_HEAD: usize = 40;
/// A volume in the `VOLUMES` reply: name, start, sectors.
const TABLE_ENTRY: usize = 24;

/// File entry encoding: slot u16, name 40 (zero padded), length, CRC, revision.
const ENTRY: usize = 2 + files::NAME + 12;

fn file_entry(slot: usize, entry: &files::Entry, out: &mut [u8]) -> usize {
    out[..ENTRY].fill(0);
    put_u16(out, 0, slot as u16);
    let name = entry.name.as_str().as_bytes();
    out[2..2 + name.len()].copy_from_slice(name);
    put_u32(out, 2 + files::NAME, entry.length);
    put_u32(out, 6 + files::NAME, entry.crc);
    put_u32(out, 10 + files::NAME, entry.revision);
    ENTRY
}

fn name(payload: &[u8]) -> Option<files::Name> {
    files::Name::new(core::str::from_utf8(payload).ok()?).ok()
}

/// `STORE_STATUS` reply: generation, store id, files, file capacity, chunks,
/// free chunks, record sectors per chunk and payload bytes per record.
const STORE_INFO: usize = 8 + 8 + 4 * 6;

/// `STORE_LIST` entry: name 40 (zero padded), file id, chunks.
const STORE_ENTRY: usize = store::NAME + 8;

/// `STORE_LIST` entries per reply. The request's `arg` is how many entries to
/// skip, the ones earlier replies listed.
pub const STORE_PAGE: usize = MAX_PAYLOAD / STORE_ENTRY;

struct Pull {
    extent: volume::Extent,
    store: store::Store,
    reader: Option<(store::Name, store::Reader)>,
}

/// Where a session's time went, as the transport measured it. The `END`
/// reply carries it as five u32s in this order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spent {
    /// The app's own work before the session, such as syncing its trace.
    pub before_us: u32,
    /// Serving requests: reading and writing the card.
    pub serving_us: u32,
    pub sending_us: u32,
    /// Waiting for the host's next request.
    pub waiting_us: u32,
    pub requests: u32,
}

/// One session's state: the open terrain and file writers, and STORE.
#[derive(Default)]
pub struct Session {
    /// Kept by whoever runs the transport; see [`Spent`].
    pub spent: Spent,
    last_id: u32,
    terrain: Option<pack::Writer>,
    file: Option<files::Writer>,
    store: Option<Pull>,
    ended: bool,
}

impl Session {
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Serve one request whose payload was received and CRC-checked. The
    /// reply payload is written to the start of `out`.
    pub fn handle(
        &mut self,
        request: &Request,
        payload: &[u8],
        media: &mut impl ReadWrite,
        out: &mut [u8; MAX_PAYLOAD],
    ) -> Reply {
        if request.id <= self.last_id || payload.len() != request.length as usize {
            return Reply::error(status::INVALID);
        }
        self.last_id = request.id;
        let mut sector = [0u8; 512];
        match request.op {
            op::HELLO => {
                let sectors = match media.owned_info() {
                    Ok(info) => info.sectors,
                    Err(_) => return Reply::error(status::MEDIA),
                };
                put_u64(out, 0, sectors);
                put_u32(out, 8, MAX_PAYLOAD as u32);
                put_u32(out, 12, VERSION);
                Reply::ok(0, 0, 16)
            }
            op::END => {
                self.ended = true;
                let spent = self.spent;
                let words = [
                    spent.before_us,
                    spent.serving_us,
                    spent.sending_us,
                    spent.waiting_us,
                    spent.requests,
                ];
                for (index, word) in words.into_iter().enumerate() {
                    put_u32(out, 4 * index, word);
                }
                Reply::ok(0, 0, 4 * words.len())
            }
            op::VOLUMES => {
                let region = match media.owned_info() {
                    Ok(info) => info.sectors,
                    Err(_) => return Reply::error(status::MEDIA),
                };
                out[..TABLE_HEAD].fill(0);
                put_u64(out, 8, region);
                let mut length = TABLE_HEAD;
                match volume::read(media, &mut sector) {
                    Ok(Layout::Blank) => out[0] = 0,
                    Ok(Layout::Lost) => out[0] = 3,
                    Ok(Layout::Table(table)) => {
                        out[0] = 1;
                        put_u64(out, 16, table.generation);
                        put_u64(out, 24, table.planned);
                        put_u64(out, 32, table.unallocated(region));
                        for v in table.volumes() {
                            let e = &mut out[length..length + TABLE_ENTRY];
                            e[..8].copy_from_slice(&v.name);
                            put_u64(e, 8, v.start);
                            put_u64(e, 16, v.sectors);
                            length += TABLE_ENTRY;
                        }
                    }
                    Err(volume::Error::Foreign) => out[0] = 2,
                    Err(e) => return Reply::error(volume_error(e)),
                }
                Reply::ok(0, ((length - TABLE_HEAD) / TABLE_ENTRY) as u32, length)
            }
            op::TERRAIN_STATUS..=op::TERRAIN_CRC => self.terrain(request, payload, media, out),
            op::FILES_STATUS..=op::FILES_STAT => self.files(request, payload, media, out),
            op::RIDES_READ => rides(request, payload, media, out),
            op::STORE_STATUS..=op::STORE_DELETE => {
                let reply = self.store(request, payload, media, out);
                if matches!(
                    reply.status,
                    status::MEDIA | status::STALE | status::CORRUPT
                ) {
                    self.store = None;
                }
                reply
            }
            _ => Reply::error(status::INVALID),
        }
    }

    fn terrain(
        &mut self,
        request: &Request,
        payload: &[u8],
        media: &mut impl ReadWrite,
        out: &mut [u8; MAX_PAYLOAD],
    ) -> Reply {
        let mut sector = [0u8; 512];
        let mut vol = match volume::open(media, &volume::TERRAIN, &mut sector) {
            Ok(v) => v,
            Err(e) => return Reply::error(volume_error(e)),
        };
        let capacity = pack::capacity(vol.extent().sectors);
        let cursor = self.terrain.map_or(0, |w| w.cursor());
        let info = |header, cursor, out: &mut [u8; MAX_PAYLOAD]| {
            let n = terrain_info(header, capacity, cursor, out);
            Reply::ok(cursor, 0, n)
        };
        match request.op {
            op::TERRAIN_STATUS => match pack::status(&mut vol, &mut sector) {
                Ok(header) => info(header, cursor, out),
                Err(e) => Reply::error(pack_error(e)),
            },
            op::TERRAIN_BEGIN => {
                if payload.len() != 68 {
                    return Reply::error(status::INVALID);
                }
                let mut tag = [0; 16];
                tag.copy_from_slice(&payload[12..28]);
                let mut digest = [0; 32];
                digest.copy_from_slice(&payload[28..60]);
                let spec = pack::Spec {
                    length: get_u64(payload, 0),
                    crc: get_u32(payload, 8),
                    tag,
                    digest,
                    stamp: get_u64(payload, 60),
                };
                self.terrain = None;
                match pack::begin(&mut vol, spec, &mut sector) {
                    Ok(writer) => {
                        self.terrain = Some(writer);
                        info(Some(writer.header()), 0, out)
                    }
                    Err(e) => Reply::error(pack_error(e)),
                }
            }
            op::TERRAIN_RESUME => match pack::Writer::resume(&mut vol, &mut sector) {
                Ok(writer) => {
                    self.terrain = Some(writer);
                    info(Some(writer.header()), 0, out)
                }
                Err(e) => Reply::error(pack_error(e)),
            },
            op::TERRAIN_WRITE => {
                let Some(writer) = self.terrain.as_mut() else {
                    return Reply::error(status::STATE);
                };
                if request.arg != writer.cursor() {
                    return Reply::error(status::RANGE);
                }
                match writer.write(&mut vol, request.arg, payload) {
                    Ok(()) => Reply::ok(writer.cursor(), 0, 0),
                    // The cursor stays at the run's first sector: the failed
                    // write may have changed any sector of it.
                    Err(e) => Reply {
                        arg: writer.cursor(),
                        ..Reply::error(pack_error(e))
                    },
                }
            }
            op::TERRAIN_VERIFY => {
                let Some(writer) = self.terrain.as_mut() else {
                    return Reply::error(status::STATE);
                };
                if payload.len() != 4 || request.arg != writer.cursor() {
                    return Reply::error(status::RANGE);
                }
                let expected = get_u32(payload, 0);
                // `out` lends its sectors as scratch until the reply is written.
                let scratch = out.as_chunks_mut().0;
                match writer.verify(&mut vol, u64::from(request.count), expected, scratch) {
                    Ok(verified) => {
                        put_u32(out, 0, verified.crc);
                        out[4] = u8::from(verified.advanced);
                        Reply::ok(writer.cursor(), u32::from(verified.advanced), 5)
                    }
                    Err(e) => Reply::error(pack_error(e)),
                }
            }
            op::TERRAIN_COMMIT => {
                let Some(writer) = self.terrain else {
                    return Reply::error(status::STATE);
                };
                match writer.commit(&mut vol, &mut sector) {
                    Ok(header) => {
                        self.terrain = None;
                        info(Some(header), 0, out)
                    }
                    Err(e) => Reply::error(pack_error(e)),
                }
            }
            op::TERRAIN_CRC => {
                let scratch = out.as_chunks_mut().0;
                match pack::crc(&mut vol, request.arg, u64::from(request.count), scratch) {
                    Ok(crc) => {
                        put_u32(out, 0, crc);
                        Reply::ok(request.arg, request.count, 4)
                    }
                    Err(e) => Reply::error(pack_error(e)),
                }
            }
            _ => Reply::error(status::INVALID),
        }
    }

    fn files(
        &mut self,
        request: &Request,
        payload: &[u8],
        media: &mut impl ReadWrite,
        out: &mut [u8; MAX_PAYLOAD],
    ) -> Reply {
        let mut sector = [0u8; 512];
        let mut vol = match volume::open(media, &volume::FILES, &mut sector) {
            Ok(v) => v,
            Err(e) => return Reply::error(volume_error(e)),
        };
        if request.op == op::FILES_FORMAT {
            self.file = None;
            return match files::format(&mut vol, request.arg, &mut sector) {
                Ok(dir) => Reply::ok(dir.generation(), 0, 0),
                Err(e) => Reply::error(files_error(e)),
            };
        }
        if request.op == op::FILES_WRITE {
            let Some(writer) = self.file.as_mut() else {
                return Reply::error(status::STATE);
            };
            if request.arg != u64::from(writer.written()) {
                return Reply::error(status::RANGE);
            }
            return match writer.write(&mut vol, payload) {
                Ok(()) => Reply::ok(u64::from(writer.written()), 0, 0),
                Err(e) => {
                    self.file = None;
                    Reply::error(files_error(e))
                }
            };
        }
        if request.op == op::FILES_COMMIT {
            let Some(writer) = self.file.take() else {
                return Reply::error(status::STATE);
            };
            // `out` lends its sectors as scratch until the reply is written.
            return match writer.commit(&mut vol, request.count, out.as_chunks_mut().0) {
                Ok(entry) => {
                    let n = file_entry(0, &entry, out);
                    Reply::ok(0, 0, n)
                }
                Err(e) => Reply::error(files_error(e)),
            };
        }
        let dir = match files::mount(&mut vol, &mut sector) {
            Ok(dir) => dir,
            Err(e) => return Reply::error(files_error(e)),
        };
        match request.op {
            op::FILES_STATUS => {
                put_u64(out, 0, dir.generation());
                put_u64(out, 8, dir.store_id());
                put_u32(out, 16, dir.len() as u32);
                put_u32(out, 20, files::CAPACITY as u32);
                put_u32(out, 24, files::MAX_FILE);
                put_u64(out, 28, dir.data_sectors());
                Reply::ok(0, dir.len() as u32, 36)
            }
            op::FILES_LIST => {
                // Slots [arg, arg + count), as many entries as fit.
                let start = request.arg.min(files::CAPACITY as u64) as usize;
                let end = start
                    .saturating_add(request.count as usize)
                    .min(files::CAPACITY);
                let mut length = 0;
                let mut slot = start;
                while slot < end && length + ENTRY <= MAX_PAYLOAD {
                    match dir.entry(&mut vol, slot, &mut sector) {
                        Ok(Some(e)) => length += file_entry(slot, &e, &mut out[length..]),
                        Ok(None) => {}
                        Err(e) => return Reply::error(files_error(e)),
                    }
                    slot += 1;
                }
                // `arg` is where to continue.
                Reply::ok(slot as u64, (length / ENTRY) as u32, length)
            }
            op::FILES_BEGIN => {
                let Some(name) = name(payload) else {
                    return Reply::error(status::INVALID);
                };
                self.file = None;
                match dir.begin(&mut vol, &name, request.count, &mut sector) {
                    Ok(writer) => {
                        self.file = Some(writer);
                        Reply::ok(0, request.count, 0)
                    }
                    Err(e) => Reply::error(files_error(e)),
                }
            }
            op::FILES_READ | op::FILES_STAT | op::FILES_DELETE => {
                let Some(name) = name(payload) else {
                    return Reply::error(status::INVALID);
                };
                if request.op == op::FILES_DELETE {
                    return match dir.delete(&mut vol, &name, &mut sector) {
                        Ok(_) => Reply::ok(0, 0, 0),
                        Err(e) => Reply::error(files_error(e)),
                    };
                }
                let entry = match dir.find(&mut vol, &name, &mut sector) {
                    Ok(Some(e)) => e,
                    Ok(None) => return Reply::error(status::NOT_FOUND),
                    Err(e) => return Reply::error(files_error(e)),
                };
                if request.op == op::FILES_STAT {
                    let n = file_entry(0, &entry, out);
                    return Reply::ok(0, 0, n);
                }
                let Ok(offset) = u32::try_from(request.arg) else {
                    return Reply::error(status::RANGE);
                };
                let wanted = (request.count as usize).min(MAX_PAYLOAD);
                match dir.read(&mut vol, &entry, offset, &mut out[..wanted], &mut sector) {
                    Ok(n) => Reply::ok(request.arg, entry.crc, n),
                    Err(e) => Reply::error(files_error(e)),
                }
            }
            _ => Reply::error(status::INVALID),
        }
    }

    fn store(
        &mut self,
        request: &Request,
        payload: &[u8],
        media: &mut impl ReadWrite,
        out: &mut [u8; MAX_PAYLOAD],
    ) -> Reply {
        let mut sector = [0u8; 512];
        if self.store.is_none() {
            let mut vol = match volume::open(media, &volume::STORE, &mut sector) {
                Ok(v) => v,
                Err(e) => return Reply::error(volume_error(e)),
            };
            let mounted = match store::mount(&mut vol, &mut sector) {
                Ok(mounted) => mounted,
                Err(e) => return Reply::error(store_error(e)),
            };
            self.store = Some(Pull {
                extent: vol.extent(),
                store: mounted,
                reader: None,
            });
        }
        let Some(pull) = self.store.as_mut() else {
            return Reply::error(status::STATE);
        };
        let mut vol = volume::Volume::new(media, pull.extent);
        let text = core::str::from_utf8(payload).unwrap_or("\0");
        match request.op {
            op::STORE_STATUS => {
                let (mut files, mut used) = (0, 0);
                let listed = pull
                    .store
                    .list(&mut vol, &store::Dir::ROOT, &mut sector, |e| {
                        files += 1;
                        used += e.chunks;
                    });
                if let Err(e) = listed {
                    return Reply::error(store_error(e));
                }
                let mounted = &pull.store;
                put_u64(out, 0, mounted.generation());
                put_u64(out, 8, mounted.store_id());
                put_u32(out, 16, files);
                put_u32(out, 20, store::CAPACITY as u32);
                put_u32(out, 24, mounted.chunks());
                put_u32(out, 28, mounted.chunks() - used);
                put_u32(out, 32, mounted.chunk_sectors());
                put_u32(out, 36, store::PAYLOAD as u32);
                Reply::ok(mounted.generation(), files, STORE_INFO)
            }
            op::STORE_LIST => {
                let Ok(dir) = store::Dir::new(text) else {
                    return Reply::error(status::INVALID);
                };
                let (mut skip, mut length) = (request.arg, 0);
                let listed = pull.store.list(&mut vol, &dir, &mut sector, |e| {
                    if skip > 0 {
                        skip -= 1;
                        return;
                    }
                    if length == STORE_PAGE * STORE_ENTRY {
                        return;
                    }
                    let entry = &mut out[length..length + STORE_ENTRY];
                    entry.fill(0);
                    entry[..e.name.as_str().len()].copy_from_slice(e.name.as_str().as_bytes());
                    put_u32(entry, store::NAME, e.id);
                    put_u32(entry, store::NAME + 4, e.chunks);
                    length += STORE_ENTRY;
                });
                match listed {
                    Ok(()) => Reply::ok(
                        pull.store.generation(),
                        (length / STORE_ENTRY) as u32,
                        length,
                    ),
                    Err(e) => Reply::error(store_error(e)),
                }
            }
            op::STORE_READ => {
                // Records from `arg`, at most `count`, as many as fit, up to
                // a hole; the reply's `arg` is the next record and `count` 0
                // the end. A request that starts at a hole gets `HOLE`.
                let Ok(name) = store::Name::new(text) else {
                    return Reply::error(status::INVALID);
                };
                let Ok(first) = u32::try_from(request.arg) else {
                    return Reply::error(status::RANGE);
                };
                let open = match pull.reader.take() {
                    Some((n, reader)) if n == name && reader.record(&pull.store) == first => {
                        Ok(reader)
                    }
                    _ => pull
                        .store
                        .reader(&mut vol, &name, &mut sector)
                        .and_then(|mut reader| {
                            reader.seek(&pull.store, &mut vol, first, &mut sector)?;
                            Ok(reader)
                        }),
                };
                let mut reader = match open {
                    Ok(reader) => reader,
                    Err(e) => return Reply::error(store_error(e)),
                };
                // The records of one chunk come in one medium read; `next`
                // goes on past a chunk's end and tells a hole from the end.
                let fit = (MAX_PAYLOAD / store::PAYLOAD) as u32;
                let run = reader.next_run(&pull.store, &mut vol, out, request.count.min(fit));
                let (mut length, mut records) = match run {
                    Ok(run) => run,
                    Err(e) => return Reply::error(store_error(e)),
                };
                let mut hole = None;
                while records < request.count && length + store::PAYLOAD <= MAX_PAYLOAD {
                    let Ok(record) = (&mut out[length..length + store::PAYLOAD]).try_into() else {
                        break;
                    };
                    match reader.next(&pull.store, &mut vol, record, &mut sector) {
                        Ok(store::Next::Record(n)) => (length, records) = (length + n, records + 1),
                        Ok(store::Next::End) => break,
                        Ok(store::Next::Hole { from, to }) if records == 0 => {
                            pull.reader = Some((name, reader));
                            return Reply {
                                status: status::HOLE,
                                arg: u64::from(from),
                                count: to - from,
                                length: 0,
                            };
                        }
                        Ok(store::Next::Hole { from, .. }) => {
                            hole = Some(from);
                            break;
                        }
                        Err(e) => return Reply::error(store_error(e)),
                    }
                }
                let next = hole.unwrap_or_else(|| reader.record(&pull.store));
                pull.reader = Some((name, reader));
                Reply::ok(u64::from(next), records, length)
            }
            op::STORE_DELETE => {
                let Ok(name) = store::Name::new(text) else {
                    return Reply::error(status::INVALID);
                };
                pull.reader = None;
                match pull.store.delete(&mut vol, &name, &mut sector) {
                    Ok(()) => Reply::ok(pull.store.generation(), 0, 0),
                    Err(e) => Reply::error(store_error(e)),
                }
            }
            _ => Reply::error(status::INVALID),
        }
    }
}

/// `RIDES_READ`: the RIDES log's records from `arg`, at most `count`, as
/// many as fit, of the epoch whose store id is the payload. Each is its
/// length (u16, [`RIDES_NONE`] when the sector holds no valid record of that
/// epoch) and its payload; the reply's `arg` is the next record.
fn rides(
    request: &Request,
    payload: &[u8],
    media: &mut impl ReadWrite,
    out: &mut [u8; MAX_PAYLOAD],
) -> Reply {
    let Ok(store) = <[u8; 8]>::try_from(payload).map(u64::from_le_bytes) else {
        return Reply::error(status::INVALID);
    };
    let mut sector = [0u8; 512];
    let mut vol = match volume::open(media, &volume::RIDES, &mut sector) {
        Ok(v) => v,
        Err(e) => return Reply::error(volume_error(e)),
    };
    let (mut length, mut records, mut index) = (0, 0, request.arg);
    while records < request.count && length + 2 <= MAX_PAYLOAD {
        let record = match sector_log::read_record(&mut vol, store, index, &mut sector) {
            Ok(record) => record,
            Err(_) if records > 0 => break,
            Err(sector_log::Error::Media(device_api::bulk::Error::Range)) => {
                return Reply::error(status::RANGE);
            }
            Err(_) => return Reply::error(status::MEDIA),
        };
        let Some(data) = record else {
            put_u16(out, length, RIDES_NONE);
            (length, records, index) = (length + 2, records + 1, index + 1);
            continue;
        };
        if length + 2 + data.len() > MAX_PAYLOAD {
            break;
        }
        put_u16(out, length, data.len() as u16);
        out[length + 2..length + 2 + data.len()].copy_from_slice(data);
        (length, records, index) = (length + 2 + data.len(), records + 1, index + 1);
    }
    Reply::ok(index, records, length)
}

#[cfg(test)]
mod tests;
