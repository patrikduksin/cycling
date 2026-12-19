//! The phone's starred Strava segments: `/api/segments` on a runtime with
//! room for them, against a formatted card.
use super::phone::{BOND, Upload};
use super::*;
use device_api::server::{Listen, Method, PhoneLink};
use firmware_services::checksum::crc32;
use std::boxed::Box;
use std::string::String;

fn attach_segments(runtime: &mut Runtime) {
    let room = Box::leak(Box::new(crate::app::SegmentRoom::new()));
    let work = crate::app::SegmentWork::new(room);
    runtime.attach_segments(Box::leak(Box::new(work)));
}

fn keeper() -> Upload {
    let mut phone = Upload::new();
    attach_segments(&mut phone.runtime);
    phone
}

/// A climb north of Santiago of `points` fixes 10 m apart, rising 6%.
fn climb_gpx(points: usize, east_m: f64) -> String {
    let mut gpx = String::from("<?xml version=\"1.0\"?>\n<gpx version=\"1.1\"><trk><trkseg>\n");
    for i in 0..points {
        let north = i as f64 * 10.0;
        let (lat, lon) = (-33.45 + north / 111_195.0, -70.66 + east_m / 92_700.0);
        gpx.push_str(&std::format!(
            "<trkpt lat=\"{lat:.7}\" lon=\"{lon:.7}\"><ele>{:.1}</ele></trkpt>\n",
            800.0 + north * 0.06
        ));
    }
    gpx.push_str("</trkseg></trk></gpx>\n");
    gpx
}

impl Upload {
    fn put_segment(&mut self, id: &str, query: &str, gpx: &str) -> (u16, String) {
        let path = std::format!("/api/segments/{id}");
        self.request(Method::Put, &path, query, gpx.as_bytes(), 97)
    }

    fn segments(&mut self) -> String {
        self.request(Method::Get, "/api/segments", "", b"", 1).1
    }

    fn console(&mut self, words: &str) -> (&'static str, String) {
        let mut out = String::new();
        let now = self.now;
        let reply = self
            .runtime
            .command(words, &mut self.journal, &mut self.files, now, &mut out);
        (reply, out)
    }
}

