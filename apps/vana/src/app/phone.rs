//! Phone companion: one phone browses and downloads rides, and loads a
//! course or a workout, over the device's own Wi-Fi access point or the home
//! network with no app to install, or over Bluetooth from the paired VANA
//! phone app.
//!
//! A Wi-Fi phone needs a session the rider opens. It has a random WPA2
//! password and a random token. The phone joins the access point (QR code
//! 1), opens `http://192.168.4.1/?t=<token>` (QR code 2) and the page keeps
//! the token as a cookie. Every `/api` request must carry it. The session
//! ends when the rider leaves the screen, after `IDLE_MS` without requests,
//! or when a ride starts; then the access point stops and the station
//! returns to the home network.
//!
//! VANA announces a sync revision the device publishes to
//! the phone (`Server::announce`), which moves when a ride ends: that saves
//! a ride and may clear the workout it played. The device offsets it by a
//! random number each boot, so a new boot, and the trace the one before
//! closed, counts as a move too. The phone syncs when it moves; what the
//! phone itself writes does not move it.
//!
//! The device serves the pre-gzipped web client, small JSON and FIT files
//! streamed from the ride journal through `ride::fit`, two passes per file so
//! `Content-Length` is exact. It takes two uploads. A GPX course, `PUT
//! /api/course`, is read as it streams in through `ride::course::gpx` into
//! the course beside the breadcrumb and then stored on FILES. A workout, `PUT
//! /api/workouts`, is one codec file (`workout::codec`): at most
//! `ENCODED_MAX` bytes gathered in `Work`, then decoded, validated and stored
//! as today's workout by `workout::today`, in place of the one before. `GET`
//! reports today's workout and `DELETE` removes it. A FIT file of a card
//! ride, or of a ride `app::sync` protects on a volatile internal journal,
//! carries an `X-Receipt`; `POST /api/synced` quotes it with the file's CRC
//! to confirm the ride. A confirmed card ride leaves the lists once newer
//! card rides are kept (`kept::on_phone`). On a volatile internal journal
//! `DELETE /api/activities` clears the journal. A ride deleted on the RIDES
//! page or with `DELETE /api/activities/<id>` (`kept::hidden`) is in neither
//! `GET /api/activities` nor its FIT download, though the journal keeps it.
//! `PUT /api/time?unix_ms=` sets the device clock from the phone's, and
//! `&offset_min=`, minutes east of UTC, the zone it shows; `GET`
//! and `PUT /api/profile` read and set the rider's age, weight and FTP as
//! the PROFILE page does. `GET /api/traces` and its files go to
//! the device, which answers them from its stored traces
//! (`Server::answer_traces`); VANA only authorizes them and keeps the
//! session while one downloads. Each service step
//! does a bounded amount of media reads, reads at most `UPLOAD_READS` pieces
//! of a body and never writes more output than the transport has room for.

use super::Runtime;
use super::commands::NotQueued;
use super::course::{course_changed, save_turns, upload};
use super::pace::Touched;
use super::sync::{CardExport, Confirmed};
use crate::clock::Zone;
use core::fmt::Write;
use device_api::bulk::ReadWrite;
use device_api::connectivity::Text;
use device_api::server::{
    AccessPoint, AccessPointConfig, AccessPointState, Bond, Listen, Method, PhoneLink, Request,
    Server, Transport,
};
use firmware_services::files;
use firmware_services::fit::{Counter, Sink};
use firmware_services::http::{Head, query_value};
use firmware_services::why;
use vana_domain::kept::hidden::{Hidden, Key};
use vana_domain::kept::on_phone::OnPhone;
use vana_domain::kept::{self, course::Store};
use vana_domain::ride::course::gpx;
use vana_domain::ride::current::Request as Queued;
use vana_domain::ride::fit::{self, Export, Flow, Plan, Refusal};
use vana_domain::ride::index::{Activity, Index};
use vana_domain::ride::journal::Read;
use vana_domain::ride::log::Slot;
use vana_domain::ride::medium::Medium;
use vana_domain::ride::rider::Rider;
use vana_domain::ride::storage::RideStorage;
use vana_domain::workout::codec::{DecodeError, ENCODED_MAX};
use vana_domain::workout::today::{self, LoadError, StoreError};

mod bond;
pub(in crate::app) mod page;
mod profile;
mod retire;
pub(in crate::app) use retire::CardLog;
use retire::Retired;
pub(in crate::app) mod rides;
mod screens;
mod wifi;

const PASSWORD_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const PASSWORD_GROUPS: usize = 3;
const GROUP: usize = 4;
const SSID_PREFIX: &str = "VANA-";
const SSID_ALPHABET: &[u8] = b"0123456789ABCDEF";
const IDLE_LINK_MS: u64 = 500;
/// A Wi-Fi session without requests ends after this long.
pub const IDLE_MS: u64 = 10 * 60 * 1000;
/// What a route refused while the recorder is busy tells the phone to wait.
const RIDE_RETRY_S: u32 = 60;
/// Slots read per service step while indexing or sizing a file.
const READS_PER_STEP: usize = 48;
/// Pieces of an upload's body read per service step.
const UPLOAD_READS: usize = 8;
const UPLOAD_PIECE: usize = 512;
/// Room for a response: a head and its body, or a workout upload.
const TEXT: usize = 1280;
/// Room kept for a response's head before its body is written.
const HEAD_GAP: usize = 160;
/// The web client, `web/src/index.html` gzipped by build.rs.
const INDEX_HTML_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/index.html.gz"));

/// Where a Wi-Fi session's phone reaches the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The device's own access point, for rides away from home.
    AccessPoint,
    /// The home network the station is on.
    Home,
}

impl Mode {
    pub const fn name(self) -> &'static str {
        match self {
            Self::AccessPoint => "access_point",
            Self::Home => "home",
        }
    }
}

/// What the Connect phone screen and the terminal show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub mode: Mode,
    pub ssid: Text<32>,
    pub password: Text<63>,
    pub token: Text<32>,
    /// The address to open, once the network is up.
    pub address: Option<[u8; 4]>,
    pub access_point: AccessPointState,
    pub requests: u32,
    pub downloads: u32,
}

impl Status {
    /// `WIFI:` join text for the camera QR code.
    pub fn join_text(&self) -> heapless::String<128> {
        let mut text = heapless::String::new();
        let _ = write!(
            text,
            "WIFI:T:WPA;S:{};P:{};;",
            self.ssid.text(),
            self.password.text()
        );
        text
    }

    /// The page to open, once the address is known.
    pub fn url(&self) -> Option<heapless::String<64>> {
        let [a, b, c, d] = self.address?;
        let mut text = heapless::String::new();
        let _ = write!(text, "http://{a}.{b}.{c}.{d}/?t={}", self.token.text());
        Some(text)
    }
}

/// Why a session closed, for the screen and terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    Rider,
    Idle,
    Ride,
    /// The access point could not start.
    Radio,
    /// Home mode without a home network.
    Offline,
}

impl Closed {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rider => "rider",
            Self::Idle => "idle",
            Self::Ride => "ride",
            Self::Radio => "radio",
            Self::Offline => "offline",
        }
    }
}

struct Session {
    status: Status,
    last_request_ms: u64,
    /// The access point start was accepted.
    started: bool,
}

#[derive(Clone)]
enum FitPhase {
    Sizing { export: Export, counter: Counter },
    Writing { export: Export },
}

#[derive(Clone)]
struct FitJob {
    medium: Medium,
    ride_id: u32,
    /// The body the calories use, read once so both passes agree.
    rider: Rider,
    next_slot: usize,
    start_slot: usize,
    start_utc_ms: Option<u64>,
    /// What the phone quotes to confirm this export of a protected ride.
    receipt: Option<u32>,
    phase: FitPhase,
    name: heapless::String<48>,
}

