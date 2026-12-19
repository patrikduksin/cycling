//! The phone's courses: `/api/courses`, the library of kept courses, and
//! `/api/course`, the device page's one course, the active one. An upload
//! streams through `ride::course::gpx` into the course beside the
//! breadcrumb and then joins the library (`kept::library`).
use super::{HEAD_GAP, Job, TEXT, UPLOAD_PIECE, UPLOAD_READS, frame};
use crate::app::Runtime;
use crate::app::course::{course_changed, keep_upload, remove_kept, upload};
use core::fmt::Write;
use device_api::bulk::ReadWrite;
use device_api::server::{Request, Server};
use firmware_services::http::query_value;
use vana_domain::kept;
use vana_domain::kept::library::{self, Entry, Library, New, Replace, Source, Store};
use vana_domain::ride::course::gpx;

/// Bytes of an upload's `?name=` kept, decoded; the course keeps fewer.
const QUERY_NAME: usize = 48;

/// How an uploaded course joins the library, and how the upload answers.
#[derive(Clone, Copy)]
pub(super) struct Adding {
    source: Source,
    replace: Replace,
    activate: bool,
    /// Answer as `/api/course` does, with the loaded course.
    loaded: bool,
    /// The decoded `?name=`, for a file that names no course.
    name: [u8; QUERY_NAME],
    name_len: u8,
}

impl Adding {
    /// `PUT /api/course`: the course is loaded, in place of the active
    /// course when the library is full.
    pub(super) const fn loaded() -> Self {
        Self {
            source: Source::Gpx,
            replace: Replace::WhenFull,
            activate: true,
            loaded: true,
            name: [0; QUERY_NAME],
            name_len: 0,
        }
    }

    /// `PUT /api/courses?name=&source=&replace=`; none when the query is
    /// not one.
    pub(super) fn of(query: &str) -> Option<Self> {
        let source = match query_value(query, "source") {
            Some(source) => Source::parse(source)?,
            None => Source::Gpx,
        };
        let replace = match query_value(query, "replace") {
            Some(id) => Replace::Course(id.parse().ok()?),
            None => Replace::Nothing,
        };
        let mut adding = Self {
            source,
            replace,
            activate: false,
            loaded: false,
            ..Self::loaded()
        };
        let mut bytes = query_value(query, "name").unwrap_or("").bytes();
        while let Some(byte) = bytes.next()
            && usize::from(adding.name_len) < QUERY_NAME
        {
            let byte = match byte {
                b'+' => b' ',
                b'%' => {
                    let hex = |byte: Option<u8>| (byte? as char).to_digit(16);
                    let (high, low) = (hex(bytes.next()), hex(bytes.next()));
                    high.zip(low).map_or(b'?', |(h, l)| (h * 16 + l) as u8)
                }
                byte => byte,
            };
            adding.name[usize::from(adding.name_len)] = byte;
            adding.name_len += 1;
        }
        Some(adding)
    }

    fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }
}

/// A full library refuses a course that replaces none.
const LIBRARY_FULL: &str = r#"{"error":"library_full","max":5}"#;
const _: () = assert!(library::COURSES == 5, "LIBRARY_FULL names the most");

/// How a library read that failed shows.
fn store_of(error: kept::StoreError) -> Store {
    use kept::StoreError::*;
    match error {
        Damaged => Store::Damaged,
        Foreign => Store::Foreign,
        Media => Store::Unread,
        Unavailable | Full => Store::Unavailable,
    }
}

/// Degrees from 1e-7 degrees, as JSON writes a number.
struct Degrees(i32);

impl core::fmt::Display for Degrees {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let value = self.0.unsigned_abs();
        let sign = if self.0 < 0 { "-" } else { "" };
        write!(f, "{sign}{}.{:07}", value / 10_000_000, value % 10_000_000)
    }
}

/// A kept course as JSON, onto `text`.
fn entry_json(text: &mut heapless::Vec<u8, TEXT>, entry: &Entry, library: &Library) {
    // A course name holds no character JSON escapes.
    let _ = write!(
        text,
        r#"{{"id":{},"name":"{}","distance_m":{},"ascent_m":{},"source":"{}","active":{},"start_lat":{},"start_lon":{}}}"#,
        entry.id,
        entry.name(),
        entry.distance_m,
        entry.ascent_m,
        entry.source.name(),
        library.active().is_some_and(|active| active.id == entry.id),
        Degrees(entry.start.lat_e7),
        Degrees(entry.start.lon_e7),
    );
}

