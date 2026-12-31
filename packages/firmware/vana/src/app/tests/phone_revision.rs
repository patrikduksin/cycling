//! The sync revision VANA announces for the phone (`Server::announce`):
//! the phone syncs when it moves, so it moves for what the device changed
//! and holds for what the phone did.
use super::phone::{over_bluetooth, ride_and_save, saved_ride};
use super::*;
use device_api::server::{Method, PhoneLink};

#[test]
fn a_ride_that_ends_moves_the_revision_and_the_phones_own_requests_do_not() {
    let mut journal = Journal::erased();
    let (mut runtime, mut radio, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    assert_eq!(
        phone.runtime.phone_status(),
        None,
        "no session announces it"
    );
    let first = phone
        .transport
        .revision
        .expect("announced from the first step");
    assert_eq!(first, 1, "one ride ended this boot");
    phone.transport.link = PhoneLink::Connected;
    for (method, path, query) in [
        (Method::Get, "/api/status", ""),
        (Method::Get, "/api/activities", ""),
        (Method::Put, "/api/time", "unix_ms=1793521800250"),
        (Method::Get, "/api/workouts", ""),
    ] {
        let (head, _) = phone.get(method, path, query, "");
        assert!(head.starts_with("HTTP/1.1 2"), "{path}: {head}");
    }
    for _ in 0..50 {
        phone.step();
    }
    assert_eq!(
        phone.transport.revision,
        Some(first),
        "nothing on the device changed"
    );

    let (mut transport, now) = (std::mem::take(&mut phone.transport), phone.now);
    let saved = ride_and_save(&mut runtime, &mut journal, &mut radio, now + 1000);
    runtime.serve_phone(
        &mut transport,
        &mut super::phone::Radio2::default(),
        &mut journal,
        &mut MustNotWrite,
        saved,
    );
    assert_eq!(
        transport.revision,
        Some(first.wrapping_add(1)),
        "the saved ride is the phone's to pull"
    );
}