// One instance lives in the runtime; boxing would need an allocator.
#[allow(clippy::large_enum_variant)]
enum Job {
    Idle,
    /// Bytes of `Phone::text` from `at`.
    Text {
        id: u32,
        at: usize,
    },
    Static {
        id: u32,
        data: &'static [u8],
        at: usize,
    },
    /// The activity list: the head is sent, then rides newest first.
    Activities {
        id: u32,
        /// Rides of each medium sent so far.
        sent: [usize; 2],
        first: bool,
    },
    Fit {
        id: u32,
        job: FitJob,
    },
    /// A course streaming in: `received` of the request's body bytes.
    Course {
        id: u32,
        received: u32,
        gpx: gpx::Gpx,
    },
    /// A workout gathering in `Work::workout`: `received` of the request's
    /// body bytes, which are kept only up to `ENCODED_MAX`.
    Workout {
        id: u32,
        received: u32,
    },
    /// A screen's nodes gathering in `Work::text`: `received` of the
    /// request's body bytes.
    ScreenBody {
        id: u32,
        received: u32,
        asked: screens::Asked,
    },
    /// A change to the rider's screens, waiting for their journal.
    ScreenSave {
        id: u32,
    },
    /// A JSON document sent from what `text` holds, then item by item from
    /// `next`; `first` until an item is sent.
    Listing {
        id: u32,
        doc: screens::Doc,
        next: u16,
        first: bool,
    },
    Wifi {
        id: u32,
        asked: wifi::Asked,
    },
    /// A trace request the device answers itself, once `handed` over.
    Traces {
        id: u32,
        handed: bool,
    },
}

pub(super) struct Phone {
    session: Option<Session>,
    /// A session to open (`Some(mode)`) or close (`None`), from the screen
    /// or terminal, applied on the next service step.
    wanted: Option<Option<Mode>>,
    closed: Option<Closed>,
    /// The access point stop is still to be requested.
    stopping: bool,
    last_id: u32,
    /// The token of the page's Clear rides, until the page reads its end.
    clear: Option<u32>,
    /// Ride indexes and the response in progress, kept by the device
    /// outside the runtime (see [`Runtime::attach_phone`]).
    work: Option<&'static mut Work>,
    /// A network the phone asked to join, kept past the session it may end.
    join: wifi::Join,
    pub(super) bonding: bond::Bonding,
    page: page::Flow,
    takeover: page::Takeover,
    link: PhoneLink,
    link_due: u64,
    /// What the phone pulls last changed at this revision
    /// (`Server::announce`): zero at boot, moved by each ride's end.
    revision: u32,
}

#[cfg(not(target_os = "none"))]
impl why::State for Phone {
    fn fields(&self, out: &mut why::Fields<'_>) {
        let session = self.session.as_ref();
        let status = session.map(|session| &session.status);
        out.field("mode", &status.map(|status| status.mode));
        out.field("ssid", &status.map(|status| status.ssid));
        out.field("address", &status.and_then(|status| status.address));
        out.field("access_point", &status.map(|status| status.access_point));
        out.field("requests", &status.map(|status| status.requests));
        out.field("downloads", &status.map(|status| status.downloads));
        out.field("last_request_ms", &session.map(|s| s.last_request_ms));
        out.field("started", &session.map(|s| s.started));
        out.field("wanted", &self.wanted);
        out.field("closed", &self.closed);
        out.field("stopping", &self.stopping);
        out.field("last_id", &self.last_id);
        out.field("clear", &self.clear);
        out.field("paired", &self.bonding.standing().is_some());
        out.field("link", &self.link);
        out.field("revision", &self.revision);
    }
}

impl Phone {
    pub(super) const fn new() -> Self {
        Self {
            session: None,
            wanted: None,
            closed: None,
            stopping: false,
            last_id: 0,
            clear: None,
            work: None,
            join: wifi::Join::Idle,
            bonding: bond::Bonding::new(),
            page: page::Flow::new(),
            takeover: page::Takeover::Off,
            link: PhoneLink::Off,
            link_due: 0,
            revision: 0,
        }
    }

    /// A Wi-Fi session is open, a response is under way, or the next
    /// service step opens or ends a session. The paired phone holds its
    /// link all day and is quiet between passes: only its requests keep the
    /// pace.
    pub(super) fn busy(&self) -> bool {
        let answering = self
            .work
            .as_deref()
            .is_some_and(|w| !matches!(w.job, Job::Idle));
        self.session.is_some() || answering || self.wanted.is_some() || self.stopping
    }

    fn w(&mut self) -> &mut Work {
        self.work.as_deref_mut().expect("phone work is attached")
    }
}

/// The phone session's larger state: a few KB the device keeps where it
/// costs no task stack, such as external RAM.
pub struct Work {
    indexes: [Index; 2],
    /// The rides deleted on the device, which no listing shows.
    hidden: Hidden,
    /// A ride the RIDES page asked to hide, for the next service step, and
    /// how the last hide ended.
    hiding: Option<Key>,
    hid: Option<rides::Hid>,
    /// The card rides the phone holds, which leave the lists once newer
    /// ones are kept (`kept::on_phone`), and those the log named leaving.
    on_phone: OnPhone,
    retired: Retired,
    job: Job,
    /// A response, and while a workout uploads, its bytes so far: the
    /// response is queued only once they are used. Every byte here is copied
    /// through the boot stack (`PHONE_WORK`), so it is kept small.
    text: heapless::Vec<u8, TEXT>,
}

impl Work {
    pub const fn new() -> Self {
        Self {
            indexes: [Index::new(), Index::new()],
            hidden: Hidden::new(),
            hiding: None,
            hid: None,
            on_phone: OnPhone::new(),
            retired: Retired::new(),
            job: Job::Idle,
            text: heapless::Vec::new(),
        }
    }

    /// The ride is hidden, or waits to be.
    fn hides(&self, key: &Key) -> bool {
        self.hidden.hides(key) || self.hiding == Some(*key)
    }
}

impl Default for Work {
    fn default() -> Self {
        Self::new()
    }
}

const MEDIA: [Medium; 2] = [Medium::Internal, Medium::Bulk];

fn medium_letter(medium: Medium) -> char {
    match medium {
        Medium::Internal => 'i',
        Medium::Bulk => 'b',
    }
}

/// `i12-3` is internal ride 3 starting at slot 12.
fn parse_id(id: &str) -> Option<(Medium, usize, u32)> {
    let medium = match id.as_bytes().first()? {
        b'i' => Medium::Internal,
        b'b' => Medium::Bulk,
        _ => return None,
    };
    let (slot, ride) = id[1..].split_once('-')?;
    Some((medium, slot.parse().ok()?, ride.parse().ok()?))
}

fn file_name(ride_id: u32, start_utc_ms: Option<u64>) -> heapless::String<48> {
    let mut name = heapless::String::new();
    match start_utc_ms {
        Some(ms) => {
            let seconds = (ms / 1000) as i64;
            let (year, month, day) = crate::clock::civil(seconds.div_euclid(86_400));
            let minute = seconds.rem_euclid(86_400) / 60;
            let _ = write!(
                name,
                "vana-{year:04}-{month:02}-{day:02}-{:02}{:02}-ride{ride_id}.fit",
                minute / 60,
                minute % 60
            );
        }
        None => {
            let _ = write!(name, "vana-ride{ride_id}.fit");
        }
    }
    name
}

/// Writes straight into the transport, which the caller checked has room.
/// `body` as a complete JSON response in `text`.
fn queue(text: &mut heapless::Vec<u8, TEXT>, status: u16, body: &str) {
    text.clear();
    let head = Head::new(status)
        .header("Content-Type", "application/json")
        .header("Cache-Control", "no-store")
        .length(body.len())
        .finish();
    if let Some(head) = head {
        let _ = text.extend_from_slice(head.bytes());
        let _ = text.extend_from_slice(body.as_bytes());
    }
}

/// Put the head of a JSON response before the body `text` holds after
/// `HEAD_GAP`.
fn frame(text: &mut heapless::Vec<u8, TEXT>, status: u16) {
    let body = text.len() - HEAD_GAP;
    let head = Head::new(status)
        .header("Content-Type", "application/json")
        .header("Cache-Control", "no-store")
        .length(body)
        .finish();
    match head {
        Some(head) if head.bytes().len() <= HEAD_GAP => {
            let at = HEAD_GAP - head.bytes().len();
            text[at..HEAD_GAP].copy_from_slice(head.bytes());
            text.copy_within(at.., 0);
            text.truncate(body + head.bytes().len());
        }
        _ => text.clear(),
    }
}

