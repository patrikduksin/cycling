//! The phone's segments: `/api/segments`, the starred Strava segments kept
//! for live timing (`kept::segments`), up to 100. An upload streams through
//! `ride::course::gpx` into the segments' upload room, keeping each
//! point's elevation, and joins the store once the whole body has read as
//! a path (`ride::segment::path`).
//!
//! - `GET /api/segments`: 200 `{"store","max":100,"segments":[..]}`, each
//!   `{"id","name","distance_m","pr_ms","crc"}`, oldest first: the id as a
//!   decimal string, `pr_ms` null when unknown, `crc` the lowercase hex
//!   CRC32 of the GPX body as received. `store` is `kept`, or why none is
//!   listed (`reading`, `unavailable`, `damaged`, `foreign`).
//! - `PUT /api/segments/<strava id>?name=<n>[&pr_ms=<ms>]` with a GPX body
//!   adds the segment, in place of the one of that id: 201 and its entry.
//!   The query's name wins over the file's, else `SEGMENT <id>`. 409
//!   `{"error":"segments_full","max":100}` for a new id when 100 are kept;
//!   422 for a file with no track or route of two points; 400 for a bad id
//!   or query or an empty body; 507 for a full FILES store; 503 without a
//!   card or memory, or for a card that failed, and 503 `{"error":"ride"}`
//!   while a ride records.
//! - `DELETE /api/segments/<id>`: 204, or 404 `{"error":"segment"}`.
use super::courses::{QUERY_NAME, query_name};
use super::{HEAD_GAP, Job, TEXT, UPLOAD_PIECE, UPLOAD_READS, frame};
use crate::app::Runtime;
use core::fmt::Write;
use device_api::bulk::ReadWrite;
use device_api::server::{Request, Server};
use firmware_services::checksum::Crc32;
use firmware_services::http::query_value;
use vana_domain::kept::segments::{self as store, Entry, Refusal};
use vana_domain::ride::course::gpx;
use vana_domain::ride::segment::{NO_PR, SEGMENTS, Summary};

const FULL: &str = r#"{"error":"segments_full","max":100}"#;
const _: () = assert!(SEGMENTS == 100, "FULL names the most");
/// The longest entry: a 20-digit id and a 24-byte name.
const ITEM: usize = 144;

/// The segment an upload adds.
#[derive(Clone, Copy)]
pub(super) struct Adding {
    id: u64,
    pr_ms: u32,
    name: [u8; QUERY_NAME],
    name_len: u8,
}

impl Adding {
    /// The segment `id` of `PUT /api/segments/<id>?name=&pr_ms=`; none
    /// when the id or the query is not one.
    fn of(id: &str, query: &str) -> Option<Self> {
        let id = id.parse::<u64>().ok().filter(|&id| id != 0)?;
        let pr_ms = match query_value(query, "pr_ms") {
            Some(ms) => ms.parse::<u32>().ok().filter(|&ms| ms != NO_PR)?,
            None => NO_PR,
        };
        let (name, name_len) = query_name(query);
        Some(Self {
            id,
            pr_ms,
            name,
            name_len,
        })
    }
}

/// A segment's id from the path after `/api/segments/`.
fn segment_id(path: &str) -> Option<u64> {
    path.strip_prefix("/api/segments/")?
        .parse::<u64>()
        .ok()
        .filter(|&id| id != 0)
}

/// A kept segment as JSON, onto `out`.
fn entry_json(out: &mut impl Write, entry: &Entry) {
    let summary = &entry.summary;
    // A segment name holds no character JSON escapes.
    let _ = write!(
        out,
        r#"{{"id":"{}","name":"{}","distance_m":{},"pr_ms":"#,
        summary.id,
        summary.name(),
        summary.distance_m
    );
    let _ = match summary.pr_ms() {
        Some(ms) => write!(out, "{ms}"),
        None => out.write_str("null"),
    };
    let _ = write!(out, r#","crc":"{:08x}"}}"#, summary.crc);
}

struct Text<'a>(&'a mut heapless::Vec<u8, TEXT>);

impl Write for Text<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0
            .extend_from_slice(s.as_bytes())
            .map_err(|_| core::fmt::Error)
    }
}