impl Runtime {
    pub(super) fn course_reply(&mut self, id: u32) {
        let mut json = heapless::String::<160>::new();
        match self.track.as_deref() {
            None => {
                let _ = json.push_str(r#"{"store":"unavailable","loaded":false}"#);
            }
            Some(track) if track.course.is_empty() => {
                let _ = write!(
                    json,
                    r#"{{"store":"{}","loaded":false}}"#,
                    track.kept.store.name()
                );
            }
            Some(track) => {
                // A course name holds no character JSON escapes.
                let _ = write!(
                    json,
                    r#"{{"store":"{}","loaded":true,"id":{},"name":"{}","points":{},"distance_m":{}}}"#,
                    track.kept.store.name(),
                    track.kept.library().active().map_or(0, |entry| entry.id),
                    track.course.name(),
                    track.course.points().len(),
                    track.course.length_m(),
                );
            }
        }
        self.reply(id, 200, Some(json.as_str()));
    }

    /// The courses kept, read from FILES now.
    pub(super) fn courses_reply(&mut self, id: u32, bulk: &mut impl ReadWrite) {
        let (store, library) = match library::read(bulk) {
            Ok(library) => (Store::Kept, library),
            Err(error) => (store_of(error), Library::new()),
        };
        let text = &mut self.phone.w().text;
        text.clear();
        let _ = text.resize(HEAD_GAP, 0);
        let _ = write!(
            text,
            r#"{{"store":"{}","max":{},"courses":["#,
            store.name(),
            library::COURSES
        );
        for (k, entry) in library.entries().iter().enumerate() {
            if k > 0 {
                let _ = text.push(b',');
            }
            entry_json(text, entry, &library);
        }
        let _ = text.extend_from_slice(b"]}");
        frame(text, 200);
        self.phone.w().job = Job::Text { id, at: 0 };
    }

    pub(super) fn start_course(
        &mut self,
        request: &Request,
        bulk: &mut impl ReadWrite,
        adding: Adding,
    ) {
        let id = request.id;
        if request.body == 0 {
            return self.reply(id, 400, Some(r#"{"error":"empty"}"#));
        }
        // A ride follows the course in memory: an upload must not empty it.
        if self.recorder_busy() {
            return self.refuse_body_for_ride(request);
        }
        let Some(track) = self.track.as_deref_mut() else {
            return self.reply(id, 503, Some(r#"{"error":"memory"}"#));
        };
        // Until the upload is kept the course in memory is not the active
        // one; if it fails, the active one is read back.
        track.kept.store = Store::Unread;
        track.course.clear();
        course_changed(track, bulk);
        let mut gpx = gpx::Gpx::new();
        let (course, mut finding) = upload(track);
        gpx.start(course, &mut finding);
        log::info!(target: "phone", "VANA_PHONE course_upload bytes={}", request.body);
        self.phone.w().job = Job::Course {
            id,
            received: 0,
            gpx,
            adding,
        };
    }

    pub(super) fn progress_course(
        &mut self,
        server: &mut impl Server,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        let Job::Course {
            id,
            mut received,
            mut gpx,
            adding,
        } = core::mem::replace(&mut self.phone.w().job, Job::Idle)
        else {
            return;
        };
        let Some(track) = self.track.as_deref_mut() else {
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
            let (course, mut finding) = upload(track);
            for _ in 0..UPLOAD_READS {
                let wanted = (body - received).min(UPLOAD_PIECE as u32) as usize;
                let n = server.read(id, &mut piece[..wanted]);
                if n == 0 {
                    break;
                }
                received += n as u32;
                gpx.feed(&piece[..n], course, &mut finding);
            }
        }
        // A long upload is activity, not an idle session.
        if received > before
            && let Some(session) = self.phone.session.as_mut()
        {
            session.last_request_ms = now;
        }
        if received < body {
            self.phone.w().job = Job::Course {
                id,
                received,
                gpx,
                adding,
            };
            return;
        }
        if self.recorder_busy() {
            return self.refuse_for_ride(id);
        }
        let Some(track) = self.track.as_deref_mut() else {
            return self.reply(id, 503, Some(r#"{"error":"memory"}"#));
        };
        let (course, mut finding) = upload(track);
        let finished = gpx.finish(course, &mut finding);
        let found = finished.ok().and_then(|()| finding.finish(course));
        if let Err(refusal) = finished {
            log::warn!(target: "phone", "VANA_PHONE course_refused reason={refusal:?}");
            return self.reply(
                id,
                422,
                Some(match refusal {
                    gpx::Refusal::Coordinates => r#"{"error":"coordinates","detail":"a point of the track has no real latitude and longitude"}"#,
                    gpx::Refusal::Empty => r#"{"error":"no_route","detail":"the file has no track or route of two points or more"}"#,
                }),
            );
        }
        if course.name().is_empty() {
            course.set_name(adding.name());
        }
        let new = New {
            source: adding.source,
            ascent_m: gpx.ascent_m(),
            replace: adding.replace,
            activate: adding.activate,
        };
        match keep_upload(track, bulk, found, new, now) {
            Ok(entry) => {
                log::info!(
                    target: "phone",
                    "VANA_PHONE course_saved id={} slot={} distance_m={} ascent_m={}",
                    entry.id,
                    entry.files.number(),
                    entry.distance_m,
                    entry.ascent_m
                );
                self.display.redraw();
                if adding.loaded {
                    return self.course_reply(id);
                }
                let library = *track.kept.library();
                let text = &mut self.phone.w().text;
                text.clear();
                let _ = text.resize(HEAD_GAP, 0);
                entry_json(text, &entry, &library);
                frame(text, 201);
                self.phone.w().job = Job::Text { id, at: 0 };
            }
            Err(refusal) => {
                log::warn!(target: "phone", "VANA_PHONE course_not_saved refusal={refusal:?}");
                self.refuse_course(id, refusal);
            }
        }
    }

    fn refuse_course(&mut self, id: u32, refusal: library::Refusal) {
        use library::Refusal;
        const UNAVAILABLE: (u16, &str) = (
            503,
            r#"{"error":"unavailable","detail":"no formatted memory card to keep a course on"}"#,
        );
        // By StoreError, then Full and Unknown. A match is a switch table,
        // which the C606 keeps in internal RAM.
        static REPLIES: [(u16, &str); 7] = [
            UNAVAILABLE,
            (503, r#"{"error":"storage"}"#),
            UNAVAILABLE,
            (
                503,
                r#"{"error":"foreign","detail":"the memory card's course list is of another firmware version"}"#,
            ),
            (507, r#"{"error":"full"}"#),
            (409, LIBRARY_FULL),
            (404, r#"{"error":"course"}"#),
        ];
        let row = match refusal {
            Refusal::Store(error) => error as usize,
            Refusal::Full => 5,
            Refusal::Unknown => 6,
        };
        let (status, json) = REPLIES[row];
        self.reply(id, status, Some(json));
    }

    /// `DELETE /api/course`: the active course leaves the library, and no
    /// course is loaded.
    pub(super) fn clear_course(&mut self, id: u32, bulk: &mut impl ReadWrite) {
        let active = match library::read(bulk) {
            Ok(library) => library.active().map(|entry| entry.id),
            Err(kept::StoreError::Damaged) => None,
            Err(_) => return self.reply(id, 503, Some(r#"{"error":"storage"}"#)),
        };
        match active {
            Some(course) => self.remove_course(id, course, bulk),
            None => self.reply(id, 204, None),
        }
    }

    /// `DELETE /api/courses/<id>`.
    pub(super) fn remove_course(&mut self, id: u32, course: u32, bulk: &mut impl ReadWrite) {
        let Some(track) = self.track.as_deref_mut() else {
            return self.reply(id, 503, Some(r#"{"error":"memory"}"#));
        };
        match remove_kept(track, bulk, course) {
            Ok(entry) => {
                log::info!(target: "phone", "VANA_PHONE course_removed id={}", entry.id);
                self.display.redraw();
                self.reply(id, 204, None);
            }
            Err(refusal) => {
                log::warn!(target: "phone", "VANA_PHONE course_not_removed refusal={refusal:?}");
                self.refuse_course(id, refusal);
            }
        }
    }
}