struct Out<'a, S: Server> {
    server: &'a mut S,
    id: u32,
    short: bool,
}

impl<S: Server> Sink for Out<'_, S> {
    fn put(&mut self, bytes: &[u8]) {
        if self.server.write(self.id, bytes) != bytes.len() {
            self.short = true;
        }
    }
}

/// `length` symbols of `alphabet` from hardware entropy, one byte each. The
/// modulo bias of 256 over 31 or 16 symbols costs well under a bit.
fn random_text<const N: usize>(
    ap: &mut impl AccessPoint,
    length: usize,
    alphabet: &[u8],
) -> Text<N> {
    let mut bytes = [0u8; 32];
    let mut word = 0u32;
    for (index, byte) in bytes[..length].iter_mut().enumerate() {
        if index % 4 == 0 {
            word = ap.entropy();
        }
        let value = (word >> ((index % 4) * 8)) as u8;
        *byte = alphabet[usize::from(value) % alphabet.len()];
    }
    Text::new(&bytes[..length]).unwrap_or(Text::empty())
}

impl Runtime {
    /// Give the phone session its working memory; without it no session
    /// opens.
    pub fn attach_phone(&mut self, work: &'static mut Work) {
        self.phone.work = Some(work);
    }

    /// Open a phone session on the next service step; the screen and
    /// terminal call this.
    pub fn open_phone(&mut self, mode: Mode) {
        self.phone.wanted = Some(Some(mode));
    }

    /// Close the phone session on the next service step.
    pub fn close_phone(&mut self) {
        self.phone.wanted = Some(None);
    }

    pub fn phone_status(&self) -> Option<Status> {
        self.phone.session.as_ref().map(|s| s.status)
    }

    /// Why the last session closed, until the next opens.
    pub fn phone_closed(&self) -> Option<Closed> {
        self.phone.closed
    }

    /// A ride ended: the phone has a ride to pull, and maybe a workout to
    /// replace the one it played.
    pub(super) fn revise_for_phone(&mut self) {
        self.phone.revision = self.phone.revision.wrapping_add(1);
        why!("phone.revised", revision = self.phone.revision);
    }

    fn end_session(&mut self, why: Closed) {
        if let Some(session) = self.phone.session.take() {
            why!("phone.closed", why, started = session.started);
            self.phone.stopping = session.started;
            self.phone.closed = Some(why);
            self.phone.w().job = Job::Idle;
            log::info!(target: "phone", "VANA_PHONE closed reason={}", why.name());
        }
    }

    fn begin_session(&mut self, mode: Mode, ap: &mut impl AccessPoint, now: u64) {
        if self.phone.session.is_some() || self.phone.work.is_none() {
            return;
        }
        if self.recorder_busy() {
            why!("phone.refused_while_riding", mode);
            self.phone.closed = Some(Closed::Ride);
            return;
        }
        let mut ssid = heapless::String::<32>::new();
        let suffix: Text<4> = random_text(ap, GROUP, SSID_ALPHABET);
        let _ = write!(ssid, "{SSID_PREFIX}{}", suffix.text());
        let status = Status {
            mode,
            ssid: Text::new(ssid.as_bytes()).unwrap_or(Text::empty()),
            password: random_text(ap, PASSWORD_GROUPS * GROUP, PASSWORD_ALPHABET),
            token: random_text(ap, 16, b"0123456789abcdef"),
            address: None,
            access_point: AccessPointState::Off,
            requests: 0,
            downloads: 0,
        };
        for index in &mut self.phone.w().indexes {
            index.reset();
        }
        self.phone.w().hidden.reread();
        self.phone.w().on_phone.reread();
        self.phone.closed = None;
        self.phone.session = Some(Session {
            status,
            last_request_ms: now,
            started: false,
        });
        why!("phone.opened", mode);
        log::info!(target: "phone", "VANA_PHONE open mode={}", mode.name());
    }

    /// Serve the phone: open or close a Wi-Fi session as asked and keep its
    /// network, or serve the paired phone's Bluetooth link without one; index
    /// rides and answer the transport's requests in bounded steps.
    pub fn serve_phone(
        &mut self,
        server: &mut impl Server,
        ap: &mut impl AccessPoint,
        store: &mut impl RideStorage,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        if self.format.holds_host_storage() {
            return;
        }
        // Wrapped as `tick` wraps them, so the storage code both reach is
        // built once.
        let (store, bulk) = (&mut Touched::new(store), &mut Touched::new(bulk));
        self.hide_asked(store, bulk, now);
        match self.phone.wanted.take() {
            Some(Some(mode)) => self.begin_session(mode, ap, now),
            Some(None) => self.end_session(Closed::Rider),
            None => {}
        }
        if let Some(session) = &self.phone.session {
            let idle = now.saturating_sub(session.last_request_ms) > IDLE_MS;
            // The page's own Clear rides keeps the session, which reports
            // how it ended.
            let clearing = self.phone.clear.is_some_and(
                |token| matches!(self.ride.host(), Queued::Pending(queued) if queued == token),
            );
            if self.ride.recording() || self.recorder_busy() && !clearing {
                why!(
                    "phone.ends_for_ride",
                    recording = self.ride.recording(),
                    clearing
                );
                self.end_session(Closed::Ride);
            } else if idle {
                why!(
                    "phone.idle",
                    idle_ms = now.saturating_sub(session.last_request_ms),
                    limit_ms = IDLE_MS
                );
                self.end_session(Closed::Idle);
            }
        }
        let serves_bluetooth = self.follow_link(server, now).is_some() && self.phone.work.is_some();
        let listen = match self.phone.session.as_mut() {
            None => {
                if !serves_bluetooth {
                    server.listen(Listen::Off);
                }
                if self.phone.stopping && ap.stop().is_ok() {
                    self.phone.stopping = false;
                }
                if !serves_bluetooth {
                    return self.index_for_page(store, bulk, now);
                }
                Listen::Bluetooth
            }
            Some(session) => {
                let state = ap.state();
                session.status.access_point = state;
                let reach = ap.reach();
                match session.status.mode {
                    Mode::AccessPoint => {
                        if !session.started
                            && ap
                                .start(AccessPointConfig {
                                    ssid: session.status.ssid,
                                    password: session.status.password,
                                })
                                .is_ok()
                        {
                            session.started = true;
                        }
                        session.status.address = reach.access_point;
                        if session.started && state == AccessPointState::Failed {
                            return self.end_session(Closed::Radio);
                        }
                    }
                    Mode::Home => {
                        session.status.address = reach.station;
                        if reach.station.is_none() {
                            return self.end_session(Closed::Offline);
                        }
                    }
                }
                Listen::Network
            }
        };
        server.listen(listen);
        if self.recorder_busy() {
            self.hold_for_ride(server);
        }
        self.index_shown(store, bulk, now);
        self.answer(server, ap, store, bulk, now);
    }

    fn follow_link(&mut self, server: &mut impl Server, now: u64) -> Option<Bond> {
        if let Some(bond) = server.bond() {
            self.bonded(bond);
        }
        let bond = self.phone.bonding.standing();
        let bonded = bond.is_some();
        let pairing = matches!(
            self.phone.link,
            PhoneLink::Confirming { .. } | PhoneLink::Connected
        );
        if bonded || pairing || now >= self.phone.link_due {
            self.phone.link = server.link();
            self.phone.link_due = now.saturating_add(IDLE_LINK_MS);
        }
        self.phone_page_linked(self.phone.link, now);
        if bonded {
            server.announce(self.phone.revision, self.recorder_busy());
        }
        bond
    }

    /// The recorder is busy: what was indexed no longer lists the journal,
    /// a ride export stops reading it, and an upload stops before it
    /// changes what the ride uses (its course, workout, screens or network).
    fn hold_for_ride(&mut self, server: &mut impl Server) {
        for index in &mut self.phone.w().indexes {
            index.reset();
        }
        match &self.phone.w().job {
            Job::Fit { id, job } => {
                let (id, sizing) = (*id, matches!(job.phase, FitPhase::Sizing { .. }));
                if sizing {
                    self.refuse_for_ride(id);
                } else {
                    // A truncated body: the length tells the client.
                    server.finish(id);
                    self.phone.w().job = Job::Idle;
                }
            }
            Job::Course { id, .. }
            | Job::Workout { id, .. }
            | Job::ScreenBody { id, .. }
            | Job::Wifi { id, .. } => {
                let id = *id;
                self.refuse_for_ride(id);
            }
            // Reads that send what they hold, and a save already under way.
            Job::Idle
            | Job::Text { .. }
            | Job::Static { .. }
            | Job::Activities { .. }
            | Job::ScreenSave { .. }
            | Job::Listing { .. }
            | Job::Traces { .. } => {}
        }
    }

