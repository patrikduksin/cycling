//! `PUT /api/time`: the phone sets the clock and, with `offset_min`, the
//! zone the clock shows, kept as one offset all year until the next sync.
use super::phone::{Phone, over_bluetooth};
use super::presentation::Screen;
use super::*;
use crate::clock::Zone;
use crate::screens::home;
use device_api::server::{Method, PhoneLink};
use firmware_shell::preferences::Source;
use std::string::String;

/// 08:30 UTC on 1 November 2026: 5:30 in Santiago's summer, 3:30 at UTC-5.
const SET_MS: u64 = 1_793_521_800_250;

fn connected<'a>(runtime: &'a mut Runtime, journal: &'a mut Journal) -> Phone<'a> {
    let mut phone = over_bluetooth(runtime, journal, 1_000);
    phone.transport.link = PhoneLink::Connected;
    phone
}

/// The status and body of `PUT /api/time?<query>`.
fn put_time(phone: &mut Phone<'_>, query: &str) -> (String, String) {
    let (head, body) = phone.get(Method::Put, "/api/time", query, "");
    let status = String::from(head.lines().next().unwrap_or_default());
    (status, String::from_utf8(body).unwrap())
}

/// The save step once the preference edit settles. The shell keeps the
/// phone's bond, or the step would forget the phone.
fn save(phone: &mut Phone<'_>, screen: &mut Screen) {
    screen.shell.save_bond(phone.runtime.phone().bond);
    phone.now += 2_000;
    phone.runtime.save_preferences(&mut screen.shell, phone.now);
}

/// What Home's clock reads at `SET_MS` in the runtime's zone.
fn home_reads(runtime: &Runtime) -> String {
    let local = runtime.preferences.options.zone.local(SET_MS / 1000);
    String::from(home::time(Some(local)).as_str())
}

#[test]
fn the_phones_offset_sets_the_zone_home_reads() {
    let (mut journal, mut radio) = (Journal::erased(), Radio::new());
    let mut runtime = ready_runtime(&mut journal, &mut radio);
    assert_eq!(home_reads(&runtime), "5:30", "Santiago's summer by default");
    let mut phone = connected(&mut runtime, &mut journal);
    let (status, _) = put_time(
        &mut phone,
        &std::format!("unix_ms={SET_MS}&offset_min=-300"),
    );
    assert!(status.starts_with("HTTP/1.1 204"), "{status}");
    assert_eq!(phone.runtime.take_clock_set().unwrap().unix_ms, SET_MS);
    assert_eq!(phone.runtime.preferences.options.zone, Zone::utc(-5));
    assert_eq!(home_reads(phone.runtime), "3:30");
    let (status, _) = put_time(&mut phone, &std::format!("unix_ms={SET_MS}&offset_min=345"));
    assert!(status.starts_with("HTTP/1.1 204"), "{status}");
    assert_eq!(home_reads(phone.runtime), "2:15", "Nepal's quarter hour");
}

#[test]
fn the_same_offset_again_writes_nothing() {
    let (mut journal, mut radio) = (Journal::erased(), Radio::new());
    let mut runtime = ready_runtime(&mut journal, &mut radio);
    let mut screen = Screen::saving();
    let mut phone = connected(&mut runtime, &mut journal);
    let query = std::format!("unix_ms={SET_MS}&offset_min=-300");
    put_time(&mut phone, &query);
    assert!(phone.runtime.preferences.unsaved_edit().is_some());
    save(&mut phone, &mut screen);
    assert_eq!(
        phone.runtime.preferences.unsaved_edit(),
        None,
        "written once"
    );

    put_time(&mut phone, &query);
    assert!(
        phone.runtime.take_clock_set().is_some(),
        "the clock still sets"
    );
    assert_eq!(
        phone.runtime.preferences.unsaved_edit(),
        None,
        "an unchanged zone asks for no write"
    );
    put_time(
        &mut phone,
        &std::format!("unix_ms={SET_MS}&offset_min=-240"),
    );
    assert_eq!(phone.runtime.preferences.options.zone, Zone::utc(-4));
    assert!(
        phone.runtime.preferences.unsaved_edit().is_some(),
        "summer time moved it"
    );
}

#[test]
fn a_time_without_an_offset_leaves_the_zone_alone() {
    let (mut journal, mut radio) = (Journal::erased(), Radio::new());
    let mut runtime = ready_runtime(&mut journal, &mut radio);
    let mut phone = connected(&mut runtime, &mut journal);
    let (status, _) = put_time(&mut phone, &std::format!("unix_ms={SET_MS}"));
    assert!(status.starts_with("HTTP/1.1 204"), "{status}");
    assert!(phone.runtime.take_clock_set().is_some());
    assert_eq!(phone.runtime.preferences.options.zone, Zone::Chile);
    assert_eq!(phone.runtime.preferences.unsaved_edit(), None);

    put_time(
        &mut phone,
        &std::format!("unix_ms={SET_MS}&offset_min=-300"),
    );
    put_time(&mut phone, &std::format!("unix_ms={SET_MS}"));
    assert_eq!(phone.runtime.preferences.options.zone, Zone::utc(-5));
}

#[test]
fn an_offset_no_zone_keeps_is_refused_with_the_clock() {
    let (mut journal, mut radio) = (Journal::erased(), Radio::new());
    let mut runtime = ready_runtime(&mut journal, &mut radio);
    let mut phone = connected(&mut runtime, &mut journal);
    for offset in ["-301", "10", "-735", "855", "", "east", "-300.0"] {
        let (status, body) = put_time(
            &mut phone,
            &std::format!("unix_ms={SET_MS}&offset_min={offset}"),
        );
        assert!(status.starts_with("HTTP/1.1 400"), "{offset}: {status}");
        assert_eq!(body, r#"{"error":"offset_min"}"#, "{offset}");
    }
    let (status, body) = put_time(&mut phone, "unix_ms=1700000000000&offset_min=-300");
    assert!(status.starts_with("HTTP/1.1 400"), "{status}");
    assert_eq!(body, r#"{"error":"unix_ms"}"#);
    assert_eq!(phone.runtime.take_clock_set(), None, "the clock is not set");
    assert_eq!(phone.runtime.preferences.options.zone, Zone::Chile);
    assert_eq!(phone.runtime.preferences.unsaved_edit(), None);
}

#[test]
fn the_phones_zone_outlives_a_restart() {
    let (mut journal, mut radio) = (Journal::erased(), Radio::new());
    let mut runtime = ready_runtime(&mut journal, &mut radio);
    let mut screen = Screen::saving();
    let mut phone = connected(&mut runtime, &mut journal);
    put_time(
        &mut phone,
        &std::format!("unix_ms={SET_MS}&offset_min=-300"),
    );
    save(&mut phone, &mut screen);

    let mut restarted = booted(Profile::HeartRate);
    restarted.load_preferences(&screen.shell.settings, Source::Current);
    assert_eq!(restarted.preferences.options.zone, Zone::utc(-5));
    assert_eq!(home_reads(&restarted), "3:30");
}
