//! The phone session through `serve_phone`, with an in-memory transport.
use super::*;
use crate::app::navigation::To;
use crate::screens::sheet::PhoneRow;
use device_api::server::{
    AccessPoint, AccessPointConfig, AccessPointState, Bond, Listen, Method, PhoneLink, Reach,
    Request, Server,
};
use std::string::String;
use vana_domain::ride::zones::{TrainingProfile, lthr_from_age};
use vana_domain::sensors::ant::device_type::HEART_RATE;
use vana_domain::workout::model::Name;
use vana_domain::workout::today;

const HEART_72: [u8; 8] = [0, 0, 0, 0, 0, 0, 1, 72];
/// Like the device's exchange buffer.
const ROOM: usize = 4096;

/// One request at a time; the test drains what VANA wrote after each step.
/// It hands VANA its request whatever VANA listens to by then, so VANA's own
/// checks of where a request came from are what the tests see.
#[derive(Default)]
pub(super) struct Transport {
    pub(super) listening: Listen,
    pub(super) link: PhoneLink,
    pub(super) request: Option<Request>,
    /// The body still to be read, and the most each `read` hands over.
    body: Vec<u8>,
    piece: usize,
    pub(super) pending: Vec<u8>,
    pub(super) finished: bool,
    next_id: u32,
    /// Requests handed to the device's own trace downloads.
    pub(super) handed: Vec<u32>,
    /// The device keeps no traces to serve.
    pub(super) no_traces: bool,
    /// The sync revision VANA last announced.
    pub(super) revision: Option<u32>,
    /// A ride held what the phone pulls, as VANA last announced.
    pub(super) held: bool,
    pub(super) bond: Option<device_api::server::Bond>,
}

impl Transport {
    pub(super) fn ask(&mut self, method: Method, path: &str, query: &str, session: &str) {
        self.next_id += 1;
        let mut request = Request::new(method);
        request.id = self.next_id;
        request.path.push_str(path).unwrap();
        request.query.push_str(query).unwrap();
        request.session.push_str(session).unwrap();
        // Claimed from what VANA listens to now, as the device does.
        request.via = match self.listening {
            Listen::Bluetooth => device_api::server::Transport::Bluetooth,
            Listen::Off | Listen::Network => device_api::server::Transport::Network,
        };
        self.request = Some(request);
        self.body.clear();
        self.pending.clear();
        self.finished = false;
    }

    pub(super) fn upload(
        &mut self,
        method: Method,
        path: &str,
        session: &str,
        body: &[u8],
        piece: usize,
    ) {
        self.ask(method, path, "", session);
        if let Some(request) = self.request.as_mut() {
            request.body = body.len() as u32;
        }
        self.body = body.to_vec();
        self.piece = piece.max(1);
    }
}

impl Server for Transport {
    fn listen(&mut self, on: Listen) {
        self.listening = on;
    }
    fn link(&mut self) -> PhoneLink {
        self.link
    }
    fn announce(&mut self, revision: u32, held: bool) {
        self.revision = Some(revision);
        self.held = held;
    }
    fn read(&mut self, id: u32, out: &mut [u8]) -> usize {
        if self.finished || self.request.as_ref().is_none_or(|r| r.id != id) {
            return 0;
        }
        let n = out.len().min(self.piece).min(self.body.len());
        out[..n].copy_from_slice(&self.body[..n]);
        self.body.drain(..n);
        n
    }
    fn request(&self) -> Option<Request> {
        self.request.clone().filter(|_| !self.finished)
    }
    fn room(&self) -> usize {
        // The test drains between steps, so room is the whole buffer less
        // this step's writes.
        ROOM.saturating_sub(self.pending.len() % ROOM)
    }
    fn write(&mut self, id: u32, bytes: &[u8]) -> usize {
        if self.finished || self.request.as_ref().is_none_or(|r| r.id != id) {
            return 0;
        }
        let n = bytes.len().min(self.room());
        self.pending.extend_from_slice(&bytes[..n]);
        n
    }
    fn finish(&mut self, id: u32) {
        if self.request.as_ref().is_some_and(|r| r.id == id) {
            self.finished = true;
        }
    }
    fn bond(&mut self) -> Option<device_api::server::Bond> {
        self.bond.take()
    }
    fn answer_traces(&mut self, id: u32) -> bool {
        if self.no_traces {
            return false;
        }
        self.handed.push(id);
        true
    }
}

#[derive(Default)]
pub(super) struct Radio2 {
    started: Option<AccessPointConfig>,
    clients: u8,
    stops: u32,
    word: u32,
}

impl AccessPoint for Radio2 {
    fn start(&mut self, config: AccessPointConfig) -> Result<(), device_api::observation::Error> {
        self.started = Some(config);
        Ok(())
    }
    fn stop(&mut self) -> Result<(), device_api::observation::Error> {
        self.started = None;
        self.stops += 1;
        Ok(())
    }
    fn state(&self) -> AccessPointState {
        if self.started.is_some() {
            AccessPointState::Up {
                clients: self.clients,
            }
        } else {
            AccessPointState::Off
        }
    }
    fn reach(&self) -> Reach {
        Reach {
            access_point: self.started.map(|_| [192, 168, 4, 1]),
            station: Some([10, 0, 0, 7]),
        }
    }
    fn entropy(&mut self) -> u32 {
        self.word = self
            .word
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        self.word
    }
}

/// A runtime with one saved ride of about nine seconds in its journal.
pub(super) fn saved_ride(journal: &mut Journal) -> (Runtime, super::Radio, u64) {
    let mut radio = super::Radio::new();
    let mut runtime = ready_runtime(journal, &mut radio);
    radio.connected(HEART_RATE, 0);
    let now = ride_and_save(&mut runtime, journal, &mut radio, 1000);
    (runtime, radio, now)
}

/// Ride about nine seconds from `start` with the heart rate strap `radio`
/// holds and save the ride, as the rider does; when it is saved.
pub(super) fn ride_and_save(
    runtime: &mut Runtime,
    journal: &mut Journal,
    radio: &mut super::Radio,
    start: u64,
) -> u64 {
    runtime
        .navigation
        .go(To::Page(crate::screens::workout::Page::Ride));
    runtime.input_received(press(Role::Act), start, start, radio);
    let mut now = start;
    while now < start + 9000 {
        radio.data(HEART_RATE, HEART_72, now);
        tick(runtime, journal, radio, now);
        now += 250;
    }
    finish_ride(runtime, journal, radio, now)
}

pub(super) struct Phone<'a> {
    pub(super) runtime: &'a mut Runtime,
    pub(super) journal: &'a mut Journal,
    pub(super) transport: Transport,
    pub(super) radio: Radio2,
    pub(super) now: u64,
}

impl Phone<'_> {
    pub(super) fn step(&mut self) {
        self.now += 20;
        self.runtime.serve_phone(
            &mut self.transport,
            &mut self.radio,
            self.journal,
            &mut MustNotWrite,
            self.now,
        );
    }

    /// The whole response: head and body.
    pub(super) fn get(
        &mut self,
        method: Method,
        path: &str,
        query: &str,
        session: &str,
    ) -> (String, Vec<u8>) {
        self.transport.ask(method, path, query, session);
        let mut response = Vec::new();
        for _ in 0..2000 {
            self.step();
            response.append(&mut self.transport.pending);
            if self.transport.finished {
                let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                let body = response.split_off(split);
                return (String::from_utf8(response).unwrap(), body);
            }
        }
        panic!("{path} never finished");
    }

    pub(super) fn token(&self) -> String {
        String::from(self.runtime.phone_status().unwrap().token.text())
    }
}

pub(super) fn attach(runtime: &mut Runtime) {
    runtime.attach_phone(std::boxed::Box::leak(
        std::boxed::Box::new(PhoneWork::new()),
    ));
}

pub(super) fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
}