impl Runtime {
    /// `GET /api/segments`: the store read now if it is not as the card
    /// holds it, then its entries a few at a time.
    pub(super) fn segments_reply(&mut self, id: u32, bulk: &mut impl ReadWrite, now: u64) {
        let store = match self.segments.as_deref_mut() {
            Some(work) => {
                let _ = work.kept.ready(bulk, &mut work.room.index, now);
                work.kept.store.name()
            }
            None => "unavailable",
        };
        let mut open = heapless::String::<64>::new();
        let _ = write!(open, r#"{{"store":"{store}","max":{SEGMENTS},"segments":["#);
        self.open_json(&open);
        self.phone.w().job = Job::Segments {
            id,
            next: 0,
            first: true,
        };
    }

    pub(super) fn progress_segments(&mut self, server: &mut impl Server) {
        let Job::Segments {
            id,
            mut next,
            mut first,
        } = self.phone.w().job
        else {
            return;
        };
        if !self.send_text(server, id) {
            return;
        }
        let entries = self
            .segments
            .as_deref()
            .map_or(&[][..], |work| work.room.index.entries());
        while let Some(entry) = entries.get(usize::from(next)) {
            let mut item = heapless::String::<ITEM>::new();
            if !first {
                let _ = item.push(',');
            }
            entry_json(&mut item, entry);
            if server.room() < item.len() {
                self.phone.w().job = Job::Segments { id, next, first };
                return;
            }
            server.write(id, item.as_bytes());
            first = false;
            next += 1;
        }
        if server.room() < 2 {
            self.phone.w().job = Job::Segments { id, next, first };
            return;
        }
        server.write(id, b"]}");
        server.finish(id);
        self.phone.w().job = Job::Idle;
    }

    pub(super) fn start_segment(&mut self, request: &Request) {
        let id = request.id;
        let Some(adding) = request
            .path
            .strip_prefix("/api/segments/")
            .and_then(|segment| Adding::of(segment, &request.query))
        else {
            return self.reply(id, 400, Some(r#"{"error":"query"}"#));
        };
        if request.body == 0 {
            return self.reply(id, 400, Some(r#"{"error":"empty"}"#));
        }
        let Some(work) = self.segments.as_deref_mut() else {
            return self.reply(id, 503, Some(r#"{"error":"memory"}"#));
        };
        let mut gpx = gpx::Gpx::new();
        let (course, mut profile) = work.room.upload.parts();
        gpx.start(course, &mut profile);
        log::info!(target: "phone", "VANA_PHONE segment_upload id={} bytes={}", adding.id, request.body);
        self.phone.w().job = Job::Segment {
            id,
            received: 0,
            gpx,
            crc: Crc32::new(),
            adding,
        };
    }

    #[inline(never)]
    pub(super) fn progress_segment(
        &mut self,
        server: &mut impl Server,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        let Job::Segment {
            id,
            mut received,
            mut gpx,
            mut crc,
            adding,
        } = core::mem::replace(&mut self.phone.w().job, Job::Idle)
        else {
            return;
        };
        let Some(work) = self.segments.as_deref_mut() else {
            return self.reply(id, 503, Some(r#"{"error":"memory"}"#));
        };
        let Some(body) = server.request().filter(|r| r.id == id).map(|r| r.body) else {
            return;
        };
        let before = received;
        // A refused file is still read to its end, so the phone gets the
        // answer rather than a connection cut while it sends.
        {
            let mut piece = [0u8; UPLOAD_PIECE];
            for _ in 0..UPLOAD_READS {
                let wanted = (body - received).min(UPLOAD_PIECE as u32) as usize;
                let n = server.read(id, &mut piece[..wanted]);
                if n == 0 {
                    break;
                }
                received += n as u32;
                crc = crc.update(&piece[..n]);
                let (course, mut profile) = work.room.upload.parts();
                gpx.feed(&piece[..n], course, &mut profile);
            }
        }
        // A long upload is activity, not an idle session.
        if received > before
            && let Some(session) = self.phone.session.as_mut()
        {
            session.last_request_ms = now;
        }
        if received < body {
            self.phone.w().job = Job::Segment {
                id,
                received,
                gpx,
                crc,
                adding,
            };
            return;
        }
        if self.recorder_busy() {
            return self.refuse_for_ride(id);
        }
        let Some(work) = self.segments.as_deref_mut() else {
            return self.reply(id, 503, Some(r#"{"error":"memory"}"#));
        };
        let (course, mut profile) = work.room.upload.parts();
        let finished = gpx.finish(course, &mut profile);
        let built = finished.ok().and_then(|()| work.room.upload.build());
        let Some(built) = built else {
            log::warn!(target: "phone", "VANA_PHONE segment_refused reason={finished:?}");
            return self.reply(
                id,
                422,
                Some(r#"{"error":"no_route","detail":"the file has no track or route of two points or more"}"#),
            );
        };
        let mut summary = Summary::BLANK;
        summary.id = adding.id;
        summary.distance_m = built.distance_m;
        summary.pr_ms = adding.pr_ms;
        summary.crc = crc.finish();
        summary.start = built.start;
        summary.end = built.end;
        summary.bearing = built.bearing;
        summary.set_name(&adding.name[..usize::from(adding.name_len)]);
        if summary.name().is_empty() {
            let named = work.room.upload.course.name();
            summary.set_name(named.as_bytes());
        }
        if summary.name().is_empty() {
            let mut name = heapless::String::<32>::new();
            let _ = write!(name, "SEGMENT {}", adding.id);
            summary.set_name(name.as_bytes());
        }
        let result = match work.kept.ready(bulk, &mut work.room.index, now) {
            Ok(()) => {
                let points = work.room.upload.points(&built);
                store::put(bulk, &mut work.room.index, summary, points)
            }
            Err(error) => Err(Refusal::Store(error)),
        };
        let entry = match result {
            Ok(entry) => entry,
            Err(refusal) => {
                log::warn!(target: "phone", "VANA_PHONE segment_not_saved refusal={refusal:?}");
                return self.refuse_segment(id, refusal);
            }
        };
        work.kept.took(Ok(()), now);
        work.changed();
        log::info!(
            target: "phone",
            "VANA_PHONE segment_saved id={} pack={} points={} distance_m={}",
            entry.summary.id,
            entry.pack,
            built.len,
            entry.summary.distance_m
        );
        let text = &mut self.phone.w().text;
        text.clear();
        let _ = text.resize(HEAD_GAP, 0);
        entry_json(&mut Text(text), &entry);
        frame(text, 201);
        self.phone.w().job = Job::Text { id, at: 0 };
    }

    /// `DELETE /api/segments/<id>`.
    pub(super) fn remove_segment(
        &mut self,
        request: &Request,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        let id = request.id;
        let Some(segment) = segment_id(&request.path) else {
            return self.reply(id, 404, Some(r#"{"error":"segment"}"#));
        };
        let Some(work) = self.segments.as_deref_mut() else {
            return self.reply(id, 503, Some(r#"{"error":"memory"}"#));
        };
        let result = match work.kept.ready(bulk, &mut work.room.index, now) {
            Ok(()) => store::remove(bulk, &mut work.room.index, segment),
            Err(error) => Err(Refusal::Store(error)),
        };
        match result {
            Ok(entry) => {
                work.kept.took(Ok(()), now);
                work.changed();
                log::info!(target: "phone", "VANA_PHONE segment_removed id={}", entry.summary.id);
                self.reply(id, 204, None);
            }
            Err(refusal) => {
                log::warn!(target: "phone", "VANA_PHONE segment_not_removed refusal={refusal:?}");
                self.refuse_segment(id, refusal);
            }
        }
    }

    fn refuse_segment(&mut self, id: u32, refusal: Refusal) {
        const UNAVAILABLE: (u16, &str) = (
            503,
            r#"{"error":"unavailable","detail":"no formatted memory card to keep a segment on"}"#,
        );
        // By StoreError, then Full and Unknown. A match is a switch table,
        // which the C606 keeps in internal RAM.
        static REPLIES: [(u16, &str); 7] = [
            UNAVAILABLE,
            (503, r#"{"error":"storage"}"#),
            (503, r#"{"error":"storage"}"#),
            (
                503,
                r#"{"error":"foreign","detail":"the memory card's segments are of another firmware version"}"#,
            ),
            (507, r#"{"error":"full"}"#),
            (409, FULL),
            (404, r#"{"error":"segment"}"#),
        ];
        let row = match refusal {
            Refusal::Store(error) => error as usize,
            Refusal::Full => 5,
            Refusal::Unknown => 6,
        };
        let (status, json) = REPLIES[row];
        self.reply(id, status, Some(json));
    }
}