    /// Answer request `id` that the busy recorder holds off.
    fn refuse_for_ride(&mut self, id: u32) {
        let mut retry = heapless::String::<8>::new();
        let _ = write!(retry, "{RIDE_RETRY_S}");
        let body = r#"{"error":"ride"}"#;
        let work = self.phone.w();
        work.text.clear();
        let head = Head::new(503)
            .header("Content-Type", "application/json")
            .header("Cache-Control", "no-store")
            .header("Retry-After", retry.as_str())
            .length(body.len())
            .finish();
        if let Some(head) = head {
            let _ = work.text.extend_from_slice(head.bytes());
            let _ = work.text.extend_from_slice(body.as_bytes());
        }
        work.job = Job::Text { id, at: 0 };
    }

    fn index_step(&mut self, store: &mut impl RideStorage, bulk: &mut impl ReadWrite, now: u64) {
        let mut read = false;
        if !self.recorder_busy() {
            let ready = self.ride.bulk().status().usable();
            let work = self.phone.w();
            read |= work.hidden.service(ready, bulk, store, now);
            read |= work.on_phone.service(ready, bulk, now);
        }
        let card_listed = self.phone.w().indexes[1].done();
        self.index_slots(store, bulk);
        if read || card_listed != self.phone.w().indexes[1].done() || !self.phone.w().retired.primed
        {
            self.note_retired();
        }
    }

    fn index_slots(&mut self, store: &mut impl RideStorage, bulk: &mut impl ReadWrite) {
        let mut budget = READS_PER_STEP;
        for (index, medium) in MEDIA.into_iter().enumerate() {
            let limit = match self.indexable(medium) {
                Readiness::Ready(limit) => limit,
                // Scanning or busy: look again on a later step.
                Readiness::Pending => continue,
                Readiness::Never => {
                    self.phone.w().indexes[index].finish();
                    continue;
                }
            };
            let mut slot = Slot::default();
            while budget > 0 && !self.phone.w().indexes[index].done() {
                let next = self.phone.w().indexes[index].next_slot();
                if next >= limit {
                    self.phone.w().indexes[index].finish();
                    break;
                }
                budget -= 1;
                match self.ride.read_slot(medium, store, bulk, next, &mut slot) {
                    Read::Slot => self.phone.w().indexes[index].accept(Some(&slot)),
                    Read::Invalid => self.phone.w().indexes[index].accept(None),
                    // The medium failed: list what was read.
                    Read::Failed => self.phone.w().indexes[index].finish(),
                }
            }
        }
    }

    /// Whether a medium's rides can be read now, up to which slot.
    fn indexable(&self, medium: Medium) -> Readiness {
        use vana_domain::ride::log::Status;
        let recorder = self.ride.recorder(medium);
        let known = medium == Medium::Internal || self.ride.bulk_media().log().is_some();
        if known && recorder.exportable() {
            return Readiness::Ready(recorder.next_slot());
        }
        match recorder.status() {
            Status::Unsupported
            | Status::Unavailable
            | Status::Error
            | Status::Corrupt
            | Status::NeedsInit
            | Status::Foreign => Readiness::Never,
            _ => Readiness::Pending,
        }
    }

    /// Rides are still being listed, or the hidden ones read.
    fn indexing(&self) -> bool {
        self.phone.work.as_deref().is_some_and(|work| {
            work.indexes.iter().any(|index| !index.done()) || work.hidden.reading()
        })
    }

    fn answer(
        &mut self,
        server: &mut impl Server,
        ap: &mut impl AccessPoint,
        store: &mut impl RideStorage,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        let current = server.request();
        let job_id = match &self.phone.w().job {
            Job::Idle => None,
            Job::Text { id, .. }
            | Job::Static { id, .. }
            | Job::Activities { id, .. }
            | Job::Fit { id, .. }
            | Job::Course { id, .. }
            | Job::Workout { id, .. }
            | Job::ScreenBody { id, .. }
            | Job::ScreenSave { id }
            | Job::Listing { id, .. }
            | Job::Wifi { id, .. }
            | Job::Traces { id, .. } => Some(*id),
        };
        if let Some(id) = job_id
            && current.as_ref().is_none_or(|r| r.id != id)
        {
            // The peer went away: drop its response.
            self.phone.w().job = Job::Idle;
        }
        if matches!(self.phone.w().job, Job::Idle)
            && let Some(request) = current
            && request.id != self.phone.last_id
        {
            self.phone.last_id = request.id;
            if let Some(session) = self.phone.session.as_mut() {
                session.last_request_ms = now;
                session.status.requests += 1;
            }
            self.route(&request, ap, bulk, now);
        }
        self.progress(server, store, bulk, now);
    }

    fn authorized(&self, request: &Request) -> bool {
        self.phone.session.as_ref().is_some_and(|session| {
            let token = session.status.token.bytes();
            let given = request.session.as_bytes();
            // Compare every byte, so timing does not reveal a prefix.
            token.len() == given.len()
                && token
                    .iter()
                    .zip(given)
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                    == 0
        })
    }

    /// Queue a small complete response from `Phone::text`.
    fn reply(&mut self, id: u32, status: u16, json: Option<&str>) {
        let work = self.phone.w();
        queue(&mut work.text, status, json.unwrap_or(""));
        work.job = Job::Text { id, at: 0 };
    }