#[test]
fn a_phone_on_home_wifi_lists_and_downloads_a_ride() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    attach(&mut runtime);
    runtime.open_phone(PhoneMode::Home);
    let mut phone = Phone {
        runtime: &mut runtime,
        journal: &mut journal,
        transport: Transport::default(),
        radio: Radio2::default(),
        now,
    };
    phone.step();
    let status = phone.runtime.phone_status().unwrap();
    assert_eq!(status.address, Some([10, 0, 0, 7]));
    assert_eq!(phone.transport.listening, Listen::Network);
    assert!(phone.radio.started.is_none(), "home mode keeps the station");
    let token = phone.token();
    assert_eq!(token.len(), 16);
    assert!(status.url().unwrap().ends_with(&token));

    let (head, _) = phone.get(Method::Get, "/api/activities", "", "wrong");
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");

    let (head, page) = phone.get(Method::Get, "/", &std::format!("t={token}"), &token);
    assert!(head.starts_with("HTTP/1.1 200"));
    assert_eq!(header(&head, "Content-Encoding"), Some("gzip"));
    assert!(header(&head, "Set-Cookie").unwrap().contains(&token));
    assert_eq!(page[..2], [0x1f, 0x8b]);

    // Indexing runs while serving; the list fills in.
    let mut listed = String::new();
    for _ in 0..50 {
        let (_, body) = phone.get(Method::Get, "/api/activities", "", &token);
        listed = String::from_utf8(body).unwrap();
        if listed.contains(r#""indexing":false"#) {
            break;
        }
    }
    assert!(listed.contains(r#""indexing":false"#), "{listed}");
    let at = listed.find(r#""id":""#).expect(&listed) + 6;
    let id = &listed[at..at + listed[at..].find('"').unwrap()];
    assert!(id.starts_with('i'), "{id}");
    assert!(listed.contains(r#""heart":true"#), "{listed}");

    let path = std::format!("/api/activities/{id}.fit");
    let (head, _) = phone.get(Method::Get, &path, "", &token);
    assert!(
        head.starts_with("HTTP/1.1 422"),
        "no clock without ?start: {head}"
    );

    let (head, fit) = phone.get(Method::Get, &path, "start=1792249200", &token);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(
        header(&head, "X-Receipt"),
        None,
        "durable rides need no receipt"
    );
    let length: usize = header(&head, "Content-Length").unwrap().parse().unwrap();
    assert_eq!(fit.len(), length);
    assert!(
        header(&head, "Content-Disposition")
            .unwrap()
            .contains("vana-2026-10-17-1500")
    );
    assert_eq!(&fit[8..12], b".FIT");
    let crc = firmware_services::fit::crc16(0, &fit[..fit.len() - 2]);
    assert_eq!(crc.to_le_bytes(), fit[fit.len() - 2..]);
    assert_eq!(phone.runtime.phone_status().unwrap().downloads, 1);

    let (head, _) = phone.get(Method::Delete, &path, "", &token);
    assert!(head.starts_with("HTTP/1.1 405"), "{head}");

    let (head, _) = phone.get(Method::Post, "/api/close", "", &token);
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    phone.step();
    assert!(phone.runtime.phone_status().is_none());
    assert_eq!(phone.runtime.phone_closed(), Some(PhoneClosed::Rider));
    assert_eq!(phone.transport.listening, Listen::Off);
}

#[test]
fn the_phone_sets_the_device_clock() {
    let mut journal = Journal::erased();
    let mut radio = super::Radio::new();
    let mut runtime = ready_runtime(&mut journal, &mut radio);
    attach(&mut runtime);
    runtime.open_phone(PhoneMode::Home);
    let mut phone = Phone {
        runtime: &mut runtime,
        journal: &mut journal,
        transport: Transport::default(),
        radio: Radio2::default(),
        now: 1_000,
    };
    phone.step();
    let token = phone.token();
    let (head, _) = phone.get(Method::Put, "/api/time", "unix_ms=1793521800250", "stale");
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    for query in [
        "unix_ms=soon",
        "unix_ms=18446744073709551615",
        "unix_ms=1700000000000",
    ] {
        let (head, _) = phone.get(Method::Put, "/api/time", query, &token);
        assert!(head.starts_with("HTTP/1.1 400"), "{query}: {head}");
    }
    assert_eq!(phone.runtime.take_clock_set(), None);
    let (head, _) = phone.get(Method::Put, "/api/time", "unix_ms=1793521800250", &token);
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    let set = phone
        .runtime
        .take_clock_set()
        .expect("the device clock is offered a time");
    assert_eq!(set.source, firmware_services::network_time::Source::Set);
    assert_eq!(set.unix_ms, 1_793_521_800_250);
    assert!(set.uptime_ms <= phone.now, "true when the request arrived");
}

#[test]
fn the_access_point_runs_for_the_session_and_stops_after_idle() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    attach(&mut runtime);
    runtime.open_phone(PhoneMode::AccessPoint);
    let mut phone = Phone {
        runtime: &mut runtime,
        journal: &mut journal,
        transport: Transport::default(),
        radio: Radio2::default(),
        now,
    };
    phone.step();
    let config = phone.radio.started.expect("access point started");
    let status = phone.runtime.phone_status().unwrap();
    assert!(config.ssid.text().starts_with("VANA-"));
    assert_eq!(config.password.text().len(), 12);
    assert_eq!(config.password, status.password);
    phone.step();
    let status = phone.runtime.phone_status().unwrap();
    assert_eq!(status.address, Some([192, 168, 4, 1]));
    assert_eq!(
        status.join_text().as_str(),
        std::format!(
            "WIFI:T:WPA;S:{};P:{};;",
            config.ssid.text(),
            config.password.text()
        )
    );
    assert!(status.url().unwrap().starts_with("http://192.168.4.1/?t="));

    phone.now += crate::app::phone::IDLE_MS + 1;
    phone.step();
    assert_eq!(phone.runtime.phone_closed(), Some(PhoneClosed::Idle));
    phone.step();
    assert_eq!(phone.radio.stops, 1);
    assert!(phone.radio.started.is_none());

    // A new session has new secrets.
    phone.runtime.open_phone(PhoneMode::AccessPoint);
    phone.step();
    assert_ne!(phone.radio.started.unwrap().password, config.password);
}

#[test]
fn a_session_opened_while_the_journal_scans_lists_its_rides() {
    let mut journal = Journal::erased();
    let _ = saved_ride(&mut journal);
    // A restart: the journal is scanned again before rides can be read.
    let mut runtime = booted(Profile::HeartRate);
    attach(&mut runtime);
    runtime.open_phone(PhoneMode::Home);
    let mut radio = super::Radio::new();
    let mut phone = Phone {
        runtime: &mut runtime,
        journal: &mut journal,
        transport: Transport::default(),
        radio: Radio2::default(),
        now: 0,
    };
    for _ in 0..5 {
        phone.step();
    }
    assert_eq!(
        phone.runtime.ride.internal().status(),
        vana_domain::ride::log::Status::Scanning
    );
    let token = phone.token();
    let (_, body) = phone.get(Method::Get, "/api/activities", "", &token);
    assert!(
        String::from_utf8(body)
            .unwrap()
            .contains(r#""indexing":true"#),
        "still waiting for the scan"
    );
    for _ in 0..SECTORS {
        tick(phone.runtime, phone.journal, &mut radio, phone.now);
    }
    let mut listed = String::new();
    for _ in 0..50 {
        let (_, body) = phone.get(Method::Get, "/api/activities", "", &token);
        listed = String::from_utf8(body).unwrap();
        if listed.contains(r#""indexing":false"#) {
            break;
        }
    }
    assert!(listed.contains(r#""ride":"#), "{listed}");
}

#[test]
fn a_session_does_not_open_during_a_ride() {
    let mut journal = Journal::erased();
    let mut radio = super::Radio::new();
    let mut runtime = ready_runtime(&mut journal, &mut radio);
    runtime
        .navigation
        .go(To::Page(crate::screens::workout::Page::Ride));
    runtime.input_received(press(Role::Act), 1000, 1000, &mut radio);
    for step in 0..8 {
        tick(&mut runtime, &mut journal, &mut radio, 1000 + step * 250);
    }
    assert!(runtime.recorder_busy());
    attach(&mut runtime);
    runtime.open_phone(PhoneMode::AccessPoint);
    let mut access_point = Radio2::default();
    runtime.serve_phone(
        &mut Transport::default(),
        &mut access_point,
        &mut journal,
        &mut MustNotWrite,
        4000,
    );
    assert!(runtime.phone_status().is_none());
    assert_eq!(runtime.phone_closed(), Some(PhoneClosed::Ride));
    assert!(access_point.started.is_none());
}

/// A phone session with a memory card whose FILES store is formatted, and
/// room for a course.
pub(super) struct Upload {
    pub(super) runtime: Runtime,
    pub(super) journal: Journal,
    transport: Transport,
    radio: Radio2,
    pub(super) files: vana_domain::testing::Region,
    /// The sensors of the ride it saved, for a ride to start.
    pub(super) sensors: super::Radio,
    pub(super) now: u64,
}

impl Upload {
    pub(super) fn new() -> Self {
        let mut journal = Journal::erased();
        let (mut runtime, sensors, now) = saved_ride(&mut journal);
        attach(&mut runtime);
        attach_course_room(&mut runtime);
        runtime.open_phone(PhoneMode::Home);
        let mut upload = Self {
            runtime,
            journal,
            transport: Transport::default(),
            radio: Radio2::default(),
            files: vana_domain::testing::formatted(),
            sensors,
            now,
        };
        upload.step();
        upload
    }

    pub(super) fn step(&mut self) {
        self.now += 20;
        self.runtime.serve_phone(
            &mut self.transport,
            &mut self.radio,
            &mut self.journal,
            &mut self.files,
            self.now,
        );
    }

    /// The Wi-Fi session's token; none over Bluetooth.
    fn token(&self) -> String {
        self.runtime
            .phone_status()
            .map_or(String::new(), |status| String::from(status.token.text()))
    }

    /// Send `body` in reads of at most `piece` bytes: the status and the
    /// response body.
    pub(super) fn send(&mut self, method: Method, body: &[u8], piece: usize) -> (u16, String) {
        self.request(method, "/api/course", "", body, piece)
    }

    pub(super) fn request(
        &mut self,
        method: Method,
        path: &str,
        query: &str,
        body: &[u8],
        piece: usize,
    ) -> (u16, String) {
        self.begin(method, path, query, body, piece);
        self.answer()
    }

    /// Start sending a request, as `request` does, without serving it.
    pub(super) fn begin(
        &mut self,
        method: Method,
        path: &str,
        query: &str,
        body: &[u8],
        piece: usize,
    ) {
        let token = self.token();
        self.transport.upload(method, path, &token, body, piece);
        if let Some(request) = self.transport.request.as_mut() {
            request.query.push_str(query).unwrap();
        }
    }

    /// Serve the request in flight to its end: the status and the response
    /// body.
    pub(super) fn answer(&mut self) -> (u16, String) {
        let mut response = Vec::new();
        for _ in 0..200_000 {
            self.step();
            response.append(&mut self.transport.pending);
            if self.transport.finished {
                let text = String::from_utf8(response).unwrap();
                let status = text[9..12].parse().unwrap();
                let (_, body) = text.split_once("\r\n\r\n").unwrap();
                return (status, String::from(body));
            }
        }
        panic!("the upload never finished");
    }

    fn course(&mut self) -> String {
        self.send(Method::Get, b"", 1).1
    }

    /// Points of the course in memory.
    pub(super) fn points(&self) -> Vec<vana_domain::ride::course::Point> {
        self.runtime
            .course()
            .map_or(Vec::new(), |course| course.points().to_vec())
    }

    /// The files of the library's active course on the card.
    fn active_files(&mut self) -> Option<vana_domain::kept::course::Files> {
        let library = vana_domain::kept::library::read(&mut self.files).unwrap();
        library.active().map(|entry| entry.files)
    }

    /// Points of the active course, read as a restart would.
    fn stored(&mut self) -> Vec<vana_domain::ride::course::Point> {
        let mut course = std::boxed::Box::new(vana_domain::ride::course::Course::empty());
        if let Some(files) = self.active_files() {
            vana_domain::kept::course::load(&mut self.files, files, &mut course).unwrap();
        }
        course.points().to_vec()
    }

    /// The turns stored beside the active course, if its own.
    fn stored_turns(&mut self) -> Option<usize> {
        use vana_domain::kept::course::{load, load_turns};
        use vana_domain::ride::course;
        let files = self.active_files()?;
        let mut course = std::boxed::Box::new(course::Course::empty());
        load(&mut self.files, files, &mut course).unwrap();
        let mut turns = std::vec![crate::app::Turn::default(); crate::app::COURSE_TURNS];
        let found = load_turns(&mut self.files, files, course::key(&course), &mut turns).unwrap();
        found.map(|found| found.count)
    }

    /// `GET /api/courses`.
    fn courses(&mut self) -> String {
        self.request(Method::Get, "/api/courses", "", b"", 1).1
    }
}

fn attach_course_room(runtime: &mut Runtime) {
    use std::boxed::Box;
    let crumbs = Vec::leak(std::vec![crate::app::Crumb::default(); 64]);
    let line = Vec::leak(std::vec![crate::app::Crumb::default(); crate::app::COURSE_POINTS]);
    let turns = Vec::leak(std::vec![crate::app::Turn::default(); crate::app::COURSE_TURNS]);
    let map = Box::leak(Box::new(crate::app::MapFrame::default()));
    let course = Box::leak(Box::new(vana_domain::ride::course::Course::empty()));
    let finder = Box::leak(Box::new(crate::app::CourseFinder::new()));
    let track = crate::app::RideTrack::new(crumbs, line, turns, map, course, finder);
    runtime.attach_track(Box::leak(Box::new(track)));
}

/// A GPX loop of `points` fixes, about 10 m apart, about Santiago.
pub(super) fn loop_gpx(name: &str, points: usize) -> String {
    let mut gpx = std::format!(
        "<?xml version=\"1.0\"?>\n<gpx version=\"1.1\"><trk><name>{name}</name><trkseg>\n"
    );
    for i in 0..points {
        let turn = i as f64 / points as f64 * core::f64::consts::TAU;
        let (lat, lon) = (-33.45 + 0.004 * turn.sin(), -70.66 + 0.005 * turn.cos());
        gpx.push_str(&std::format!(
            "<trkpt lat=\"{lat:.7}\" lon=\"{lon:.7}\"><ele>530</ele></trkpt>\n"
        ));
    }
    gpx.push_str("</trkseg></trk></gpx>\n");
    gpx
}

#[test]
fn a_phone_loads_a_course_that_is_kept_on_the_card() {
    let mut phone = Upload::new();
    assert!(phone.course().contains(r#""loaded":false"#));
    let gpx = loop_gpx("Cerro loop", 300);
    let (status, body) = phone.send(Method::Put, gpx.as_bytes(), 97);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""name":"CERRO LOOP""#), "{body}");
    assert!(body.contains(r#""points":300"#), "{body}");
    let points = phone.points();
    assert_eq!(points.len(), 300);
    assert_eq!(phone.stored(), points, "the card keeps what memory holds");
    assert_eq!(
        phone.stored_turns(),
        Some(0),
        "its turns beside it: none on a loop"
    );
    let listed = phone.course();
    assert!(
        listed.contains(r#""store":"kept","loaded":true"#),
        "{listed}"
    );

    // After a restart the course is read back from the card.
    let mut runtime = booted(vana_domain::sensors::ble_profile::Profile::HeartRate);
    attach_course_room(&mut runtime);
    runtime.service_course(&mut phone.files, 0);
    let restarted = runtime.course().unwrap().points().to_vec();
    assert_eq!(restarted, points);
}

/// A course whose turns the upload cannot trust leaves no turns file, not
/// the last course's: placed, it is scanned for them.
#[test]
fn a_course_whose_turns_overflow_the_finder_keeps_no_turns_file() {
    let mut phone = Upload::new();
    let gpx = loop_gpx("First", 50);
    assert_eq!(phone.send(Method::Put, gpx.as_bytes(), 512).0, 200);
    assert_eq!(phone.stored_turns(), Some(0));
    // North 400 m, round a spot a few metres across for a long stop, then
    // east: more than the finder's ring holds.
    let (lat, lon) = (-33.45f64, -70.66f64);
    let at = |east: f64, north: f64| {
        let lat_at = lat + north / 111_195.0;
        (lat_at, lon + east / (111_195.0 * lat.to_radians().cos()))
    };
    let mut points: Vec<(f64, f64)> = (0..=80).map(|k| at(0.0, k as f64 * 5.0)).collect();
    let spots = [(0.0, 400.0), (4.0, 397.0), (-4.0, 397.0)];
    let stop = 4 * vana_domain::ride::course::stored::RING;
    points.extend((0..stop).map(|k| at(spots[k % 3].0, spots[k % 3].1)));
    points.extend((1..=80).map(|k| at(k as f64 * 5.0, 400.0)));
    let mut file = String::from("<gpx><trk><name>Stop</name><trkseg>");
    for (lat, lon) in points {
        file.push_str(&std::format!("<trkpt lat=\"{lat:.7}\" lon=\"{lon:.7}\"/>"));
    }
    file.push_str("</trkseg></trk></gpx>");
    assert_eq!(phone.send(Method::Put, file.as_bytes(), 512).0, 200);
    assert_eq!(phone.stored_turns(), None);
}

#[test]
fn a_file_that_is_not_a_course_leaves_the_stored_one() {
    let mut phone = Upload::new();
    let gpx = loop_gpx("First", 50);
    assert_eq!(phone.send(Method::Put, gpx.as_bytes(), 512).0, 200);
    let first = phone.stored();
    let off_earth = gpx.replacen("lat=\"-33.", "lat=\"-93.", 1);
    let bad = [
        (off_earth.as_str(), 422, "coordinates"),
        ("<gpx><wpt lat=\"1\" lon=\"1\"/></gpx>", 422, "no_route"),
        ("", 400, "empty"),
    ];
    for (body, want, error) in bad {
        let (status, reply) = phone.send(Method::Put, body.as_bytes(), 64);
        assert_eq!(status, want, "{reply}");
        assert!(reply.contains(error), "{reply}");
        // The course in memory is read back from the card.
        phone.runtime.service_course(&mut phone.files, phone.now);
        assert_eq!(phone.points(), first);
        assert_eq!(phone.stored(), first);
    }
    // An upload cut off by the phone leaves the stored course too.
    let token = phone.token();
    let second = loop_gpx("Second", 400);
    phone
        .transport
        .upload(Method::Put, "/api/course", &token, second.as_bytes(), 300);
    for _ in 0..5 {
        phone.step();
    }
    phone.transport.ask(Method::Get, "/api/status", "", &token);
    for _ in 0..20 {
        phone.step();
    }
    phone.runtime.service_course(&mut phone.files, phone.now);
    assert_eq!(phone.points(), first);
}

#[test]
fn the_phone_clears_the_course_from_memory_and_the_card() {
    let mut phone = Upload::new();
    let gpx = loop_gpx("Gone", 40);
    assert_eq!(phone.send(Method::Put, gpx.as_bytes(), 200).0, 200);
    assert_eq!(phone.stored_turns(), Some(0));
    assert_eq!(phone.send(Method::Delete, b"", 1).0, 204);
    assert!(phone.points().is_empty());
    assert!(phone.stored().is_empty());
    assert_eq!(phone.stored_turns(), None);
    assert!(phone.course().contains(r#""loaded":false"#));
    // Clearing again is no error.
    assert_eq!(phone.send(Method::Delete, b"", 1).0, 204);
}

#[test]
fn without_a_formatted_card_no_course_is_kept() {
    let mut phone = Upload::new();
    phone.files = vana_domain::testing::Region::default();
    let gpx = loop_gpx("Nowhere", 40);
    let (status, body) = phone.send(Method::Put, gpx.as_bytes(), 512);
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("unavailable"), "{body}");
    phone.runtime.service_course(&mut phone.files, phone.now);
    assert!(phone.points().is_empty());
}

/// Where `needle` first is in `text`, which must hold it.
fn at(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("{needle} not in {text}"))
}

#[test]
fn the_phone_keeps_a_library_of_up_to_five_courses() {
    let mut phone = Upload::new();
    assert_eq!(phone.courses(), r#"{"store":"kept","max":5,"courses":[]}"#);
    // A file that names no course takes the upload's name.
    let unnamed = loop_gpx("", 50);
    let (status, body) = phone.request(
        Method::Put,
        "/api/courses",
        "name=Morning+ride%21%20%C3%A9",
        unnamed.as_bytes(),
        97,
    );
    assert_eq!(status, 201, "{body}");
    assert!(
        body.starts_with(r#"{"id":1,"name":"MORNING RIDE","distance_m":"#),
        "{body}"
    );
    assert!(
        body.ends_with(
            r#","ascent_m":0,"source":"gpx","active":false,"start_lat":-33.4500000,"start_lon":-70.6550000}"#
        ),
        "{body}"
    );
    assert!(phone.points().is_empty(), "added, not loaded");
    // The file's own name wins; a source is kept.
    for (k, source) in ["gpx", "strava-route", "strava-segment", "gpx"]
        .iter()
        .enumerate()
    {
        let gpx = loop_gpx(&std::format!("Loop {k}"), 40 + k);
        let query = std::format!("name=ignored&source={source}");
        let (status, body) =
            phone.request(Method::Put, "/api/courses", &query, gpx.as_bytes(), 512);
        assert_eq!(status, 201, "{body}");
        assert!(
            body.contains(&std::format!(r#""name":"LOOP {k}""#)),
            "{body}"
        );
        assert!(
            body.contains(&std::format!(r#""source":"{source}""#)),
            "{body}"
        );
    }
    let listed = phone.courses();
    assert_eq!(listed.matches(r#""id":"#).count(), 5, "{listed}");

    // A sixth is refused until the phone says which to replace.
    let sixth = loop_gpx("Sixth", 60);
    let (status, body) = phone.request(Method::Put, "/api/courses", "", sixth.as_bytes(), 512);
    assert_eq!(
        (status, body.as_str()),
        (409, r#"{"error":"library_full","max":5}"#)
    );
    assert_eq!(phone.courses(), listed, "a refusal changes nothing");
    let (status, body) = phone.request(
        Method::Put,
        "/api/courses",
        "replace=99",
        sixth.as_bytes(),
        512,
    );
    assert_eq!((status, body.as_str()), (404, r#"{"error":"course"}"#));
    for query in ["source=strava", "replace=two"] {
        let (status, _) = phone.request(Method::Put, "/api/courses", query, sixth.as_bytes(), 512);
        assert_eq!(status, 400, "{query}");
    }
    let (status, body) = phone.request(
        Method::Put,
        "/api/courses",
        "replace=2",
        sixth.as_bytes(),
        512,
    );
    assert_eq!(status, 201, "{body}");
    assert!(body.starts_with(r#"{"id":6,"name":"SIXTH""#), "{body}");
    let listed = phone.courses();
    assert!(at(&listed, r#""id":1,"#) < at(&listed, r#""id":6,"#));
    assert!(at(&listed, r#""id":6,"#) < at(&listed, r#""id":3,"#));
    assert!(!listed.contains(r#""id":2,"#), "{listed}");

    // Deleting by id.
    let delete = |phone: &mut Upload, path: &str| phone.request(Method::Delete, path, "", b"", 1);
    assert_eq!(delete(&mut phone, "/api/courses/3").0, 204);
    assert_eq!(
        delete(&mut phone, "/api/courses/3"),
        (404, String::from(r#"{"error":"course"}"#))
    );
    assert_eq!(delete(&mut phone, "/api/courses/three").0, 404);
    assert_eq!(phone.courses().matches(r#""id":"#).count(), 4);
    assert_eq!(
        phone.request(Method::Get, "/api/courses/1", "", b"", 1).0,
        405
    );
}

/// The device's own page loads one course: it joins the library as the
/// active course, in place of the active one when the library is full.
#[test]
fn the_device_page_course_is_the_active_one_in_the_library() {
    let mut phone = Upload::new();
    let first = loop_gpx("Page", 50);
    let (status, body) = phone.send(Method::Put, first.as_bytes(), 512);
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains(r#""loaded":true,"id":1,"name":"PAGE""#),
        "{body}"
    );
    let page_points = phone.points();
    assert_eq!(page_points.len(), 50);
    assert!(phone.courses().contains(r#""name":"PAGE","distance_m""#));
    assert!(phone.courses().contains(r#""active":true"#));
    for k in 0..4 {
        let gpx = loop_gpx(&std::format!("Phone {k}"), 30 + k);
        assert_eq!(
            phone
                .request(Method::Put, "/api/courses", "", gpx.as_bytes(), 512)
                .0,
            201
        );
    }
    assert_eq!(
        phone.points(),
        page_points,
        "the active course stays loaded"
    );

    // Full: the page's next course replaces the active one.
    let second = loop_gpx("Second page", 70);
    let (status, body) = phone.send(Method::Put, second.as_bytes(), 512);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""id":6,"name":"SECOND PAGE""#), "{body}");
    assert_eq!(phone.points().len(), 70);
    assert_eq!(phone.stored(), phone.points());
    let listed = phone.courses();
    assert_eq!(listed.matches(r#""id":"#).count(), 5, "{listed}");
    assert!(!listed.contains(r#""name":"PAGE""#), "{listed}");

    // Clearing on the page removes the active course from the library.
    assert_eq!(phone.send(Method::Delete, b"", 1).0, 204);
    assert!(phone.points().is_empty());
    assert!(phone.course().contains(r#""loaded":false"#));
    let listed = phone.courses();
    assert_eq!(listed.matches(r#""id":"#).count(), 4, "{listed}");
    assert!(!listed.contains(r#""active":true"#), "{listed}");

    // Full with none active: the oldest goes.
    let gpx = loop_gpx("Fifth", 33);
    assert_eq!(
        phone
            .request(Method::Put, "/api/courses", "", gpx.as_bytes(), 512)
            .0,
        201
    );
    let (status, _) = phone.send(Method::Put, first.as_bytes(), 512);
    assert_eq!(status, 200);
    let listed = phone.courses();
    assert!(!listed.contains(r#""name":"PHONE 0""#), "{listed}");
    assert!(listed.contains(r#""name":"PAGE""#), "{listed}");
}

/// What the device's ROUTES page will do: select a kept course, which is
/// then the course loaded and followed, and survives a restart.
#[test]
fn selecting_a_kept_course_loads_it() {
    let mut phone = Upload::new();
    for (name, points) in [("One", 40), ("Two", 60)] {
        let gpx = loop_gpx(name, points);
        assert_eq!(
            phone
                .request(Method::Put, "/api/courses", "", gpx.as_bytes(), 512)
                .0,
            201
        );
    }
    phone.runtime.service_course(&mut phone.files, phone.now);
    assert!(phone.points().is_empty());
    let mut out = String::new();
    let now = phone.now;
    let reply = phone.runtime.command(
        "COURSE SELECT 2",
        &mut phone.journal,
        &mut phone.files,
        now,
        &mut out,
    );
    assert_eq!(reply, "ACCEPTED");
    assert_eq!(phone.points().len(), 60);
    let mut out = String::new();
    let reply = phone.runtime.command(
        "COURSE",
        &mut phone.journal,
        &mut phone.files,
        now,
        &mut out,
    );
    assert_eq!(reply, "OK");
    assert!(out.starts_with("store=kept active=2 courses=1:1:"), "{out}");
    assert!(out.ends_with(":0:gpx:TWO"), "{out}");
    let mut out = String::new();
    for (words, want) in [
        ("COURSE SELECT 9", "INVALID"),
        ("COURSE SELECT x", "INVALID"),
    ] {
        let reply =
            phone
                .runtime
                .command(words, &mut phone.journal, &mut phone.files, now, &mut out);
        assert_eq!(reply, want, "{words}");
    }

    // After a restart the selected course is read back.
    let mut runtime = booted(vana_domain::sensors::ble_profile::Profile::HeartRate);
    attach_course_room(&mut runtime);
    runtime.service_course(&mut phone.files, 0);
    assert_eq!(runtime.course().unwrap().points().len(), 60);
    assert_eq!(runtime.courses().unwrap().active().unwrap().id, 2);

    phone
        .runtime
        .select_course(&mut phone.files, None, now)
        .unwrap();
    assert!(phone.points().is_empty());
    assert!(phone.course().contains(r#""loaded":false"#));
}

/// A course VANA kept before the library is listed and loaded as it was.
#[test]
fn the_course_kept_before_the_library_is_listed_and_loaded() {
    use vana_domain::kept::course::{Files, save};
    let mut phone = Upload::new();
    let mut gpx = vana_domain::ride::course::gpx::Gpx::new();
    let mut old = std::boxed::Box::new(vana_domain::ride::course::Course::empty());
    gpx.start(&mut old, &mut ());
    gpx.feed(loop_gpx("Kept before", 80).as_bytes(), &mut old, &mut ());
    gpx.finish(&mut old, &mut ()).unwrap();
    save(&mut phone.files, Files::LEGACY, &old).unwrap();
    let mut runtime = booted(vana_domain::sensors::ble_profile::Profile::HeartRate);
    attach_course_room(&mut runtime);
    runtime.service_course(&mut phone.files, 0);
    assert_eq!(runtime.course().unwrap().points(), old.points());
    let listed = phone.courses();
    assert!(
        listed.contains(r#""id":1,"name":"KEPT BEFORE","#),
        "{listed}"
    );
    assert!(listed.contains(r#""active":true"#), "{listed}");
}

/// Hostile uploads: damaged GPX and random bytes, read in pieces of any
/// size. Nothing panics, every answer is a status the page knows, and memory
/// then holds exactly the stored course.
#[test]
fn hostile_uploads_never_panic_and_memory_matches_the_card() {
    use vana_domain::testing::Rng;
    let mut phone = Upload::new();
    let good = loop_gpx("Fuzz", 120).into_bytes();
    let (mut kept, mut refused) = (0, 0);
    for seed in 0..300 {
        let mut rng = Rng::new(seed);
        let mut body = match rng.below(3) {
            0 => rng.bytes(3_000),
            _ => {
                let mut bytes = good.clone();
                for _ in 0..rng.range(1, 4) {
                    bytes = rng.mutate(bytes);
                }
                bytes
            }
        };
        if body.is_empty() {
            body.push(b'<');
        }
        let piece = rng.range(1, 700) as usize;
        let (status, reply) = phone.send(Method::Put, &body, piece);
        match status {
            200 => kept += 1,
            422 => refused += 1,
            other => panic!("seed {seed}: {other} {reply}"),
        }
        phone.runtime.service_course(&mut phone.files, phone.now);
        assert_eq!(phone.points(), phone.stored(), "seed {seed}");
    }
    assert!(kept > 20 && refused > 50, "{kept} kept, {refused} refused");
}

/// A slow upload keeps the session open: body progress counts as activity,
/// even when the whole upload takes longer than the idle timeout.
/// A course upload under way when a ride starts stops at once: the ride
/// follows the stored course, not half of the upload still parsing.
#[test]
fn a_ride_that_starts_during_a_course_upload_refuses_it() {
    let mut phone = Upload::new();
    phone.runtime.close_phone();
    phone.step();
    phone.runtime.hold_bond(Some(BOND));
    phone.transport.link = PhoneLink::Connected;
    phone.step();
    assert_eq!(phone.transport.listening, Listen::Bluetooth);
    let stored = phone.points();
    let gpx = loop_gpx("Cerro loop", 300);
    phone.transport.upload(
        Method::Put,
        "/api/course",
        &phone.token(),
        gpx.as_bytes(),
        64,
    );
    for _ in 0..3 {
        phone.step();
    }
    assert!(!phone.transport.finished, "still uploading");
    let start = phone.now;
    phone
        .runtime
        .navigation
        .go(To::Page(crate::screens::workout::Page::Ride));
    phone
        .runtime
        .input_received(press(Role::Act), start, start, &mut phone.sensors);
    tick(
        &mut phone.runtime,
        &mut phone.journal,
        &mut phone.sensors,
        start,
    );
    assert!(phone.runtime.recorder_busy());
    let mut answer = Vec::new();
    for _ in 0..4 {
        phone.step();
        answer.append(&mut phone.transport.pending);
    }
    let answer = String::from_utf8(answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    for _ in 0..50 {
        phone.step();
        tick(
            &mut phone.runtime,
            &mut phone.journal,
            &mut phone.sensors,
            phone.now,
        );
    }
    assert_eq!(phone.points(), stored, "the stored course is back");
}

/// A course sent while a ride records is read to its end and refused, and
/// the course the ride follows stays in memory.
#[test]
fn a_course_sent_during_a_ride_is_refused_and_the_ride_keeps_its_course() {
    let mut phone = Upload::new();
    let first = loop_gpx("First", 50);
    assert_eq!(phone.send(Method::Put, first.as_bytes(), 512).0, 200);
    phone.runtime.close_phone();
    phone.step();
    phone.runtime.hold_bond(Some(BOND));
    phone.transport.link = PhoneLink::Connected;
    phone.step();
    let start = phone.now;
    phone
        .runtime
        .navigation
        .go(To::Page(crate::screens::workout::Page::Ride));
    phone
        .runtime
        .input_received(press(Role::Act), start, start, &mut phone.sensors);
    tick(
        &mut phone.runtime,
        &mut phone.journal,
        &mut phone.sensors,
        start,
    );
    assert!(phone.runtime.recorder_busy());
    let stored = phone.points();
    assert_eq!(stored.len(), 50);
    let second = loop_gpx("Second", 300);
    for path in ["/api/course", "/api/courses"] {
        let (status, body) = phone.request(Method::Put, path, "", second.as_bytes(), 64);
        assert_eq!(
            (status, body.as_str()),
            (503, r#"{"error":"ride"}"#),
            "{path}"
        );
        assert!(
            phone.transport.body.is_empty(),
            "{path}: the whole file was read"
        );
        assert_eq!(phone.points(), stored, "{path}: the ride's course stays");
    }
}

#[test]
fn a_slow_upload_is_not_an_idle_session() {
    let mut phone = Upload::new();
    let gpx = loop_gpx("Slow", 300);
    let token = phone.token();
    phone
        .transport
        .upload(Method::Put, "/api/course", &token, gpx.as_bytes(), 64);
    let mut response = Vec::new();
    let mut minutes = 0;
    while !phone.transport.finished {
        // A minute between service steps: about 512 bytes a minute.
        phone.now += 60_000;
        minutes += 1;
        phone.step();
        response.append(&mut phone.transport.pending);
        assert!(
            phone.runtime.phone_status().is_some(),
            "closed after {minutes} min"
        );
    }
    assert!(minutes > 15, "{minutes} min");
    assert!(
        String::from_utf8(response)
            .unwrap()
            .starts_with("HTTP/1.1 200")
    );
}

fn workout_bytes(name: &str, minutes: u16) -> Vec<u8> {
    use vana_domain::workout::model::{Intensity, Length, Name, Step, Target, Workout};
    let steps = [
        Step::new(
            Intensity::Warmup,
            Length::Time(minutes * 60),
            Target::Ftp { low: 50, high: 65 },
        ),
        Step::new(
            Intensity::Work,
            Length::Time(minutes * 60),
            Target::Ftp { low: 88, high: 94 },
        ),
    ];
    let mut workout = Workout::new("", &steps, &[], None);
    workout.name = Name::new(name);
    vana_domain::workout::codec::encode(&workout).to_vec()
}

impl Upload {
    fn put_workout(&mut self, bytes: &[u8], piece: usize) -> (u16, String) {
        self.request(Method::Put, "/api/workouts", "", bytes, piece)
    }

    /// The files under `workouts/`, each of which must decode.
    fn stored_workouts(&mut self) -> Vec<String> {
        let mut sector = [0; 512];
        let mut store = firmware_services::volume::open(
            &mut self.files,
            &firmware_services::volume::FILES,
            &mut sector,
        )
        .unwrap();
        let dir = firmware_services::files::mount(&mut store, &mut sector).unwrap();
        let mut entries = Vec::new();
        dir.list(&mut store, &mut sector, |entry| {
            if entry.name.as_str().starts_with("workouts/") {
                entries.push(*entry);
            }
        })
        .unwrap();
        let mut names = Vec::new();
        for entry in entries {
            let mut bytes = std::vec![0; entry.length as usize];
            dir.read(&mut store, &entry, 0, &mut bytes, &mut sector)
                .unwrap();
            assert_eq!(
                firmware_services::checksum::crc32(&bytes),
                entry.crc,
                "{}",
                entry.name.as_str()
            );
            vana_domain::workout::codec::decode(&bytes)
                .unwrap_or_else(|e| panic!("{} holds {e:?}", entry.name.as_str()));
            names.push(String::from(entry.name.as_str()));
        }
        names
    }
}

#[test]
fn a_phone_uploads_replaces_and_deletes_todays_workout() {
    let mut phone = Upload::new();
    let (status, body) = phone.request(Method::Get, "/api/workouts", "", b"", 1);
    assert_eq!(
        (status, body.as_str()),
        (200, r#"{"store":"ok","workout":null}"#)
    );
    let bytes = workout_bytes("Over \"Unders\"", 10);
    let (status, body) = phone.put_workout(&bytes, 37);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        r#"{"store":"ok","workout":{"name":"OVER \"UNDERS\"","minutes":20,"steps":2}}"#
    );
    assert_eq!(phone.stored_workouts(), [today::FILE]);
    let name = |phone: &Upload| phone.runtime.training.today.map(|w| w.name);
    assert_eq!(name(&phone), Some(Name::new("OVER \"UNDERS\"")));
    let (status, body) = phone.put_workout(&workout_bytes("Tempo", 20), 512);
    assert!(status == 200 && body.contains("TEMPO"), "{body}");
    assert_eq!(phone.stored_workouts(), [today::FILE]);
    assert_eq!(name(&phone), Some(Name::new("TEMPO")));
    let (status, _) = phone.request(Method::Delete, "/api/workouts", "", b"", 1);
    assert_eq!(status, 204);
    assert!(phone.stored_workouts().is_empty());
    assert_eq!(name(&phone), None);
    let (status, _) = phone.request(Method::Delete, "/api/workouts", "", b"", 1);
    assert_eq!(status, 404, "gone already");
}

/// A name that needs the most escaping still fits its response whole.
#[test]
fn a_worst_case_name_is_whole() {
    let mut phone = Upload::new();
    let name = "\"".repeat(20);
    assert_eq!(phone.put_workout(&workout_bytes(&name, 10), 512).0, 200);
    let (status, body) = phone.request(Method::Get, "/api/workouts", "", b"", 1);
    assert_eq!(status, 200);
    assert!(body.contains(&"\\\"".repeat(20)), "{body}");
    assert!(body.ends_with("}}"), "{body}");
}

/// A file a host left that the device cannot read says why, and an upload
/// replaces it.
#[test]
fn an_unreadable_file_reports_and_an_upload_replaces_it() {
    let mut phone = Upload::new();
    vana_domain::testing::put(&mut phone.files, today::FILE, b"not a workout");
    let (_, body) = phone.request(Method::Get, "/api/workouts", "", b"", 1);
    assert_eq!(body, r#"{"store":"decode","workout":null}"#);
    assert_eq!(phone.put_workout(&workout_bytes("Set", 10), 512).0, 200);
    assert_eq!(phone.stored_workouts(), [today::FILE]);
}

#[test]
fn a_workout_the_card_cannot_keep_says_why_and_stores_nothing() {
    let mut phone = Upload::new();
    let good = workout_bytes("Good", 10);
    assert_eq!(phone.put_workout(&good, 512).0, 200);
    let kept = phone.stored_workouts();
    let mut wrong_crc = good.clone();
    wrong_crc[7] ^= 1;
    let mut text = good.clone();
    text[0] = b'X';
    let cases: [(&[u8], u16, &str); 5] = [
        (b"", 400, "empty"),
        (b"{\"name\":\"JSON is not the file\"}", 422, "format"),
        (&wrong_crc, 422, "damaged"),
        (&text, 422, "format"),
        (&good[..good.len() - 1], 422, "damaged"),
    ];
    for (body, want, error) in cases {
        let (status, reply) = phone.put_workout(body, 100);
        assert_eq!(status, want, "{reply}");
        assert!(reply.contains(error), "{reply}");
        assert_eq!(phone.stored_workouts(), kept);
    }
    // More than any workout holds is read to its end and refused.
    let (status, reply) = phone.put_workout(&std::vec![7; 3000], 700);
    assert_eq!(
        (status, reply.contains("too_large")),
        (413, true),
        "{reply}"
    );
    // A blank name is no name.
    let (status, _) = phone.put_workout(&workout_bytes("   ", 10), 512);
    assert_eq!(status, 422);
    assert_eq!(phone.stored_workouts(), kept);
    phone.files = vana_domain::testing::Region::default();
    let (status, reply) = phone.put_workout(&good, 512);
    assert_eq!(
        (status, reply.contains("unavailable")),
        (503, true),
        "{reply}"
    );
}

/// Hostile uploads: damaged workouts (half with their CRC made right again,
/// so the checks behind it run) and random bytes, in pieces of any size.
/// Nothing panics, every answer is a status the page knows, and the one file
/// under `workouts/` is a whole valid workout, the one the device holds.
#[test]
fn hostile_workout_uploads_never_panic_and_leave_only_valid_files() {
    use firmware_services::checksum::crc32;
    use vana_domain::testing::Rng;
    let mut phone = Upload::new();
    let good = workout_bytes("Fuzz", 12);
    let (mut kept, mut refused) = (0, 0);
    for seed in 0..400 {
        let mut rng = Rng::new(seed);
        let mut body = match rng.below(4) {
            0 => rng.bytes(700),
            _ => {
                let mut bytes = good.clone();
                for _ in 0..rng.range(1, 4) {
                    bytes = rng.mutate(bytes);
                }
                if rng.below(2) == 0 && bytes.len() > 8 {
                    let end = bytes.len() - 4;
                    let crc = crc32(&bytes[..end]).to_le_bytes();
                    bytes[end..].copy_from_slice(&crc);
                }
                bytes
            }
        };
        if body.is_empty() {
            body.push(b'V');
        }
        let piece = rng.range(1, 600) as usize;
        let (status, reply) = phone.put_workout(&body, piece);
        match status {
            200 => kept += 1,
            400 | 409 | 413 | 422 => refused += 1,
            other => panic!("seed {seed}: {other} {reply}"),
        }
        assert!(phone.stored_workouts().len() <= 1, "seed {seed}");
        assert_eq!(
            phone.runtime.training.today.is_some(),
            !phone.stored_workouts().is_empty(),
            "seed {seed}"
        );
    }
    assert!(kept >= 1 && refused > 200, "{kept} kept, {refused} refused");
}

/// Holding MOVE on the map stops following the course, whether or not a
/// frame has drawn the map since it opened.
#[test]
fn holding_move_on_a_map_just_opened_stops_following() {
    use crate::screens::ride::RidePage;
    use crate::screens::workout::Page;
    for drawn in [true, false] {
        let mut journal = Journal::erased();
        let mut radio = super::Radio::new();
        let mut runtime = ready_runtime(&mut journal, &mut radio);
        attach_course_room(&mut runtime);
        runtime.track.as_deref_mut().unwrap().follow_a_course();
        runtime.navigation.go(To::Page(Page::Ride));
        let before = runtime.ride_pages().preceding(RidePage::Map);
        runtime.navigation.go(To::RidePage(before));
        runtime.compose(false, 1_000);
        runtime.next_ride_page();
        assert_eq!(runtime.navigation.ride_page(), RidePage::Map);
        if drawn {
            runtime.compose(false, 1_900);
        }
        for now in (2_000..=3_600).step_by(200) {
            runtime.input_received(press(Role::Move), now, now, &mut radio);
        }
        assert_eq!(runtime.navigation.ride_page(), RidePage::Map);
        assert!(!runtime.following(), "still following, map drawn: {drawn}");
    }
}

const BOND: Bond = Bond([0x5a; Bond::BYTES]);

/// A paired `runtime` serving its phone over Bluetooth, with no session;
/// the phone's link is advertising, as read from the second pass.
pub(super) fn over_bluetooth<'a>(
    runtime: &'a mut Runtime,
    journal: &'a mut Journal,
    now: u64,
) -> Phone<'a> {
    attach(runtime);
    runtime.hold_bond(Some(BOND));
    let mut phone = Phone {
        runtime,
        journal,
        transport: Transport {
            link: PhoneLink::Advertising,
            ..Transport::default()
        },
        radio: Radio2::default(),
        now,
    };
    phone.step();
    phone.step();
    phone
}

#[test]
fn the_iphone_app_reads_over_bluetooth_without_a_session() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    assert_eq!(phone.runtime.phone_status(), None, "no session");
    assert_eq!(phone.transport.listening, Listen::Bluetooth);
    assert!(phone.radio.started.is_none(), "no access point");
    assert!(
        !phone.runtime.phone.busy(),
        "waiting for the phone is quiet"
    );

    phone.transport.link = PhoneLink::Connected;
    let (head, body) = phone.get(Method::Get, "/api/status", "", "");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let body = String::from_utf8(body).unwrap();
    assert!(body.contains(r#""mode":"bluetooth""#), "{body}");
    assert!(
        !phone.runtime.phone.busy(),
        "a connected phone between requests is quiet"
    );
    let listed = list_activities(&mut phone);
    assert!(listed.contains(r#""heart":true"#), "{listed}");
    let (head, body) = phone.get(Method::Get, "/api/workouts", "", "");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(String::from_utf8(body).unwrap().contains(r#""workout":"#));
}

/// The activity list, once indexing is done.
fn list_activities(phone: &mut Phone<'_>) -> String {
    for _ in 0..50 {
        let (head, body) = phone.get(Method::Get, "/api/activities", "", "");
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let listed = String::from_utf8(body).unwrap();
        if listed.contains(r#""indexing":false"#) {
            return listed;
        }
    }
    panic!("indexing never ended");
}

#[test]
fn an_unpaired_device_never_serves_bluetooth() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    attach(&mut runtime);
    let mut phone = Phone {
        runtime: &mut runtime,
        journal: &mut journal,
        transport: Transport::default(),
        radio: Radio2::default(),
        now,
    };
    for _ in 0..100 {
        phone.step();
    }
    assert_eq!(phone.runtime.phone_status(), None);
    assert_eq!(phone.transport.listening, Listen::Off);
    assert_eq!(phone.transport.revision, None, "no phone to tell");
}

#[test]
fn a_bonded_device_serves_bluetooth_and_announces_the_revision() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    attach(&mut runtime);
    runtime.hold_bond(Some(BOND));
    let mut phone = Phone {
        runtime: &mut runtime,
        journal: &mut journal,
        transport: Transport::default(),
        radio: Radio2::default(),
        now,
    };
    phone.transport.link = PhoneLink::Connected;
    phone.step();
    assert_eq!(phone.runtime.phone_status(), None, "no Wi-Fi session");
    assert_eq!(phone.transport.listening, Listen::Bluetooth);
    assert!(
        phone.transport.revision.is_some(),
        "the phone hears the revision"
    );
}

#[test]
fn bluetooth_takes_every_write() {
    let mut phone = Upload::new();
    phone.runtime.close_phone();
    phone.step();
    phone.runtime.hold_bond(Some(BOND));
    phone.transport.link = PhoneLink::Connected;
    phone.step();
    assert_eq!(phone.transport.listening, Listen::Bluetooth);
    let (status, body) = phone.put_workout(&workout_bytes("Tempo", 20), 64);
    assert!(status == 200 && body.contains("TEMPO"), "{body}");
    assert_eq!(phone.stored_workouts(), [today::FILE]);
    let (status, _) = phone.request(Method::Put, "/api/time", "unix_ms=1793521800250", b"", 64);
    assert_eq!(status, 204);
    assert!(phone.runtime.take_clock_set().is_some());
    let (status, _) = phone.request(Method::Delete, "/api/workouts", "", b"", 1);
    assert_eq!(status, 204);
}

/// The link is the driver's: VANA serves it whatever the link does, and a
/// quiet phone is never cut.
#[test]
fn bluetooth_is_served_while_paired_whatever_the_link_does() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    for link in [
        PhoneLink::Connected,
        PhoneLink::Advertising,
        PhoneLink::Connected,
        PhoneLink::Failed,
        PhoneLink::Connected,
    ] {
        phone.transport.link = link;
        phone.step();
        assert_eq!(phone.transport.listening, Listen::Bluetooth, "{link:?}");
    }
    phone.now += crate::app::phone::IDLE_MS + 1;
    phone.step();
    assert_eq!(
        phone.transport.listening,
        Listen::Bluetooth,
        "a quiet phone is served"
    );
    assert_eq!(phone.runtime.phone_closed(), None);
    let mut reply = String::new();
    phone.runtime.write_bond(&mut reply).unwrap();
    assert_eq!(reply, " paired=yes link=connected");
}

#[test]
fn the_riders_network_session_takes_over_and_bluetooth_returns_after_it() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    phone.runtime.open_phone(PhoneMode::AccessPoint);
    phone.step();
    let status = phone.runtime.phone_status().unwrap();
    assert_eq!(status.mode, PhoneMode::AccessPoint);
    assert_eq!(phone.transport.listening, Listen::Network);
    phone.runtime.close_phone();
    phone.step();
    assert_eq!(phone.transport.listening, Listen::Bluetooth);
    assert_eq!(phone.radio.stops, 1, "the access point stops");
}

/// A request is the transport's it came over, whatever VANA listens to by
/// the pass it is answered: a tokenless Wi-Fi request claimed before the
/// rider's session closed is not the paired phone's.
#[test]
fn a_wifi_request_answered_as_its_session_closes_still_needs_the_token() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    phone.runtime.open_phone(PhoneMode::Home);
    phone.step();
    assert_eq!(phone.transport.listening, Listen::Network);
    phone
        .transport
        .ask(Method::Put, "/api/time", "unix_ms=1793521800250", "");
    phone.runtime.close_phone();
    phone.step();
    phone.step();
    assert!(
        !String::from_utf8_lossy(&phone.transport.pending).starts_with("HTTP/1.1 2"),
        "{}",
        String::from_utf8_lossy(&phone.transport.pending)
    );
    assert_eq!(phone.runtime.take_clock_set(), None, "the clock is not set");
}

#[test]
fn a_bluetooth_request_answered_as_a_session_opens_needs_no_token() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    phone
        .transport
        .ask(Method::Put, "/api/time", "unix_ms=1793521800250", "");
    phone.runtime.open_phone(PhoneMode::Home);
    phone.step();
    assert_eq!(phone.transport.listening, Listen::Network);
    let answer = String::from_utf8_lossy(&phone.transport.pending);
    assert!(!answer.starts_with("HTTP/1.1 401"), "{answer}");
}

#[test]
fn a_forgotten_bond_is_served_no_more() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    phone.transport.link = PhoneLink::Connected;
    phone.step();
    assert_eq!(phone.runtime.phone_row(), PhoneRow::Connected);
    assert!(
        !phone.runtime.phone().pairable,
        "bonded, the window is shut"
    );
    phone.runtime.hold_bond(None);
    phone.step();
    assert_eq!(
        phone.transport.listening,
        Listen::Off,
        "unpaired, nothing is served"
    );
    assert_eq!(phone.runtime.phone_row(), PhoneRow::NotPaired);
    assert!(phone.runtime.phone().pairable);
}

#[test]
fn the_phone_forgets_its_bond_over_bluetooth() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    phone.transport.link = PhoneLink::Connected;
    phone.step();
    let (head, _) = phone.get(Method::Delete, "/api/phone", "", "");
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    assert_eq!(
        phone.runtime.phone(),
        device_api::server::Phone {
            bond: None,
            pairable: true,
        }
    );
    let mut reply = String::new();
    phone.runtime.write_bond(&mut reply).unwrap();
    assert_eq!(reply, " paired=none link=connected");
}

#[test]
fn a_wifi_page_cannot_forget_the_phone() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    phone.runtime.open_phone(PhoneMode::Home);
    phone.step();
    assert_eq!(phone.transport.listening, Listen::Network);
    let token = phone.token();
    let (head, _) = phone.get(Method::Delete, "/api/phone", "", &token);
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    assert_eq!(phone.runtime.phone().bond, Some(BOND));
}

fn start_ride(phone: &mut Phone, radio: &mut Radio) {
    let start = phone.now + 1000;
    phone
        .runtime
        .navigation
        .go(To::Page(crate::screens::workout::Page::Ride));
    phone
        .runtime
        .input_received(press(Role::Act), start, start, radio);
    phone.now = start;
    for _ in 0..8 {
        phone.now += 250;
        radio.data(HEART_RATE, HEART_72, phone.now);
        tick(phone.runtime, phone.journal, radio, phone.now);
        phone.step();
    }
    assert!(phone.runtime.ride.recording());
}

#[test]
fn an_unpaired_device_opens_no_pairing_window_during_a_ride() {
    let mut journal = Journal::erased();
    let (mut runtime, mut radio, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    phone.runtime.hold_bond(None);
    assert!(
        phone.runtime.phone().pairable,
        "unpaired, the window is open"
    );
    start_ride(&mut phone, &mut radio);
    assert_eq!(
        phone.runtime.phone(),
        device_api::server::Phone {
            bond: None,
            pairable: false,
        },
        "no phone pairs, and no digits take over the ride"
    );
}

#[test]
fn the_saved_bond_is_handed_over_before_the_first_pass() {
    let mut runtime = booted(Profile::HeartRate);
    runtime.load_preferences(
        &firmware_shell::preferences::Settings {
            bond: Some(BOND),
            ..Default::default()
        },
        firmware_shell::preferences::Source::Current,
    );
    assert_eq!(
        runtime.phone(),
        device_api::server::Phone {
            bond: Some(BOND),
            pairable: false,
        }
    );
}

/// A ride keeps the phone's link and its service: the phone reads the
/// status, every other route asks it to come back, the device is told the
/// ride holds what the phone pulls, and after the ride the new ride is
/// listed under a new revision.
#[test]
fn a_ride_neither_ends_the_link_nor_the_bluetooth_service() {
    let mut journal = Journal::erased();
    let (mut runtime, mut radio, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    phone.transport.link = PhoneLink::Connected;
    let before = list_activities(&mut phone).matches(r#""ride":"#).count();
    let revision = phone.transport.revision.unwrap();
    assert!(!phone.transport.held);

    start_ride(&mut phone, &mut radio);
    assert_eq!(phone.transport.listening, Listen::Bluetooth);
    assert_eq!(phone.runtime.phone_closed(), None);
    assert_eq!(phone.runtime.phone_row(), PhoneRow::Connected);
    assert!(phone.transport.held, "no reminders during the ride");

    let (head, _) = phone.get(Method::Get, "/api/status", "", "");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    for (method, path) in [
        (Method::Get, "/api/activities"),
        (Method::Get, "/api/workouts"),
        (Method::Put, "/api/workouts"),
        (Method::Get, "/api/traces"),
    ] {
        let (head, body) = phone.get(method, path, "", "");
        assert!(head.starts_with("HTTP/1.1 503"), "{path}: {head}");
        assert_eq!(header(&head, "Retry-After"), Some("60"), "{path}");
        assert_eq!(body, br#"{"error":"ride"}"#, "{path}");
    }

    let (transport, now) = (std::mem::take(&mut phone.transport), phone.now);
    let saved = finish_ride(phone.runtime, phone.journal, &mut radio, now);
    phone.transport = transport;
    phone.now = saved;
    phone.step();
    assert_eq!(phone.transport.listening, Listen::Bluetooth);
    assert!(!phone.transport.held);
    assert_eq!(phone.transport.revision, Some(revision + 1));
    let after = list_activities(&mut phone).matches(r#""ride":"#).count();
    assert_eq!(after, before + 1, "the new ride is listed");
}

/// Stop and save the ride under way, as the rider does; when it is saved.
fn finish_ride(
    runtime: &mut Runtime,
    journal: &mut Journal,
    radio: &mut super::Radio,
    now: u64,
) -> u64 {
    runtime.input_received(press(Role::Act), now, now, radio);
    for step in 0..4 {
        tick(runtime, journal, radio, now + step * 50);
    }
    runtime.input_received(press(Role::Back), now + 400, now + 400, radio);
    runtime.input_received(press(Role::Act), now + 800, now + 800, radio);
    for step in 0..20 {
        tick(runtime, journal, radio, now + 800 + step * 100);
    }
    assert!(!runtime.recorder_busy());
    now + 3000
}

#[test]
fn the_phone_page_scripts_pass_their_tests() {
    let web = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    let run = std::process::Command::new("bun")
        .args(["test", "test"])
        .current_dir(&web)
        .output()
        .expect("bun runs the page's tests: enter the dev shell");
    assert!(
        run.status.success(),
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

/// `/api/profile`'s status and body.
fn profile(phone: &mut Phone<'_>, method: Method, query: &str) -> (u16, String) {
    let (head, body) = phone.get(method, "/api/profile", query, "");
    let status = head[9..12].parse().unwrap();
    (status, String::from_utf8(body).unwrap())
}

#[test]
fn the_phone_reads_and_sets_the_rider_s_profile_as_the_page_does() {
    let mut journal = Journal::erased();
    let mut radio = super::Radio::new();
    let mut runtime = ready_runtime(&mut journal, &mut radio);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, 1_000);
    phone.transport.link = PhoneLink::Connected;
    let unset = r#"{"age":null,"weight_kg":null,"ftp":215,"lthr":185,"max_hr":null}"#;
    assert_eq!(profile(&mut phone, Method::Get, ""), (200, unset.into()));

    let set = r#"{"age":41,"weight_kg":72,"ftp":280,"lthr":161,"max_hr":179}"#;
    let asked = "age=41&weight_kg=72&ftp=280";
    assert_eq!(profile(&mut phone, Method::Put, asked), (200, set.into()));
    assert_eq!(profile(&mut phone, Method::Get, ""), (200, set.into()));
    let rider = phone.runtime.preferences.options.rider;
    assert_eq!((rider.age_years(), rider.weight_kg()), (Some(41), Some(72)));
    assert_eq!(
        phone.runtime.preferences.profile,
        TrainingProfile::new(280, lthr_from_age(41)).unwrap()
    );

    let (status, body) = profile(&mut phone, Method::Post, "ftp=300");
    assert_eq!(status, 200);
    assert_eq!(body, set.replace("280", "300"), "the rest is kept");
}

#[test]
fn a_profile_value_out_of_range_changes_nothing() {
    let mut journal = Journal::erased();
    let mut radio = super::Radio::new();
    let mut runtime = ready_runtime(&mut journal, &mut radio);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, 1_000);
    phone.transport.link = PhoneLink::Connected;
    let (_, before) = profile(&mut phone, Method::Put, "age=41&weight_kg=72&ftp=280");
    for query in [
        "",
        "sex=m",
        "age=9",
        "age=100",
        "age=",
        "weight_kg=29",
        "weight_kg=201",
        "ftp=49",
        "ftp=601",
        "ftp=fast",
        "age=50&ftp=9000",
        "ftp=250&weight_kg=-1",
    ] {
        let refused = (400, String::from(r#"{"error":"profile"}"#));
        assert_eq!(profile(&mut phone, Method::Put, query), refused, "{query}");
    }
    assert_eq!(profile(&mut phone, Method::Get, ""), (200, before));
}