#[test]
fn the_phone_keeps_lists_replaces_and_deletes_segments() {
    let mut phone = keeper();
    assert_eq!(
        phone.segments(),
        r#"{"store":"kept","max":100,"segments":[]}"#
    );
    let gpx = climb_gpx(422, 0.0);
    let (status, body) = phone.put_segment("123456", "name=Alto+las%20Palmas&pr_ms=1122000", &gpx);
    assert_eq!(status, 201, "{body}");
    let crc = std::format!("{:08x}", crc32(gpx.as_bytes()));
    assert!(
        body.starts_with(r#"{"id":"123456","name":"ALTO LAS PALMAS","distance_m":42"#),
        "{body}"
    );
    assert!(
        body.ends_with(&std::format!(r#","pr_ms":1122000,"crc":"{crc}"}}"#)),
        "{body}"
    );
    let other = climb_gpx(100, 500.0);
    let (status, body) = phone.put_segment("18446744073709551615", "", &other);
    assert_eq!(status, 201, "{body}");
    assert!(
        body.contains(r#""name":"SEGMENT 1844674407370955""#),
        "{body}"
    );
    assert!(body.contains(r#""pr_ms":null"#), "{body}");
    let listed = phone.segments();
    assert!(
        listed.starts_with(r#"{"store":"kept","max":100,"segments":[{"id":"123456""#),
        "{listed}"
    );
    assert!(
        listed.contains(r#"},{"id":"18446744073709551615""#),
        "{listed}"
    );
    let mut index = Box::new(vana_domain::kept::segments::Index::new());
    vana_domain::kept::segments::read(&mut phone.files, &mut index).unwrap();
    assert_eq!(index.entries().len(), 2);
    assert_eq!(index.entries()[0].summary.pr_ms(), Some(1_122_000));

    // The same id again replaces it.
    let (status, body) = phone.put_segment("123456", "name=renamed", &gpx);
    assert_eq!(status, 201, "{body}");
    assert!(
        body.contains(r#""name":"RENAMED""#) && body.contains(r#""pr_ms":null"#),
        "{body}"
    );
    let listed = phone.segments();
    assert_eq!(listed.matches(r#""id":"#).count(), 2, "{listed}");

    let (status, _) = phone.request(Method::Delete, "/api/segments/123456", "", b"", 1);
    assert_eq!(status, 204);
    let (status, body) = phone.request(Method::Delete, "/api/segments/123456", "", b"", 1);
    assert_eq!((status, body.as_str()), (404, r#"{"error":"segment"}"#));
    let listed = phone.segments();
    assert!(
        !listed.contains("123456") && listed.contains("18446744073709551615"),
        "{listed}"
    );

    // Read back after a restart, and reported on the terminal.
    let mut restarted = keeper();
    restarted.files = phone.files.clone();
    restarted.runtime.service_segments(&mut restarted.files, 0);
    assert_eq!(restarted.runtime.segments().unwrap().entries().len(), 1);
    let (reply, out) = restarted.console("SEGMENT");
    assert_eq!(reply, "OK");
    assert_eq!(out, "store=kept segments=1 state=idle");
    assert_eq!(restarted.console("SEGMENT ACCEPT").0, "STATE");
    assert_eq!(restarted.console("SEGMENT DISCARD").0, "STATE");
    assert_eq!(restarted.console("SEGMENT START").0, "INVALID");
}

#[test]
fn a_bad_segment_request_is_refused_and_keeps_nothing() {
    let mut phone = keeper();
    let gpx = climb_gpx(50, 0.0);
    for (id, query) in [
        ("abc", ""),
        ("0", ""),
        ("7", "pr_ms=soon"),
        ("7", "pr_ms=4294967295"),
    ] {
        let (status, body) = phone.put_segment(id, query, &gpx);
        assert_eq!(
            (status, body.as_str()),
            (400, r#"{"error":"query"}"#),
            "{id}?{query}"
        );
    }
    assert_eq!(phone.put_segment("7", "", "").0, 400);
    let one_point = climb_gpx(1, 0.0);
    let (status, body) = phone.put_segment("7", "", &one_point);
    assert_eq!(status, 422, "{body}");
    let (status, _) = phone.request(Method::Get, "/api/segments/7", "", b"", 1);
    assert_eq!(status, 405);
    assert!(phone.segments().ends_with(r#""segments":[]}"#));

    // Without a formatted card none is kept.
    let mut phone = keeper();
    phone.files = vana_domain::testing::Region::default();
    let (status, body) = phone.put_segment("7", "", &gpx);
    assert_eq!(status, 503, "{body}");
    assert!(body.contains(r#""error":"unavailable""#), "{body}");
    assert_eq!(
        phone.segments(),
        r#"{"store":"unavailable","max":100,"segments":[]}"#
    );
}

#[test]
fn a_hundred_segments_fill_the_store_and_a_new_id_is_refused() {
    let mut phone = keeper();
    let gpx = climb_gpx(30, 0.0);
    for id in 1..=100_u32 {
        let (status, body) = phone.put_segment(&std::format!("{id}"), "name=s", &gpx);
        assert_eq!(status, 201, "{id}: {body}");
    }
    let (status, body) = phone.put_segment("101", "", &gpx);
    assert_eq!(
        (status, body.as_str()),
        (409, r#"{"error":"segments_full","max":100}"#)
    );
    let (status, body) = phone.put_segment("50", "name=again", &climb_gpx(40, 9.0));
    assert_eq!(status, 201, "{body}");
    let listed = phone.segments();
    assert_eq!(listed.matches(r#""id":"#).count(), 100);
    assert!(listed.contains(r#"{"id":"50","name":"AGAIN""#), "{listed}");
}

#[test]
fn a_segment_sent_while_a_ride_records_waits_for_it() {
    let mut phone = keeper();
    phone.runtime.close_phone();
    phone.step();
    phone.runtime.hold_bond(Some(BOND));
    phone.transport.link = PhoneLink::Connected;
    phone.step();
    assert_eq!(phone.transport.listening, Listen::Bluetooth);
    let start = phone.now;
    phone
        .runtime
        .navigation
        .go(crate::app::navigation::To::Page(
            crate::screens::workout::Page::Ride,
        ));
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
    let (status, body) = phone.put_segment("7", "", &climb_gpx(50, 0.0));
    assert_eq!((status, body.as_str()), (503, r#"{"error":"ride"}"#));
    assert!(phone.runtime.segments().unwrap().entries().is_empty());
}
