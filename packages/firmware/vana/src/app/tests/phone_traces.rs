//! Trace requests, which VANA hands to the device to answer from its own
//! stored traces (`firmware_services::trace::download`).
use super::phone::{Phone, Radio2, Transport, attach, over_bluetooth, saved_ride};
use super::*;
use device_api::server::{Method, PhoneLink};

/// Ask, then step until VANA answered it or handed it over.
fn ask(phone: &mut Phone<'_>, method: Method, path: &str, query: &str, session: &str) {
    phone.transport.ask(method, path, query, session);
    for _ in 0..10 {
        phone.step();
    }
}

#[test]
fn trace_requests_go_to_the_device_under_the_rules_of_every_route() {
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
    let token = phone.token();

    ask(&mut phone, Method::Get, "/api/traces", "", "wrong");
    assert!(phone.transport.handed.is_empty(), "Wi-Fi needs the token");
    assert!(phone.transport.finished);
    assert!(phone.transport.pending.starts_with(b"HTTP/1.1 401"));

    for path in ["/api/traces", "/api/traces/000147-927348ac.trace"] {
        ask(&mut phone, Method::Get, path, "offset=10&length=5", &token);
        let id = phone.transport.request.as_ref().unwrap().id;
        assert_eq!(phone.transport.handed.last(), Some(&id), "{path}");
        assert!(
            phone.transport.pending.is_empty() && !phone.transport.finished,
            "VANA writes nothing for it"
        );
        // The device answers it.
        phone.transport.finished = true;
        phone.step();
    }

    // A download longer than the idle limit keeps the session.
    let handed = phone.transport.handed.len();
    ask(&mut phone, Method::Get, "/api/traces/x", "", &token);
    assert_eq!(phone.transport.handed.len(), handed + 1);
    let end = phone.now + crate::app::phone::IDLE_MS + 60_000;
    while phone.now < end {
        phone.now += 1_000;
        phone.step();
    }
    assert!(phone.runtime.phone_status().is_some(), "still downloading");
    phone.transport.finished = true;
    phone.step();

    ask(&mut phone, Method::Delete, "/api/traces/x", "", &token);
    assert!(phone.transport.pending.starts_with(b"HTTP/1.1 405"));
    assert_eq!(phone.transport.handed.len(), handed + 1, "no delete");

    phone.transport.no_traces = true;
    ask(&mut phone, Method::Get, "/api/traces", "", &token);
    assert!(phone.transport.pending.starts_with(b"HTTP/1.1 503"));
}

#[test]
fn the_iphone_app_asks_for_traces_over_bluetooth_without_a_token() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut phone = over_bluetooth(&mut runtime, &mut journal, now);
    phone.transport.link = PhoneLink::Connected;
    ask(&mut phone, Method::Get, "/api/traces", "", "");
    let id = phone.transport.request.as_ref().unwrap().id;
    assert_eq!(phone.transport.handed, [id]);
}
