//! A phone lists the device's stored traces and downloads one in pieces,
//! as the VANA app syncs them: the bytes are the stored file's, sending
//! them adds nothing like their size to the trace being recorded, and the
//! session's trace replays exactly.
use device_api::server::Method;
use serde_json::Value;
use shell_simulator::bulk::Presence;
use shell_simulator::replay::first_difference;
use shell_simulator::sim::{Sim, seconds};

/// The head and body of a phone request, as raw bytes.
fn fetch(sim: &mut Sim, path: &str) -> (String, Vec<u8>) {
    let token = sim.device.sdk.phone_status().expect("a session").token;
    let server = &mut sim.device.sim_mut().phone_server;
    server.ask(Method::Get, path, token.text(), b"");
    for _ in 0..600 {
        sim.advance(100);
        if let Some(response) = sim.device.sim_mut().phone_server.response() {
            let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            let head = String::from_utf8(response[..end].to_vec()).unwrap();
            return (head, response[end + 4..].to_vec());
        }
    }
    panic!("the device never answered {path}");
}

fn header(head: &str, name: &str) -> Option<u64> {
    head.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
        .map(|value| value.parse().unwrap())
}

fn listed(sim: &mut Sim) -> Value {
    let (head, body) = fetch(sim, "/api/traces");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn a_phone_lists_and_downloads_the_session_trace_in_pieces_and_the_trace_replays() {
    let mut sim = Sim::new();
    sim.fit_bulk(Presence::Ready);
    sim.discard_recording();
    let mut sim = sim.boot();
    sim.format_store();
    // The next session records into STORE.
    sim.power_loss();
    sim.connect_phone();
    sim.advance(seconds(10));
    let name = sim
        .device
        .trace_file()
        .expect("the session records a trace");
    let short = name.strip_prefix("traces/").unwrap();

    let list = listed(&mut sim);
    let first = &list["traces"][0];
    assert_eq!(first["name"], short, "{list}");
    assert_eq!(first["open"], true, "{list}");
    let before = first["size"].as_u64().unwrap();
    assert!(before > 0, "{list}");

    let (head, _) = fetch(&mut sim, "/api/traces/000999-00000000.trace");
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    let past = format!("/api/traces/{short}?offset={}", before + 1_000_000);
    let (head, _) = fetch(&mut sim, &past);
    assert!(head.starts_with("HTTP/1.1 416"), "{head}");

    let mut have = Vec::new();
    let mut size = before;
    while (have.len() as u64) < before {
        let path = format!("/api/traces/{short}?offset={}&length=8192", have.len());
        let (head, body) = fetch(&mut sim, &path);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(header(&head, "Content-Length"), Some(body.len() as u64));
        size = header(&head, "X-Trace-Size").unwrap();
        assert!(body.len() <= 8192 && !body.is_empty());
        have.extend_from_slice(&body);
    }
    assert!(sim.device.sync_trace());
    let stored = sim.store_file(&name).expect("the trace reads back");
    assert!(stored.starts_with(&have), "the pieces are the stored file");
    let grew = stored.len() as u64 - before;
    assert!(
        grew < have.len() as u64 / 2,
        "sending {} bytes grew the trace by {grew}",
        have.len()
    );
    assert!(size >= before);

    let capture = sim.capture();
    let replayed = Sim::replay(&capture);
    let report = replayed.device.report().unwrap();
    assert_eq!(report.first, None, "{:?}", report.counts);
    assert_eq!(first_difference(&capture, &replayed.trace()), None);
}