    fn route(
        &mut self,
        request: &Request,
        ap: &mut impl AccessPoint,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        let id = request.id;
        let path = request.path.as_str();
        let bonded_phone = request.via == Transport::Bluetooth;
        match (request.method, path) {
            (Method::Get | Method::Head, "/" | "/index.html") => {
                self.phone.w().text.clear();
                let fresh = query_value(&request.query, "t").is_some() && self.authorized(request);
                let mut head = Head::new(200)
                    .header("Content-Type", "text/html; charset=utf-8")
                    .header("Content-Encoding", "gzip")
                    .header("Cache-Control", "no-store")
                    .header("X-Content-Type-Options", "nosniff")
                    .length(if request.method == Method::Head {
                        0
                    } else {
                        INDEX_HTML_GZ.len()
                    });
                if fresh && let Some(session) = &self.phone.session {
                    let mut cookie = heapless::String::<64>::new();
                    let _ = write!(
                        cookie,
                        "vana={}; Path=/; SameSite=Strict; HttpOnly",
                        session.status.token.text()
                    );
                    head = head.header("Set-Cookie", cookie.as_str());
                }
                if let Some(head) = head.finish() {
                    let _ = self.phone.w().text.extend_from_slice(head.bytes());
                }
                // A static body follows the head kept in `text`.
                self.phone.w().job = if request.method == Method::Head {
                    Job::Text { id, at: 0 }
                } else {
                    Job::Static {
                        id,
                        data: INDEX_HTML_GZ,
                        at: 0,
                    }
                };
            }
            (Method::Get, "/favicon.ico") => self.reply(id, 404, None),
            _ if path.starts_with("/api/") && !bonded_phone && !self.authorized(request) => {
                self.reply(id, 401, Some(r#"{"error":"session"}"#));
            }
            (Method::Get, "/api/status") => self.status_reply(id),
            // Only the status is read while the recorder is busy.
            (method, _)
                if path.starts_with("/api/")
                    && method != Method::Options
                    && self.recorder_busy() =>
            {
                self.refuse_for_ride(id);
            }
            (Method::Get, "/api/activities") => {
                self.phone.w().job = Job::Activities {
                    id,
                    sent: [0; 2],
                    first: true,
                };
                self.activities_head(id);
            }
            (Method::Delete, "/api/activities") => self.clear_rides(id),
            (Method::Get, "/api/course") => self.course_reply(id),
            (Method::Put | Method::Post, "/api/course") => self.start_course(request, bulk),
            (Method::Delete, "/api/course") => self.clear_course(id, bulk),
            (Method::Get, "/api/workouts") => self.workouts_reply(id, bulk),
            (Method::Put | Method::Post, "/api/workouts") => self.start_workout(request),
            (Method::Delete, "/api/workouts") => self.delete_workout(request, bulk),
            (Method::Post, "/api/synced") => self.synced(request, bulk, now),
            (Method::Delete, "/api/phone") if bonded_phone => {
                self.reply(id, 204, None);
                self.phone_forgot();
            }
            (Method::Put | Method::Post, "/api/time") => self.set_time(request, now),
            (Method::Get, "/api/profile") => self.profile_reply(id),
            (Method::Put | Method::Post, "/api/profile") => self.set_rider(request, now),
            _ if path == "/api/screens" || path.starts_with("/api/screens/") => {
                self.route_screens(request);
            }
            _ if path == "/api/wifi" || path.starts_with("/api/wifi/") => self.route_wifi(request),
            (Method::Get, _) if path == "/api/traces" || path.starts_with("/api/traces/") => {
                self.phone.w().job = Job::Traces { id, handed: false };
            }
            _ if path == "/api/traces" || path.starts_with("/api/traces/") => {
                self.reply(id, 405, None);
            }
            (Method::Post, "/api/close") => {
                self.reply(id, 204, None);
                self.phone.wanted = Some(None);
            }
            (method, path) if path.starts_with("/api/activities/") => {
                let name = &path["/api/activities/".len()..];
                let fit = name.strip_suffix(".fit");
                match (method, parse_id(fit.unwrap_or(name))) {
                    (_, None) => self.reply(id, 404, Some(r#"{"error":"activity"}"#)),
                    (Method::Get, Some(target)) if fit.is_some() => {
                        let start = query_value(&request.query, "start")
                            .and_then(|v| v.parse::<u64>().ok())
                            .and_then(|s| s.checked_mul(1000));
                        let receipted =
                            target.0 == Medium::Bulk || self.sync.protects(target.0, target.2);
                        let receipt = receipted.then(|| ap.entropy());
                        self.start_fit(id, target, start, receipt);
                    }
                    (Method::Delete, Some(target)) if fit.is_none() => {
                        self.hide_ride(id, target);
                    }
                    _ => self.reply(id, 405, None),
                }
            }
            (Method::Options, _) => self.reply(id, 204, None),
            _ => self.reply(id, 404, Some(r#"{"error":"not_found"}"#)),
        }
    }

    /// The clock, and with `offset_min` the zone: the phone's offset kept
    /// all year until the next sync brings another.
    fn set_time(&mut self, request: &Request, now: u64) {
        let query = request.query.as_str();
        let unix_ms = query_value(query, "unix_ms").and_then(|v| v.parse::<u64>().ok());
        let zone =
            query_value(query, "offset_min").map(|v| v.parse().ok().and_then(Zone::east_min));
        if zone == Some(None) {
            return self.reply(request.id, 400, Some(r#"{"error":"offset_min"}"#));
        }
        if !unix_ms.is_some_and(|unix_ms| self.set_clock(unix_ms, now)) {
            return self.reply(request.id, 400, Some(r#"{"error":"unix_ms"}"#));
        }
        if let Some(Some(zone)) = zone
            && zone != self.preferences.options.zone
        {
            log::info!(target: "phone", "VANA_PHONE zone={zone:?}");
            let mut options = self.preferences.options;
            options.zone = zone;
            self.set_options(options, now);
            self.display.redraw();
        }
        self.reply(request.id, 204, None);
    }

    /// The phone holds a whole copy of a protected ride or a card ride:
    /// `activity` names it, `receipt` its newest export and `crc` that
    /// file's CRC trailer.
    fn synced(&mut self, request: &Request, bulk: &mut impl ReadWrite, now: u64) {
        let id = request.id;
        let query = request.query.as_str();
        let number = |key| query_value(query, key).and_then(|v| v.parse::<u32>().ok());
        let ack = query_value(query, "activity")
            .and_then(parse_id)
            .zip(number("receipt"))
            .zip(number("crc").and_then(|crc| u16::try_from(crc).ok()));
        let Some((((medium, start_slot, ride_id), receipt), crc)) = ack else {
            return self.reply(id, 400, Some(r#"{"error":"acknowledgment"}"#));
        };
        if medium == Medium::Bulk {
            return self.synced_card(id, (start_slot, ride_id), (receipt, crc), bulk, now);
        }
        match self.sync.confirm(ride_id, receipt, crc) {
            Confirmed::Synced => {
                log::info!(target: "phone", "VANA_PHONE synced ride={ride_id}");
                self.display.redraw();
                self.reply(id, 204, None);
            }
            Confirmed::Unknown => self.reply(id, 404, Some(r#"{"error":"not_protected"}"#)),
            Confirmed::Mismatch => self.reply(id, 409, Some(r#"{"error":"not_this_export"}"#)),
        }
    }

    /// The page's Clear rides: the host's `RIDE CLEAR CONFIRM` of the
    /// internal rides the page listed. With unsaved rides the device asks
    /// LOSE n UNSAVED RIDES? first; the page polls `clear` in the status.
    fn clear_rides(&mut self, id: u32) {
        // A durable journal keeps its rides through power-off: the phone
        // need not clear them, and one tap must not wipe internal flash.
        if !self.ride.volatile(Medium::Internal) {
            return self.reply(id, 409, Some(r#"{"error":"durable"}"#));
        }
        let listed = &self.phone.w().indexes[0];
        if !listed.done() {
            return self.reply(id, 409, Some(r#"{"error":"indexing"}"#));
        }
        let bound = listed.next_slot();
        match self.clear_internal(bound, &mut heapless::String::<24>::new()) {
            Ok(token) => {
                self.phone.clear = Some(token);
                let mut json = heapless::String::<32>::new();
                let _ = write!(json, r#"{{"clear":{}}}"#, Maybe(self.take_clear_outcome()));
                self.reply(id, 202, Some(json.as_str()));
            }
            Err(NotQueued::Busy) => self.reply(id, 409, Some(r#"{"error":"busy"}"#)),
            Err(_) => self.reply(id, 409, Some(r#"{"error":"state"}"#)),
        }
    }

    /// Reading the end frees the host's command slot, as `RIDE STATUS` does.
    fn take_clear_outcome(&mut self) -> Option<Clear> {
        let token = self.phone.clear?;
        let state = match self.ride.host() {
            Queued::Pending(queued) if queued == token => {
                return Some(if self.sync.asked() == Some(token) {
                    Clear::Asking
                } else {
                    Clear::Clearing
                });
            }
            Queued::Completed(result) if result.token == token => {
                self.ride.host_reported();
                Some(if result.ok {
                    Clear::Cleared
                } else {
                    Clear::Failed
                })
            }
            Queued::Declined(declined) if declined == token => {
                self.ride.host_reported();
                Some(Clear::Kept)
            }
            _ => None,
        };
        self.phone.clear = None;
        state
    }

    /// The internal journal was emptied: list it again from its start.
    pub(super) fn relist_internal(&mut self) {
        self.relist(Medium::Internal);
    }

    /// `medium`'s journal was emptied: list it again from its start, and
    /// read again the hidden rides, which forgot its own.
    pub(super) fn relist(&mut self, medium: Medium) {
        if let Some(work) = self.phone.work.as_deref_mut() {
            let index = MEDIA.iter().position(|m| *m == medium).unwrap_or(0);
            work.indexes[index].reset();
            work.hidden.reread();
        }
    }

    fn status_reply(&mut self, id: u32) {
        let mut json = heapless::String::<768>::new();
        let session = self.phone.session.as_ref().map(|s| s.status);
        let clear = Maybe(self.take_clear_outcome());
        let _ = write!(
            json,
            r#"{{"device":"{}","firmware":"{}","volatile":{},"battery":{},"ftp":{},"lthr":{},"mode":"{}","indexing":{},"clear":{},"media":["#,
            self.product.name,
            env!("CARGO_PKG_VERSION"),
            self.ride.volatile(Medium::Internal),
            Maybe(self.readings.live.battery_percent),
            self.preferences.profile.ftp_watts,
            self.preferences.profile.lthr_bpm,
            session.map_or("bluetooth", |s| s.mode.name()),
            self.indexing(),
            clear,
        );
        for (index, medium) in MEDIA.into_iter().enumerate() {
            let recorder = self.ride.recorder(medium);
            let _ = write!(
                json,
                r#"{}{{"medium":"{}","state":"{}","used_slots":{},"capacity_slots":{},"free_s":{}}}"#,
                if index == 0 { "" } else { "," },
                medium.name(),
                recorder.status().name(),
                recorder.next_slot(),
                recorder.slots().unwrap_or(0),
                recorder.remaining_secs(),
            );
        }
        let _ = json.push_str("]}");
        self.reply(id, 200, Some(json.as_str()));
    }

    fn activities_head(&mut self, _id: u32) {
        let mut open = heapless::String::<64>::new();
        let _ = write!(open, r#"{{"indexing":{},"activities":["#, self.indexing());
        self.open_json(&open);
    }

    /// Put in `text` the head of a JSON response sent in pieces, and `open`,
    /// the start of its body.
    fn open_json(&mut self, open: &str) {
        let text = &mut self.phone.w().text;
        text.clear();
        // Length unknown: the body ends when the connection closes.
        if let Some(head) = Head::new(200)
            .header("Content-Type", "application/json")
            .header("Cache-Control", "no-store")
            .finish()
        {
            let _ = text.extend_from_slice(head.bytes());
        }
        let _ = text.extend_from_slice(open.as_bytes());
    }

    /// Send what `text` holds as far as the transport has room, keeping the
    /// rest; whether it is all sent.
    fn send_text(&mut self, server: &mut impl Server, id: u32) -> bool {
        let text = &mut self.phone.w().text;
        if text.is_empty() {
            return true;
        }
        let n = server.write(id, text);
        let rest = text.len() - n;
        text.copy_within(n.., 0);
        text.truncate(rest);
        rest == 0
    }

    /// One ride of the list; `unsaved` while the phone has not confirmed it.
    fn activity_json(
        medium: Medium,
        ride: &Activity,
        first: bool,
        unsaved: bool,
    ) -> heapless::String<330> {
        let mut json = heapless::String::new();
        let _ = write!(
            json,
            r#"{}{{"id":"{}{}-{}","ride":{},"medium":"{}","start":{},"duration_s":{},"distance_m":{},"samples":{},"gps":{},"power":{},"heart":{},"avg_power":{},"np":{},"avg_hr":{},"ascent_m":{},"end":"{}","unsaved":{}}}"#,
            if first { "" } else { "," },
            medium_letter(medium),
            ride.start_slot,
            ride.ride_id,
            ride.ride_id,
            medium.name(),
            Maybe(ride.start_utc_ms.map(|ms| ms / 1000)),
            ride.active_ms / 1000,
            Maybe(ride.distance_mm.map(|mm| mm / 1000)),
            ride.samples,
            ride.with_position > 0,
            ride.with_power > 0,
            ride.with_heart > 0,
            Maybe(ride.avg_power),
            Maybe(ride.normalized_power),
            Maybe(ride.avg_heart_bpm),
            Maybe(ride.ascent_dm.map(|dm| dm / 10)),
            ride.end.map_or("open", |end| end.name()),
            unsaved,
        );
        json
    }

    fn start_fit(
        &mut self,
        id: u32,
        (medium, start_slot, ride_id): (Medium, usize, u32),
        start: Option<u64>,
        receipt: Option<u32>,
    ) {
        let index = MEDIA.iter().position(|m| *m == medium).unwrap_or(0);
        let card = self.card_log();
        let work = self.phone.w();
        let Some(ride) = work.indexes[index]
            .find(start_slot, ride_id)
            .copied()
            .filter(|ride| !work.gone(medium, ride, card))
        else {
            return self.missing_ride(id, index);
        };
        let rider = self.preferences.options.rider;
        let mut counter = Counter::default();
        let export = Export::start(ride_id, rider, &self.product, None, None, &mut counter);
        self.phone.w().job = Job::Fit {
            id,
            job: FitJob {
                medium,
                ride_id,
                rider,
                next_slot: start_slot,
                start_slot,
                start_utc_ms: start,
                receipt,
                phase: FitPhase::Sizing { export, counter },
                name: file_name(ride_id, ride.start_utc_ms.or(start)),
            },
        };
    }

    /// Advance the current response as far as the transport has room.
    fn progress(
        &mut self,
        server: &mut impl Server,
        store: &mut impl RideStorage,
        bulk: &mut impl ReadWrite,
        now: u64,
    ) {
        match &mut self.phone.w().job {
            Job::Idle => {}
            Job::Text { id, at } => {
                let (id, sent) = (*id, *at);
                let n = server.write(id, &self.phone.w().text[sent..]);
                let at = sent + n;
                if at >= self.phone.w().text.len() {
                    server.finish(id);
                    self.phone.w().job = Job::Idle;
                } else {
                    self.phone.w().job = Job::Text { id, at };
                }
            }
            Job::Static { id, data, at } => {
                let (id, data, mut at) = (*id, *data, *at);
                // The head first, from `text`, then the body.
                if !self.phone.w().text.is_empty() {
                    let n = server.write(id, &self.phone.w().text);
                    let rest = self.phone.w().text.len() - n;
                    self.phone.w().text.copy_within(n.., 0);
                    self.phone.w().text.truncate(rest);
                    if rest > 0 {
                        return;
                    }
                }
                at += server.write(id, &data[at..]);
                if at >= data.len() {
                    server.finish(id);
                    self.phone.w().job = Job::Idle;
                } else {
                    self.phone.w().job = Job::Static { id, data, at };
                }
            }
            Job::Activities { .. } => self.progress_activities(server),
            Job::Fit { .. } => self.progress_fit(server, store, bulk),
            Job::Course { .. } => self.progress_course(server, bulk, now),
            Job::Workout { .. } => self.progress_workout(server, bulk, now),
            Job::ScreenBody { .. } => self.progress_screen_body(server, now),
            Job::ScreenSave { .. } => self.progress_screen_save(),
            Job::Listing { .. } => self.progress_listing(server),
            Job::Wifi { .. } => {}
            Job::Traces { id, handed } => {
                let id = *id;
                if *handed {
                    // A long download is activity, not an idle session.
                    if let Some(session) = self.phone.session.as_mut() {
                        session.last_request_ms = now;
                    }
                } else if server.answer_traces(id) {
                    self.phone.w().job = Job::Traces { id, handed: true };
                } else {
                    self.reply(id, 503, Some(r#"{"error":"traces"}"#));
                }
            }
        }
    }

    pub(super) fn phone_uploading(&self) -> bool {
        self.phone
            .work
            .as_deref()
            .is_some_and(|work| matches!(work.job, Job::Course { .. }))
    }

    fn course_reply(&mut self, id: u32) {
        let mut json = heapless::String::<128>::new();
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
                    r#"{{"store":"{}","loaded":true,"name":"{}","points":{},"distance_m":{}}}"#,
                    track.kept.store.name(),
                    track.course.name(),
                    track.course.points().len(),
                    track.course.length_m(),
                );
            }
        }
        self.reply(id, 200, Some(json.as_str()));
    }

    fn start_course(&mut self, request: &Request, bulk: &mut impl ReadWrite) {
        let id = request.id;
        if request.body == 0 {
            return self.reply(id, 400, Some(r#"{"error":"empty"}"#));
        }
        let Some(track) = self.track.as_deref_mut() else {
            return self.reply(id, 503, Some(r#"{"error":"memory"}"#));
        };
        // Until the upload is stored the course in memory is not the stored
        // one; if it fails, the stored one is read back.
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
        };
    }

    fn progress_course(&mut self, server: &mut impl Server, bulk: &mut impl ReadWrite, now: u64) {
        let Job::Course {
            id,
            mut received,
            mut gpx,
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
            self.phone.w().job = Job::Course { id, received, gpx };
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
        match kept::course::save(bulk, track.course) {
            Ok(()) => {
                track.kept.store = Store::Kept;
                save_turns(track, bulk, found);
                course_changed(track, bulk);
                log::info!(
                    target: "phone",
                    "VANA_PHONE course_saved points={} distance_m={}",
                    track.course.points().len(),
                    track.course.length_m()
                );
                self.display.redraw();
                self.course_reply(id);
            }
            Err(error) => {
                log::warn!(target: "phone", "VANA_PHONE course_not_saved error={error:?}");
                let (status, json) = match error {
                    kept::StoreError::Full => (507, r#"{"error":"full"}"#),
                    kept::StoreError::Media => (503, r#"{"error":"storage"}"#),
                    _ => (
                        503,
                        r#"{"error":"unavailable","detail":"no formatted memory card to keep a course on"}"#,
                    ),
                };
                self.reply(id, status, Some(json));
            }
        }
    }

    fn clear_course(&mut self, id: u32, bulk: &mut impl ReadWrite) {
        let Some(track) = self.track.as_deref_mut() else {
            return self.reply(id, 503, Some(r#"{"error":"memory"}"#));
        };
        match kept::course::delete(bulk) {
            Ok(()) => {
                track.course.clear();
                track.kept.store = Store::Kept;
                course_changed(track, bulk);
                log::info!(target: "phone", "VANA_PHONE course_cleared");
                self.display.redraw();
                self.reply(id, 204, None);
            }
            Err(error) => {
                log::warn!(target: "phone", "VANA_PHONE course_not_cleared error={error:?}");
                self.reply(id, 503, Some(r#"{"error":"storage"}"#));
            }
        }
    }

    /// Today's workout, read from FILES now.
    fn workouts_reply(&mut self, id: u32, bulk: &mut impl ReadWrite) {
        self.training.read_today(bulk);
        let (today, error) = (self.training.today, self.training.read_error);
        let work = self.phone.w();
        let text = &mut work.text;
        text.clear();
        let _ = text.resize(HEAD_GAP, 0);
        let _ = write!(
            text,
            r#"{{"store":"{}","workout":"#,
            error.map_or("ok", LoadError::name)
        );
        match today {
            Some(workout) => {
                let _ = text.extend_from_slice(br#"{"name":""#);
                for byte in workout.name.as_bytes() {
                    if matches!(byte, b'"' | b'\\') {
                        let _ = text.push(b'\\');
                    }
                    let _ = text.push(*byte);
                }
                let _ = write!(
                    text,
                    r#"","minutes":{},"steps":{}}}}}"#,
                    workout.planned_secs().div_ceil(60),
                    workout.played_len()
                );
            }
            None => {
                let _ = text.extend_from_slice(b"null}");
            }
        }
        frame(text, 200);
        work.job = Job::Text { id, at: 0 };
    }

    fn start_workout(&mut self, request: &Request) {
        let id = request.id;
        if request.body == 0 {
            return self.reply(id, 400, Some(r#"{"error":"empty"}"#));
        }
        log::info!(target: "phone", "VANA_PHONE workout_upload bytes={}", request.body);
        let work = self.phone.w();
        work.text.clear();
        work.job = Job::Workout { id, received: 0 };
    }

    fn progress_workout(&mut self, server: &mut impl Server, bulk: &mut impl ReadWrite, now: u64) {
        let Job::Workout { id, received } = core::mem::replace(&mut self.phone.w().job, Job::Idle)
        else {
            return;
        };
        let Some(body) = server.request().filter(|r| r.id == id).map(|r| r.body) else {
            return;
        };
        // A refused file is still read to its end, so the phone gets the
        // answer rather than a connection cut while it sends.
        let received = self.take_body(server, id, received, body, now);
        if received < body {
            self.phone.w().job = Job::Workout { id, received };
            return;
        }
        if self.recorder_busy() {
            return self.refuse_for_ride(id);
        }
        if body as usize > ENCODED_MAX {
            return self.reply(id, 413, Some(r#"{"error":"too_large"}"#));
        }
        let stored = today::store(bulk, &self.phone.w().text);
        self.display.redraw();
        match stored {
            Ok(_) => {
                log::info!(target: "phone", "VANA_PHONE workout_saved");
                self.workouts_reply(id, bulk);
            }
            Err(error) => {
                log::warn!(target: "phone", "VANA_PHONE workout_not_saved error={error:?}");
                let (status, json) = match error {
                    StoreError::Decode(DecodeError::Magic | DecodeError::Version) => (
                        422,
                        r#"{"error":"format","detail":"not a VANA workout file"}"#,
                    ),
                    StoreError::Decode(DecodeError::Checksum | DecodeError::Length) => (
                        422,
                        r#"{"error":"damaged","detail":"the file is cut short or damaged"}"#,
                    ),
                    StoreError::Decode(_) | StoreError::Unnamed => (
                        422,
                        r#"{"error":"invalid","detail":"the workout is not one VANA can ride"}"#,
                    ),
                    StoreError::Load(LoadError::Files(files::Error::Full)) => {
                        (507, r#"{"error":"nospace"}"#)
                    }
                    StoreError::Load(
                        LoadError::Volume(_) | LoadError::Files(files::Error::Uninitialized),
                    ) => (
                        503,
                        r#"{"error":"unavailable","detail":"no formatted memory card to keep a workout on"}"#,
                    ),
                    StoreError::Load(_) => (503, r#"{"error":"storage"}"#),
                };
                self.reply(id, status, Some(json));
            }
        }
    }

    /// Read up to `UPLOAD_READS` pieces of request `id`'s body into
    /// `text`, which keeps the bytes while they fit; the body bytes received
    /// so far.
    fn take_body(
        &mut self,
        server: &mut impl Server,
        id: u32,
        mut received: u32,
        body: u32,
        now: u64,
    ) -> u32 {
        let before = received;
        let mut piece = [0u8; UPLOAD_PIECE];
        for _ in 0..UPLOAD_READS {
            let wanted = (body - received).min(UPLOAD_PIECE as u32) as usize;
            let n = server.read(id, &mut piece[..wanted]);
            if n == 0 {
                break;
            }
            received += n as u32;
            let _ = self.phone.w().text.extend_from_slice(&piece[..n]);
        }
        if received > before
            && let Some(session) = self.phone.session.as_mut()
        {
            session.last_request_ms = now;
        }
        received
    }

    fn delete_workout(&mut self, request: &Request, bulk: &mut impl ReadWrite) {
        let id = request.id;
        match self.clear_today(bulk) {
            Ok(true) => {
                log::info!(target: "phone", "VANA_PHONE workout_deleted");
                self.reply(id, 204, None);
            }
            Ok(false) => self.reply(id, 404, Some(r#"{"error":"workout"}"#)),
            Err(error) => {
                log::warn!(target: "phone", "VANA_PHONE workout_not_deleted error={error:?}");
                self.reply(id, 503, Some(r#"{"error":"storage"}"#));
            }
        }
    }

    fn progress_activities(&mut self, server: &mut impl Server) {
        let Job::Activities {
            id,
            mut sent,
            mut first,
        } = self.phone.w().job
        else {
            return;
        };
        if !self.send_text(server, id) {
            return;
        }
        let card = self.card_log();
        // Merge both journals newest first: each journal's rides are in
        // recording order, and the later start goes first. Undated rides
        // sort as oldest; on a tie the bulk ride goes first.
        loop {
            let heads: [Option<Activity>; 2] = core::array::from_fn(|medium| {
                self.phone.w().indexes[medium]
                    .rides()
                    .rev()
                    .nth(sent[medium])
                    .copied()
            });
            let Some(medium) = newer(heads.map(|ride| ride.map(|r| r.start_utc_ms))) else {
                break;
            };
            let Some(ride) = heads[medium] else { break };
            if self.phone.w().gone(MEDIA[medium], &ride, card) {
                sent[medium] += 1;
                continue;
            }
            let unsaved = self.sync.protects(MEDIA[medium], ride.ride_id);
            let json = Self::activity_json(MEDIA[medium], &ride, first, unsaved);
            if server.room() < json.len() {
                self.phone.w().job = Job::Activities { id, sent, first };
                return;
            }
            server.write(id, json.as_bytes());
            first = false;
            sent[medium] += 1;
        }
        if server.room() < 2 {
            self.phone.w().job = Job::Activities { id, sent, first };
            return;
        }
        server.write(id, b"]}");
        server.finish(id);
        self.phone.w().job = Job::Idle;
    }

    fn progress_fit(
        &mut self,
        server: &mut impl Server,
        store: &mut impl RideStorage,
        bulk: &mut impl ReadWrite,
    ) {
        let Job::Fit { id, job } = core::mem::replace(&mut self.phone.w().job, Job::Idle) else {
            return;
        };
        let mut job = job;
        let limit = self.ride.recorder(job.medium).next_slot();
        let mut slot = Slot::default();
        let mut budget = READS_PER_STEP;
        match &mut job.phase {
            FitPhase::Sizing { export, counter } => {
                let mut ended = false;
                while budget > 0 && job.next_slot < limit {
                    budget -= 1;
                    match self
                        .ride
                        .read_slot(job.medium, store, bulk, job.next_slot, &mut slot)
                    {
                        Read::Slot => {}
                        Read::Invalid => slot.0.fill(0),
                        Read::Failed => return self.reply(id, 503, Some(r#"{"error":"storage"}"#)),
                    }
                    job.next_slot += 1;
                    if export.slot(&slot, counter) == Flow::End {
                        ended = true;
                        break;
                    }
                }
                if !ended && job.next_slot < limit {
                    self.phone.w().job = Job::Fit { id, job };
                    return;
                }
                let plan = export.clone().finish(counter);
                let clock = match fit::clock_for(&plan, job.start_utc_ms) {
                    Ok(clock) => clock,
                    Err(refusal) => {
                        return self.reply(
                            id,
                            422,
                            Some(match refusal {
                                Refusal::NoClock => r#"{"error":"no_clock","detail":"this ride has no time; add ?start=<unix seconds>"}"#,
                                Refusal::Empty => r#"{"error":"empty"}"#,
                                Refusal::BadClock => r#"{"error":"bad_clock"}"#,
                            }),
                        );
                    }
                };
                // Nothing was written yet, so the whole buffer is free.
                if !self.fit_head(server, id, &plan, &job.name, job.receipt) {
                    return self.reply(id, 503, Some(r#"{"error":"busy"}"#));
                }
                let mut out = Out {
                    server,
                    id,
                    short: false,
                };
                let export = Export::start(
                    job.ride_id,
                    job.rider,
                    &self.product,
                    Some(&plan),
                    clock,
                    &mut out,
                );
                job.phase = FitPhase::Writing { export };
                job.next_slot = job.start_slot;
                self.phone.w().job = Job::Fit { id, job };
            }
            FitPhase::Writing { export } => {
                let mut ended = false;
                while budget > 0
                    && job.next_slot < limit
                    && server.room() >= fit::MAX_SLOT_OUTPUT.max(fit::MAX_FINISH_OUTPUT)
                {
                    budget -= 1;
                    match self
                        .ride
                        .read_slot(job.medium, store, bulk, job.next_slot, &mut slot)
                    {
                        Read::Slot => {}
                        Read::Invalid => slot.0.fill(0),
                        // A truncated body: the length tells the client.
                        Read::Failed => return server.finish(id),
                    }
                    job.next_slot += 1;
                    let mut out = Out {
                        server,
                        id,
                        short: false,
                    };
                    let flow = export.slot(&slot, &mut out);
                    if out.short {
                        return server.finish(id);
                    }
                    if flow == Flow::End {
                        ended = true;
                        break;
                    }
                }
                if (ended || job.next_slot >= limit) && server.room() >= fit::MAX_FINISH_OUTPUT {
                    let mut out = Out {
                        server,
                        id,
                        short: false,
                    };
                    let written = export.clone().finish(&mut out);
                    server.finish(id);
                    let log = self.card_log().log();
                    match (job.receipt, job.medium, log) {
                        (Some(receipt), Medium::Internal, _) => {
                            self.sync.exported(job.ride_id, receipt, written.crc);
                        }
                        (Some(receipt), Medium::Bulk, Some(log)) => {
                            self.sync.exported_card(CardExport {
                                log,
                                start_slot: job.start_slot,
                                id: job.ride_id,
                                receipt,
                                crc: written.crc,
                            });
                        }
                        _ => {}
                    }
                    if let Some(session) = self.phone.session.as_mut() {
                        session.status.downloads += 1;
                    }
                    log::info!(target: "phone", "VANA_PHONE fit ride={} sent", job.ride_id);
                    return;
                }
                self.phone.w().job = Job::Fit { id, job };
            }
        }
    }

    /// Queue the FIT response head, with the export's receipt if it has
    /// one; false when the transport lacks room.
    fn fit_head(
        &self,
        server: &mut impl Server,
        id: u32,
        plan: &Plan,
        name: &str,
        receipt: Option<u32>,
    ) -> bool {
        let mut disposition = heapless::String::<80>::new();
        let _ = write!(disposition, "attachment; filename=\"{name}\"");
        let mut head = Head::new(200)
            .header("Content-Type", "application/vnd.ant.fit")
            .header("Content-Disposition", disposition.as_str())
            .header("Cache-Control", "no-store");
        if let Some(receipt) = receipt {
            head = head.header("X-Receipt", receipt);
        }
        let Some(head) = head.length(plan.size as usize).finish() else {
            return false;
        };
        if server.room() < head.bytes().len() + fit::MAX_START_OUTPUT {
            return false;
        }
        server.write(id, head.bytes()) == head.bytes().len()
    }
}

/// Which journal's next ride (internal, bulk) the list sends: the later
/// start. Undated rides sort as oldest; on a tie the bulk ride goes first.
fn newer(heads: [Option<Option<u64>>; 2]) -> Option<usize> {
    let key = |head: Option<Option<u64>>| head.map(|start| start.unwrap_or(0));
    match (key(heads[0]), key(heads[1])) {
        (None, None) => None,
        (Some(_), None) => Some(0),
        (None, Some(_)) => Some(1),
        (Some(internal), Some(bulk)) => Some(usize::from(bulk >= internal)),
    }
}

enum Readiness {
    Ready(usize),
    Pending,
    Never,
}

/// The page's Clear rides, as `/api/status` names it.
#[derive(Clone, Copy)]
enum Clear {
    /// LOSE n UNSAVED RIDES? is on the device.
    Asking,
    Clearing,
    Cleared,
    /// The rider kept the rides with BACK.
    Kept,
    Failed,
}

impl core::fmt::Display for Clear {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let name = match self {
            Self::Asking => "asking",
            Self::Clearing => "clearing",
            Self::Cleared => "cleared",
            Self::Kept => "kept",
            Self::Failed => "failed",
        };
        write!(f, "\"{name}\"")
    }
}

/// `null` or the value, for JSON.
struct Maybe<T>(Option<T>);

impl<T: core::fmt::Display> core::fmt::Display for Maybe<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match &self.0 {
            Some(value) => value.fmt(f),
            None => f.write_str("null"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_names_and_dates() {
        assert_eq!(parse_id("i12-3"), Some((Medium::Internal, 12, 3)));
        assert_eq!(parse_id("b0-1"), Some((Medium::Bulk, 0, 1)));
        assert_eq!(parse_id("x0-1"), None);
        assert_eq!(parse_id("i12"), None);
        assert_eq!(
            file_name(7, Some(1_792_249_200_000)).as_str(),
            "vana-2026-10-17-1500-ride7.fit"
        );
        assert_eq!(file_name(7, None).as_str(), "vana-ride7.fit");
    }

    #[test]
    fn the_list_merges_journals_newest_first() {
        assert_eq!(newer([None, None]), None);
        assert_eq!(newer([Some(Some(5)), None]), Some(0));
        assert_eq!(newer([None, Some(None)]), Some(1));
        assert_eq!(newer([Some(Some(5)), Some(Some(9))]), Some(1));
        assert_eq!(newer([Some(Some(9)), Some(Some(5))]), Some(0));
        assert_eq!(
            newer([Some(None), Some(Some(5))]),
            Some(1),
            "undated is oldest"
        );
        assert_eq!(newer([Some(Some(5)), Some(Some(5))]), Some(1));
    }
}
